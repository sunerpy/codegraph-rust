//! Import resolver.
//!
//! Ports `upstream resolution/import-resolver.ts`. Resolves import
//! paths to files/symbols, handles path aliases ([`crate::path_aliases`]) and
//! workspace packages ([`crate::workspace_packages`]), extracts per-file import
//! mappings + re-exports, and turns import-shaped references into edges. Every
//! ported branch cites its upstream source range.

use crate::name_matcher::{
    local_receiver_type_patterns, normalize_inferred_type_name, regex_escape,
    resolve_method_on_type, resolve_object_literal_member, ts_imported_type_file,
};
use crate::path_aliases::apply_aliases;
use crate::pathutil;
use crate::rust_modules::USE_TREE_MAX_DEPTH;
use crate::source_facts::SourceFacts;
use crate::types::{ImportMapping, ReExport, RefView, ResolutionContext, ResolvedBy, ResolvedRef};
use crate::workspace_packages::resolve_workspace_import;
use codegraph_core::types::{Language, Node, NodeKind};
use regex::Regex;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

/// Result of checking whether a PHP call is owned by a class import.
///
/// `Claimed(None)` is intentionally distinct from `NotApplicable`: once a
/// `use ... as Alias` mapping owns `Alias::method()`, a missing or ambiguous
/// target must stay unresolved instead of falling through to a same-named
/// class or method in another namespace (#1545).
pub(crate) enum PhpImportedStaticCallResolution {
    NotApplicable,
    Claimed(Option<ResolvedRef>),
}

/// Extension resolution order by language (`EXTENSION_RESOLUTION`,
/// `import-resolver.ts:17-37`).
fn extension_resolution(language: Language) -> &'static [&'static str] {
    match language {
        // `/index.jsx` last, as tsc probes a directory: a route table
        // resolves the module its `lazy(() => import('views/x'))` loads as
        // TypeScript, whatever the file is written in, and admin templates
        // keep their pages in `views/x/index.jsx` (upstream #2649).
        Language::TypeScript => &[
            ".ts",
            ".tsx",
            ".d.ts",
            ".js",
            ".jsx",
            "/index.ts",
            "/index.tsx",
            "/index.js",
            "/index.jsx",
        ],
        // A JavaScript file imports TypeScript modules too, as the bundler
        // and tsc's `allowJs` read it: mastodon's `modal_root.jsx` imports
        // `./audio_modal`, which is `audio_modal.tsx`. JavaScript comes
        // first, so a `helpers.ts` beside `helpers.js` doesn't take its
        // importers. Never `.d.ts`: a declaration file is not the module a
        // JavaScript file runs (upstream #2674).
        Language::JavaScript => &[
            ".js",
            ".jsx",
            ".mjs",
            ".cjs",
            ".xsjs",
            ".xsjslib",
            ".ts",
            ".tsx",
            "/index.js",
            "/index.jsx",
            "/index.ts",
            "/index.tsx",
        ],
        Language::Tsx => &[
            ".tsx",
            ".ts",
            ".d.ts",
            ".js",
            ".jsx",
            "/index.tsx",
            "/index.ts",
            "/index.js",
            "/index.jsx",
        ],
        Language::Jsx => &[
            ".jsx",
            ".js",
            ".tsx",
            ".ts",
            "/index.jsx",
            "/index.js",
            "/index.tsx",
            "/index.ts",
        ],
        // ArkTS imports `.ets` components and plain `.ts` logic modules;
        // `/Index.ets` is ohpm's module entry (upstream #1186,
        // `import-resolver.ts`, `b635dd46` line 35).
        Language::ArkTs => &[
            ".ets",
            ".ts",
            ".d.ts",
            ".js",
            "/Index.ets",
            "/index.ets",
            "/index.ts",
            "/index.js",
        ],
        Language::Svelte => &[
            ".ts",
            ".js",
            ".svelte",
            ".tsx",
            ".jsx",
            "/index.ts",
            "/index.js",
            "/index.svelte",
        ],
        Language::Vue => &[
            ".ts",
            ".js",
            ".vue",
            ".tsx",
            ".jsx",
            "/index.ts",
            "/index.js",
            "/index.vue",
        ],
        // An Astro component's frontmatter imports as a Svelte or Vue
        // script does (upstream `EXTENSION_RESOLUTION.astro`, #815).
        Language::Astro => &[
            ".ts",
            ".js",
            ".astro",
            ".tsx",
            ".jsx",
            "/index.ts",
            "/index.js",
            "/index.astro",
        ],
        Language::Python => &[".py", "/__init__.py"],
        Language::Go => &[".go"],
        Language::Rust => &[".rs", "/mod.rs"],
        Language::Java => &[".java"],
        Language::C => &[".h", ".c"],
        Language::Cpp => &[".h", ".hpp", ".hxx", ".cpp", ".cc", ".cxx"],
        Language::CSharp => &[".cs"],
        Language::Php => &[".php"],
        Language::Ruby => &[".rb"],
        Language::ObjC => &[".h", ".m", ".mm"],
        // A Nix path names a file, or a directory by its `default.nix`
        // (upstream #1190).
        Language::Nix => &[".nix", "/default.nix"],
        _ => &[],
    }
}

/// The first of `base_path`'s candidates the index holds (see
/// [`resolve_import_path`]): a TypeScript or ArkTS `.js`-family specifier's
/// own sources (ArkTS in TypeScript's order, upstream
/// `EMITTED_SPECIFIER_LANGUAGES`, `b635dd46` 615-617), then `language`'s
/// extensions, then the path as written.
fn resolve_source_candidate(
    base_path: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let substitution = if matches!(
        language,
        Language::TypeScript | Language::Tsx | Language::ArkTs
    ) {
        if let Some(stem) = base_path.strip_suffix(".mjs") {
            Some((stem, &[".mts", ".d.mts"][..]))
        } else if let Some(stem) = base_path.strip_suffix(".cjs") {
            Some((stem, &[".cts", ".d.cts"][..]))
        } else if let Some(stem) = base_path
            .strip_suffix(".jsx")
            .or_else(|| base_path.strip_suffix(".js"))
        {
            let extensions = if language == Language::Tsx {
                &[".tsx", ".ts", ".d.ts"][..]
            } else {
                &[".ts", ".tsx", ".d.ts"][..]
            };
            Some((stem, extensions))
        } else {
            None
        }
    } else {
        None
    };

    if let Some((stem, extensions)) = substitution {
        for extension in extensions {
            let candidate = indexed_spelling(format!("{stem}{extension}"), language);
            if context.is_indexed_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for extension in extension_resolution(language) {
        let candidate = indexed_spelling(format!("{base_path}{extension}"), language);
        if context.is_indexed_file(&candidate) {
            return Some(candidate);
        }
    }

    let as_is = indexed_spelling(base_path.to_string(), language);
    context.is_indexed_file(&as_is).then_some(as_is)
}

/// A candidate path as the index keys its files (upstream `indexedSpelling`,
/// #2792). The alias, workspace and direct-path branches join a specifier as
/// written, so `@/widgets/Chart/` made `src/widgets/Chart//index.tsx` and
/// `src/widgets/./Chart` made `src/widgets/./Chart/index.tsx`, which no file
/// is keyed by. An ES module specifier is read lexically (by Node, tsc and
/// the bundlers alike), so `.` and empty segments drop out and `..` folds.
/// A trailing slash still names a folder: `Chart/` gives `Chart/index.tsx`
/// and never `Chart.tsx`, whose candidate `Chart/.tsx` has no such segment.
/// Other languages keep the path as found: a C include's `a/../b.h` follows
/// the folder `a` on disk.
fn indexed_spelling(path: String, language: Language) -> String {
    if is_js_specifier_language(language)
        && (path.contains("//")
            || path
                .split('/')
                .any(|segment| segment == "." || segment == ".."))
    {
        pathutil::normalize(&path)
    } else {
        path
    }
}

/// Resolve an import path to an actual file (`resolveImportPath`,
/// `import-resolver.ts:42-76`).
///
/// Every candidate is a file the files table holds
/// ([`ResolutionContext::is_indexed_file`]), in the order colby tries them;
/// a file over the size limit, which the table records without nodes, is
/// one. colby's `fileExists` also answers from the disk, so a file the
/// configuration excludes, one in a language the index does not hold, or a
/// directory can win there; such a path appears or goes without a change to
/// the index, which no sync would resolve again (KEEP-RUST, W7-27).
pub fn resolve_import_path(
    import_path: &str,
    from_file: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    // What still looks like a package may name a file through the importing
    // app's own config (upstream #2649).
    if is_external_import(import_path, language, context) {
        return resolve_from_own_config(import_path, from_file, language, context);
    }

    let project_root = context.get_project_root().to_string();
    let from_dir = pathutil::dirname(&pathutil::resolve(&project_root, from_file));

    // Relative imports (import-resolver.ts:59-62).
    if import_path.starts_with('.') {
        return resolve_relative_import(import_path, &from_dir, &project_root, language, context);
    }

    // Aliased/absolute imports (import-resolver.ts:64-66).
    if let Some(aliased) =
        resolve_aliased_import(import_path, from_file, &project_root, language, context)
    {
        return Some(aliased);
    }

    // C/C++ include directory search (import-resolver.ts:71-73).
    if matches!(language, Language::C | Language::Cpp) {
        return resolve_cpp_include_path(import_path, language, context);
    }

    None
}

/// C/C++ standard library header names (`C_CPP_STDLIB_HEADERS`,
/// `import-resolver.ts:82-113`).
fn c_cpp_stdlib_headers() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "assert.h",
            "complex.h",
            "ctype.h",
            "errno.h",
            "fenv.h",
            "float.h",
            "inttypes.h",
            "iso646.h",
            "limits.h",
            "locale.h",
            "math.h",
            "setjmp.h",
            "signal.h",
            "stdalign.h",
            "stdarg.h",
            "stdatomic.h",
            "stdbool.h",
            "stddef.h",
            "stdint.h",
            "stdio.h",
            "stdlib.h",
            "stdnoreturn.h",
            "string.h",
            "tgmath.h",
            "threads.h",
            "time.h",
            "uchar.h",
            "wchar.h",
            "wctype.h",
            "cassert",
            "ccomplex",
            "cctype",
            "cerrno",
            "cfenv",
            "cfloat",
            "cinttypes",
            "ciso646",
            "climits",
            "clocale",
            "cmath",
            "csetjmp",
            "csignal",
            "cstdalign",
            "cstdarg",
            "cstdbool",
            "cstddef",
            "cstdint",
            "cstdio",
            "cstdlib",
            "cstring",
            "ctgmath",
            "ctime",
            "cuchar",
            "cwchar",
            "cwctype",
            "algorithm",
            "any",
            "array",
            "atomic",
            "barrier",
            "bit",
            "bitset",
            "charconv",
            "chrono",
            "codecvt",
            "compare",
            "complex",
            "concepts",
            "condition_variable",
            "coroutine",
            "deque",
            "exception",
            "execution",
            "expected",
            "filesystem",
            "format",
            "forward_list",
            "fstream",
            "functional",
            "future",
            "generator",
            "initializer_list",
            "iomanip",
            "ios",
            "iosfwd",
            "iostream",
            "istream",
            "iterator",
            "latch",
            "limits",
            "list",
            "locale",
            "map",
            "mdspan",
            "memory",
            "memory_resource",
            "mutex",
            "new",
            "numbers",
            "numeric",
            "optional",
            "ostream",
            "print",
            "queue",
            "random",
            "ranges",
            "ratio",
            "regex",
            "scoped_allocator",
            "semaphore",
            "set",
            "shared_mutex",
            "source_location",
            "span",
            "spanstream",
            "sstream",
            "stack",
            "stacktrace",
            "stdexcept",
            "stdfloat",
            "stop_token",
            "streambuf",
            "string",
            "string_view",
            "strstream",
            "syncstream",
            "system_error",
            "thread",
            "tuple",
            "type_traits",
            "typeindex",
            "typeinfo",
            "unordered_map",
            "unordered_set",
            "utility",
            "valarray",
            "variant",
            "vector",
            "version",
        ]
        .into_iter()
        .collect()
    })
}

/// Languages using the JS module-specifier grammar, where a bare specifier names
/// an npm package rather than a project path.
///
/// Wider than [`crate::types::ESM_LANGUAGES`] on purpose: that set is about
/// VISIBILITY, this one is about SPECIFIER SHAPE, which Astro shares.
fn is_js_specifier_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::JavaScript
            | Language::Tsx
            | Language::Jsx
            | Language::Svelte
            | Language::Vue
            | Language::Astro
            | Language::ArkTs
    )
}

/// Module-path roots that always name a crate OUTSIDE the repository for a Rust
/// `use` (#1536).
///
/// Keyed on stdlib roots rather than on "the path does not resolve to a file",
/// because a workspace crate can re-export another crate's modules
/// (`pub use pupil_core::ports;`), so `crate::ports::X` has no local file and is
/// nonetheless entirely in-repo. Upstream measured the broader rule deleting 13
/// real trait implementations.
const RUST_OUT_OF_REPO_ROOTS: [&str; 4] = ["std", "core", "alloc", "proc_macro"];

/// Check if an import is external (`isExternalImport`, `import-resolver.ts:123-202`).
fn is_external_import(
    import_path: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> bool {
    is_external_import_with(import_path, language, context, true)
}

/// [`is_external_import`], where `alias_prefixes: false` skips the test that
/// a JS specifier starting with a project path alias's prefix is local. Only a
/// caller that asks [`resolve_import_path`] whether the alias maps the import
/// to a file may skip it: a catch-all `"*"` alias has an empty prefix, which
/// every package starts with (upstream #2437).
fn is_external_import_with(
    import_path: &str,
    language: Language,
    context: &dyn ResolutionContext,
    alias_prefixes: bool,
) -> bool {
    if import_path.starts_with('.') {
        return false;
    }

    // Workspace-member imports are local (import-resolver.ts:137-140).
    if let Some(ws) = context.get_workspace_packages() {
        if resolve_workspace_import(import_path, &ws).is_some() {
            return false;
        }
    }

    // The whole JS specifier family, not just the four bare-TS/JS languages
    // (#1537/#1536). `extract_import_mappings` routes Svelte, Vue and Astro
    // through `extract_js_imports`, so an npm specifier in an SFC or a
    // frontmatter reached here and was answered "not external" — which let
    // an out-of-repo supertype bind an in-repo class. ArkTS carries the same
    // specifier grammar.
    if is_js_specifier_language(language) {
        const NODE_BUILTINS: [&str; 12] = [
            "fs",
            "path",
            "os",
            "crypto",
            "http",
            "https",
            "url",
            "util",
            "events",
            "stream",
            "child_process",
            "buffer",
        ];
        if NODE_BUILTINS.contains(&import_path) {
            return true;
        }
        // Project-defined alias prefix → local (import-resolver.ts:149-154).
        // A catch-all `"*"` has no prefix and matches `react` too: what it
        // names is left to `resolve_from_own_config`, which keeps the app's
        // packages out (upstream #2649).
        if let Some(aliases) = context.get_project_aliases().filter(|_| alias_prefixes) {
            for pat in &aliases.patterns {
                if !pat.prefix.is_empty() && import_path.starts_with(&pat.prefix) {
                    return false;
                }
            }
        }
        // Bare specifiers that don't start with known prefixes (import-resolver.ts:155-159).
        if !import_path.starts_with("@/")
            && !import_path.starts_with("~/")
            && !import_path.starts_with("src/")
        {
            return true;
        }
    }

    if language == Language::Python {
        const STD_LIBS: [&str; 10] = [
            "os",
            "sys",
            "json",
            "re",
            "math",
            "datetime",
            "collections",
            "typing",
            "pathlib",
            "logging",
        ];
        let head = import_path.split('.').next().unwrap_or(import_path);
        if STD_LIBS.contains(&head) {
            return true;
        }
    }

    if language == Language::Go {
        if import_path.starts_with('.') {
            return false;
        }
        // A package of one of the project's modules, whose go.mod may be
        // below the root or beside other modules (upstream #2322).
        if crate::go_packages::go_import_package_dir(import_path, None, context).is_some() {
            return false;
        }
        if import_path.contains("/internal/") {
            return false;
        }
        return true;
    }

    if matches!(language, Language::C | Language::Cpp) {
        if c_cpp_stdlib_headers().contains(import_path) {
            return true;
        }
        let without_ext = import_path.strip_suffix(".h").unwrap_or(import_path);
        if c_cpp_stdlib_headers().contains(without_ext) {
            return true;
        }
    }

    false
}

/// Resolve a relative import (`resolveRelativeImport`, `import-resolver.ts:207-252`).
fn resolve_relative_import(
    import_path: &str,
    from_dir: &str,
    project_root: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    // Python dotted-relative imports (import-resolver.ts:221-232).
    if language == Language::Python && import_path.starts_with('.') {
        let extensions = extension_resolution(language);
        let dots = import_path.len() - import_path.trim_start_matches('.').len();
        let up = "../".repeat(dots.saturating_sub(1));
        let rest = import_path[dots..].replace('.', "/");
        let py_base = pathutil::resolve(from_dir, &format!("{up}{rest}"));
        let py_rel = pathutil::relative(project_root, &py_base);
        // `.` and `..` alone are packages, never a module named like the
        // package's folder beside it.
        if rest.is_empty() {
            let package = if py_rel.is_empty() {
                "__init__.py".to_string()
            } else {
                format!("{py_rel}/__init__.py")
            };
            return context.is_indexed_file(&package).then_some(package);
        }
        for ext in extensions {
            let candidate = format!("{py_rel}{ext}");
            if context.is_indexed_file(&candidate) {
                return Some(candidate);
            }
        }
        if !py_rel.is_empty() && context.is_indexed_file(&py_rel) {
            return Some(py_rel);
        }
        return None;
    }

    let base_path = pathutil::resolve(from_dir, import_path);
    let relative_path = pathutil::relative(project_root, &base_path);
    // `require('..')` up to the project root is its `index.js` (upstream
    // #2189): only the `/index…` candidates name a file there.
    if relative_path.is_empty() || relative_path == "." {
        return extension_resolution(language)
            .iter()
            .filter_map(|extension| extension.strip_prefix('/'))
            .find(|candidate| context.is_indexed_file(candidate))
            .map(str::to_string);
    }
    resolve_source_candidate(&relative_path, language, context)
}

/// Resolve an aliased/absolute import (`resolveAliasedImport`,
/// `import-resolver.ts:265-322`).
fn resolve_aliased_import(
    import_path: &str,
    from_file: &str,
    project_root: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let try_with_ext = |base_path: &str| resolve_source_candidate(base_path, language, context);

    // 1. tsconfig/jsconfig paths: the config nearest the importing file (an
    //    app of a monorepo keeps its own `@/*`, upstream #2165), then the
    //    project root's.
    let root_map = context.get_project_aliases();
    let nearest = context
        .get_nearest_aliases(from_file)
        .filter(|nearest| root_map.as_ref() != Some(nearest));
    for alias_map in nearest.iter().chain(root_map.iter()) {
        for candidate in apply_aliases(import_path, alias_map, project_root) {
            if let Some(hit) = try_with_ext(&candidate) {
                return Some(hit);
            }
        }
    }

    // 1.5 Workspace packages (import-resolver.ts:294-301).
    if let Some(ws) = context.get_workspace_packages() {
        if let Some(base) = resolve_workspace_import(import_path, &ws) {
            if let Some(hit) = try_with_ext(&base) {
                return Some(hit);
            }
        }
    }

    // 2. Hard-coded fallback list (import-resolver.ts:305-318).
    const FALLBACK_ALIASES: [(&str, &str); 6] = [
        ("@/", "src/"),
        ("~/", "src/"),
        ("@src/", "src/"),
        ("src/", "src/"),
        ("@app/", "app/"),
        ("app/", "app/"),
    ];
    for (alias, replacement) in FALLBACK_ALIASES {
        if let Some(rest) = import_path.strip_prefix(alias) {
            if let Some(hit) = try_with_ext(&format!("{replacement}{rest}")) {
                return Some(hit);
            }
        }
    }

    // 3. Direct path (import-resolver.ts:321).
    try_with_ext(import_path)
}

/// A bare specifier [`is_external_import`] takes for a package, resolved
/// through the importing app's own tsconfig or jsconfig, the one nearest the
/// file, else the root's, as tsc and a paths-aware bundler resolve it
/// (upstream `resolveFromOwnConfig`, #2649, #2740): the most specific `paths`
/// pattern it matches (a catch-all `"*": ["./src/*"]`, an alias only a nested
/// app declares, a rooted `"/*": ["*"]`), then `baseUrl` (`"baseUrl": "src"`
/// makes `layout/MainLayout` read `src/layout/MainLayout`).
///
/// Only an indexed file binds. A package the file's package.json or an
/// enclosing one declares, a Node built-in or a runtime's virtual module
/// never binds to a project module (`lodash` stays lodash beside a
/// `src/lodash/`), only to a declaration file the project keeps for it, the
/// package as tsc reads it: `legacy-widgets` under `"*": ["./typings/*"]` is
/// `typings/legacy-widgets.d.ts`.
fn resolve_from_own_config(
    import_path: &str,
    from_file: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let candidates = own_config_candidates(import_path, from_file, language, context)?;
    if crate::package_manifests::is_declared_outside_package(import_path, from_file, context) {
        if !extension_resolution(language).contains(&".d.ts") {
            return None;
        }
        return candidates
            .iter()
            .map(|candidate| format!("{candidate}.d.ts"))
            .find(|declarations| context.is_indexed_file(declarations));
    }
    candidates
        .iter()
        .filter_map(|candidate| resolve_source_candidate(candidate, language, context))
        .find(|hit| context.is_indexed_file(hit))
}

/// Where the importing app's own config reads a bare specifier from (see
/// [`resolve_from_own_config`]), or `None` when it reads none. A rooted one,
/// `/imports/ui/components/icon/component`, is a path: tsc maps it through
/// `paths` (bigbluebutton's `"/*": ["*"]`) and never reads it from `baseUrl`;
/// a protocol-relative `//host/x` and a scheme (`virtual:pwa-register`) name
/// no project file.
fn own_config_candidates(
    import_path: &str,
    from_file: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<Vec<String>> {
    if !is_js_specifier_language(language)
        || import_path.is_empty()
        || import_path.starts_with("//")
        || has_url_scheme(import_path)
    {
        return None;
    }
    let config = context
        .get_nearest_aliases(from_file)
        .or_else(|| context.get_project_aliases())?;
    let project_root = context.get_project_root();
    let candidates = if import_path.starts_with('/') {
        apply_aliases(import_path, &config, project_root)
    } else {
        crate::path_aliases::alias_and_base_url_candidates(import_path, &config, project_root)
    };
    (!candidates.is_empty()).then_some(candidates)
}

/// Whether `specifier` starts with a URL scheme (`virtual:`, `node:`,
/// `https:`): a letter, then letters, digits, `_`, `+`, `.` or `-`, then
/// `:`.
fn has_url_scheme(specifier: &str) -> bool {
    let Some(colon) = specifier.find(':') else {
        return false;
    };
    let scheme = &specifier[..colon];
    scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '.' | '-'))
}

/// Resolve a C/C++ include path by searching include directories
/// (`resolveCppIncludePath`, `import-resolver.ts:510-530`).
fn resolve_cpp_include_path(
    import_path: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let include_dirs = context.get_cpp_include_dirs();
    let extensions = extension_resolution(language);

    for dir in &include_dirs {
        let normalized_dir = dir.replace('\\', "/");
        for ext in extensions {
            let candidate = format!("{normalized_dir}/{import_path}{ext}");
            if context.is_indexed_file(&candidate) {
                return Some(candidate);
            }
        }
        let candidate = format!("{normalized_dir}/{import_path}");
        if context.is_indexed_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// A JS/TS module specifier written as a path (upstream `isJsPathSpecifier`,
/// #2263, #2528): relative (`./x`, `../x`, `.`, `..`), rooted, an alias with
/// a folder in it (`@/lib/x`, `~/x`, `$lib/x`), or a scoped package
/// (`@acme/common`), which no binding can be named and which a `tsconfig`
/// path or a workspace member can map to a project file; rather than an
/// imported binding's name or a bare package (`react`, `lodash`).
fn is_js_path_specifier(name: &str) -> bool {
    if name.starts_with("./") || name.starts_with("../") || name == "." || name == ".." {
        return true;
    }
    name.contains('/') && !name.chars().any(char::is_whitespace)
}

/// A JS/TS `imports` reference that names a module by path (upstream
/// `isJsPathImportRef`, #2263): from a script, or from a Vue, Svelte or Astro
/// component's (#2528). It names a FILE, not a symbol, so it skips the
/// name-exists pre-filter.
pub fn is_js_path_import_ref(reference: &RefView) -> bool {
    reference.reference_kind == codegraph_core::types::EdgeKind::Imports
        && is_js_specifier_language(reference.language)
        && is_js_path_specifier(&reference.reference_name)
}

/// A JS/TS `imports` reference to the module of an import named by a bare
/// specifier (upstream `isJsBareModuleRef`, #2649): `'config'` in `import {
/// DEFAULT_THEME_MODE } from 'config'` under `"baseUrl": "src"`. Shaped like
/// a package, it names a file only when [`resolve_import_path`] finds one
/// (the app's `baseUrl` or catch-all `paths`, a workspace member); a real
/// package stays unresolved. A name some import binds locally is that
/// binding, not the module, and resolves as one.
fn is_js_bare_module_ref(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    if reference.reference_kind != codegraph_core::types::EdgeKind::Imports
        || !is_js_specifier_language(reference.language)
        || is_js_path_specifier(&reference.reference_name)
    {
        return false;
    }
    let imports = context.get_import_mappings_shared(&reference.file_path, reference.language);
    let name = reference.reference_name.as_str();
    imports.iter().any(|m| m.source == name) && !imports.iter().any(|m| m.local_name == name)
}

/// A JS/TS `imports` reference whose name is a module the import resolver
/// reads as a file (upstream `jsModuleFile`'s test): a module path
/// ([`is_js_path_import_ref`]) or a bare module an import names
/// ([`is_js_bare_module_ref`]).
pub(crate) fn is_js_module_ref(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    is_js_path_import_ref(reference) || is_js_bare_module_ref(reference, context)
}

/// A Nix import of a static relative path (upstream `isNixPathImportRef`,
/// #1190): `import ./x.nix`, `import ../lib`, `callPackage ./pkgs/hello`, a
/// module's `imports = [ ./a.nix ]`. It names a file, never a symbol; a
/// channel (`<nixpkgs>`), an attribute path, a variable or an interpolated
/// path is none.
pub fn is_nix_path_import_ref(reference: &RefView) -> bool {
    let name = &reference.reference_name;
    reference.language == Language::Nix
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
        && (name.starts_with("./") || name.starts_with("../"))
        && !name.chars().any(|c| {
            c.is_whitespace()
                || matches!(
                    c,
                    '{' | '}' | '(' | ')' | '[' | ']' | ';' | '"' | '\'' | '<' | '>' | '$'
                )
        })
}

/// A Lua / Luau `require` (upstream `isLuaRequireRef`, #2392): it names a
/// module file or a module from outside the project, never a symbol.
pub fn is_lua_require_ref(reference: &RefView) -> bool {
    matches!(reference.language, Language::Lua | Language::Luau)
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
}

/// A Dart `import`, `export` or `part` (upstream `isDartImportRef`, #2388):
/// its name is the URI, which names one file or none — `dart:async`, a
/// package from outside the project, a generated part nobody committed — and
/// never a symbol: the name-matcher took the URI's last segment for a file
/// name (`package:flutter/foundation.dart` went to riverpod's own
/// foundation.dart) or bound it to the file's own `import` node.
pub fn is_dart_import_ref(reference: &RefView) -> bool {
    reference.language == Language::Dart
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
}

/// Is this reference a PHP include/require PATH (vs a namespace `use` symbol)?
/// (`isPhpIncludePathRef`, `import-resolver.ts:541-547`).
pub fn is_php_include_path_ref(reference: &RefView) -> bool {
    reference.language == Language::Php
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
        && (reference.reference_name.contains('/') || reference.reference_name.contains('.'))
}

/// Resolve a PHP include/require path to a project-relative file
/// (`resolvePhpIncludePath`, `import-resolver.ts:556-571`).
fn resolve_php_include_path(
    include_path: &str,
    from_file: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let project_root = context.get_project_root().to_string();
    let from_dir = pathutil::dirname(&pathutil::resolve(&project_root, from_file));
    let base_path = pathutil::resolve(&from_dir, include_path);
    let relative_path = pathutil::relative(&project_root, &base_path);
    if context.is_indexed_file(&relative_path) {
        return Some(relative_path);
    }
    for ext in extension_resolution(Language::Php) {
        let candidate = format!("{relative_path}{ext}");
        if context.is_indexed_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// A `require` binding: each declarator of a list too (`var express =
/// require('../'), request = require('supertest')`), and a member of the
/// module (`require('./utils').methods`, upstream #2189).
fn js_require_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?:(?-u:\b)(?:const|let|var)\s+|,\s*)(?:([A-Za-z_$][0-9A-Za-z_$]*)|\{([^}]+)\})\s*=\s*require\(\s*['"]([^'"]+)['"]\s*\)(?:\s*\.\s*([A-Za-z_$][0-9A-Za-z_$]*))?"#,
        )
        .expect("valid JS require regex")
    })
}

/// Extract import mappings from a file (`extractImportMappings`,
/// `import-resolver.ts:576-608`).
pub fn extract_import_mappings(content: &str, language: Language) -> Vec<ImportMapping> {
    match language {
        // ArkTS imports as TypeScript does (upstream #1186, `b635dd46` 983).
        // A Svelte or Vue component imports in its `<script>` block, and an
        // Astro component in its `---` frontmatter, with the same syntax; the
        // import scan reads only `import … from '…'`, so the whole file is
        // read (upstream `extractImportMappings`, #815 for Astro).
        Language::TypeScript
        | Language::JavaScript
        | Language::Tsx
        | Language::Jsx
        | Language::ArkTs
        | Language::Svelte
        | Language::Vue
        | Language::Astro => extract_js_imports(content),
        Language::Python => extract_python_imports(content),
        Language::Go => extract_go_imports(content),
        Language::Java | Language::Kotlin => extract_java_imports(content),
        Language::Php => extract_php_imports(content),
        Language::C | Language::Cpp => extract_cpp_imports(content),
        _ => Vec::new(),
    }
}

/// `extractJSImports` (`import-resolver.ts:613-712`).
fn extract_js_imports(content: &str) -> Vec<ImportMapping> {
    let mut mappings = Vec::new();

    // ES imports, read the way upstream's `ES_IMPORT_RE` reads them
    // (`js_specifiers`): TypeScript's `type`, Flow's `typeof` and `defer`
    // modifiers, comments and string names in a list, a JSDoc `@import`.
    for import in crate::js_specifiers::es_imports(content) {
        let source = import.source;
        if let Some(default_import) = import.default {
            mappings.push(ImportMapping {
                local_name: default_import.to_string(),
                exported_name: "default".to_string(),
                source: source.to_string(),
                is_default: true,
                is_namespace: false,
            });
        }
        if let Some(named) = import.named {
            let list = crate::js_specifiers::specifier_list(named, import.jsdoc);
            for raw in crate::js_specifiers::split_specifier_list(&list) {
                let Some((imported, local)) = crate::js_specifiers::parse_specifier(raw) else {
                    continue;
                };
                // `{ default as X }` is the default import spelled as a
                // named one (upstream #2412).
                let is_default = imported == "default";
                mappings.push(ImportMapping {
                    local_name: local,
                    exported_name: imported,
                    source: source.to_string(),
                    is_default,
                    is_namespace: false,
                });
            }
        }
        if let Some(alias) = import.namespace {
            mappings.push(ImportMapping {
                local_name: alias.to_string(),
                exported_name: "*".to_string(),
                source: source.to_string(),
                is_default: false,
                is_namespace: true,
            });
        }
    }

    for caps in js_require_regex().captures_iter(content) {
        let default_name = caps.get(1).map(|m| m.as_str());
        let destructured = caps.get(2).map(|m| m.as_str());
        let source = caps.get(3).map(|m| m.as_str()).unwrap_or_default();
        let member = caps.get(4).map(|m| m.as_str());

        if let Some(default_name) = default_name {
            // `require('./utils').setCharset` is the module's `setCharset`,
            // not its default (upstream #2189).
            mappings.push(ImportMapping {
                local_name: default_name.to_string(),
                exported_name: member.unwrap_or("default").to_string(),
                source: source.to_string(),
                is_default: member.is_none(),
                is_namespace: false,
            });
        }

        if let Some(destructured) = destructured {
            for raw in destructured.split(',') {
                let name = raw.trim();
                if let Some((orig, alias)) = parse_js_colon_alias(name) {
                    mappings.push(ImportMapping {
                        local_name: alias,
                        exported_name: orig,
                        source: source.to_string(),
                        is_default: false,
                        is_namespace: false,
                    });
                } else if !name.is_empty() {
                    mappings.push(ImportMapping {
                        local_name: name.to_string(),
                        exported_name: name.to_string(),
                        source: source.to_string(),
                        is_default: false,
                        is_namespace: false,
                    });
                }
            }
        }
    }

    mappings
}

/// `extractPythonImports` (`import-resolver.ts:717-765`), over the code
/// alone: a docstring's `from x import y` binds nothing, and a parenthesized
/// list (`from x import (\n    A,\n    B,\n)`, upstream #2291) binds every
/// name in it, whatever its comments hold.
fn extract_python_imports(content: &str) -> Vec<ImportMapping> {
    static FROM_RE: OnceLock<Regex> = OnceLock::new();
    static IMP_RE: OnceLock<Regex> = OnceLock::new();
    let from_re = FROM_RE.get_or_init(|| {
        Regex::new(r"from\s+([\w.]+)\s+import\s+(\([^)]*\)|[^#\n]+)").expect("py from")
    });
    let imp_re = IMP_RE.get_or_init(|| {
        Regex::new(r"(?m)^import\s+([\w.]+)(?:\s+as\s+(\w+))?").expect("py import")
    });
    let content = crate::strip_comments::strip_comments_for_regex(
        content,
        crate::strip_comments::CommentLang::Python,
    );

    let mut mappings = Vec::new();

    for caps in from_re.captures_iter(&content) {
        let source = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let imports = caps.get(2).map(|m| m.as_str()).unwrap_or_default().trim();
        let imports = imports.strip_prefix('(').unwrap_or(imports);
        let imports = imports.strip_suffix(')').unwrap_or(imports);
        for raw in imports.split(',') {
            let name = raw.trim();
            if let Some((orig, alias)) = parse_as_alias(name) {
                mappings.push(ImportMapping {
                    local_name: alias,
                    exported_name: orig,
                    source: source.to_string(),
                    is_default: false,
                    is_namespace: false,
                });
            } else if !name.is_empty() && name != "*" {
                mappings.push(ImportMapping {
                    local_name: name.to_string(),
                    exported_name: name.to_string(),
                    source: source.to_string(),
                    is_default: false,
                    is_namespace: false,
                });
            }
        }
    }

    for caps in imp_re.captures_iter(&content) {
        let source = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let alias = caps.get(2).map(|m| m.as_str());
        let local_name = alias
            .map(str::to_string)
            .unwrap_or_else(|| source.rsplit('.').next().unwrap_or(source).to_string());
        mappings.push(ImportMapping {
            local_name,
            exported_name: "*".to_string(),
            source: source.to_string(),
            is_default: false,
            is_namespace: true,
        });
    }

    mappings
}

/// `extractGoImports` (upstream #2410). An import is bound to the name
/// written before its path, or else to the name of the package it imports,
/// which the path alone doesn't settle: `k8s.io/api/core/v1` is package `v1`,
/// while `go.yaml.in/yaml/v3` and `gopkg.in/yaml.v3` are `yaml` and
/// `github.com/mattn/go-sqlite3` is `sqlite3`. So an unaliased import keeps its
/// last path element, unless another of the file's imports is given that
/// name explicitly (upstream #2660), and also takes the name goimports
/// assumes for the path, unless another of the file's imports is bound to
/// that name or a second one assumes it too. Only the import section is read,
/// without its comments: a word in one is no name (`"fmt" // for printing`
/// named the next import `printing`), and an import spelled in a comment or a
/// later string is none.
fn extract_go_imports(content: &str) -> Vec<ImportMapping> {
    static SINGLE_RE: OnceLock<Regex> = OnceLock::new();
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static LINE_RE: OnceLock<Regex> = OnceLock::new();
    let single_re = SINGLE_RE.get_or_init(|| {
        Regex::new(r#"\bimport\s+(?:([A-Za-z_]\w*)[ \t]*)?["']([^"']+)["']"#).expect("go single")
    });
    let block_re =
        BLOCK_RE.get_or_init(|| Regex::new(r"\bimport\s*\(\s*([^)]+)\s*\)").expect("go block"));
    let line_re = LINE_RE.get_or_init(|| {
        Regex::new(r#"(?:([A-Za-z_]\w*|\.)[ \t]*)?["']([^"']+)["']"#).expect("go line")
    });
    let code = crate::strip_comments::strip_comments_for_regex(
        &content[..go_imports_end(content)],
        crate::strip_comments::CommentLang::Go,
    );

    let mut specs: Vec<(Option<&str>, &str)> = Vec::new();
    for caps in single_re.captures_iter(&code) {
        let name = caps.get(1).map(|m| m.as_str());
        specs.push((name, caps.get(2).map_or("", |m| m.as_str())));
    }
    for caps in block_re.captures_iter(&code) {
        let block = caps.get(1).map_or("", |m| m.as_str());
        for line_caps in line_re.captures_iter(block) {
            let name = line_caps.get(1).map(|m| m.as_str());
            specs.push((name, line_caps.get(2).map_or("", |m| m.as_str())));
        }
    }

    let mapping = |local_name: &str, source: &str| ImportMapping {
        local_name: local_name.to_string(),
        exported_name: "*".to_string(),
        source: source.to_string(),
        is_default: false,
        is_namespace: true,
    };
    // Go binds a name to one import of a file, so a name another import is
    // given explicitly is not an unaliased import's: etcd's benchmark tool
    // has `"github.com/cheggaaa/pb/v3"` (package pb) beside `v3
    // "go.etcd.io/etcd/client/v3"`, and listed first, pb took every `v3.`
    // (upstream #2660).
    let explicit: BTreeSet<&str> = specs
        .iter()
        .filter_map(|&(name, _)| name.filter(|name| !matches!(*name, "." | "_")))
        .collect();
    // A dot import (`. "pkg"`) binds no name of its own; it stays listed under
    // its last path element.
    let mut mappings: Vec<ImportMapping> = specs
        .iter()
        .filter_map(|&(name, source)| match name {
            Some(name) if name != "." => Some(mapping(name, source)),
            _ => {
                let last = source.rsplit('/').next().unwrap_or(source);
                (!explicit.contains(last)).then(|| mapping(last, source))
            }
        })
        .collect();
    let bound: BTreeSet<String> = mappings.iter().map(|m| m.local_name.clone()).collect();
    let mut assumed: Vec<(String, Vec<&str>)> = Vec::new();
    for &(name, source) in &specs {
        if name.is_some() {
            continue;
        }
        let assumed_name = go_assumed_package_name(source);
        if assumed_name.is_empty() || bound.contains(&assumed_name) {
            continue;
        }
        match assumed.iter_mut().find(|(name, _)| *name == assumed_name) {
            Some((_, sources)) => sources.push(source),
            None => assumed.push((assumed_name, vec![source])),
        }
    }
    // Two imports that assume one name can't both be that package.
    for (local_name, sources) in &assumed {
        if let [source] = sources.as_slice() {
            mappings.push(mapping(local_name, source));
        }
    }
    mappings
}

/// Where a Go file's imports end: at its first other top-level declaration, a
/// line opening with `func`, `type`, `var` or `const` outside a block comment
/// (upstream `goImportsEnd`).
fn go_imports_end(content: &str) -> usize {
    static DECL_RE: OnceLock<Regex> = OnceLock::new();
    let decl_re = DECL_RE
        .get_or_init(|| Regex::new(r"(?m)^(?:func|type|var|const)\b").expect("go declaration"));
    decl_re
        .find_iter(content)
        .map(|found| found.start())
        .find(|&at| {
            let open = content[..at].rfind("/*");
            let close = content[..at].rfind("*/");
            open.is_none() || close.is_some_and(|close| open < Some(close))
        })
        .unwrap_or(content.len())
}

/// The package name goimports assumes for an import path
/// (`ImportPathToAssumedName`, upstream `goAssumedPackageName`): its last
/// element that isn't a major version (`go.yaml.in/yaml/v3` → `yaml`), without
/// a `go-` prefix (`github.com/mattn/go-sqlite3` → `sqlite3`), cut where an
/// identifier can't go on (`gopkg.in/yaml.v3` → `yaml`).
fn go_assumed_package_name(import_path: &str) -> String {
    let elements: Vec<&str> = import_path.split('/').collect();
    let mut base = elements.last().copied().unwrap_or_default();
    let is_major_version = |element: &str| {
        element
            .strip_prefix('v')
            .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    };
    if elements.len() > 1 && is_major_version(base) {
        base = elements[elements.len() - 2];
    }
    let base = base.strip_prefix("go-").unwrap_or(base);
    base.chars()
        .take_while(|c| c.is_alphabetic() || c.is_numeric() || *c == '_')
        .collect()
}

/// `extractJavaImports` (`import-resolver.ts:826-853`): Java's `import
/// [static] <fqn>[.*];`, and Kotlin's `import <fqn> [as Alias]` with no `;`
/// (upstream #2196). A renaming import binds its alias to the imported name.
fn extract_java_imports(content: &str) -> Vec<ImportMapping> {
    static BLOCK_RE: OnceLock<Regex> = OnceLock::new();
    static LINE_RE: OnceLock<Regex> = OnceLock::new();
    static IMPORT_RE: OnceLock<Regex> = OnceLock::new();
    let block_re = BLOCK_RE.get_or_init(|| Regex::new(r"(?s)/\*.*?\*/").expect("java block"));
    let line_re = LINE_RE.get_or_init(|| Regex::new(r"//[^\n]*").expect("java line"));
    let import_re = IMPORT_RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*import\s+(static\s+)?([\w.]+(?:\.\*)?)(?:\s+as\s+(\w+))?\s*(?:;|$)")
            .expect("java import")
    });

    let no_block = block_re.replace_all(content, "");
    let stripped = line_re.replace_all(&no_block, "");
    let mut mappings = Vec::new();
    for caps in import_re.captures_iter(&stripped) {
        let fqn = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
        if fqn.ends_with(".*") {
            continue;
        }
        let exported_name = fqn.rsplit('.').next().unwrap_or(fqn);
        let local_name = caps.get(3).map_or(exported_name, |alias| alias.as_str());
        if local_name.is_empty() {
            continue;
        }
        mappings.push(ImportMapping {
            local_name: local_name.to_string(),
            exported_name: exported_name.to_string(),
            source: fqn.to_string(),
            is_default: false,
            is_namespace: false,
        });
    }
    mappings
}

/// `extractPHPImports` (`import-resolver.ts:858-878`).
fn extract_php_imports(content: &str) -> Vec<ImportMapping> {
    static USE_RE: OnceLock<Regex> = OnceLock::new();
    let use_re =
        USE_RE.get_or_init(|| Regex::new(r"use\s+([\w\\]+)(?:\s+as\s+(\w+))?;").expect("php use"));

    let mut mappings = Vec::new();
    for caps in use_re.captures_iter(content) {
        let full_path = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let alias = caps.get(2).map(|m| m.as_str());
        let class_name = full_path.rsplit('\\').next().unwrap_or(full_path);
        mappings.push(ImportMapping {
            local_name: alias.unwrap_or(class_name).to_string(),
            exported_name: class_name.to_string(),
            source: full_path.to_string(),
            is_default: false,
            is_namespace: false,
        });
    }
    mappings
}

/// `extractCppImports` (`import-resolver.ts:889-910`).
fn extract_cpp_imports(content: &str) -> Vec<ImportMapping> {
    static INC_RE: OnceLock<Regex> = OnceLock::new();
    static EXT_RE: OnceLock<Regex> = OnceLock::new();
    let inc_re = INC_RE.get_or_init(|| {
        Regex::new(r#"(?m)^\s*#\s*include\s+[<"]([^>"]+)[>"]"#).expect("cpp include")
    });
    let ext_re = EXT_RE
        .get_or_init(|| Regex::new(r"\.(h|hpp|hxx|hh|inl|ipp|cxx|cc|cpp)$").expect("cpp ext"));

    let mut mappings = Vec::new();
    for caps in inc_re.captures_iter(content) {
        let module_path = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let last = module_path.rsplit('/').next().unwrap_or(module_path);
        let basename = ext_re.replace(last, "").to_string();
        let local_name = if basename.is_empty() {
            module_path.to_string()
        } else {
            basename
        };
        mappings.push(ImportMapping {
            local_name,
            exported_name: "*".to_string(),
            source: module_path.to_string(),
            is_default: false,
            is_namespace: true,
        });
    }
    mappings
}

fn parse_as_alias(name: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"([A-Za-z_$][0-9A-Za-z_$]*)\s+as\s+([A-Za-z_$][0-9A-Za-z_$]*)")
            .expect("as-alias")
    });
    re.captures(name)
        .map(|c| (c[1].to_string(), c[2].to_string()))
}

/// `key: local` in a destructured `require` pattern, with JS identifiers
/// (`$` included, upstream's `[A-Za-z_$][\w$]*`).
fn parse_js_colon_alias(name: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"([A-Za-z_$][0-9A-Za-z_$]*)\s*:\s*([A-Za-z_$][0-9A-Za-z_$]*)")
            .expect("js colon alias")
    });
    re.captures(name)
        .map(|c| (c[1].to_string(), c[2].to_string()))
}

/// Strip JS line + block comments preserving strings (`stripJsComments`,
/// `import-resolver.ts:935-972`).
///
/// Walks bytes: every character it acts on (the three quotes, `\`, `/`, `*`
/// and `\n`) is ASCII, and no byte of a multi-byte UTF-8 character equals one,
/// so each removed comment starts and ends on a character boundary and the
/// result is the character-by-character scan's, without first copying the text
/// into a `Vec<char>` (W10-08).
pub(crate) fn strip_js_comments(content: &str) -> String {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out: Vec<u8> = Vec::with_capacity(n);
    let mut i = 0;
    let mut str_ch: Option<u8> = None;
    while i < n {
        let ch = bytes[i];
        if let Some(quote) = str_ch {
            out.push(ch);
            if ch == b'\\' && i + 1 < n {
                out.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if ch == quote {
                str_ch = None;
            }
            i += 1;
            continue;
        }
        if ch == b'"' || ch == b'\'' || ch == b'`' {
            str_ch = Some(ch);
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < n && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i += 2;
            // A space, not nothing: `A/**/as B` stays two words (upstream
            // `stripJsComments`).
            out.push(b' ');
            continue;
        }
        out.push(ch);
        i += 1;
    }
    String::from_utf8(out).expect("a removed comment starts and ends at an ASCII byte")
}

/// Bindings a Rust file's `use` declarations introduce, as `(local_name, path)`.
///
/// `extract_import_mappings` has no Rust arm, so Rust has no import-mapping
/// channel at all; this is the narrow one the locality gate needs. Handles nested
/// groups (`use a::{b, c::d}`), `as` aliases, and `self`; a glob (`use a::*`)
/// binds no nameable symbol and is skipped rather than guessed at.
///
/// A line that starts with `use` or `pub use` is read declaration by
/// declaration, as Rust reads them: each tree ends at its own `;`, the first
/// outside its braces, and a `use` right after that `;` is read on its own;
/// anything else after it ends the line's reading. A tree whose braces don't
/// pair, or whose groups nest deeper than `USE_TREE_MAX_DEPTH` (64), binds
/// nothing, and nothing after it on its line is read.
///
/// Paths are returned verbatim so the caller decides locality — this function has
/// no notion of in-repo.
pub fn extract_rust_use_bindings(content: &str) -> Vec<(String, String)> {
    #[cfg(test)]
    crate::rust_modules::tests::GATE_READS.with(|reads| reads.set(reads.get() + 1));
    let mut out = Vec::new();
    for raw in content.lines() {
        let mut line = raw.trim();
        while let Some(rest) = line
            .strip_prefix("pub use ")
            .or_else(|| line.strip_prefix("use "))
        {
            let Some((tree, after)) = split_rust_use_tree(rest) else {
                break;
            };
            let body = tree.trim();
            if !body.is_empty() {
                expand_rust_use_tree(&mut String::new(), body, &mut out);
            }
            let Some(after) = after else {
                break;
            };
            line = after.trim_start();
        }
    }
    out
}

/// The `use` tree `text` starts with, up to the `;` that ends it (the first
/// outside its braces), and what follows that `;`; the whole of `text` when
/// no `;` ends the tree. `None` when its braces don't pair: a `}` that closes
/// nothing, or a `{` left open; and when its groups nest deeper than
/// [`USE_TREE_MAX_DEPTH`], which [`expand_rust_use_tree`] would enter one
/// call deeper each.
fn split_rust_use_tree(text: &str) -> Option<(&str, Option<&str>)> {
    let mut depth = 0usize;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' if depth == USE_TREE_MAX_DEPTH => return None,
            b'{' => depth += 1,
            b'}' => depth = depth.checked_sub(1)?,
            b';' if depth == 0 => return Some((&text[..at], Some(&text[at + 1..]))),
            _ => {}
        }
    }
    (depth == 0).then_some((text, None))
}

/// The offset of the `}` that closes the `{` at `open` in `text`.
fn rust_use_group_close(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (at, byte) in text.bytes().enumerate().skip(open) {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// Expand one `use` tree body under `prefix`, appending each `(local_name, path)`,
/// and leave `prefix` as it was. Each group is one call deeper, so a tree
/// [`split_rust_use_tree`] gives takes at most [`USE_TREE_MAX_DEPTH`].
fn expand_rust_use_tree(prefix: &mut String, body: &str, out: &mut Vec<(String, String)>) {
    let body = body.trim();
    if body.is_empty() {
        return;
    }
    // A brace group splits into its members, each re-expanded under the prefix
    // that precedes the brace. The group is the tree's last part: one that
    // never closes, or a brace after its `}`, makes no tree, and binds
    // nothing.
    if let Some(open) = body.find('{') {
        let head = body[..open].trim().trim_end_matches("::").trim();
        let Some(close) = rust_use_group_close(body, open) else {
            return;
        };
        if body[close + 1..].contains(['{', '}']) {
            return;
        }
        let inner = &body[open + 1..close];
        let outer = prefix.len();
        push_rust_path(prefix, head);
        for member in split_top_level_commas(inner) {
            expand_rust_use_tree(prefix, &member, out);
        }
        prefix.truncate(outer);
        return;
    }
    if body.ends_with('*') {
        return;
    }
    let (path_part, alias) = match body.split_once(" as ") {
        Some((path, alias)) => (path.trim(), Some(alias.trim())),
        None => (body, None),
    };
    let full = join_rust_path(prefix, path_part);
    let last = full.rsplit("::").next().unwrap_or(&full);
    let local = match alias {
        Some(alias) => alias.to_string(),
        None if last == "self" => full
            .trim_end_matches("::self")
            .rsplit("::")
            .next()
            .unwrap_or("")
            .to_string(),
        None => last.to_string(),
    };
    if local.is_empty() || local == "self" {
        return;
    }
    out.push((local, full));
}

fn join_rust_path(prefix: &str, segment: &str) -> String {
    match (prefix.is_empty(), segment.is_empty()) {
        (true, _) => segment.to_string(),
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}::{segment}"),
    }
}

/// [`join_rust_path`] in place: `path` becomes the join of itself and
/// `segment`.
fn push_rust_path(path: &mut String, segment: &str) {
    if path.is_empty() {
        path.push_str(segment);
    } else if !segment.is_empty() {
        path.push_str("::");
        path.push_str(segment);
    }
}

/// Split a `use` group's members on commas that are not inside a nested brace.
fn split_top_level_commas(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut current = String::new();
    for ch in inner.chars() {
        match ch {
            '{' => {
                depth += 1;
                current.push(ch);
            }
            '}' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Is `reference`'s name bound by an import whose module lives OUTSIDE the
/// repository? (#1537/#1536)
///
/// Such a reference has no in-repo referent, so resolving it to a same-named
/// project symbol fabricates an edge — and a kind filter cannot catch it, because
/// the fabricated target is often a legal kind (a `function` for an `imports`
/// ref, a `type_alias` for a supertype).
///
/// Two oracles only, each one its language cannot be wrong about:
/// - the JS specifier family, via [`is_out_of_repo_js_import`], which
///   understands tsconfig path aliases and workspace packages; and
/// - Rust `use`, restricted to [`RUST_OUT_OF_REPO_ROOTS`], with the escape that a
///   path walking to a real file is local.
///
/// Every other language returns `false` and resolves exactly as before: JVM and
/// Python use dedicated FQN/module matchers rather than `resolve_import_path`, so
/// there is no oracle here that could be trusted.
pub fn is_bound_to_out_of_repo_module(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let head = reference
        .reference_name
        .split(['.', ':'])
        .next()
        .unwrap_or(&reference.reference_name);
    if head.is_empty() {
        return false;
    }

    if is_js_specifier_language(reference.language) {
        let bound = context
            .get_import_mappings(&reference.file_path, reference.language)
            .into_iter()
            .filter(|m| m.local_name == head)
            .any(|m| {
                is_out_of_repo_js_import(
                    &m.source,
                    &reference.file_path,
                    reference.language,
                    context,
                )
            });
        // So does a barrel's `export { name } from 'pkg'`: its `imports`
        // reference names the package's export (upstream #2685).
        return bound
            || (reference.reference_kind == codegraph_core::types::EdgeKind::Imports
                && re_export_source(head, reference, context).is_some_and(|source| {
                    is_out_of_repo_js_import(
                        &source,
                        &reference.file_path,
                        reference.language,
                        context,
                    )
                }));
    }

    if reference.language == Language::Rust {
        // The file's bindings, read once for it: each distinct path that
        // binds the head, as a read of its `use` lines per reference finds.
        if let Some(facts) = context.source_facts(&reference.file_path) {
            return facts
                .rust_use_paths(head)
                .iter()
                .any(|path| rust_use_path_is_out_of_repo(path, reference, context));
        }
        let Some(content) = context.read_file(&reference.file_path) else {
            return false;
        };
        return extract_rust_use_bindings(&content)
            .into_iter()
            .filter(|(local, _)| local == head)
            .any(|(_, path)| rust_use_path_is_out_of_repo(&path, reference, context));
    }

    false
}

/// Does a JS-family import of `source` from `from_file` name a module outside
/// the repository? A path alias makes it the project's only when it maps the
/// import to a file the index holds (upstream #2437). Matching the alias's
/// prefix is not enough: a catch-all `"*": ["./typings/*"]` matches every
/// package. Nor is a path that exists on disk: an alias can land in
/// `node_modules`, or on a directory.
fn is_out_of_repo_js_import(
    source: &str,
    from_file: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> bool {
    is_external_import_with(source, language, context, false)
        && !resolve_import_path(source, from_file, language, context)
            .is_some_and(|resolved| context.is_indexed_file(&resolved))
}

/// Does a JS-family import of `source`, written in `from_file`, name a module
/// outside the repository (upstream #2120 `isOutOfRepoImport`, #2128)? A
/// package that is not a relative path, a path alias onto an indexed file or
/// a workspace member, and that the file's package.json chain or Deno import
/// map declares, or a Node built-in, a runtime scheme or a framework's
/// virtual module ([`crate::package_manifests`]): an alias the resolver does
/// not follow (`$lib/…`, `~/…`) and the repository's own package stay the
/// project's. Every other language answers `false`.
pub fn is_out_of_repo_import(
    source: &str,
    from_file: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> bool {
    is_js_specifier_language(language)
        && is_out_of_repo_js_import(source, from_file, language, context)
        && crate::package_manifests::is_declared_outside_package(source, from_file, context)
}

/// Does a Rust `use` path name a crate outside the repository?
///
/// True only for a [`RUST_OUT_OF_REPO_ROOTS`] root, and even then not when the
/// path walks to a real project file — a project module legitimately named `core`
/// must keep resolving.
fn rust_use_path_is_out_of_repo(
    path: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let segments: Vec<&str> = path.split("::").filter(|s| !s.is_empty()).collect();
    let Some(root) = segments.first() else {
        return false;
    };
    if !RUST_OUT_OF_REPO_ROOTS.contains(root) {
        return false;
    }
    if segments.len() >= 2 {
        let module_segments = &segments[..segments.len() - 1];
        if resolve_rust_module_file(module_segments, &reference.file_path, context).is_some() {
            return false;
        }
    }
    true
}

/// A JavaScript identifier without escapes: an `ID_Start` letter, `$` or
/// `_`, then `ID_Continue`, `$`, ZWNJ or ZWJ. Upstream's `[A-Za-z_$][\w$]*`
/// (#2378, #2384) is its ASCII subset; the `\w+` the local alias forms read
/// before took the Unicode letters but not `$`, so `export default items$;`
/// bound nothing.
const JS_IDENTIFIER: &str = r"[\p{ID_Start}_$][\p{ID_Continue}$\x{200C}\x{200D}]*";

/// Extract JS/TS cross-file re-exports and explicit local export aliases
/// (`extractReExports`, `import-resolver.ts:989-1042`), ArkTS's too (upstream
/// #1186, `b635dd46` 1443).
pub fn extract_re_exports(content: &str, language: Language) -> Vec<ReExport> {
    if !matches!(
        language,
        Language::TypeScript
            | Language::JavaScript
            | Language::Tsx
            | Language::Jsx
            | Language::ArkTs
    ) {
        return Vec::new();
    }
    let cleaned = strip_js_comments(content);
    let mut out = Vec::new();

    static LOCAL_CONST_RE: OnceLock<Regex> = OnceLock::new();
    static LOCAL_NAMED_RE: OnceLock<Regex> = OnceLock::new();
    static LOCAL_DEFAULT_RE: OnceLock<Regex> = OnceLock::new();
    let local_const_re = LOCAL_CONST_RE.get_or_init(|| {
        Regex::new(&format!(
            r"(?m)\bexport[ \t]+const[ \t]+({JS_IDENTIFIER})[ \t]*=[ \t]*({JS_IDENTIFIER})[ \t]*(?:;[ \t]*)?$"
        ))
        .expect("local const export alias")
    });
    let local_named_re = LOCAL_NAMED_RE.get_or_init(|| {
        Regex::new(r"(?m)\bexport[ \t]*\{([^}]+)\}[ \t]*;?[ \t]*$")
            .expect("local named export alias")
    });
    let local_default_re = LOCAL_DEFAULT_RE.get_or_init(|| {
        Regex::new(&format!(
            r"(?m)\bexport[ \t]+default[ \t]+({JS_IDENTIFIER})[ \t]*;?[ \t]*$"
        ))
        .expect("local default export alias")
    });

    // `export [type] * from '…'`; `export * as ns from '…'` (or `as "ns"`)
    // exports `ns` alone (upstream #2192); then `export [type] { … } from
    // '…'`, each specifier read as an import's is, its list's comments
    // stripped again where the file-wide pass lost its place (a JSX
    // `Don't`). Read by `js_specifiers`, as upstream's two regexes read them.
    for re_export in crate::js_specifiers::es_re_exports(&cleaned) {
        match re_export {
            crate::js_specifiers::EsReExport::Star {
                namespace: Some(namespace),
                source,
            } => out.push(ReExport::Namespace {
                exported_name: namespace,
                source: source.to_string(),
            }),
            crate::js_specifiers::EsReExport::Star {
                namespace: None,
                source,
            } => out.push(ReExport::Wildcard {
                source: source.to_string(),
            }),
            crate::js_specifiers::EsReExport::Named { list, source } => {
                let list = crate::js_specifiers::specifier_list(list, false);
                for raw in crate::js_specifiers::split_specifier_list(&list) {
                    if let Some((imported, local)) = crate::js_specifiers::parse_specifier(raw) {
                        out.push(ReExport::Named {
                            exported_name: local,
                            original_name: imported,
                            source: source.to_string(),
                        });
                    }
                }
            }
        }
    }

    for caps in local_const_re.captures_iter(&cleaned) {
        out.push(ReExport::LocalAlias {
            exported_name: caps[1].to_string(),
            original_name: caps[2].to_string(),
        });
    }

    for caps in local_named_re.captures_iter(&cleaned) {
        for raw in caps[1].split(',') {
            let item = raw.trim();
            if let Some((original_name, exported_name)) = parse_as_alias(item) {
                out.push(ReExport::LocalAlias {
                    exported_name,
                    original_name,
                });
            } else if is_word(item) {
                out.push(ReExport::LocalAlias {
                    exported_name: item.to_string(),
                    original_name: item.to_string(),
                });
            }
        }
    }

    for caps in local_default_re.captures_iter(&cleaned) {
        out.push(ReExport::LocalAlias {
            exported_name: "default".to_string(),
            original_name: caps[1].to_string(),
        });
    }

    // CommonJS (upstream #2189): `exports.setCharset = function setCharset(…)`,
    // `module.exports.x = impl`, a named class expression, `exports.Router =
    // class Router {…}` (upstream #2499), and `module.exports = { parse,
    // format: formatDate }`.
    static CJS_MEMBER_RE: OnceLock<Regex> = OnceLock::new();
    static CJS_OBJECT_RE: OnceLock<Regex> = OnceLock::new();
    static CJS_ENTRY_RE: OnceLock<Regex> = OnceLock::new();
    let cjs_member_re = CJS_MEMBER_RE.get_or_init(|| {
        Regex::new(
            r"(?m)^[ \t]*(?:module\.)?exports\.([A-Za-z_$][0-9A-Za-z_$]*)\s*=\s*(?:(?:async\s+)?function\s*\*?\s*([A-Za-z_$][0-9A-Za-z_$]*)\s*\(|class\s+([A-Za-z_$][0-9A-Za-z_$]*)|([A-Za-z_$][0-9A-Za-z_$]*)\s*;?[ \t]*$)",
        )
        .expect("commonjs member export")
    });
    let cjs_object_re = CJS_OBJECT_RE.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*module\.exports\s*=\s*\{([^{}]*)\}")
            .expect("commonjs object export")
    });
    let cjs_entry_re = CJS_ENTRY_RE.get_or_init(|| {
        Regex::new(r"^\s*([A-Za-z_$][0-9A-Za-z_$]*)\s*(?::\s*([A-Za-z_$][0-9A-Za-z_$]*)\s*)?$")
            .expect("commonjs object entry")
    });
    for caps in cjs_member_re.captures_iter(content) {
        // `class extends Base` names no class.
        if caps.get(3).is_some_and(|name| name.as_str() == "extends") {
            continue;
        }
        let local = caps.get(2).or_else(|| caps.get(3)).or_else(|| caps.get(4));
        if let Some(local) = local {
            out.push(ReExport::CommonJsAlias {
                exported_name: caps[1].to_string(),
                original_name: local.as_str().to_string(),
            });
        }
    }
    for caps in cjs_object_re.captures_iter(content) {
        for raw in caps[1].split(',') {
            if let Some(entry) = cjs_entry_re.captures(raw) {
                let exported = entry[1].to_string();
                let local = entry
                    .get(2)
                    .map_or_else(|| exported.clone(), |m| m.as_str().to_string());
                out.push(ReExport::CommonJsAlias {
                    exported_name: exported,
                    original_name: local,
                });
            }
        }
    }

    out
}

/// A JS identifier: `[A-Za-z_$][0-9A-Za-z_$]*` (upstream #2378).
fn is_word(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Resolve a JVM (Java/Kotlin) FQN import via the qualifiedName index
/// (`resolveJvmImport`, `import-resolver.ts:1056-1088`).
pub fn resolve_jvm_import(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind != codegraph_core::types::EdgeKind::Imports {
        return None;
    }
    if !matches!(reference.language, Language::Java | Language::Kotlin) {
        return None;
    }

    let fqn = &reference.reference_name;
    let last_dot = fqn.rfind('.')?;
    if last_dot == 0 {
        return None;
    }
    let pkg = &fqn[..last_dot];
    let sym = &fqn[last_dot + 1..];
    if sym == "*" {
        return None;
    }

    let candidates = context.get_nodes_by_qualified_name_shared(&format!("{pkg}::{sym}"));
    if candidates.is_empty() {
        return None;
    }

    let best = if candidates.len() == 1 {
        candidates[0].as_ref().clone()
    } else {
        pick_closest_jvm_candidate(&candidates, &reference.file_path)
    };
    Some(ResolvedRef::new(
        reference.clone(),
        best.id,
        0.95,
        ResolvedBy::Import,
    ))
}

/// `pickClosestJvmCandidate` (`import-resolver.ts:1096-1119`).
fn pick_closest_jvm_candidate(candidates: &[Arc<Node>], from_path: &str) -> Node {
    let from_dirs: Vec<&str> = drop_last_segment(from_path);
    let shared_prefix = |p: &str| -> usize {
        let d = drop_last_segment(p);
        let mut shared = 0;
        for i in 0..from_dirs.len().min(d.len()) {
            if from_dirs[i] == d[i] {
                shared += 1;
            } else {
                break;
            }
        }
        shared
    };
    let is_expect = |n: &Node| -> bool { n.decorators.iter().any(|d| d == "expect") };

    let mut best = Arc::clone(&candidates[0]);
    let mut best_prox = shared_prefix(&best.file_path);
    for c in &candidates[1..] {
        let prox = shared_prefix(&c.file_path);
        if prox > best_prox || (prox == best_prox && is_expect(c) && !is_expect(&best)) {
            best = Arc::clone(c);
            best_prox = prox;
        }
    }
    best.as_ref().clone()
}

fn drop_last_segment(path: &str) -> Vec<&str> {
    let segs: Vec<&str> = path.split('/').collect();
    if segs.is_empty() {
        Vec::new()
    } else {
        segs[..segs.len() - 1].to_vec()
    }
}

/// The qualified name (`App\Fields::FirstName`) of the class a PHP class
/// name written with a namespace in it (`Field\FirstName`, `\Ns\X`) names at
/// `reference`, read as PHP reads it: a leading `\` makes it absolute;
/// otherwise a first segment a `use` imports is replaced by what it imports,
/// and any other name is relative to the namespace the reference is in.
pub(crate) fn php_qualified_class_qn(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> String {
    let fqn = if let Some(rooted) = name.strip_prefix('\\') {
        rooted.to_string()
    } else {
        let head = name.split('\\').next().unwrap_or(name);
        match context
            .get_import_mappings(&reference.file_path, reference.language)
            .into_iter()
            .find(|import| import.local_name == head)
        {
            Some(import) => format!(
                "{}{}",
                import.source.trim_start_matches('\\'),
                &name[head.len()..]
            ),
            // `namespace App;` applies until the next namespace statement.
            None => match context
                .get_nodes_in_file_shared(&reference.file_path)
                .into_iter()
                .filter(|node| {
                    node.kind == NodeKind::Namespace && node.start_line <= reference.line
                })
                .max_by(|a, b| {
                    (a.start_line, a.start_column, &b.id).cmp(&(
                        b.start_line,
                        b.start_column,
                        &a.id,
                    ))
                }) {
                Some(namespace) => format!("{}\\{name}", namespace.qualified_name),
                None => name.to_string(),
            },
        }
    };
    match fqn.rsplit_once('\\') {
        Some((namespace, last)) => format!("{namespace}::{last}"),
        None => fqn,
    }
}

/// A PHP class written with a namespace in it (upstream
/// `resolvePhpQualifiedClassRef`, #2256 / #2286). `use App\Fields as Field;`
/// aliases a namespace, so `new Field\FirstName()`, `extends Field\Base` and
/// `Field\FirstName::make()` all name `App\Fields\FirstName`. PHP reads a
/// qualified name one way: a leading `\` makes it absolute; otherwise a first
/// segment a `use` imports is replaced by what it imports, and any other name
/// is relative to the current namespace. `None` when the ref is not a
/// qualified class name (or names a method the class inherits); `Some(None)`
/// when it is but no single project class has that name, so it lives outside
/// the project and the name fallbacks must not guess. KEEP-RUST: a static
/// call is recorded as written (`Field\FirstName.make`), the other class
/// name refs by their last segment, whose written name is read back from the
/// source ([`crate::php_scope::php_written_class_name`]).
pub(crate) fn resolve_php_qualified_class_ref(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Php {
        return None;
    }
    let (name, member) = if reference.reference_kind == codegraph_core::types::EdgeKind::Calls {
        // A static call on the class: `Field\FirstName::make()` is written
        // `Field\FirstName.make`.
        static CALL: OnceLock<Regex> = OnceLock::new();
        let call = CALL
            .get_or_init(|| {
                Regex::new(r"^(.*\\[^\\.:]+)(?:\.|::)([0-9A-Za-z_]+)$").expect("php qualified call")
            })
            .captures(&reference.reference_name)?;
        (call[1].to_string(), Some(call[2].to_string()))
    } else {
        (
            crate::php_scope::php_written_class_name(reference, context)?,
            None,
        )
    };
    if !name.contains('\\') {
        return None;
    }
    let qualified_name = php_qualified_class_qn(&name, reference, context);
    let classes: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&qualified_name)
        .into_iter()
        .filter(|node| node.language == Language::Php && is_static_member_container(node.kind))
        .collect();
    // A type mention can name something other than a class (a namespaced
    // constant or function), so it keeps the ordinary strategies.
    let [owner] = classes.as_slice() else {
        return (reference.reference_kind != codegraph_core::types::EdgeKind::References)
            .then_some(None);
    };
    let Some(member) = member else {
        return Some(Some(ResolvedRef::new(
            reference.clone(),
            owner.id.clone(),
            0.95,
            ResolvedBy::Import,
        )));
    };
    let methods: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&format!("{}::{member}", owner.qualified_name))
        .into_iter()
        .filter(|node| {
            node.language == Language::Php
                && node.kind == NodeKind::Method
                && node.file_path == owner.file_path
        })
        .collect();
    // A method the class inherits is left to the strategies that walk
    // supertypes.
    let [method] = methods.as_slice() else {
        return None;
    };
    Some(Some(ResolvedRef::new(
        reference.clone(),
        method.id.clone(),
        0.95,
        ResolvedBy::Import,
    )))
}

/// Resolve a PHP scoped call through the exact class namespace named by its
/// local `use` binding.
///
/// The extractor encodes both `Alias::method()` and `$Alias->method()` as
/// `Alias.method`. The source-position check keeps PHP's class and variable
/// namespaces separate: a leading `$` is an instance receiver and remains
/// eligible for local type inference. Otherwise an import mapping claims the
/// call even when its class or member is unavailable, preventing unrelated
/// name-matching fallbacks from manufacturing an edge (#1545).
pub(crate) fn resolve_php_imported_static_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> PhpImportedStaticCallResolution {
    if reference.language != Language::Php
        || reference.reference_kind != codegraph_core::types::EdgeKind::Calls
    {
        return PhpImportedStaticCallResolution::NotApplicable;
    }

    let Some((receiver, member)) = reference.reference_name.split_once('.') else {
        return PhpImportedStaticCallResolution::NotApplicable;
    };
    if receiver.is_empty()
        || member.is_empty()
        || member.contains('.')
        || !receiver.chars().all(|c| c == '_' || c.is_alphanumeric())
        || !member.chars().all(|c| c == '_' || c.is_alphanumeric())
    {
        return PhpImportedStaticCallResolution::NotApplicable;
    }

    let Some(import) = context
        .get_import_mappings(&reference.file_path, reference.language)
        .into_iter()
        .find(|import| import.local_name == receiver)
    else {
        return PhpImportedStaticCallResolution::NotApplicable;
    };

    // Tree-sitter columns are byte offsets. Checking the byte directly avoids
    // slicing a UTF-8 line at a potentially non-character boundary.
    let is_variable_receiver = context.read_file(&reference.file_path).and_then(|source| {
        source
            .lines()
            .nth((reference.line.max(1) - 1) as usize)
            .and_then(|line| line.as_bytes().get(reference.column.max(0) as usize))
            .copied()
    }) == Some(b'$');
    if is_variable_receiver {
        return PhpImportedStaticCallResolution::NotApplicable;
    }

    let imported_fqn = import.source.trim_start_matches('\\');
    let owner_qualified = imported_fqn.rsplit_once('\\').map_or_else(
        || imported_fqn.to_string(),
        |(namespace, name)| format!("{namespace}::{name}"),
    );
    let owners: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&owner_qualified)
        .into_iter()
        .filter(|node| node.language == Language::Php && is_static_member_container(node.kind))
        .collect();
    let [owner] = owners.as_slice() else {
        return PhpImportedStaticCallResolution::Claimed(None);
    };

    let member_qualified = format!("{}::{member}", owner.qualified_name);
    let methods: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&member_qualified)
        .into_iter()
        .filter(|node| {
            node.language == Language::Php
                && node.kind == NodeKind::Method
                && node.file_path == owner.file_path
        })
        .collect();
    let [method] = methods.as_slice() else {
        return PhpImportedStaticCallResolution::Claimed(None);
    };

    PhpImportedStaticCallResolution::Claimed(Some(ResolvedRef::new(
        reference.clone(),
        method.id.clone(),
        0.95,
        ResolvedBy::Import,
    )))
}

/// Resolve a reference using import mappings (`resolveViaImport`,
/// `import-resolver.ts:1121-1309`).
///
/// NOTE: Go cross-package, Python module-member/absolute-module, Rust path, and
/// Lua require resolution (import-resolver.ts:1202-1253) are language-specific
/// import refinements layered on the same `findExportedSymbol` core; the v1 port
/// implements the JS/TS/JVM/PHP/C-C++ paths that the golden mini exercises plus
/// the generic import-mapping + re-export chase. The remaining per-language
/// import refinements are documented in `KNOWN_DIFFS.md`.
pub fn resolve_via_import(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // #2263 — a JS/TS module path (`import './polyfills'`, the module of
    // `import x from '../lib/a'`) names a FILE, found the way the runtime finds
    // it: extensions, `index` files, path aliases.
    if is_js_module_ref(reference, context)
        && let Some(file) = resolve_import_path(
            &reference.reference_name,
            &reference.file_path,
            reference.language,
            context,
        )
        && file != reference.file_path
        // The file's own node, read by its path: an import that names a
        // manual mock's path (`import x from './__mocks__/uuid'` in a setup
        // file) links the mock, which the mockless view's lookups by name
        // leave out (upstream #2790).
        && let Some(file_node) = context
            .get_nodes_in_file_shared(&file)
            .into_iter()
            .find(|n| n.kind == NodeKind::File)
    {
        return Some(ResolvedRef::new(
            reference.clone(),
            file_node.id.clone(),
            0.9,
            ResolvedBy::Import,
        ));
    }
    // A Dart `import` / `export` URI names a library file, and a `part` URI
    // one of the library's own files: `package:app/x.dart` is app's
    // lib/x.dart, any other path is from the file the directive is in
    // (upstream #2388, #2391).
    if is_dart_import_ref(reference) {
        let file = crate::dart_libraries::dart_directive_file(
            &reference.file_path,
            &reference.reference_name,
            context,
        )?;
        if file == reference.file_path {
            return None;
        }
        let file_node = context
            .get_nodes_in_file_shared(&file)
            .into_iter()
            .find(|n| n.kind == NodeKind::File)?;
        return Some(ResolvedRef::new(
            reference.clone(),
            file_node.id.clone(),
            0.9,
            ResolvedBy::Import,
        ));
    }
    // C/C++ #include → file→file edge (import-resolver.ts:1132-1164).
    if matches!(reference.language, Language::C | Language::Cpp)
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
    {
        let from_dir = pathutil::dirname(&reference.file_path);
        let sibling_path = pathutil::normalize(&if from_dir.is_empty() {
            reference.reference_name.clone()
        } else {
            format!("{from_dir}/{}", reference.reference_name)
        });
        let sibling_base = pathutil::basename(&sibling_path);
        if let Some(sibling) = context
            .get_nodes_by_name_shared(sibling_base)
            .into_iter()
            .find(|n| n.kind == NodeKind::File && n.file_path == sibling_path)
        {
            return Some(ResolvedRef::new(
                reference.clone(),
                sibling.id.clone(),
                0.92,
                ResolvedBy::Import,
            ));
        }
        let resolved_path = resolve_import_path(
            &reference.reference_name,
            &reference.file_path,
            reference.language,
            context,
        )?;
        let basename = pathutil::basename(&resolved_path);
        if let Some(file_node) = context
            .get_nodes_by_name_shared(basename)
            .into_iter()
            .find(|n| n.kind == NodeKind::File && n.file_path == resolved_path)
        {
            return Some(ResolvedRef::new(
                reference.clone(),
                file_node.id.clone(),
                0.9,
                ResolvedBy::Import,
            ));
        }
        return None;
    }

    // PHP include/require → file→file edge (import-resolver.ts:1173-1194).
    if is_php_include_path_ref(reference) {
        if let Some(resolved_path) =
            resolve_php_include_path(&reference.reference_name, &reference.file_path, context)
        {
            let basename = pathutil::basename(&resolved_path);
            if let Some(file_node) = context
                .get_nodes_by_name_shared(basename)
                .into_iter()
                .find(|n| n.kind == NodeKind::File && n.file_path == resolved_path)
            {
                return Some(ResolvedRef::new(
                    reference.clone(),
                    file_node.id.clone(),
                    0.9,
                    ResolvedBy::Import,
                ));
            }
        }
        return None;
    }

    // A Nix path import names a file, the indexed one its path resolves to,
    // or nothing: never a symbol by its name (upstream #1190).
    if is_nix_path_import_ref(reference) {
        let resolved_path = resolve_import_path(
            &reference.reference_name,
            &reference.file_path,
            reference.language,
            context,
        )?;
        let basename = pathutil::basename(&resolved_path);
        let file_node = context
            .get_nodes_by_name_shared(basename)
            .into_iter()
            .find(|n| n.kind == NodeKind::File && n.file_path == resolved_path)?;
        return Some(ResolvedRef::new(
            reference.clone(),
            file_node.id.clone(),
            0.9,
            ResolvedBy::Import,
        ));
    }

    let imports = context.get_import_mappings_shared(&reference.file_path, reference.language);
    if imports.is_empty() && !context.is_file_readable(&reference.file_path) {
        return None;
    }

    // Go cross-package calls: `pkga.FuncX(...)` → import `…/pkga` maps to a
    // package DIRECTORY; the generic file-lookup below can't follow that
    // (import-resolver.ts:1205-1211, issue #388).
    if reference.language == Language::Go {
        if let Some(go_result) = resolve_go_cross_package_reference(reference, &imports, context) {
            return Some(go_result);
        }
    }

    // Java / Kotlin imported-reference disambiguation (import-resolver.ts:1217-1220).
    if matches!(reference.language, Language::Java | Language::Kotlin) {
        if let Some(java_result) = resolve_java_imported_reference(reference, &imports, context) {
            return Some(java_result);
        }
    }

    // Python qualified access through an imported MODULE (`certs.where()` after
    // `from . import certs`), and absolute dotted module import
    // (`import pkg.mod`) (import-resolver.ts:1226-1238).
    if reference.language == Language::Python {
        // The module a statement names is the file it names, or nothing
        // (upstream #2823): never the generic loop's guess through another
        // binding of its name.
        if crate::python_module_refs::is_statement_module_ref(reference, context) {
            return crate::python_module_refs::resolve_statement_module(reference, context);
        }
        let py_module = lookup_python_module_member(reference, &imports, context);
        if let Some(py_result) = py_module.resolved {
            return Some(py_result);
        }
        if py_module.claimed {
            return None;
        }
        if let Some(py_member) = resolve_python_from_import_member(reference, &imports, context) {
            return Some(py_member);
        }
        if let Some(py_mod) = resolve_python_absolute_module(reference, context) {
            return Some(py_mod);
        }
    }

    // Rust qualified path: resolve the module prefix of `crate::m::Item` /
    // `self::sub::Item` / `super::m::func` to a file, then find the leaf symbol
    // (import-resolver.ts:1243-1248).
    if reference.language == Language::Rust && reference.reference_name.contains("::") {
        if let Some(rust_result) = resolve_rust_path_reference(reference, context) {
            return Some(rust_result);
        }
    }

    // Lua / Luau `require(...)` dotted module path → module file
    // (import-resolver.ts:1253-1256).
    if matches!(reference.language, Language::Lua | Language::Luau)
        && reference.reference_kind == codegraph_core::types::EdgeKind::Imports
    {
        if let Some(lua_result) = resolve_lua_require(reference, context) {
            return Some(lua_result);
        }
    }

    // Whole-module / namespace imports → file→file edge (import-resolver.ts:1260-1269),
    // ArkTS's too (upstream #1186, `b635dd46` 1925-1929).
    if matches!(
        reference.language,
        Language::Python
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
    ) {
        if let Some(module_file) = resolve_module_import_to_file(reference, &imports, context) {
            return Some(module_file);
        }
    }

    // Kotlin's `import app.model.Outer.Inner as Made`: `Made.create()` is the
    // aliased class's member, found by its FQN; nothing else binds the alias
    // (upstream #2196).
    if reference.language == Language::Kotlin
        && reference.reference_kind != codegraph_core::types::EdgeKind::Imports
    {
        if let Some(aliased) = resolve_jvm_alias(reference, &imports, context) {
            return Some(aliased);
        }
    }

    // Generic: reference name matches an import (import-resolver.ts:1272-1306).
    for imp in imports.iter() {
        if imp.local_name == reference.reference_name
            || reference
                .reference_name
                .starts_with(&format!("{}.", imp.local_name))
        {
            // Named Python imports need the same absolute-module lookup as
            // namespace imports, including aliases used as receiver types
            // (upstream #1820).
            let resolved_path = resolve_import_path(
                &imp.source,
                &reference.file_path,
                reference.language,
                context,
            )
            .or_else(|| {
                (reference.language == Language::Python)
                    .then(|| find_python_module_file(&imp.source, context, &reference.file_path))
                    .flatten()
            });
            if let Some(resolved_path) = resolved_path {
                let exported_name = if imp.is_default {
                    "default".to_string()
                } else {
                    imp.exported_name.clone()
                };
                let member_name = if imp.is_namespace {
                    Some(
                        reference
                            .reference_name
                            .replacen(&format!("{}.", imp.local_name), "", 1),
                    )
                } else {
                    None
                };

                // Python symbols are never marked exported; a named import
                // names the module's own top-level definition (#1820), or
                // one it re-exports (#2247).
                let python_symbol = |name: &str| {
                    python_module_symbol(&resolved_path, name, context)
                        .map(|node| node.as_ref().clone())
                };
                let wanted_python_name =
                    member_name.clone().unwrap_or_else(|| exported_name.clone());
                let found = find_exported_symbol(
                    &resolved_path,
                    &Want {
                        is_default: imp.is_default,
                        is_namespace: imp.is_namespace,
                        exported_name,
                        member_name,
                        stated_default: false,
                    },
                    reference.language,
                    context,
                    &mut BTreeSet::new(),
                    0,
                )
                .or_else(|| {
                    (reference.language == Language::Python)
                        .then(|| python_symbol(&wanted_python_name))
                        .flatten()
                });
                // A name the module exports as a module namespace, `export *
                // as ns from './m'` or zod's `import * as z from
                // './external.js'; export { z }`, is that module, as `import *
                // as` of it is (upstream #2951, #3353): `z.ipv4()` is what the
                // module exports as `ipv4` and nothing else, and the import
                // itself links the module's file.
                if found.is_none()
                    && !imp.is_namespace
                    && !imp.is_default
                    && is_js_specifier_language(reference.language)
                    && let Some(namespace) = namespace_export_module(
                        &resolved_path,
                        &imp.exported_name,
                        reference.language,
                        context,
                        0,
                        &mut BTreeSet::new(),
                    )
                {
                    let prefix = format!("{}.", imp.local_name);
                    if let Some(member) = reference.reference_name.strip_prefix(&prefix) {
                        if let Some(target) = find_exported_symbol(
                            &namespace,
                            &Want {
                                is_default: false,
                                is_namespace: true,
                                exported_name: member
                                    .split('.')
                                    .next()
                                    .unwrap_or(member)
                                    .to_string(),
                                member_name: Some(member.to_string()),
                                stated_default: false,
                            },
                            reference.language,
                            context,
                            &mut BTreeSet::new(),
                            0,
                        ) {
                            return Some(ResolvedRef::new(
                                reference.clone(),
                                target.id,
                                0.9,
                                ResolvedBy::Import,
                            ));
                        }
                    } else if reference.reference_kind == codegraph_core::types::EdgeKind::Imports
                        && let Some(file_node) = context
                            .get_nodes_in_file_shared(&namespace)
                            .into_iter()
                            .find(|n| n.kind == NodeKind::File)
                    {
                        return Some(ResolvedRef::new(
                            reference.clone(),
                            file_node.id.clone(),
                            0.9,
                            ResolvedBy::Import,
                        ));
                    }
                    continue;
                }
                if let Some(target_node) = found {
                    // `Foo.bar()` on a NAMED class import resolves the receiver to the
                    // class container; descend to the static member so the edge stays a
                    // `calls`/etc. to `method:bar` rather than mislinking to the class
                    // (which `create_edges` would then mis-promote to `instantiates`).
                    // Ports import-resolver.ts:1298-1316 (upstream f7441f21 / #825).
                    if !imp.is_namespace {
                        if matches!(target_node.kind, NodeKind::Constant | NodeKind::Variable) {
                            let prefix = format!("{}.", imp.local_name);
                            if let Some(member) = reference
                                .reference_name
                                .strip_prefix(&prefix)
                                .and_then(|tail| tail.split('.').next())
                                .filter(|member| !member.is_empty())
                            {
                                if let Some(literal_member) = resolve_object_literal_member(
                                    &target_node,
                                    member,
                                    reference,
                                    context,
                                    0.9,
                                    ResolvedBy::Import,
                                ) {
                                    return Some(literal_member);
                                }
                                // `{ getUser }` / `{ getUser: fetchUser }`: the
                                // member names a binding of the literal's file
                                // (#1932).
                                if let Some(bound) =
                                    crate::object_literal::resolve_object_literal_binding(
                                        &target_node,
                                        member,
                                        reference,
                                        context,
                                    )
                                {
                                    return Some(ResolvedRef {
                                        confidence: 0.9,
                                        resolved_by: ResolvedBy::Import,
                                        ..bound
                                    });
                                }
                            }
                        }
                        // An imported VALUE called through a member —
                        // `reproStore.notifyJoinGuildStatus()` after
                        // `import { reproStore } from './store'`. Linking the
                        // CALL to the constant hides the real callee, so
                        // `callers <method>` misses every cross-file use
                        // (#1292 / upstream 2ec877b).
                        if let Some(instance_member) = resolve_imported_instance_member(
                            &target_node,
                            reference,
                            &imp.local_name,
                            context,
                        ) {
                            return Some(instance_member);
                        }
                    }
                    // Nor is a member of a FUNCTION imported by name a call
                    // of the function: `stream.onAbort()` after `import {
                    // stream } from './streaming'` reads a property of the
                    // function object (upstream #3345), which a namespace
                    // merged with the function may declare. `fn.call(…)` and
                    // `fn.apply(…)` run it, and `fn.bind(…)` hands it on.
                    if !imp.is_namespace
                        && !imp.is_default
                        && target_node.kind == NodeKind::Function
                        && is_esm_import_language(reference.language)
                        && let Some(member) = reference
                            .reference_name
                            .strip_prefix(imp.local_name.as_str())
                            .and_then(|rest| rest.strip_prefix('.'))
                        && !matches!(member, "call" | "apply" | "bind")
                    {
                        if let Some(merged) = merged_namespace_member(&target_node, member, context)
                        {
                            return Some(ResolvedRef::new(
                                reference.clone(),
                                merged.id.clone(),
                                0.9,
                                ResolvedBy::Import,
                            ));
                        }
                        continue;
                    }
                    let member_access = !imp.is_namespace
                        && reference
                            .reference_name
                            .starts_with(&format!("{}.", imp.local_name));
                    let resolved_target = if !imp.is_namespace {
                        match resolve_static_member(
                            &target_node,
                            reference,
                            &imp.local_name,
                            context,
                        ) {
                            Some(member) => member,
                            // Finding a named Python import proves the receiver
                            // exists, not its requested attribute: `task.delay()`
                            // enqueues work, it does not call the task function.
                            // Keep unknown members unresolved (upstream #2040).
                            None if member_access && reference.language == Language::Python => {
                                return None;
                            }
                            None => target_node,
                        }
                    } else {
                        target_node
                    };
                    return Some(ResolvedRef::new(
                        reference.clone(),
                        resolved_target.id,
                        0.9,
                        ResolvedBy::Import,
                    ));
                }
            }
        }
    }

    // A barrel's own `export { A, B as C } from './x'` names `A` and `B` the
    // way the module calls them, and binds neither, so no import above holds
    // them. Each resolves through the module the statement names, as an
    // import does (upstream #2685): looked up by its name alone, it reached
    // a namesake elsewhere in the project.
    if reference.reference_kind == codegraph_core::types::EdgeKind::Imports
        && is_js_specifier_language(reference.language)
        && let Some(source) = re_export_source(&reference.reference_name, reference, context)
        && let Some(path) =
            resolve_import_path(&source, &reference.file_path, reference.language, context)
        && let Some(target) = find_exported_symbol(
            &path,
            &Want {
                is_default: false,
                is_namespace: false,
                exported_name: reference.reference_name.clone(),
                member_name: None,
                stated_default: false,
            },
            reference.language,
            context,
            &mut BTreeSet::new(),
            0,
        )
    {
        return Some(ResolvedRef::new(
            reference.clone(),
            target.id,
            0.9,
            ResolvedBy::Import,
        ));
    }

    None
}

/// The member `member` of a namespace merged with `function`, declared in
/// the function's file: `function f() {}` beside `namespace f { export
/// function a() {} }` (upstream #3345's `typeMemberIn`). A namespace's
/// members are indexed under their own names, so they are found by the
/// file's top-level namespace blocks, a member being a declaration written
/// directly in one ([`crate::js_call_scope::namespace_members`]); the
/// first by line wins. A deeper path (`f.a.b`) names none. Sync follows the
/// namespaces through lane B's digest of the file (`codegraph-watch`
/// `binding_facts.rs`, [`top_level_namespace_members`]).
fn merged_namespace_member(
    function: &Node,
    member: &str,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    if member.contains('.') {
        return None;
    }
    let file = crate::js_call_scope::scope_file(&function.file_path, context)?;
    if !file
        .top_level_namespaces()
        .iter()
        .any(|(name, _)| *name == function.name)
    {
        return None;
    }
    let facts = context.source_facts(&function.file_path)?;
    let nodes = context.get_nodes_in_file_shared(&function.file_path);
    let mut members: Vec<&Arc<Node>> =
        crate::js_call_scope::namespace_members(&file, facts.lines(), &nodes)
            .into_iter()
            .filter(|(name, _)| *name == function.name)
            .flat_map(|(_, members)| members)
            .filter(|node| node.name == member && node.id != function.id)
            .collect();
    members.sort_by(|a, b| {
        a.start_line
            .cmp(&b.start_line)
            .then_with(|| a.id.cmp(&b.id))
    });
    members.first().map(|node| Arc::clone(node))
}

/// The declarations among `nodes` written directly in each `namespace`
/// block at the top level of `file_path`'s `source`, with the namespace's
/// name, in the blocks' order and the nodes': what
/// [`merged_namespace_member`] reads of an imported function's file, for
/// the sync lane that follows it (`codegraph-watch` `binding_facts.rs`).
/// Empty for a file with no such block, or one past the scope readers'
/// 1,000,000 bytes.
pub fn top_level_namespace_members<'n>(
    file_path: &str,
    source: &str,
    nodes: &'n [Node],
) -> Vec<(String, Vec<&'n Node>)> {
    if !source.contains("namespace") {
        return Vec::new();
    }
    let Some(file) = crate::js_call_scope::JsScopeFile::read(file_path, source) else {
        return Vec::new();
    };
    let lines = crate::source_facts::LineIndex::new(source);
    crate::js_call_scope::namespace_members(&file, &lines, nodes)
        .into_iter()
        .map(|(name, members)| (name.to_string(), members))
        .collect()
}

/// The module the file passes `name` on from with `export { name } from
/// './x'` (or `export { name as alias } from './x'`), `name` being what that
/// module calls it, when exactly one module of the file's re-exports does
/// (upstream `reExportSource`, #2685). A re-export binds no local name, so
/// the file's import bindings never hold it.
pub(crate) fn re_export_source(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let mut found: Option<String> = None;
    for rex in context.get_re_exports(&reference.file_path, reference.language) {
        let ReExport::Named {
            original_name,
            source,
            ..
        } = rex
        else {
            continue;
        };
        if original_name != name {
            continue;
        }
        match &found {
            Some(seen) if *seen != source => return None,
            _ => found = Some(source),
        }
    }
    found
}

/// Resolve a whole-MODULE import to its file (`resolveModuleImportToFile`,
/// `import-resolver.ts:1436-1487`). v1 covers the namespace/default → module-file
/// edge; Python absolute-module file lookup is documented in `KNOWN_DIFFS.md`.
fn resolve_module_import_to_file(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind != codegraph_core::types::EdgeKind::Imports {
        return None;
    }
    if reference.reference_name.contains('.') {
        return None;
    }

    for imp in imports {
        if imp.local_name != reference.reference_name {
            continue;
        }

        let module_path = if imp.is_namespace || imp.is_default {
            imp.source.clone()
        } else if reference.language == Language::Python {
            // The submodule is the name the statement imports, whatever it
            // binds it as: `from pkg import module as mod_alias` is
            // `pkg.module`.
            if imp.source.ends_with('.') {
                format!("{}{}", imp.source, imp.exported_name)
            } else {
                format!("{}.{}", imp.source, imp.exported_name)
            }
        } else {
            continue;
        };

        // A name the package binds itself is that, not the submodule.
        let binds = |submodule: &str| {
            reference.language == Language::Python
                && !imp.is_namespace
                && python_package_binds(submodule, &imp.exported_name, context)
        };
        if let Some(resolved_path) = resolve_import_path(
            &module_path,
            &reference.file_path,
            reference.language,
            context,
        ) {
            if resolved_path != reference.file_path {
                if binds(&resolved_path) {
                    continue;
                }
                if let Some(file_node) = context
                    .get_nodes_in_file_shared(&resolved_path)
                    .into_iter()
                    .find(|n| n.kind == NodeKind::File)
                {
                    return Some(ResolvedRef::new(
                        reference.clone(),
                        file_node.id.clone(),
                        0.9,
                        ResolvedBy::Import,
                    ));
                }
            }
        }

        // Python absolute `from a.b import submodule`: resolve_import_path only
        // maps RELATIVE dotted paths, so fall back to the absolute dotted-module
        // file lookup (import-resolver.ts:1498-1505).
        if reference.language == Language::Python {
            if let Some(mod_file) =
                find_python_module_file(&module_path, context, &reference.file_path)
            {
                if binds(&mod_file) {
                    continue;
                }
                if let Some(file_node) = context
                    .get_nodes_in_file_shared(&mod_file)
                    .into_iter()
                    .find(|n| n.kind == NodeKind::File)
                {
                    return Some(ResolvedRef::new(
                        reference.clone(),
                        file_node.id.clone(),
                        0.9,
                        ResolvedBy::Import,
                    ));
                }
            }
        }
    }
    None
}

/// Resolve a Java/Kotlin reference whose receiver is an imported FQN's simple
/// name (`resolveJavaImportedReference`, `import-resolver.ts:1671-1735`).
/// `Alias` or `Alias.member` through a renaming Kotlin import, by the imported
/// FQN (upstream #2196 `resolveJvmAlias`): the package is some prefix of the
/// FQN, the rest the type path (`app.model::Outer::Inner`).
fn resolve_jvm_alias(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (root, member) = match reference.reference_name.split_once('.') {
        Some((root, member)) => (root, Some(member)),
        None => (reference.reference_name.as_str(), None),
    };
    let imp = imports.iter().find(|mapping| {
        mapping.local_name == root && mapping.local_name != mapping.exported_name
    })?;
    let parts: Vec<&str> = imp.source.split('.').collect();
    for cut in (1..parts.len()).rev() {
        let qualified = format!("{}::{}", parts[..cut].join("."), parts[cut..].join("::"));
        let Some(target) = context
            .get_nodes_by_qualified_name_shared(&qualified)
            .into_iter()
            .next()
        else {
            continue;
        };
        let target_node = match member {
            None => target,
            Some(member) if member.contains('.') => return None,
            Some(member) => context
                .get_nodes_by_qualified_name_shared(&format!("{}::{member}", target.qualified_name))
                .into_iter()
                .next()?,
        };
        return Some(ResolvedRef::new(
            reference.clone(),
            target_node.id.clone(),
            0.9,
            ResolvedBy::Import,
        ));
    }
    None
}

fn resolve_java_imported_reference(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if imports.is_empty() {
        return None;
    }
    let ext = if reference.language == Language::Kotlin {
        ".kt"
    } else {
        ".java"
    };

    for imp in imports {
        let matches_bare = imp.local_name == reference.reference_name;
        let matches_qualified = reference
            .reference_name
            .starts_with(&format!("{}.", imp.local_name));
        if !matches_bare && !matches_qualified {
            continue;
        }

        let fqn_path = format!("{}{}", imp.source.replace('.', "/"), ext);
        let member_name = if matches_bare {
            imp.local_name.clone()
        } else {
            reference.reference_name[imp.local_name.len() + 1..].to_string()
        };

        let candidates = context.get_nodes_by_name_shared(&member_name);
        for node in &candidates {
            if node.language != reference.language {
                continue;
            }
            let fp = node.file_path.replace('\\', "/");
            if fp.ends_with(&fqn_path) || fp.ends_with(&format!("/{fqn_path}")) {
                return Some(ResolvedRef::new(
                    reference.clone(),
                    node.id.clone(),
                    0.9,
                    ResolvedBy::Import,
                ));
            }
        }

        if matches_bare {
            if let Some(dot) = imp.source.rfind('.') {
                if dot > 0 {
                    let owner_fqn = &imp.source[..dot];
                    let owner_path = format!("{}{}", owner_fqn.replace('.', "/"), ext);
                    for node in &candidates {
                        if node.language != reference.language {
                            continue;
                        }
                        let fp = node.file_path.replace('\\', "/");
                        if fp.ends_with(&owner_path) || fp.ends_with(&format!("/{owner_path}")) {
                            return Some(ResolvedRef::new(
                                reference.clone(),
                                node.id.clone(),
                                0.9,
                                ResolvedBy::Import,
                            ));
                        }
                    }
                }
            }
        }
    }
    None
}

/// What `module.exports = …` (also `exports = module.exports = …`) default
/// exports (upstream #2189 `commonJsDefaultExport`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommonJsDefault {
    /// The module it forwards: `module.exports = require('./lib/express')`.
    Forward(String),
    /// The name it binds: `createApplication`, `function name(`, `class Name`.
    Binding(String),
}

fn commonjs_default_export(
    file_path: &str,
    context: &dyn ResolutionContext,
) -> Option<(CommonJsDefault, usize)> {
    if !is_js_family_file(file_path) {
        return None;
    }
    commonjs_default_of(&context.read_file_shared(file_path)?)
}

/// [`commonjs_default_export`] read from a JS-family file's text, with the
/// offset of the line its `module.exports =` statement starts.
pub(crate) fn commonjs_default_of(source: &str) -> Option<(CommonJsDefault, usize)> {
    static COMMONJS_DEFAULT_EXPORT: OnceLock<Regex> = OnceLock::new();
    if !source.contains("module.exports") {
        return None;
    }
    let pattern = COMMONJS_DEFAULT_EXPORT.get_or_init(|| {
        Regex::new(
            r#"(?m)^[ \t]*(?:exports\s*=\s*)?module\.exports\s*=\s*(?:exports\s*=\s*)?(?:require\(\s*['"]([^'"]+)['"]\s*\)\s*;?[ \t]*$|(?:async\s+)?function\s*\*?\s*([A-Za-z_$][0-9A-Za-z_$]*)\s*\(|class\s+([A-Za-z_$][0-9A-Za-z_$]*)|([A-Za-z_$][0-9A-Za-z_$]*)\s*;?[ \t]*$)"#,
        )
        .expect("commonjs default export")
    });
    let captures = pattern.captures(source)?;
    let at = captures.get(0)?.start();
    if let Some(forward) = captures.get(1) {
        return Some((CommonJsDefault::Forward(forward.as_str().to_string()), at));
    }
    captures
        .get(2)
        .or_else(|| captures.get(3))
        .or_else(|| captures.get(4))
        .map(|name| (CommonJsDefault::Binding(name.as_str().to_string()), at))
}

/// `[cm]?[jt]sx?`: a JS-family file (upstream `JS_FAMILY_FILE`).
pub(crate) fn is_js_family_file(file_path: &str) -> bool {
    let Some((_, extension)) = file_path.rsplit_once('.') else {
        return false;
    };
    let extension = extension.strip_prefix(['c', 'm']).unwrap_or(extension);
    matches!(extension, "js" | "jsx" | "ts" | "tsx")
}

/// Whether `file_path` is a single-file component, a Vue, Svelte or Astro
/// file, whatever the case of its extension (as
/// [`crate::context::re_export_language`] reads them): what it exports as
/// its default is its component.
fn is_component_file(file_path: &str) -> bool {
    let lower = file_path.to_ascii_lowercase();
    [".vue", ".svelte", ".astro"]
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// Languages with ES import semantics (upstream `ESM_IMPORT_LANGUAGES`).
pub(crate) fn is_esm_import_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
            | Language::Svelte
            | Language::Vue
            | Language::Astro
    )
}

/// The node a CommonJS export alias (`exports.x = impl`) names for
/// `exported_name`: the file's first node of that local name (upstream
/// `exportedByName`'s clause aliases).
fn commonjs_alias_target(
    exported_name: &str,
    re_exports: &[ReExport],
    nodes_in_file: &[Arc<Node>],
) -> Option<Node> {
    let local = re_exports.iter().find_map(|rex| match rex {
        ReExport::CommonJsAlias {
            exported_name: exported,
            original_name,
        } if exported == exported_name => Some(original_name.as_str()),
        _ => None,
    })?;
    nodes_in_file
        .iter()
        .find(|n| n.name == local && n.kind != NodeKind::File)
        .map(|n| n.as_ref().clone())
}

/// Whether a JS-family file's text holds an `export default` statement
/// (upstream #2433 `ESM_DEFAULT_EXPORT_RE`).
pub(crate) fn has_esm_default_statement(source: &str) -> bool {
    static ESM_DEFAULT_EXPORT: OnceLock<Regex> = OnceLock::new();
    source.contains("default")
        && ESM_DEFAULT_EXPORT
            .get_or_init(|| {
                Regex::new(r"(?m)^[ \t]*export\s+default(?-u:\b)").expect("export default")
            })
            .is_match(source)
}

/// The declaration an ES module default-exports, when it has an ESM default
/// export at all (upstream #2433 `hasEsmDefaultExport` / `esmDefaultExport`):
/// the component a single-file component file is, else what an `export
/// default NAME` statement names, else the first exported function or class
/// of a file with an `export default` statement. A CommonJS module has none,
/// though its `exports.x = function` declarations are exported.
fn esm_default_export(
    file_path: &str,
    nodes_in_file: &[Arc<Node>],
    re_exports: &[ReExport],
    context: &dyn ResolutionContext,
) -> Option<Node> {
    if let Some(component) = nodes_in_file
        .iter()
        .find(|n| n.is_exported && n.kind == NodeKind::Component)
    {
        return Some(component.as_ref().clone());
    }
    if !is_js_family_file(file_path) {
        return None;
    }
    if !has_esm_default_statement(&context.read_file_shared(file_path)?) {
        return None;
    }
    let bound = re_exports.iter().find_map(|rex| match rex {
        ReExport::LocalAlias {
            exported_name,
            original_name,
        } if exported_name == "default" => Some(original_name.as_str()),
        _ => None,
    });
    bound
        .and_then(|name| {
            nodes_in_file
                .iter()
                .filter(|n| {
                    n.name == name
                        && matches!(
                            n.kind,
                            NodeKind::Function
                                | NodeKind::Class
                                | NodeKind::Component
                                | NodeKind::Constant
                                | NodeKind::Variable
                        )
                })
                .min_by_key(|n| (n.start_line, n.start_column))
        })
        .or_else(|| {
            nodes_in_file
                .iter()
                .find(|n| n.is_exported && matches!(n.kind, NodeKind::Function | NodeKind::Class))
        })
        .map(|n| n.as_ref().clone())
}

/// One `export default` statement of a JS-family file, as upstream's
/// `readDefaultExport` reads it (#2432 at `461a5d87`) off the file's
/// comment-free text: the name its value gives the default export, the
/// 1-based lines of the statement and of that name, and whether the
/// statement writes the declaration (`export default function Vans`,
/// `export default class Store`) or names a binding (`export default
/// Home`). A value that names nothing (an anonymous function, class or arrow
/// function, an object literal, any other expression) has no statement here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultStatement {
    pub name: String,
    pub statement_line: i64,
    pub name_line: i64,
    pub declared: bool,
}

/// Whether a node of `kind` can be the default export an `export default`
/// statement declares (`export default function X`, `export default class
/// X`): a function, class or component.
pub(crate) fn may_be_declared_default(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function | NodeKind::Class | NodeKind::Component
    )
}

/// Whether a node of `kind` can be the default export a module names by a
/// binding (`export default X`, `export { X as default }`, `module.exports
/// = X`): a function, class, component, constant or variable. An
/// interface, a type alias or an enum is none.
pub(crate) fn may_be_named_default(kind: NodeKind) -> bool {
    may_be_declared_default(kind) || matches!(kind, NodeKind::Constant | NodeKind::Variable)
}

/// Whether `node` is a declaration that binds its name for the module,
/// `declarations` being what each declaration of the name in the module's
/// text is ([`crate::js_call_scope::module_declarations`]): a node that
/// extraction names by no container (`qualified_name == name`) and that
/// starts where one that binds it starts. Each test stands where the other
/// can't: a declaration in an anonymous function, in a statement block, in
/// a namespace or module block, and a function expression's own name bind
/// none though extraction names them as a top-level declaration is named
/// (and makes no node for a block), and one in a named function
/// (`App::useToken`) binds none where the module's braces mislead the
/// reader (an apostrophe in JSX text or a division read as a regular
/// expression hides a brace from it). An object's method starts at no
/// declaration. With no `declarations` (a file the readers don't read)
/// none does.
pub(crate) fn is_module_binding(
    node: &Node,
    declarations: Option<&[crate::js_call_scope::ModuleDeclaration]>,
) -> bool {
    let start = (node.start_line, node.start_column);
    node.qualified_name == node.name
        && declarations.is_some_and(|declarations| {
            declarations
                .iter()
                .any(|declaration| declaration.binds && declaration.starts.contains(&start))
        })
}

/// The node a module states as its default by naming the binding `name`
/// (`export default X`; in the walk through an export clause also `export {
/// X as default }` and `module.exports = X`): of the kinds
/// [`may_be_named_default`] accepts, the module's own binding of the name
/// ([`is_module_binding`], `declarations` being what the module's
/// declarations of the name are), the first in source order of the nodes
/// of that one declaration, the node id deciding between two of one start.
/// Where two declarations bind the name (two functions, two `var`s), no
/// place in the file decides which one the default is, and it is none. A
/// function declared in another function or in a block, a function
/// expression's own name, an object's method or a member of a namespace or
/// module block of the name is none, nor an import binding, an interface,
/// a type alias or a destructured binding with no node (no node of an
/// accepted kind), and the module states no default by it. A function
/// declared with overload signatures, or a function or class merged with a
/// namespace or an interface of its name, is one binding. Upstream's
/// `moduleBindingsFirst` (#2945) takes a member when no binding of the
/// module has the name (KNOWN_DIFFS).
fn stated_default_binding<'a>(
    nodes_in_file: &'a [Arc<Node>],
    name: &str,
    declarations: Option<&[crate::js_call_scope::ModuleDeclaration]>,
) -> Option<&'a Arc<Node>> {
    let binding = |n: &Node| {
        let start = (n.start_line, n.start_column);
        declarations?
            .iter()
            .position(|declaration| declaration.binds && declaration.starts.contains(&start))
    };
    let mut candidates = nodes_in_file.iter().filter(|n| {
        n.name == name && may_be_named_default(n.kind) && is_module_binding(n, declarations)
    });
    let first = candidates.clone().min_by(|a, b| {
        (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
    })?;
    candidates
        .all(|n| binding(n) == binding(first))
        .then_some(first)
}

/// What each declaration of `name` in `file_path` is for the module, read
/// at its top level or, given `commonjs_at`, where its `module.exports =`
/// statement is ([`crate::js_call_scope::module_declarations`]): `None` for
/// a file that can't be read, as for one the readers don't read.
fn module_declarations_of(
    file_path: &str,
    name: &str,
    commonjs_at: Option<usize>,
    context: &dyn ResolutionContext,
) -> Option<Vec<crate::js_call_scope::ModuleDeclaration>> {
    let facts = context.source_facts(file_path)?;
    crate::js_call_scope::module_declarations(file_path, &facts, name, commonjs_at)
}

/// The [`DefaultStatement`]s of `code`, a JS-family file's comment-free
/// text, in source order. A statement starts a line (`export default` with
/// only spaces or tabs before it). Its value is read where it starts:
/// `[async] function[*] NAME` or `[abstract] class NAME` declares `NAME`,
/// across a line break too (`export default\nfunction* stream()`); `class
/// extends Base` and `class implements Shape` declare none; a name alone on
/// its line, `;` or not, names a binding.
pub fn default_statements(code: &str) -> Vec<DefaultStatement> {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    static FUNCTION: OnceLock<Regex> = OnceLock::new();
    static CLASS: OnceLock<Regex> = OnceLock::new();
    static BINDING: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*export\s+default\s+").expect("export default head")
    });
    let function = FUNCTION.get_or_init(|| {
        Regex::new(&format!(
            r"\A(?:async\s+)?function\b\s*(?:\*\s*)?({JS_IDENTIFIER})?"
        ))
        .expect("default function declaration")
    });
    let class = CLASS.get_or_init(|| {
        Regex::new(&format!(
            r"\A(?:abstract\s+)?class\b(?:\s+({JS_IDENTIFIER}))?"
        ))
        .expect("default class declaration")
    });
    let binding = BINDING.get_or_init(|| {
        Regex::new(&format!(r"\A({JS_IDENTIFIER})\s*;?[ \t]*(?:\r?\n|\z)"))
            .expect("default binding")
    });
    let line_at = |offset: usize| {
        1 + code.as_bytes()[..offset]
            .iter()
            .filter(|&&b| b == b'\n')
            .count() as i64
    };
    let mut statements = Vec::new();
    for statement in head.find_iter(code) {
        let at = statement.end();
        let rest = &code[at..];
        let (name, declared) = if let Some(caps) = function.captures(rest) {
            (caps.get(1), true)
        } else if let Some(caps) = class.captures(rest) {
            (
                caps.get(1)
                    .filter(|name| !matches!(name.as_str(), "extends" | "implements")),
                true,
            )
        } else {
            (binding.captures(rest).and_then(|caps| caps.get(1)), false)
        };
        let Some(name) = name else {
            continue;
        };
        statements.push(DefaultStatement {
            name: name.as_str().to_string(),
            statement_line: line_at(statement.start()),
            name_line: line_at(at + name.start()),
            declared,
        });
    }
    statements
}

/// The node a JS-family file's own `export default` statement exports
/// (upstream `statedDefaultExport`, #2432 at `461a5d87`), where the first
/// exported function or class is a guess: of the file's
/// [`default_statements`], the first that names a node of the file. A
/// declaration is the function, class or component of that name starting
/// between the statement's line and its name's (`export default\nfunction
/// X`); a binding is the module's own function, class, component, constant
/// or variable of that name at module scope ([`stated_default_binding`]),
/// first in source order, exported at its declaration or not (`const Home = () =>
/// …; export default Home`). `None` for a file that is no JS-family file, or
/// that states no default a node answers.
fn stated_default_export(
    file_path: &str,
    nodes_in_file: &[Arc<Node>],
    context: &dyn ResolutionContext,
) -> Option<Node> {
    if !is_js_family_file(file_path) {
        return None;
    }
    let facts = context.source_facts(file_path)?;
    if !facts.source().contains("default") {
        return None;
    }
    let statements =
        facts.js_default_statements(|facts| default_statements(facts.ts_comment_free().0));
    statements.iter().find_map(|statement| {
        let node = if statement.declared {
            nodes_in_file
                .iter()
                .filter(|n| {
                    n.name == statement.name
                        && may_be_declared_default(n.kind)
                        && (statement.statement_line..=statement.name_line).contains(&n.start_line)
                })
                .min_by_key(|n| (n.start_line, n.start_column))
        } else {
            let declarations =
                crate::js_call_scope::module_declarations(file_path, &facts, &statement.name, None);
            stated_default_binding(nodes_in_file, &statement.name, declarations.as_deref())
        };
        node.map(|n| n.as_ref().clone())
    })
}

/// The default `file_path` states, as a walk through an export clause reads
/// it ([`Want::stated_default`]): never the guess at its first export.
pub(crate) fn stated_default_of(
    file_path: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    let want = Want {
        is_default: true,
        is_namespace: false,
        exported_name: "default".to_string(),
        member_name: None,
        stated_default: true,
    };
    find_exported_symbol(file_path, &want, language, context, &mut BTreeSet::new(), 0)
}

/// Recursive depth cap for re-export chains (`REEXPORT_MAX_DEPTH`,
/// `import-resolver.ts:1798`).
const REEXPORT_MAX_DEPTH: u32 = 8;

/// What `file`'s named or default import binding `local` resolves to in its
/// module: the export the binding takes from it, found as an importer of it
/// finds it, one barrel deeper (G24).
fn through_imported_binding(
    file: &str,
    local: &str,
    language: Language,
    context: &dyn ResolutionContext,
    visited: &mut BTreeSet<String>,
    depth: u32,
    members: MemberAnswers,
) -> Option<Node> {
    if !is_js_specifier_language(language) {
        return None;
    }
    let mappings = context.get_import_mappings_shared(file, language);
    let binding = mappings
        .iter()
        .find(|m| m.local_name == local && !m.is_namespace)?;
    let next = resolve_import_path(&binding.source, file, language, context)?;
    find_exported_symbol_with(
        &next,
        &Want {
            is_default: binding.is_default,
            is_namespace: false,
            exported_name: if binding.is_default {
                "default".to_string()
            } else {
                binding.exported_name.clone()
            },
            member_name: None,
            stated_default: true,
        },
        language,
        context,
        visited,
        depth + 1,
        members,
    )
}

/// The module whose namespace object `file` exports as `name`, when that
/// export is one (upstream `namespaceExportModule`, #2951): `export * as
/// name from './m'`, or a namespace import the file exports by clause, zod's
/// `import * as z from './external.js'; export { z }`, through named
/// re-exports and `export *` lines, as the barrels that pass the name on
/// write them. `None` when the file declares the name itself, or exports no
/// namespace by it. Each file is read once per walk (`seen`), at most
/// [`REEXPORT_MAX_DEPTH`] barrels deep.
fn namespace_export_module(
    file: &str,
    name: &str,
    language: Language,
    context: &dyn ResolutionContext,
    depth: u32,
    seen: &mut BTreeSet<String>,
) -> Option<String> {
    if depth > REEXPORT_MAX_DEPTH || !seen.insert(file.to_string()) {
        return None;
    }
    let nodes = context.get_nodes_in_file_shared(file);
    let declares = |local: &str| {
        nodes
            .iter()
            .any(|n| n.name == local && n.kind != NodeKind::Import && n.qualified_name == n.name)
    };
    if nodes
        .iter()
        .any(|n| n.name == name && n.is_exported && n.qualified_name == n.name)
    {
        return None;
    }
    let re_exports = context.get_re_exports(file, language);
    for rex in &re_exports {
        if let ReExport::Namespace {
            exported_name,
            source,
        } = rex
            && exported_name == name
        {
            return resolve_import_path(source, file, language, context);
        }
    }
    for rex in &re_exports {
        if let ReExport::LocalAlias {
            exported_name,
            original_name,
        } = rex
            && exported_name == name
        {
            if declares(original_name) {
                return None;
            }
            if let Some(imported) = context
                .get_import_mappings_shared(file, language)
                .iter()
                .find(|m| m.is_namespace && m.local_name == *original_name)
            {
                return resolve_import_path(&imported.source, file, language, context);
            }
        }
    }
    for rex in &re_exports {
        let (source, next_name) = match rex {
            ReExport::Wildcard { source } => (source, name),
            ReExport::Named {
                exported_name,
                original_name,
                source,
            } if exported_name == name => (source, original_name.as_str()),
            _ => continue,
        };
        if let Some(next) = resolve_import_path(source, file, language, context)
            && let Some(found) =
                namespace_export_module(&next, next_name, language, context, depth + 1, seen)
        {
            return Some(found);
        }
    }
    None
}

struct Want {
    is_default: bool,
    is_namespace: bool,
    exported_name: String,
    member_name: Option<String>,
    /// A walk through a binding a file hands on by its export clause (G24,
    /// [`through_imported_binding`]): a default it reaches is only what the
    /// module states ([`stated_default_export`], or the local its export
    /// clause exports as `default`), never the first-exported guess a
    /// default import of the module itself takes, nor a default an `export
    /// *` of the module reaches.
    stated_default: bool,
}

/// Find an exported symbol through explicit local aliases and re-export chains
/// (`findExportedSymbol`, `import-resolver.ts:1810-1896`).
fn find_exported_symbol(
    file_path: &str,
    want: &Want,
    language: Language,
    context: &dyn ResolutionContext,
    visited: &mut BTreeSet<String>,
    depth: u32,
) -> Option<Node> {
    find_exported_symbol_with(
        file_path,
        want,
        language,
        context,
        visited,
        depth,
        MemberAnswers::After,
    )
}

/// When a member of something else in a JS/TS file (an object's method,
/// `DEAF::mark`, which extraction marks exported) may answer a lookup by
/// name (upstream `MemberAnswers`, #3233): `Yes` where the walk finds one,
/// `No` never, and `After` only once no module an `export *` reaches exports
/// the name itself: a walk over the wildcard sources with no members, then
/// one with them, whichever order the `export *` lines come in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemberAnswers {
    After,
    No,
    Yes,
}

/// A node of a JS-family file that is a member of something else in it: its
/// qualified name is not its name (upstream's `idx.members`).
fn is_js_member(node: &Node) -> bool {
    node.qualified_name != node.name && is_js_family_file(&node.file_path)
}

fn find_exported_symbol_with(
    file_path: &str,
    want: &Want,
    language: Language,
    context: &dyn ResolutionContext,
    visited: &mut BTreeSet<String>,
    depth: u32,
    members: MemberAnswers,
) -> Option<Node> {
    if depth > REEXPORT_MAX_DEPTH {
        return None;
    }
    if visited.contains(file_path) {
        return None;
    }
    visited.insert(file_path.to_string());

    let nodes_in_file = context.get_nodes_in_file_shared(file_path);
    let re_exports = context.get_re_exports(file_path, language);

    // A default request is answered below, where a component file and the
    // `export default NAME` binding take precedence (upstream F13).
    let requested_name = if want.is_default {
        None
    } else if want.is_namespace {
        want.member_name.as_deref()
    } else {
        Some(want.exported_name.as_str())
    };
    if let Some(requested_name) = requested_name {
        for rex in &re_exports {
            if let ReExport::LocalAlias {
                exported_name,
                original_name,
            } = rex
            {
                if exported_name == requested_name {
                    if let Some(target) = nodes_in_file
                        .iter()
                        .find(|node| node.name == *original_name && node.kind == NodeKind::Function)
                    {
                        return Some(target.as_ref().clone());
                    }
                    // `import { Card } from './card'; export { Card as AppCard }`
                    // hands an imported binding on under another name: the
                    // alias is what that import binds, so the walk follows
                    // the import (G24). A namespace import handed on so is
                    // the module (`namespace_export_module`). A value alias,
                    // `import { shared } from './one'; export const aliasName
                    // = shared;`, declares the name itself: that constant is
                    // the answer (the direct hit below), as upstream's
                    // `alias-binding-resolution` test keeps it ("does not
                    // hop when the aliased name is ambiguous across files").
                    let declared_here = nodes_in_file.iter().any(|node| {
                        node.name == *exported_name
                            && node.kind != NodeKind::Import
                            && node.qualified_name == node.name
                    });
                    if !declared_here
                        && let Some(found) = through_imported_binding(
                            file_path,
                            original_name,
                            language,
                            context,
                            visited,
                            depth,
                            members,
                        )
                    {
                        return Some(found);
                    }
                }
            }
        }
    }

    // Direct hit (import-resolver.ts:1829-1853).
    if want.is_default {
        // A single-file component (a Vue, Svelte or Astro file, whatever the
        // case of its extension) IS its default export, whatever binding its
        // script names as the default (upstream `esmDefaultExport`: its stated
        // default is "unstated"). In any other file, the binding an `export
        // default NAME` statement names — a function, class, component, or a
        // namespace object such as `const Api = { upload }` that is not
        // exported at its declaration — is the default export (upstream F13 /
        // `defaultExportBindingNode`), and otherwise the first exported
        // function or class is the guess. Upstream tries the component first
        // there too, but the React resolver mints component nodes inside
        // ordinary modules, and one of those is not the module's default
        // export when a statement says which binding is.
        if is_component_file(file_path)
            && let Some(component) = nodes_in_file
                .iter()
                .find(|n| n.is_exported && n.kind == NodeKind::Component)
        {
            return Some(component.as_ref().clone());
        }
        let bound_name = re_exports.iter().find_map(|rex| match rex {
            ReExport::LocalAlias {
                exported_name,
                original_name,
            } if exported_name == "default" => Some(original_name.as_str()),
            _ => None,
        });
        let bound = || {
            let name = bound_name?;
            nodes_in_file
                .iter()
                .filter(|n| n.name == name && may_be_named_default(n.kind))
                .min_by_key(|n| (n.start_line, n.start_column))
        };
        if want.stated_default {
            // A default an export clause hands on is what the module states
            // and nothing else (a component file's component answered
            // above): the declaration or binding its `export default`
            // statement writes or names, or the binding its own export clause
            // exports as `default` (`export { useToken as default }`, read as
            // the statement's binding is: the module's own binding of the
            // name at module scope). A default the statement leaves
            // unnamed (an anonymous function, an expression), a binding no
            // declaration at module scope answers, or no statement binds none of the
            // module's exports: the name through the clause is no guess at its
            // first export.
            if let Some(stated) = stated_default_export(file_path, &nodes_in_file, context) {
                return Some(stated);
            }
            if let Some(clause) = bound_name.and_then(|name| {
                stated_default_binding(
                    &nodes_in_file,
                    name,
                    module_declarations_of(file_path, name, None, context).as_deref(),
                )
            }) {
                return Some(clause.as_ref().clone());
            }
        } else if let Some(direct) = bound()
            .or_else(|| {
                nodes_in_file
                    .iter()
                    .find(|n| n.is_exported && n.kind == NodeKind::Component)
            })
            .or_else(|| {
                nodes_in_file.iter().find(|n| {
                    n.is_exported && matches!(n.kind, NodeKind::Function | NodeKind::Class)
                })
            })
        {
            return Some(direct.as_ref().clone());
        }
        // CommonJS: `module.exports = createApplication`, or `=
        // require('./lib/express')` (upstream #2189).
        match commonjs_default_export(file_path, context) {
            Some((CommonJsDefault::Forward(source), _)) => {
                if let Some(next) = resolve_import_path(&source, file_path, language, context) {
                    return find_exported_symbol_with(
                        &next,
                        want,
                        language,
                        context,
                        visited,
                        depth + 1,
                        members,
                    );
                }
            }
            Some((CommonJsDefault::Binding(name), at)) => {
                // Through an export clause, the binding is a declaration that
                // binds the name where the `module.exports =` statement is
                // written (read as sloppy code: a function in a block is
                // hoisted); a default import of the module keeps the first
                // node of the name.
                let bound = if want.stated_default {
                    stated_default_binding(
                        &nodes_in_file,
                        &name,
                        module_declarations_of(file_path, &name, Some(at), context).as_deref(),
                    )
                } else {
                    nodes_in_file
                        .iter()
                        .filter(|n| n.name == name && may_be_named_default(n.kind))
                        .min_by_key(|n| (n.start_line, n.start_column))
                };
                if let Some(bound) = bound {
                    return Some(bound.as_ref().clone());
                }
            }
            None => {}
        }
    } else if want.is_namespace {
        if let Some(member) = &want.member_name {
            if let Some(direct) = nodes_in_file
                .iter()
                .find(|n| &n.name == member && n.is_exported && member_answers(members, n))
            {
                return Some(direct.as_ref().clone());
            }
            if let Some(aliased) = commonjs_alias_target(member, &re_exports, &nodes_in_file) {
                return Some(aliased);
            }
        }
    } else if let Some(direct) = nodes_in_file
        .iter()
        .find(|n| n.name == want.exported_name && n.is_exported && member_answers(members, n))
    {
        return Some(direct.as_ref().clone());
    } else if let Some(aliased) =
        commonjs_alias_target(&want.exported_name, &re_exports, &nodes_in_file)
    {
        return Some(aliased);
    } else if depth == 0
        && want.exported_name == "default"
        && is_esm_import_language(language)
        && let Some(esm_default) =
            esm_default_export(file_path, &nodes_in_file, &re_exports, context)
    {
        // `require('./x').default` and `const { default: X } = require('./x')`
        // read the `default` property of module.exports. A CommonJS module
        // sets it by name (`exports.default = fn`, found just above); a module
        // written as an ES module sets it to its default export, which is no
        // named export (upstream #2433). Only in the module asked for:
        // `export * from` never forwards a default.
        return Some(esm_default);
    }

    // Cross-file re-export hits (import-resolver.ts:1855-1893).
    if re_exports.is_empty() {
        return None;
    }

    // For `ns.member` through `import * as ns`, the member is the name wanted
    // (upstream #2192).
    let target_name = if want.is_default {
        "default"
    } else if want.is_namespace
        && let Some(member) = want.member_name.as_deref()
    {
        member
    } else {
        &want.exported_name
    };
    for rex in &re_exports {
        match rex {
            ReExport::Named {
                exported_name,
                original_name,
                source,
            } => {
                if exported_name == target_name {
                    if let Some(next) = resolve_import_path(source, file_path, language, context) {
                        let chained = find_exported_symbol_with(
                            &next,
                            &Want {
                                is_default: original_name == "default",
                                is_namespace: false,
                                exported_name: original_name.clone(),
                                member_name: None,
                                stated_default: want.stated_default,
                            },
                            language,
                            context,
                            visited,
                            depth + 1,
                            members,
                        );
                        if chained.is_some() {
                            return chained;
                        }
                    }
                }
            }
            ReExport::Wildcard { .. }
            | ReExport::Namespace { .. }
            | ReExport::LocalAlias { .. }
            | ReExport::CommonJsAlias { .. } => {}
        }
    }

    // `z.core.util.fn` through `export * as core from './core'`: the member
    // continues in that module (upstream #2192).
    if want.is_namespace
        && let Some(member) = want.member_name.as_deref()
        && let Some((head, rest)) = member.split_once('.')
        && let Some(source) = re_exports.iter().find_map(|rex| match rex {
            ReExport::Namespace {
                exported_name,
                source,
            } if exported_name == head => Some(source),
            _ => None,
        })
    {
        let next = resolve_import_path(source, file_path, language, context)?;
        return find_exported_symbol_with(
            &next,
            &Want {
                is_default: want.is_default,
                is_namespace: want.is_namespace,
                exported_name: rest.split('.').next().unwrap_or(rest).to_string(),
                member_name: Some(rest.to_string()),
                stated_default: want.stated_default,
            },
            language,
            context,
            visited,
            depth + 1,
            members,
        );
    }

    // An `export *` forwards every name but `default` (ES modules): a default
    // an export clause hands on is never read through one, so a module that
    // states no default of its own hands on none. A default import of the
    // module itself still reads through it (KNOWN_DIFFS).
    if want.is_default && want.stated_default {
        return None;
    }

    // `export * from './other'`: every forwarding source, the barrel-of-
    // barrels case. A source's own export of the name answers before any
    // source's member of an object, whichever `export *` line comes first
    // (upstream #3233): the members are a second pass, over the same sources
    // afresh. At most two passes, and only at the top of a walk.
    let wildcards: Vec<&String> = re_exports
        .iter()
        .filter_map(|rex| match rex {
            ReExport::Wildcard { source } => Some(source),
            _ => None,
        })
        .collect();
    let passes: &[MemberAnswers] = if members == MemberAnswers::After && !wildcards.is_empty() {
        &[MemberAnswers::No, MemberAnswers::Yes]
    } else {
        std::slice::from_ref(&members)
    };
    let before = (passes.len() > 1).then(|| visited.clone());
    // What a walk around this one noted, kept while this one notes its own.
    let outer = (passes.len() > 1).then(|| MEMBER_PASSED_OVER.with(|noted| noted.replace(false)));
    let mut found = None;
    for (index, &pass) in passes.iter().enumerate() {
        if index > 0 {
            // The second pass decides differently from the first only where
            // the first passed over a member that matched the name: without
            // one it walks the same files the same way, to no answer.
            if !MEMBER_PASSED_OVER.with(Cell::get) {
                break;
            }
            if let Some(before) = &before {
                visited.clone_from(before);
            }
        }
        for source in &wildcards {
            if let Some(next) = resolve_import_path(source, file_path, language, context) {
                let chained = find_exported_symbol_with(
                    &next,
                    want,
                    language,
                    context,
                    visited,
                    depth + 1,
                    pass,
                );
                if chained.is_some() {
                    found = chained;
                    break;
                }
            }
        }
        if found.is_some() {
            break;
        }
    }
    if let Some(outer) = outer {
        MEMBER_PASSED_OVER.with(|noted| noted.set(outer));
    }
    found
}

thread_local! {
    /// Whether a walk that takes no member ([`MemberAnswers::No`]) has passed
    /// over a member of something else that has the name it wants, since the
    /// walk at the top of it set it aside ([`member_answers`]).
    static MEMBER_PASSED_OVER: Cell<bool> = const { Cell::new(false) };
}

/// Whether `node`, which has the name a walk wants, may answer it under
/// `members`: anything but a member of something else in a JS-family file
/// when members are left out, and then the walk notes that it passed over
/// one, which only the second pass of an `export *` walk can take.
fn member_answers(members: MemberAnswers, node: &Node) -> bool {
    if members == MemberAnswers::No && is_js_member(node) {
        MEMBER_PASSED_OVER.with(|noted| noted.set(true));
        return false;
    }
    true
}

/// Resolve a CALL through an imported VALUE to the method on the value's own
/// type: `reproStore.notifyJoinGuildStatus()` where the exporting file declares
/// `export const reproStore = new ReproStore()` (#1292, upstream `2ec877b`).
///
/// The same-file form of this call already resolves through local-variable
/// receiver inference (#1108); this is the cross-file/import half. The type is
/// recovered ONLY from the value's OWN declaration lines in the exporting file
/// (the shared #1108 pattern table), so a same-named local elsewhere in that
/// file cannot donate a type. The member is then resolved AND VALIDATED on that
/// type by [`resolve_method_on_type`] (an ES module's value by
/// [`crate::name_matcher::resolve_method_on_imported_value`], which walks no
/// supertype where the edges are read), so a failed inference or a type that
/// does not declare the member returns `None` and the caller keeps its existing
/// constant edge — never a fabricated one. Calls only: a plain member READ still
/// references the value.
fn resolve_imported_instance_member(
    value: &Node,
    reference: &RefView,
    local_name: &str,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind != codegraph_core::types::EdgeKind::Calls {
        return None;
    }
    if !matches!(value.kind, NodeKind::Constant | NodeKind::Variable) {
        return None;
    }
    let prefix = format!("{local_name}.");
    let remainder = reference.reference_name.strip_prefix(&prefix)?;
    let member = remainder.split('.').next().filter(|s| !s.is_empty())?;

    // What the patterns read off the value's own declaration lines depends
    // on the value alone: its file's facts remember it per value node, so a
    // call through the value neither re-reads its file nor compiles the
    // patterns for its name again (W7-24 cost, OD-B73).
    let facts = context.source_facts(&value.file_path)?;
    // A namespace's type (`winston.Logger`) is read only where the value's
    // file binds it to a project declaration: a package's names no project
    // class, and the strategies by name would take any `Logger`.
    let binds = |written: &str| {
        matches!(
            crate::ts_typed_receivers::ts_import_binding(
                written,
                &value.file_path,
                value.language,
                reference,
                context,
            ),
            crate::ts_typed_receivers::TsImportBinding::Declared { .. }
        )
    };
    let declared =
        facts.value_declared_types(&value.id, |facts| declared_types_of(value, facts, &binds));
    let es_value = is_esm_import_language(value.language);
    for (written, type_name) in declared.iter() {
        let resolved = if es_value {
            // Several classes may share the name. The value's file says which
            // one: the class it imports under that name, or else the one it
            // declares (upstream #2644, OD-B57).
            let declaring = ts_imported_type_file(
                written,
                &value.file_path,
                value.language,
                reference,
                context,
            )
            .unwrap_or_else(|| value.file_path.clone());
            crate::name_matcher::resolve_method_on_imported_value(
                type_name,
                member,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
                Some(&declaring),
            )
        } else {
            resolve_method_on_type(
                type_name,
                member,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
                None,
                0,
            )
        };
        if resolved.is_some() {
            return resolved;
        }
    }
    None
}

/// The `(written, normalized)` types the receiver-type patterns read, in
/// their order, off the declaration lines of `value` in its file (`facts`):
/// [`resolve_imported_instance_member`]'s candidates, each tried in turn. A
/// TS/JS namespace member annotation counts only when `binds` says the
/// value's file binds it to a project declaration.
fn declared_types_of(
    value: &Node,
    facts: &SourceFacts,
    binds: &dyn Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let lines: Vec<&str> = facts
        .source()
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    let start = (value.start_line.max(1) - 1) as usize;
    let end = (value.end_line.max(value.start_line) as usize).min(lines.len());
    if start >= end {
        return Vec::new();
    }
    let decl_slice = lines[start..end].join("\n");

    let escaped = regex_escape(&value.name);
    let mut declared = Vec::new();
    for (pattern, check) in local_receiver_type_patterns(value.language, &escaped) {
        let Some(captures) = pattern.captures(&decl_slice) else {
            continue;
        };
        let (Some(whole), Some(captured)) = (captures.get(0), captures.get(1)) else {
            continue;
        };
        if !check.passes(&decl_slice, whole, captured) {
            continue;
        }
        if crate::ts_typed_receivers::is_esm_family(value.language)
            && crate::name_matcher::is_namespace_member_annotation(
                whole.as_str(),
                captured.as_str(),
            )
            && !binds(captured.as_str())
        {
            continue;
        }
        let Some(type_name) = normalize_inferred_type_name(captured.as_str()) else {
            continue;
        };
        declared.push((captured.as_str().to_string(), type_name));
    }
    declared
}

fn is_static_member_container(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Union
            | NodeKind::Interface
            | NodeKind::Enum
            | NodeKind::Trait
            | NodeKind::Protocol
    )
}

/// Resolve `Container.member` — a static method/property access on a NAMED class
/// import — down to the member node, given the already-resolved container.
///
/// Ports `resolveStaticMember` (import-resolver.ts:1937-1958). Returns `None`
/// when the container is not a static-member container, the reference is not a
/// `Container.member...` access, or no same-file member matches; the caller then
/// keeps the container as the resolution target.
fn resolve_static_member(
    container: &Node,
    reference: &RefView,
    local_name: &str,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    if !is_static_member_container(container.kind) {
        return None;
    }
    let prefix = format!("{local_name}.");
    let remainder = reference.reference_name.strip_prefix(&prefix)?;
    let member = remainder.split('.').next().filter(|s| !s.is_empty())?;

    let qualified = format!("{}::{}", container.qualified_name, member);
    let mut candidates: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&qualified)
        .into_iter()
        .filter(|n| n.file_path == container.file_path)
        .collect();
    if candidates.is_empty() {
        return None;
    }

    if reference.reference_kind == codegraph_core::types::EdgeKind::Calls {
        if let Some(callable) = candidates
            .iter()
            .find(|n| matches!(n.kind, NodeKind::Method | NodeKind::Function))
        {
            return Some(callable.as_ref().clone());
        }
    }
    Some(candidates.swap_remove(0).as_ref().clone())
}

/// Go cross-package call `pkga.FuncX` → the exported member in the package
/// directory the import maps to. Ports `resolveGoCrossPackageReference`
/// (import-resolver.ts, issue #388), with #2322's package directories: a
/// bare name the source writes through a package (`store.Manager` in a field
/// or a signature, which the index keeps as `Manager`) is that package's
/// too, and a link inside a longer chain (`s.db.Get`, kept as `db.Get`) is
/// no package's.
fn resolve_go_cross_package_reference(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let Some(dot_idx) = reference.reference_name.find('.') else {
        let import = crate::go_packages::go_ref_qualifier(reference, context)?;
        return find_go_package_member(&reference.reference_name, &import, reference, context);
    };
    if dot_idx == 0 || crate::go_packages::is_go_chain_link(reference, context) {
        return None;
    }
    // A parameter or local named like the import holds the call there:
    // `store := newStore()`, then `store.Get(k)` is no call into package
    // store (upstream #2448).
    crate::go_packages::go_ref_qualifier(reference, context)?;
    let receiver = &reference.reference_name[..dot_idx];
    let member = &reference.reference_name[dot_idx + 1..];
    if member.is_empty() {
        return None;
    }
    imports
        .iter()
        .filter(|import| import.local_name == receiver)
        .find_map(|import| find_go_package_member(member, import, reference, context))
}

/// The exported `member` of the project package `import` names, in the
/// package's own directory (`pkga.FuncX` never lands on a `FuncX` of
/// `pkga/subpkg/`; upstream `findGoPackageMember`). `None` when the import
/// is no project package.
fn find_go_package_member(
    member: &str,
    import: &ImportMapping,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let pkg_dir = crate::go_packages::go_import_package_dir(
        &import.source,
        Some(&reference.file_path),
        context,
    )?;
    context
        .get_nodes_by_name_shared(member)
        .into_iter()
        .find(|node| {
            // A method is no member of its package: `pkg.Infof` is the
            // package's function, never a method `(*Logger).Infof` declared
            // beside it (upstream `90c5dc6f`).
            node.language == Language::Go
                && node.is_exported
                && node.kind != NodeKind::Method
                && crate::go_packages::package_dir_of(&node.file_path) == pkg_dir
        })
        .map(|node| ResolvedRef::new(reference.clone(), node.id.clone(), 0.9, ResolvedBy::Import))
}

#[derive(Default)]
struct PythonModuleMemberLookup {
    claimed: bool,
    resolved: Option<ResolvedRef>,
}

/// Classify and, when possible, resolve Python `mod.func()` where `mod` is an
/// imported MODULE (a submodule of a package or a bare `import mod`).
///
/// The `claimed` bit is as important as the successful result: once a receiver
/// is known to be a module alias, an absent or ambiguous member must stay
/// unresolved instead of falling through to a same-named global guess.
fn lookup_python_module_member(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> PythonModuleMemberLookup {
    let Some(dot_idx) = reference.reference_name.find('.') else {
        return PythonModuleMemberLookup::default();
    };
    if dot_idx == 0 {
        return PythonModuleMemberLookup::default();
    }
    let receiver = &reference.reference_name[..dot_idx];
    let Some(member) = reference.reference_name[dot_idx + 1..].split('.').next() else {
        return PythonModuleMemberLookup::default();
    };
    if member.is_empty() {
        return PythonModuleMemberLookup::default();
    }

    let matching: Vec<&ImportMapping> = imports
        .iter()
        .filter(|imp| imp.local_name == receiver)
        .collect();
    if matching.is_empty() {
        return PythonModuleMemberLookup::default();
    }

    let mut module_bindings = Vec::new();
    let mut namespace_claimed = false;
    for imp in &matching {
        let module_name = if imp.exported_name == "*" {
            imp.local_name.as_str()
        } else {
            imp.exported_name.as_str()
        };
        let module_path = if imp.is_namespace {
            namespace_claimed = true;
            imp.source.clone()
        } else if imp.source.ends_with('.') {
            format!("{}{}", imp.source, module_name)
        } else {
            format!("{}.{}", imp.source, module_name)
        };

        let resolved_path = resolve_import_path(
            &module_path,
            &reference.file_path,
            reference.language,
            context,
        )
        .or_else(|| find_python_module_file(&module_path, context, &reference.file_path));
        if let Some(resolved_path) = resolved_path {
            module_bindings.push(resolved_path);
        }
    }

    // `from pkg import Thing as Alias` is still a member import when
    // `pkg/Thing.py` does not exist. Preserve that existing path. Namespace
    // imports (`import pkg as alias`) always claim their receiver, even when the
    // module is missing, because they cannot denote a package member.
    if module_bindings.is_empty() {
        return PythonModuleMemberLookup {
            claimed: namespace_claimed,
            resolved: None,
        };
    }

    // Rebinding the same local alias is ambiguous by construction. Never select
    // whichever import happened to be visited first.
    if matching.len() != 1 || module_bindings.len() != 1 {
        return PythonModuleMemberLookup {
            claimed: true,
            resolved: None,
        };
    }

    let resolved_path = &module_bindings[0];
    if resolved_path == &reference.file_path {
        return PythonModuleMemberLookup {
            claimed: true,
            resolved: None,
        };
    }

    // The module's own top-level definition, which must be unique, or one
    // it re-exports (a package's `__init__.py`, upstream #2248).
    let own = python_top_level_symbols(resolved_path, member, context);
    let target = match own.as_slice() {
        [target] => Some(Arc::clone(target)),
        [] => python_module_symbol(resolved_path, member, context),
        _ => None,
    };
    let Some(target) = target else {
        return PythonModuleMemberLookup {
            claimed: true,
            resolved: None,
        };
    };

    PythonModuleMemberLookup {
        claimed: true,
        resolved: Some(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.85,
            ResolvedBy::Import,
        )),
    }
}

/// Whether a Python qualified reference is bound to an imported module alias.
///
/// Used by the strategy orchestrator to prevent a claimed-but-unresolved module
/// member from falling through to global name matching.
pub(crate) fn python_module_member_is_claimed(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.language != Language::Python {
        return false;
    }
    let imports = context.get_import_mappings(&reference.file_path, reference.language);
    lookup_python_module_member(reference, &imports, context).claimed
}

/// Python `from pkg.mod import member [as alias]` → `member` in the file
/// `pkg.mod` names (#1518 / #1453).
///
/// The generic import loop cannot reach this: it only ever resolves an import's
/// `source` through [`resolve_import_path`], which maps RELATIVE dotted Python
/// paths but not ABSOLUTE ones, and it then requires
/// [`find_exported_symbol`] — which gates on `is_exported`, a flag the Python
/// extractor never sets. Both halves fail, so the reference falls through to the
/// name matcher: with two same-named definitions it picks the proximity-nearest
/// (a DECOY module), and with an `as` alias it finds no node named `alias` at all
/// and emits NO edge. Upstream frames this as a line-wrapped parenthesized
/// import-list parsing bug; the single-line form fails identically, so the fix is
/// module-scoped member resolution rather than a list parser.
///
/// Deliberately narrow, so it repairs the reported defect without displacing an
/// already-correct resolution chain:
///   * `Imports` references keep their own module/file resolution.
///   * Unaliased FUNCTION-REF references keep the strictly-gated #756 path;
///     aliased member values need this import binding because no target node is
///     named after the local alias.
///   * Only the BARE reference form (`member()`) is handled; a `Member.attr()`
///     tail stays with `resolve_python_module_member` and the method matcher.
fn resolve_python_from_import_member(
    reference: &RefView,
    imports: &[ImportMapping],
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind == codegraph_core::types::EdgeKind::Imports
        || reference.reference_name.contains('.')
        || reference.reference_name.is_empty()
    {
        return None;
    }

    let matching = imports
        .iter()
        .filter(|imp| imp.local_name == reference.reference_name)
        .filter(|imp| {
            !imp.is_namespace
                && !imp.is_default
                && !imp.exported_name.is_empty()
                && !imp.source.is_empty()
                && imp.source != imp.local_name
                && (!reference.is_function_ref || imp.local_name != imp.exported_name)
        })
        .collect::<Vec<_>>();
    if matching.len() != 1 {
        return None;
    }
    let imp = matching[0];

    // Relative dotted sources resolve lexically; absolute ones need the
    // dotted-module file lookup (`pkg.mod` → `pkg/mod.py`).
    let module_file = resolve_import_path(
        &imp.source,
        &reference.file_path,
        reference.language,
        context,
    )
    .or_else(|| find_python_module_file(&imp.source, context, &reference.file_path))?;
    if module_file == reference.file_path {
        return None;
    }

    let targets = context
        .get_nodes_in_file_shared(&module_file)
        .into_iter()
        .filter(|node| {
            node.name == imp.exported_name
                && matches!(
                    node.kind,
                    NodeKind::Function | NodeKind::Class | NodeKind::Variable | NodeKind::Constant
                )
        })
        .collect::<Vec<_>>();
    if targets.len() != 1 {
        return None;
    }
    Some(ResolvedRef::new(
        reference.clone(),
        targets[0].id.clone(),
        0.9,
        ResolvedBy::Import,
    ))
}

/// Python absolute dotted module import `import a.b.c` → its file (the Django
/// `AppConfig.ready()` side-effect-import pattern). Ports
/// `resolvePythonAbsoluteModule` (import-resolver.ts).
fn resolve_python_absolute_module(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference.reference_kind != codegraph_core::types::EdgeKind::Imports {
        return None;
    }
    if !reference.reference_name.contains('.') {
        return None;
    }
    let hit_id = find_python_module_file(&reference.reference_name, context, &reference.file_path)
        .and_then(|path| {
            context
                .get_nodes_in_file_shared(&path)
                .into_iter()
                .find(|n| n.kind == NodeKind::File)
                .map(|n| n.id.clone())
        })?;
    Some(ResolvedRef::new(
        reference.clone(),
        hit_id,
        0.9,
        ResolvedBy::Import,
    ))
}

/// How many modules deep a Python re-export walk goes (upstream #2247).
const PYTHON_REEXPORT_DEPTH: usize = 3;

/// The top-level classes, functions and values named `name` in the Python
/// module `file`, in source order.
fn python_top_level_symbols(
    file: &str,
    name: &str,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let mut symbols: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(file)
        .into_iter()
        .filter(|node| {
            node.name == name
                && !node.qualified_name.contains("::")
                && matches!(
                    node.kind,
                    NodeKind::Class | NodeKind::Function | NodeKind::Variable | NodeKind::Constant
                )
        })
        .collect();
    symbols.sort_by(|a, b| {
        (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
    });
    symbols
}

/// The definition the Python module `file` offers as `name` (upstream #2247
/// `pythonModuleSymbol`): its own top-level class, function or value, else
/// the one it re-exports by name (`from .tokens import Token`) or through a
/// star import (`from .users import *`), three modules deep.
///
/// Where upstream takes the first hit, this fails closed: two imports
/// rebinding the name (`try: from .fast import Parser` / `except
/// ImportError: from .slow import Parser`), or star-imported modules
/// offering different definitions, leave it unresolved. Each `(module, name,
/// depth)` answer is memoised for the pass; the walk is a function of the
/// files alone, so the order in which references ask cannot change it.
pub(crate) fn python_module_symbol(
    file: &str,
    name: &str,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    python_module_symbol_at(file, name, context, 0)
}

fn python_module_symbol_at(
    file: &str,
    name: &str,
    context: &dyn ResolutionContext,
    depth: usize,
) -> Option<Arc<Node>> {
    let compute = || python_module_symbol_uncached(file, name, context, depth);
    let id = match context.source_facts(file) {
        Some(facts) => facts.python_module_symbol(name, depth, compute),
        None => compute(),
    }?;
    context.get_node_by_id_shared(&id)
}

fn python_module_symbol_uncached(
    file: &str,
    name: &str,
    context: &dyn ResolutionContext,
    depth: usize,
) -> Option<String> {
    if let Some(own) = python_top_level_symbols(file, name, context).first() {
        return Some(own.id.clone());
    }
    if depth >= PYTHON_REEXPORT_DEPTH {
        return None;
    }
    let follow = |source: &str, exported: &str| {
        let target = python_import_target(source, file, context)?;
        python_module_symbol_at(&target, exported, context, depth + 1)
    };
    let named: Vec<ImportMapping> = context
        .get_import_mappings(file, Language::Python)
        .into_iter()
        .filter(|imp| !imp.is_namespace && imp.local_name == name)
        .collect();
    match named.as_slice() {
        [] => {}
        [imp] => {
            if let Some(node) = follow(&imp.source, &imp.exported_name) {
                return Some(node.id.clone());
            }
        }
        _ => return None,
    }
    // A star import is not among the import mappings: read it here.
    let mut found: Option<Arc<Node>> = None;
    for source in python_star_imports(file, context) {
        let Some(node) = follow(&source, name) else {
            continue;
        };
        if found.as_ref().is_some_and(|seen| seen.id != node.id) {
            return None;
        }
        found = Some(node);
    }
    found.map(|node| node.id.clone())
}

/// The file a Python import of `source` in `file` names, other than `file`.
fn python_import_target(
    source: &str,
    file: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    resolve_import_path(source, file, Language::Python, context)
        .or_else(|| find_python_module_file(source, context, file))
        .filter(|target| target != file)
}

/// The modules Python `code` star-imports (`from .users import *`), in
/// source order.
fn python_star_modules(code: &str) -> Vec<String> {
    static STAR: OnceLock<Regex> = OnceLock::new();
    let star = STAR.get_or_init(|| {
        Regex::new(r"(?m)^\s*from\s+([\w.]+)\s+import\s+\*").expect("python star import")
    });
    star.captures_iter(code)
        .filter_map(|captures| captures.get(1))
        .map(|module| module.as_str().to_string())
        .collect()
}

/// The modules `file` star-imports, read from its code (comments and
/// docstrings blanked).
fn python_star_imports(file: &str, context: &dyn ResolutionContext) -> Vec<String> {
    context
        .source_facts(file)
        .map(|facts| python_star_modules(facts.python_comment_free().0))
        .unwrap_or_default()
}

/// The names a Python import statement of `file` can re-export to the files
/// that import `file`, as [`python_module_symbol`] reads them: what a `from
/// … import a, b as c` binds, and for `from m import *` every name module
/// `m` offers, its own top-level definitions and what it re-exports in turn,
/// as deep as the walk looks. Sync touches these when the statement comes or
/// goes, since an importer's name then moves without any node of that name
/// changing.
pub fn python_reexported_names(
    file: &str,
    statement: &str,
    context: &dyn ResolutionContext,
) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = extract_import_mappings(statement, Language::Python)
        .into_iter()
        .filter(|mapping| !mapping.is_namespace)
        .map(|mapping| mapping.local_name)
        .collect();
    let code = crate::strip_comments::strip_comments_for_regex(
        statement,
        crate::strip_comments::CommentLang::Python,
    );
    let mut seen = std::collections::HashMap::new();
    for module in python_star_modules(&code) {
        if let Some(target) = python_import_target(&module, file, context) {
            python_offered_names(&target, 1, context, &mut names, &mut seen);
        }
    }
    names
}

/// Every name the walk can find in the Python module `file` when it arrives
/// there `depth` modules deep.
fn python_offered_names(
    file: &str,
    depth: usize,
    context: &dyn ResolutionContext,
    names: &mut BTreeSet<String>,
    seen: &mut std::collections::HashMap<String, usize>,
) {
    // A module already read at this depth or shallower offered all of this.
    if seen.get(file).is_some_and(|&at| at <= depth) {
        return;
    }
    seen.insert(file.to_string(), depth);
    names.extend(
        context
            .get_nodes_in_file_shared(file)
            .into_iter()
            .filter(|node| {
                !node.qualified_name.contains("::")
                    && matches!(
                        node.kind,
                        NodeKind::Class
                            | NodeKind::Function
                            | NodeKind::Variable
                            | NodeKind::Constant
                    )
            })
            .map(|node| node.name.clone()),
    );
    if depth >= PYTHON_REEXPORT_DEPTH {
        return;
    }
    names.extend(
        context
            .get_import_mappings(file, Language::Python)
            .into_iter()
            .filter(|mapping| !mapping.is_namespace)
            .map(|mapping| mapping.local_name),
    );
    for module in python_star_imports(file, context) {
        if let Some(target) = python_import_target(&module, file, context) {
            python_offered_names(&target, depth + 1, context, names, seen);
        }
    }
}

/// The names a Python import statement of the package `init` (its
/// `__init__.py`) binds there, but the package's own submodules: `from .
/// import views`, or the package by its dotted name (`from redash import
/// settings` in `redash/__init__.py`), binds the submodule itself; `import
/// a.b` binds `a`.
fn python_statement_bindings<'a>(
    statement: &str,
    init: &'a str,
) -> impl Iterator<Item = String> + 'a {
    let package = init.rsplit_once('/').map_or("", |(dir, _)| dir);
    extract_import_mappings(statement, Language::Python)
        .into_iter()
        .filter(move |mapping| {
            let path = mapping.source.replace('.', "/");
            mapping.source != "."
                && (mapping.source.starts_with('.')
                    || (package != path && !package.ends_with(&format!("/{path}"))))
        })
        .map(|mapping| match mapping.source.split_once('.') {
            Some((head, tail))
                if mapping.is_namespace && tail.rsplit('.').next() == Some(&mapping.local_name) =>
            {
                head.to_string()
            }
            _ => mapping.local_name,
        })
}

/// Whether `node`, one of a Python module's, binds `name` in it: a top-level
/// class, function or value of that name, or an import statement binding it.
fn python_binds(node: &Node, name: &str) -> bool {
    match node.kind {
        NodeKind::Class | NodeKind::Function | NodeKind::Variable | NodeKind::Constant => {
            node.name == name && !node.qualified_name.contains("::")
        }
        NodeKind::Import => node.signature.as_deref().is_some_and(|statement| {
            statement.contains(name)
                && python_statement_bindings(statement, &node.file_path).any(|n| n == name)
        }),
        _ => false,
    }
}

/// The names the Python package whose `__init__.py` holds `nodes` binds
/// itself ([`python_package_binds`]), as sync compares them.
pub fn python_package_bindings(nodes: &[Node]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for node in nodes {
        if node.kind == NodeKind::Import {
            names.extend(
                node.signature
                    .iter()
                    .flat_map(|s| python_statement_bindings(s, &node.file_path)),
            );
        } else if python_binds(node, &node.name) {
            names.insert(node.name.clone());
        }
    }
    names
}

/// Whether the package holding the Python submodule file `submodule`
/// (`pkg/name.py`, `pkg/name/__init__.py`) binds `name` in its
/// `__init__.py`: `from pkg import name` then takes that attribute, not the
/// submodule, as CPython's `_handle_fromlist` does (upstream
/// `pythonPackageBinds`, `6fe9dc12`). Read from the package's nodes.
fn python_package_binds(submodule: &str, name: &str, context: &dyn ResolutionContext) -> bool {
    let module = submodule.strip_suffix("/__init__.py").unwrap_or(submodule);
    let package = match module.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/__init__.py"),
        None => "__init__.py".to_string(),
    };
    package != submodule
        && context
            .get_nodes_in_file_shared(&package)
            .iter()
            .any(|node| python_binds(node, name))
}

/// Find a Python module file by its absolute dotted path (`a.b.c` →
/// `a/b/c.py` or `a/b/c/__init__.py`). Ports `findPythonModuleFile`.
pub fn find_python_module_file(
    module: &str,
    context: &dyn ResolutionContext,
    exclude_file_path: &str,
) -> Option<String> {
    if module.is_empty() || module.starts_with('.') {
        return None;
    }
    let rel = module.replace('.', "/");
    let last_seg = module.split('.').next_back()?;
    let ends_with = |p: &str, want: &str| p == want || p.ends_with(&format!("/{want}"));

    let module_file = context
        .get_nodes_by_name_shared(&format!("{last_seg}.py"))
        .into_iter()
        .find(|n| {
            n.kind == NodeKind::File
                && n.file_path != exclude_file_path
                && ends_with(&n.file_path, &format!("{rel}.py"))
        });
    if let Some(n) = module_file {
        return Some(n.file_path.clone());
    }
    context
        .get_nodes_by_name_shared("__init__.py")
        .into_iter()
        .find(|n| {
            n.kind == NodeKind::File
                && n.file_path != exclude_file_path
                && ends_with(&n.file_path, &format!("{rel}/__init__.py"))
        })
        .map(|n| n.file_path.clone())
}

/// Rust qualified path `A::B::C` → the item module `A::B` holds by the name
/// `C`, walking the crate's modules as Rust does from the one the path is
/// written in (upstream #3014 `resolveRustPathReference`,
/// [`crate::rust_modules::path_target`]). `None` when the prefix is no module
/// path the project holds (`Widget::new`: `Widget` is a struct), so
/// associated-function calls and variant paths fall through untouched.
fn resolve_rust_path_reference(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let target = crate::rust_modules::path_target(reference, context)?;
    Some(ResolvedRef::new(
        reference.clone(),
        target.id.clone(),
        0.9,
        ResolvedBy::Import,
    ))
}

/// The crate-root directory (holds an indexed `lib.rs`/`main.rs`), walking up
/// from a file. Paths are project-relative POSIX. Ports `rustCrateRootDir`.
fn rust_crate_root_dir(from_file: &str, context: &dyn ResolutionContext) -> Option<String> {
    let mut dir = pathutil::dirname(from_file);
    for _ in 0..64 {
        let lib = if dir.is_empty() {
            "lib.rs".to_string()
        } else {
            format!("{dir}/lib.rs")
        };
        let main = if dir.is_empty() {
            "main.rs".to_string()
        } else {
            format!("{dir}/main.rs")
        };
        if context.is_indexed_file(&lib) || context.is_indexed_file(&main) {
            return Some(dir);
        }
        if dir.is_empty() {
            return None;
        }
        dir = pathutil::dirname(&dir);
    }
    None
}

/// Directory under which the current file's module declares its SUBMODULES.
/// Ports `rustSelfModuleDir`.
fn rust_self_module_dir(from_file: &str) -> String {
    let base = pathutil::basename(from_file);
    let dir = pathutil::dirname(from_file);
    if matches!(base, "mod.rs" | "lib.rs" | "main.rs") {
        return dir;
    }
    let stem = base.strip_suffix(".rs").unwrap_or(base);
    if dir.is_empty() {
        stem.to_string()
    } else {
        format!("{dir}/{stem}")
    }
}

/// Walk module segments to the leaf module's file, each an indexed
/// `{segment}.rs` or else `{segment}/mod.rs`. Ports `resolveRustModuleFile`.
fn resolve_rust_module_file(
    segments: &[&str],
    from_file: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    if segments.is_empty() {
        return None;
    }
    let resolve_under = |start_dir: Option<String>, rest: &[&str]| -> Option<String> {
        let mut dir = start_dir?;
        let mut target_file: Option<String> = None;
        for seg in rest {
            if matches!(*seg, "self" | "crate" | "super") {
                continue;
            }
            let as_file = if dir.is_empty() {
                format!("{seg}.rs")
            } else {
                format!("{dir}/{seg}.rs")
            };
            let as_mod = if dir.is_empty() {
                format!("{seg}/mod.rs")
            } else {
                format!("{dir}/{seg}/mod.rs")
            };
            if context.is_indexed_file(&as_file) {
                target_file = Some(as_file);
            } else if context.is_indexed_file(&as_mod) {
                target_file = Some(as_mod);
            } else {
                return None;
            }
            dir = if dir.is_empty() {
                (*seg).to_string()
            } else {
                format!("{dir}/{seg}")
            };
        }
        target_file
    };

    let first = segments[0];
    if first == "crate" {
        return resolve_under(rust_crate_root_dir(from_file, context), &segments[1..]);
    }
    if first == "self" {
        return resolve_under(Some(rust_self_module_dir(from_file)), &segments[1..]);
    }
    if first == "super" {
        let supers = segments.iter().take_while(|s| **s == "super").count();
        let mut dir = Some(rust_self_module_dir(from_file));
        for _ in 0..supers {
            dir = dir.filter(|d| !d.is_empty()).map(|d| pathutil::dirname(&d));
        }
        return resolve_under(dir, &segments[supers..]);
    }
    // Bare path: try self-relative (2018 edition submodule) first, then crate.
    resolve_under(Some(rust_self_module_dir(from_file)), segments)
        .or_else(|| resolve_under(rust_crate_root_dir(from_file, context), segments))
}

/// Lua / Luau `require("a.b.c")` dotted module path → module file. Ports
/// `resolveLuaRequire`: the dots become slashes, and the first of `p.lua`,
/// `p.luau`, `p/init.lua`, `p/init.luau` an indexed file ends with wins, the
/// file sharing the longest path prefix with the requiring one, unless that
/// is the requiring file itself.
///
/// A project's custom Lua module settings (#1617, W9-02) add two rules of
/// this port's own ahead of it, for a loader call and a `require` alike:
/// with any setting, the literal as written is the first candidate, a Lua
/// or Luau file only (`Require("Script/Foo.lua")`, OD-B83); and each module
/// root, in the order written, is looked in for each candidate in turn
/// before the search over the whole project. A project without settings
/// resolves exactly as before.
pub(crate) fn resolve_lua_require(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let name = &reference.reference_name;
    if name.is_empty() {
        return None;
    }
    let base = if name.contains('.') {
        name.replace('.', "/")
    } else {
        name.clone()
    };
    let loaders = context.lua_loaders();
    let suffixes = [
        format!("{base}.lua"),
        format!("{base}.luau"),
        format!("{base}/init.lua"),
        format!("{base}/init.luau"),
    ];
    // Each candidate, and whether it is the literal as written, which only
    // a Lua or Luau file answers.
    let literal = loaders.is_configured().then_some((name.as_str(), true));
    let candidates: Vec<(&str, bool)> = literal
        .into_iter()
        .chain(suffixes.iter().map(|suffix| (suffix.as_str(), false)))
        .collect();
    let resolved = |file_node: &Node| {
        ResolvedRef::new(
            reference.clone(),
            file_node.id.clone(),
            0.9,
            ResolvedBy::Import,
        )
    };
    for root in loaders.module_roots() {
        for &(candidate, lua_only) in &candidates {
            let path = if root.is_empty() {
                candidate.to_string()
            } else {
                format!("{root}/{candidate}")
            };
            if path == reference.file_path || !context.is_indexed_file(&path) {
                continue;
            }
            if let Some(file_node) = lua_module_file_node(&path, lua_only, context) {
                return Some(resolved(&file_node));
            }
        }
    }
    let shared = |a: &str, b: &str| -> usize {
        a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
    };
    for &(candidate, lua_only) in &candidates {
        // The files the suffix names, read once per pass (W5-09).
        let mut matches: Vec<String> = crate::lua_scope::lua_require_matches(candidate, context)
            .as_ref()
            .clone();
        if lua_only {
            matches.retain(|path| lua_module_file_node(path, true, context).is_some());
        }
        if matches.is_empty() {
            continue;
        }
        matches.sort_by_key(|m| std::cmp::Reverse(shared(m, &reference.file_path)));
        let best = &matches[0];
        if best == &reference.file_path {
            continue;
        }
        if let Some(file_node) = lua_module_file_node(best, false, context) {
            return Some(resolved(&file_node));
        }
    }
    None
}

/// The file node of `path`, of a Lua or Luau file when `lua_only`.
fn lua_module_file_node(
    path: &str,
    lua_only: bool,
    context: &dyn ResolutionContext,
) -> Option<std::sync::Arc<Node>> {
    context
        .get_nodes_in_file_shared(path)
        .into_iter()
        .find(|node| {
            node.kind == NodeKind::File
                && (!lua_only || matches!(node.language, Language::Lua | Language::Luau))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::path_aliases::{AliasMap, AliasPattern};
    use crate::types::{GoModule, ImportMapping, ReExport, RefView, ResolutionContext};
    use crate::workspace_packages::WorkspacePackages;
    use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
    use std::collections::{BTreeMap, BTreeSet};

    /// A fully configurable in-memory [`ResolutionContext`] for unit-testing the
    /// import resolver in isolation (no Store, no filesystem). Every collection
    /// is a plain field so each test builds exactly the graph it needs.
    #[derive(Default)]
    struct TestContext {
        project_root: String,
        existing_files: BTreeSet<String>,
        file_contents: BTreeMap<String, String>,
        nodes: Vec<Node>,
        import_mappings: BTreeMap<String, Vec<ImportMapping>>,
        re_exports: BTreeMap<String, Vec<ReExport>>,
        project_aliases: Option<AliasMap>,
        /// A directory's nearest aliases, by the directory: a file takes the
        /// longest one its path is under.
        nearest_aliases: BTreeMap<String, AliasMap>,
        workspace_packages: Option<WorkspacePackages>,
        go_module: Option<GoModule>,
        cpp_include_dirs: Vec<String>,
        /// Files on disk that the index does not hold (a `node_modules` file).
        disk_only_files: BTreeSet<String>,
        /// The project's custom Lua module settings (W9-02).
        lua_loaders: codegraph_extract::LuaLoaders,
    }

    impl ResolutionContext for TestContext {
        fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.file_path == file_path)
                .cloned()
                .collect()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name == name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.qualified_name == qualified_name)
                .cloned()
                .collect()
        }
        fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.kind == kind)
                .cloned()
                .collect()
        }
        fn file_exists(&self, file_path: &str) -> bool {
            self.existing_files.contains(file_path) || self.disk_only_files.contains(file_path)
        }
        fn read_file(&self, file_path: &str) -> Option<String> {
            self.file_contents.get(file_path).cloned()
        }
        fn get_project_root(&self) -> &str {
            &self.project_root
        }
        fn get_all_files(&self) -> Vec<String> {
            self.existing_files.iter().cloned().collect()
        }
        fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
            self.nodes
                .iter()
                .filter(|n| n.name.to_lowercase() == lower_name)
                .cloned()
                .collect()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            self.nodes.iter().find(|n| n.id == id).cloned()
        }
        fn get_import_mappings(&self, file_path: &str, _language: Language) -> Vec<ImportMapping> {
            self.import_mappings
                .get(file_path)
                .cloned()
                .unwrap_or_default()
        }
        fn get_project_aliases(&self) -> Option<AliasMap> {
            self.project_aliases.clone()
        }
        fn get_nearest_aliases(&self, from_file: &str) -> Option<AliasMap> {
            self.nearest_aliases
                .iter()
                .filter(|(dir, _)| from_file.starts_with(&format!("{dir}/")))
                .max_by_key(|(dir, _)| dir.len())
                .map(|(_, aliases)| aliases.clone())
        }
        fn get_workspace_packages(&self) -> Option<WorkspacePackages> {
            self.workspace_packages.clone()
        }
        fn get_go_module(&self) -> Option<GoModule> {
            self.go_module.clone()
        }
        fn get_re_exports(&self, file_path: &str, _language: Language) -> Vec<ReExport> {
            self.re_exports.get(file_path).cloned().unwrap_or_default()
        }
        fn get_cpp_include_dirs(&self) -> Vec<String> {
            self.cpp_include_dirs.clone()
        }
        fn lua_loaders(&self) -> &codegraph_extract::LuaLoaders {
            &self.lua_loaders
        }
    }

    fn node(id: &str, name: &str, kind: NodeKind, file_path: &str, language: Language) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file_path.to_string(),
            language,
            start_line: 1,
            end_line: 1,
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

    fn exported(mut n: Node) -> Node {
        n.is_exported = true;
        n
    }

    fn file_node(file_path: &str, language: Language) -> Node {
        node(
            &format!("file:{file_path}"),
            pathutil::basename(file_path),
            NodeKind::File,
            file_path,
            language,
        )
    }

    fn reference(name: &str, kind: EdgeKind, file_path: &str, language: Language) -> RefView {
        RefView {
            row_id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line: 1,
            column: 0,
            file_path: file_path.to_string(),
            language,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    fn mapping(local: &str, exported: &str, source: &str) -> ImportMapping {
        ImportMapping {
            local_name: local.to_string(),
            exported_name: exported.to_string(),
            source: source.to_string(),
            is_default: false,
            is_namespace: false,
        }
    }

    // ---- Tier 2 item 6: import locality (#1537/#1536) ----------------------

    #[test]
    fn rust_use_bindings_cover_groups_aliases_and_globs() {
        let bindings = extract_rust_use_bindings(concat!(
            "use std::error::Error;\n",
            "use crate::ports::Sha256Port;\n",
            "use std::collections::{BTreeMap, HashMap};\n",
            "use core::fmt::{self, Display as Disp};\n",
            "pub use crate::api::Public;\n",
            "use std::io::*;\n",
        ));
        let by_local = |local: &str| -> Option<String> {
            bindings
                .iter()
                .find(|(l, _)| l == local)
                .map(|(_, path)| path.clone())
        };
        assert_eq!(by_local("Error").as_deref(), Some("std::error::Error"));
        assert_eq!(
            by_local("Sha256Port").as_deref(),
            Some("crate::ports::Sha256Port")
        );
        assert_eq!(
            by_local("BTreeMap").as_deref(),
            Some("std::collections::BTreeMap")
        );
        assert_eq!(
            by_local("HashMap").as_deref(),
            Some("std::collections::HashMap")
        );
        // `self` in a group binds the module name; `as` binds the alias.
        assert_eq!(by_local("fmt").as_deref(), Some("core::fmt::self"));
        assert_eq!(by_local("Disp").as_deref(), Some("core::fmt::Display"));
        assert_eq!(by_local("Public").as_deref(), Some("crate::api::Public"));
        // A glob binds no nameable symbol.
        assert!(
            !bindings.iter().any(|(l, _)| l == "*"),
            "a glob must not produce a binding: {bindings:?}"
        );
    }

    fn owned_bindings(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(local, path)| ((*local).to_string(), (*path).to_string()))
            .collect()
    }

    /// A `use` ends at its own `;`, as Rust reads one: what follows on its
    /// line is no part of its tree, and a `use` after it is read on its own.
    /// The second and third lines are two of this repository's test-source
    /// lines, whose strings write `\n` between a `use` and more text.
    #[test]
    fn rust_use_bindings_end_each_use_at_its_semicolon() {
        let cases: [(&str, &[(&str, &str)]); 7] = [
            (
                "use m::{b, c}; fn f() { b(); c(); }",
                &[("b", "m::b"), ("c", "m::c")],
            ),
            (
                "     use prelude::{take as consume, Guard};\\npub fn work() {\\n    consume();\\n}\\n\\",
                &[("consume", "prelude::take"), ("Guard", "prelude::Guard")],
            ),
            (
                "                 use std::io::x;\\npub use crate::{first}::*;\\npub use crate::{second}::*;\\n\\",
                &[("x", "std::io::x")],
            ),
            ("use a::{b}; struct S {}", &[("b", "a::b")]),
            ("use a::b; use c::d;", &[("b", "a::b"), ("d", "c::d")]),
            (
                "pub use a::b; use c::{d, e as f}; fn g() {}",
                &[("b", "a::b"), ("d", "c::d"), ("f", "c::e")],
            ),
            ("use a::{b} /* x */; // }", &[("b", "a::b")]),
        ];
        for (line, want) in cases {
            assert_eq!(
                extract_rust_use_bindings(line),
                owned_bindings(want),
                "{line:?}"
            );
        }
        // Code after the `;` that is no `use` ends the line's reading.
        assert_eq!(
            extract_rust_use_bindings("use a::b; fn f() {} use c::d;"),
            owned_bindings(&[("b", "a::b")])
        );
    }

    /// A tree whose braces don't pair binds nothing: a `}` before its `{`, a
    /// `{` that never closes, a `}` that closes nothing before the `;`, even
    /// one in a comment.
    #[test]
    fn rust_use_bindings_bind_nothing_from_braces_that_dont_pair() {
        for line in [
            "use a::{b, c;",
            "use a::b};",
            "use {",
            "use }",
            "use a::}b{;",
            "use a::{b, {c};",
            "pub use a::{b}}; use c::d;",
            "use {a}{b};",
            "use a::{b} /* } */;",
        ] {
            assert_eq!(extract_rust_use_bindings(line), Vec::new(), "{line:?}");
        }
    }

    /// No line of `use` tree pieces makes the reader panic, whatever their
    /// order: names (one non-ASCII), `::`, braces, commas, `;`, globs, `as`,
    /// `self`, whitespace and quotes.
    #[test]
    fn rust_use_bindings_never_panic_on_generated_use_lines() {
        let pieces = [
            "use ", "pub use ", "use", "a", "b2", "_c", "\u{e9}", "\u{540d}", "::", "{", "}", ",",
            ";", "*", " as ", "as", "self", "super", " ", "\t", "\"", "'", "r#", "$crate",
        ];
        let mut seed: u64 = 0x5eed_1340;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        for _ in 0..100_000 {
            let mut line = ["use ", "pub use ", ""][next() % 3].to_string();
            for _ in 0..next() % 16 {
                line.push_str(pieces[next() % pieces.len()]);
            }
            let read = std::panic::catch_unwind(|| extract_rust_use_bindings(&line));
            assert!(read.is_ok(), "{line:?}");
        }
    }

    /// A `use` line whose tree nests `depth` groups: `use a::{a::{…x}…};`.
    fn nested_use_line(depth: usize) -> String {
        format!("use {}x{};", "a::{".repeat(depth), "}".repeat(depth))
    }

    /// A `use` tree 30,000 groups deep, as deep as the extractor's own
    /// deep-nesting contract (codegraph-extract/tests/deep_nesting.rs), is
    /// read on a 1 MiB stack, in code and on a line of a string, which this
    /// reader reads as written. It binds nothing; the file's other `use`
    /// binds.
    #[test]
    fn rust_use_bindings_read_a_tree_30000_groups_deep_on_a_small_stack() {
        let deep = nested_use_line(30_000);
        let files = [
            format!("use crate::m::b;\n{deep}\npub fn g() {{}}\n"),
            format!("use crate::m::b;\npub const T: &str = r#\"\n{deep}\n\"#;\npub fn g() {{}}\n"),
        ];
        let read = std::thread::Builder::new()
            .name("deep-use-tree".to_string())
            .stack_size(1024 * 1024)
            .spawn(move || files.map(|file| extract_rust_use_bindings(&file)))
            .expect("spawn a 1 MiB thread")
            .join()
            .expect("a deep use tree is read without overflowing the stack");
        for bindings in read {
            assert_eq!(bindings, owned_bindings(&[("b", "crate::m::b")]));
        }
    }

    /// A tree 64 groups deep binds; one 65 deep binds nothing, as one whose
    /// braces don't pair, and nothing after it on its line is read.
    #[test]
    fn rust_use_bindings_read_a_tree_to_64_groups_deep() {
        let path = format!("{}x", "a::".repeat(64));
        assert_eq!(
            extract_rust_use_bindings(&nested_use_line(64)),
            owned_bindings(&[("x", &path)])
        );
        assert_eq!(extract_rust_use_bindings(&nested_use_line(65)), Vec::new());
        assert_eq!(
            extract_rust_use_bindings(&format!("{} use c::d;", nested_use_line(65))),
            Vec::new()
        );
    }

    #[test]
    fn stdlib_rooted_use_is_out_of_repo_but_crate_rooted_is_not() {
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        ctx.file_contents.insert(
            "src/lib.rs".to_string(),
            "use std::error::Error;\nuse crate::ports::Sha256Port;\n".to_string(),
        );
        ctx.existing_files.insert("src/ports.rs".to_string());

        let out_of_repo = reference("Error", EdgeKind::Implements, "src/lib.rs", Language::Rust);
        assert!(
            is_bound_to_out_of_repo_module(&out_of_repo, &ctx),
            "`use std::error::Error` is out-of-repo"
        );

        // The C3 falsifier: locality keys on the STDLIB ROOT, not on whether the
        // module path resolves to a file. A workspace crate can re-export another
        // crate's modules, so `crate::…` has no local file yet is entirely in-repo
        // — the broader rule was measured deleting 13 real trait implementations.
        let in_repo = reference(
            "Sha256Port",
            EdgeKind::Implements,
            "src/lib.rs",
            Language::Rust,
        );
        assert!(
            !is_bound_to_out_of_repo_module(&in_repo, &ctx),
            "a crate-rooted `use` must stay local"
        );
    }

    #[test]
    fn reexported_sibling_crate_module_still_resolves() {
        // The C3 rejection, stated as its own case: `pub use pupil_core::ports;`
        // means `crate::ports::CacheStore` walks to NO local file, and it must
        // still count as in-repo.
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        ctx.file_contents.insert(
            "src/cache.rs".to_string(),
            "use crate::ports::CacheStore;\n".to_string(),
        );
        let r = reference(
            "CacheStore",
            EdgeKind::Implements,
            "src/cache.rs",
            Language::Rust,
        );
        assert!(
            !is_bound_to_out_of_repo_module(&r, &ctx),
            "an unresolvable but crate-rooted module path must not be judged out-of-repo"
        );
    }

    #[test]
    fn project_module_named_core_escapes_the_stdlib_root_rule() {
        // The escape hatch: a stdlib-named project module that WALKS to a real
        // file is local, so a repo with its own `core/` keeps resolving.
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        ctx.file_contents.insert(
            "src/lib.rs".to_string(),
            "use core::engine::Engine;\n".to_string(),
        );
        // A real module layout: `src/lib.rs` anchors the crate root, and `core`
        // is a declared module directory, not a bare directory on disk.
        ctx.existing_files.insert("src/lib.rs".to_string());
        ctx.existing_files.insert("src/core/mod.rs".to_string());
        ctx.existing_files.insert("src/core/engine.rs".to_string());
        let r = reference("Engine", EdgeKind::Implements, "src/lib.rs", Language::Rust);
        assert!(
            !is_bound_to_out_of_repo_module(&r, &ctx),
            "a stdlib-named project module that resolves to a file is local"
        );
    }

    #[test]
    fn npm_specifier_binding_is_out_of_repo_in_every_sfc_language() {
        for language in [
            Language::TypeScript,
            Language::Svelte,
            Language::Vue,
            Language::Astro,
            Language::ArkTs,
        ] {
            let mut ctx = TestContext {
                project_root: "/proj".to_string(),
                ..Default::default()
            };
            ctx.import_mappings.insert(
                "src/Box.svelte".to_string(),
                vec![mapping("Serializable", "Serializable", "some-npm-pkg")],
            );
            let r = reference(
                "Serializable",
                EdgeKind::Implements,
                "src/Box.svelte",
                language,
            );
            assert!(
                is_bound_to_out_of_repo_module(&r, &ctx),
                "an npm specifier must read as out-of-repo in {language:?}"
            );
        }
    }

    #[test]
    fn relative_specifier_binding_stays_local() {
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        ctx.import_mappings.insert(
            "src/box.ts".to_string(),
            vec![mapping("Shape", "Shape", "./shape")],
        );
        let r = reference(
            "Shape",
            EdgeKind::Implements,
            "src/box.ts",
            Language::TypeScript,
        );
        assert!(
            !is_bound_to_out_of_repo_module(&r, &ctx),
            "a relative specifier is never out-of-repo"
        );
    }

    #[test]
    fn languages_without_an_oracle_abstain() {
        // JVM and Python use dedicated FQN/module matchers rather than
        // `resolve_import_path`, so the locality gate must not claim to know.
        for language in [
            Language::Java,
            Language::Kotlin,
            Language::Python,
            Language::Go,
        ] {
            let mut ctx = TestContext {
                project_root: "/proj".to_string(),
                ..Default::default()
            };
            ctx.import_mappings.insert(
                "src/A.java".to_string(),
                vec![mapping(
                    "Serializable",
                    "Serializable",
                    "java.io.Serializable",
                )],
            );
            let r = reference("Serializable", EdgeKind::Implements, "src/A.java", language);
            assert!(
                !is_bound_to_out_of_repo_module(&r, &ctx),
                "{language:?} has no trustworthy oracle and must abstain"
            );
        }
    }

    fn alias(prefix: &str, has_wildcard: bool, replacement: &str) -> AliasPattern {
        AliasPattern {
            prefix: prefix.to_string(),
            suffix: String::new(),
            has_wildcard,
            replacements: vec![replacement.to_string()],
        }
    }

    /// Upstream #2437: a catch-all `"*"` alias has an empty prefix, which every
    /// package specifier starts with, so matching it proves nothing. A binding
    /// is local only when an alias maps it to an indexed file.
    #[test]
    fn catch_all_alias_never_makes_a_package_binding_local() {
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            project_aliases: Some(AliasMap {
                base_url: "/proj".to_string(),
                declares_base_url: false,
                // In the loader's specificity order: longest prefix first.
                patterns: vec![
                    alias("@lib/", true, "lib/*"),
                    alias("", true, "./typings/*"),
                ],
            }),
            ..Default::default()
        };
        ctx.existing_files.insert("lib/thing.ts".to_string());
        ctx.import_mappings.insert(
            "src/App.tsx".to_string(),
            vec![
                mapping("Typography", "Typography", "@mui/material"),
                mapping("Thing", "Thing", "@lib/thing"),
            ],
        );
        let package = reference(
            "Typography",
            EdgeKind::Imports,
            "src/App.tsx",
            Language::Tsx,
        );
        assert!(
            is_bound_to_out_of_repo_module(&package, &ctx),
            "a catch-all alias must not make `@mui/material` local"
        );
        let aliased = reference("Thing", EdgeKind::Imports, "src/App.tsx", Language::Tsx);
        assert!(
            !is_bound_to_out_of_repo_module(&aliased, &ctx),
            "an alias that maps the import to an indexed file keeps it local"
        );
        // Rewritten for upstream #2649: the catch-all's empty prefix no
        // longer makes every package local; what it names is the app's own
        // config's to read (`resolve_from_own_config`), and here it names no
        // indexed file.
        assert!(is_external_import("@mui/material", Language::Tsx, &ctx));
        assert_eq!(
            resolve_import_path("@mui/material", "src/App.tsx", Language::Tsx, &ctx),
            None
        );
    }

    /// Upstream #2437: an alias that lands on a file outside the index, such as
    /// one under `node_modules`, does not make the binding the project's.
    #[test]
    fn alias_onto_a_file_outside_the_index_is_out_of_repo() {
        let mut ctx = TestContext {
            project_root: "/proj".to_string(),
            project_aliases: Some(AliasMap {
                base_url: "/proj".to_string(),
                declares_base_url: false,
                patterns: vec![alias("lit/format", false, "./node_modules/lit/format.js")],
            }),
            ..Default::default()
        };
        ctx.disk_only_files
            .insert("node_modules/lit/format.js".to_string());
        ctx.import_mappings.insert(
            "src/card.ts".to_string(),
            vec![mapping("format", "format", "lit/format")],
        );
        let r = reference(
            "format",
            EdgeKind::Imports,
            "src/card.ts",
            Language::TypeScript,
        );
        assert!(
            is_bound_to_out_of_repo_module(&r, &ctx),
            "an alias into node_modules is out of the repository"
        );

        // The same alias onto a file the index holds is the project's.
        ctx.disk_only_files.clear();
        ctx.existing_files
            .insert("node_modules/lit/format.js".to_string());
        assert!(!is_bound_to_out_of_repo_module(&r, &ctx));
    }

    #[test]
    fn extension_resolution_covers_all_language_arms() {
        assert!(extension_resolution(Language::TypeScript).contains(&".ts"));
        assert!(extension_resolution(Language::JavaScript).contains(&".js"));
        assert!(extension_resolution(Language::Tsx).contains(&".tsx"));
        assert!(extension_resolution(Language::Jsx).contains(&".jsx"));
        assert!(extension_resolution(Language::Svelte).contains(&".svelte"));
        assert!(extension_resolution(Language::Vue).contains(&".vue"));
        assert_eq!(
            extension_resolution(Language::Python),
            &[".py", "/__init__.py"]
        );
        assert_eq!(extension_resolution(Language::Go), &[".go"]);
        assert_eq!(extension_resolution(Language::Rust), &[".rs", "/mod.rs"]);
        assert_eq!(extension_resolution(Language::Java), &[".java"]);
        assert!(extension_resolution(Language::C).contains(&".h"));
        assert!(extension_resolution(Language::Cpp).contains(&".cpp"));
        assert_eq!(extension_resolution(Language::CSharp), &[".cs"]);
        assert_eq!(extension_resolution(Language::Php), &[".php"]);
        assert_eq!(extension_resolution(Language::Ruby), &[".rb"]);
        assert!(extension_resolution(Language::ObjC).contains(&".m"));
        assert!(extension_resolution(Language::Yaml).is_empty());
    }

    #[test]
    fn is_word_recognizes_identifiers() {
        assert!(is_word("foo_bar123"));
        assert!(!is_word(""));
        assert!(!is_word("foo-bar"));
        assert!(!is_word("a.b"));
    }

    #[test]
    fn parse_as_alias_extracts_orig_and_alias() {
        assert_eq!(
            parse_as_alias("Foo as Bar"),
            Some(("Foo".to_string(), "Bar".to_string()))
        );
        assert_eq!(parse_as_alias("Foo"), None);
    }

    #[test]
    fn parse_colon_alias_extracts_orig_and_alias() {
        assert_eq!(
            parse_js_colon_alias("foo: bar"),
            Some(("foo".to_string(), "bar".to_string()))
        );
        assert_eq!(parse_js_colon_alias("foo"), None);
        assert_eq!(
            parse_js_colon_alias("$el: $root"),
            Some(("$el".to_string(), "$root".to_string()))
        );
    }

    #[test]
    fn extract_import_mappings_dispatches_unknown_language_to_empty() {
        assert!(extract_import_mappings("anything", Language::Yaml).is_empty());
    }

    #[test]
    fn extract_js_imports_default_named_and_namespace() {
        let content = r#"
import Foo from './foo';
import { a, b as c } from './bar';
import * as ns from './baz';
"#;
        let m = extract_import_mappings(content, Language::TypeScript);
        assert!(m.iter().any(|x| x.local_name == "Foo"
            && x.exported_name == "default"
            && x.is_default
            && x.source == "./foo"));
        assert!(
            m.iter()
                .any(|x| x.local_name == "a" && x.exported_name == "a" && !x.is_default)
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "c" && x.exported_name == "b")
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "ns" && x.exported_name == "*" && x.is_namespace)
        );
    }

    /// `local<exported` (` ns` for a namespace), the shape of upstream
    /// #2134's `import-type-modifier.test.ts`.
    fn js_bindings(source: &str) -> Vec<String> {
        extract_import_mappings(source, Language::TypeScript)
            .into_iter()
            .map(|m| {
                format!(
                    "{}<{}{}",
                    m.local_name,
                    m.exported_name,
                    if m.is_namespace { " ns" } else { "" }
                )
            })
            .collect()
    }

    /// Upstream #2134: a type-only import binds its names, never `type`.
    #[test]
    fn a_type_only_import_binds_its_names_never_type() {
        assert_eq!(
            js_bindings("import type { enumUtil } from './helpers/enumUtil.js';\n"),
            ["enumUtil<enumUtil"]
        );
        assert_eq!(js_bindings("import type * as z from './z';\n"), ["z<* ns"]);
        assert_eq!(
            js_bindings("import type Foo from './foo';\n"),
            ["Foo<default"]
        );
    }

    /// Upstream #2134: an inline `type` modifier is not part of the name, and
    /// a default import that is named `type` is still one.
    #[test]
    fn an_inline_type_modifier_is_not_part_of_the_name() {
        assert_eq!(
            js_bindings("import { util, type objectUtil } from './helpers/util.js';\n"),
            ["util<util", "objectUtil<objectUtil"]
        );
        assert_eq!(
            js_bindings("import { type A as B } from './ab';\n"),
            ["B<A"]
        );
        assert_eq!(
            js_bindings("import type from './type';\n"),
            ["type<default"]
        );
    }

    fn mapping_strings(content: &str) -> Vec<String> {
        extract_js_imports(content)
            .into_iter()
            .map(|m| {
                format!(
                    "{}<{}{}{}",
                    m.local_name,
                    m.exported_name,
                    if m.is_default { " default" } else { "" },
                    if m.is_namespace { " ns" } else { "" }
                )
            })
            .collect()
    }

    #[test]
    fn import_default_as_is_the_default_import() {
        assert_eq!(
            mapping_strings(
                "import {\n  default as AppRoot,\n  ErrorBoundary as AppRootErrorBoundary,\n} from './routes/app/root';\n"
            ),
            [
                "AppRoot<default default",
                "AppRootErrorBoundary<ErrorBoundary"
            ]
        );
        assert_eq!(
            mapping_strings("import { default as Settings } from './settings';\n"),
            ["Settings<default default"]
        );
        assert_eq!(
            mapping_strings("import type { default as Config } from './config';\n"),
            ["Config<default default"]
        );
        assert_eq!(
            mapping_strings("import { type default as Config } from './config';\n"),
            ["Config<default default"]
        );
        assert_eq!(
            mapping_strings("import Main, { default as Again, helper } from './main';\n"),
            [
                "Main<default default",
                "Again<default default",
                "helper<helper"
            ]
        );
        assert_eq!(
            mapping_strings("import { defaults as d, defaultTheme as theme } from './theme';\n"),
            ["d<defaults", "theme<defaultTheme"]
        );
    }

    #[test]
    fn dollar_identifiers_are_import_bindings() {
        assert_eq!(
            mapping_strings("import items$ from './store';\n"),
            ["items$<default default"]
        );
        assert_eq!(
            mapping_strings("import $ from './dom';\n"),
            ["$<default default"]
        );
        assert_eq!(
            mapping_strings("import * as ns$ from './ns';\n"),
            ["ns$<* ns"]
        );
        assert_eq!(
            mapping_strings("import { a as b$, default as items$ } from './x';\n"),
            ["b$<a", "items$<default default"]
        );
        assert_eq!(
            mapping_strings("import type $T from './t';\n"),
            ["$T<default default"]
        );
        // A code generator's template literal is no import.
        assert!(mapping_strings("const code = `import ${name} from '${src}'`;\n").is_empty());
        assert_eq!(
            extract_re_exports(
                "export { a$ } from './a';\nexport { b as c$ } from './b';\n",
                Language::TypeScript
            )
            .into_iter()
            .filter_map(|rex| match rex {
                ReExport::Named {
                    exported_name,
                    original_name,
                    ..
                } => {
                    Some(format!("{exported_name}<{original_name}"))
                }
                _ => None,
            })
            .collect::<Vec<_>>(),
            ["a$<a$", "c$<b"]
        );
    }

    #[test]
    fn a_namespace_reexport_is_its_own_kind() {
        let reexports = extract_re_exports(
            "export * as core from './core';\nexport * from './schemas';\n",
            Language::TypeScript,
        );
        assert!(reexports.iter().any(|rex| matches!(
            rex,
            ReExport::Namespace { exported_name, source } if exported_name == "core" && source == "./core"
        )));
        assert!(reexports.iter().any(|rex| matches!(
            rex,
            ReExport::Wildcard { source } if source == "./schemas"
        )));
        assert_eq!(reexports.len(), 2);
    }

    #[test]
    fn extract_js_imports_reads_require_lists_and_members() {
        let content = "var express = require('../')\n  , request = require('supertest');\nvar setCharset = require('./utils').setCharset;\nconst { default: Service, $el: el } = require('./service');\n";
        let mappings = extract_js_imports(content);
        let find = |local: &str| {
            mappings
                .iter()
                .find(|m| m.local_name == local)
                .unwrap_or_else(|| panic!("{local}: {mappings:?}"))
        };
        assert!(find("express").is_default && find("express").source == "../");
        assert!(find("request").is_default && find("request").source == "supertest");
        let member = find("setCharset");
        assert!(!member.is_default);
        assert_eq!(member.exported_name, "setCharset");
        assert_eq!(find("Service").exported_name, "default");
        assert_eq!(find("el").exported_name, "$el");
    }

    /// Upstream #2499: `exports.Store = class StoreImpl {…}` re-exports the
    /// class under the member's name; `class extends Base` names none.
    #[test]
    fn extract_re_exports_reads_a_commonjs_member_export_of_a_class_expression() {
        let content = "exports.Store = class StoreImpl {\n  static open() {}\n};\nmodule.exports.Plain = class extends Base {};\n";
        let aliases: Vec<(String, String)> = extract_re_exports(content, Language::JavaScript)
            .into_iter()
            .filter_map(|rex| match rex {
                ReExport::CommonJsAlias {
                    exported_name,
                    original_name,
                } => Some((exported_name, original_name)),
                _ => None,
            })
            .collect();
        assert_eq!(aliases, [("Store".to_string(), "StoreImpl".to_string())]);
    }

    #[test]
    fn extract_re_exports_reads_commonjs_export_aliases() {
        let content = "exports.setCharset = function setCharset(type) { return type; };\nmodule.exports.alias = impl;\nexports.default = formatDate;\nmodule.exports = { parse, format: formatDate };\n";
        let aliases: Vec<(String, String)> = extract_re_exports(content, Language::JavaScript)
            .into_iter()
            .filter_map(|rex| match rex {
                ReExport::CommonJsAlias {
                    exported_name,
                    original_name,
                } => Some((exported_name, original_name)),
                _ => None,
            })
            .collect();
        assert_eq!(
            aliases,
            [
                ("setCharset".to_string(), "setCharset".to_string()),
                ("alias".to_string(), "impl".to_string()),
                ("default".to_string(), "formatDate".to_string()),
                ("parse".to_string(), "parse".to_string()),
                ("format".to_string(), "formatDate".to_string()),
            ]
        );
    }

    #[test]
    fn js_family_files_carry_js_or_ts_extensions() {
        for file in [
            "a.js", "a.cjs", "a.mjs", "a.jsx", "a.ts", "a.mts", "a.cts", "a.tsx",
        ] {
            assert!(is_js_family_file(file), "{file}");
        }
        for file in ["a.vue", "a.svelte", "a.json", "a", "a.py"] {
            assert!(!is_js_family_file(file), "{file}");
        }
    }

    #[test]
    fn extract_js_imports_require_forms() {
        let content = r#"
const def = require('./mod');
const { x, y: z } = require('./other');
"#;
        let m = extract_import_mappings(content, Language::JavaScript);
        assert!(
            m.iter()
                .any(|x| x.local_name == "def" && x.is_default && x.source == "./mod")
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "x" && x.exported_name == "x")
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "z" && x.exported_name == "y")
        );
    }

    #[test]
    fn extract_python_imports_from_and_bare() {
        let content = "from pkg.mod import a, b as c, *\nimport os.path as osp\nimport sys\n";
        let m = extract_import_mappings(content, Language::Python);
        assert!(
            m.iter()
                .any(|x| x.local_name == "a" && x.source == "pkg.mod")
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "c" && x.exported_name == "b")
        );
        assert!(!m.iter().any(|x| x.local_name == "*"));
        assert!(
            m.iter()
                .any(|x| x.local_name == "osp" && x.source == "os.path" && x.is_namespace)
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "sys" && x.source == "sys" && x.is_namespace)
        );
    }

    /// Upstream #2291's case: a parenthesized from-import binds every name
    /// it lists, a comment in it holds none, and a docstring imports nothing.
    #[test]
    fn extract_python_imports_reads_parenthesized_lists_over_code_only() {
        let content = "\nfrom store.base import (\n    Base,\n    helper as h,  # a comment, with a comma and a call()\n)\n\"\"\"\nfrom docstring import NotAnImport\n\"\"\"\nfrom store.rows import (Row, Col)\n";
        let mappings = extract_import_mappings(content, Language::Python);
        let found: Vec<(&str, &str, &str)> = mappings
            .iter()
            .map(|m| {
                (
                    m.local_name.as_str(),
                    m.exported_name.as_str(),
                    m.source.as_str(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [
                ("Base", "Base", "store.base"),
                ("h", "helper", "store.base"),
                ("Row", "Row", "store.rows"),
                ("Col", "Col", "store.rows"),
            ]
        );
    }

    /// `name <- path` of every Go import mapping of `source`, sorted.
    fn go_import_names(source: &str) -> Vec<String> {
        let mut names: Vec<String> = extract_import_mappings(source, Language::Go)
            .iter()
            .map(|m| format!("{} <- {}", m.local_name, m.source))
            .collect();
        names.sort();
        names
    }

    /// Upstream #2410: an unaliased versioned or `go-` import is bound to its
    /// package's name as well as its last element.
    #[test]
    fn a_go_import_takes_the_name_goimports_assumes() {
        assert_eq!(
            go_import_names(
                "package p\nimport (\n\t\"go.yaml.in/yaml/v3\"\n\t\"github.com/mattn/go-sqlite3\"\n\t\"k8s.io/api/core/v1\"\n\t\"github.com/gin-gonic/gin\"\n\t\"gopkg.in/natefinch/lumberjack.v2\"\n)\n"
            ),
            [
                "core <- k8s.io/api/core/v1",
                "gin <- github.com/gin-gonic/gin",
                "go-sqlite3 <- github.com/mattn/go-sqlite3",
                "lumberjack <- gopkg.in/natefinch/lumberjack.v2",
                "lumberjack.v2 <- gopkg.in/natefinch/lumberjack.v2",
                "sqlite3 <- github.com/mattn/go-sqlite3",
                "v1 <- k8s.io/api/core/v1",
                "v3 <- go.yaml.in/yaml/v3",
                "yaml <- go.yaml.in/yaml/v3",
            ]
        );
        assert_eq!(
            go_import_names("package p\n\nimport \"gopkg.in/yaml.v3\"\n"),
            ["yaml <- gopkg.in/yaml.v3", "yaml.v3 <- gopkg.in/yaml.v3"]
        );
    }

    /// Upstream #2410: no assumed name another import holds, or two assume.
    #[test]
    fn a_go_import_takes_no_assumed_name_another_holds_or_two_assume() {
        assert_eq!(
            go_import_names(
                "package p\nimport (\n\t\"k8s.io/api/core/v1\"\n\t\"k8s.io/kubernetes/pkg/apis/core\"\n\tyaml \"sigs.k8s.io/yaml\"\n\t\"go.yaml.in/yaml/v3\"\n\t\"github.com/a/semver/v3\"\n\t\"github.com/b/go-semver\"\n)\n"
            ),
            [
                "core <- k8s.io/kubernetes/pkg/apis/core",
                "go-semver <- github.com/b/go-semver",
                "v1 <- k8s.io/api/core/v1",
                "v3 <- github.com/a/semver/v3",
                "v3 <- go.yaml.in/yaml/v3",
                "yaml <- sigs.k8s.io/yaml",
            ]
        );
    }

    /// Upstream #2410: a written name is kept, a dot import assumes none, and
    /// a comment names nothing.
    #[test]
    fn a_go_import_keeps_a_written_name_and_reads_none_from_a_comment() {
        assert_eq!(
            go_import_names(
                "package p\nimport (\n\t\"fmt\" // for printing\n\tmetav1 \"k8s.io/apimachinery/pkg/apis/meta/v1\"\n\t_ \"embed\"\n\t. \"github.com/onsi/ginkgo/v2\"\n\t// yaml decoding\n\t\"gopkg.in/yaml.v3\"\n\t/* the store */ \"example.com/app/store\"\n)\nfunc run() {}\n"
            ),
            [
                "_ <- embed",
                "fmt <- fmt",
                "metav1 <- k8s.io/apimachinery/pkg/apis/meta/v1",
                "store <- example.com/app/store",
                "v2 <- github.com/onsi/ginkgo/v2",
                "yaml <- gopkg.in/yaml.v3",
                "yaml.v3 <- gopkg.in/yaml.v3",
            ]
        );
    }

    /// Upstream #2660: an import named explicitly owns its name, so an
    /// unaliased import whose last element is that name, or a dot import's,
    /// is listed only under the name goimports assumes for it, whichever
    /// import comes first; a blank import owns no name.
    #[test]
    fn a_go_import_named_explicitly_owns_its_name() {
        let etcd = [
            "pb <- github.com/cheggaaa/pb/v3",
            "v3 <- go.etcd.io/etcd/client/v3",
        ];
        assert_eq!(
            go_import_names(
                "package cmd\n\nimport (\n\t\"github.com/cheggaaa/pb/v3\"\n\n\tv3 \"go.etcd.io/etcd/client/v3\"\n)\n"
            ),
            etcd
        );
        assert_eq!(
            go_import_names(
                "package cmd\n\nimport (\n\tv3 \"go.etcd.io/etcd/client/v3\"\n\t\"github.com/cheggaaa/pb/v3\"\n)\n"
            ),
            etcd
        );
        assert_eq!(
            go_import_names(
                "package watch\n\nimport (\n\t\"math/rand/v2\"\n\n\tv2 \"example.com/app/site/v2\"\n)\n"
            ),
            ["rand <- math/rand/v2", "v2 <- example.com/app/site/v2"]
        );
        assert_eq!(
            go_import_names(
                "package p\n\nimport (\n\t. \"github.com/onsi/ginkgo/v2\"\n\tv2 \"example.com/app/site/v2\"\n\t_ \"example.com/app/v2\"\n)\n"
            ),
            ["_ <- example.com/app/v2", "v2 <- example.com/app/site/v2"]
        );
    }

    /// Upstream #2410: only the import declarations, wherever a comment or a
    /// later string spells one.
    #[test]
    fn a_go_file_reads_only_its_import_declarations() {
        assert_eq!(
            go_import_names(
                "/*\nPackage p is a code generator.\nfunc Example() {}\n*/\npackage p\n// import \"example.com/commented\"\nimport (\n\t\"text/template\" // (for the body below)\n\t\"strings\"\n)\nfunc run() string {\n\treturn strings.TrimSpace(`\nimport \"example.com/generated\"\n`)\n}\n"
            ),
            ["strings <- strings", "template <- text/template"]
        );
    }

    #[test]
    fn extract_go_imports_single_and_block_with_alias() {
        let single = r#"import "fmt""#;
        let m = extract_import_mappings(single, Language::Go);
        assert!(
            m.iter()
                .any(|x| x.local_name == "fmt" && x.source == "fmt" && x.is_namespace)
        );

        let block = "import (\n\t\"os\"\n\talias \"github.com/x/y\"\n)\n";
        let m2 = extract_import_mappings(block, Language::Go);
        assert!(m2.iter().any(|x| x.local_name == "os"));
        assert!(
            m2.iter()
                .any(|x| x.local_name == "alias" && x.source == "github.com/x/y")
        );
    }

    #[test]
    fn extract_java_imports_strips_comments_and_skips_wildcard() {
        let content = "/* block import java.util.Bad; */\n// line import java.io.AlsoBad;\nimport java.util.List;\nimport static com.x.Util.foo;\nimport java.util.*;\n";
        let m = extract_import_mappings(content, Language::Java);
        assert!(
            m.iter()
                .any(|x| x.local_name == "List" && x.source == "java.util.List")
        );
        assert!(m.iter().any(|x| x.local_name == "foo"));
        assert!(!m.iter().any(|x| x.source.ends_with(".*")));
        assert!(
            !m.iter()
                .any(|x| x.local_name == "Bad" || x.local_name == "AlsoBad")
        );
    }

    /// Upstream #2196: Kotlin imports carry no `;`, and `as` renames one.
    #[test]
    fn extract_kotlin_imports_without_semicolons_and_with_aliases() {
        let content = "package app\n\nimport java.lang.reflect.Field\nimport app.model.Outer.Inner as Made // the builder\nimport okio.*\n/* import gone.Thing */\n";
        let m = extract_import_mappings(content, Language::Kotlin);
        assert!(m.iter().any(|x| x.local_name == "Field"
            && x.exported_name == "Field"
            && x.source == "java.lang.reflect.Field"));
        assert!(m.iter().any(|x| x.local_name == "Made"
            && x.exported_name == "Inner"
            && x.source == "app.model.Outer.Inner"));
        assert!(!m.iter().any(|x| x.source.ends_with(".*")));
        assert!(!m.iter().any(|x| x.local_name == "Thing"));
    }

    #[test]
    fn extract_php_imports_use_and_alias() {
        let content = "use App\\Models\\User;\nuse App\\Service as Svc;\n";
        let m = extract_import_mappings(content, Language::Php);
        assert!(m.iter().any(|x| x.local_name == "User"
            && x.exported_name == "User"
            && x.source == "App\\Models\\User"));
        assert!(
            m.iter()
                .any(|x| x.local_name == "Svc" && x.exported_name == "Service")
        );
    }

    #[test]
    fn extract_cpp_imports_include_forms() {
        let content = "#include <vector>\n#include \"foo/bar.hpp\"\n";
        let m = extract_import_mappings(content, Language::Cpp);
        assert!(
            m.iter()
                .any(|x| x.local_name == "vector" && x.source == "vector")
        );
        assert!(
            m.iter()
                .any(|x| x.local_name == "bar" && x.source == "foo/bar.hpp")
        );
    }

    /// The character-by-character scan `strip_js_comments` replaced (W10-08),
    /// kept as the oracle for its byte scan.
    fn strip_js_comments_by_chars(content: &str) -> String {
        let chars: Vec<char> = content.chars().collect();
        let n = chars.len();
        let mut out = String::with_capacity(content.len());
        let mut i = 0;
        let mut str_ch: Option<char> = None;
        while i < n {
            let ch = chars[i];
            if let Some(quote) = str_ch {
                out.push(ch);
                if ch == '\\' && i + 1 < n {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if ch == quote {
                    str_ch = None;
                }
                i += 1;
                continue;
            }
            if ch == '"' || ch == '\'' || ch == '`' {
                str_ch = Some(ch);
                out.push(ch);
                i += 1;
                continue;
            }
            if ch == '/' && chars.get(i + 1).copied() == Some('/') {
                while i < n && chars[i] != '\n' {
                    i += 1;
                }
                continue;
            }
            if ch == '/' && chars.get(i + 1).copied() == Some('*') {
                i += 2;
                while i < n && !(chars[i] == '*' && chars.get(i + 1).copied() == Some('/')) {
                    i += 1;
                }
                i += 2;
                out.push(' ');
                continue;
            }
            out.push(ch);
            i += 1;
        }
        out
    }

    #[test]
    fn strip_js_comments_matches_the_character_scan() {
        let cases = [
            "const a = 'é'; // ünïcödé comment\nconst b = \"日本\"; /* 块注释 🦀 */ const c = `🦀${x}`;",
            "const s = \"\\é\"; const t = '\\🦀'; const u = `\\日`;",
            "\"unterminated é",
            "/* unterminated 日本",
            "x // no newline at the end é",
            "'\\",
            "a / b / c; const re = /é+/; d */ e",
            "const u = 'a // b'; const v = \"c /* d */\"; const w = `e // f`;",
            "/**/ /*/ x */ /* * / */ // \r\nnext\r\n",
            "",
        ];
        for case in cases {
            assert_eq!(
                strip_js_comments(case),
                strip_js_comments_by_chars(case),
                "{case:?}"
            );
        }
        let alphabet = [
            'a', ' ', '/', '*', '\'', '"', '`', '\\', '\n', 'é', '日', '🦀',
        ];
        // Every text of at most four of these characters.
        let mut texts = vec![String::new()];
        let mut level = vec![String::new()];
        for _ in 0..4 {
            level = level
                .iter()
                .flat_map(|text| alphabet.iter().map(move |c| format!("{text}{c}")))
                .collect();
            texts.extend(level.iter().cloned());
        }
        assert_eq!(texts.len(), 1 + 12 + 144 + 1728 + 20736);
        for text in &texts {
            assert_eq!(
                strip_js_comments(text),
                strip_js_comments_by_chars(text),
                "{text:?}"
            );
        }
    }

    #[test]
    fn default_statements_read_the_name_each_statement_gives_its_value() {
        let read = |code: &str| -> Vec<(String, i64, i64, bool)> {
            default_statements(code)
                .into_iter()
                .map(|s| (s.name, s.statement_line, s.name_line, s.declared))
                .collect()
        };
        let own = |name: &str, statement: i64, at: i64, declared: bool| {
            (name.to_string(), statement, at, declared)
        };
        assert_eq!(
            read("export default function Vans() {}\n"),
            [own("Vans", 1, 1, true)]
        );
        assert_eq!(
            read("export default async function handler() {}\n"),
            [own("handler", 1, 1, true)]
        );
        assert_eq!(
            read("export function emit() {}\n\nexport default\nfunction* stream() {}\n"),
            [own("stream", 3, 4, true)]
        );
        assert_eq!(
            read("  export default abstract class Repository {}\n"),
            [own("Repository", 1, 1, true)]
        );
        assert_eq!(
            read("export default Banner;\nexport default items$\n"),
            [own("Banner", 1, 1, false), own("items$", 2, 2, false)]
        );
        // Anonymous declarations, arrow functions, objects and expressions
        // name nothing, and a statement starts its line.
        for nameless in [
            "export default function () {}\n",
            "export default function* () {}\n",
            "export default class {}\n",
            "export default class extends Base {}\n",
            "export default class implements Shape {}\n",
            "export default () => 1;\n",
            "export default async (a) => a;\n",
            "export default { get() { return 1; } };\n",
            "export default memo(Card);\n",
            "export default new Service();\n",
            "export default Banner.inner;\n",
            "const s = 1; export default Banner;\n",
        ] {
            assert_eq!(read(nameless), [], "{nameless:?}");
        }
        // Binding-shaped words that start a declaration are no binding.
        assert_eq!(
            read("export default functionTable;\nexport default classes\n"),
            [
                own("functionTable", 1, 1, false),
                own("classes", 2, 2, false)
            ]
        );
    }

    #[test]
    fn strip_js_comments_removes_comments_preserving_strings() {
        let src = r#"const a = 1; // line comment
/* block
comment */ const b = "http://not-a-comment";
const c = 'has // slashes';
const d = `tpl \` escaped`;"#;
        let out = strip_js_comments(src);
        assert!(!out.contains("line comment"));
        assert!(!out.contains("block"));
        assert!(out.contains("http://not-a-comment"));
        assert!(out.contains("has // slashes"));
        assert!(out.contains("escaped"));
    }

    #[test]
    fn extract_re_exports_non_js_language_is_empty() {
        assert!(extract_re_exports("export * from './x'", Language::Python).is_empty());
    }

    #[test]
    fn extract_re_exports_wildcard_and_named() {
        let content = r#"
export * from './all';
export * as ns from './ns';
export { Foo, Bar as Baz } from './named';
export { } from './empty';
"#;
        let out = extract_re_exports(content, Language::TypeScript);
        assert!(
            out.iter()
                .any(|r| matches!(r, ReExport::Wildcard { source } if source == "./all"))
        );
        // `export * as ns` exports the namespace alone (upstream #2192).
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::Namespace { exported_name, source } if exported_name == "ns" && source == "./ns"
        )));
        assert!(
            !out.iter()
                .any(|r| matches!(r, ReExport::Wildcard { source } if source == "./ns"))
        );
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::Named { exported_name, original_name, source }
                if exported_name == "Foo" && original_name == "Foo" && source == "./named"
        )));
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::Named { exported_name, original_name, .. }
                if exported_name == "Baz" && original_name == "Bar"
        )));
    }

    #[test]
    fn extract_re_exports_captures_local_function_alias_forms() {
        let content = r#"
function constTarget() {}
export const constAlias = constTarget;
function namedTarget() {}
export { namedTarget as namedAlias };
function defaultTarget() {}
export default defaultTarget;
export { Remote as RenamedRemote } from './remote';
export let mutableLetAlias = constTarget;
export var mutableVarAlias = constTarget;
export const callAlias = factory();
export const memberAlias = namespace.target;
"#;

        let out = extract_re_exports(content, Language::TypeScript);

        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::LocalAlias { exported_name, original_name }
                if exported_name == "constAlias" && original_name == "constTarget"
        )));
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::LocalAlias { exported_name, original_name }
                if exported_name == "namedAlias" && original_name == "namedTarget"
        )));
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::LocalAlias { exported_name, original_name }
                if exported_name == "default" && original_name == "defaultTarget"
        )));
        assert!(out.iter().any(|r| matches!(
            r,
            ReExport::Named { exported_name, original_name, source }
                if exported_name == "RenamedRemote"
                    && original_name == "Remote"
                    && source == "./remote"
        )));
        assert!(!out.iter().any(|r| matches!(
            r,
            ReExport::LocalAlias { exported_name, .. }
                if ["mutableLetAlias", "mutableVarAlias", "callAlias", "memberAlias"]
                    .contains(&exported_name.as_str())
        )));
    }

    #[test]
    fn extract_re_exports_reads_dollar_and_unicode_identifiers_in_local_aliases() {
        let content = "const $fmt = () => 1;\nexport default $fmt;\nfunction make$() {}\nexport const $make = make$;\nexport const café = naïve;\n";
        let out = extract_re_exports(content, Language::TypeScript);
        let aliases: Vec<(&str, &str)> = out
            .iter()
            .filter_map(|r| match r {
                ReExport::LocalAlias {
                    exported_name,
                    original_name,
                } => Some((exported_name.as_str(), original_name.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            aliases,
            [("$make", "make$"), ("café", "naïve"), ("default", "$fmt")]
        );
        let trailing = extract_re_exports(
            "const items$ = {};\nexport default items$;\n",
            Language::JavaScript,
        );
        assert_eq!(
            trailing,
            [ReExport::LocalAlias {
                exported_name: "default".to_string(),
                original_name: "items$".to_string(),
            }]
        );
        // A default that is no identifier binds nothing new: `42` and a call.
        let none = extract_re_exports(
            "export default 42;\nexport default make$();\n",
            Language::JavaScript,
        );
        assert!(
            none.iter().all(|r| !matches!(
                r,
                ReExport::LocalAlias { original_name, .. } if original_name.starts_with("make")
            )),
            "{none:?}"
        );
    }

    #[test]
    fn extract_re_exports_stays_empty_for_non_ecmascript_languages() {
        let content = r#"
function constTarget() {}
export const constAlias = constTarget;
function namedTarget() {}
export { namedTarget as namedAlias };
function defaultTarget() {}
export default defaultTarget;
"#;

        for language in Language::ALL {
            // ArkTS reads re-exports as TypeScript does (W7-24a1, upstream
            // #1186, `b635dd46` 1443).
            if matches!(
                language,
                Language::TypeScript
                    | Language::JavaScript
                    | Language::Tsx
                    | Language::Jsx
                    | Language::ArkTs
            ) {
                continue;
            }
            assert_eq!(
                extract_re_exports(content, language),
                Vec::new(),
                "local aliases leaked into {language:?}"
            );
        }
    }

    #[test]
    fn is_external_import_relative_is_local() {
        let ctx = TestContext::default();
        assert!(!is_external_import("./foo", Language::TypeScript, &ctx));
    }

    #[test]
    fn is_external_import_node_builtin_is_external() {
        let ctx = TestContext::default();
        assert!(is_external_import("fs", Language::TypeScript, &ctx));
        assert!(is_external_import("path", Language::JavaScript, &ctx));
    }

    #[test]
    fn is_external_import_bare_specifier_is_external() {
        let ctx = TestContext::default();
        assert!(is_external_import("lodash", Language::TypeScript, &ctx));
    }

    #[test]
    fn is_external_import_alias_prefixes_are_local() {
        let ctx = TestContext::default();
        assert!(!is_external_import("@/foo", Language::TypeScript, &ctx));
        assert!(!is_external_import("~/foo", Language::TypeScript, &ctx));
        assert!(!is_external_import("src/foo", Language::TypeScript, &ctx));
    }

    #[test]
    fn is_external_import_project_alias_prefix_is_local() {
        let ctx = TestContext {
            project_aliases: Some(AliasMap {
                base_url: String::new(),
                declares_base_url: false,
                patterns: vec![AliasPattern {
                    prefix: "@app/".to_string(),
                    suffix: String::new(),
                    has_wildcard: true,
                    replacements: vec!["app/".to_string()],
                }],
            }),
            ..Default::default()
        };
        assert!(!is_external_import("@app/x", Language::TypeScript, &ctx));
    }

    #[test]
    fn is_external_import_workspace_member_is_local() {
        let mut by_name = BTreeMap::new();
        by_name.insert("@scope/ui".to_string(), "packages/ui".to_string());
        let ctx = TestContext {
            workspace_packages: Some(WorkspacePackages {
                by_name,
                entry_by_name: BTreeMap::new(),
                refused_by_name: BTreeMap::new(),
            }),
            ..Default::default()
        };
        assert!(!is_external_import(
            "@scope/ui/x",
            Language::TypeScript,
            &ctx
        ));
    }

    #[test]
    fn is_external_import_python_stdlib_is_external() {
        let ctx = TestContext::default();
        assert!(is_external_import("os.path", Language::Python, &ctx));
        assert!(is_external_import("json", Language::Python, &ctx));
        assert!(!is_external_import("mypkg.mod", Language::Python, &ctx));
    }

    #[test]
    fn is_external_import_go_module_and_internal() {
        let ctx = TestContext {
            go_module: Some(GoModule {
                module_path: "example.com/proj".to_string(),
                dir: String::new(),
            }),
            ..Default::default()
        };
        assert!(!is_external_import("example.com/proj", Language::Go, &ctx));
        assert!(!is_external_import(
            "example.com/proj/sub",
            Language::Go,
            &ctx
        ));
        assert!(!is_external_import("x/internal/y", Language::Go, &ctx));
        assert!(is_external_import(
            "github.com/other/pkg",
            Language::Go,
            &ctx
        ));
    }

    #[test]
    fn is_external_import_go_without_module_is_external() {
        let ctx = TestContext::default();
        assert!(is_external_import("github.com/x/y", Language::Go, &ctx));
    }

    #[test]
    fn is_external_import_c_cpp_stdlib_headers() {
        let ctx = TestContext::default();
        assert!(is_external_import("stdio.h", Language::C, &ctx));
        assert!(is_external_import("vector", Language::Cpp, &ctx));
        assert!(is_external_import("string.h", Language::C, &ctx));
        assert!(!is_external_import("myheader.h", Language::C, &ctx));
    }

    #[test]
    fn resolve_import_path_external_returns_none() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        assert!(resolve_import_path("lodash", "src/a.ts", Language::TypeScript, &ctx).is_none());
    }

    #[test]
    fn resolve_import_path_relative_with_extension() {
        let mut existing = BTreeSet::new();
        existing.insert("src/foo.ts".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("./foo", "src/a.ts", Language::TypeScript, &ctx),
            Some("src/foo.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_javascript_supports_xsjslib() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from(["src/helpers.xsjslib".to_string()]),
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("./helpers", "src/service.xsjs", Language::JavaScript, &ctx),
            Some("src/helpers.xsjslib".to_string())
        );
    }

    #[test]
    fn resolve_import_path_javascript_keeps_js_precedence_over_xsjs() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from([
                "src/helpers.js".to_string(),
                "src/helpers.xsjs".to_string(),
                "src/helpers.xsjslib".to_string(),
            ]),
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("./helpers", "src/service.xsjs", Language::JavaScript, &ctx),
            Some("src/helpers.js".to_string())
        );
    }

    #[test]
    fn resolve_import_path_relative_index_file() {
        let mut existing = BTreeSet::new();
        existing.insert("src/dir/index.ts".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("./dir", "src/a.ts", Language::TypeScript, &ctx),
            Some("src/dir/index.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_relative_exact_no_ext() {
        let mut existing = BTreeSet::new();
        existing.insert("src/data.json".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("./data.json", "src/a.ts", Language::TypeScript, &ctx),
            Some("src/data.json".to_string())
        );
    }

    #[test]
    fn resolve_import_path_relative_unresolved_is_none() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        assert!(resolve_import_path("./missing", "src/a.ts", Language::TypeScript, &ctx).is_none());
    }

    #[test]
    fn resolve_import_path_typescript_js_specifier_substitution() {
        for (language, specifier, existing, expected) in [
            (Language::TypeScript, "./foo.js", "src/foo.ts", "src/foo.ts"),
            (Language::Tsx, "./foo.js", "src/foo.tsx", "src/foo.tsx"),
            (
                Language::TypeScript,
                "./foo.jsx",
                "src/foo.ts",
                "src/foo.ts",
            ),
            (
                Language::TypeScript,
                "./foo.mjs",
                "src/foo.mts",
                "src/foo.mts",
            ),
            (
                Language::TypeScript,
                "./foo.cjs",
                "src/foo.cts",
                "src/foo.cts",
            ),
        ] {
            let ctx = TestContext {
                project_root: "/proj".to_string(),
                existing_files: BTreeSet::from([existing.to_string()]),
                ..Default::default()
            };
            assert_eq!(
                resolve_import_path(specifier, "src/a.ts", language, &ctx),
                Some(expected.to_string()),
                "specifier {specifier} for {language:?}"
            );
        }

        let controls = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from([
                "src/extensionless.ts".to_string(),
                "src/data.json".to_string(),
            ]),
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path(
                "./extensionless",
                "src/a.ts",
                Language::TypeScript,
                &controls,
            ),
            Some("src/extensionless.ts".to_string())
        );
        assert_eq!(
            resolve_import_path("./data.json", "src/a.ts", Language::TypeScript, &controls),
            Some("src/data.json".to_string())
        );
        assert!(
            resolve_import_path("./missing.js", "src/a.ts", Language::TypeScript, &controls,)
                .is_none()
        );
    }

    #[test]
    fn resolve_import_path_typescript_js_specifier_prefers_typescript_source() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from(["src/foo.ts".to_string(), "src/foo.js".to_string()]),
            ..Default::default()
        };

        assert_eq!(
            resolve_import_path("./foo.js", "src/a.ts", Language::TypeScript, &ctx),
            Some("src/foo.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_alias_js_specifier_substitution() {
        for language in [Language::TypeScript, Language::Tsx] {
            let ctx = TestContext {
                project_root: "/proj".to_string(),
                existing_files: BTreeSet::from(["src/foo.ts".to_string()]),
                project_aliases: Some(AliasMap {
                    base_url: "/proj".to_string(),
                    declares_base_url: false,
                    patterns: vec![AliasPattern {
                        prefix: "@/".to_string(),
                        suffix: String::new(),
                        has_wildcard: true,
                        replacements: vec!["src/*".to_string()],
                    }],
                }),
                ..Default::default()
            };

            assert_eq!(
                resolve_import_path("@/foo.js", "src/a.ts", language, &ctx),
                Some("src/foo.ts".to_string()),
                "alias substitution for {language:?}"
            );
        }
    }

    #[test]
    fn resolve_import_path_js_specifier_substitution_stays_scoped_by_language() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from(["src/foo.ts".to_string()]),
            ..Default::default()
        };
        let non_target_languages_with_extensions = [
            Language::JavaScript,
            Language::Jsx,
            Language::Svelte,
            Language::Vue,
            Language::Python,
            Language::Go,
            Language::Rust,
            Language::Java,
            Language::C,
            Language::Cpp,
            Language::CSharp,
            Language::Php,
            Language::Ruby,
            Language::ObjC,
        ];

        // A leading `.` is always local, so every non-Python relative row reaches
        // the shared candidate helper; Python stays on its dedicated dotted path.
        for language in non_target_languages_with_extensions {
            if language != Language::Python {
                assert_eq!(
                    resolve_import_path("./foo.js", "src/a.ts", language, &ctx),
                    None,
                    "relative TS substitution leaked into {language:?}"
                );
            }
            // Without a go.mod, Go is rejected as external before the alias helper;
            // the remaining rows exercise the shared aliased candidate path.
            assert_eq!(
                resolve_import_path("@/foo.js", "src/a.ts", language, &ctx),
                None,
                "alias TS substitution leaked into {language:?}"
            );
        }

        // ArkTS substitutes as TypeScript does (W7-24a1, upstream
        // `EMITTED_SPECIFIER_LANGUAGES`, `b635dd46` 615-617).
        for language in Language::ALL {
            if !matches!(
                language,
                Language::TypeScript | Language::Tsx | Language::ArkTs | Language::Python
            ) {
                assert_eq!(
                    resolve_import_path("./foo.js", "src/a.ts", language, &ctx),
                    None,
                    "relative TS substitution leaked into {language:?}"
                );
            }
            if !matches!(
                language,
                Language::TypeScript | Language::Tsx | Language::ArkTs
            ) {
                assert_eq!(
                    resolve_import_path("@/foo.js", "src/a.ts", language, &ctx),
                    None,
                    "alias TS substitution leaked into {language:?}"
                );
            }
        }
    }

    #[test]
    fn resolve_import_path_python_dotted_relative() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/sub/mod.py".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path(".sub.mod", "pkg/app.py", Language::Python, &ctx),
            Some("pkg/sub/mod.py".to_string())
        );
    }

    #[test]
    fn resolve_import_path_python_dotted_package_dir() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/sub".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path(".sub", "pkg/app.py", Language::Python, &ctx),
            Some("pkg/sub".to_string())
        );
    }

    #[test]
    fn resolve_import_path_python_parent_relative() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/other.py".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("..other", "pkg/sub/app.py", Language::Python, &ctx),
            Some("pkg/other.py".to_string())
        );
    }

    #[test]
    fn resolve_import_path_fallback_alias() {
        let mut existing = BTreeSet::new();
        existing.insert("src/util.ts".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("@/util", "src/a.ts", Language::TypeScript, &ctx),
            Some("src/util.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_project_alias_map() {
        let mut existing = BTreeSet::new();
        existing.insert("lib/thing.ts".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            project_aliases: Some(AliasMap {
                base_url: "/proj".to_string(),
                declares_base_url: false,
                patterns: vec![AliasPattern {
                    prefix: "@lib/".to_string(),
                    suffix: String::new(),
                    has_wildcard: true,
                    replacements: vec!["lib/*".to_string()],
                }],
            }),
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("@lib/thing", "src/a.ts", Language::TypeScript, &ctx),
            Some("lib/thing.ts".to_string())
        );
    }

    /// W7-09a (upstream #2165): an import tries the aliases of the config
    /// nearest its file first, so each app of a monorepo resolves its own
    /// `@/*`; the root's answer the rest, and an alias the nearest config
    /// does not map.
    #[test]
    fn an_import_tries_the_nearest_configs_aliases_first() {
        let existing: BTreeSet<String> =
            ["src/thing.ts", "apps/web/src/thing.ts", "src/only-root.ts"]
                .into_iter()
                .map(str::to_string)
                .collect();
        let map = |base: &str, replacement: &str| AliasMap {
            base_url: base.to_string(),
            declares_base_url: false,
            patterns: vec![alias("@/", true, replacement)],
        };
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            project_aliases: Some(map("/proj", "src/*")),
            nearest_aliases: [("apps/web".to_string(), map("/proj/apps/web", "src/*"))]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let resolve =
            |spec: &str, from: &str| resolve_import_path(spec, from, Language::TypeScript, &ctx);
        assert_eq!(
            resolve("@/thing", "apps/web/src/pages/a.ts"),
            Some("apps/web/src/thing.ts".to_string())
        );
        assert_eq!(
            resolve("@/thing", "lib/b.ts"),
            Some("src/thing.ts".to_string())
        );
        // The nearest config maps `@/only-root` to no file: the root's does.
        assert_eq!(
            resolve("@/only-root", "apps/web/src/pages/a.ts"),
            Some("src/only-root.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_workspace_package() {
        let mut existing = BTreeSet::new();
        existing.insert("packages/ui/index.ts".to_string());
        let mut by_name = BTreeMap::new();
        by_name.insert("@scope/ui".to_string(), "packages/ui".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            workspace_packages: Some(WorkspacePackages {
                by_name,
                entry_by_name: BTreeMap::new(),
                refused_by_name: BTreeMap::new(),
            }),
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("@scope/ui", "src/a.ts", Language::TypeScript, &ctx),
            Some("packages/ui/index.ts".to_string())
        );
    }

    #[test]
    fn resolve_import_path_cpp_include_dir_search() {
        let mut existing = BTreeSet::new();
        existing.insert("include/lib/header.h".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            cpp_include_dirs: vec!["include".to_string()],
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("lib/header.h", "src/a.cpp", Language::Cpp, &ctx),
            Some("include/lib/header.h".to_string())
        );
    }

    #[test]
    fn resolve_import_path_cpp_include_dir_with_extension_inference() {
        let mut existing = BTreeSet::new();
        existing.insert("include/foo.h".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            cpp_include_dirs: vec!["include".to_string()],
            ..Default::default()
        };
        assert_eq!(
            resolve_import_path("foo", "src/a.c", Language::C, &ctx),
            Some("include/foo.h".to_string())
        );
    }

    #[test]
    fn resolve_import_path_cpp_include_not_found() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            cpp_include_dirs: vec!["include".to_string()],
            ..Default::default()
        };
        assert!(resolve_import_path("missing.h", "src/a.cpp", Language::Cpp, &ctx).is_none());
    }

    #[test]
    fn is_php_include_path_ref_detection() {
        let with_slash = reference("lib/foo", EdgeKind::Imports, "a.php", Language::Php);
        assert!(is_php_include_path_ref(&with_slash));
        let with_dot = reference("foo.php", EdgeKind::Imports, "a.php", Language::Php);
        assert!(is_php_include_path_ref(&with_dot));
        let namespace_use = reference("Foo", EdgeKind::Imports, "a.php", Language::Php);
        assert!(!is_php_include_path_ref(&namespace_use));
        let not_import = reference("lib/foo", EdgeKind::Calls, "a.php", Language::Php);
        assert!(!is_php_include_path_ref(&not_import));
        let not_php = reference("lib/foo", EdgeKind::Imports, "a.ts", Language::TypeScript);
        assert!(!is_php_include_path_ref(&not_php));
    }

    #[test]
    fn resolve_jvm_import_single_candidate() {
        let target = node(
            "class:1",
            "MyClass",
            NodeKind::Class,
            "com/example/MyClass.java",
            Language::Java,
        );
        let ctx = TestContext {
            nodes: vec![{
                let mut n = target.clone();
                n.qualified_name = "com.example::MyClass".to_string();
                n
            }],
            ..Default::default()
        };
        let r = reference(
            "com.example.MyClass",
            EdgeKind::Imports,
            "Other.java",
            Language::Java,
        );
        let resolved = resolve_jvm_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "class:1");
        assert_eq!(resolved.confidence, 0.95);
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
    }

    #[test]
    fn resolve_jvm_import_rejects_non_import_and_non_jvm() {
        let ctx = TestContext::default();
        let not_import = reference("a.B", EdgeKind::Calls, "X.java", Language::Java);
        assert!(resolve_jvm_import(&not_import, &ctx).is_none());
        let not_jvm = reference("a.B", EdgeKind::Imports, "X.ts", Language::TypeScript);
        assert!(resolve_jvm_import(&not_jvm, &ctx).is_none());
    }

    #[test]
    fn resolve_jvm_import_rejects_no_dot_leading_dot_and_wildcard() {
        let ctx = TestContext::default();
        let no_dot = reference("Bare", EdgeKind::Imports, "X.java", Language::Java);
        assert!(resolve_jvm_import(&no_dot, &ctx).is_none());
        let leading = reference(".B", EdgeKind::Imports, "X.java", Language::Java);
        assert!(resolve_jvm_import(&leading, &ctx).is_none());
        let wildcard = reference("com.example.*", EdgeKind::Imports, "X.java", Language::Java);
        assert!(resolve_jvm_import(&wildcard, &ctx).is_none());
    }

    #[test]
    fn resolve_jvm_import_no_candidates_is_none() {
        let ctx = TestContext::default();
        let r = reference(
            "com.example.Missing",
            EdgeKind::Imports,
            "X.java",
            Language::Java,
        );
        assert!(resolve_jvm_import(&r, &ctx).is_none());
    }

    #[test]
    fn resolve_jvm_import_picks_closest_by_proximity() {
        let near = {
            let mut n = node(
                "class:near",
                "Svc",
                NodeKind::Class,
                "com/example/app/Svc.java",
                Language::Java,
            );
            n.qualified_name = "com.example::Svc".to_string();
            n
        };
        let far = {
            let mut n = node(
                "class:far",
                "Svc",
                NodeKind::Class,
                "org/other/Svc.java",
                Language::Java,
            );
            n.qualified_name = "com.example::Svc".to_string();
            n
        };
        let ctx = TestContext {
            nodes: vec![far, near],
            ..Default::default()
        };
        let r = reference(
            "com.example.Svc",
            EdgeKind::Imports,
            "com/example/app/Caller.java",
            Language::Java,
        );
        let resolved = resolve_jvm_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "class:near");
    }

    #[test]
    fn resolve_jvm_import_prefers_expect_decorator_on_tie() {
        let plain = {
            let mut n = node(
                "class:plain",
                "Svc",
                NodeKind::Class,
                "com/example/Svc.java",
                Language::Java,
            );
            n.qualified_name = "com.example::Svc".to_string();
            n
        };
        let expected = {
            let mut n = node(
                "class:expect",
                "Svc",
                NodeKind::Class,
                "com/example/Svc.java",
                Language::Java,
            );
            n.qualified_name = "com.example::Svc".to_string();
            n.decorators = vec!["expect".to_string()];
            n
        };
        let ctx = TestContext {
            nodes: vec![plain, expected],
            ..Default::default()
        };
        let r = reference(
            "com.example.Svc",
            EdgeKind::Imports,
            "com/example/Caller.java",
            Language::Java,
        );
        let resolved = resolve_jvm_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "class:expect");
    }

    #[test]
    fn resolve_via_import_cpp_sibling_include() {
        let sibling = file_node("src/util.h", Language::Cpp);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            nodes: vec![sibling],
            ..Default::default()
        };
        let r = reference("util.h", EdgeKind::Imports, "src/main.cpp", Language::Cpp);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:src/util.h");
        assert_eq!(resolved.confidence, 0.92);
    }

    #[test]
    fn resolve_via_import_cpp_via_resolve_import_path() {
        let mut existing = BTreeSet::new();
        existing.insert("include/lib.h".to_string());
        let file = file_node("include/lib.h", Language::Cpp);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            nodes: vec![file],
            cpp_include_dirs: vec!["include".to_string()],
            ..Default::default()
        };
        let r = reference("lib.h", EdgeKind::Imports, "src/main.cpp", Language::Cpp);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:include/lib.h");
        assert_eq!(resolved.confidence, 0.9);
    }

    #[test]
    fn resolve_via_import_cpp_unresolved_is_none() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        let r = reference(
            "missing.h",
            EdgeKind::Imports,
            "src/main.cpp",
            Language::Cpp,
        );
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn resolve_via_import_php_include_path() {
        let mut existing = BTreeSet::new();
        existing.insert("lib/helper.php".to_string());
        let file = file_node("lib/helper.php", Language::Php);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            nodes: vec![file],
            ..Default::default()
        };
        let r = reference(
            "lib/helper.php",
            EdgeKind::Imports,
            "app.php",
            Language::Php,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:lib/helper.php");
        assert_eq!(resolved.confidence, 0.9);
    }

    #[test]
    fn resolve_via_import_php_include_unresolved_is_none() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        let r = reference(
            "lib/missing.php",
            EdgeKind::Imports,
            "app.php",
            Language::Php,
        );
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn resolve_via_import_empty_imports_and_unreadable_file_is_none() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        let r = reference("foo", EdgeKind::Calls, "src/a.ts", Language::TypeScript);
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn resolve_via_import_generic_named_symbol() {
        let mut existing = BTreeSet::new();
        existing.insert("src/foo.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert("src/a.ts".to_string(), vec![mapping("bar", "bar", "./foo")]);
        let target = exported(node(
            "function:bar",
            "bar",
            NodeKind::Function,
            "src/foo.ts",
            Language::TypeScript,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target],
            ..Default::default()
        };
        let r = reference("bar", EdgeKind::Calls, "src/a.ts", Language::TypeScript);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:bar");
        assert_eq!(resolved.confidence, 0.9);
    }

    #[test]
    fn resolve_via_import_object_literal_member_by_containment() {
        let mut existing = BTreeSet::new();
        existing.insert("src/api.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/use.ts".to_string(),
            vec![mapping("api", "api", "./api")],
        );
        let mut api = exported(node(
            "constant:api",
            "api",
            NodeKind::Constant,
            "src/api.ts",
            Language::TypeScript,
        ));
        api.start_line = 1;
        api.end_line = 6;
        let mut member = node(
            "function:call-member",
            "call",
            NodeKind::Function,
            "src/api.ts",
            Language::TypeScript,
        );
        member.start_line = 2;
        member.end_line = 2;
        let mut decoy = node(
            "function:call-decoy",
            "call",
            NodeKind::Function,
            "src/api.ts",
            Language::TypeScript,
        );
        decoy.start_line = 10;
        decoy.end_line = 10;
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![api, member, decoy],
            ..Default::default()
        };
        let reference = reference(
            "api.call",
            EdgeKind::Calls,
            "src/use.ts",
            Language::TypeScript,
        );

        let resolved = resolve_via_import(&reference, &ctx).expect("literal member");
        assert_eq!(resolved.target_node_id, "function:call-member");
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
        assert_eq!(resolved.confidence, 0.9);
    }

    #[test]
    fn resolve_via_import_generic_default_import() {
        let mut existing = BTreeSet::new();
        existing.insert("src/foo.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/a.ts".to_string(),
            vec![ImportMapping {
                local_name: "Foo".to_string(),
                exported_name: "default".to_string(),
                source: "./foo".to_string(),
                is_default: true,
                is_namespace: false,
            }],
        );
        let target = exported(node(
            "function:foo",
            "foo",
            NodeKind::Function,
            "src/foo.ts",
            Language::TypeScript,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target],
            ..Default::default()
        };
        let r = reference("Foo", EdgeKind::Calls, "src/a.ts", Language::TypeScript);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:foo");
    }

    #[test]
    fn resolve_via_import_namespace_member() {
        let mut existing = BTreeSet::new();
        existing.insert("src/ns.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/a.ts".to_string(),
            vec![ImportMapping {
                local_name: "ns".to_string(),
                exported_name: "*".to_string(),
                source: "./ns".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let target = exported(node(
            "function:helper",
            "helper",
            NodeKind::Function,
            "src/ns.ts",
            Language::TypeScript,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target],
            ..Default::default()
        };
        let r = reference(
            "ns.helper",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:helper");
    }

    #[test]
    fn resolve_via_import_static_member_descent() {
        let mut existing = BTreeSet::new();
        existing.insert("src/factory.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/a.ts".to_string(),
            vec![mapping("Factory", "Factory", "./factory")],
        );
        let class_node = {
            let mut n = exported(node(
                "class:Factory",
                "Factory",
                NodeKind::Class,
                "src/factory.ts",
                Language::TypeScript,
            ));
            n.qualified_name = "Factory".to_string();
            n
        };
        let method = {
            let mut n = node(
                "method:create",
                "create",
                NodeKind::Method,
                "src/factory.ts",
                Language::TypeScript,
            );
            n.qualified_name = "Factory::create".to_string();
            n
        };
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![class_node, method],
            ..Default::default()
        };
        let r = reference(
            "Factory.create",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "method:create");
    }

    #[test]
    fn resolve_module_import_to_file_namespace() {
        let mut existing = BTreeSet::new();
        existing.insert("src/ns.ts".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/a.ts".to_string(),
            vec![ImportMapping {
                local_name: "ns".to_string(),
                exported_name: "*".to_string(),
                source: "./ns".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let file = file_node("src/ns.ts", Language::TypeScript);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![file],
            ..Default::default()
        };
        let r = reference("ns", EdgeKind::Imports, "src/a.ts", Language::TypeScript);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:src/ns.ts");
    }

    #[test]
    fn resolve_go_cross_package_reference_resolves_exported_member() {
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "main.go".to_string(),
            vec![ImportMapping {
                local_name: "pkga".to_string(),
                exported_name: "*".to_string(),
                source: "example.com/proj/pkga".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let target = {
            let mut n = exported(node(
                "function:FuncX",
                "FuncX",
                NodeKind::Function,
                "pkga/x.go",
                Language::Go,
            ));
            n.is_exported = true;
            n
        };
        let mut existing = BTreeSet::new();
        existing.insert("pkga/x.go".to_string());
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert("main.go".to_string(), "package main".to_string());
                m
            },
            import_mappings,
            nodes: vec![target],
            go_module: Some(GoModule {
                module_path: "example.com/proj".to_string(),
                dir: String::new(),
            }),
            ..Default::default()
        };
        let r = reference("pkga.FuncX", EdgeKind::Calls, "main.go", Language::Go);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:FuncX");
    }

    #[test]
    fn resolve_python_module_member_resolves() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/mod.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "mod".to_string(),
                exported_name: "*".to_string(),
                source: "pkg.mod".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let helper = node(
            "function:helper",
            "helper",
            NodeKind::Function,
            "pkg/mod.py",
            Language::Python,
        );
        let mod_file = {
            let mut n = file_node("pkg/mod.py", Language::Python);
            n.name = "mod.py".to_string();
            n
        };
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert("app.py".to_string(), "import mod".to_string());
                m
            },
            import_mappings,
            nodes: vec![helper, mod_file],
            ..Default::default()
        };
        let r = reference("mod.helper", EdgeKind::Calls, "app.py", Language::Python);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:helper");
        assert_eq!(resolved.confidence, 0.85);
    }

    #[test]
    fn resolve_python_module_member_uses_exported_name_for_from_import_alias() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/module.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "mod_alias".to_string(),
                exported_name: "module".to_string(),
                source: "pkg".to_string(),
                is_default: false,
                is_namespace: false,
            }],
        );
        let target = node(
            "function:func",
            "func",
            NodeKind::Function,
            "pkg/module.py",
            Language::Python,
        );
        let module_file = file_node("pkg/module.py", Language::Python);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target, module_file],
            ..Default::default()
        };
        let r = reference(
            "mod_alias.func",
            EdgeKind::Calls,
            "app.py",
            Language::Python,
        );

        let resolved = resolve_via_import(&r, &ctx).expect("aliased submodule resolves");
        assert_eq!(resolved.target_node_id, "function:func");
        assert!(python_module_member_is_claimed(&r, &ctx));
    }

    #[test]
    fn resolve_python_plain_module_alias_remains_supported() {
        let mut existing = BTreeSet::new();
        existing.insert("top_level.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "tl".to_string(),
                exported_name: "*".to_string(),
                source: "top_level".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let target = node(
            "function:top_func",
            "top_func",
            NodeKind::Function,
            "top_level.py",
            Language::Python,
        );
        let module_file = file_node("top_level.py", Language::Python);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target, module_file],
            ..Default::default()
        };
        let r = reference("tl.top_func", EdgeKind::Calls, "app.py", Language::Python);

        let resolved = resolve_via_import(&r, &ctx).expect("plain module alias resolves");
        assert_eq!(resolved.target_node_id, "function:top_func");
        assert!(python_module_member_is_claimed(&r, &ctx));
    }

    #[test]
    fn python_from_import_without_submodule_keeps_member_semantics() {
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "Alias".to_string(),
                exported_name: "Thing".to_string(),
                source: "pkg".to_string(),
                is_default: false,
                is_namespace: false,
            }],
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            import_mappings,
            ..Default::default()
        };
        let r = reference("Alias.run", EdgeKind::Calls, "app.py", Language::Python);

        assert!(!python_module_member_is_claimed(&r, &ctx));
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn python_aliased_member_function_ref_resolves_in_its_module() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/types.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "Alias".to_string(),
                exported_name: "Thing".to_string(),
                source: "pkg.types".to_string(),
                is_default: false,
                is_namespace: false,
            }],
        );
        let target = node(
            "class:thing",
            "Thing",
            NodeKind::Class,
            "pkg/types.py",
            Language::Python,
        );
        let module_file = file_node("pkg/types.py", Language::Python);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target, module_file],
            ..Default::default()
        };
        let mut reference = reference("Alias", EdgeKind::References, "app.py", Language::Python);
        reference.is_function_ref = true;

        let resolved = resolve_via_import(&reference, &ctx).expect("aliased member value");
        assert_eq!(resolved.target_node_id, "class:thing");
    }

    #[test]
    fn python_duplicate_module_alias_is_claimed_but_unresolved() {
        let mut existing = BTreeSet::new();
        existing.insert("a.py".to_string());
        existing.insert("b.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![
                ImportMapping {
                    local_name: "dup".to_string(),
                    exported_name: "*".to_string(),
                    source: "a".to_string(),
                    is_default: false,
                    is_namespace: true,
                },
                ImportMapping {
                    local_name: "dup".to_string(),
                    exported_name: "*".to_string(),
                    source: "b".to_string(),
                    is_default: false,
                    is_namespace: true,
                },
            ],
        );
        let target = node(
            "function:run",
            "run",
            NodeKind::Function,
            "a.py",
            Language::Python,
        );
        let a_file = file_node("a.py", Language::Python);
        let b_file = file_node("b.py", Language::Python);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![target, a_file, b_file],
            ..Default::default()
        };
        let r = reference("dup.run", EdgeKind::Calls, "app.py", Language::Python);

        assert!(python_module_member_is_claimed(&r, &ctx));
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn python_duplicate_member_in_module_is_claimed_but_unresolved() {
        let mut existing = BTreeSet::new();
        existing.insert("pkg/mod.py".to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "app.py".to_string(),
            vec![ImportMapping {
                local_name: "mod".to_string(),
                exported_name: "*".to_string(),
                source: "pkg.mod".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let first = node(
            "function:first",
            "run",
            NodeKind::Function,
            "pkg/mod.py",
            Language::Python,
        );
        let second = node(
            "function:second",
            "run",
            NodeKind::Function,
            "pkg/mod.py",
            Language::Python,
        );
        let module_file = file_node("pkg/mod.py", Language::Python);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            import_mappings,
            nodes: vec![first, second, module_file],
            ..Default::default()
        };
        let r = reference("mod.run", EdgeKind::Calls, "app.py", Language::Python);

        assert!(python_module_member_is_claimed(&r, &ctx));
        assert!(resolve_via_import(&r, &ctx).is_none());
    }

    #[test]
    fn resolve_python_absolute_module_import() {
        let mod_file = file_node("a/b/c.py", Language::Python);
        let name_file = {
            let mut n = mod_file.clone();
            n.name = "c.py".to_string();
            n
        };
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert("app.py".to_string(), "import a.b.c".to_string());
                m
            },
            nodes: vec![name_file],
            ..Default::default()
        };
        let r = reference("a.b.c", EdgeKind::Imports, "app.py", Language::Python);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:a/b/c.py");
    }

    #[test]
    fn resolve_rust_path_reference_via_crate_root() {
        let mut existing = BTreeSet::new();
        existing.insert("src/lib.rs".to_string());
        existing.insert("src/utils.rs".to_string());
        let leaf = node(
            "function:helper",
            "helper",
            NodeKind::Function,
            "src/utils.rs",
            Language::Rust,
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert(
                    "src/main_mod.rs".to_string(),
                    "use crate::utils::helper;".to_string(),
                );
                m
            },
            nodes: vec![leaf],
            ..Default::default()
        };
        let r = reference(
            "crate::utils::helper",
            EdgeKind::Calls,
            "src/main_mod.rs",
            Language::Rust,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "function:helper");
    }

    #[test]
    fn resolve_lua_require_dotted_module() {
        let mut existing = BTreeSet::new();
        existing.insert("game/lib/mod.lua".to_string());
        let file = file_node("game/lib/mod.lua", Language::Lua);
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert(
                    "game/main.lua".to_string(),
                    "require('lib.mod')".to_string(),
                );
                m
            },
            nodes: vec![file],
            ..Default::default()
        };
        let r = reference(
            "game.lib.mod",
            EdgeKind::Imports,
            "game/main.lua",
            Language::Lua,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:game/lib/mod.lua");
    }

    /// A context over `files` (each a Lua file unless its extension says
    /// otherwise) under the Lua settings `roots` and `loaders` (W9-02).
    fn lua_context(files: &[&str], loaders: &[&str], roots: &[&str]) -> TestContext {
        TestContext {
            project_root: "/proj".to_string(),
            existing_files: files.iter().map(|file| file.to_string()).collect(),
            nodes: files
                .iter()
                .map(|file| {
                    let language = if file.ends_with(".luau") {
                        Language::Luau
                    } else if file.ends_with(".lua") {
                        Language::Lua
                    } else if file.ends_with(".xml") {
                        Language::Xml
                    } else {
                        Language::Unknown
                    };
                    file_node(file, language)
                })
                .collect(),
            lua_loaders: codegraph_extract::LuaLoaders::merge(
                Some(&serde_json::json!({"loader_functions": loaders, "module_roots": roots})),
                None,
            ),
            ..Default::default()
        }
    }

    fn lua_target(ctx: &TestContext, name: &str, from: &str) -> Option<String> {
        resolve_lua_require(
            &reference(name, EdgeKind::Imports, from, Language::Lua),
            ctx,
        )
        .map(|resolved| resolved.target_node_id)
    }

    /// W9-02: a module root is looked in before the project-wide search,
    /// which would take the file nearer the requiring one.
    #[test]
    fn resolve_lua_require_prefers_a_module_root() {
        let files = ["game/util.lua", "Script/util.lua", "game/main.lua"];
        let plain = lua_context(&files, &[], &[]);
        assert_eq!(
            lua_target(&plain, "util", "game/main.lua").as_deref(),
            Some("file:game/util.lua")
        );
        let rooted = lua_context(&files, &[], &["Script"]);
        assert_eq!(
            lua_target(&rooted, "util", "game/main.lua").as_deref(),
            Some("file:Script/util.lua")
        );
        // `.` is the project root.
        let files = ["util.lua", "game/util.lua", "game/main.lua"];
        let rooted = lua_context(&files, &[], &["."]);
        assert_eq!(
            lua_target(&rooted, "util", "game/main.lua").as_deref(),
            Some("file:util.lua")
        );
    }

    /// W9-02: the roots are tried in the order written, each candidate in
    /// turn within a root.
    #[test]
    fn resolve_lua_require_tries_roots_in_their_order() {
        let files = [
            "A/ui/button.lua",
            "B/ui/button.lua",
            "B/ui/button/init.lua",
            "main.lua",
        ];
        for (roots, expected) in [
            (["A", "B"], "file:A/ui/button.lua"),
            (["B", "A"], "file:B/ui/button.lua"),
        ] {
            let ctx = lua_context(&files, &[], &roots);
            assert_eq!(
                lua_target(&ctx, "ui.button", "main.lua").as_deref(),
                Some(expected),
                "{roots:?}"
            );
        }
        // Within a root, `p.lua` comes before `p/init.lua`; a later root's
        // `p.lua` does not come before an earlier root's `p/init.lua`.
        let files = ["A/ui/button/init.lua", "B/ui/button.lua", "main.lua"];
        let ctx = lua_context(&files, &[], &["A", "B"]);
        assert_eq!(
            lua_target(&ctx, "ui.button", "main.lua").as_deref(),
            Some("file:A/ui/button/init.lua")
        );
    }

    /// W9-02: when no root holds the module, the project-wide search
    /// resolves it as before.
    #[test]
    fn resolve_lua_require_falls_back_when_no_root_holds_the_module() {
        let files = ["lib/util.lua", "Script/other.lua", "main.lua"];
        let ctx = lua_context(&files, &[], &["Script"]);
        assert_eq!(
            lua_target(&ctx, "util", "main.lua").as_deref(),
            Some("file:lib/util.lua")
        );
        assert_eq!(lua_target(&ctx, "missing", "main.lua"), None);
    }

    /// W9-02: under a root, the requiring file itself is skipped for the
    /// next candidate, as the project-wide search skips it.
    #[test]
    fn resolve_lua_require_skips_its_own_file_under_a_root() {
        let files = ["Script/util.lua", "Script/util/init.lua", "lib/util.lua"];
        let ctx = lua_context(&files, &[], &["Script"]);
        assert_eq!(
            lua_target(&ctx, "util", "Script/util.lua").as_deref(),
            Some("file:Script/util/init.lua")
        );
        let files = ["Script/util.lua", "lib/util.lua"];
        let ctx = lua_context(&files, &[], &["Script"]);
        assert_eq!(
            lua_target(&ctx, "util", "Script/util.lua").as_deref(),
            None,
            "the project-wide search skips its own file too, as upstream's does"
        );
    }

    /// OD-B83: a literal is read as the file path it is written as only in a
    /// project with Lua settings, before the dotted candidates; without
    /// them `foo.lua` stays the module `foo/lua`.
    #[test]
    fn resolve_lua_require_reads_a_file_literal_only_with_settings() {
        let files = [
            "Script/Activity/ActivityMgrC.lua",
            "foo.lua",
            "foo/lua.lua",
            "main.lua",
        ];
        let plain = lua_context(&files, &[], &[]);
        assert_eq!(
            lua_target(&plain, "Script/Activity/ActivityMgrC.lua", "main.lua"),
            None
        );
        assert_eq!(
            lua_target(&plain, "foo.lua", "main.lua").as_deref(),
            Some("file:foo/lua.lua")
        );
        for configured in [
            lua_context(&files, &["Require"], &[]),
            lua_context(&files, &[], &["Lib"]),
        ] {
            assert_eq!(
                lua_target(&configured, "Script/Activity/ActivityMgrC.lua", "main.lua").as_deref(),
                Some("file:Script/Activity/ActivityMgrC.lua")
            );
            assert_eq!(
                lua_target(&configured, "foo.lua", "main.lua").as_deref(),
                Some("file:foo.lua")
            );
        }
        // Under a root, the literal too, before the dotted candidates.
        let files = ["Script/Foo.lua", "Script/Foo/lua.lua", "main.lua"];
        let ctx = lua_context(&files, &[], &["Script"]);
        assert_eq!(
            lua_target(&ctx, "Foo.lua", "main.lua").as_deref(),
            Some("file:Script/Foo.lua")
        );
    }

    /// OD-B83: only a Lua or Luau file answers a literal read as written; a
    /// file of another language is no module.
    #[test]
    fn resolve_lua_require_takes_a_file_literal_only_when_it_is_lua() {
        let files = [
            "Script/Foo.xml",
            "Script/Bar.luau",
            "lib/Script/Foo.xml",
            "main.lua",
        ];
        let ctx = lua_context(&files, &["Require"], &["."]);
        assert_eq!(lua_target(&ctx, "Script/Foo.xml", "main.lua"), None);
        assert_eq!(
            lua_target(&ctx, "Script/Bar.luau", "main.lua").as_deref(),
            Some("file:Script/Bar.luau")
        );
        // A non-Lua match does not hide a Lua one the search finds.
        let files = ["a/Foo.cfg", "b/Foo.cfg", "main.lua"];
        let mut ctx = lua_context(&files, &["Require"], &[]);
        ctx.nodes[1].language = Language::Lua;
        assert_eq!(
            lua_target(&ctx, "Foo.cfg", "main.lua").as_deref(),
            Some("file:b/Foo.cfg")
        );
    }

    #[test]
    fn resolve_java_imported_reference_qualified_member() {
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "Caller.java".to_string(),
            vec![mapping("Utils", "Utils", "com.example.Utils")],
        );
        let member = node(
            "method:doIt",
            "doIt",
            NodeKind::Method,
            "com/example/Utils.java",
            Language::Java,
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            file_contents: {
                let mut m = BTreeMap::new();
                m.insert(
                    "Caller.java".to_string(),
                    "import com.example.Utils;".to_string(),
                );
                m
            },
            import_mappings,
            nodes: vec![member],
            ..Default::default()
        };
        let r = reference("Utils.doIt", EdgeKind::Calls, "Caller.java", Language::Java);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "method:doIt");
    }

    #[test]
    fn find_exported_symbol_local_alias_const_form_prefers_original_function() {
        let target = node(
            "function:fn",
            "fn",
            NodeKind::Function,
            "src/mod.ts",
            Language::TypeScript,
        );
        let alias = exported(node(
            "constant:a",
            "a",
            NodeKind::Constant,
            "src/mod.ts",
            Language::TypeScript,
        ));
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/mod.ts".to_string(),
            vec![ReExport::LocalAlias {
                exported_name: "a".to_string(),
                original_name: "fn".to_string(),
            }],
        );
        let ctx = TestContext {
            nodes: vec![alias, target],
            re_exports,
            ..Default::default()
        };
        let want = Want {
            is_default: false,
            is_namespace: false,
            exported_name: "a".to_string(),
            member_name: None,
            stated_default: false,
        };

        let found = find_exported_symbol(
            "src/mod.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("local const alias resolves");

        assert_eq!(found.id, "function:fn");
    }

    #[test]
    fn find_exported_symbol_local_alias_named_form_targets_unexported_function() {
        let target = node(
            "function:fn",
            "fn",
            NodeKind::Function,
            "src/mod.ts",
            Language::TypeScript,
        );
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/mod.ts".to_string(),
            vec![ReExport::LocalAlias {
                exported_name: "a".to_string(),
                original_name: "fn".to_string(),
            }],
        );
        let ctx = TestContext {
            nodes: vec![target],
            re_exports,
            ..Default::default()
        };
        let want = Want {
            is_default: false,
            is_namespace: false,
            exported_name: "a".to_string(),
            member_name: None,
            stated_default: false,
        };

        let found = find_exported_symbol(
            "src/mod.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("local named alias resolves");

        assert_eq!(found.id, "function:fn");
    }

    #[test]
    fn find_exported_symbol_local_alias_default_form_targets_unexported_function() {
        let target = node(
            "function:fn",
            "fn",
            NodeKind::Function,
            "src/mod.ts",
            Language::TypeScript,
        );
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/mod.ts".to_string(),
            vec![ReExport::LocalAlias {
                exported_name: "default".to_string(),
                original_name: "fn".to_string(),
            }],
        );
        let ctx = TestContext {
            nodes: vec![target],
            re_exports,
            ..Default::default()
        };
        let want = Want {
            is_default: true,
            is_namespace: false,
            exported_name: "default".to_string(),
            member_name: None,
            stated_default: false,
        };

        let found = find_exported_symbol(
            "src/mod.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("local default alias resolves");

        assert_eq!(found.id, "function:fn");
    }

    #[test]
    fn find_exported_symbol_local_alias_default_form_ignores_unrelated_exported_function() {
        let target = node(
            "function:fn",
            "fn",
            NodeKind::Function,
            "src/mod.ts",
            Language::TypeScript,
        );
        let unrelated = exported(node(
            "function:other",
            "other",
            NodeKind::Function,
            "src/mod.ts",
            Language::TypeScript,
        ));
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/mod.ts".to_string(),
            vec![ReExport::LocalAlias {
                exported_name: "default".to_string(),
                original_name: "fn".to_string(),
            }],
        );
        let ctx = TestContext {
            nodes: vec![unrelated, target],
            re_exports,
            ..Default::default()
        };
        let want = Want {
            is_default: true,
            is_namespace: false,
            exported_name: "default".to_string(),
            member_name: None,
            stated_default: false,
        };

        let found = find_exported_symbol(
            "src/mod.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("local default alias resolves");

        assert_eq!(found.id, "function:fn");
    }

    #[test]
    fn find_exported_symbol_follows_named_reexport_chain() {
        let mut existing = BTreeSet::new();
        existing.insert("src/index.ts".to_string());
        existing.insert("src/impl.ts".to_string());
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/index.ts".to_string(),
            vec![ReExport::Named {
                exported_name: "Widget".to_string(),
                original_name: "Widget".to_string(),
                source: "./impl".to_string(),
            }],
        );
        let target = exported(node(
            "class:Widget",
            "Widget",
            NodeKind::Class,
            "src/impl.ts",
            Language::TypeScript,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            re_exports,
            nodes: vec![target],
            ..Default::default()
        };
        let want = Want {
            is_default: false,
            is_namespace: false,
            exported_name: "Widget".to_string(),
            member_name: None,
            stated_default: false,
        };
        let found = find_exported_symbol(
            "src/index.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("found via re-export");
        assert_eq!(found.id, "class:Widget");
    }

    #[test]
    fn find_exported_symbol_follows_wildcard_reexport() {
        let mut existing = BTreeSet::new();
        existing.insert("src/index.ts".to_string());
        existing.insert("src/impl.ts".to_string());
        let mut re_exports = BTreeMap::new();
        re_exports.insert(
            "src/index.ts".to_string(),
            vec![ReExport::Wildcard {
                source: "./impl".to_string(),
            }],
        );
        let target = exported(node(
            "function:go",
            "go",
            NodeKind::Function,
            "src/impl.ts",
            Language::TypeScript,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            re_exports,
            nodes: vec![target],
            ..Default::default()
        };
        let want = Want {
            is_default: false,
            is_namespace: false,
            exported_name: "go".to_string(),
            member_name: None,
            stated_default: false,
        };
        let found = find_exported_symbol(
            "src/index.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("found via wildcard");
        assert_eq!(found.id, "function:go");
    }

    #[test]
    fn find_exported_symbol_respects_depth_and_visited_guards() {
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            ..Default::default()
        };
        let want = Want {
            is_default: false,
            is_namespace: false,
            exported_name: "x".to_string(),
            member_name: None,
            stated_default: false,
        };
        assert!(
            find_exported_symbol(
                "src/a.ts",
                &want,
                Language::TypeScript,
                &ctx,
                &mut BTreeSet::new(),
                REEXPORT_MAX_DEPTH + 1,
            )
            .is_none()
        );

        let mut visited = BTreeSet::new();
        visited.insert("src/a.ts".to_string());
        assert!(
            find_exported_symbol(
                "src/a.ts",
                &want,
                Language::TypeScript,
                &ctx,
                &mut visited,
                0,
            )
            .is_none()
        );
    }

    #[test]
    fn find_exported_symbol_default_and_namespace_hits() {
        let comp = exported(node(
            "component:C",
            "C",
            NodeKind::Component,
            "src/c.tsx",
            Language::Tsx,
        ));
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            nodes: vec![comp],
            ..Default::default()
        };
        let want_default = Want {
            is_default: true,
            is_namespace: false,
            exported_name: "default".to_string(),
            member_name: None,
            stated_default: false,
        };
        let found = find_exported_symbol(
            "src/c.tsx",
            &want_default,
            Language::Tsx,
            &ctx,
            &mut BTreeSet::new(),
            0,
        )
        .expect("default hit");
        assert_eq!(found.id, "component:C");

        let member = exported(node(
            "function:m",
            "m",
            NodeKind::Function,
            "src/ns.ts",
            Language::TypeScript,
        ));
        let ctx2 = TestContext {
            project_root: "/proj".to_string(),
            nodes: vec![member],
            ..Default::default()
        };
        let want_ns = Want {
            is_default: false,
            is_namespace: true,
            exported_name: "*".to_string(),
            member_name: Some("m".to_string()),
            stated_default: false,
        };
        let found2 = find_exported_symbol(
            "src/ns.ts",
            &want_ns,
            Language::TypeScript,
            &ctx2,
            &mut BTreeSet::new(),
            0,
        )
        .expect("namespace member hit");
        assert_eq!(found2.id, "function:m");
    }

    #[test]
    fn resolve_static_member_declines_non_container() {
        let container = node(
            "function:f",
            "f",
            NodeKind::Function,
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = TestContext::default();
        let r = reference("f.x", EdgeKind::Calls, "src/a.ts", Language::TypeScript);
        assert!(resolve_static_member(&container, &r, "f", &ctx).is_none());
    }

    #[test]
    fn resolve_static_member_prefers_callable_for_calls() {
        let container = {
            let mut n = node(
                "class:C",
                "C",
                NodeKind::Class,
                "src/c.ts",
                Language::TypeScript,
            );
            n.qualified_name = "C".to_string();
            n
        };
        let method = {
            let mut n = node(
                "method:m",
                "m",
                NodeKind::Method,
                "src/c.ts",
                Language::TypeScript,
            );
            n.qualified_name = "C::m".to_string();
            n
        };
        let prop = {
            let mut n = node(
                "variable:m",
                "m",
                NodeKind::Variable,
                "src/c.ts",
                Language::TypeScript,
            );
            n.qualified_name = "C::m".to_string();
            n
        };
        let ctx = TestContext {
            nodes: vec![prop, method],
            ..Default::default()
        };
        let r = reference("C.m", EdgeKind::Calls, "src/x.ts", Language::TypeScript);
        let resolved = resolve_static_member(&container, &r, "C", &ctx).expect("resolves");
        assert_eq!(resolved.kind, NodeKind::Method);
    }

    #[test]
    fn resolve_static_member_no_match_is_none() {
        let container = {
            let mut n = node(
                "class:C",
                "C",
                NodeKind::Class,
                "src/c.ts",
                Language::TypeScript,
            );
            n.qualified_name = "C".to_string();
            n
        };
        let ctx = TestContext::default();
        let r = reference(
            "C.missing",
            EdgeKind::Calls,
            "src/x.ts",
            Language::TypeScript,
        );
        assert!(resolve_static_member(&container, &r, "C", &ctx).is_none());
    }

    #[test]
    fn is_static_member_container_classification() {
        assert!(is_static_member_container(NodeKind::Class));
        assert!(is_static_member_container(NodeKind::Struct));
        assert!(is_static_member_container(NodeKind::Interface));
        assert!(is_static_member_container(NodeKind::Enum));
        assert!(is_static_member_container(NodeKind::Trait));
        assert!(is_static_member_container(NodeKind::Protocol));
        assert!(!is_static_member_container(NodeKind::Function));
    }

    #[test]
    fn drop_last_segment_behavior() {
        assert_eq!(drop_last_segment("a/b/c"), vec!["a", "b"]);
        assert_eq!(drop_last_segment("only"), Vec::<&str>::new());
    }

    #[test]
    fn find_python_module_file_via_module_and_init() {
        let mod_file = {
            let mut n = file_node("a/b/c.py", Language::Python);
            n.name = "c.py".to_string();
            n
        };
        let ctx = TestContext {
            nodes: vec![mod_file],
            ..Default::default()
        };
        assert_eq!(
            find_python_module_file("a.b.c", &ctx, "app.py"),
            Some("a/b/c.py".to_string())
        );

        let init_file = {
            let mut n = file_node("a/b/__init__.py", Language::Python);
            n.name = "__init__.py".to_string();
            n
        };
        let ctx2 = TestContext {
            nodes: vec![init_file],
            ..Default::default()
        };
        assert_eq!(
            find_python_module_file("a.b", &ctx2, "app.py"),
            Some("a/b/__init__.py".to_string())
        );
    }

    #[test]
    fn find_python_module_file_rejects_empty_and_relative() {
        let ctx = TestContext::default();
        assert!(find_python_module_file("", &ctx, "app.py").is_none());
        assert!(find_python_module_file(".rel", &ctx, "app.py").is_none());
    }

    #[test]
    fn rust_self_module_dir_variants() {
        assert_eq!(rust_self_module_dir("src/mod.rs"), "src");
        assert_eq!(rust_self_module_dir("src/lib.rs"), "src");
        assert_eq!(rust_self_module_dir("src/foo.rs"), "src/foo");
        assert_eq!(rust_self_module_dir("foo.rs"), "foo");
    }

    #[test]
    fn rust_crate_root_dir_walks_up() {
        let mut existing = BTreeSet::new();
        existing.insert("src/lib.rs".to_string());
        let ctx = TestContext {
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            rust_crate_root_dir("src/deep/mod.rs", &ctx),
            Some("src".to_string())
        );

        let empty_ctx = TestContext::default();
        assert!(rust_crate_root_dir("src/deep/mod.rs", &empty_ctx).is_none());
    }

    #[test]
    fn resolve_rust_module_file_self_super_and_bare() {
        let mut existing = BTreeSet::new();
        existing.insert("src/lib.rs".to_string());
        existing.insert("src/app/sub.rs".to_string());
        existing.insert("src/sibling.rs".to_string());
        let ctx = TestContext {
            existing_files: existing,
            ..Default::default()
        };
        assert_eq!(
            resolve_rust_module_file(&["self", "sub"], "src/app.rs", &ctx),
            Some("src/app/sub.rs".to_string())
        );
        assert_eq!(
            resolve_rust_module_file(&["super", "sibling"], "src/app/mod.rs", &ctx),
            Some("src/sibling.rs".to_string())
        );
        assert!(resolve_rust_module_file(&[], "src/app.rs", &ctx).is_none());
    }

    // ---- Import candidates are the indexed files (W7-27) ---------------------

    /// A context whose `indexed` files are the index's and whose `disk` files
    /// exist only on disk: `file_exists` answers for both, the trait's
    /// `is_indexed_file` for the first alone.
    fn indexed_and_on_disk(indexed: &[&str], disk: &[&str]) -> TestContext {
        TestContext {
            project_root: "/proj".to_string(),
            existing_files: indexed.iter().map(|path| path.to_string()).collect(),
            disk_only_files: disk.iter().map(|path| path.to_string()).collect(),
            ..Default::default()
        }
    }

    /// The `.ts` a TypeScript `.js` specifier stands for is a candidate only
    /// when the index holds it.
    #[test]
    fn a_typescript_source_for_a_js_specifier_only_on_disk_is_no_candidate() {
        let resolve = |ctx: &TestContext| {
            resolve_import_path("./foo.js", "src/a.ts", Language::TypeScript, ctx)
        };
        let ctx = indexed_and_on_disk(&["src/foo.js"], &["src/foo.ts"]);
        assert!(ctx.file_exists("src/foo.ts"));
        assert_eq!(resolve(&ctx).as_deref(), Some("src/foo.js"));
        let ctx = indexed_and_on_disk(&["src/foo.js", "src/foo.ts"], &[]);
        assert_eq!(resolve(&ctx).as_deref(), Some("src/foo.ts"));
    }

    /// A specifier's extension candidates are the indexed files: `./foo.ts`
    /// only on disk gives way to the indexed `./foo/index.ts`.
    #[test]
    fn an_extension_candidate_only_on_disk_is_no_candidate() {
        let resolve =
            |ctx: &TestContext| resolve_import_path("./foo", "src/a.ts", Language::TypeScript, ctx);
        let ctx = indexed_and_on_disk(&["src/foo/index.ts"], &["src/foo.ts"]);
        assert_eq!(resolve(&ctx).as_deref(), Some("src/foo/index.ts"));
        let ctx = indexed_and_on_disk(&["src/foo/index.ts", "src/foo.ts"], &[]);
        assert_eq!(resolve(&ctx).as_deref(), Some("src/foo.ts"));
    }

    /// The path as written is a candidate only when the index holds it: a
    /// JSON file the index does not hold names no file.
    #[test]
    fn the_written_path_only_on_disk_is_no_candidate() {
        let resolve = |ctx: &TestContext| {
            resolve_import_path("./data.json", "src/a.ts", Language::TypeScript, ctx)
        };
        assert_eq!(resolve(&indexed_and_on_disk(&[], &["src/data.json"])), None);
        assert_eq!(
            resolve(&indexed_and_on_disk(&["src/data.json"], &[])).as_deref(),
            Some("src/data.json")
        );
    }

    /// A Python relative import's module and package candidates are the
    /// indexed files: `pkg/util.py` only on disk gives way to the indexed
    /// package `pkg/util/__init__.py`.
    #[test]
    fn a_python_relative_module_only_on_disk_is_no_candidate() {
        let resolve =
            |ctx: &TestContext| resolve_import_path(".util", "pkg/main.py", Language::Python, ctx);
        let ctx = indexed_and_on_disk(&["pkg/util/__init__.py"], &["pkg/util.py"]);
        assert_eq!(resolve(&ctx).as_deref(), Some("pkg/util/__init__.py"));
        let ctx = indexed_and_on_disk(&["pkg/util/__init__.py", "pkg/util.py"], &[]);
        assert_eq!(resolve(&ctx).as_deref(), Some("pkg/util.py"));
    }

    /// A Python relative import's bare path (a namespace package's
    /// directory) is a candidate only when the index holds that path.
    #[test]
    fn a_python_relative_bare_path_only_on_disk_is_no_candidate() {
        let resolve =
            |ctx: &TestContext| resolve_import_path(".sub", "pkg/app.py", Language::Python, ctx);
        assert_eq!(resolve(&indexed_and_on_disk(&[], &["pkg/sub"])), None);
        assert_eq!(
            resolve(&indexed_and_on_disk(&["pkg/sub"], &[])).as_deref(),
            Some("pkg/sub")
        );
    }

    /// `require('..')` up to the project root takes the first `index` file
    /// the index holds there.
    #[test]
    fn a_root_index_only_on_disk_is_no_candidate() {
        let resolve =
            |ctx: &TestContext| resolve_import_path("..", "lib/a.js", Language::JavaScript, ctx);
        let ctx = indexed_and_on_disk(&["index.jsx"], &["index.js"]);
        assert_eq!(resolve(&ctx).as_deref(), Some("index.jsx"));
        let ctx = indexed_and_on_disk(&["index.jsx", "index.js"], &[]);
        assert_eq!(resolve(&ctx).as_deref(), Some("index.js"));
    }

    /// An include directory's candidate with an inferred extension is one
    /// only when the index holds it: the next directory's header answers.
    #[test]
    fn an_include_directory_header_only_on_disk_is_no_candidate() {
        let resolve = |indexed: &[&str], disk: &[&str]| {
            let ctx = TestContext {
                cpp_include_dirs: vec!["inc1".to_string(), "inc2".to_string()],
                ..indexed_and_on_disk(indexed, disk)
            };
            resolve_import_path("util", "src/a.c", Language::C, &ctx)
        };
        assert_eq!(
            resolve(&["inc2/util.h"], &["inc1/util.h"]).as_deref(),
            Some("inc2/util.h")
        );
        assert_eq!(
            resolve(&["inc2/util.h", "inc1/util.h"], &[]).as_deref(),
            Some("inc1/util.h")
        );
    }

    /// An include directory's candidate as written is one only when the
    /// index holds it: the next directory's header answers.
    #[test]
    fn an_include_directory_path_only_on_disk_is_no_candidate() {
        let resolve = |indexed: &[&str], disk: &[&str]| {
            let ctx = TestContext {
                cpp_include_dirs: vec!["inc1".to_string(), "inc2".to_string()],
                ..indexed_and_on_disk(indexed, disk)
            };
            resolve_import_path("util.h", "src/a.c", Language::C, &ctx)
        };
        assert_eq!(
            resolve(&["inc2/util.h"], &["inc1/util.h"]).as_deref(),
            Some("inc2/util.h")
        );
        assert_eq!(
            resolve(&["inc2/util.h", "inc1/util.h"], &[]).as_deref(),
            Some("inc1/util.h")
        );
    }

    /// A PHP include's path as written is a candidate only when the index
    /// holds it: `inc/db.inc` only on disk gives way to `inc/db.inc.php`.
    #[test]
    fn a_php_include_path_only_on_disk_is_no_candidate() {
        let resolve = |ctx: &TestContext| resolve_php_include_path("inc/db.inc", "index.php", ctx);
        let ctx = indexed_and_on_disk(&["inc/db.inc.php"], &["inc/db.inc"]);
        assert_eq!(resolve(&ctx).as_deref(), Some("inc/db.inc.php"));
        let ctx = indexed_and_on_disk(&["inc/db.inc.php", "inc/db.inc"], &[]);
        assert_eq!(resolve(&ctx).as_deref(), Some("inc/db.inc"));
    }

    /// A PHP include's `.php` candidate is one only when the index holds it.
    #[test]
    fn a_php_include_with_its_extension_only_on_disk_is_no_candidate() {
        let resolve = |ctx: &TestContext| resolve_php_include_path("inc/db", "index.php", ctx);
        assert_eq!(resolve(&indexed_and_on_disk(&[], &["inc/db.php"])), None);
        assert_eq!(
            resolve(&indexed_and_on_disk(&["inc/db.php"], &[])).as_deref(),
            Some("inc/db.php")
        );
    }

    /// A crate root is a `lib.rs` the index holds.
    #[test]
    fn a_crate_root_lib_only_on_disk_is_no_candidate() {
        let root = |ctx: &TestContext| rust_crate_root_dir("src/deep/mod.rs", ctx);
        assert_eq!(root(&indexed_and_on_disk(&[], &["src/lib.rs"])), None);
        assert_eq!(
            root(&indexed_and_on_disk(&["src/lib.rs"], &[])).as_deref(),
            Some("src")
        );
    }

    /// A crate root is a `main.rs` the index holds.
    #[test]
    fn a_crate_root_main_only_on_disk_is_no_candidate() {
        let root = |ctx: &TestContext| rust_crate_root_dir("src/deep/mod.rs", ctx);
        assert_eq!(root(&indexed_and_on_disk(&[], &["src/main.rs"])), None);
        assert_eq!(
            root(&indexed_and_on_disk(&["src/main.rs"], &[])).as_deref(),
            Some("src")
        );
    }

    /// A module's `{name}.rs` is a candidate only when the index holds it:
    /// `src/util.rs` only on disk gives way to the indexed
    /// `src/util/mod.rs`.
    #[test]
    fn a_rust_module_file_only_on_disk_is_no_candidate() {
        let module =
            |ctx: &TestContext| resolve_rust_module_file(&["self", "util"], "src/lib.rs", ctx);
        let ctx = indexed_and_on_disk(&["src/util/mod.rs"], &["src/util.rs"]);
        assert_eq!(module(&ctx).as_deref(), Some("src/util/mod.rs"));
        let ctx = indexed_and_on_disk(&["src/util/mod.rs", "src/util.rs"], &[]);
        assert_eq!(module(&ctx).as_deref(), Some("src/util.rs"));
    }

    /// A module's `{name}/mod.rs` is a candidate only when the index holds
    /// it.
    #[test]
    fn a_rust_module_directory_file_only_on_disk_is_no_candidate() {
        let module =
            |ctx: &TestContext| resolve_rust_module_file(&["self", "util"], "src/lib.rs", ctx);
        assert_eq!(
            module(&indexed_and_on_disk(&[], &["src/util/mod.rs"])),
            None
        );
        assert_eq!(
            module(&indexed_and_on_disk(&["src/util/mod.rs"], &[])).as_deref(),
            Some("src/util/mod.rs")
        );
    }

    // ---- Imported-singleton instance-method calls (#1292 / upstream 2ec877b) --

    /// The exporting file's source. `reproStore` is the singleton constant on
    /// line 7; `ReproStore::notifyJoinGuildStatus` is its method.
    const SINGLETON_STORE_SRC: &str = "export class ReproStore {\n  notifyJoinGuildStatus(): void {\n    console.log('notified');\n  }\n}\n\nexport const reproStore = new ReproStore();\n";

    /// Graph + context for `reproStore.<member>` called from `src/caller.ts`
    /// through `import { reproStore } from './store'`. `decl_line` places the
    /// constant's declaration span so the inferrer reads only those lines.
    fn singleton_ctx(decl_line: i64, source: &str) -> TestContext {
        let mut existing = BTreeSet::new();
        existing.insert("src/store.ts".to_string());
        let mut file_contents = BTreeMap::new();
        file_contents.insert("src/store.ts".to_string(), source.to_string());
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/caller.ts".to_string(),
            vec![mapping("reproStore", "reproStore", "./store")],
        );

        let class_node = {
            let mut n = exported(node(
                "class:ReproStore",
                "ReproStore",
                NodeKind::Class,
                "src/store.ts",
                Language::TypeScript,
            ));
            n.qualified_name = "ReproStore".to_string();
            n
        };
        let method = {
            let mut n = node(
                "method:notifyJoinGuildStatus",
                "notifyJoinGuildStatus",
                NodeKind::Method,
                "src/store.ts",
                Language::TypeScript,
            );
            n.qualified_name = "ReproStore::notifyJoinGuildStatus".to_string();
            n.start_line = 2;
            n.end_line = 4;
            n
        };
        let singleton = {
            let mut n = exported(node(
                "constant:reproStore",
                "reproStore",
                NodeKind::Constant,
                "src/store.ts",
                Language::TypeScript,
            ));
            n.start_line = decl_line;
            n.end_line = decl_line;
            n
        };

        TestContext {
            project_root: "/proj".to_string(),
            existing_files: existing,
            file_contents,
            import_mappings,
            nodes: vec![class_node, method, singleton],
            ..Default::default()
        }
    }

    #[test]
    fn imported_singleton_call_resolves_to_the_class_method() {
        let ctx = singleton_ctx(7, SINGLETON_STORE_SRC);
        let r = reference(
            "reproStore.notifyJoinGuildStatus",
            EdgeKind::Calls,
            "src/caller.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(
            resolved.target_node_id, "method:notifyJoinGuildStatus",
            "a call through an imported singleton must reach the METHOD, not the constant"
        );
        assert_eq!(resolved.resolved_by, ResolvedBy::InstanceMethod);
        assert_eq!(resolved.confidence, 0.85);
    }

    #[test]
    fn imported_singleton_member_read_still_references_the_value() {
        let ctx = singleton_ctx(7, SINGLETON_STORE_SRC);
        let r = reference(
            "reproStore.notifyJoinGuildStatus",
            EdgeKind::References,
            "src/caller.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(
            resolved.target_node_id, "constant:reproStore",
            "a plain member READ still points at the imported value"
        );
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
    }

    #[test]
    fn imported_singleton_call_keeps_constant_when_type_is_uninferable() {
        // `= makeStore()` matches no declaration pattern, so no type is
        // recovered and the existing constant edge stands — never a guess.
        let src = "export class ReproStore {\n  notifyJoinGuildStatus(): void {}\n}\n\nexport const reproStore = makeStore();\n";
        let ctx = singleton_ctx(5, src);
        let r = reference(
            "reproStore.notifyJoinGuildStatus",
            EdgeKind::Calls,
            "src/caller.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "constant:reproStore");
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
    }

    #[test]
    fn imported_singleton_call_keeps_constant_when_method_is_not_on_the_type() {
        // The type infers to `ReproStore`, but `ReproStore` declares no
        // `somethingElse`, so resolve_method_on_type validation fails.
        let ctx = singleton_ctx(7, SINGLETON_STORE_SRC);
        let r = reference(
            "reproStore.somethingElse",
            EdgeKind::Calls,
            "src/caller.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "constant:reproStore");
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
    }

    #[test]
    fn imported_singleton_type_is_read_only_from_its_own_declaration_lines() {
        // A same-named local in ANOTHER function must not donate a type: the
        // constant's own declaration span is line 9 only.
        let src = "export class ReproStore {\n  notifyJoinGuildStatus(): void {}\n}\n\nexport function unrelated(): void {\n  const reproStore = new ReproStore();\n}\n\nexport const reproStore = pickStore();\n";
        let ctx = singleton_ctx(9, src);
        let r = reference(
            "reproStore.notifyJoinGuildStatus",
            EdgeKind::Calls,
            "src/caller.ts",
            Language::TypeScript,
        );
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(
            resolved.target_node_id, "constant:reproStore",
            "the line-6 local must not type the line-9 constant"
        );
    }

    /// W7-24a1: an ArkTS module tries upstream's ArkTS extensions
    /// (`import-resolver.ts`, `b635dd46` line 35): `.ets` components first,
    /// then plain `.ts` logic modules, and ohpm's `Index.ets` entry.
    #[test]
    fn w724a1_arkts_resolves_with_upstreams_extensions() {
        assert_eq!(
            extension_resolution(Language::ArkTs),
            [
                ".ets",
                ".ts",
                ".d.ts",
                ".js",
                "/Index.ets",
                "/index.ets",
                "/index.ts",
                "/index.js",
            ]
        );
        let ctx = TestContext {
            existing_files: [
                "pages/Home.ets",
                "pages/util.ets",
                "pages/model.ts",
                "common/Index.ets",
                "lib/emit.ts",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            ..TestContext::default()
        };
        let resolve =
            |spec: &str| resolve_import_path(spec, "pages/Home.ets", Language::ArkTs, &ctx);
        assert_eq!(resolve("./util").as_deref(), Some("pages/util.ets"));
        assert_eq!(resolve("./model").as_deref(), Some("pages/model.ts"));
        assert_eq!(resolve("../common").as_deref(), Some("common/Index.ets"));
        // An emitted `.js` specifier names its TypeScript source, as for
        // TypeScript (`EMITTED_SPECIFIER_LANGUAGES`, `b635dd46` 615-617).
        assert_eq!(resolve("../lib/emit.js").as_deref(), Some("lib/emit.ts"));
    }

    /// W7-24a1: ArkTS reads its import statements and its re-exports the way
    /// TypeScript does (`extractImportMappings` and `extractReExports`,
    /// `b635dd46` 983 and 1443, both list arkts).
    #[test]
    fn w724a1_arkts_import_mappings_and_re_exports_read_like_typescript() {
        let module =
            "import { CartRepository } from \"data\";\nimport Def, { a as b } from './x';\n";
        let mappings = extract_import_mappings(module, Language::ArkTs);
        assert!(!mappings.is_empty(), "no ArkTS import mappings");
        assert_eq!(
            mappings,
            extract_import_mappings(module, Language::TypeScript)
        );
        let barrel = "export { CartRepository } from './src/main/ets/CartRepository';\nexport * from './more';\n";
        let re_exports = extract_re_exports(barrel, Language::ArkTs);
        assert!(!re_exports.is_empty(), "no ArkTS re-exports");
        assert_eq!(re_exports, extract_re_exports(barrel, Language::TypeScript));
    }

    /// W7-24a1: an ArkTS namespace import links the importing file to the
    /// module file, as TypeScript's does (upstream #1186, `b635dd46`
    /// 1925-1929).
    #[test]
    fn w724a1_arkts_namespace_import_links_the_module_file() {
        let mut import_mappings = BTreeMap::new();
        import_mappings.insert(
            "src/a.ets".to_string(),
            vec![ImportMapping {
                local_name: "ns".to_string(),
                exported_name: "*".to_string(),
                source: "./ns".to_string(),
                is_default: false,
                is_namespace: true,
            }],
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from(["src/ns.ets".to_string()]),
            import_mappings,
            nodes: vec![file_node("src/ns.ets", Language::ArkTs)],
            ..Default::default()
        };
        let r = reference("ns", EdgeKind::Imports, "src/a.ets", Language::ArkTs);
        let resolved = resolve_via_import(&r, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, "file:src/ns.ets");
    }

    /// W7-24b: a Nix path names a file, or a directory by its
    /// `default.nix` (upstream `EXTENSION_RESOLUTION.nix`, #1190).
    #[test]
    fn w724b_nix_resolves_files_and_directories() {
        assert_eq!(
            extension_resolution(Language::Nix),
            [".nix", "/default.nix"]
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: BTreeSet::from([
                "default.nix".to_string(),
                "foo.nix".to_string(),
                "a/foo.nix".to_string(),
                "lib/util/default.nix".to_string(),
            ]),
            ..Default::default()
        };
        let resolve = |spec: &str, from: &str| resolve_import_path(spec, from, Language::Nix, &ctx);
        assert_eq!(
            resolve("./foo.nix", "a/default.nix").as_deref(),
            Some("a/foo.nix")
        );
        assert_eq!(
            resolve("../foo.nix", "a/default.nix").as_deref(),
            Some("foo.nix")
        );
        assert_eq!(
            resolve("./lib/util", "default.nix").as_deref(),
            Some("lib/util/default.nix")
        );
        assert_eq!(resolve("./missing.nix", "default.nix"), None);
    }

    /// W7-24b: only a static relative path is a Nix path import (upstream
    /// `isNixPathImportRef`): never a channel, an attribute, a variable, an
    /// interpolation or another language's import.
    #[test]
    fn w724b_nix_path_import_refs_are_static_relative_paths() {
        let r = |name: &str, kind: EdgeKind, language: Language| {
            reference(name, kind, "a.nix", language)
        };
        assert!(is_nix_path_import_ref(&r(
            "./x.nix",
            EdgeKind::Imports,
            Language::Nix
        )));
        assert!(is_nix_path_import_ref(&r(
            "../lib",
            EdgeKind::Imports,
            Language::Nix
        )));
        for name in [
            "<nixpkgs>",
            "sources.nixpkgs",
            "selectedPath",
            "./x${y}.nix",
            "./a b.nix",
            "/abs.nix",
        ] {
            assert!(
                !is_nix_path_import_ref(&r(name, EdgeKind::Imports, Language::Nix)),
                "{name}"
            );
        }
        assert!(!is_nix_path_import_ref(&r(
            "./x.nix",
            EdgeKind::Calls,
            Language::Nix
        )));
        assert!(!is_nix_path_import_ref(&r(
            "./x.nix",
            EdgeKind::Imports,
            Language::Python
        )));
    }

    /// Every ordering of `items`, by Heap's algorithm.
    fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
        fn heap<T: Clone>(k: usize, items: &mut Vec<T>, out: &mut Vec<Vec<T>>) {
            if k <= 1 {
                out.push(items.clone());
                return;
            }
            heap(k - 1, items, out);
            for i in 0..k - 1 {
                if k.is_multiple_of(2) {
                    items.swap(i, k - 1);
                } else {
                    items.swap(0, k - 1);
                }
                heap(k - 1, items, out);
            }
        }
        let mut items = items.to_vec();
        let mut out = Vec::new();
        heap(items.len(), &mut items, &mut out);
        out
    }

    /// A module whose default names `useToken` and whose nodes of the name
    /// are, as extraction makes them, a TypeScript namespace member (named
    /// `useToken`, as a top-level declaration is: extraction makes no node
    /// for the namespace), an object's method, a nested function, its own
    /// top-level function and an interface.
    const TOP_LEVEL_DEFAULT_MODULE: &str = "namespace api { export function useToken() { return 0; } }\nexport const api2 = { useToken: function () { return 0; } };\nexport function outer() {\n  function useToken() { return 0; }\n  return useToken();\n}\nfunction useToken() {\n  return 1;\n}\ninterface useToken { x: number }\n";

    /// The binding a module names as its default (`export default useToken`,
    /// `export { useToken as default }`), reached through an export clause
    /// that hands it on, is its own top-level declaration of the name,
    /// whatever order the file's nodes come in: never the member of a
    /// TypeScript namespace, an object's method or a nested function, which
    /// come first in the file, nor an interface of the name. The nodes are
    /// what extraction makes of the module; the candidates of the name are
    /// tried in every order, before and after the rest.
    #[test]
    fn stated_default_binding_is_the_top_level_declaration_whatever_the_node_order() {
        const FILE: &str = "src/theme/useToken.ts";
        for (form, tail, re_exports) in [
            ("statement", "export default useToken;\n", Vec::new()),
            (
                "clause",
                "export { useToken as default };\n",
                vec![ReExport::LocalAlias {
                    exported_name: "default".to_string(),
                    original_name: "useToken".to_string(),
                }],
            ),
        ] {
            let source = format!("{TOP_LEVEL_DEFAULT_MODULE}{tail}");
            let extracted =
                codegraph_extract::extract_source(FILE, &source, Some(Language::TypeScript)).nodes;
            let (named, rest): (Vec<Node>, Vec<Node>) =
                extracted.into_iter().partition(|n| n.name == "useToken");
            let own = named
                .iter()
                .find(|n| n.kind == NodeKind::Function && n.start_line == 7)
                .map(|n| n.id.clone());
            assert!(
                own.is_some(),
                "{form}: extraction keeps the top-level function: {named:#?}"
            );
            assert!(
                named
                    .iter()
                    .any(|n| n.start_line == 1 && n.qualified_name == "useToken"),
                "{form}: the namespace member is bare-named: {named:#?}"
            );
            assert!(
                !rest.iter().any(|n| n.kind == NodeKind::Namespace),
                "{form}: extraction makes no node for the namespace: {rest:#?}"
            );
            let mut answers = BTreeSet::new();
            for order in permutations(&named) {
                for first in [true, false] {
                    let nodes = if first {
                        order.iter().chain(&rest).cloned().collect()
                    } else {
                        rest.iter().chain(&order).cloned().collect()
                    };
                    let ctx = TestContext {
                        project_root: "/proj".to_string(),
                        existing_files: std::iter::once(FILE.to_string()).collect(),
                        file_contents: std::iter::once((FILE.to_string(), source.clone()))
                            .collect(),
                        re_exports: std::iter::once((FILE.to_string(), re_exports.clone()))
                            .collect(),
                        nodes,
                        ..Default::default()
                    };
                    let want = Want {
                        is_default: true,
                        is_namespace: false,
                        exported_name: "default".to_string(),
                        member_name: None,
                        stated_default: true,
                    };
                    let found = find_exported_symbol(
                        FILE,
                        &want,
                        Language::TypeScript,
                        &ctx,
                        &mut BTreeSet::new(),
                        0,
                    );
                    answers.insert(found.map(|n| n.id));
                }
            }
            assert_eq!(
                answers,
                BTreeSet::from([own]),
                "{form}: the top-level declaration, for every order"
            );
        }
    }

    /// A default an export clause hands on (`import d from './m'; export {
    /// d as given }`) is never read through the module's `export *`: ES
    /// modules forward every name but `default`, so a module that states no
    /// default of its own answers nothing, though the module it forwards
    /// states one.
    #[test]
    fn a_default_handed_on_by_clause_is_never_read_through_export_star() {
        let other = node(
            "function:other",
            "other",
            NodeKind::Function,
            "src/other.ts",
            Language::TypeScript,
        );
        let ctx = TestContext {
            project_root: "/proj".to_string(),
            existing_files: ["src/m.ts", "src/other.ts"]
                .map(String::from)
                .into_iter()
                .collect(),
            file_contents: [
                ("src/m.ts", "export * from './other';\n"),
                (
                    "src/other.ts",
                    "function other() { return 3; }\nexport default other;\n",
                ),
            ]
            .map(|(path, text)| (path.to_string(), text.to_string()))
            .into_iter()
            .collect(),
            re_exports: [(
                "src/m.ts".to_string(),
                vec![ReExport::Wildcard {
                    source: "./other".to_string(),
                }],
            )]
            .into_iter()
            .collect(),
            nodes: vec![other],
            ..Default::default()
        };
        let want = Want {
            is_default: true,
            is_namespace: false,
            exported_name: "default".to_string(),
            member_name: None,
            stated_default: true,
        };
        let found = find_exported_symbol(
            "src/m.ts",
            &want,
            Language::TypeScript,
            &ctx,
            &mut BTreeSet::new(),
            0,
        );
        assert_eq!(found.map(|n| n.id), None);
    }

    /// [`is_module_binding`] reads a node by where it starts alone: of 400
    /// nodes, 40 of the name, the binding is the one that starts where the
    /// declaration that binds the name starts, and none when two bind it
    /// (no place in the file decides between them), when none binds or when
    /// the file is not read. Two nodes at two starts of one declaration (a
    /// constant's keyword and its value) are one binding, the first.
    #[test]
    fn a_module_binding_is_the_node_that_starts_where_a_binding_declaration_starts() {
        let nodes: Vec<Arc<Node>> = (0..400)
            .map(|i| {
                let name = if i % 10 == 0 { "useToken" } else { "other" };
                let mut n = node(
                    &format!("function:{i}"),
                    name,
                    NodeKind::Function,
                    "src/m.ts",
                    Language::TypeScript,
                );
                (n.start_line, n.start_column, n.end_line, n.end_column) = (i + 1, 0, i + 1, 20);
                Arc::new(n)
            })
            .collect();
        let declared = |binds: [bool; 2]| {
            [1, 11]
                .into_iter()
                .zip(binds)
                .map(|(line, binds)| crate::js_call_scope::ModuleDeclaration {
                    binds,
                    starts: vec![(line, 0), (line, 9)],
                })
                .collect::<Vec<_>>()
        };
        for (binds, answer) in [
            ([true, true], None),
            ([true, false], Some("function:0")),
            ([false, true], Some("function:10")),
            ([false, false], None),
        ] {
            assert_eq!(
                stated_default_binding(&nodes, "useToken", Some(&declared(binds)))
                    .map(|n| n.id.as_str()),
                answer,
                "{binds:?}"
            );
        }
        // A file the readers don't read tells no declaration that binds.
        assert_eq!(stated_default_binding(&nodes, "useToken", None), None);
        let mut value = node(
            "function:value",
            "useToken",
            NodeKind::Function,
            "src/m.ts",
            Language::TypeScript,
        );
        (value.start_line, value.start_column) = (1, 9);
        let both: Vec<Arc<Node>> = vec![Arc::new(value), Arc::clone(&nodes[0])];
        assert_eq!(
            stated_default_binding(&both, "useToken", Some(&declared([true, false])))
                .map(|n| n.id.as_str()),
            Some("function:0")
        );
    }

    /// Two module bindings of a default's name that start at one place, a
    /// function and the component the React resolver mints over it, are
    /// one answer whichever comes first among the file's nodes: the node id
    /// decides.
    #[test]
    fn a_default_named_by_two_nodes_of_one_start_is_one_answer_in_either_order() {
        let spanning = |id: &str, kind: NodeKind| {
            let mut n = node(id, "useToken", kind, "src/m.tsx", Language::Tsx);
            (n.start_line, n.start_column, n.end_line, n.end_column) = (7, 0, 9, 1);
            Arc::new(n)
        };
        let function = spanning("function:own", NodeKind::Function);
        let component = spanning("component:own", NodeKind::Component);
        let declared = [crate::js_call_scope::ModuleDeclaration {
            binds: true,
            starts: vec![(7, 0)],
        }];
        let answers: BTreeSet<Option<String>> = [
            vec![Arc::clone(&function), Arc::clone(&component)],
            vec![component, function],
        ]
        .iter()
        .map(|nodes| {
            stated_default_binding(nodes, "useToken", Some(&declared)).map(|n| n.id.clone())
        })
        .collect();
        assert_eq!(answers, BTreeSet::from([Some("component:own".to_string())]));
    }

    /// A default an export clause hands on, named by statement or by
    /// clause, is no declaration that binds the name only inside a function
    /// or a block, nor a function expression's own name: the walk answers
    /// nothing for those, and the module-scope declaration where one
    /// follows them (a `var` in a block binds the name for the module). The
    /// nodes are what extraction makes of each module.
    #[test]
    fn a_default_bound_only_inside_a_function_or_a_block_states_nothing() {
        const FILE: &str = "src/theme/useToken.ts";
        let modules = [
            (
                "(function () {\n  function useToken() { return 0; }\n})();\n",
                None,
            ),
            (
                "describe('x', () => {\n  function useToken() { return 0; }\n});\n",
                None,
            ),
            (
                "if (ready) {\n  function useToken() { return 0; }\n}\n",
                None,
            ),
            (
                "export const x = function useToken() { return 0; };\n",
                None,
            ),
            ("{\n  const useToken = () => 0;\n}\n", None),
            (
                "(function () {\n  function useToken() { return 0; }\n})();\nfunction useToken() { return 1; }\n",
                Some(4),
            ),
            ("if (ready) {\n  var useToken = () => 0;\n}\n", Some(2)),
        ];
        for (module, line) in modules {
            for (tail, re_exports) in [
                ("export default useToken;\n", Vec::new()),
                (
                    "export { useToken as default };\n",
                    vec![ReExport::LocalAlias {
                        exported_name: "default".to_string(),
                        original_name: "useToken".to_string(),
                    }],
                ),
            ] {
                let source = format!("{module}{tail}");
                let nodes =
                    codegraph_extract::extract_source(FILE, &source, Some(Language::TypeScript))
                        .nodes;
                let ctx = TestContext {
                    project_root: "/proj".to_string(),
                    existing_files: std::iter::once(FILE.to_string()).collect(),
                    file_contents: std::iter::once((FILE.to_string(), source.clone())).collect(),
                    re_exports: std::iter::once((FILE.to_string(), re_exports)).collect(),
                    nodes,
                    ..Default::default()
                };
                let want = Want {
                    is_default: true,
                    is_namespace: false,
                    exported_name: "default".to_string(),
                    member_name: None,
                    stated_default: true,
                };
                let found = find_exported_symbol(
                    FILE,
                    &want,
                    Language::TypeScript,
                    &ctx,
                    &mut BTreeSet::new(),
                    0,
                );
                assert_eq!(found.map(|n| n.start_line), line, "{source}");
            }
        }
    }

    /// A function or `var` declared in another function that extraction
    /// names by it (`App::useToken`, `outer::useToken`, `f::useToken`) is no
    /// binding of the module, wherever the module's braces place it for the
    /// declaration reader (an apostrophe in a component's JSX text or a
    /// division read as a regular expression hides a brace from it): a
    /// default handed on, named by statement or by clause, states nothing,
    /// or the module-scope declaration that follows where the braces the
    /// reader reads balance; where they don't, nothing either. The nodes are
    /// what extraction makes of each module.
    #[test]
    fn a_default_nested_in_a_named_function_states_nothing() {
        let jsx = "export function App(props: any) {\n  const el = <p>Don't go <a onClick={() => {\n    props.go();\n  }}>here</a></p>;\n  function useToken() { return 1; }\n  return el;\n}\n";
        let modules = [
            ("src/theme/useToken.tsx", Language::Tsx, jsx.to_string(), None),
            (
                "src/theme/useToken.tsx",
                Language::Tsx,
                format!("{jsx}export function useToken() {{ return 0; }}\n"),
                None,
            ),
            (
                "src/theme/useToken.ts",
                Language::TypeScript,
                "export function outer(lo: number, hi: number, x: number) {\n  const mid = (lo + hi) / 2; if (mid > 0) { return x / 2 }\n  function useToken() { return 0 }\n  return useToken()\n}\n".to_string(),
                None,
            ),
            (
                "src/theme/useToken.ts",
                Language::TypeScript,
                "function f(): { a: number } {\n  var useToken = () => 1;\n  return { a: useToken() };\n}\nfunction useToken() { return 0; }\n".to_string(),
                Some(5),
            ),
        ];
        for (file, language, module, line) in modules {
            for (tail, re_exports) in [
                ("export default useToken;\n", Vec::new()),
                (
                    "export { useToken as default };\n",
                    vec![ReExport::LocalAlias {
                        exported_name: "default".to_string(),
                        original_name: "useToken".to_string(),
                    }],
                ),
            ] {
                let source = format!("{module}{tail}");
                let nodes = codegraph_extract::extract_source(file, &source, Some(language)).nodes;
                let ctx = TestContext {
                    project_root: "/proj".to_string(),
                    existing_files: std::iter::once(file.to_string()).collect(),
                    file_contents: std::iter::once((file.to_string(), source.clone())).collect(),
                    re_exports: std::iter::once((file.to_string(), re_exports)).collect(),
                    nodes,
                    ..Default::default()
                };
                let want = Want {
                    is_default: true,
                    is_namespace: false,
                    exported_name: "default".to_string(),
                    member_name: None,
                    stated_default: true,
                };
                let found =
                    find_exported_symbol(file, &want, language, &ctx, &mut BTreeSet::new(), 0);
                assert_eq!(found.map(|n| n.start_line), line, "{source}");
            }
        }
    }

    /// A member of a namespace named by any identifier (`工具`, `café`, a
    /// dotted `a.工具`, an escape) is no binding of the module: a default an
    /// export clause hands on, named by statement, states nothing.
    #[test]
    fn a_default_inside_a_namespace_of_any_name_states_nothing() {
        const FILE: &str = "src/theme/useToken.ts";
        for name in ["工具", "café", "a.工具", "\\u0061pi"] {
            let source = format!(
                "namespace {name} {{\n  export function useToken() {{ return 0; }}\n}}\nexport default useToken;\n"
            );
            let nodes =
                codegraph_extract::extract_source(FILE, &source, Some(Language::TypeScript)).nodes;
            assert!(
                nodes
                    .iter()
                    .any(|n| n.name == "useToken" && n.qualified_name == "useToken"),
                "{name}: the member is bare-named: {nodes:#?}"
            );
            let ctx = TestContext {
                project_root: "/proj".to_string(),
                existing_files: std::iter::once(FILE.to_string()).collect(),
                file_contents: std::iter::once((FILE.to_string(), source.clone())).collect(),
                nodes,
                ..Default::default()
            };
            let want = Want {
                is_default: true,
                is_namespace: false,
                exported_name: "default".to_string(),
                member_name: None,
                stated_default: true,
            };
            let found = find_exported_symbol(
                FILE,
                &want,
                Language::TypeScript,
                &ctx,
                &mut BTreeSet::new(),
                0,
            );
            assert_eq!(found.map(|n| n.id), None, "{name}");
        }
    }
}
