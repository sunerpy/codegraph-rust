//! Deterministic symlink following for the project scan (upstream #935).
//!
//! The project's real tree is scanned first. A symlinked directory met during
//! a walk is queued under `(hops, logical path)` and followed only after every
//! walk with fewer hops, so a canonical directory is scanned once, under the
//! logical path that reaches it through the fewest symlinks, ties going to the
//! lexicographically smallest path. Within one hop level no queued link is a
//! logical prefix of another, so popping the queue in order realizes exactly
//! that rule, and the outcome depends on the filesystem alone, never on
//! `read_dir` order.
//!
//! A link is never followed to the project root or one of its ancestors (that
//! would rescan the project, or the tree above it, under an alias), nor into
//! the canonical `.git` or a reserved index root, nor (on Unix) into the
//! pseudo filesystems `/proc`, `/sys` and `/dev`. A target that cannot be
//! canonicalized or read is skipped like a broken link, so a stray link never
//! fails an index.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::LinkKind;

/// The pseudo filesystems no link may lead into: their files are process and
/// kernel state (`/proc/self/environ`), not source. One that holds the project
/// root itself is left out, or nothing under the root could be scanned. Those
/// that do not exist (`/proc` and `/sys` on macOS) are dropped by
/// [`LinkWalk::new`].
pub(crate) fn pseudo_filesystems_beside(root: &Path) -> Vec<PathBuf> {
    if !cfg!(unix) {
        return Vec::new();
    }
    let canonical_root = fs::canonicalize(root).ok();
    ["/proc", "/sys", "/dev"]
        .into_iter()
        .map(PathBuf::from)
        .filter(|prefix| {
            let prefix = fs::canonicalize(prefix).unwrap_or_else(|_| prefix.clone());
            !canonical_root
                .as_ref()
                .is_some_and(|root| root.starts_with(&prefix))
        })
        .collect()
}

/// What the symlink at `path` leads to, as the scan reads it before any of
/// its path rules (#935): a directory it can canonicalize and list that is
/// neither `canonical_root` nor one of its ancestors, or a file it can
/// canonicalize, with the canonical target. `None` for a broken link, a link
/// to anything else, and a target that cannot be canonicalized or listed.
///
/// The scan takes these very steps for every link it meets and does not prune
/// by its name ([`link_kind`], then [`dir_link_target`] or
/// [`file_link_target`]); the rules it applies afterwards (ignore patterns,
/// blocked prefixes, a directory already scanned under another path) depend
/// on nothing but the logical path and this target. Its prune by name, which
/// it asks first, reads of the link what [`link_kind`] reads, and, for
/// whether a directory link leads to a linked worktree, the `.git` in the
/// target; of a link it prunes, the scan reads no more. So the watcher
/// rechecks the links it knows with
/// [`NamePrune::read_link`](crate::engine::NamePrune::read_link): that prune,
/// and this answer for a link the prune keeps. A link that reads the same is
/// one the scan judges as before (IDX-D2).
pub fn resolve_link(canonical_root: &Path, path: &Path) -> Option<(LinkKind, PathBuf)> {
    link_target(canonical_root, path, link_kind(path)?)
}

/// [`resolve_link`] of the link at `path`, which [`link_kind`] read to lead
/// to `kind`.
pub(crate) fn link_target(
    canonical_root: &Path,
    path: &Path,
    kind: LinkKind,
) -> Option<(LinkKind, PathBuf)> {
    match kind {
        LinkKind::Dir => {
            dir_link_target(canonical_root, path).map(|target| (LinkKind::Dir, target))
        }
        LinkKind::File => file_link_target(path).map(|target| (LinkKind::File, target)),
    }
}

/// Whether the symlink at `path` resolves to a directory or a regular file;
/// `None` for a broken link or one to anything else.
pub(crate) fn link_kind(path: &Path) -> Option<LinkKind> {
    match fs::metadata(path) {
        Ok(target) if target.is_dir() => Some(LinkKind::Dir),
        Ok(target) if target.is_file() => Some(LinkKind::File),
        _ => None,
    }
}

/// The canonical directory the directory link at `path` leads to, unless it
/// cannot be canonicalized, is `canonical_root` or one of its ancestors, or
/// cannot be listed.
pub(crate) fn dir_link_target(canonical_root: &Path, path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    if canonical_root.starts_with(&canonical) || fs::read_dir(path).is_err() {
        return None;
    }
    Some(canonical)
}

/// The canonical file the file link at `path` leads to, unless it cannot be
/// canonicalized.
pub(crate) fn file_link_target(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

/// A symlinked directory to scan next, already recorded as scanned.
pub(crate) struct LinkedDir<T> {
    pub(crate) hops: usize,
    pub(crate) relative: String,
    pub(crate) path: PathBuf,
    pub(crate) canonical: PathBuf,
    pub(crate) state: T,
}

pub(crate) struct LinkWalk<T> {
    canonical_root: Option<PathBuf>,
    blocked: Vec<PathBuf>,
    /// Canonical path of every scanned directory → the logical path it was
    /// scanned under.
    scanned: HashMap<PathBuf, String>,
    queue: BTreeMap<(usize, String), (PathBuf, T)>,
    /// Logical path of every queued directory link whose target could not be
    /// resolved or listed when its turn came ([`dir_link_target`]).
    unresolved: Vec<String>,
}

impl<T> LinkWalk<T> {
    /// `blocked` names the directories no link may lead into. Those that do
    /// not exist are dropped; the rest are compared canonically.
    pub(crate) fn new(root: &Path, blocked: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            canonical_root: fs::canonicalize(root).ok(),
            blocked: blocked
                .into_iter()
                .filter_map(|path| fs::canonicalize(path).ok())
                .collect(),
            scanned: HashMap::new(),
            queue: BTreeMap::new(),
            unresolved: Vec::new(),
        }
    }

    /// The project root's canonical path. `None` when it cannot be resolved,
    /// and then no link is ever followed.
    pub(crate) fn canonical_root(&self) -> Option<&Path> {
        self.canonical_root.as_deref()
    }

    /// Record a directory about to be scanned under `relative`. `false` when
    /// its canonical path was scanned already or lies in a blocked prefix, and
    /// the directory is then skipped.
    pub(crate) fn enter(&mut self, canonical: PathBuf, relative: &str) -> bool {
        if self.is_blocked(&canonical) {
            return false;
        }
        match self.scanned.entry(canonical) {
            Entry::Occupied(_) => false,
            Entry::Vacant(slot) => {
                slot.insert(relative.to_string());
                true
            }
        }
    }

    pub(crate) fn queue(&mut self, hops: usize, relative: String, path: PathBuf, state: T) {
        self.queue.entry((hops, relative)).or_insert((path, state));
    }

    /// The next queued directory link to follow.
    pub(crate) fn next(&mut self) -> Option<LinkedDir<T>> {
        let root = self.canonical_root.clone()?;
        while let Some(((hops, relative), (path, state))) = self.queue.pop_first() {
            let Some(canonical) = dir_link_target(&root, &path) else {
                self.unresolved.push(relative);
                continue;
            };
            if !self.enter(canonical.clone(), &relative) {
                continue;
            }
            return Some(LinkedDir {
                hops,
                relative,
                path,
                canonical,
                state,
            });
        }
        None
    }

    /// The canonical target of a file link, unless it cannot be resolved or
    /// lies in a blocked prefix.
    pub(crate) fn file_target(&self, path: &Path) -> Option<PathBuf> {
        self.canonical_root.as_ref()?;
        let canonical = file_link_target(path)?;
        (!self.is_blocked(&canonical)).then_some(canonical)
    }

    /// The queued directory links [`next`](Self::next) could not resolve or
    /// list, by logical path.
    pub(crate) fn unresolved(&self) -> &[String] {
        &self.unresolved
    }

    /// The logical path a canonical directory was scanned under.
    pub(crate) fn logical_dir(&self, canonical: &Path) -> Option<&str> {
        self.scanned.get(canonical).map(String::as_str)
    }

    fn is_blocked(&self, canonical: &Path) -> bool {
        self.blocked
            .iter()
            .any(|blocked| canonical.starts_with(blocked))
    }
}
