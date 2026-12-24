//! Project-level import-path alias loading.
//!
//! Ports `upstream resolution/path-aliases.ts`. Reads
//! `compilerOptions.paths` from `tsconfig.json` / `jsconfig.json` at the project
//! root and converts the patterns into a form the import resolver can consult
//! (`path-aliases.ts:1-24`). Reads `tsconfig.json`, then `jsconfig.json`, then
//! `tsconfig.base.json`; follows bounded `extends` chains; honors config-relative
//! `baseUrl` + `paths`; and supports the single `*` wildcard. Vite/webpack
//! configs remain out of scope.

use crate::pathutil;
use codegraph_core::project_path::is_stored_form;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

thread_local! {
    /// While [`alias_config_inputs`] runs, every path the loader probes or
    /// reads, in order.
    static PROBES: RefCell<Option<Vec<PathBuf>>> = const { RefCell::new(None) };
}

fn note_probe(path: &Path) {
    PROBES.with(|probes| {
        if let Some(list) = probes.borrow_mut().as_mut() {
            list.push(path.to_path_buf());
        }
    });
}

/// Every path [`load_project_aliases`] probes or reads for `project_root`,
/// once each, in the order it first does: the three root configs and each
/// `extends` candidate, a missing one included, wherever the loader looks
/// (an absolute or `../` target, a `node_modules` above the project). What a
/// sync compares to know when the aliases may have moved (W5-06).
pub fn alias_config_inputs(project_root: &str) -> Vec<PathBuf> {
    PROBES.with(|probes| *probes.borrow_mut() = Some(Vec::new()));
    let _ = load_project_aliases(project_root);
    let probed = PROBES
        .with(|probes| probes.borrow_mut().take())
        .unwrap_or_default();
    let mut seen = HashSet::new();
    probed
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// The directories the nearest-config lookup visits for `from_file`, a
/// project path, nearest first (upstream #2165 `getNearestAliases`): the
/// file's directory and each one above it, the project root excluded. Empty
/// for a file at the root, for a path not in the form the index stores
/// paths in ([`is_stored_form`]), and for a path that is absolute, has a
/// drive prefix or a `..` segment, or holds a `\` a host may read as a
/// separator, which could leave the project.
pub fn nearest_alias_walk(from_file: &str) -> Vec<&str> {
    let leaves = !is_stored_form(from_file)
        || from_file.starts_with('/')
        || from_file.as_bytes().get(1) == Some(&b':')
        || from_file.contains('\\')
        || from_file.split('/').any(|segment| segment == "..");
    let mut dirs = Vec::new();
    if leaves {
        return dirs;
    }
    let mut dir = from_file.rsplit_once('/').map_or("", |(dir, _)| dir);
    while !dir.is_empty() && dir != "." {
        dirs.push(dir);
        dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
    }
    dirs
}

/// The aliases `dir`, a directory below the project root, gives the files in
/// and under it (upstream #2165): read the way the root's are, when the
/// directory has a `tsconfig.json` or `jsconfig.json` and its configs
/// declare `paths` or a `baseUrl` (a nested Vite app's `"baseUrl": "src"`,
/// upstream #2649). A directory with only a `tsconfig.base.json` has none.
pub fn load_directory_aliases(dir: &Path) -> Option<AliasMap> {
    if !["tsconfig.json", "jsconfig.json"]
        .iter()
        .any(|name| is_file(&dir.join(name)))
    {
        return None;
    }
    load_project_aliases(&dir.to_string_lossy())
}

/// Every path the nearest-config lookup probes or reads for the files
/// `files` (project paths) of the project at `project_root`, once each, in
/// the order it first does: in each directory a file's walk visits
/// ([`nearest_alias_walk`]), the configs it looks for, a missing one
/// included, and what [`load_project_aliases`] reads there when the
/// directory has one. A directory above the one a file's lookup stops at is
/// listed too. What a sync compares to know when an app's aliases may have
/// moved (W5-06).
pub fn nearest_alias_inputs(project_root: &str, files: &[String]) -> Vec<PathBuf> {
    let dirs: BTreeSet<&str> = files
        .iter()
        .flat_map(|file| nearest_alias_walk(file))
        .collect();
    PROBES.with(|probes| *probes.borrow_mut() = Some(Vec::new()));
    for dir in dirs {
        let _ = load_directory_aliases(&Path::new(project_root).join(dir));
    }
    let probed = PROBES
        .with(|probes| probes.borrow_mut().take())
        .unwrap_or_default();
    let mut seen = HashSet::new();
    probed
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// A single alias pattern from `compilerOptions.paths`
/// (`AliasPattern`, `path-aliases.ts:31-45`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasPattern {
    /// The literal prefix before `*` (or the whole pattern when no `*`).
    pub prefix: String,
    /// The literal suffix after `*` (almost always empty).
    pub suffix: String,
    /// Whether the pattern contains a `*` wildcard.
    pub has_wildcard: bool,
    /// Replacement templates (tsconfig priority order), relative to `base_url`.
    pub replacements: Vec<String>,
}

/// The resolved alias map for a project (`AliasMap`, `path-aliases.ts:47-55`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasMap {
    /// Absolute path the `paths` patterns are rooted at.
    pub base_url: String,
    /// Whether the config (or one it extends) sets `compilerOptions.baseUrl`
    /// (upstream `declaresBaseUrl`, #2649). A non-relative specifier is then
    /// also read from [`Self::base_url`], after `paths`, the way tsc reads
    /// it; `paths` alone anchors only its own targets (TypeScript 4.1+).
    pub declares_base_url: bool,
    /// Patterns ordered by specificity (longer prefix first, literal before
    /// wildcard). Empty for a config that sets only `baseUrl`.
    pub patterns: Vec<AliasPattern>,
}

#[derive(Debug, Clone, Default)]
struct EffectiveOptions {
    /// Already resolved against the config file that declared it.
    base_url: Option<String>,
    /// `paths` replaces its inherited value wholesale, matching TypeScript;
    /// its patterns in the order the config declares them ([`DeclaredPaths`]).
    paths: Option<DeclaredPaths>,
    /// Directory of the config that declared `paths`; used when no `baseUrl`
    /// exists anywhere in the effective chain.
    paths_dir: Option<String>,
}

/// Real-world chains are normally one to three files deep. Keep malformed or
/// adversarial projects bounded and deterministic.
const MAX_EXTENDS_DEPTH: usize = 32;

/// Strip JSONC comments + trailing commas (`stripJsonc`, `path-aliases.ts:65-104`).
///
/// Walks the source as a tiny state machine tracking string context so that a
/// `//` inside a string value (e.g. a URL) is never truncated.
pub(crate) fn strip_jsonc(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_string = false;
    while i < n {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if ch == '\\' && i + 1 < n {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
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
            continue;
        }
        out.push(ch);
        i += 1;
    }
    // Trailing commas before `}` or `]` (path-aliases.ts:102-103).
    strip_trailing_commas(&out)
}

/// Remove a comma that directly precedes `}` / `]` (ignoring whitespace).
fn strip_trailing_commas(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < n {
        if chars[i] == ',' {
            let mut j = i + 1;
            while j < n && chars[j].is_whitespace() {
                j += 1;
            }
            if j < n && (chars[j] == '}' || chars[j] == ']') {
                // Drop the comma but keep the whitespace run.
                i += 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn path_to_posix(path: &Path) -> String {
    string_path_to_posix(&path.to_string_lossy())
}

fn string_path_to_posix(path: &str) -> String {
    pathutil::normalize(&path.replace('\\', "/"))
}

fn resolve_config_path(from_dir: &Path, spec: &str) -> PathBuf {
    let path = Path::new(spec);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        from_dir.join(path)
    }
}

fn append_json_extension(path: &Path) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(".json");
    PathBuf::from(raw)
}

fn is_file(path: &Path) -> bool {
    note_probe(path);
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// Locate a TypeScript `extends` target. Relative and absolute values are
/// resolved from the referencing config; package specifiers are searched under
/// `node_modules` while walking toward the filesystem root. Every form accepts
/// an explicit file, an implied `.json`, or a directory `tsconfig.json`.
fn resolve_extends_target(spec: &str, from_dir: &Path) -> Option<PathBuf> {
    let candidates_for = |base: PathBuf| {
        [
            base.clone(),
            append_json_extension(&base),
            base.join("tsconfig.json"),
        ]
    };

    if spec.starts_with("./") || spec.starts_with("../") || Path::new(spec).is_absolute() {
        return candidates_for(resolve_config_path(from_dir, spec))
            .into_iter()
            .find(|candidate| is_file(candidate));
    }

    for dir in from_dir.ancestors() {
        let base = dir.join("node_modules").join(spec);
        if let Some(candidate) = candidates_for(base)
            .into_iter()
            .find(|candidate| is_file(candidate))
        {
            return Some(candidate);
        }
    }
    None
}

fn read_tsconfig_like(path: &Path) -> Option<ParsedConfig> {
    note_probe(path);
    let text = codegraph_core::source_file::read_regular_to_string(
        path,
        codegraph_core::source_file::CONFIG_READ_LIMIT,
    )
    .ok()?;
    parse_config(&text)
}

/// A config's text as the loaders parse it: comments and trailing commas
/// stripped ([`strip_jsonc`]), then JSON whose top level is an object;
/// `None` for any other text, which they read as no config.
fn parse_tsconfig_like(text: &str) -> Option<Value> {
    parse_config(text).map(|config| config.raw)
}

/// One config as [`load_effective_options`] reads it: the parsed JSON, and
/// its `compilerOptions.paths` in declaration order.
struct ParsedConfig {
    raw: Value,
    paths: Option<DeclaredPaths>,
}

fn parse_config(text: &str) -> Option<ParsedConfig> {
    let cleaned = strip_jsonc(text);
    let raw = serde_json::from_str::<Value>(&cleaned).ok()?;
    if !raw.is_object() {
        return None;
    }
    let paths = declared_paths(&cleaned);
    Some(ParsedConfig { raw, paths })
}

/// A config's `compilerOptions.paths` entries in the order tsc tries
/// patterns of equal specificity (G30): the order JavaScript reads the
/// object's keys in, the canonical array indices (`"0"`, `"1"`) first in
/// ascending order, then every other key where it first appears, holding
/// the value of its last appearance. The workspace's `serde_json` keeps an
/// object's keys sorted by name (its `preserve_order` feature is off), so
/// this one field is read by its own visitor rather than through [`Value`].
type DeclaredPaths = Vec<(String, Value)>;

fn declared_paths(cleaned: &str) -> Option<DeclaredPaths> {
    use serde::Deserialize as _;
    let mut deserializer = serde_json::Deserializer::from_str(cleaned);
    ordered_paths::TopLevel::deserialize(&mut deserializer)
        .ok()
        .and_then(|top| top.0)
}

/// The visitors [`declared_paths`] reads a config with: the top-level
/// object's last `compilerOptions`, that object's last `paths`, and that
/// object's entries, each other value skipped unread. A `compilerOptions`
/// or `paths` that is no object reads as none, as [`ConfigFields`] reads it.
mod ordered_paths {
    use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, Visitor};
    use serde_json::Value;
    use std::fmt;

    use super::DeclaredPaths;

    pub(super) struct TopLevel(pub(super) Option<DeclaredPaths>);
    struct Options(Option<DeclaredPaths>);
    struct Entries(Option<DeclaredPaths>);

    /// The visit methods of a visitor that reads every value but an object
    /// as `$none`, consuming it unread.
    macro_rules! skip_non_maps {
        ($none:expr) => {
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok($none)
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok($none)
            }
        };
    }

    impl<'de> Deserialize<'de> for TopLevel {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = TopLevel;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a config object")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TopLevel, A::Error> {
                    let mut paths = None;
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "compilerOptions" {
                            paths = map.next_value::<Options>()?.0;
                        } else {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(TopLevel(paths))
                }
            }
            deserializer.deserialize_map(V)
        }
    }

    impl<'de> Deserialize<'de> for Options {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Options;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("compiler options")
                }
                skip_non_maps!(Options(None));
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Options, A::Error> {
                    let mut paths = None;
                    while let Some(key) = map.next_key::<String>()? {
                        if key == "paths" {
                            paths = map.next_value::<Entries>()?.0;
                        } else {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                    Ok(Options(paths))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    impl<'de> Deserialize<'de> for Entries {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Entries;
                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("paths")
                }
                skip_non_maps!(Entries(None));
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Entries, A::Error> {
                    let mut entries: DeclaredPaths = Vec::new();
                    let mut at = std::collections::HashMap::new();
                    while let Some(key) = map.next_key::<String>()? {
                        let value = map.next_value::<Value>()?;
                        match at.get(&key) {
                            Some(&index) => entries[index] = (key, value),
                            None => {
                                at.insert(key.clone(), entries.len());
                                entries.push((key, value));
                            }
                        }
                    }
                    // JavaScript lists an object's array-index keys first,
                    // ascending; the sort is stable for the rest.
                    entries.sort_by_key(|(key, _)| array_index(key).map_or((1, 0), |i| (0, i)));
                    Ok(Entries(Some(entries)))
                }
            }
            deserializer.deserialize_any(V)
        }
    }

    /// `key` as an ECMAScript array index: a canonical decimal below
    /// 2^32 - 1.
    fn array_index(key: &str) -> Option<u64> {
        if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
            return None;
        }
        if !key.bytes().all(|b| b.is_ascii_digit()) || key.len() > 10 {
            return None;
        }
        key.parse::<u64>().ok().filter(|&i| i < u64::from(u32::MAX))
    }
}

/// What [`load_effective_options`] reads of one parsed config, and nothing
/// else: the `extends` parents (a string, or the strings of an array),
/// `compilerOptions.baseUrl` when it is a string, and
/// `compilerOptions.paths` when it is an object, in declaration order.
struct ConfigFields<'a> {
    parents: Vec<&'a str>,
    base_url: Option<&'a str>,
    paths: Option<&'a DeclaredPaths>,
}

impl<'a> ConfigFields<'a> {
    fn of(config: &'a ParsedConfig) -> Self {
        let raw = &config.raw;
        let parents = match raw.get("extends") {
            Some(Value::String(parent)) => vec![parent.as_str()],
            Some(Value::Array(parents)) => parents.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        let compiler_options = raw.get("compilerOptions").and_then(Value::as_object);
        Self {
            parents,
            base_url: compiler_options
                .and_then(|options| options.get("baseUrl"))
                .and_then(Value::as_str),
            paths: config.paths.as_ref(),
        }
    }
}

/// What the alias loaders read of a config whose text is `text`, parsed as
/// they parse it ([`parse_tsconfig_like`]): its `extends` parents, its
/// `compilerOptions.baseUrl` and its `compilerOptions.paths` in declaration
/// order, as one JSON array. `None` when they read no config from the text.
/// A sync compares it to tell an edit that may move the aliases from one
/// that moves nothing they read, such as a `strict` flag or a comment
/// (upstream #2977); reordering two `paths` patterns moves them (G30).
pub fn alias_config_fields(text: &str) -> Option<String> {
    let config = parse_config(text)?;
    let fields = ConfigFields::of(&config);
    serde_json::to_string(&(fields.parents, fields.base_url, fields.paths)).ok()
}

/// Fold one config's parents first, then apply the nearest config. A cycle or
/// overlong chain stops that parent branch while preserving options already
/// reached through the rest of the chain.
fn load_effective_options(
    file_path: &Path,
    stack: &mut HashSet<String>,
    depth: usize,
) -> Option<EffectiveOptions> {
    let key = path_to_posix(file_path);
    if depth > MAX_EXTENDS_DEPTH || stack.contains(&key) {
        return None;
    }
    let config = read_tsconfig_like(file_path)?;
    let fields = ConfigFields::of(&config);
    stack.insert(key.clone());

    let dir = file_path.parent().unwrap_or_else(|| Path::new(""));
    let mut effective = EffectiveOptions::default();
    for parent in fields.parents {
        let Some(target) = resolve_extends_target(parent, dir) else {
            continue;
        };
        let Some(inherited) = load_effective_options(&target, stack, depth + 1) else {
            continue;
        };
        if inherited.base_url.is_some() {
            effective.base_url = inherited.base_url;
        }
        if inherited.paths.is_some() {
            effective.paths = inherited.paths;
            effective.paths_dir = inherited.paths_dir;
        }
    }
    stack.remove(&key);

    if let Some(base_url) = fields.base_url {
        effective.base_url = Some(path_to_posix(&resolve_config_path(dir, base_url)));
    }
    if let Some(paths) = fields.paths {
        effective.paths = Some(paths.clone());
        effective.paths_dir = Some(path_to_posix(dir));
    }

    Some(effective)
}

/// Split a pattern around its `*` wildcard (`splitWildcard`, `path-aliases.ts:124-136`).
fn split_wildcard(pattern: &str) -> (String, String, bool) {
    match pattern.find('*') {
        None => (pattern.to_string(), String::new(), false),
        Some(star) => (
            pattern[..star].to_string(),
            pattern[star + 1..].to_string(),
            true,
        ),
    }
}

/// Load aliases for `project_root` (`loadProjectAliases`, `path-aliases.ts:145-200`).
///
/// Returns `None` when no candidate config or inherited parent has usable
/// `paths` or a `baseUrl`. A `baseUrl` with no `paths` still loads (upstream
/// #2649): it alone makes `layout/MainLayout` name `src/layout/MainLayout`
/// (CRA and Vite admin templates). A nearer config replaces inherited
/// `paths`; `baseUrl` is resolved relative to the file that declared it.
pub fn load_project_aliases(project_root: &str) -> Option<AliasMap> {
    let candidates = ["tsconfig.json", "jsconfig.json", "tsconfig.base.json"];
    let mut effective: Option<EffectiveOptions> = None;
    for name in candidates {
        let p = Path::new(project_root).join(name);
        if !is_file(&p) {
            continue;
        }
        let Some(options) = load_effective_options(&p, &mut HashSet::new(), 0) else {
            continue;
        };
        if effective.is_none() {
            effective = Some(options.clone());
        }
        if options.paths.is_some() {
            effective = Some(options);
            break;
        }
    }
    let effective = effective?;
    let declares_base_url = effective.base_url.is_some();
    let base_url = effective
        .base_url
        .or(effective.paths_dir)
        .unwrap_or_else(|| string_path_to_posix(project_root));

    let mut patterns: Vec<AliasPattern> = Vec::new();
    for (pattern, targets) in effective.paths.iter().flatten() {
        let Some(targets) = targets.as_array() else {
            continue;
        };
        let filtered: Vec<String> = targets
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        if filtered.is_empty() {
            continue;
        }
        let (prefix, suffix, has_wildcard) = split_wildcard(pattern);
        patterns.push(AliasPattern {
            prefix,
            suffix,
            has_wildcard,
            replacements: filtered,
        });
    }
    // A `baseUrl` with no `paths` is still a map: the resolver reads a bare
    // specifier from it, but only one that names a project file and no
    // package the app depends on (`resolve_from_own_config`).
    if patterns.is_empty() && !declares_base_url {
        return None;
    }

    // Specificity sort (path-aliases.ts:187-191): longer prefix first, then
    // literal before wildcard. Use a stable sort to keep equal items in order.
    patterns.sort_by(|a, b| {
        if a.prefix.len() != b.prefix.len() {
            return b.prefix.len().cmp(&a.prefix.len());
        }
        if a.has_wildcard != b.has_wildcard {
            return if a.has_wildcard {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Less
            };
        }
        std::cmp::Ordering::Equal
    });

    Some(AliasMap {
        base_url,
        declares_base_url,
        patterns,
    })
}

/// Resolve an import path through an [`AliasMap`] (`applyAliases`,
/// `path-aliases.ts:211-242`).
///
/// Returns candidate project-relative paths in tsconfig priority order, or an
/// empty vec when no alias matches. Callers still apply the language's extension
/// list to each candidate.
pub fn apply_aliases(import_path: &str, aliases: &AliasMap, project_root: &str) -> Vec<String> {
    let project_root = string_path_to_posix(project_root);
    for pat in &aliases.patterns {
        if !import_path.starts_with(&pat.prefix) {
            continue;
        }
        if !pat.suffix.is_empty() && !import_path.ends_with(&pat.suffix) {
            continue;
        }

        let captured = if pat.has_wildcard {
            // The prefix and the suffix may not share characters: `@x/*/index`
            // starts and ends `@x/index` only by counting its one `/` twice,
            // which leaves nothing for `*`. tsc's `isPatternMatch` wants the
            // import at least as long as the two together, so the pattern
            // does not match and a less specific one may (upstream #2969).
            // Both are byte-wise prefix and suffix of the import, so byte
            // lengths decide overlap as tsc's UTF-16 lengths do.
            if import_path.len() < pat.prefix.len() + pat.suffix.len() {
                continue;
            }
            import_path[pat.prefix.len()..import_path.len() - pat.suffix.len()].to_string()
        } else if import_path != pat.prefix {
            // Literal pattern must match exactly.
            continue;
        } else {
            String::new()
        };

        let mut out: Vec<String> = Vec::new();
        for target in &pat.replacements {
            let filled = if pat.has_wildcard {
                target.replacen('*', &captured, 1)
            } else {
                target.clone()
            };
            let absolute = pathutil::resolve(&aliases.base_url, &filled);
            let rel = pathutil::relative(&project_root, &absolute);
            // Skip rewrites that escape the project root (path-aliases.ts:235-236).
            if rel == ".." || rel.starts_with("../") {
                continue;
            }
            out.push(rel);
        }
        return out;
    }
    Vec::new()
}

/// Where a non-relative specifier can live under `aliases`, in the order tsc
/// tries them (upstream `aliasAndBaseUrlCandidates`, #2649): the targets of
/// the most specific pattern it matches, then the specifier read from
/// `baseUrl` when the config declares one. Project-relative; a candidate
/// that escapes the project is dropped (a folder named like `..generated`
/// stays, upstream #3028).
pub fn alias_and_base_url_candidates(
    import_path: &str,
    aliases: &AliasMap,
    project_root: &str,
) -> Vec<String> {
    let mut out = apply_aliases(import_path, aliases, project_root);
    if aliases.declares_base_url {
        let project_root = string_path_to_posix(project_root);
        let absolute = pathutil::resolve(&aliases.base_url, import_path);
        let rel = pathutil::relative(&project_root, &absolute);
        if !rel.is_empty() && rel != "." && rel != ".." && !rel.starts_with("../") {
            out.push(rel);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let mut p = std::env::temp_dir();
        p.push(format!("cg-aliases-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).expect("mkdir temp");
        p
    }

    fn write_json(path: impl AsRef<Path>, value: Value) {
        let path = path.as_ref();
        std::fs::create_dir_all(path.parent().expect("config parent")).unwrap();
        std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    }

    #[test]
    fn alias_config_inputs_are_every_path_the_loader_probes() {
        let root = temp_dir("inputs");
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": ["./configs/base.json", "@acme/tsconfig"] }),
        );
        // No config holds `paths`: all three root configs are probed, and
        // each `extends` candidate, missing ones included, the package's in
        // every `node_modules` up to the filesystem root.
        let base = root.join("configs/base.json");
        let mut expected = vec![
            root.join("tsconfig.json"),
            base.clone(),
            append_json_extension(&base),
            base.join("tsconfig.json"),
        ];
        for dir in root.ancestors() {
            let package = dir.join("node_modules").join("@acme/tsconfig");
            expected.extend([
                package.clone(),
                append_json_extension(&package),
                package.join("tsconfig.json"),
            ]);
        }
        expected.extend([root.join("jsconfig.json"), root.join("tsconfig.base.json")]);
        assert_eq!(alias_config_inputs(&root.to_string_lossy()), expected);

        // The first config with `paths` ends the search, and its existing
        // `extends` target is read once.
        write_json(
            &base,
            serde_json::json!({ "compilerOptions": { "paths": { "@lib/*": ["src/lib/*"] } } }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./configs/base.json" }),
        );
        assert_eq!(
            alias_config_inputs(&root.to_string_lossy()),
            [root.join("tsconfig.json"), base]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// W7-09a (upstream #2165): the nearest-config walk visits the file's
    /// directory and each one above it, the root excluded, and none for a
    /// path that could leave the project.
    #[test]
    fn the_nearest_config_walk_stops_below_the_root() {
        assert_eq!(
            nearest_alias_walk("apps/web/src/pages/a.tsx"),
            ["apps/web/src/pages", "apps/web/src", "apps/web", "apps"]
        );
        assert_eq!(nearest_alias_walk("src/a.ts"), ["src"]);
        assert!(nearest_alias_walk("a.ts").is_empty());
        assert!(nearest_alias_walk("../outside/a.ts").is_empty());
        assert!(nearest_alias_walk("apps/../a.ts").is_empty());
        assert!(nearest_alias_walk("/abs/a.ts").is_empty());
        // A `\` a host may read as a separator could lead out too (S1f).
        assert!(nearest_alias_walk(r"apps/..\..\outside/a.ts").is_empty());
        assert!(nearest_alias_walk(r"apps\a.ts").is_empty());
    }

    /// A path not in the stored form, as a swapped-in database can hold,
    /// walks no directory: a `\` a host may read as a separator, a `.`, `..`
    /// or empty segment, or a root. A stored path still walks its folders.
    #[test]
    fn the_nearest_config_walk_is_empty_for_a_non_stored_path() {
        let walked: Vec<(&str, Vec<&str>)> = [
            r"\rooted/x.ts",
            r"a\..\..\up/y.ts",
            r"\\srv\share/x.ts",
            "../x.ts",
            "/abs/x.ts",
            "./apps/a.ts",
            "apps/./a.ts",
            "apps//a.ts",
        ]
        .into_iter()
        .map(|file| (file, nearest_alias_walk(file)))
        .filter(|(_, dirs)| !dirs.is_empty())
        .collect();
        assert!(walked.is_empty(), "{walked:?}");
        assert_eq!(nearest_alias_walk("apps/web/a.ts"), ["apps/web", "apps"]);
    }

    /// W7-09a: a directory's aliases need its own `tsconfig.json` or
    /// `jsconfig.json` declaring `paths`; a `tsconfig.base.json` alone, as
    /// upstream reads it, gives none.
    #[test]
    fn a_directory_without_its_own_config_gives_no_aliases() {
        let root = temp_dir("dir-aliases");
        write_json(
            root.join("web/tsconfig.json"),
            serde_json::json!({ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }),
        );
        write_json(
            root.join("base/tsconfig.base.json"),
            serde_json::json!({ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }),
        );
        write_json(
            root.join("plain/tsconfig.json"),
            serde_json::json!({ "compilerOptions": { "strict": true } }),
        );
        write_json(
            root.join("js/jsconfig.json"),
            serde_json::json!({ "compilerOptions": { "paths": { "~/*": ["./*"] } } }),
        );
        let web = load_directory_aliases(&root.join("web")).expect("web aliases");
        assert!(web.base_url.ends_with("/web"));
        assert_eq!(web.patterns[0].prefix, "@/");
        assert!(load_directory_aliases(&root.join("base")).is_none());
        assert!(load_directory_aliases(&root.join("plain")).is_none());
        assert_eq!(
            load_directory_aliases(&root.join("js"))
                .expect("js aliases")
                .patterns[0]
                .prefix,
            "~/"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// W7-09a: the nearest lookup's inputs are what it probes in each
    /// directory a file's walk visits, missing configs included, and what
    /// it reads where a directory has one.
    #[test]
    fn nearest_alias_inputs_are_every_path_the_walk_probes() {
        let root = temp_dir("nearest-inputs");
        write_json(
            root.join("apps/web/tsconfig.json"),
            serde_json::json!({ "extends": "../../tsconfig.base.json" }),
        );
        let files = vec!["apps/web/src/a.ts".to_string(), "lib/b.ts".to_string()];
        let inputs = nearest_alias_inputs(&root.to_string_lossy(), &files);
        let expected = [
            root.join("apps/tsconfig.json"),
            root.join("apps/jsconfig.json"),
            root.join("apps/web/tsconfig.json"),
            root.join("apps/web/../../tsconfig.base.json"),
            append_json_extension(&root.join("apps/web/../../tsconfig.base.json")),
            root.join("apps/web/../../tsconfig.base.json/tsconfig.json"),
            root.join("apps/web/jsconfig.json"),
            root.join("apps/web/tsconfig.base.json"),
            root.join("apps/web/src/tsconfig.json"),
            root.join("apps/web/src/jsconfig.json"),
            root.join("lib/tsconfig.json"),
            root.join("lib/jsconfig.json"),
        ];
        assert_eq!(inputs, expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn strip_jsonc_removes_line_and_block_comments() {
        let src = "{\n  // line\n  \"a\": 1, /* block */ \"b\": 2\n}";
        let out = strip_jsonc(src);
        assert!(!out.contains("line"));
        assert!(!out.contains("block"));
        let parsed: Value = serde_json::from_str(&out).expect("valid json");
        assert_eq!(parsed["a"], 1);
        assert_eq!(parsed["b"], 2);
    }

    #[test]
    fn strip_jsonc_keeps_slashes_inside_strings() {
        let src = "{ \"url\": \"http://x/y\", \"c\": \"a//b\" }";
        let out = strip_jsonc(src);
        assert!(out.contains("http://x/y"));
        assert!(out.contains("a//b"));
    }

    #[test]
    fn strip_jsonc_handles_escaped_quote_in_string() {
        let src = "{ \"a\": \"esc\\\"//still\" }";
        let out = strip_jsonc(src);
        assert!(out.contains("esc\\\"//still"));
    }

    /// The fields a sync compares are what the loaders read: the same for
    /// texts they read alike (layout, comments, trailing commas, options
    /// they never read, an `extends` string and a one-string array, a
    /// `baseUrl` or `paths` of a kind they skip), different for each field
    /// they read, and none for a text they read no config from.
    #[test]
    fn alias_config_fields_are_what_the_loaders_read() {
        let fields = |text: &str| alias_config_fields(text).expect(text);
        let plain = fields(
            r#"{"extends":"./base.json","compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"]}}}"#,
        );
        for alike in [
            "// The app.\r\n{\r\n  \"extends\": \"./base.json\",\r\n  \"compilerOptions\": {\r\n    /* here */ \"baseUrl\": \".\",\r\n    \"paths\": { \"@/*\": [\"src/*\",], },\r\n  },\r\n}\r\n",
            r#"{"extends":["./base.json"],"compilerOptions":{"strict":true,"baseUrl":".","paths":{"@/*":["src/*"]}},"include":["src"]}"#,
            r#"{"extends":["./base.json",7],"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"]}}}"#,
        ] {
            assert_eq!(fields(alike), plain, "{alike}");
        }
        for moved in [
            r#"{"extends":"./other.json","compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"]}}}"#,
            r#"{"extends":"./base.json","compilerOptions":{"baseUrl":"src","paths":{"@/*":["src/*"]}}}"#,
            r#"{"extends":"./base.json","compilerOptions":{"baseUrl":".","paths":{"@/*":["lib/*"]}}}"#,
            r#"{"extends":"./base.json","compilerOptions":{"paths":{"@/*":["src/*"]}}}"#,
            r#"{"compilerOptions":{"baseUrl":".","paths":{"@/*":["src/*"]}}}"#,
        ] {
            assert_ne!(fields(moved), plain, "{moved}");
        }
        assert_eq!(
            fields(r#"{"compilerOptions":{"baseUrl":5,"paths":["src/*"]}}"#),
            fields("{}"),
            "a baseUrl that is no string and paths that are no object are not read"
        );
        for unread in [
            r#"{"compilerOptions":{"baseUrl":"."}"#,
            "\u{feff}{}",
            "[]",
            "\"tsconfig\"",
            "",
        ] {
            assert_eq!(alias_config_fields(unread), None, "{unread:?}");
            assert_eq!(parse_tsconfig_like(unread), None, "{unread:?}");
        }
    }

    #[test]
    fn strip_trailing_commas_before_close() {
        assert_eq!(strip_trailing_commas("[1, 2, ]"), "[1, 2 ]");
        assert_eq!(strip_trailing_commas("{\"a\":1, }"), "{\"a\":1 }");
        assert_eq!(strip_trailing_commas("[1,2]"), "[1,2]");
    }

    #[test]
    fn split_wildcard_with_and_without_star() {
        assert_eq!(
            split_wildcard("@app/*"),
            ("@app/".to_string(), String::new(), true)
        );
        assert_eq!(
            split_wildcard("@lib"),
            ("@lib".to_string(), String::new(), false)
        );
        assert_eq!(
            split_wildcard("a/*.ext"),
            ("a/".to_string(), ".ext".to_string(), true)
        );
    }

    #[test]
    fn load_project_aliases_reads_tsconfig_paths() {
        let root = temp_dir("ts");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "baseUrl": "./src", "paths": { "@app/*": ["app/*"], "@lib": ["lib/index"] } } }"#,
        )
        .unwrap();
        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert!(map.base_url.ends_with("/src"));
        // Longer prefix first (specificity sort): "@app/" (5) before "@lib" (4).
        assert_eq!(map.patterns[0].prefix, "@app/");
        assert!(map.patterns[0].has_wildcard);
        assert_eq!(map.patterns[1].prefix, "@lib");
        assert!(!map.patterns[1].has_wildcard);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_falls_back_to_jsconfig() {
        let root = temp_dir("js");
        std::fs::write(
            root.join("jsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "~/*": ["./*"] } } }"#,
        )
        .unwrap();
        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(map.patterns[0].prefix, "~/");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_follows_relative_multi_hop_extends() {
        let root = temp_dir("extends-relative");
        write_json(
            root.join("tsconfig.root.json"),
            serde_json::json!({
                "compilerOptions": {
                    "baseUrl": ".",
                    "paths": { "@app/*": ["packages/*/src"] }
                }
            }),
        );
        write_json(
            root.join("tsconfig.mid.json"),
            serde_json::json!({ "extends": "./tsconfig.root" }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./tsconfig.mid.json" }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("@app/ui", &map, root.to_str().unwrap()),
            vec!["packages/ui/src"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_accepts_absolute_extends_target() {
        let root = temp_dir("extends-absolute");
        let base = root.join("config/aliases.json");
        write_json(
            &base,
            serde_json::json!({
                "compilerOptions": { "paths": { "~/*": ["src/*"] } }
            }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": base.to_string_lossy() }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("~/thing", &map, root.to_str().unwrap()),
            vec!["config/src/thing"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_resolves_node_modules_package_extends() {
        let root = temp_dir("extends-package");
        write_json(
            root.join("node_modules/@acme/tsconfig/tsconfig.json"),
            serde_json::json!({
                "compilerOptions": { "paths": { "@acme/*": ["../../../src/*"] } }
            }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "@acme/tsconfig" }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("@acme/thing", &map, root.to_str().unwrap()),
            vec!["src/thing"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn inherited_paths_and_baseurl_are_anchored_at_declaring_config() {
        let root = temp_dir("extends-anchor");
        write_json(
            root.join("config/tsconfig.base.json"),
            serde_json::json!({
                "compilerOptions": {
                    "baseUrl": "..",
                    "paths": { "~/*": ["src/*"] }
                }
            }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./config/tsconfig.base.json" }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("~/foo", &map, root.to_str().unwrap()),
            vec!["src/foo"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn child_paths_replace_parent_paths_and_nearest_baseurl_wins() {
        let root = temp_dir("extends-override");
        write_json(
            root.join("tsconfig.base.json"),
            serde_json::json!({
                "compilerOptions": {
                    "baseUrl": "base-dir",
                    "paths": {
                        "@x/*": ["from-base/*"],
                        "@parent/*": ["parent/*"]
                    }
                }
            }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({
                "extends": "./tsconfig.base.json",
                "compilerOptions": {
                    "baseUrl": "own-dir",
                    "paths": { "@x/*": ["from-child/*"] }
                }
            }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("@x/y", &map, root.to_str().unwrap()),
            vec!["own-dir/from-child/y"]
        );
        assert!(apply_aliases("@parent/y", &map, root.to_str().unwrap()).is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cyclic_extends_terminates_and_keeps_reached_options() {
        let root = temp_dir("extends-cycle");
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./a.json" }),
        );
        write_json(
            root.join("a.json"),
            serde_json::json!({
                "extends": "./b.json",
                "compilerOptions": { "paths": { "@cycle/*": ["from-a/*"] } }
            }),
        );
        write_json(
            root.join("b.json"),
            serde_json::json!({ "extends": "./a.json" }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("@cycle/x", &map, root.to_str().unwrap()),
            vec!["from-a/x"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn extends_depth_is_bounded() {
        let root = temp_dir("extends-depth");
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./c0.json" }),
        );
        for index in 0..32 {
            write_json(
                root.join(format!("c{index}.json")),
                serde_json::json!({ "extends": format!("./c{}.json", index + 1) }),
            );
        }
        write_json(
            root.join("c32.json"),
            serde_json::json!({
                "compilerOptions": { "paths": { "@too-deep/*": ["src/*"] } }
            }),
        );

        assert!(load_project_aliases(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn solution_root_falls_back_to_tsconfig_base() {
        let root = temp_dir("base-fallback");
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "files": [], "references": [] }),
        );
        write_json(
            root.join("tsconfig.base.json"),
            serde_json::json!({
                "compilerOptions": {
                    "baseUrl": ".",
                    "paths": { "@scope/*": ["libs/*/src/index.ts"] }
                }
            }),
        );

        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(
            apply_aliases("@scope/lib", &map, root.to_str().unwrap()),
            vec!["libs/lib/src/index.ts"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_none_when_no_config() {
        let root = temp_dir("none");
        assert!(load_project_aliases(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// Rewritten for upstream #2649: a `baseUrl` with no `paths` key loads,
    /// with no patterns; a config with neither loads nothing.
    #[test]
    fn load_project_aliases_reads_a_base_url_with_no_paths_key() {
        let root = temp_dir("nopaths");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "baseUrl": "." } }"#,
        )
        .unwrap();
        let map = load_project_aliases(root.to_str().unwrap()).expect("a baseUrl-only map");
        assert!(map.declares_base_url);
        assert!(map.patterns.is_empty());
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "strict": true } }"#,
        )
        .unwrap();
        assert!(load_project_aliases(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_skips_empty_and_non_array_targets() {
        let root = temp_dir("empty");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "a/*": [], "b": "notarray", "c/*": ["c/*"] } } }"#,
        )
        .unwrap();
        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(map.patterns.len(), 1);
        assert_eq!(map.patterns[0].prefix, "c/");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_project_aliases_default_baseurl_is_root() {
        let root = temp_dir("defbase");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{ "compilerOptions": { "paths": { "@/*": ["src/*"] } } }"#,
        )
        .unwrap();
        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        assert_eq!(map.base_url, path_to_posix(&root));
        std::fs::remove_dir_all(&root).ok();
    }

    fn wildcard_map() -> AliasMap {
        AliasMap {
            base_url: "/proj/src".to_string(),
            declares_base_url: false,
            patterns: vec![
                AliasPattern {
                    prefix: "@app/".to_string(),
                    suffix: String::new(),
                    has_wildcard: true,
                    replacements: vec!["app/*".to_string(), "fallback/*".to_string()],
                },
                AliasPattern {
                    prefix: "@lib".to_string(),
                    suffix: String::new(),
                    has_wildcard: false,
                    replacements: vec!["lib/index".to_string()],
                },
            ],
        }
    }

    #[test]
    fn apply_aliases_wildcard_expands_all_targets() {
        let out = apply_aliases("@app/widgets/x", &wildcard_map(), "/proj");
        assert_eq!(out, vec!["src/app/widgets/x", "src/fallback/widgets/x"]);
    }

    #[test]
    fn apply_aliases_literal_exact_match() {
        let out = apply_aliases("@lib", &wildcard_map(), "/proj");
        assert_eq!(out, vec!["src/lib/index"]);
    }

    #[test]
    fn apply_aliases_literal_no_partial_match() {
        let out = apply_aliases("@libextra", &wildcard_map(), "/proj");
        assert!(out.is_empty());
    }

    #[test]
    fn apply_aliases_no_match_returns_empty() {
        let out = apply_aliases("react", &wildcard_map(), "/proj");
        assert!(out.is_empty());
    }

    #[test]
    fn apply_aliases_skips_rewrites_escaping_root() {
        let map = AliasMap {
            base_url: "/proj/src".to_string(),
            declares_base_url: false,
            patterns: vec![AliasPattern {
                prefix: "@up/".to_string(),
                suffix: String::new(),
                has_wildcard: true,
                replacements: vec!["../../outside/*".to_string()],
            }],
        };
        let out = apply_aliases("@up/x", &map, "/proj");
        assert!(out.is_empty());
    }

    #[test]
    fn apply_aliases_normalizes_windows_project_root_separators() {
        let map = AliasMap {
            base_url: "C:/repo".to_string(),
            declares_base_url: false,
            patterns: vec![AliasPattern {
                prefix: "@app/".to_string(),
                suffix: String::new(),
                has_wildcard: true,
                replacements: vec!["src/*".to_string()],
            }],
        };
        assert_eq!(
            apply_aliases("@app/main", &map, r"C:\repo"),
            vec!["src/main"]
        );
    }

    #[test]
    fn apply_aliases_suffix_must_match() {
        let map = AliasMap {
            base_url: "/proj".to_string(),
            declares_base_url: false,
            patterns: vec![AliasPattern {
                prefix: "a/".to_string(),
                suffix: ".vue".to_string(),
                has_wildcard: true,
                replacements: vec!["comp/*.vue".to_string()],
            }],
        };
        assert!(apply_aliases("a/Button.ts", &map, "/proj").is_empty());
        assert_eq!(
            apply_aliases("a/Button.vue", &map, "/proj"),
            vec!["comp/Button.vue"]
        );
    }

    /// A project whose `tsconfig.json` maps `paths` from `./src`, as
    /// upstream's `path-alias-overlap.test.ts` (77ee3484, #2969) writes it.
    fn overlap_project(tag: &str, paths: Value) -> (PathBuf, AliasMap) {
        let root = temp_dir(tag);
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": "./src", "paths": paths } }),
        );
        let map = load_project_aliases(root.to_str().unwrap()).expect("aliases");
        (root, map)
    }

    /// `@x/*/index` splits into `@x/` and `/index`. `@x/index` starts with
    /// the one and ends with the other only by counting its one `/` twice,
    /// which leaves nothing for `*`: the pattern does not match there.
    #[test]
    fn apply_aliases_skips_a_wildcard_whose_prefix_and_suffix_overlap() {
        let (root, map) = overlap_project(
            "overlap",
            serde_json::json!({ "@x/*/index": ["widgets/*/index"] }),
        );
        let project = root.to_str().unwrap();
        assert!(apply_aliases("@x/index", &map, project).is_empty());
        assert_eq!(
            apply_aliases("@x/button/index", &map, project),
            vec!["src/widgets/button/index"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Skipping an overlapping pattern does not end the search. Both
    /// prefixes are `@x/`, so tsc tries the patterns in the order the config
    /// declares them; this map lists them in that order, the overlapping one
    /// first.
    #[test]
    fn apply_aliases_falls_through_past_an_overlapping_wildcard() {
        let map = AliasMap {
            base_url: "/proj/src".to_string(),
            declares_base_url: false,
            patterns: vec![
                AliasPattern {
                    prefix: "@x/".to_string(),
                    suffix: "/index".to_string(),
                    has_wildcard: true,
                    replacements: vec!["widgets/*/index".to_string()],
                },
                AliasPattern {
                    prefix: "@x/".to_string(),
                    suffix: String::new(),
                    has_wildcard: true,
                    replacements: vec!["lib/*".to_string()],
                },
            ],
        };
        assert_eq!(
            apply_aliases("@x/index", &map, "/proj"),
            vec!["src/lib/index"]
        );
        assert_eq!(
            apply_aliases("@x/button/index", &map, "/proj"),
            vec!["src/widgets/button/index"]
        );
    }

    /// The specificity sort tries the longer prefix `@app/x/` first; where
    /// it overlaps, the less specific `@app/*` answers.
    #[test]
    fn apply_aliases_falls_through_to_a_shorter_prefix_past_an_overlap() {
        let (root, map) = overlap_project(
            "overlap-shorter",
            serde_json::json!({
                "@app/*": ["lib/*"],
                "@app/x/*/index": ["widgets/*/index"]
            }),
        );
        let project = root.to_str().unwrap();
        assert_eq!(map.patterns[0].prefix, "@app/x/");
        assert_eq!(
            apply_aliases("@app/x/index", &map, project),
            vec!["src/lib/x/index"]
        );
        assert_eq!(
            apply_aliases("@app/x/button/index", &map, project),
            vec!["src/widgets/button/index"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// tsc's bound is `>=`: at exactly the prefix plus the suffix the two
    /// meet without sharing a character, and `*` captures the empty string.
    #[test]
    fn apply_aliases_accepts_an_empty_capture_at_exactly_prefix_plus_suffix() {
        let (root, map) = overlap_project(
            "overlap-exact",
            serde_json::json!({ "@x/*/index": ["widgets/*/index"] }),
        );
        assert_eq!(
            apply_aliases("@x//index", &map, root.to_str().unwrap()),
            vec!["src/widgets/index"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// upstream `tsconfig-extends-aliases.test.ts` "loads a jsconfig that
    /// sets only baseUrl (CRA / Vite admin templates)" (`de3eb71d` #2649):
    /// a `baseUrl` with no `paths` is still a map, with no patterns.
    #[test]
    fn a_config_that_sets_only_base_url_loads() {
        let root = temp_dir("baseurl-only");
        write_json(
            root.join("jsconfig.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": "src" } }),
        );
        let map = load_project_aliases(root.to_str().unwrap()).expect("a baseUrl-only map");
        assert!(map.patterns.is_empty());
        assert_eq!(
            map.base_url,
            string_path_to_posix(&root.join("src").to_string_lossy())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// "takes a baseUrl inherited through extends, relative to the file that
    /// set it".
    #[test]
    fn a_base_url_inherited_through_extends_loads_from_the_file_that_set_it() {
        let root = temp_dir("baseurl-extends");
        write_json(
            root.join("config/tsconfig.base.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": "../src" } }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./config/tsconfig.base.json" }),
        );
        let map = load_project_aliases(root.to_str().unwrap()).expect("an inherited baseUrl");
        assert_eq!(
            map.base_url,
            string_path_to_posix(&root.join("src").to_string_lossy())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// `path-alias-overlap.test.ts` "falls through to the next pattern that
    /// does match" through the loader (G30): both prefixes are `@x/`, so tsc
    /// tries the patterns in the order the config declares them, whichever
    /// key sorts first by name.
    #[test]
    fn paths_of_one_prefix_keep_the_configs_declaration_order() {
        let root = temp_dir("overlap-order");
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":"./src","paths":{"@x/*/index":["widgets/*/index"],"@x/*":["lib/*"]}}}"#,
        )
        .unwrap();
        let project = root.to_str().unwrap();
        let map = load_project_aliases(project).expect("aliases");
        assert_eq!(
            apply_aliases("@x/index", &map, project),
            vec!["src/lib/index"]
        );
        assert_eq!(
            apply_aliases("@x/button/index", &map, project),
            vec!["src/widgets/button/index"]
        );
        std::fs::write(
            root.join("tsconfig.json"),
            r#"{"compilerOptions":{"baseUrl":"./src","paths":{"@x/*":["lib/*"],"@x/*/index":["widgets/*/index"]}}}"#,
        )
        .unwrap();
        let map = load_project_aliases(project).expect("aliases");
        assert_eq!(
            apply_aliases("@x/button/index", &map, project),
            vec!["src/lib/button/index"]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// upstream `tsconfig-extends-aliases.test.ts`, "a baseUrl with no
    /// paths" (`de3eb71d` #2649): the candidates a bare specifier is read
    /// from, `paths` first, then `baseUrl` when one is declared, none that
    /// leaves the project.
    #[test]
    fn alias_and_base_url_candidates_read_paths_then_a_declared_base_url() {
        let root = temp_dir("candidates");
        let project = root.to_str().unwrap().to_string();
        let candidates = |import: &str| {
            let map = load_project_aliases(&project).expect("aliases");
            alias_and_base_url_candidates(import, &map, &project)
        };
        write_json(
            root.join("jsconfig.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": "src" } }),
        );
        assert_eq!(candidates("layout/MainLayout"), ["src/layout/MainLayout"]);
        assert!(candidates("../../outside/x").is_empty());
        std::fs::remove_file(root.join("jsconfig.json")).unwrap();

        write_json(
            root.join("config/tsconfig.base.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": "../src" } }),
        );
        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "extends": "./config/tsconfig.base.json" }),
        );
        assert!(load_project_aliases(&project).unwrap().declares_base_url);
        assert_eq!(candidates("utils/format"), ["src/utils/format"]);

        write_json(
            root.join("tsconfig.json"),
            serde_json::json!({ "compilerOptions": { "baseUrl": ".", "paths": { "shared/*": ["libs/shared/src/*"] } } }),
        );
        assert_eq!(
            candidates("shared/date"),
            ["libs/shared/src/date", "shared/date"]
        );
        assert_eq!(candidates("components/Button"), ["components/Button"]);

        // mantis's `vite/jsconfig.json`: `paths` alone, anchored at the
        // config's own directory, reads nothing else from it.
        std::fs::remove_file(root.join("tsconfig.json")).unwrap();
        write_json(
            root.join("jsconfig.json"),
            serde_json::json!({ "compilerOptions": { "paths": { "*": ["./src/*"] } } }),
        );
        assert!(!load_project_aliases(&project).unwrap().declares_base_url);
        assert_eq!(
            candidates("pages/auth/Register"),
            ["src/pages/auth/Register"]
        );
        write_json(
            root.join("jsconfig.json"),
            serde_json::json!({ "compilerOptions": { "paths": { "@/*": ["./src/*"] } } }),
        );
        assert!(candidates("pages/auth/Register").is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    /// G30: `paths` reads in the order JavaScript reads an object's keys:
    /// array-index keys first, ascending, then the rest where each first
    /// appears, with its last value; a `paths` or `compilerOptions` that is
    /// no object reads as none, and a reorder moves the fields a sync
    /// compares.
    #[test]
    fn declared_paths_keep_javascripts_key_order() {
        let keys = |text: &str| {
            declared_paths(&strip_jsonc(text))
                .map(|entries| entries.into_iter().map(|(key, _)| key).collect::<Vec<_>>())
        };
        assert_eq!(
            keys(
                r#"{"compilerOptions":{"paths":{"b/*":["1"],"a/*":["2"],"10":["3"],"2":["4"],"02":["5"]}}}"#
            ),
            Some(vec![
                "2".into(),
                "10".into(),
                "b/*".into(),
                "a/*".into(),
                "02".into()
            ])
        );
        let entries = declared_paths(
            r#"{"compilerOptions":{"paths":{"b/*":["first"],"a/*":["x"],"b/*":["last"]}}}"#,
        )
        .unwrap();
        assert_eq!(entries[0], ("b/*".to_string(), serde_json::json!(["last"])));
        assert_eq!(entries.len(), 2);
        assert_eq!(keys(r#"{"compilerOptions":{"paths":["src/*"]}}"#), None);
        assert_eq!(keys(r#"{"compilerOptions":7}"#), None);
        assert_eq!(
            keys(
                r#"{"compilerOptions":{"paths":{"a/*":["x"]}},"compilerOptions":{"strict":true}}"#
            ),
            None,
            "the last compilerOptions is the one read"
        );
        assert_ne!(
            alias_config_fields(
                r#"{"compilerOptions":{"paths":{"@x/*/index":["w/*"],"@x/*":["l/*"]}}}"#
            ),
            alias_config_fields(
                r#"{"compilerOptions":{"paths":{"@x/*":["l/*"],"@x/*/index":["w/*"]}}}"#
            ),
        );
    }

    #[test]
    fn alias_types_derive_debug_clone_eq() {
        let m = wildcard_map();
        let cloned = m.clone();
        assert_eq!(m, cloned);
        assert!(format!("{m:?}").contains("AliasMap"));
        assert!(format!("{:?}", m.patterns[0]).contains("AliasPattern"));
    }
}
