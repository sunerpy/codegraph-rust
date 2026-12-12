use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use codegraph_core::root_guard::{self, Refused, RootRefusal};
use codegraph_extract::{ExtensionOverrides, RootGitignore, detect_language_with};

pub const CODEGRAPH_NO_WATCH: &str = "CODEGRAPH_NO_WATCH";

/// Directory names the watcher prunes beside the configured `ignore_dirs`;
/// the scan prunes them only where `ignore_dirs` lists them. They prune
/// directories only, so a file of one of these names is skipped only if
/// `ignore_dirs` lists the name too, as in the scan.
const WATCH_ONLY_DEFAULT_IGNORE_DIRS: &[&str] = &[
    ".cxx",
    ".externalNativeBuild",
    "vcpkg_installed",
    ".bloop",
    ".metals",
    "lua_modules",
    ".luarocks",
    "__history",
    "__recovery",
    ".cache",
];

#[derive(Debug, Clone)]
pub struct WatchPolicy {
    root: PathBuf,
    /// STRUCTURAL skips, mirroring the scan's pre-include prune
    /// (`ScanRules::prunes_by_name`): the NAMES in the project's configured
    /// `ignore_dirs`, the set the scan prunes by, each compared whole with
    /// every directory name on a path and with a file's own name (see
    /// [`matches_structural`](Self::matches_structural), which also prunes
    /// directories by the watch-only defaults). An entry holding a `/` or a
    /// `*` is no path or glob here, as in the scan. Nothing can undo one —
    /// not a `.gitignore` negation, not `include` — exactly as `scan_dir`
    /// `continue`s on them before it evaluates any pattern set.
    ignore_dirs: BTreeSet<String>,
    /// Whether `ignore_dirs` prunes `build`, so that a `build` folder below
    /// `src/` it walks keeps only hand-written source, as the scan reads it
    /// (`codegraph_extract::engine::is_build_output_below_src`).
    build_output: bool,
    /// Whether `ignore_dirs` is the default list, whose `addons` is skipped
    /// only in a Godot project and whose directory globs apply, as the scan
    /// reads them (`codegraph_core::config::is_default_ignore_dirs`).
    default_readings: bool,
    /// The project's configured `ignore_paths` — the FIRST set of the NEGOTIABLE
    /// last-match-wins stream, ahead of `exclude` and `.gitignore`, mirroring the
    /// scan's `pattern_sets`. Matched with the SHARED whole-path matcher the scan
    /// uses, so a `res/values*` prefix matches `res/values/strings.xml` here
    /// exactly as it does in the scan.
    ignore_paths: Vec<String>,
    /// The root `.gitignore`, with `.git/info/exclude` read ahead of it — the
    /// NEGOTIABLE tail of the last-match-wins stream (`ignore_paths` and
    /// `exclude` first, it last, mirroring the scan), so a `!pattern` line here
    /// re-includes what an `ignore_paths`, `exclude`, or earlier line dropped.
    /// It is the scan's own git-rules matcher, so the two read every line
    /// identically.
    gitignore: RootGitignore,
    include: Vec<String>,
    exclude: Vec<String>,
    /// The addressed project's custom extension→language overrides, so a file the
    /// project declared as source is HANDLED by the watcher exactly as the scan
    /// indexes it. Empty by default (built-in detection only).
    extensions: Arc<ExtensionOverrides>,
}

impl WatchPolicy {
    pub fn new(root: impl AsRef<Path>) -> Self {
        let indexing = codegraph_core::config::IndexingConfig::default();
        Self::with_config(
            root,
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &[],
            &[],
        )
    }

    /// Like [`new`](Self::new) but threads the project's configured `ignore_dirs`,
    /// `ignore_paths`, `include`, and `exclude` scope into the watcher. The two
    /// ignore params are ordered by scan PRECEDENCE, not by kind: `ignore_dirs`
    /// mirrors the scan's structural prune and cannot be re-included, while
    /// `ignore_paths` opens the negotiable pattern stream a `.gitignore` negation
    /// or an `include` can still override. An explicit `exclude` always wins.
    pub fn with_config(
        root: impl AsRef<Path>,
        ignore_dirs: &[String],
        ignore_paths: &[String],
        include: &[String],
        exclude: &[String],
    ) -> Self {
        // Mirrors the upstream built-in ignore seed and root .gitignore merge from
        // `upstream extraction/index.ts:117-161,242-246`, split into the scan's
        // two tiers: the structural prune nothing can undo, then the negotiable
        // `.gitignore` stream whose negations can opt an excluded path back in.
        let root = root.as_ref().to_path_buf();
        let default_readings = codegraph_core::config::is_default_ignore_dirs(ignore_dirs);
        let ignore_dirs = ignore_dirs.iter().cloned().collect::<BTreeSet<_>>();
        let gitignore = RootGitignore::load(&root);
        Self {
            root,
            build_output: ignore_dirs.contains("build"),
            default_readings,
            ignore_dirs,
            ignore_paths: ignore_paths.to_vec(),
            gitignore,
            include: include.to_vec(),
            exclude: exclude.to_vec(),
            extensions: ExtensionOverrides::empty(),
        }
    }

    /// Adopt the addressed project's extension overrides, so
    /// [`should_handle_file`](Self::should_handle_file) treats a project-declared
    /// custom extension as source. Without this the policy uses built-in
    /// detection only, which is the zero-config behavior.
    #[must_use]
    pub fn with_extension_overrides(mut self, extensions: Arc<ExtensionOverrides>) -> Self {
        self.extensions = extensions;
        self
    }

    pub fn normalize_relative(&self, path: impl AsRef<Path>) -> Option<String> {
        let path = path.as_ref();
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.root).ok()?
        } else {
            path
        };
        // Only the exact form the scan stores (S1b-3): every component a plain
        // name, joined by `/`. A parent component anywhere, a root, and on
        // Linux and macOS a name holding a backslash are refused here, so
        // events, watch registration, new-directory walks and every sync
        // candidate stay inside the root. Stored rows pass unchanged, so a
        // removal still reaches them.
        codegraph_core::project_path::stored_relative(relative).ok()
    }

    pub fn should_handle_file(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative)
            && !self.is_ignored(relative, false)
            && detect_language_with(relative, &self.extensions)
                != codegraph_core::types::Language::Unknown
    }

    pub fn allows_file_path(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative) && !self.is_ignored(relative, false)
    }

    /// Whether `relative` is a Shopify theme marker a sync must hear of,
    /// ignored or not (W4-LIQ-01): a marker counts wherever it is, since it
    /// only tells a theme's JSON templates apart.
    pub fn may_mark_a_theme(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative)
            && codegraph_extract::embedded::shopify::is_shopify_theme_marker(relative)
    }

    /// Whether `relative` is a control file a resolver reads, or a Tauri
    /// config marker, which a sync must hear of though it is no source file
    /// (W5-06), ignored or not: the readers read it all the same.
    pub fn is_project_control_file(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative) && crate::control_inputs::is_control_file(relative)
    }

    /// Whether the directory `relative`, which this policy does not watch, is
    /// still watched (not below it) for a Shopify theme marker: a `config/` or
    /// `layout/` directory, in any case (W4-LIQ-01).
    pub fn watches_for_theme_markers(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative)
            && codegraph_extract::embedded::shopify::is_shopify_marker_folder(
                relative.rsplit('/').next().unwrap_or(relative),
            )
    }

    /// Whether the directory `relative`, which this policy does not watch, is
    /// still watched (not below it) for its `.git` file: a linked worktree
    /// nested in the project (`codegraph_core::config::is_linked_worktree_dir`),
    /// whose pointer's going brings it back into scope with no event of its
    /// files.
    pub fn watches_for_git_pointer(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative)
            && codegraph_core::config::is_linked_worktree_dir(&self.root.join(relative), relative)
    }

    /// The directory holding `relative` when it names a `.git` below the
    /// project root, in a directory whose parent is watched: one that is in
    /// scope unless its `.git` makes it a linked worktree
    /// (`codegraph_core::config::is_linked_worktree_dir`). A `.git` file that
    /// comes, goes or changes there moves the directory's files in or out of
    /// scope, though none of them changed.
    pub fn git_pointer_dir(&self, relative: &str) -> Option<String> {
        let (dir, name) = relative.rsplit_once('/')?;
        if name != ".git" || self.is_always_ignored(dir) {
            return None;
        }
        dir.rsplit_once('/')
            .is_none_or(|(parent, _)| self.should_watch_dir(parent))
            .then(|| dir.to_string())
    }

    pub fn should_watch_dir(&self, relative: &str) -> bool {
        !self.is_always_ignored(relative) && !self.is_ignored(relative, true)
    }

    fn is_always_ignored(&self, relative: &str) -> bool {
        // Same always-ignore rule as the upstream watcher for .git and every
        // CodeGraph data dir variant (`watcher.ts:427-436`).
        let top = relative.split('/').next().unwrap_or(relative);
        top == ".git" || top == ".codegraph" || top.starts_with(".codegraph-")
    }

    /// The watcher's counterpart to the scan's three-stage decision in
    /// `scan_project`/`scan_dir`, in the SAME order, so `sync`/watch keeps
    /// exactly the files `index --force` keeps.
    fn is_ignored(&self, relative: &str, is_dir: bool) -> bool {
        // 1. Structural prune. `scan_dir` `continue`s on an entry named in
        //    `ignore_dirs`, a directory or a file, before any pattern set or
        //    include runs, so neither a `.gitignore` negation nor `include`
        //    can resurface one here either.
        if self.matches_structural(relative, is_dir) {
            return true;
        }
        // 2. The negotiable last-match-wins stream, evaluated for EVERY path —
        //    which is what makes a configured `exclude` apply whether or not
        //    `include` is set.
        if !self.matches_negotiable(relative, is_dir) {
            return false;
        }
        // 3. Post-model include force-inclusion (#1063), mirroring
        //    `IncludeSet::forces`/`wants_descend`: a stream-ignored path returns
        //    iff `include` matches and no explicit `exclude` knocks it out.
        if self.include.is_empty() {
            return true;
        }
        if self.matches_exclude(relative) {
            return true;
        }
        let force = if is_dir {
            self.include
                .iter()
                .any(|pattern| include_touches_dir(relative, pattern))
        } else {
            self.include
                .iter()
                .any(|pattern| include_file_matches(relative, pattern))
        };
        !force
    }

    /// Whether `relative` is pruned by name, as the scan prunes each entry it
    /// meets by its whole name, at any depth, before it reads the entry's
    /// kind: a directory on it — `relative` itself when it is a directory,
    /// the ones above it when it is a file — named in `ignore_dirs` or the
    /// watch-only defaults, or a file whose own name is in `ignore_dirs`. A
    /// `build` directory that is a JVM package under a conventional source
    /// root is source, not output, so it is kept (#1642, mirroring
    /// `scan_dir`), and so is one below `src/` (upstream #2681), whose files
    /// the negotiable stream holds to hand-written source; a file named
    /// `build` is not, as in the scan. The default list's `addons` is
    /// skipped only beside a `project.godot`, read from the disk when asked
    /// (`codegraph_core::config::is_godot_addons_dir`), and the default list
    /// prunes the directories its globs match
    /// (`codegraph_core::config::is_default_ignore_dir_glob`), as the scan
    /// reads them. A linked worktree nested in the project is pruned whole
    /// (`codegraph_core::config::is_linked_worktree_dir`), its `.git` read
    /// from the disk when asked, as the scan reads it.
    fn matches_structural(&self, relative: &str, is_dir: bool) -> bool {
        let segments = relative
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();
        let directories = if is_dir {
            segments.len()
        } else {
            segments.len().saturating_sub(1)
        };
        let directory_pruned = (0..directories).any(|index| {
            let name = segments[index];
            let named = (self.ignore_dirs.contains(name)
                || WATCH_ONLY_DEFAULT_IGNORE_DIRS.contains(&name))
                && !(name == "build" && {
                    let dir = segments[..=index].join("/");
                    codegraph_core::config::is_jvm_source_build_dir(&dir)
                        || codegraph_core::config::is_build_dir_below_src(&dir)
                })
                && !self.is_first_party_addons(&segments, index);
            named
                || (self.default_readings
                    && codegraph_core::config::is_default_ignore_dir_glob(name))
                || {
                    let dir = segments[..=index].join("/");
                    codegraph_core::config::is_linked_worktree_dir(&self.root.join(&dir), &dir)
                }
        });
        directory_pruned
            || (!is_dir
                && segments.last().is_some_and(|name| {
                    self.ignore_dirs.contains(*name)
                        && !self.is_first_party_addons(&segments, segments.len() - 1)
                }))
    }

    /// Whether `segments[index]` is the default list's `addons` outside a
    /// Godot project: no `project.godot` in the directory holding it.
    fn is_first_party_addons(&self, segments: &[&str], index: usize) -> bool {
        self.default_readings
            && segments[index] == codegraph_core::config::GODOT_ADDONS_DIR
            && !codegraph_core::config::is_godot_addons_dir(
                &self.root.join(segments[..index].join("/")),
            )
    }

    /// The `addons` folder beside `relative` when it names a
    /// `project.godot` and the default list reads `addons` by it: the folder
    /// whose files move in or out of scope as the file comes or goes.
    pub fn godot_addons_beside(&self, relative: &str) -> Option<String> {
        if !self.default_readings
            || !self
                .ignore_dirs
                .contains(codegraph_core::config::GODOT_ADDONS_DIR)
        {
            return None;
        }
        let (dir, name) = relative.rsplit_once('/').unwrap_or(("", relative));
        (name == codegraph_core::config::GODOT_PROJECT_FILE).then(|| {
            if dir.is_empty() {
                codegraph_core::config::GODOT_ADDONS_DIR.to_string()
            } else {
                format!("{dir}/{}", codegraph_core::config::GODOT_ADDONS_DIR)
            }
        })
    }

    /// The watcher's port of the scan's `is_path_ignored` fold over its ordered
    /// `pattern_sets`: ONE accumulator, sets in order (`ignore_paths` →
    /// `exclude` → `.gitignore`), patterns within a set in order, and the LAST
    /// matching pattern decides. A leading `!` is therefore honored in EVERY
    /// set, not just `.gitignore` — `ignore_paths = ["gen/", "!gen/"]` keeps
    /// `gen/helper.ts` — and the set order is observable, so a `!` in `exclude`
    /// re-includes an `ignore_paths` match but not the reverse.
    ///
    /// Each set uses the scan's own matcher: the two CONFIG sets the SHARED
    /// whole-path [`codegraph_extract::include_exclude_pattern_matches`] (its
    /// trailing-`*` form is a whole-path prefix, so `res/values*` matches
    /// `res/values/strings.xml`), and `.gitignore` the SHARED git-rules
    /// [`RootGitignore`]. A `!` in a config set is stripped and then re-matched
    /// with that set's OWN matcher, mirroring how the scan strips then calls
    /// `pattern_matches`. The config sets are also matched WITHOUT `is_dir`,
    /// exactly as the scan feeds a bare `relative` to `is_path_ignored`; only
    /// the `.gitignore` verdict is `is_dir`-aware, and it walks the directories
    /// above `relative` the way the scan carries them down its walk. A file a
    /// build may have written into a `build` folder below `src/` is ignored
    /// after the stream, as the scan reads it.
    fn matches_negotiable(&self, relative: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for set in [&self.ignore_paths, &self.exclude] {
            for pattern in set {
                if let Some(negated) = pattern.strip_prefix('!') {
                    if codegraph_extract::include_exclude_pattern_matches(negated, relative) {
                        ignored = false;
                    }
                } else if codegraph_extract::include_exclude_pattern_matches(pattern, relative) {
                    ignored = true;
                }
            }
        }
        self.gitignore.verdict(relative, is_dir).unwrap_or(ignored)
            || (!is_dir
                && self.build_output
                && codegraph_extract::engine::is_build_output_below_src(relative, &self.gitignore))
    }

    /// The scan's `IncludeSet::forces`/`wants_descend` knockout check, which is a
    /// PLAIN any-match over the raw `exclude` patterns — no `!` stripping and no
    /// ordering, unlike the negotiable fold above. Keep it that way: a negated
    /// `exclude` entry already cleared `ignored` in the fold, so such a path
    /// never reaches the include stage at all.
    fn matches_exclude(&self, relative: &str) -> bool {
        self.exclude
            .iter()
            .any(|pattern| codegraph_extract::include_exclude_pattern_matches(pattern, relative))
    }
}

/// Whether an include `pattern` matches the FILE at root-relative `relative`
/// (watcher side, byte-identical to the engine's `include_file_matches`): a
/// `dir/**` (or bare `**`) matches every file under its prefix, and every other
/// form defers to the SHARED whole-path matcher `include_exclude_pattern_matches`,
/// so `gen*` matches `gen/helper.ts` here exactly as it does in the scan.
fn include_file_matches(relative: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern
        .strip_suffix("/**")
        .or_else(|| (pattern == "**").then_some(""))
    {
        return prefix.is_empty()
            || relative == prefix
            || relative.starts_with(&format!("{prefix}/"));
    }
    codegraph_extract::include_exclude_pattern_matches(pattern, relative)
}

/// Whether an include `pattern` matches, or is an ancestor of, the DIRECTORY
/// `relative` — so a gitignored ancestor of an included path is still watched
/// (watcher side, mirroring the engine's `include_touches_dir`). A bare-name
/// pattern matches at any depth, so it touches every dir.
fn include_touches_dir(relative: &str, pattern: &str) -> bool {
    if !pattern.contains('/') && !pattern.ends_with('*') {
        return true;
    }
    let stem = {
        let trimmed = pattern.trim_end_matches('/');
        match trimmed.split_once('*') {
            Some((prefix, _)) => prefix.trim_end_matches('/'),
            None => trimmed,
        }
    };
    if stem.is_empty() {
        return true;
    }
    relative == stem
        || relative.starts_with(&format!("{stem}/"))
        || stem.starts_with(&format!("{relative}/"))
}

/// Why a path cannot be a project root, if it cannot: the shared guard, or a
/// stand-in a test supplies so it never reads the real `HOME`.
type RootGuard<'a> = &'a dyn Fn(&Path) -> Option<Refused>;

pub fn watch_disabled_reason(project_root: impl AsRef<Path>, no_watch: bool) -> Option<String> {
    watch_disabled_reason_with(
        project_root.as_ref(),
        no_watch,
        &root_guard::indexable_root_refusal,
    )
}

fn watch_disabled_reason_with(
    project_root: &Path,
    no_watch: bool,
    guard: RootGuard<'_>,
) -> Option<String> {
    // Port of `upstream sync/watch-policy.ts:77-95`: explicit opt-out
    // wins, force-watch overrides auto detection, WSL /mnt drives are disabled.
    if no_watch || std::env::var(CODEGRAPH_NO_WATCH).as_deref() == Ok("1") {
        return Some("CODEGRAPH_NO_WATCH=1 is set".to_string());
    }
    // The refused-root guard sits BEFORE the FORCE_WATCH escape on purpose. A
    // single global MCP config (e.g. Kiro) launches `serve --mcp` with no
    // --path and the client's FIRST workspace root as CWD, which often
    // resolves to HOME; a recursive watch there walks every nested project's
    // node_modules/.venv and exhausts inotify. A folder above HOME is broader
    // still, and a credential folder is never a project. That holds
    // regardless of intent, so FORCE_WATCH (a WSL `/mnt/` escape) must NOT
    // re-enable any of them. Tool queries still serve off any existing index
    // the MCP layer opens; only the watcher stops. The decision is shared with
    // the daemon and catch-up guard ([`live_services_refusal_reason`]); the
    // watcher keeps its own "refusing to watch …" wording.
    if let Some(refused) = guard(project_root) {
        return Some(format!(
            "refusing to watch {}; launch with --path <project> or open the workspace as the working directory",
            refused_root(project_root, &refused)
        ));
    }
    if std::env::var("CODEGRAPH_FORCE_WATCH").as_deref() == Ok("1") {
        return None;
    }
    if codegraph_core::wsl::is_wsl_windows_drive(project_root) {
        return Some(
            "project is on a WSL2 /mnt/ drive, where recursive fs.watch is too slow to be reliable"
                .to_string(),
        );
    }
    None
}

/// Returns `Some(reason)` when `project_root` is too broad to run daemon
/// services (watcher, detached daemon, catch-up sync) against: the filesystem
/// root or exactly `$HOME`, as `codegraph_core::root_guard::too_broad_refusal`
/// decides. Returns `None` for any real project root, including projects
/// nested under `$HOME`.
///
/// The root is compared as spelled and as its real path, so `~/.`, a
/// user-supplied `/config/.` and a link to `$HOME` all count as `$HOME`.
///
/// [`live_services_refusal_reason`] refuses these roots with the same message
/// and refuses more; the background services use that one.
pub fn too_broad_root_reason(project_root: &Path) -> Option<String> {
    root_guard::too_broad_refusal(project_root)
        .map(|refused| services_refusal(project_root, &refused))
}

/// Returns `Some(reason)` when no background service may run against
/// `project_root`: no shared daemon, no watcher and no catch-up sync. That is
/// every root no index may be built in, as
/// `codegraph_core::root_guard::indexable_root_refusal` decides: the
/// filesystem root and `$HOME` (with [`too_broad_root_reason`]'s message), a
/// folder above `$HOME`, a Windows drive root under WSL, a system folder
/// itself, a credential folder in `$HOME` or anything below it, and on
/// Windows a network or device path. Returns `None` for any other project,
/// including the ones below `$HOME` and in the temporary directory.
///
/// This is the single source of truth shared by the watcher guard
/// ([`watch_disabled_reason`]), the daemon's startup and live-service guards,
/// and the CLI's serve paths.
pub fn live_services_refusal_reason(project_root: &Path) -> Option<String> {
    live_services_refusal_reason_with(project_root, &root_guard::indexable_root_refusal)
}

fn live_services_refusal_reason_with(project_root: &Path, guard: RootGuard<'_>) -> Option<String> {
    guard(project_root).map(|refused| services_refusal(project_root, &refused))
}

fn services_refusal(project_root: &Path, refused: &Refused) -> String {
    format!(
        "launched at {}; daemon, watcher, and catch-up are disabled — launch with --path <project> or open a project folder",
        refused_root(project_root, refused)
    )
}

/// What a refused root is and the path shown for it. The filesystem root and
/// `$HOME` show the root canonicalized leniently, as their messages always
/// have; the other refusals show the path as the guard spelled it, and the
/// form it was refused on, without asking the file system again (on Windows a
/// network path is never resolved).
fn refused_root(project_root: &Path, refused: &Refused) -> String {
    let what = match refused.kind {
        RootRefusal::FilesystemRoot => "the filesystem root",
        RootRefusal::HomeDirectory => "the home directory",
        RootRefusal::HomeAncestor => "a folder above the home directory",
        RootRefusal::WslDriveRoot => "a Windows drive root that WSL mounts",
        RootRefusal::SensitiveSystem => "a sensitive system directory",
        RootRefusal::SensitiveHome => "a sensitive directory",
        RootRefusal::NetworkPath => "a network or device path",
    };
    match (refused.kind, &refused.resolved) {
        (RootRefusal::FilesystemRoot | RootRefusal::HomeDirectory, _) => {
            format!("{what} ({})", canonicalize_lenient(project_root).display())
        }
        (_, Some(resolved)) => format!(
            "{what} ({}, which resolves to {})",
            refused.spelled.display(),
            resolved.display()
        ),
        (_, None) => format!("{what} ({})", refused.spelled.display()),
    }
}

fn canonicalize_lenient(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| path.components().collect::<PathBuf>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_env::{EnvGuard, env_guard};
    use codegraph_core::wsl::is_windows_drive_mount;
    use std::fs;

    #[test]
    fn watch_disabled_when_root_is_home() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("watch-policy-home");
        env.set(EnvGuard::home_key(), home.path());
        env.remove("CODEGRAPH_FORCE_WATCH");
        env.remove(CODEGRAPH_NO_WATCH);

        let reason = watch_disabled_reason(home.path(), false);
        assert!(reason.is_some(), "watching HOME must be disabled");
        assert!(reason.unwrap().contains("home directory"));
    }

    #[test]
    fn watch_disabled_for_home_even_with_force_watch() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("watch-policy-home-force");
        env.set(EnvGuard::home_key(), home.path());
        env.set("CODEGRAPH_FORCE_WATCH", "1");
        env.remove(CODEGRAPH_NO_WATCH);

        assert!(
            watch_disabled_reason(home.path(), false).is_some(),
            "CODEGRAPH_FORCE_WATCH must NOT re-enable a home walk"
        );
    }

    #[test]
    fn watch_disabled_when_root_is_filesystem_root() {
        let mut env = env_guard();
        env.remove("CODEGRAPH_FORCE_WATCH");
        env.remove(CODEGRAPH_NO_WATCH);

        let reason = watch_disabled_reason(Path::new("/"), false);
        assert!(reason.is_some(), "watching `/` must be disabled");
        assert!(reason.unwrap().contains("filesystem root"));
    }

    #[test]
    fn watch_allowed_for_normal_project_subdir() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("watch-policy-subdir-home");
        env.set(EnvGuard::home_key(), home.path());
        env.remove("CODEGRAPH_FORCE_WATCH");
        env.remove(CODEGRAPH_NO_WATCH);

        let project = home.path().join("workspace/proj");
        fs::create_dir_all(&project).unwrap();
        assert!(
            watch_disabled_reason(&project, false).is_none(),
            "a normal project subdir must be watchable"
        );
    }

    /// The kinds the shared guard refuses beyond `$HOME` and the filesystem
    /// root, with the words their messages use.
    const MORE_REFUSED: [(RootRefusal, &str); 5] = [
        (
            RootRefusal::HomeAncestor,
            "a folder above the home directory",
        ),
        (
            RootRefusal::WslDriveRoot,
            "a Windows drive root that WSL mounts",
        ),
        (RootRefusal::SensitiveSystem, "a sensitive system directory"),
        (RootRefusal::SensitiveHome, "a sensitive directory"),
        (RootRefusal::NetworkPath, "a network or device path"),
    ];

    fn refused(kind: RootRefusal, spelled: &Path, resolved: Option<&Path>) -> Refused {
        Refused {
            kind,
            spelled: spelled.to_path_buf(),
            resolved: resolved.map(Path::to_path_buf),
        }
    }

    #[test]
    fn every_root_the_guard_refuses_stays_unwatched_even_with_force_watch() {
        let mut env = env_guard();
        env.set("CODEGRAPH_FORCE_WATCH", "1");
        env.remove(CODEGRAPH_NO_WATCH);
        let root = crate::sync::tests::TestDir::new("watch-policy-refused");

        for (kind, what) in MORE_REFUSED {
            let refusal = refused(kind, root.path(), None);
            let reason = watch_disabled_reason_with(root.path(), false, &|_| Some(refusal.clone()));
            assert_eq!(
                reason,
                Some(format!(
                    "refusing to watch {what} ({}); launch with --path <project> or open the \
                     workspace as the working directory",
                    root.path().display()
                )),
                "{kind:?} must stop the watcher, FORCE_WATCH or not"
            );
        }
        assert_eq!(
            watch_disabled_reason_with(root.path(), false, &|_| None),
            None,
            "a root the guard lets through is watched"
        );
    }

    #[test]
    fn live_services_refusal_keeps_the_too_broad_words_and_names_the_rest() {
        let root = crate::sync::tests::TestDir::new("live-services-refused");
        let shown = canonicalize_lenient(root.path());
        let tail = "daemon, watcher, and catch-up are disabled — launch with --path <project> or \
                    open a project folder";
        for (kind, what) in [
            (RootRefusal::FilesystemRoot, "the filesystem root"),
            (RootRefusal::HomeDirectory, "the home directory"),
        ] {
            let refusal = refused(kind, Path::new("spelled"), None);
            assert_eq!(
                live_services_refusal_reason_with(root.path(), &|_| Some(refusal.clone())),
                Some(format!("launched at {what} ({}); {tail}", shown.display())),
                "{kind:?} keeps the message too_broad_root_reason always gave"
            );
        }
        let link = root.path().join("link");
        let target = root.path().join("target");
        for (kind, what) in MORE_REFUSED {
            let refusal = refused(kind, &link, None);
            assert_eq!(
                live_services_refusal_reason_with(&link, &|_| Some(refusal.clone())),
                Some(format!("launched at {what} ({}); {tail}", link.display())),
            );
            let refusal = refused(kind, &link, Some(&target));
            assert_eq!(
                live_services_refusal_reason_with(&link, &|_| Some(refusal.clone())),
                Some(format!(
                    "launched at {what} ({}, which resolves to {}); {tail}",
                    link.display(),
                    target.display()
                )),
            );
        }
        assert_eq!(
            live_services_refusal_reason_with(root.path(), &|_| None),
            None
        );
    }

    /// A folder the shared guard refuses whatever `HOME` is: a system folder
    /// on Unix (`/proc`, where nothing can be created), a UNC path on Windows.
    #[cfg(unix)]
    const REFUSED_WHATEVER_HOME_IS: &str = "/proc";
    #[cfg(windows)]
    const REFUSED_WHATEVER_HOME_IS: &str = r"\\127.0.0.1\cg-no-such-share\cg-unc-probe";

    /// The watcher and the services use the shared guard itself, not only the
    /// too-broad check. `HOME` is neither changed nor needed.
    #[test]
    fn the_watcher_and_the_services_use_the_shared_guard() {
        let mut env = env_guard();
        env.set("CODEGRAPH_FORCE_WATCH", "1");
        env.remove(CODEGRAPH_NO_WATCH);
        let refused = Path::new(REFUSED_WHATEVER_HOME_IS);

        let watch = watch_disabled_reason(refused, false);
        assert!(
            watch
                .as_deref()
                .is_some_and(|reason| reason.starts_with("refusing to watch ")),
            "{refused:?} was not refused a watcher: {watch:?}"
        );
        let services = live_services_refusal_reason(refused);
        assert!(
            services
                .as_deref()
                .is_some_and(|reason| reason.starts_with("launched at ")),
            "{refused:?} was not refused live services: {services:?}"
        );
    }

    #[test]
    fn gitignore_negation_reincludes_a_gitignored_dir_but_not_a_structural_skip() {
        // A `.gitignore` negation is part of the NEGOTIABLE last-match-wins
        // stream, so it flips back what an earlier `.gitignore` line dropped. It
        // can NOT resurface a configured `ignore_dirs` entry (`vendor`,
        // `node_modules`): `scan_dir` prunes those before any pattern set runs,
        // so the watcher must prune them too.
        let dir = crate::sync::tests::TestDir::new("watch-policy-negation");
        fs::write(
            dir.path().join(".gitignore"),
            "Tools/\n!Tools/\n!vendor/\n!node_modules/\n",
        )
        .unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert!(policy.should_handle_file("Tools/first_party.ts"));
        assert!(!policy.should_handle_file("vendor/first_party.ts"));
        assert!(!policy.should_handle_file("node_modules/pkg/index.ts"));
    }

    #[test]
    fn nested_ignore_dirs_are_pruned() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-nested");
        let policy = WatchPolicy::new(dir.path());
        assert!(!policy.should_watch_dir("workspace/app/node_modules"));
        assert!(!policy.should_watch_dir("a/b/.venv"));
        assert!(!policy.should_watch_dir("x/y/__pycache__"));
        assert!(!policy.should_watch_dir("examples/demo/node_modules/.pnpm/vue-demi/node_modules"));
        assert!(policy.should_watch_dir("src/components"));
    }

    #[test]
    fn default_godot_dirs_are_ignored_without_gitignore() {
        // Given: a Godot project (its `project.godot` beside `addons/`) with no
        // `.gitignore`, so only the default policy applies.
        let dir = crate::sync::tests::TestDir::new("watch-policy-godot-defaults");
        assert!(!dir.path().join(".gitignore").exists());
        std::fs::write(dir.path().join("project.godot"), "config_version=5\n").unwrap();

        // When: the watcher evaluates Godot noise and normal business paths.
        let policy = WatchPolicy::new(dir.path());

        // Then: both Godot noise trees are pruned, while normal source stays watched.
        assert!(!policy.should_watch_dir(".godot"));
        assert!(!policy.should_handle_file(".godot/cache_junk.gd"));
        assert!(!policy.should_watch_dir("addons"));
        assert!(!policy.should_handle_file("addons/vendor_plugin/plugin.gd"));
        assert!(policy.should_watch_dir("src/gameplay"));
        assert!(policy.should_handle_file("src/gameplay/player.gd"));
    }

    /// A `.git` below the root names the directory holding it, unless that
    /// directory's parent is pruned or it is the index's own; a nested
    /// linked worktree, pruned, is still watched for its `.git`.
    #[test]
    fn a_nested_git_pointer_names_its_directory() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-git-pointer");
        std::fs::create_dir_all(dir.path().join("wt")).unwrap();
        std::fs::write(
            dir.path().join("wt/.git"),
            format!("gitdir: {}/.git/worktrees/wt\n", dir.path().display()),
        )
        .unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert_eq!(policy.git_pointer_dir("wt/.git").as_deref(), Some("wt"));
        assert_eq!(policy.git_pointer_dir("a/b/.git").as_deref(), Some("a/b"));
        for relative in [
            ".git",
            "wt/.gitignore",
            "wt/src/.git",
            "node_modules/pkg/.git",
            ".codegraph/x/.git",
        ] {
            assert_eq!(policy.git_pointer_dir(relative), None, "{relative}");
        }
        assert!(!policy.should_watch_dir("wt"));
        assert!(policy.watches_for_git_pointer("wt"));
        assert!(!policy.watches_for_git_pointer("node_modules"));
    }

    #[test]
    fn with_config_include_does_not_reinclude_configured_ignore_dir() {
        // Given: a Godot project with no `.gitignore`, the default ignored dirs,
        // and a first-party addon explicitly included by config.
        let dir = crate::sync::tests::TestDir::new("watch-policy-addons-include");
        assert!(!dir.path().join(".gitignore").exists());
        std::fs::write(dir.path().join("project.godot"), "config_version=5\n").unwrap();
        let indexing = codegraph_core::config::IndexingConfig::default();
        let include = ["addons/first_party/**".to_string()];
        let included = WatchPolicy::with_config(
            dir.path(),
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &include,
            &[],
        );

        // When/Then: configured ignored dirs are structural scan skips, so include
        // cannot resurface the directory or any source file below it.
        assert!(!included.should_watch_dir("addons"));
        assert!(!included.should_watch_dir("addons/first_party"));
        assert!(!included.should_handle_file("addons/first_party/tool.gd"));
        assert!(!included.should_handle_file("addons/vendor_plugin/plugin.gd"));
    }

    #[test]
    fn configured_ignore_dirs_override_reincludes_addons() {
        // Given: the project drops `addons` from its configured ignore dirs while
        // retaining `.godot`, mirroring the scan-side override contract.
        let dir = crate::sync::tests::TestDir::new("watch-policy-addons-override");
        assert!(!dir.path().join(".gitignore").exists());
        let indexing = codegraph_core::config::IndexingConfig::default();
        let mut ignore_dirs = indexing.ignore_dirs.clone();
        ignore_dirs.retain(|entry| entry != "addons");

        // When: the watcher builds its policy from that project's configured list.
        let policy =
            WatchPolicy::with_config(dir.path(), &ignore_dirs, &indexing.ignore_paths, &[], &[]);

        // Then: first-party addons are watched, while the retained Godot cache skip
        // remains structurally ignored.
        assert!(policy.should_watch_dir("addons"));
        assert!(policy.should_watch_dir("addons/first_party"));
        assert!(policy.should_handle_file("addons/first_party/tool.gd"));
        assert!(!policy.should_watch_dir(".godot"));
        assert!(!policy.should_handle_file(".godot/cache_junk.gd"));
    }

    #[test]
    fn partial_segment_names_are_not_false_positives() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-partial");
        let policy = WatchPolicy::new(dir.path());
        assert!(policy.should_watch_dir("a/mynode_modules"));
        assert!(policy.should_watch_dir("node_modules_old"));
        assert!(policy.should_watch_dir("a/mynode_modules/b"));
    }

    /// `ignore_dirs` entries and the watch-only defaults are directory NAMES,
    /// compared whole with each directory on a path, as the scan's
    /// `prunes_by_name` compares them: a name prunes its directory at any
    /// depth and a partial name never does. An entry holding a `/` names no
    /// directory and one holding a `*` is no glob, so the scan indexes the
    /// directories they seem to name, and the watcher must watch them. The
    /// scan prunes an entry by name before it reads the entry's kind, so an
    /// entry also skips a file whose own whole name it is, a file named
    /// `build` under a JVM source root too: that exception is for
    /// directories. A watch-only default never skips a file the scan keeps.
    #[test]
    fn structural_ignores_match_whole_directory_names() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-whole-names");
        let entries = [
            "dist",
            "build",
            "a/b",
            "/gen",
            "out/",
            "cmake-build-*",
            "*.egg-info",
            "gen.ts",
        ]
        .map(str::to_string);
        let policy = WatchPolicy::with_config(dir.path(), &entries, &[], &[], &[]);
        let mut wrong = Vec::new();
        for pruned in [
            "dist",
            "pkg/dist",
            "x/y/dist",
            "dist/sub",
            "app/build",
            "x/.cache",
        ] {
            if policy.should_watch_dir(pruned) {
                wrong.push(format!(
                    "{pruned}: watched, but it is or is below a listed name"
                ));
            }
        }
        for watched in [
            "distro",
            "pkg/dist-old",
            "a",
            "a/b",
            "x/a/b",
            "a/b/c",
            "gen",
            "pkg/gen",
            "out",
            "cmake-build-debug",
            "foo.egg-info",
            "bazel-out",
            "x/.cache-old",
            "src/main/java/com/acme/build",
        ] {
            if !policy.should_watch_dir(watched) {
                wrong.push(format!(
                    "{watched}: pruned, but no directory on it is a listed name"
                ));
            }
        }
        for (file, handled) in [
            ("pkg/dist/w.ts", false),
            ("a/b/x.ts", true),
            ("x/a/b/y.ts", true),
            ("gen/g.ts", true),
            ("cmake-build-debug/g.cpp", true),
            ("foo.egg-info/p.py", true),
            ("gen.ts", false),
            ("src/gen.ts", false),
            ("src/gen.tsx", true),
        ] {
            if policy.should_handle_file(file) != handled {
                wrong.push(format!("{file}: handled={}, want {handled}", !handled));
            }
        }
        // With no pattern set, a file of any extension is allowed iff no
        // name prunes it.
        for (file, allowed) in [
            ("src/dist", false),
            ("src/main/java/com/acme/build", false),
            ("x/.cache", true),
            ("x/a/b", true),
        ] {
            if policy.allows_file_path(file) != allowed {
                wrong.push(format!("{file}: allowed={}, want {allowed}", !allowed));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn multi_segment_dir_rule_matches_on_boundaries() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-multiseg");
        fs::write(dir.path().join(".gitignore"), "a/b/\n").unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert!(!policy.should_watch_dir("a/b"));
        // An inner `/` anchors the rule to the root, in git and in the scan.
        assert!(policy.should_watch_dir("x/a/b"));
        assert!(!policy.should_watch_dir("a/b/c"));
        assert!(policy.should_watch_dir("a/bb"));
        assert!(policy.should_watch_dir("za/b"));
    }

    #[test]
    fn too_broad_reason_flags_home_and_filesystem_root_but_not_nested_project() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("too-broad-home");
        env.set(EnvGuard::home_key(), home.path());

        assert!(
            too_broad_root_reason(home.path()).is_some(),
            "$HOME must be too broad"
        );
        assert!(
            too_broad_root_reason(Path::new("/")).is_some(),
            "the filesystem root must be too broad"
        );

        let nested = home.path().join("workspace/ProdDir/AI/codegraph-rust");
        fs::create_dir_all(&nested).unwrap();
        assert!(
            too_broad_root_reason(&nested).is_none(),
            "a project nested under $HOME must NOT be too broad"
        );
    }

    #[test]
    fn too_broad_reason_normalizes_trailing_dot_to_home() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("too-broad-home-dot");
        env.set(EnvGuard::home_key(), home.path());

        let with_dot = home.path().join(".");
        assert!(
            too_broad_root_reason(&with_dot).is_some(),
            "`$HOME/.` must normalize to `$HOME` and be too broad"
        );
    }

    #[test]
    fn watch_disabled_when_root_is_home_with_trailing_dot() {
        let mut env = env_guard();
        let home = crate::sync::tests::TestDir::new("watch-policy-home-dot");
        env.set(EnvGuard::home_key(), home.path());
        env.remove("CODEGRAPH_FORCE_WATCH");
        env.remove(CODEGRAPH_NO_WATCH);

        let with_dot = home.path().join(".");
        assert!(
            watch_disabled_reason(&with_dot, false).is_some(),
            "`$HOME/.` must normalize to `$HOME` and be disabled"
        );
    }

    #[test]
    fn watch_disabled_when_no_watch_flag_is_set() {
        let mut env = env_guard();
        let project = crate::sync::tests::TestDir::new("watch-policy-flag");
        env.remove(CODEGRAPH_NO_WATCH);

        // The explicit `no_watch` parameter wins even for a normal project dir.
        let reason = watch_disabled_reason(project.path(), true);
        assert_eq!(reason.as_deref(), Some("CODEGRAPH_NO_WATCH=1 is set"));
    }

    #[test]
    fn watch_disabled_when_no_watch_env_is_set() {
        let mut env = env_guard();
        let project = crate::sync::tests::TestDir::new("watch-policy-env");
        env.set(CODEGRAPH_NO_WATCH, "1");

        let reason = watch_disabled_reason(project.path(), false);
        assert_eq!(reason.as_deref(), Some("CODEGRAPH_NO_WATCH=1 is set"));
    }

    #[test]
    fn gitignore_comments_and_blank_lines_are_skipped() {
        // A .gitignore with comments and blank lines contributes only real rules.
        let dir = crate::sync::tests::TestDir::new("watch-policy-comments");
        fs::write(
            dir.path().join(".gitignore"),
            "# a comment line\n\n   \nbuildcache/\n",
        )
        .unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert!(
            !policy.should_watch_dir("buildcache"),
            "the single real rule from .gitignore is honored"
        );
        assert!(
            policy.should_watch_dir("src"),
            "commented/blank lines add no spurious rules"
        );
    }

    #[test]
    fn star_glob_rule_matches_on_basename_prefix_and_suffix() {
        // A slash-less `.gitignore` glob like `*.log` or `tmp*` matches a
        // file's name at any depth, by git's rules as the scan reads them
        // (the shared `RootGitignore`), while a file it does not name stays.
        let dir = crate::sync::tests::TestDir::new("watch-policy-glob");
        fs::write(dir.path().join(".gitignore"), "*.log\ntmp*\n").unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert!(!policy.allows_file_path("build.log"));
        assert!(!policy.allows_file_path("logs/server.log"));
        assert!(!policy.allows_file_path("tmpfile"));
        assert!(policy.allows_file_path("src/app.ts"));
    }

    #[test]
    fn exact_file_rule_matches_root_and_nested_suffix() {
        // A gitignore rule without a trailing slash matches the exact relative
        // path AND any `/name` suffix, but not a partial-segment name.
        let dir = crate::sync::tests::TestDir::new("watch-policy-exact");
        fs::write(dir.path().join(".gitignore"), "secret.env\n").unwrap();
        let policy = WatchPolicy::new(dir.path());
        assert!(!policy.allows_file_path("secret.env"));
        assert!(!policy.allows_file_path("config/secret.env"));
        assert!(policy.allows_file_path("secret.env.example"));
    }

    #[test]
    fn always_ignored_covers_git_codegraph_and_variants() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-always");
        let policy = WatchPolicy::new(dir.path());
        assert!(!policy.should_watch_dir(".git"));
        assert!(!policy.should_watch_dir(".git/objects"));
        assert!(!policy.should_watch_dir(".codegraph"));
        assert!(!policy.should_watch_dir(".codegraph-daemon"));
        assert!(!policy.allows_file_path(".codegraph/codegraph.db"));
    }

    #[test]
    fn normalize_relative_rejects_root_and_escaping_paths() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-normalize");
        let policy = WatchPolicy::new(dir.path());
        // unix-absolute-path semantics: on Windows `/etc/passwd` is NOT absolute,
        // so normalize_relative treats it as relative instead of rejecting it.
        #[cfg(unix)]
        assert_eq!(policy.normalize_relative("/etc/passwd"), None);
        // The root itself normalizes to empty/".", which is rejected.
        assert_eq!(policy.normalize_relative(dir.path()), None);
        // A relative source file under the root normalizes cleanly.
        assert_eq!(
            policy.normalize_relative("src/app.ts").as_deref(),
            Some("src/app.ts")
        );
    }

    /// An event path whose name the index cannot store as it is gives no
    /// project path, whether it names the file under the root or relative to
    /// it: a parent component anywhere, and on Linux and macOS a backslash,
    /// which is an ordinary byte of a name there.
    #[test]
    fn normalize_relative_refuses_paths_the_index_cannot_store() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-unstorable");
        let policy = WatchPolicy::new(dir.path());
        let mut decoys = vec!["/etc/passwd".to_string(), "a/../../x".to_string()];
        if cfg!(unix) {
            decoys.extend(
                ["..\\x", "a\\..\\..\\x", ".\\x", "\\abs\\x"]
                    .into_iter()
                    .map(str::to_string),
            );
        }
        let mut accepted = Vec::new();
        for decoy in &decoys {
            let joined = dir.path().join(decoy);
            for path in [Path::new(decoy), joined.as_path()] {
                if let Some(relative) = policy.normalize_relative(path) {
                    accepted.push(format!("{} -> {relative}", path.display()));
                }
            }
        }
        assert!(
            accepted.is_empty(),
            "event paths the index cannot store: {accepted:#?}"
        );
        assert_eq!(
            policy.normalize_relative("src/app.ts").as_deref(),
            Some("src/app.ts")
        );
    }

    #[test]
    fn normalize_relative_collapses_inner_dots() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-inner-dots");
        let policy = WatchPolicy::new(dir.path());
        assert_eq!(policy.normalize_relative("a/./b").as_deref(), Some("a/b"));
        assert_eq!(policy.normalize_relative("a/b/c").as_deref(), Some("a/b/c"));
    }

    #[test]
    fn with_config_include_watches_gitignored_path_but_not_builtin_skip() {
        // #1063: an included gitignored dir is watched and its files handled,
        // while a built-in skip named in include stays pruned and an explicit
        // exclude still wins.
        let dir = crate::sync::tests::TestDir::new("watch-policy-include");
        fs::write(dir.path().join(".gitignore"), "Tools/\nLocal/\n").unwrap();
        let indexing = codegraph_core::config::IndexingConfig::default();
        let policy = WatchPolicy::with_config(
            dir.path(),
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &["Tools/".to_string(), "Local/ts/app.ts".to_string()],
            &[],
        );

        // An included gitignored dir (and a file under it) is now watched/handled.
        assert!(policy.should_watch_dir("Tools"));
        assert!(policy.should_handle_file("Tools/helper.ts"));
        // A file include under a gitignored ancestor: the ancestor is watched and
        // the file handled, but a non-included sibling stays ignored.
        assert!(policy.should_watch_dir("Local"));
        assert!(policy.should_watch_dir("Local/ts"));
        assert!(policy.should_handle_file("Local/ts/app.ts"));
        assert!(!policy.should_handle_file("Local/ts/other.ts"));
        // A built-in skip is NEVER re-watched, even if named in include.
        let builtin = WatchPolicy::with_config(
            dir.path(),
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &["node_modules/".to_string()],
            &[],
        );
        assert!(!builtin.should_watch_dir("node_modules"));
        assert!(!builtin.should_handle_file("node_modules/pkg/index.ts"));
        // An explicit exclude wins over include.
        let excluded = WatchPolicy::with_config(
            dir.path(),
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &["Tools/".to_string()],
            &["Tools/".to_string()],
        );
        assert!(!excluded.should_watch_dir("Tools"));
        assert!(!excluded.should_handle_file("Tools/helper.ts"));
    }

    #[test]
    fn empty_include_leaves_policy_byte_identical() {
        // #1063: WatchPolicy::new equals with_config using the default ignore dirs
        // and empty include/exclude; an empty include adds no force-inclusion, so
        // it changes no policy decision. It does NOT disable the `exclude` tier —
        // that is evaluated for every path (see
        // `configured_exclude_applies_with_empty_include` in tests/).
        let dir = crate::sync::tests::TestDir::new("watch-policy-include-empty");
        fs::write(dir.path().join(".gitignore"), "vendor/\n").unwrap();
        let indexing = codegraph_core::config::IndexingConfig::default();
        let policy = WatchPolicy::with_config(
            dir.path(),
            &indexing.ignore_dirs,
            &indexing.ignore_paths,
            &[],
            &[],
        );
        assert!(!policy.should_watch_dir("vendor"));
        assert!(!policy.should_handle_file("vendor/dep.ts"));
        assert!(!policy.should_watch_dir("node_modules"));
        assert!(policy.should_watch_dir("src"));
        assert!(policy.should_handle_file("src/app.ts"));
    }

    #[test]
    fn jvm_packages_named_build_are_watched_like_the_scan_indexes_them() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-jvm-build");
        let policy = WatchPolicy::new(dir.path());
        assert!(policy.should_watch_dir("src/main/java/com/acme/build"));
        assert!(policy.should_handle_file("src/main/java/com/acme/build/Builder.java"));
        assert!(policy.should_handle_file("app/src/test/kotlin/build/BuildTest.kt"));
        assert!(!policy.should_watch_dir("build"));
        assert!(!policy.should_watch_dir("app/build"));
        assert!(!policy.should_handle_file("app/build/classes/Out.java"));
        assert!(!policy.should_handle_file("src/main/resources/build/Res.java"));
        assert!(!policy.should_handle_file("src/main/java/build/node_modules/dep.js"));
    }

    #[test]
    fn should_handle_file_requires_known_language() {
        let dir = crate::sync::tests::TestDir::new("watch-policy-handle");
        let policy = WatchPolicy::new(dir.path());
        // A source extension is handled; a non-source file is allowed but not
        // handled (it has no known language).
        assert!(policy.should_handle_file("src/app.ts"));
        assert!(!policy.should_handle_file("README.md"));
        assert!(policy.allows_file_path("README.md"));
    }

    #[test]
    fn force_watch_re_enables_a_wsl_drive_mount_path() {
        let mut env = env_guard();
        let project = crate::sync::tests::TestDir::new("watch-policy-force");
        env.set(EnvGuard::home_key(), project.path());
        env.remove(CODEGRAPH_NO_WATCH);
        env.set("CODEGRAPH_FORCE_WATCH", "1");

        // A normal (non-home, non-root) project with FORCE_WATCH set returns
        // None — the force escape short-circuits the WSL/mount check below it.
        let nested = project.path().join("workspace/proj");
        fs::create_dir_all(&nested).unwrap();
        assert!(
            watch_disabled_reason(&nested, false).is_none(),
            "FORCE_WATCH must re-enable a normal project directory"
        );
    }

    #[test]
    fn is_windows_drive_mount_recognizes_mnt_drive_paths() {
        // The `/mnt/<letter>` shape is a WSL Windows-drive mount; other paths
        // (missing letter, multi-char, non-mnt root) are not.
        assert!(is_windows_drive_mount(Path::new("/mnt/c")));
        assert!(is_windows_drive_mount(Path::new("/mnt/d/project")));
        assert!(!is_windows_drive_mount(Path::new("/mnt/abc/project")));
        assert!(!is_windows_drive_mount(Path::new("/home/user/project")));
        assert!(!is_windows_drive_mount(Path::new("/mnt")));
    }
}
