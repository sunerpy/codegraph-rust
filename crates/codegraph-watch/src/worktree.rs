use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeIndexMismatch {
    pub worktree_root: PathBuf,
    pub index_root: PathBuf,
}

pub fn git_worktree_root(dir: impl AsRef<Path>) -> Option<PathBuf> {
    let out = crate::git::git_command(dir.as_ref())
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?
        .stdout;
    let root = String::from_utf8_lossy(&out).trim().to_string();
    if root.is_empty() {
        return None;
    }
    Some(realpath(root))
}

pub fn detect_worktree_index_mismatch(
    start_path: impl AsRef<Path>,
    index_root: impl AsRef<Path>,
) -> Option<WorktreeIndexMismatch> {
    // Mirrors `upstream sync/worktree.ts:64-80`: only warn when the
    // active path and index root are distinct real git worktree roots.
    let worktree_root = git_worktree_root(start_path)?;
    let index_root = realpath(index_root);
    if worktree_root == index_root {
        return None;
    }
    if git_worktree_root(&index_root)? != index_root {
        return None;
    }
    Some(WorktreeIndexMismatch {
        worktree_root,
        index_root,
    })
}

pub fn worktree_mismatch_warning(mismatch: &WorktreeIndexMismatch) -> String {
    format!(
        "This CodeGraph index belongs to a different git working tree.\n  Running in: {}\n  Index from: {}\nResults reflect that tree's code (often a different branch), not this worktree - symbols changed only here are missing. Run \"codegraph init .\" in this worktree for a worktree-local index.",
        mismatch.worktree_root.display(),
        mismatch.index_root.display()
    )
}

pub fn worktree_mismatch_notice(mismatch: &WorktreeIndexMismatch) -> String {
    format!(
        "CodeGraph results below come from a different git worktree ({}), not where you're working ({}) - they may reflect another branch, and symbols changed only here are missing. Run \"codegraph init .\" here for a worktree-local index.",
        mismatch.index_root.display(),
        mismatch.worktree_root.display()
    )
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
    if start == root || !start.starts_with(&root) {
        return GitBoundary::None;
    }
    let root_key = path_key(&root);
    let root_git_dir = git_dir_of_root(&root, &root_key);
    let mut dir = start;
    while dir != root {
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
            let prefix = relative_prefix(&dir, &root);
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
/// directory, or what its gitfile names (a `--separate-git-dir` checkout, or a
/// root that is itself a linked worktree, whose `worktrees/<name>` tail is
/// dropped). `None` when the root has no `.git` this reads.
fn git_dir_of_root(root: &Path, root_key: &[String]) -> Option<Vec<String>> {
    match git_entry(&root.join(".git")) {
        GitEntry::Missing => None,
        GitEntry::Gitfile(text) => {
            let mut git_dir = gitdir_key(&text, root_key)?;
            if git_dir.len() >= 2 && git_dir[git_dir.len() - 2] == "worktrees" {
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

/// A path as the classification compares it: its components, `.` dropped and
/// `..` folded into the folder before it. A prefix is held behind a NUL and
/// the root as `/`, neither of which a folder name can be, so `..` never
/// climbs above them.
fn path_key(path: &Path) -> Vec<String> {
    let mut key = Vec::new();
    push_components(&mut key, path);
    key
}

fn push_components(key: &mut Vec<String>, path: &Path) {
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                key.push(format!("\0{}", prefix.as_os_str().to_string_lossy()));
            }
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
            Component::Normal(name) => key.push(name.to_string_lossy().into_owned()),
        }
    }
}

/// `dir` relative to `root`, with `/`.
fn relative_prefix(dir: &Path, root: &Path) -> String {
    dir.strip_prefix(root)
        .unwrap_or(dir)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn realpath(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::tests::TestDir;

    fn git_init(dir: &Path) -> bool {
        crate::git::git_command(dir)
            .args(["init"])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn git_worktree_root_returns_repo_root_inside_repo() {
        let repo = TestDir::new("worktree-root");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let sub = repo.path().join("src/inner");
        fs::create_dir_all(&sub).unwrap();

        let from_root = git_worktree_root(repo.path());
        let from_sub = git_worktree_root(&sub);
        assert!(from_root.is_some(), "root resolves to a worktree root");
        assert_eq!(
            from_root, from_sub,
            "a nested dir resolves to the same worktree root"
        );
        assert_eq!(from_root.unwrap(), realpath(repo.path()));
    }

    #[test]
    fn git_worktree_root_is_none_outside_repo() {
        let plain = TestDir::new("worktree-nonrepo");
        assert!(
            git_worktree_root(plain.path()).is_none(),
            "a non-git dir has no worktree root"
        );
    }

    #[test]
    fn detect_mismatch_is_none_when_paths_match() {
        let repo = TestDir::new("worktree-match");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        assert!(
            detect_worktree_index_mismatch(repo.path(), repo.path()).is_none(),
            "same worktree and index root is not a mismatch"
        );
    }

    #[test]
    fn detect_mismatch_is_none_when_index_root_is_not_a_repo() {
        let repo = TestDir::new("worktree-idx-nonrepo-work");
        if !git_init(repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let non_repo_index = TestDir::new("worktree-idx-nonrepo-index");
        assert!(
            detect_worktree_index_mismatch(repo.path(), non_repo_index.path()).is_none(),
            "an index root that is not its own worktree root does not warn"
        );
    }

    #[test]
    fn detect_mismatch_is_some_for_two_distinct_worktrees() {
        let work = TestDir::new("worktree-distinct-work");
        let index = TestDir::new("worktree-distinct-index");
        if !git_init(work.path()) || !git_init(index.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let mismatch = detect_worktree_index_mismatch(work.path(), index.path());
        assert!(
            mismatch.is_some(),
            "two distinct git worktree roots are a mismatch"
        );
        let mismatch = mismatch.unwrap();
        assert_eq!(mismatch.worktree_root, realpath(work.path()));
        assert_eq!(mismatch.index_root, realpath(index.path()));
    }

    #[test]
    fn detect_mismatch_is_none_when_start_path_is_not_a_repo() {
        let plain = TestDir::new("worktree-start-nonrepo");
        let index = TestDir::new("worktree-start-index");
        assert!(
            detect_worktree_index_mismatch(plain.path(), index.path()).is_none(),
            "a non-repo start path yields no worktree root, so no mismatch"
        );
    }

    #[test]
    fn detect_mismatch_is_none_when_index_root_is_a_repo_subdir() {
        // A repo SUBDIR resolves via git to the repo root (!= itself), so line 37
        // suppresses the warning: a subdir index is not a distinct worktree.
        let work = TestDir::new("worktree-idx-subdir-work");
        let index_repo = TestDir::new("worktree-idx-subdir-index");
        if !git_init(work.path()) || !git_init(index_repo.path()) {
            eprintln!("skipping: git init unavailable");
            return;
        }
        let index_subdir = index_repo.path().join("nested/pkg");
        fs::create_dir_all(&index_subdir).unwrap();
        assert!(
            detect_worktree_index_mismatch(work.path(), &index_subdir).is_none(),
            "an index root that is a repo subdir (not the repo root) does not warn"
        );
    }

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

    #[test]
    fn warning_and_notice_render_both_roots() {
        let mismatch = WorktreeIndexMismatch {
            worktree_root: PathBuf::from("/work/tree"),
            index_root: PathBuf::from("/index/tree"),
        };
        let warning = worktree_mismatch_warning(&mismatch);
        assert!(warning.contains("/work/tree"));
        assert!(warning.contains("/index/tree"));
        assert!(warning.contains("codegraph init ."));
        assert!(!warning.contains("codegraph init -i"));

        let notice = worktree_mismatch_notice(&mismatch);
        assert!(notice.contains("/work/tree"));
        assert!(notice.contains("/index/tree"));
        assert!(notice.contains("codegraph init ."));
        assert!(!notice.contains("codegraph init -i"));
    }
}
