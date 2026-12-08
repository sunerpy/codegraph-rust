//! Configuration module for CodeGraph.
//!
//! Project-scoped callers load immutable [`Config`] values from the current
//! [`IndexPaths`] root. Config is optional — a missing current-root file uses all
//! defaults, matching the upstream zero-config UX.
//!
//! ### Config Sources
//! - `max_file_size`: upstream extraction/index.ts:101 (skip files >1MB)
//! - `ignore_dirs`: upstream extraction/index.ts:117-145 (default per-ecosystem dirs)
//! - `watch`: upstream sync/watch-policy.ts (debounce, enable/disable)
//!
//! ### Defaults
//! - app.log_level: "info"
//! - indexing.max_file_size: 1048576 bytes, clamped to [`MAX_FILE_SIZE_CEILING`] (16 MiB)
//! - indexing.ignore_dirs: standard per-ecosystem names (node_modules, target, dist, etc.)
//! - watch.enabled: true
//! - watch.debounce_ms: 2000
//!
//! There is NO process-global config. Every project-scoped operation loads its own
//! immutable [`Config`] with [`Config::load_for_paths`] and passes the returned
//! [`Arc`] down; process bootstrap (which has no addressed project yet) uses
//! [`Config::load_env_or_default`], whose result may only configure the logger.

use crate::IndexPaths;
use crate::source_file::{CONFIG_READ_LIMIT, read_regular_to_string};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Top-level configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub app: AppConfig,
    #[serde(default)]
    pub indexing: IndexingConfig,
    #[serde(default)]
    pub watch: WatchConfig,
    /// The `[lua]` table as written (custom Lua module loaders, #1617):
    /// kept raw so a mistyped table never fails the rest of the file, and
    /// validated, merged with `codegraph.json`'s `lua` object, by
    /// `codegraph_extract::lua_loaders`.
    #[serde(default)]
    pub lua: Option<serde_json::Value>,
}

/// Application settings.
#[derive(Debug, Clone, Deserialize)]
pub struct AppConfig {
    pub name: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
}

fn default_log_level() -> String {
    "info".to_string()
}

/// Indexing configuration.
/// upstream extraction/index.ts:101 (MAX_FILE_SIZE)
/// upstream extraction/index.ts:117-145 (DEFAULT_IGNORE_DIRS)
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct IndexingConfig {
    #[serde(default = "default_max_file_size")]
    pub max_file_size: u64,
    /// Directory names pruned at any depth, by the index and the watcher
    /// alike: each entry is compared whole with a directory's name, so one
    /// holding a `/`, a `\` or a `*` is no path or glob (loading one warns; see
    /// [`Config::load_for_paths`]). A file whose own name equals an entry is
    /// skipped too. Paths and patterns go in `exclude` or
    /// [`ignore_paths`](Self::ignore_paths). The default list also reads three
    /// directory globs and skips `addons` only in a Godot project
    /// ([`is_default_ignore_dirs`]); its `build` entry walks a `build` folder
    /// below `src/` for its hand-written source ([`is_build_dir_below_src`]).
    /// A list a project writes replaces all of it.
    #[serde(default = "default_ignore_dirs")]
    pub ignore_dirs: Vec<String>,
    /// Root-relative path patterns excluded by default, expressed in the
    /// `.gitignore`-style matcher (see [`default_ignore_paths`]). Unlike
    /// [`ignore_dirs`] (single directory basenames matched anywhere), these are
    /// PATH patterns so an Android `res/values` subtree can be excluded while a
    /// same-named component elsewhere is not. Overridable in `config.toml`.
    #[serde(default = "default_ignore_paths")]
    pub ignore_paths: Vec<String>,
    /// Root-relative path patterns skipped during the walk, alongside
    /// `ignore_dirs`/`.gitignore`. Same matcher as `.gitignore` (`static/`,
    /// `docs/gen`, `gen*`); honored by index and sync. Off by default.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Root-relative path patterns for first-party source to force INTO the
    /// index even when `.gitignore` (or the default `ignore_paths`) would drop
    /// it — the case being a project under a second VCS (SVN, Perforce) that
    /// `.gitignore`s its own real source out of Git yet still wants it indexed.
    /// Same matcher as `.gitignore`/`exclude` (`Tools/`, `Local/ts/`, `gen*`),
    /// matched against root-relative paths. Complements `exclude` (its
    /// opposite). Precedence: a built-in `ignore_dirs` skip
    /// (`node_modules`/`dist`/…) is NEVER re-included, and an explicit
    /// `exclude` still wins over `include`. Off by default (empty = today's
    /// behavior byte-identical). #1063.
    #[serde(default)]
    pub include: Vec<String>,
    /// Root-relative gitignore-style patterns for source that remains indexed
    /// and directly retrievable, but should lose ranking ties to first-party
    /// code. Rules are evaluated in order with last-match-wins semantics;
    /// `!pattern` clears an earlier match. The project's `codegraph.json`
    /// rules run first and these TOML rules run last, so TOML is authoritative.
    #[serde(default)]
    pub deprioritize: Vec<String>,
}

/// The largest source file extraction parses unless a project raises
/// `indexing.max_file_size`; resolution reads no file extraction would skip.
// upstream extraction/index.ts:101, src/file-limits.ts (`MAX_SOURCE_FILE_SIZE_BYTES`)
// Skip files larger than this (bytes). Generated bundles, minified JS, and
// vendored blobs blow the WASM heap. 1 MB covers essentially all hand-written source.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 1024 * 1024;

/// The most `indexing.max_file_size` can raise the read limit to. A project's
/// `config.toml` can be committed by whoever owns the repository, so a larger
/// value is clamped here (with a warning) when the config is parsed, and every
/// source read clamps its limit again.
pub const MAX_FILE_SIZE_CEILING: u64 = 16 * 1024 * 1024;

fn default_max_file_size() -> u64 {
    DEFAULT_MAX_FILE_SIZE
}

/// Whether `relative_dir` — a project-relative, `/`-separated directory path —
/// is a `build` directory that names a JVM package under a conventional source
/// root (`**/src/<sourceSet>/{java,kotlin,scala}/**/build`) rather than build
/// output. The default `build` prune exempts exactly that directory, not its
/// subtree: the other defaults still apply inside it (upstream #1642).
pub fn is_jvm_source_build_dir(relative_dir: &str) -> bool {
    let segments = relative_dir.split('/').collect::<Vec<_>>();
    let Some(last) = segments.len().checked_sub(1) else {
        return false;
    };
    segments[last] == "build"
        && (0..last).any(|index| {
            segments[index] == "src"
                && index + 2 < last
                && matches!(segments[index + 2], "java" | "kotlin" | "scala")
        })
}

/// Whether `relative_dir` — a project-relative, `/`-separated directory path —
/// is a `build` directory below a `src` directory (`src/build`,
/// `packages/app/src/core/build`, `src/build/nested/build`), compared in any
/// case for `src` and as written for `build`, the name the default prune
/// compares (upstream #2681's `!**/src/**/build/`). The default `build` prune
/// walks such a directory, whose files are then held to
/// [`is_hand_written_build_source`] ([`src_build_folder_of`]); the other
/// defaults still apply inside it.
pub fn is_build_dir_below_src(relative_dir: &str) -> bool {
    let segments = relative_dir.split('/').collect::<Vec<_>>();
    let Some((last, above)) = segments.split_last() else {
        return false;
    };
    *last == "build"
        && above
            .iter()
            .any(|segment| segment.eq_ignore_ascii_case("src"))
}

/// The `build` folder below a `src` folder that the file `relative` sits in
/// (`src/build` for `src/build/legacy/page.tsx`): the first directory named
/// `build` below a directory named `src` in any case, unless that `build` is
/// a JVM package ([`is_jvm_source_build_dir`]), whose whole subtree keeps
/// every file (upstream #2681 `srcBuildFolderOf`).
pub fn src_build_folder_of(relative: &str) -> Option<&str> {
    let mut in_src = false;
    let mut end = 0;
    let mut segments = relative.split('/').peekable();
    while let Some(segment) = segments.next() {
        if segments.peek().is_none() {
            break;
        }
        let folder_end = end + segment.len();
        if segment.eq_ignore_ascii_case("src") {
            in_src = true;
        } else if segment == "build" && in_src {
            let folder = &relative[..folder_end];
            return (!is_jvm_source_build_dir(folder)).then_some(folder);
        }
        end = folder_end + 1;
    }
    None
}

/// Whether the file `name` is source no compiler or bundler writes into a
/// build folder (upstream #2681 `HAND_WRITTEN_SOURCE`): TypeScript with its
/// module and ArkTS variants, JSX, and Vue, Svelte and Astro components, whose
/// builds emit JavaScript, declarations, CSS, HTML and source maps instead;
/// Go and C#, whose toolchains write their output elsewhere (Go's
/// binaries, .NET's `bin/` and `obj/`; upstream #2687); and Rust, whose
/// Cargo writes its output to `target/` (dioxus keeps a module in
/// `src/build/`; upstream #2695). Python, C and C++,
/// PHP and Java are left out: setuptools and frozen apps copy `.py` into a
/// `build/`, CMake generates C and C++ there, WordPress builds `build/*.php`.
/// A TypeScript declaration (`.d.ts`, `.d.mts`, `.d.cts`, `.d.ets`), which
/// `tsc` writes beside its JavaScript, is not. Compared in any case.
pub fn is_hand_written_build_source(name: &str) -> bool {
    const SOURCE: &[&str] = &[
        ".ts", ".mts", ".cts", ".tsx", ".ets", ".jsx", ".vue", ".svelte", ".astro", ".go", ".cs",
        ".rs",
    ];
    const DECLARATION: &[&str] = &[".d.ts", ".d.mts", ".d.cts", ".d.ets"];
    let ends_with = |suffix: &&str| {
        name.len() >= suffix.len()
            && name.is_char_boundary(name.len() - suffix.len())
            && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    };
    SOURCE.iter().any(ends_with) && !DECLARATION.iter().any(ends_with)
}

/// The file that makes a directory a Godot project: its `addons/` holds the
/// project's vendored editor plugins.
pub const GODOT_PROJECT_FILE: &str = "project.godot";

/// The default `ignore_dirs` entry that names a Godot project's vendored
/// plugin folder ([`is_godot_addons_dir`]).
pub const GODOT_ADDONS_DIR: &str = "addons";

/// Whether `ignore_dirs` is the default list ([`IndexingConfig::default`]),
/// in any order: only then are its readings the defaults' own, `addons`
/// skipped only in a Godot project ([`is_godot_addons_dir`]) and the default
/// directory globs applied ([`is_default_ignore_dir_glob`]). A list a
/// project writes replaces the defaults, these readings with them, and each
/// of its entries is a plain name.
pub fn is_default_ignore_dirs(ignore_dirs: &[String]) -> bool {
    let defaults = default_ignore_dirs();
    let defaults = defaults
        .iter()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let listed = ignore_dirs
        .iter()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    listed == defaults
}

/// Whether the directory `name` matches one of the default directory globs
/// upstream ignores: `*.egg-info` (setuptools' package metadata),
/// `cmake-build-*` (CLion's CMake build trees) and `bazel-*` (Bazel's output
/// links), each `*` standing for any run of characters, none included, and
/// the rest compared as written, as the default names are.
pub fn is_default_ignore_dir_glob(name: &str) -> bool {
    name.ends_with(".egg-info") || name.starts_with("cmake-build-") || name.starts_with("bazel-")
}

/// Whether the entry `addons` in the directory `dir` is a Godot project's
/// vendored plugin folder, which the default `ignore_dirs` skips: `dir` holds
/// a [`GODOT_PROJECT_FILE`] (a file, or a link of that name, which is not
/// followed). Any other `addons` is first-party code. The scan and the
/// watcher both ask this, so a `project.godot` that comes or goes moves the
/// folder in or out of both at once.
pub fn is_godot_addons_dir(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(GODOT_PROJECT_FILE)).is_ok_and(|metadata| !metadata.is_dir())
}

/// The most of a nested `.git` file [`is_linked_worktree_dir`] reads: a
/// `gitdir:` pointer is one line.
pub const GIT_POINTER_READ_LIMIT: u64 = 4 * 1024;

/// Whether the directory `dir`, inside a project at the project-relative
/// path `relative` (`/`-separated), is a linked worktree (upstream #848,
/// #945 `classifyGitDir`): a second working view of a repository, whose
/// files would index a second copy of a tree the project already holds.
/// Its `.git` is a regular file, not a link, of at most
/// [`GIT_POINTER_READ_LIMIT`] bytes, whose first line is `gitdir: <path>`
/// with `<path>` ending at a worktree's own entry, `worktrees/<name>`, and
/// running through `.git/worktrees/` or `.git/modules/<module>/worktrees/`
/// (`names_a_worktree`), either separator, a drive prefix and a trailing
/// separator included. Only the text is read: the path is never opened, so
/// a pointer to another repository's worktrees counts too, and a UNC target
/// is never reached. A submodule is not: git keeps its git directory at
/// `.git/modules/<name>`, or `.git/worktrees/<wt>/modules/<name>` in a
/// project that is itself a linked worktree, and its name is its path unless
/// `git submodule add --name` or a later `git mv` made them differ, so a
/// `<path>` ending at `modules/` and then a tail of
/// `relative`, one segment or more compared whole, is a submodule, even
/// where its path ends in `worktrees/<name>` as a worktree's gitdir does
/// (`names_its_own_submodule`). That reading is wrong only for a worktree
/// checked out at a path whose last segments repeat what its gitdir names
/// after a `modules` entry, such as a worktree `three` of the submodule
/// `deps` (`.git/modules/deps/worktrees/three`) checked out at
/// `deps/worktrees/three`, which is indexed. It does not reach a submodule
/// in a project below its repository's root, which git names by its path
/// from that root: one there whose path ends in `worktrees/<name>` can
/// still read as a worktree and be skipped, as can one whose name differs
/// from its path and ends in `worktrees/<name>`. Nor are an embedded clone (a
/// `.git` directory) and a `.git` that is a link, unreadable, too large or
/// without a `gitdir:` first line. The scan and the watcher ask this of
/// every directory, where upstream asks it only of an untracked nested
/// repository and of a gitlink git did not expand, and lists a checked-out
/// submodule's files from git.
pub fn is_linked_worktree_dir(dir: &Path, relative: &str) -> bool {
    let Ok(bytes) =
        crate::source_file::read_regular_file_nofollow(&dir.join(".git"), GIT_POINTER_READ_LIMIT)
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .is_some_and(|gitdir| {
            let gitdir = gitdir.trim();
            !names_its_own_submodule(gitdir, relative) && names_a_worktree(gitdir)
        })
}

/// The entries of a `gitdir:` path, split at either separator, trailing
/// separators aside.
fn gitdir_entries(gitdir: &str) -> Vec<&str> {
    gitdir
        .trim_end_matches(['/', '\\'])
        .split(['/', '\\'])
        .collect()
}

/// Whether `gitdir` names a worktree's own entry: its last two entries,
/// trailing separators aside, are `worktrees/<name>`, and it runs through
/// `.git/worktrees/` or `.git/modules/<module>/worktrees/` (upstream's
/// `/(^|[\\/])\.git[\\/](modules[\\/][^\\/]+[\\/])?worktrees[\\/]/`).
/// Read at its end, a submodule checked out in a linked worktree,
/// `.git/worktrees/<wt>/modules/<module>`, is no worktree, while a worktree
/// of it, `.git/worktrees/<wt>/modules/<module>/worktrees/<name>`, is one.
fn names_a_worktree(gitdir: &str) -> bool {
    let parts = gitdir_entries(gitdir);
    let ends_at_an_entry = parts.len() >= 2 && parts[parts.len() - 2] == "worktrees";
    ends_at_an_entry
        && (0..parts.len()).any(|at| {
            parts[at] == ".git"
                && (parts.get(at + 1) == Some(&"worktrees") && at + 2 < parts.len()
                    || parts.get(at + 1) == Some(&"modules")
                        && parts.get(at + 2).is_some_and(|module| !module.is_empty())
                        && parts.get(at + 3) == Some(&"worktrees")
                        && at + 4 < parts.len())
        })
}

/// Whether `gitdir` ends, trailing separators aside, at a `modules` entry
/// and then the last `n` segments of `relative`, for some `n` of one or
/// more, each compared whole: the git directory of the submodule checked
/// out at `relative`, which git names by its path below the repository
/// holding it.
fn names_its_own_submodule(gitdir: &str, relative: &str) -> bool {
    let entries = gitdir_entries(gitdir);
    let own = relative
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (1..=own.len()).any(|n| {
        entries.len() > n
            && entries[entries.len() - n - 1] == "modules"
            && entries[entries.len() - n..] == own[own.len() - n..]
    })
}

fn default_ignore_dirs() -> Vec<String> {
    // upstream extraction/index.ts:117-145
    // Directory names that are dependency, build, cache, or tooling output across the
    // languages/frameworks CodeGraph supports. Excluded by default so the graph reflects
    // your code, not third-party noise, without requiring a .gitignore.
    vec![
        // JS / TS — dependency directories
        "node_modules".to_string(),
        "bower_components".to_string(),
        "jspm_packages".to_string(),
        "web_modules".to_string(),
        ".yarn".to_string(),
        ".pnpm-store".to_string(),
        // JS / TS — framework & bundler build / cache / deploy output
        ".next".to_string(),
        ".nuxt".to_string(),
        ".svelte-kit".to_string(),
        ".turbo".to_string(),
        ".vite".to_string(),
        ".parcel-cache".to_string(),
        ".angular".to_string(),
        ".docusaurus".to_string(),
        "storybook-static".to_string(),
        ".vinxi".to_string(),
        ".nitro".to_string(),
        "out-tsc".to_string(),
        ".vercel".to_string(),
        ".netlify".to_string(),
        ".wrangler".to_string(),
        // Build output (common across ecosystems)
        "dist".to_string(),
        "build".to_string(),
        "out".to_string(),
        ".output".to_string(),
        // Test / coverage
        "coverage".to_string(),
        ".nyc_output".to_string(),
        // Python
        "__pycache__".to_string(),
        "__pypackages__".to_string(),
        ".venv".to_string(),
        "venv".to_string(),
        ".pixi".to_string(),
        ".pdm-build".to_string(),
        ".mypy_cache".to_string(),
        ".pytest_cache".to_string(),
        ".ruff_cache".to_string(),
        ".tox".to_string(),
        ".nox".to_string(),
        ".hypothesis".to_string(),
        ".ipynb_checkpoints".to_string(),
        ".eggs".to_string(),
        // Rust / JVM (Maven, Gradle, Scala)
        "target".to_string(),
        ".gradle".to_string(),
        // .NET
        "obj".to_string(),
        // Vendored deps (Go, PHP/Composer, Ruby/Bundler)
        "vendor".to_string(),
        // Swift / iOS
        ".build".to_string(),
        "Pods".to_string(),
        "Carthage".to_string(),
        "DerivedData".to_string(),
        ".swiftpm".to_string(),
        // Dart / Flutter
        ".dart_tool".to_string(),
        ".pub-cache".to_string(),
        // Godot — .godot is the regenerated engine import/cache dir (never source);
        // addons holds a Godot project's vendored third-party editor plugins /
        // GDScript, so this default skips it only beside a project.godot
        // (is_godot_addons_dir). Re-include either one by dropping it from a
        // custom indexing.ignore_dirs; a .gitignore negation cannot, because
        // scan_dir prunes every ignore_dirs entry before it evaluates any
        // pattern set.
        ".godot".to_string(),
        "addons".to_string(),
    ]
}

/// Root-relative `.gitignore`-style path patterns excluded by default.
///
/// #1047: Android `res/` resource subdirs hold no code symbols but often make up
/// the bulk of an Android project's files, bloating the index. Each standard
/// subdir is excluded via a `res/<kind>*` prefix pattern so the SAME rule also
/// swallows locale/density variants (`res/values-es/`, `res/drawable-hdpi/`).
///
/// Deliberately NOT excluded: `res/raw/` (real assets) and MyBatis mapper XML
/// under `src/main/resources/` — the per-subdir `res/<kind>` prefixes never
/// match either. Re-include any of these with a `.gitignore` negation
/// (`!res/values/`).
fn default_ignore_paths() -> Vec<String> {
    [
        "res/layout",
        "res/values",
        "res/drawable",
        "res/menu",
        "res/mipmap",
        "res/anim",
        "res/color",
        "res/xml",
        "res/navigation",
    ]
    .iter()
    .map(|stem| format!("{stem}*"))
    .collect()
}

impl Default for IndexingConfig {
    fn default() -> Self {
        Self {
            max_file_size: default_max_file_size(),
            ignore_dirs: default_ignore_dirs(),
            ignore_paths: default_ignore_paths(),
            exclude: Vec::new(),
            include: Vec::new(),
            deprioritize: Vec::new(),
        }
    }
}

/// Watch configuration.
/// upstream sync/watch-policy.ts
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct WatchConfig {
    #[serde(default = "default_watch_enabled")]
    pub enabled: bool,
    #[serde(default = "default_watch_debounce_ms")]
    pub debounce_ms: u64,
}

fn default_watch_enabled() -> bool {
    // upstream sync/watch-policy.ts
    // File watcher enabled by default; disabled via CODEGRAPH_NO_WATCH=1 or on WSL2 /mnt/* drives
    true
}

fn default_watch_debounce_ms() -> u64 {
    // upstream sync/watch-policy.ts
    // Debounce window for file-watcher events (default 2000ms, clamped to [100ms, 60s])
    2000
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            enabled: default_watch_enabled(),
            debounce_ms: default_watch_debounce_ms(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            app: AppConfig {
                name: "codegraph".to_string(),
                log_level: default_log_level(),
            },
            indexing: IndexingConfig::default(),
            watch: WatchConfig::default(),
            lua: None,
        }
    }
}

/// The project roots this process has warned of an `ignore_dirs` entry that
/// is a path or a glob. It holds no configuration: it only keeps that
/// warning to once per root.
static WARNED_OF_IGNORE_DIRS: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

impl Config {
    /// Read and parse a TOML file at `path`.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file: {}", path.display()))?;
        Self::parse(&raw, path)
    }

    /// Parse the TOML text of the config file at `origin`, the one step every
    /// config source (the project's `config.toml`, `--config`, `APP_CONFIG`)
    /// goes through. A `max_file_size` over [`MAX_FILE_SIZE_CEILING`] is
    /// clamped to it, with a warning naming the file and the original value.
    pub fn parse(raw: &str, origin: &Path) -> Result<Self> {
        let mut cfg: Config =
            toml::from_str(raw).with_context(|| format!("parsing TOML: {}", origin.display()))?;
        if cfg.indexing.max_file_size > MAX_FILE_SIZE_CEILING {
            tracing::warn!(
                config = %origin.display(),
                max_file_size = cfg.indexing.max_file_size,
                ceiling = MAX_FILE_SIZE_CEILING,
                "indexing.max_file_size in {} is {}, over the ceiling; using {} bytes",
                origin.display(),
                cfg.indexing.max_file_size,
                MAX_FILE_SIZE_CEILING,
            );
            cfg.indexing.max_file_size = MAX_FILE_SIZE_CEILING;
        }
        Ok(cfg)
    }

    /// Load an immutable config for one resolved project's current index root.
    ///
    /// Precedence is deliberately narrow and project-authoritative:
    ///
    /// 1. explicit `cli_path`;
    /// 2. the process-wide `APP_CONFIG` override;
    /// 3. [`IndexPaths::config_toml`] for this project.
    ///
    /// A missing current-root config returns defaults; one that is not a
    /// regular file, or is larger than [`CONFIG_READ_LIMIT`], is an error. An
    /// explicitly selected CLI or environment path must exist and parse
    /// successfully, and may be any readable file. This API never
    /// consults the process working directory or another project's paths, and it
    /// does not cache across calls. An `ignore_dirs` entry holding a `/`, a
    /// `\` or a `*` warns once per project root in the process.
    pub fn load_for_paths(cli_path: Option<&Path>, paths: &IndexPaths) -> Result<Arc<Self>> {
        if let Some(path) = cli_path {
            return Self::from_path(path).map(|config| config.adopted_by(path, paths));
        }
        if let Some(path) = std::env::var_os("APP_CONFIG") {
            let path = PathBuf::from(path);
            return Self::from_path(&path).map(|config| config.adopted_by(&path, paths));
        }

        // The project's own config comes with the checkout, so it is read only
        // as a regular file and within a limit: a FIFO or a device there is an
        // error, never a read that waits or grows without end.
        let project_config = paths.config_toml();
        let raw = match read_regular_to_string(&project_config, CONFIG_READ_LIMIT) {
            Ok(raw) => raw,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Arc::new(Self::default()));
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading config file: {}", project_config.display()));
            }
        };
        Self::parse(&raw, &project_config).map(|config| config.adopted_by(&project_config, paths))
    }

    /// The config read from `origin` as the project at `paths` adopts it. An
    /// `ignore_dirs` entry holding a `/`, a `\` or a `*` is kept as written but warns
    /// once per project root in this process, since a long-lived server loads
    /// the config again for every request and every sync.
    fn adopted_by(self, origin: &Path, paths: &IndexPaths) -> Arc<Self> {
        let listed = self
            .indexing
            .ignore_dirs
            .iter()
            .filter(|entry| entry.contains(['/', '\\', '*']))
            .map(|entry| format!("{entry:?}"))
            .collect::<Vec<_>>();
        if !listed.is_empty()
            && WARNED_OF_IGNORE_DIRS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(paths.project().to_path_buf())
        {
            tracing::warn!(
                config = %origin.display(),
                "indexing.ignore_dirs in {} has {}, but an ignore_dirs entry is one directory \
                 name, matched whole at any depth, not a path or a glob; use indexing.exclude \
                 or indexing.ignore_paths for a path or a pattern",
                origin.display(),
                listed.join(", "),
            );
        }
        Arc::new(self)
    }

    /// Load the PROCESS-BOOTSTRAP config, before any project is addressed.
    ///
    /// Precedence is exactly the project-independent prefix of
    /// [`Config::load_for_paths`]: an explicit `cli_path`, then the process-wide
    /// `APP_CONFIG` override, then all defaults. It never infers a project root
    /// from the process working directory or reads project-local configuration.
    ///
    /// The result may ONLY configure process-wide bootstrap concerns (the logger
    /// level). It is never the configuration source for a project operation — a
    /// global HTTP server, sync, watcher, or extraction pass loads the addressed
    /// project's own config through [`Config::load_for_paths`].
    pub fn load_env_or_default(cli_path: Option<&Path>) -> Result<Arc<Self>> {
        if let Some(path) = cli_path {
            return Self::from_path(path).map(Arc::new);
        }
        if let Some(path) = std::env::var_os("APP_CONFIG") {
            return Self::from_path(PathBuf::from(path)).map(Arc::new);
        }
        Ok(Arc::new(Self::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static APP_CONFIG_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Panic-safe process-environment mutation for APP_CONFIG precedence tests.
    /// The serialization lock is retained until after the previous value is
    /// restored, including when an assertion unwinds through this guard.
    struct AppConfigEnvGuard {
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl AppConfigEnvGuard {
        fn set(value: Option<&Path>) -> Self {
            let lock = APP_CONFIG_ENV_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let previous = std::env::var_os("APP_CONFIG");
            // SAFETY: every APP_CONFIG read/mutation in this test module that can
            // overlap these tests is serialized by APP_CONFIG_ENV_LOCK. Drop
            // restores the prior value while the same lock is still held.
            match value {
                Some(path) => unsafe { std::env::set_var("APP_CONFIG", path) },
                None => unsafe { std::env::remove_var("APP_CONFIG") },
            }
            Self {
                previous,
                _lock: lock,
            }
        }

        fn unset() -> Self {
            Self::set(None)
        }
    }

    impl Drop for AppConfigEnvGuard {
        fn drop(&mut self) {
            // SAFETY: the serialization guard is still held while restoring the
            // process environment on both normal return and panic unwind.
            match self.previous.take() {
                Some(value) => unsafe { std::env::set_var("APP_CONFIG", value) },
                None => unsafe { std::env::remove_var("APP_CONFIG") },
            }
        }
    }

    #[test]
    fn jvm_source_build_dirs_are_package_segments_not_output() {
        for kept in [
            "src/main/java/build",
            "src/main/java/com/acme/build",
            "module/src/test/kotlin/build",
            "src/androidTest/scala/x/build",
        ] {
            assert!(is_jvm_source_build_dir(kept), "{kept}");
        }
        for pruned in [
            "build",
            "app/build",
            "src/build",
            "src/main/build",
            "src/main/java",
            "src/main/resources/build",
            "lib/src/main/java/build/inner",
        ] {
            assert!(!is_jvm_source_build_dir(pruned), "{pruned}");
        }
    }

    /// Upstream #2681: which `build` directories the default prune walks,
    /// which folder a file's build output rule reads, and which names are
    /// hand-written source.
    #[test]
    fn build_folders_below_src_and_their_hand_written_source() {
        for walked in [
            "src/build",
            "Src/build",
            "packages/app/src/core/build",
            "src/build/nested/build",
            "src/main/resources/build",
        ] {
            assert!(is_build_dir_below_src(walked), "{walked}");
        }
        for pruned in [
            "build",
            "app/build",
            "src",
            "src/Build",
            "srcs/build",
            "src/builds",
        ] {
            assert!(!is_build_dir_below_src(pruned), "{pruned}");
        }
        for (file, folder) in [
            ("src/build/page.tsx", Some("src/build")),
            ("src/build/nested/build/deep.ts", Some("src/build")),
            ("SRC/build/x.js", Some("SRC/build")),
            (
                "packages/app/src/core/build/x.js",
                Some("packages/app/src/core/build"),
            ),
            (
                "src/main/resources/build/Generated.java",
                Some("src/main/resources/build"),
            ),
            ("src/main/java/com/acme/build/Script.js", None),
            ("src/Build/x.js", None),
            ("build/x.js", None),
            ("src/x/build", None),
            ("src/build", None),
        ] {
            assert_eq!(src_build_folder_of(file), folder, "{file}");
        }
        for source in [
            "a.ts",
            "a.mts",
            "a.cts",
            "a.tsx",
            "a.ets",
            "a.jsx",
            "a.vue",
            "a.svelte",
            "a.astro",
            "A.TS",
            "+page.svelte",
            "build.go",
            "BuildManager.cs",
            "patch.rs",
        ] {
            assert!(is_hand_written_build_source(source), "{source}");
        }
        for output in [
            "a.js", "a.mjs", "a.cjs", "a.d.ts", "a.d.mts", "a.d.cts", "a.d.ets", "A.D.TS", "a.css",
            "a.html", "a.map", "a.py", "a.c", "a.cxx", "a.php", "a.java", "ts",
        ] {
            assert!(!is_hand_written_build_source(output), "{output}");
        }
    }

    #[test]
    fn test_default_config_parses() {
        let toml_str = r#"
[app]
name = "test-project"
log_level = "debug"

[indexing]
max_file_size = 2097152

[watch]
enabled = true
debounce_ms = 5000
"#;
        let cfg: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(cfg.app.name, "test-project");
        assert_eq!(cfg.app.log_level, "debug");
        assert_eq!(cfg.indexing.max_file_size, 2097152);
        assert_eq!(cfg.watch.debounce_ms, 5000);
    }

    #[test]
    fn test_empty_toml_uses_defaults() {
        let toml_str = r#"
[app]
name = "my-project"
"#;
        let cfg: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(cfg.app.name, "my-project");
        assert_eq!(cfg.app.log_level, "info"); // default
        assert_eq!(cfg.indexing.max_file_size, 1048576); // default
        assert!(cfg.indexing.ignore_dirs.len() >= 40); // should have many defaults
        assert!(cfg.watch.enabled); // default
        assert_eq!(cfg.watch.debounce_ms, 2000); // default
        assert!(cfg.indexing.exclude.is_empty()); // off by default
        assert!(cfg.indexing.deprioritize.is_empty()); // ranking-only, off by default
    }

    /// The `[lua]` table is kept as written, whatever its shape (#1617): a
    /// mistyped one never fails the rest of the file. It is validated where
    /// it is read.
    #[test]
    fn a_lua_table_of_any_shape_never_fails_the_config() {
        let base = "[app]\nname = \"p\"\n\n[indexing]\nmax_file_size = 2097152\n";
        let cfg: Config = toml::from_str(base).expect("should parse");
        assert_eq!(cfg.lua, None);
        assert_eq!(Config::default().lua, None);
        for (lua, expected) in [
            (
                "[lua]\nloader_functions = [\"Require\", \"Include\"]\nmodule_roots = [\"Script\"]\n",
                serde_json::json!({
                    "loader_functions": ["Require", "Include"],
                    "module_roots": ["Script"],
                }),
            ),
            (
                "[lua]\nloader_functions = \"Require\"\nmodule_roots = 3\n",
                serde_json::json!({"loader_functions": "Require", "module_roots": 3}),
            ),
            (
                "[lua]\nloader_functions = [1, true, 2.5, { a = 1 }, [\"x\"]]\nloaderFunctions = []\n",
                serde_json::json!({
                    "loader_functions": [1, true, 2.5, {"a": 1}, ["x"]],
                    "loaderFunctions": [],
                }),
            ),
            ("lua = \"Require\"\n", serde_json::json!("Require")),
            ("lua = [\"Require\"]\n", serde_json::json!(["Require"])),
        ] {
            // A top-level key must come before the first table.
            let text = if lua.starts_with('[') {
                format!("{base}\n{lua}")
            } else {
                format!("{lua}{base}")
            };
            let cfg: Config = toml::from_str(&text).unwrap_or_else(|err| panic!("{text}: {err}"));
            assert_eq!(cfg.lua, Some(expected), "{text}");
            assert_eq!(cfg.indexing.max_file_size, 2097152, "{text}");
        }
    }

    #[test]
    fn test_exclude_parses_and_defaults_empty() {
        let with_exclude = r#"
[app]
name = "p"

[indexing]
exclude = ["static/", "docs/gen"]
"#;
        let cfg: Config = toml::from_str(with_exclude).expect("should parse");
        assert_eq!(cfg.indexing.exclude, vec!["static/", "docs/gen"]);

        let without = r#"
[app]
name = "p"

[indexing]
max_file_size = 2097152
"#;
        let cfg: Config = toml::from_str(without).expect("should parse");
        assert!(cfg.indexing.exclude.is_empty());
    }

    #[test]
    fn test_deprioritize_parses_and_preserves_rule_order() {
        let config = r#"
[app]
name = "p"

[indexing]
deprioritize = ["vendor/**", "!vendor/first-party/**", "generated/**"]
"#;
        let cfg: Config = toml::from_str(config).expect("should parse");
        assert_eq!(
            cfg.indexing.deprioritize,
            vec!["vendor/**", "!vendor/first-party/**", "generated/**"]
        );
    }

    #[test]
    fn test_include_parses_and_defaults_empty() {
        let with_include = r#"
[app]
name = "p"

[indexing]
include = ["Tools/", "Local/ts/"]
"#;
        let cfg: Config = toml::from_str(with_include).expect("should parse");
        assert_eq!(cfg.indexing.include, vec!["Tools/", "Local/ts/"]);

        let without = r#"
[app]
name = "p"

[indexing]
max_file_size = 2097152
"#;
        let cfg: Config = toml::from_str(without).expect("should parse");
        assert!(cfg.indexing.include.is_empty());

        assert!(IndexingConfig::default().include.is_empty());
    }

    #[test]
    fn test_missing_file_returns_defaults() {
        let _env = AppConfigEnvGuard::unset();
        let cfg = Config::load_env_or_default(None).expect("should not error on missing file");
        assert_eq!(cfg.app.log_level, "info");
        assert_eq!(cfg.indexing.max_file_size, 1048576);
        assert!(cfg.watch.enabled);
        assert_eq!(cfg.watch.debounce_ms, 2000);
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cg-config-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn from_path_reads_and_parses_a_toml_file() {
        let dir = temp_dir("from-path");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[app]\nname = \"disk-project\"\nlog_level = \"warn\"\n",
        )
        .unwrap();

        let cfg = Config::from_path(&path).expect("from_path parses");
        assert_eq!(cfg.app.name, "disk-project");
        assert_eq!(cfg.app.log_level, "warn");
        assert_eq!(cfg.indexing.max_file_size, default_max_file_size());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_path_errors_on_missing_and_malformed_files() {
        let missing = Config::from_path("/tmp/cg-config-does-not-exist.toml");
        assert!(missing.is_err());

        let dir = temp_dir("malformed");
        let path = dir.join("config.toml");
        std::fs::write(&path, "this is not = valid toml [[[").unwrap();
        assert!(Config::from_path(&path).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_env_or_default_prefers_explicit_cli_path() {
        let dir = temp_dir("cli-path");
        let path = dir.join("explicit.toml");
        std::fs::write(&path, "[app]\nname = \"explicit\"\nlog_level = \"error\"\n").unwrap();

        let cfg = Config::load_env_or_default(Some(&path)).expect("bootstrap config");
        assert_eq!(cfg.app.name, "explicit");
        assert_eq!(cfg.app.log_level, "error");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_env_or_default_honors_app_config_then_falls_back_to_defaults() {
        let dir = temp_dir("bootstrap-env");
        let path = dir.join("env.toml");
        std::fs::write(&path, "[app]\nname = \"env\"\nlog_level = \"trace\"\n").unwrap();
        {
            let _env = AppConfigEnvGuard::set(Some(&path));
            let cfg = Config::load_env_or_default(None).expect("bootstrap config");
            assert_eq!(cfg.app.name, "env");
            assert_eq!(cfg.app.log_level, "trace");
        }
        {
            let _env = AppConfigEnvGuard::unset();
            let cfg = Config::load_env_or_default(None).expect("bootstrap config");
            assert_eq!(cfg.app.log_level, default_log_level());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_env_or_default_does_not_infer_project_config_from_cwd() {
        const CHILD_MARKER: &str = "CODEGRAPH_CONFIG_BOOTSTRAP_CHILD";

        if std::env::var_os(CHILD_MARKER).is_some() {
            let cfg = Config::load_env_or_default(None).unwrap();
            assert_eq!(cfg.app.name, "codegraph");
            assert_eq!(cfg.app.log_level, default_log_level());
            return;
        }

        let outer = temp_dir("bootstrap-no-cwd-project");
        std::fs::create_dir_all(outer.join(".codegraph")).unwrap();
        std::fs::write(
            outer.join(".codegraph/config.toml"),
            "[app]\nname = \"cwd-project\"\nlog_level = \"error\"\n",
        )
        .unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("config::tests::load_env_or_default_does_not_infer_project_config_from_cwd")
            .arg("--nocapture")
            .current_dir(&outer)
            .env(CHILD_MARKER, "1")
            .env_remove("APP_CONFIG")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let _ = std::fs::remove_dir_all(outer);
    }

    fn project_paths(label: &str) -> (PathBuf, IndexPaths) {
        let project = temp_dir(label);
        let paths = IndexPaths::resolve(&project, None).expect("resolve project paths");
        (project, paths)
    }

    fn write_current_config(paths: &IndexPaths, contents: &str) {
        let path = paths.config_toml();
        std::fs::create_dir_all(path.parent().expect("config has parent")).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    #[test]
    fn load_for_paths_prefers_explicit_cli_path_over_app_config_and_project() {
        let (project, paths) = project_paths("scoped-explicit");
        write_current_config(&paths, "[app]\nname = \"project\"\n");

        let override_path = project.join("override.toml");
        std::fs::write(&override_path, "[app]\nname = \"override\"\n").unwrap();
        let explicit_path = project.join("explicit.toml");
        std::fs::write(&explicit_path, "[app]\nname = \"explicit\"\n").unwrap();
        let _env = AppConfigEnvGuard::set(Some(&override_path));

        let config = Config::load_for_paths(Some(&explicit_path), &paths).unwrap();
        assert_eq!(config.app.name, "explicit");

        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn load_for_paths_reads_only_the_resolved_current_root() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("scoped-current-root");
        write_current_config(
            &paths,
            "[app]\nname = \"current-root\"\n[indexing]\nmax_file_size = 321\n",
        );

        let config = Config::load_for_paths(None, &paths).unwrap();
        assert_eq!(config.app.name, "current-root");
        assert_eq!(config.indexing.max_file_size, 321);

        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn load_for_paths_missing_current_config_returns_defaults() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("scoped-missing");

        let config = Config::load_for_paths(None, &paths).unwrap();
        assert_eq!(config.app.name, "codegraph");
        assert_eq!(config.app.log_level, "info");
        assert_eq!(config.indexing.max_file_size, default_max_file_size());
        assert!(config.indexing.include.is_empty());
        assert!(config.indexing.exclude.is_empty());

        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn load_for_paths_reports_malformed_current_config() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("scoped-malformed");
        write_current_config(&paths, "this is not = valid toml [[[");

        let error = Config::load_for_paths(None, &paths).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("parsing TOML"),
            "unexpected error: {message}"
        );
        assert!(
            message.contains(&paths.config_toml().display().to_string()),
            "error must name the project config: {message}"
        );

        let _ = std::fs::remove_dir_all(project);
    }

    /// A project `config.toml` that is a FIFO is an error, reported without
    /// waiting for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn load_for_paths_reports_a_fifo_current_config_without_blocking() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("scoped-fifo");
        let config_path = paths.config_toml();
        std::fs::create_dir_all(config_path.parent().expect("config has parent")).unwrap();
        crate::test_fifo::make_fifo(&config_path);

        let worker_paths = paths.clone();
        let loaded = crate::test_fifo::returns_without_blocking(
            "Config::load_for_paths",
            &config_path,
            move || Config::load_for_paths(None, &worker_paths).map_err(|e| format!("{e:#}")),
        );
        let message = loaded.expect_err("a FIFO project config is an error");
        assert!(
            message.contains("not a regular file") && message.contains("fifo"),
            "the error must say the config is not a regular file: {message}"
        );
        assert!(
            message.contains(&config_path.display().to_string()),
            "error must name the project config: {message}"
        );

        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn load_for_paths_keeps_two_projects_isolated_without_app_config() {
        let _env = AppConfigEnvGuard::unset();
        let (alpha_project, alpha_paths) = project_paths("scoped-alpha");
        let (beta_project, beta_paths) = project_paths("scoped-beta");
        write_current_config(
            &alpha_paths,
            "[app]\nname = \"alpha\"\n[indexing]\nmax_file_size = 111\ninclude = [\"alpha/**\"]\nexclude = [\"beta/**\"]\n",
        );
        write_current_config(
            &beta_paths,
            "[app]\nname = \"beta\"\n[indexing]\nmax_file_size = 222\ninclude = [\"beta/**\"]\nexclude = [\"alpha/**\"]\n",
        );

        let alpha = Config::load_for_paths(None, &alpha_paths).unwrap();
        let beta = Config::load_for_paths(None, &beta_paths).unwrap();
        assert!(!Arc::ptr_eq(&alpha, &beta));
        assert_eq!(alpha.indexing.max_file_size, 111);
        assert_eq!(alpha.indexing.include, ["alpha/**"]);
        assert_eq!(alpha.indexing.exclude, ["beta/**"]);
        assert_eq!(beta.indexing.max_file_size, 222);
        assert_eq!(beta.indexing.include, ["beta/**"]);
        assert_eq!(beta.indexing.exclude, ["alpha/**"]);

        let _ = std::fs::remove_dir_all(alpha_project);
        let _ = std::fs::remove_dir_all(beta_project);
    }

    #[test]
    fn load_for_paths_app_config_intentionally_overrides_two_projects() {
        let (alpha_project, alpha_paths) = project_paths("override-alpha");
        let (beta_project, beta_paths) = project_paths("override-beta");
        write_current_config(&alpha_paths, "[app]\nname = \"alpha\"\n");
        write_current_config(&beta_paths, "[app]\nname = \"beta\"\n");
        let override_path = alpha_project.join("global-override.toml");
        std::fs::write(
            &override_path,
            "[app]\nname = \"global\"\n[indexing]\nmax_file_size = 777\ninclude = [\"shared/**\"]\nexclude = [\"private/**\"]\n",
        )
        .unwrap();
        let _env = AppConfigEnvGuard::set(Some(&override_path));

        let alpha = Config::load_for_paths(None, &alpha_paths).unwrap();
        let beta = Config::load_for_paths(None, &beta_paths).unwrap();
        for config in [&alpha, &beta] {
            assert_eq!(config.app.name, "global");
            assert_eq!(config.indexing.max_file_size, 777);
            assert_eq!(config.indexing.include, ["shared/**"]);
            assert_eq!(config.indexing.exclude, ["private/**"]);
        }

        let _ = std::fs::remove_dir_all(alpha_project);
        let _ = std::fs::remove_dir_all(beta_project);
    }

    #[test]
    fn load_for_paths_reads_project_config_and_ignores_cwd_config() {
        const CHILD_PROJECT: &str = "CODEGRAPH_CONFIG_CWD_CHILD_PROJECT";

        if let Some(project) = std::env::var_os(CHILD_PROJECT) {
            let paths = IndexPaths::resolve(Path::new(&project), None).unwrap();
            let config = Config::load_for_paths(None, &paths).unwrap();
            assert_eq!(config.app.name, "project");
            return;
        }

        let outer = temp_dir("scoped-no-legacy");
        let project = outer.join("project");
        std::fs::create_dir_all(project.join(".codegraph")).unwrap();
        std::fs::write(
            project.join(".codegraph/config.toml"),
            "[app]\nname = \"project\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(outer.join(".codegraph")).unwrap();
        std::fs::write(
            outer.join(".codegraph/config.toml"),
            "[app]\nname = \"unrelated-cwd\"\n",
        )
        .unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("config::tests::load_for_paths_reads_project_config_and_ignores_cwd_config")
            .arg("--nocapture")
            .current_dir(&outer)
            .env(CHILD_PROJECT, &project)
            .env_remove("APP_CONFIG")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let _ = std::fs::remove_dir_all(outer);
    }

    #[test]
    fn indexing_config_default_carries_ignore_dirs_and_empty_exclude() {
        let indexing = IndexingConfig::default();
        assert_eq!(indexing.max_file_size, default_max_file_size());
        assert!(indexing.ignore_dirs.contains(&"node_modules".to_string()));
        assert!(indexing.ignore_dirs.contains(&"target".to_string()));
        assert!(indexing.exclude.is_empty());

        let watch = WatchConfig::default();
        assert!(watch.enabled);
        assert_eq!(watch.debounce_ms, default_watch_debounce_ms());
    }

    #[test]
    fn default_ignore_paths_cover_android_res_dirs() {
        // #1047: Android res/ resource subdirs hold no code symbols and bloat the
        // index. Each standard subdir is excluded by default via a prefix pattern
        // whose form also swallows locale/density variants (res/values-es, ...).
        let paths = default_ignore_paths();
        for stem in [
            "res/layout",
            "res/values",
            "res/drawable",
            "res/menu",
            "res/mipmap",
            "res/anim",
            "res/color",
            "res/xml",
            "res/navigation",
        ] {
            assert!(
                paths.iter().any(|p| p == &format!("{stem}*")),
                "expected a `{stem}*` default ignore pattern, got: {paths:?}"
            );
        }
    }

    #[test]
    fn default_ignore_paths_preserve_res_raw_and_resources() {
        // #1047 exclusions to PRESERVE: res/raw/ holds real assets, and MyBatis
        // mapper XML lives under src/main/resources/ (NOT res/). No default
        // pattern may match either.
        let paths = default_ignore_paths();
        assert!(
            !paths.iter().any(|p| p.contains("res/raw")),
            "res/raw must never be excluded: {paths:?}"
        );
        assert!(
            !paths
                .iter()
                .any(|p| p.starts_with("res*") || p == "res/" || p == "res"),
            "a bare res/ rule would wrongly catch resources/: {paths:?}"
        );
    }

    #[test]
    fn indexing_config_default_carries_android_res_ignore_paths() {
        let indexing = IndexingConfig::default();
        assert!(indexing.ignore_paths.contains(&"res/values*".to_string()));
        assert!(indexing.ignore_paths.contains(&"res/drawable*".to_string()));
    }

    #[test]
    fn ignore_paths_parses_and_overrides_default() {
        let with_override = r#"
[app]
name = "p"

[indexing]
ignore_paths = ["custom/gen*"]
"#;
        let cfg: Config = toml::from_str(with_override).expect("should parse");
        assert_eq!(cfg.indexing.ignore_paths, vec!["custom/gen*"]);
    }
    /// Two loads of the SAME project return independent immutable values, so no
    /// caller can observe (or mutate) a shared process-wide config instance.
    #[test]
    fn repeated_loads_are_independent_immutable_values() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("no-singleton");
        write_current_config(&paths, "[app]\nname = \"scoped\"\n");

        let first = Config::load_for_paths(None, &paths).unwrap();
        let second = Config::load_for_paths(None, &paths).unwrap();
        assert!(
            !Arc::ptr_eq(&first, &second),
            "load_for_paths must not hand back a cached/shared instance"
        );
        assert_eq!(first.app.name, "scoped");
        assert_eq!(second.app.name, "scoped");

        let _ = std::fs::remove_dir_all(project);
    }

    /// The events `body` logs at WARN or above, one formatted line each.
    fn logged_warnings<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
        #[derive(Clone, Default)]
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let value = tracing::subscriber::with_default(subscriber, body);
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        (value, text.lines().map(str::to_owned).collect())
    }

    const CEILING: u64 = MAX_FILE_SIZE_CEILING;

    fn config_with_max(max: u64) -> String {
        format!("[app]\nname = \"p\"\n\n[indexing]\nmax_file_size = {max}\n")
    }

    /// A committed `config.toml` cannot raise the read limit past the ceiling,
    /// whichever source the config comes from; the clamp names file and value.
    #[test]
    fn a_max_file_size_over_the_ceiling_is_clamped_with_one_warning() {
        let _env = AppConfigEnvGuard::unset();
        let (project, paths) = project_paths("ceiling");
        let huge = i64::MAX as u64;
        write_current_config(&paths, &config_with_max(huge));
        let project_config = paths.config_toml();

        let (config, warnings) = logged_warnings(|| Config::load_for_paths(None, &paths).unwrap());
        assert_eq!(config.indexing.max_file_size, CEILING);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(warnings[0].contains(&huge.to_string()), "{warnings:#?}");
        assert!(
            warnings[0].contains(&project_config.display().to_string()),
            "{warnings:#?}"
        );

        let explicit = project.join("explicit.toml");
        std::fs::write(&explicit, config_with_max(CEILING + 1)).unwrap();
        let (config, warnings) =
            logged_warnings(|| Config::load_for_paths(Some(&explicit), &paths).unwrap());
        assert_eq!(config.indexing.max_file_size, CEILING);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        drop(_env);
        {
            let _env = AppConfigEnvGuard::set(Some(&explicit));
            let (config, warnings) =
                logged_warnings(|| Config::load_for_paths(None, &paths).unwrap());
            assert_eq!(config.indexing.max_file_size, CEILING);
            assert_eq!(warnings.len(), 1, "{warnings:#?}");
            let (config, _) = logged_warnings(|| Config::load_env_or_default(None).unwrap());
            assert_eq!(config.indexing.max_file_size, CEILING);
        }

        for max in [CEILING, 2 * 1024 * 1024] {
            std::fs::write(&explicit, config_with_max(max)).unwrap();
            let (config, warnings) = logged_warnings(|| Config::from_path(&explicit).unwrap());
            assert_eq!(config.indexing.max_file_size, max);
            assert!(warnings.is_empty(), "{warnings:#?}");
        }

        let _ = std::fs::remove_dir_all(project);
    }

    fn config_with_ignore_dirs(entries: &str) -> String {
        format!("[app]\nname = \"p\"\n\n[indexing]\nignore_dirs = [{entries}]\n")
    }

    /// An `ignore_dirs` entry is one directory name, so one holding a `/`, a
    /// `\` or a `*` is no path or glob to the index or the watcher. Loading such a
    /// list warns once per project root in a process, however often a
    /// long-lived server loads it again, naming the file and the entries and
    /// pointing to `exclude` and `ignore_paths`. The list is kept as written.
    #[test]
    fn an_ignore_dirs_path_or_glob_warns_once_per_project_root() {
        let _env = AppConfigEnvGuard::unset();
        let (alpha, alpha_paths) = project_paths("ignore-dirs-alpha");
        let (beta, beta_paths) = project_paths("ignore-dirs-beta");
        let (clean, clean_paths) = project_paths("ignore-dirs-clean");
        let listed = r#""node_modules", "a/b", "/dist", "dist/", "cmake-build-*", 'vendor\gen'"#;
        write_current_config(&alpha_paths, &config_with_ignore_dirs(listed));
        write_current_config(&beta_paths, &config_with_ignore_dirs(r#""dist""#));
        let explicit = beta.join("explicit.toml");
        std::fs::write(&explicit, config_with_ignore_dirs(r#""pkg/gen""#)).unwrap();
        write_current_config(&clean_paths, &config_with_ignore_dirs(r#""node_modules""#));

        let (config, warnings) =
            logged_warnings(|| Config::load_for_paths(None, &alpha_paths).unwrap());
        let written = [
            "node_modules",
            "a/b",
            "/dist",
            "dist/",
            "cmake-build-*",
            "vendor\\gen",
        ];
        assert_eq!(config.indexing.ignore_dirs, written);
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        let origin = alpha_paths.config_toml().display().to_string();
        for part in [
            origin.as_str(),
            r#""a/b", "/dist", "dist/", "cmake-build-*", "vendor\\gen""#,
        ]
        .into_iter()
        .chain(["indexing.exclude", "indexing.ignore_paths"])
        {
            assert!(warnings[0].contains(part), "{part} missing: {warnings:#?}");
        }
        assert!(!warnings[0].contains("\"node_modules\""), "{warnings:#?}");
        let (_, again) = logged_warnings(|| Config::load_for_paths(None, &alpha_paths).unwrap());
        assert!(again.is_empty(), "the root was warned already: {again:#?}");

        let (_, warnings) = logged_warnings(|| {
            for _ in 0..2 {
                Config::load_for_paths(Some(&explicit), &beta_paths).unwrap();
            }
        });
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains(&explicit.display().to_string()),
            "{warnings:#?}"
        );

        let (_, quiet) = logged_warnings(|| Config::load_for_paths(None, &clean_paths).unwrap());
        assert!(quiet.is_empty(), "names alone: {quiet:#?}");
        write_current_config(&clean_paths, &config_with_ignore_dirs(r#""a/b""#));
        let (_, later) = logged_warnings(|| Config::load_for_paths(None, &clean_paths).unwrap());
        assert_eq!(later.len(), 1, "a quiet load records no root: {later:#?}");

        // APP_CONFIG, the other source a release reads, warns the same way.
        drop(_env);
        let (app, app_paths) = project_paths("ignore-dirs-app");
        let app_config = app.join("app-config.toml");
        std::fs::write(&app_config, config_with_ignore_dirs(r#""lib/gen""#)).unwrap();
        let _app_env = AppConfigEnvGuard::set(Some(&app_config));
        let (_, warnings) = logged_warnings(|| {
            for _ in 0..2 {
                Config::load_for_paths(None, &app_paths).unwrap();
            }
        });
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        assert!(
            warnings[0].contains(&app_config.display().to_string()),
            "{warnings:#?}"
        );

        for dir in [alpha, beta, clean, app] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A linked worktree's `gitdir:` pointer ends at its own entry,
    /// `.git/worktrees/<name>` or a submodule's
    /// `.git/modules/<module>/worktrees/<name>`, where git writes it; a
    /// submodule checked out in a linked worktree points at
    /// `.git/worktrees/<wt>/modules/<module>`, which is no worktree. Either
    /// separator, a drive prefix and a trailing separator read alike.
    #[test]
    fn a_worktree_pointer_is_read_at_its_end() {
        for (gitdir, worktree) in [
            (".git/worktrees/wt", true),
            ("/repo/.git/worktrees/wt", true),
            ("../.git/worktrees/wt/", true),
            ("..\\.git\\worktrees\\wt\\", true),
            ("C:\\work\\repo\\.git\\worktrees\\back", true),
            ("C:/work/repo/.git/worktrees/drive", true),
            ("/elsewhere/repo/.git/worktrees/other", true),
            ("../.git/modules/common/worktrees/feature", true),
            (
                "C:\\repo\\.git\\modules\\common\\worktrees\\feature\\",
                true,
            ),
            // A worktree of a submodule of a linked worktree, the module's
            // name of one segment or more.
            ("/main/.git/worktrees/wt/modules/common/worktrees/x", true),
            (
                "/main/.git/worktrees/wt/modules/lib/sub/worktrees/sub-feature",
                true,
            ),
            // A submodule checked out in a linked worktree.
            ("../../../main/.git/worktrees/wt/modules/lib/sub", false),
            (
                "..\\..\\..\\main\\.git\\worktrees\\wt\\modules\\lib\\sub",
                false,
            ),
            ("../../main/.git/worktrees/wt/modules/common", false),
            ("C:/main/.git/worktrees/wt/modules/common/", false),
            ("../.git/worktrees/wt/modules/a/modules/b", false),
            // Past a worktree's own entry.
            ("../.git/worktrees/wt/extra", false),
            ("../.git/worktrees/wt/extra/", false),
            // A submodule's checkout, and what names no worktree.
            ("../.git/modules/common", false),
            ("../.git/modules/a/modules/b", false),
            ("../.git/worktrees", false),
            ("../.git/worktrees/", false),
            ("worktrees/x", false),
            ("../store/main.git/worktrees/nested", false),
            ("", false),
            // As upstream's pattern reads them: a worktree of a nested
            // submodule, or of one whose name holds a separator, in a main
            // checkout.
            ("../.git/modules/a/modules/b/worktrees/x", false),
            ("../.git/modules/lib/sub/worktrees/x", false),
        ] {
            assert_eq!(names_a_worktree(gitdir), worktree, "{gitdir:?}");
        }
    }

    /// Whether [`is_linked_worktree_dir`] reads the directory `relative`
    /// below `root`, its `.git` a file holding `gitdir: <gitdir>`, as a
    /// linked worktree.
    fn reads_as_a_worktree(root: &Path, relative: &str, gitdir: &str) -> bool {
        let dir = root.join(relative);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".git"), format!("gitdir: {gitdir}\n")).unwrap();
        is_linked_worktree_dir(&dir, relative)
    }

    /// git names a submodule by its path, so one whose path ends in
    /// `worktrees/<x>` points at `.git/modules/<path>`, or at
    /// `.git/worktrees/<wt>/modules/<path>` in a project that is a linked
    /// worktree, which ends at `worktrees/<x>` as a worktree's gitdir does.
    /// A gitdir ending at `modules/` and then a tail of the directory's own
    /// path, one segment or more compared whole, is that submodule; a
    /// worktree checked out at any other path is still a worktree.
    #[test]
    fn a_gitdir_ending_at_the_directorys_own_path_is_a_submodule() {
        let root = temp_dir("worktree-or-submodule");
        let mut wrong = Vec::new();
        for (relative, gitdir, worktree) in [
            // A submodule whose path ends in `worktrees/<x>`, in a main
            // checkout and in a project that is a linked worktree.
            (
                "deps/worktrees/three",
                "../../../.git/modules/deps/worktrees/three",
                false,
            ),
            ("worktrees/two", "../../.git/modules/worktrees/two", false),
            (
                "deps/worktrees/three",
                "../../../../main/.git/worktrees/wt/modules/deps/worktrees/three",
                false,
            ),
            (
                "worktrees/two",
                "../../../main/.git/worktrees/wt/modules/worktrees/two",
                false,
            ),
            (
                "deps/worktrees/three",
                "C:\\main\\.git\\worktrees\\wt\\modules\\deps\\worktrees\\three\\",
                false,
            ),
            // A nested submodule's, its gitdir ending at the path below the
            // submodule that holds it.
            (
                "lib/inner/worktrees/x",
                "../../../../.git/modules/lib/modules/inner/worktrees/x",
                false,
            ),
            (
                "lib/inner/worktrees/x",
                "/main/.git/worktrees/wt/modules/lib/modules/inner/worktrees/x",
                false,
            ),
            // A worktree checked out at a path other than its module's.
            (
                "elsewhere/three",
                "../../.git/modules/deps/worktrees/three",
                true,
            ),
            ("three", "../.git/modules/deps/worktrees/three", true),
            (
                "xdeps/worktrees/three",
                "../../../.git/modules/deps/worktrees/three",
                true,
            ),
            (
                "elsewhere/two",
                "/main/.git/worktrees/wt/modules/worktrees/two/worktrees/two",
                true,
            ),
            ("wt", "/repo/.git/worktrees/wt", true),
            ("wt", "../.git/worktrees/wt/", true),
        ] {
            if reads_as_a_worktree(&root, relative, gitdir) != worktree {
                wrong.push(format!(
                    "{relative} -> {gitdir:?}: want worktree={worktree}"
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
