//! Which git repository a folder a call names lies in, below the index root
//! that answers the call, and what an answer says when that index belongs to
//! another git worktree (upstream `sync/worktree.ts`, #155, #1031, #2110,
//! #3067).
//!
//! The classification reads fixed `.git` names only and runs no git: `PATH`
//! and a repository's own configuration decide what git does, and git need
//! not be installed.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// An index that belongs to another git working tree answers a call whose
/// folder is in a linked worktree of that tree's repository, and the index
/// holds none of the worktree's files: the answer reflects the other tree's
/// code, often another branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeIndexMismatch {
    /// The linked worktree the call's folder is in, as its real path (on
    /// Windows without the `\\?\` prefix).
    pub worktree_root: PathBuf,
    /// The index root that answers, as its real path (on Windows without the
    /// `\\?\` prefix).
    pub index_root: PathBuf,
}

/// Who reads a worktree warning: a person at the CLI is told to build a
/// worktree-local index; an agent is told the user can, because indexing is
/// the user's decision and the server instructions tell the agent not to run
/// `codegraph init` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader {
    User,
    Agent,
}

fn worktree_index_advice(reader: Reader) -> &'static str {
    match reader {
        Reader::Agent => {
            "The user can run \"codegraph init\" in this worktree for a worktree-local index."
        }
        Reader::User => "Run \"codegraph init\" in this worktree for a worktree-local index.",
    }
}

/// The warning `codegraph status` prints for the user and
/// `codegraph_status` shows in the agent's words.
#[must_use]
pub fn worktree_mismatch_warning(mismatch: &WorktreeIndexMismatch, reader: Reader) -> String {
    format!(
        "This CodeGraph index belongs to a different git working tree.\n  Running in: {}\n  Index from: {}\nResults reflect that tree's code (often a different branch), not this worktree \u{2014} symbols changed only here are missing. {}",
        mismatch.worktree_root.display(),
        mismatch.index_root.display(),
        worktree_index_advice(reader)
    )
}

/// The one line a read tool's answer starts with. Its reader is an agent,
/// through MCP, the prompt hook or the CLI's `explore` and `node`.
#[must_use]
pub fn worktree_mismatch_notice(mismatch: &WorktreeIndexMismatch) -> String {
    format!(
        "\u{26a0} CodeGraph results below come from a different git worktree ({}), not where you're working ({}) \u{2014} they may reflect another branch, and symbols changed only here are missing. {}",
        mismatch.index_root.display(),
        mismatch.worktree_root.display(),
        worktree_index_advice(Reader::Agent)
    )
}

/// The mismatch a call reports when its folder is in a linked worktree below
/// `index_root` whose files the index does not hold: `holds` answers that for
/// the worktree's prefix. `None` for any other boundary, and when the index
/// holds the worktree's files or cannot say. Indexing skips a nested worktree
/// whose `gitdir:` runs through `.git/worktrees/` whatever the ignore
/// settings, so the index holds one only when it was made another way, such
/// as with `--separate-git-dir`, and the main checkout does not ignore it.
pub fn borrowed_worktree<E>(
    boundary: &GitBoundary,
    index_root: &Path,
    holds: impl FnOnce(&str) -> Result<bool, E>,
) -> Option<WorktreeIndexMismatch> {
    let GitBoundary::LinkedWorktree { root, prefix } = boundary else {
        return None;
    };
    match holds(prefix) {
        Ok(false) => Some(WorktreeIndexMismatch {
            worktree_root: plain(root.clone()),
            index_root: plain(
                fs::canonicalize(index_root).unwrap_or_else(|_| index_root.to_path_buf()),
            ),
        }),
        Ok(true) | Err(_) => None,
    }
}

/// The most of a `.git` file the classification reads: a gitfile holds one
/// `gitdir:` line.
const GITFILE_MAX_BYTES: u64 = 4096;

/// The git repository a folder a call names lies in, when that repository is
/// below the index root answering the call. Decided from fixed `.git` names
/// alone: no git runs, and nothing a `.git` file names is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitBoundary {
    /// The folder is in the index root's own working tree, or nothing below
    /// the index root says otherwise.
    None,
    /// The folder is in a git repository of its own below the index root:
    /// an embedded clone (`.git` is a directory), a submodule or any other
    /// gitfile that names a repository not the index root's, or a `.git` this
    /// classification does not read (a link, an unreadable or oversized
    /// entry). The index may or may not hold its files.
    NestedRepository {
        /// The nested repository's working-tree root, as its real path.
        root: PathBuf,
        /// `root` relative to the index root's real path, with `/`: the prefix
        /// its files carry in that index.
        prefix: String,
    },
    /// The folder is in a linked worktree of the index root's own repository:
    /// its `.git` file names `<the index root's git directory>/worktrees/<name>`.
    LinkedWorktree {
        /// The worktree's root, as its real path.
        root: PathBuf,
        /// `root` relative to the index root's real path, with `/`.
        prefix: String,
    },
}

/// Classify the folders from `start` up to, not including, `index_root`, the
/// index root a call reached by walking up from `start`, by their `.git`
/// entries, innermost first.
///
/// `start` may be a path that does not exist: its nearest existing folder is
/// classified. Both ends are compared by their real paths, so the prefix
/// matches the spelling the index stored. A `start` that is the index root, or
/// not inside it, is [`GitBoundary::None`]. Each `.git` is asked about with
/// `lstat` only; a regular one is read, never through a link and only when it
/// holds at most 4 KiB, and its `gitdir:` line is compared as a string. The
/// index root's own `.git` is read the same way to learn its git directory.
#[must_use]
pub fn git_boundary_below(start: &Path, index_root: &Path) -> GitBoundary {
    let Some(start) = nearest_directory(start) else {
        return GitBoundary::None;
    };
    let (Ok(start), Ok(root)) = (fs::canonicalize(start), fs::canonicalize(index_root)) else {
        return GitBoundary::None;
    };
    // Compared by key, so two spellings of one folder are one folder.
    let root_key = path_key(&root);
    let start_key = path_key(&start);
    if start_key.len() <= root_key.len() || !start_key.starts_with(&root_key) {
        return GitBoundary::None;
    }
    let root_depth = root.components().count();
    let root_git_dir = git_dir_of_root(&root, &root_key);
    let mut dir = start;
    while dir.components().count() > root_depth {
        let found = match git_entry(&dir.join(".git")) {
            GitEntry::Missing => None,
            GitEntry::Gitfile(text) => {
                let worktree = root_git_dir
                    .as_deref()
                    .is_some_and(|git_dir| names_worktree_of(&text, &path_key(&dir), git_dir));
                Some(worktree)
            }
            GitEntry::Other => Some(false),
        };
        if let Some(worktree) = found {
            let prefix = relative_prefix(&dir, root_depth);
            return if worktree {
                GitBoundary::LinkedWorktree { root: dir, prefix }
            } else {
                GitBoundary::NestedRepository { root: dir, prefix }
            };
        }
        if !dir.pop() {
            break;
        }
    }
    GitBoundary::None
}

/// `path`, or its nearest lexical ancestor that is a directory.
fn nearest_directory(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|candidate| !candidate.as_os_str().is_empty() && candidate.is_dir())
}

/// What a `.git` entry is, never what a link names.
enum GitEntry {
    Missing,
    /// A regular file of at most 4 KiB, read without following a link.
    Gitfile(String),
    /// A directory, a link, an oversized or unreadable entry, anything else.
    Other,
}

fn git_entry(git: &Path) -> GitEntry {
    match fs::symlink_metadata(git) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => GitEntry::Missing,
        Ok(metadata) if metadata.file_type().is_file() => {
            match codegraph_core::source_file::read_regular_file_nofollow(git, GITFILE_MAX_BYTES) {
                Ok(bytes) => GitEntry::Gitfile(String::from_utf8_lossy(&bytes).into_owned()),
                Err(_) => GitEntry::Other,
            }
        }
        _ => GitEntry::Other,
    }
}

/// The index root's git directory as a key: `<root>/.git` when that is a
/// directory, or what its gitfile names: a `--separate-git-dir` checkout's
/// git directory, or for a root that is itself a linked worktree
/// ([`names_worktree_admin_dir`]) the common directory above its
/// `worktrees/<name>`. `None` when the root has no `.git` this reads.
fn git_dir_of_root(root: &Path, root_key: &[String]) -> Option<Vec<String>> {
    match git_entry(&root.join(".git")) {
        GitEntry::Missing => None,
        GitEntry::Gitfile(text) => {
            let mut git_dir = gitdir_key(&text, root_key)?;
            if names_worktree_admin_dir(&git_dir) {
                git_dir.truncate(git_dir.len() - 2);
            }
            Some(git_dir)
        }
        GitEntry::Other => {
            // A directory (or something this does not read: a link). Only a
            // real directory is the root's git directory.
            let metadata = fs::symlink_metadata(root.join(".git")).ok()?;
            metadata.file_type().is_dir().then(|| {
                let mut key = root_key.to_vec();
                key.push(".git".to_string());
                key
            })
        }
    }
}

/// Whether the index root's gitfile target `git_dir` is a linked worktree's
/// folder in its repository's common directory, `<common>/worktrees/<name>`,
/// rather than a git directory of its own. Only a `<common>` named as a git
/// directory is (`.git`, or ending in `.git` as a bare repository usually
/// does): a separate git directory may itself sit in a folder named
/// `worktrees`, and read as a worktree there, its own worktrees would count as
/// other repositories and a repository whose git directory sits beside it as
/// one of its worktrees. Telling the two apart for any other `<common>` would
/// mean opening what the gitfile names, so the target is then the root's git
/// directory, and a worktree of `<common>` nested in the root counts as a
/// repository of its own (fail closed).
fn names_worktree_admin_dir(git_dir: &[String]) -> bool {
    let len = git_dir.len();
    len >= 3 && git_dir[len - 2] == "worktrees" && git_dir[len - 3].ends_with(".git")
}

/// Whether the gitfile `text`, in the folder whose key is `dir_key`, names
/// `<git_dir>/worktrees/<name>`.
fn names_worktree_of(text: &str, dir_key: &[String], git_dir: &[String]) -> bool {
    gitdir_key(text, dir_key).is_some_and(|named| {
        named.len() == git_dir.len() + 2
            && named.starts_with(git_dir)
            && named[git_dir.len()] == "worktrees"
    })
}

/// The key of the `gitdir:` line of a gitfile's `text`, a relative one taken
/// from `base`. `None` when the text holds no such line.
fn gitdir_key(text: &str, base: &[String]) -> Option<Vec<String>> {
    let line = text.lines().next()?.trim_end_matches('\r');
    let named = line.strip_prefix("gitdir:")?.trim();
    if named.is_empty() {
        return None;
    }
    let path = Path::new(named);
    let mut key = if path.is_absolute() {
        Vec::new()
    } else {
        base.to_vec()
    };
    push_components(&mut key, path);
    Some(key)
}

/// Whether paths compare ignoring case: NTFS and APFS ignore it by default
/// (as `codegraph_core::root_guard` compares them).
const FOLD_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// A path as the classification compares it: its components, `.` dropped and
/// `..` folded into the folder before it. A prefix is held behind a NUL and
/// the root as `/`, neither of which a folder name can be, so `..` never
/// climbs above them.
///
/// One folder is spelled several ways, and git writes the spelling it was
/// given or found on disk while the real path the classification starts from
/// is the one on disk (upstream #2517): on Windows a drive is one key however
/// it is written (`C:`, `c:`, `\\?\C:`), `/` and `\` both separate, and on
/// Windows and macOS case is folded.
fn path_key(path: &Path) -> Vec<String> {
    let mut key = Vec::new();
    push_components(&mut key, path);
    key
}

fn push_components(key: &mut Vec<String>, path: &Path) {
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => key.push(prefix_key(prefix)),
            Component::RootDir => key.push("/".to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if key
                    .last()
                    .is_some_and(|last| last != "/" && !last.starts_with('\0'))
                {
                    key.pop();
                }
            }
            Component::Normal(name) => key.push(folded(&name.to_string_lossy())),
        }
    }
}

/// A drive as `\0c:` whether it is written plainly or as a verbatim path;
/// any other prefix (a share, a device) as it is spelled, folded, so it never
/// equals a drive.
fn prefix_key(prefix: std::path::PrefixComponent<'_>) -> String {
    use std::path::Prefix;
    match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            format!("\0{}:", char::from(drive).to_ascii_lowercase())
        }
        _ => format!("\0{}", folded(&prefix.as_os_str().to_string_lossy())),
    }
}

fn folded(name: &str) -> String {
    if FOLD_CASE {
        name.to_lowercase()
    } else {
        name.to_string()
    }
}

/// `path` as a message shows it: on Windows a verbatim drive path
/// (`\\?\C:\x`, what a real path is) as the drive path (`C:\x`).
fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.next()
            && let Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            let mut plain = PathBuf::from(format!("{}:\\", char::from(drive)));
            plain.extend(components.filter(|part| matches!(part, Component::Normal(_))));
            return plain;
        }
    }
    path
}

/// `dir` below the index root, whose real path has `root_depth` components,
/// with `/`: the folders as the real path spells them.
fn relative_prefix(dir: &Path, root_depth: usize) -> String {
    dir.components()
        .skip(root_depth)
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder for the `.git` layouts below, by its real path.
    struct Layout(PathBuf);

    impl Layout {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "cg-git-boundary-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap())
        }

        fn dir(&self, relative: &str) -> PathBuf {
            let dir = self.0.join(relative);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// A `.git` directory in `relative`.
        fn git_dir(&self, relative: &str) -> PathBuf {
            let dir = self.dir(relative);
            fs::create_dir_all(dir.join(".git")).unwrap();
            dir
        }

        /// A `.git` file in `relative` holding `text`.
        fn gitfile(&self, relative: &str, text: &str) -> PathBuf {
            let dir = self.dir(relative);
            fs::write(dir.join(".git"), text).unwrap();
            dir
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn nested(root: PathBuf, prefix: &str) -> GitBoundary {
        GitBoundary::NestedRepository {
            root,
            prefix: prefix.to_string(),
        }
    }

    fn worktree(root: PathBuf, prefix: &str) -> GitBoundary {
        GitBoundary::LinkedWorktree {
            root,
            prefix: prefix.to_string(),
        }
    }

    #[test]
    fn an_ordinary_folder_of_the_index_root_is_no_boundary() {
        let layout = Layout::new("plain");
        let root = layout.git_dir("main");
        let src = layout.dir("main/src/deep");
        assert_eq!(git_boundary_below(&src, &root), GitBoundary::None);
        assert_eq!(
            git_boundary_below(&src.join("missing/x.ts"), &root),
            GitBoundary::None
        );
        assert_eq!(git_boundary_below(&root, &root), GitBoundary::None);
        // A folder outside the index root is no business of it.
        let other = layout.git_dir("other");
        assert_eq!(git_boundary_below(&other, &root), GitBoundary::None);
    }

    #[test]
    fn a_git_directory_below_the_index_root_is_a_repository_of_its_own() {
        let layout = Layout::new("embedded");
        let root = layout.git_dir("main");
        let embedded = layout.git_dir("main/vendor/lib");
        let deep = layout.dir("main/vendor/lib/src");
        for start in [embedded.clone(), deep.clone(), deep.join("not-created-yet")] {
            assert_eq!(
                git_boundary_below(&start, &root),
                nested(embedded.clone(), "vendor/lib"),
                "{}",
                start.display()
            );
        }
        // The index root need not be a repository itself.
        let plain_root = layout.dir("workspace");
        let repo = layout.git_dir("workspace/repo");
        assert_eq!(
            git_boundary_below(&repo, &plain_root),
            nested(repo.clone(), "repo")
        );
    }

    #[test]
    fn a_gitfile_naming_the_index_roots_worktrees_is_a_linked_worktree() {
        let layout = Layout::new("worktree");
        let root = layout.git_dir("main");
        let absolute = format!("gitdir: {}\n", root.join(".git/worktrees/wt").display());
        let wt = layout.gitfile("main/wt", &absolute);
        let src = layout.dir("main/wt/src");
        assert_eq!(git_boundary_below(&src, &root), worktree(wt.clone(), "wt"));
        assert_eq!(
            git_boundary_below(&src.join("missing/x.ts"), &root),
            worktree(wt, "wt")
        );
        // `worktree.useRelativePaths` writes the path relative to the worktree.
        let relative = layout.gitfile(
            "main/.claude/worktrees/x",
            "gitdir: ../../../.git/worktrees/x\r\n",
        );
        assert_eq!(
            git_boundary_below(&relative, &root),
            worktree(relative.clone(), ".claude/worktrees/x")
        );
    }

    #[test]
    fn a_gitfile_naming_another_repository_is_a_repository_of_its_own() {
        let layout = Layout::new("gitfiles");
        let root = layout.git_dir("main");
        let git = root.join(".git");
        let cases = [
            // A submodule.
            (
                "main/service",
                "gitdir: ../.git/modules/service\n".to_string(),
            ),
            // A worktree of a submodule.
            (
                "main/sub-wt",
                format!("gitdir: {}\n", git.join("modules/m/worktrees/x").display()),
            ),
            // A worktree of another repository.
            (
                "main/foreign",
                format!(
                    "gitdir: {}\n",
                    layout.0.join("other/.git/worktrees/foreign").display()
                ),
            ),
            // `..` folded: the path leaves `worktrees`.
            (
                "main/folded",
                format!(
                    "gitdir: {}\n",
                    git.join("worktrees/w/../../modules/folded").display()
                ),
            ),
            // One level too deep under `worktrees`.
            (
                "main/deeper",
                format!("gitdir: {}\n", git.join("worktrees/a/b").display()),
            ),
            // No `gitdir:` line, or an empty one.
            ("main/garbage", "not a gitfile\n".to_string()),
            ("main/empty", "gitdir:   \n".to_string()),
        ];
        for (relative, text) in cases {
            let dir = layout.gitfile(relative, &text);
            let prefix = relative.strip_prefix("main/").unwrap();
            assert_eq!(
                git_boundary_below(&dir, &root),
                nested(dir.clone(), prefix),
                "{relative}: {text}"
            );
        }
    }

    #[test]
    fn a_gitfile_over_4_kib_is_not_read() {
        let layout = Layout::new("oversize");
        let root = layout.git_dir("main");
        let mut text = format!("gitdir: {}\n", root.join(".git/worktrees/wt").display());
        let fits = text.clone() + &" ".repeat(4096 - text.len());
        assert_eq!(fits.len(), 4096);
        let wt = layout.gitfile("main/wt", &fits);
        assert_eq!(git_boundary_below(&wt, &root), worktree(wt.clone(), "wt"));
        text.push_str(&" ".repeat(4097 - text.len()));
        fs::write(wt.join(".git"), &text).unwrap();
        assert_eq!(git_boundary_below(&wt, &root), nested(wt, "wt"));
    }

    #[test]
    fn the_index_roots_own_gitfile_names_its_git_directory() {
        let layout = Layout::new("separate");
        // `git init --separate-git-dir`: the main checkout's `.git` is a file.
        let separate = layout.dir("store/repo.git");
        let root = layout.gitfile("main", &format!("gitdir: {}\n", separate.display()));
        let wt = layout.gitfile(
            "main/wt",
            &format!("gitdir: {}\n", separate.join("worktrees/wt").display()),
        );
        assert_eq!(git_boundary_below(&wt, &root), worktree(wt.clone(), "wt"));
        // An index root that is itself a linked worktree: its siblings are
        // worktrees of the same repository.
        let common = layout.dir("origin/.git");
        let linked = layout.gitfile(
            "linked",
            &format!("gitdir: {}\n", common.join("worktrees/linked").display()),
        );
        let sibling = layout.gitfile(
            "linked/sibling",
            &format!("gitdir: {}\n", common.join("worktrees/sibling").display()),
        );
        assert_eq!(
            git_boundary_below(&sibling, &linked),
            worktree(sibling.clone(), "sibling")
        );
        // Without a `.git` at the index root, nothing below is its worktree.
        let bare_root = layout.dir("bare");
        let orphan = layout.gitfile(
            "bare/wt",
            &format!(
                "gitdir: {}\n",
                bare_root.join(".git/worktrees/wt").display()
            ),
        );
        assert_eq!(
            git_boundary_below(&orphan, &bare_root),
            nested(orphan, "wt")
        );
    }

    /// A checkout whose separate git directory sits in a folder named
    /// `worktrees` owns that git directory: its own linked worktrees are
    /// worktrees of it, and a repository whose git directory sits beside it
    /// in that folder is a repository of its own.
    #[test]
    fn a_separate_git_directory_in_a_folder_named_worktrees_is_the_roots_own() {
        let layout = Layout::new("separate-in-worktrees");
        let store = layout.dir("store/worktrees");
        let git_dir = layout.dir("store/worktrees/sep.git");
        let root = layout.gitfile("sep", &format!("gitdir: {}\n", git_dir.display()));
        let wt = layout.gitfile(
            "sep/wt",
            &format!("gitdir: {}\n", git_dir.join("worktrees/wt").display()),
        );
        assert_eq!(git_boundary_below(&wt, &root), worktree(wt.clone(), "wt"));
        let other = layout.gitfile(
            "sep/other",
            &format!("gitdir: {}\n", store.join("other.git").display()),
        );
        assert_eq!(
            git_boundary_below(&other, &root),
            nested(other.clone(), "other")
        );
    }

    /// An index root that is a linked worktree names `<common>/worktrees/<name>`;
    /// it is read so only when `<common>` is named as a git directory is:
    /// `.git`, or ending in `.git` as a bare repository usually does. Any
    /// other `<common>` could as well be a folder holding separate git
    /// directories, so a worktree nested under such a root counts as a
    /// repository of its own.
    #[test]
    fn a_root_is_a_linked_worktree_only_of_a_folder_named_as_a_git_directory() {
        let layout = Layout::new("linked-root");
        let bare = layout.dir("origin.git");
        let linked = layout.gitfile(
            "linked",
            &format!("gitdir: {}\n", bare.join("worktrees/linked").display()),
        );
        let sibling = layout.gitfile(
            "linked/sibling",
            &format!("gitdir: {}\n", bare.join("worktrees/sibling").display()),
        );
        assert_eq!(
            git_boundary_below(&sibling, &linked),
            worktree(sibling.clone(), "sibling")
        );
        let unnamed = layout.dir("plain-origin");
        let root = layout.gitfile(
            "plain-linked",
            &format!(
                "gitdir: {}\n",
                unnamed.join("worktrees/plain-linked").display()
            ),
        );
        let nested_sibling = layout.gitfile(
            "plain-linked/sibling",
            &format!("gitdir: {}\n", unnamed.join("worktrees/sibling").display()),
        );
        assert_eq!(
            git_boundary_below(&nested_sibling, &root),
            nested(nested_sibling.clone(), "sibling")
        );
    }

    #[test]
    fn the_innermost_git_entry_decides() {
        let layout = Layout::new("innermost");
        let root = layout.git_dir("main");
        let outer = layout.git_dir("main/a");
        let inner = layout.gitfile(
            "main/a/b",
            &format!("gitdir: {}\n", root.join(".git/worktrees/b").display()),
        );
        let start = layout.dir("main/a/b/c");
        assert_eq!(git_boundary_below(&start, &root), worktree(inner, "a/b"));
        let between = layout.dir("main/a/x");
        assert_eq!(git_boundary_below(&between, &root), nested(outer, "a"));
    }

    /// The `gitdir:` line in another spelling of the same folder: on Windows
    /// a lowercase drive, forward slashes or a verbatim path; on macOS
    /// another case. Where the file system minds case (Linux), another case
    /// is another folder.
    #[test]
    fn a_gitdir_in_another_spelling_of_the_folder_names_the_same_worktree() {
        let layout = Layout::new("spelling");
        let root = layout.git_dir("main");
        let on_disk = root.join(".git").join("worktrees").join("wt");
        let text = on_disk.to_str().unwrap().to_string();
        let mut spellings = Vec::new();
        if cfg!(windows) {
            let plain = text.strip_prefix(r"\\?\").unwrap_or(&text).to_string();
            let lower_drive = format!("{}{}", plain[..1].to_ascii_lowercase(), &plain[1..]);
            spellings.push(lower_drive.replace('\\', "/"));
            spellings.push(plain.clone());
            spellings.push(format!(r"\\?\{plain}"));
        }
        if cfg!(any(windows, target_os = "macos")) {
            spellings.push(text.to_uppercase());
        }
        for spelling in &spellings {
            let wt = layout.gitfile("main/wt", &format!("gitdir: {spelling}\n"));
            assert_eq!(
                git_boundary_below(&wt, &root),
                worktree(wt.clone(), "wt"),
                "{spelling}"
            );
        }
        if cfg!(target_os = "linux") {
            let wt = layout.gitfile("main/wt", &format!("gitdir: {}\n", text.to_uppercase()));
            assert_eq!(git_boundary_below(&wt, &root), nested(wt.clone(), "wt"));
        }
    }

    /// The mismatch a message shows names both folders as a caller spells
    /// them: on Windows without the `\\?\` a real path carries.
    #[test]
    fn a_borrowed_worktree_is_named_by_its_plain_real_path() {
        let layout = Layout::new("plain-names");
        let root = layout.git_dir("main");
        let wt = layout.gitfile(
            "main/wt",
            &format!("gitdir: {}\n", root.join(".git/worktrees/wt").display()),
        );
        let mismatch = borrowed_worktree(&git_boundary_below(&wt, &root), &root, |_| {
            Ok::<bool, ()>(false)
        })
        .unwrap();
        for path in [&mismatch.worktree_root, &mismatch.index_root] {
            assert!(
                !path.to_string_lossy().starts_with(r"\\?\"),
                "{}",
                path.display()
            );
        }
        assert_eq!(mismatch.worktree_root, plain(wt));
        assert_eq!(mismatch.index_root, plain(root));
    }

    /// A `.git` that is a link is never followed: the folder is a repository
    /// of its own as far as this can tell.
    #[cfg(unix)]
    #[test]
    fn a_linked_git_entry_is_not_followed() {
        let layout = Layout::new("linked-git");
        let root = layout.git_dir("main");
        let target = layout.0.join("target.gitfile");
        fs::write(
            &target,
            format!("gitdir: {}\n", root.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        let wt = layout.dir("main/wt");
        std::os::unix::fs::symlink(&target, wt.join(".git")).unwrap();
        assert_eq!(git_boundary_below(&wt, &root), nested(wt.clone(), "wt"));
        // Nor is a linked `.git` of the index root read for its git directory.
        let linked_root = layout.dir("linked-root");
        std::os::unix::fs::symlink(root.join(".git"), linked_root.join(".git")).unwrap();
        let below = layout.gitfile(
            "linked-root/wt",
            &format!(
                "gitdir: {}\n",
                linked_root.join(".git/worktrees/wt").display()
            ),
        );
        assert_eq!(
            git_boundary_below(&below, &linked_root),
            nested(below, "wt")
        );
    }

    /// Both ends are compared by their real paths, so a start spelled through
    /// a link into the index root is classified where it really is.
    #[cfg(unix)]
    #[test]
    fn both_ends_are_compared_by_their_real_paths() {
        let layout = Layout::new("real-paths");
        let root = layout.git_dir("main");
        let embedded = layout.git_dir("main/embedded");
        let alias = layout.0.join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        assert_eq!(
            git_boundary_below(&alias.join("embedded"), &alias),
            nested(embedded.clone(), "embedded")
        );
        assert_eq!(
            git_boundary_below(&root.join("embedded"), &alias),
            nested(embedded, "embedded")
        );
    }

    fn mismatch() -> WorktreeIndexMismatch {
        WorktreeIndexMismatch {
            worktree_root: PathBuf::from("/work/tree"),
            index_root: PathBuf::from("/index/tree"),
        }
    }

    /// What an agent reads: the user's option, never an instruction, and no
    /// `-i` flag, which does nothing now (#3067).
    fn assert_agent_advice(text: &str) {
        assert!(
            text.contains("The user can run \"codegraph init\" in this worktree"),
            "{text}"
        );
        assert!(!text.contains("Run \"codegraph init"), "{text}");
        assert!(!text.contains("init -i"), "{text}");
    }

    #[test]
    fn the_warning_names_both_trees_and_the_fix_for_its_reader() {
        let user = worktree_mismatch_warning(&mismatch(), Reader::User);
        assert!(user.contains("different git working tree"), "{user}");
        assert!(
            user.contains("/work/tree") && user.contains("/index/tree"),
            "{user}"
        );
        assert!(
            user.contains("Run \"codegraph init\" in this worktree"),
            "{user}"
        );
        assert!(!user.contains("codegraph init ."), "{user}");
        assert!(!user.contains("init -i"), "{user}");
        let agent = worktree_mismatch_warning(&mismatch(), Reader::Agent);
        assert!(agent.contains("different git working tree"), "{agent}");
        assert_agent_advice(&agent);
    }

    #[test]
    fn the_notice_is_one_line_in_the_agents_words() {
        let notice = worktree_mismatch_notice(&mismatch());
        assert!(!notice.contains('\n'), "{notice}");
        assert!(
            notice.contains("different git worktree (/index/tree)"),
            "{notice}"
        );
        assert!(notice.contains("(/work/tree)"), "{notice}");
        assert_agent_advice(&notice);
    }

    #[test]
    fn only_a_linked_worktree_the_index_does_not_hold_is_borrowed() {
        let layout = Layout::new("borrowed");
        let root = layout.git_dir("main");
        let wt = layout.gitfile(
            "main/wt",
            &format!("gitdir: {}\n", root.join(".git/worktrees/wt").display()),
        );
        let boundary = git_boundary_below(&wt, &root);
        let asked = std::cell::RefCell::new(Vec::new());
        let holds = |held: bool| {
            let asked = &asked;
            move |prefix: &str| -> Result<bool, ()> {
                asked.borrow_mut().push(prefix.to_string());
                Ok(held)
            }
        };
        // Named as a message shows them: the layout's real paths are `\\?\`
        // paths on Windows, which `plain` drops.
        assert_eq!(
            borrowed_worktree(&boundary, &root, holds(false)),
            Some(WorktreeIndexMismatch {
                worktree_root: plain(wt.clone()),
                index_root: plain(root.clone()),
            })
        );
        assert_eq!(asked.borrow().as_slice(), ["wt"]);
        assert_eq!(borrowed_worktree(&boundary, &root, holds(true)), None);
        assert_eq!(borrowed_worktree(&boundary, &root, |_| Err(())), None);
        let embedded = layout.git_dir("main/embedded");
        let nested = git_boundary_below(&embedded, &root);
        assert_eq!(borrowed_worktree(&nested, &root, holds(false)), None);
        assert_eq!(
            borrowed_worktree(&GitBoundary::None, &root, holds(false)),
            None
        );
        assert_eq!(asked.borrow().len(), 2, "only the worktree is asked about");
    }
}
