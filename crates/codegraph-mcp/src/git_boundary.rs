//! What lies between the folder a tool call names and the index root that
//! answers it, once that index is open.
//!
//! An explicit `projectPath` walks up to the nearest index
//! ([`crate::roots::ProjectArg::Walked`]). When the folder it names is in a git
//! repository of its own below that index root, and the index holds none of
//! that repository's files (a `.gitignore` left it out), the index cannot
//! answer for it: the call gets the not-indexed error, never the parent's
//! code (upstream #2110). The `.git` classification reads only fixed names
//! ([`codegraph_watch::git_boundary_below`]); the index half is one primary-key
//! probe on the open index, made on every call, so an index that comes to hold
//! the repository is honored without a restart.
//!
//! The same classification tells when the answer comes from another git
//! worktree's index (upstream #155): the folder is in a linked worktree of the
//! index root's repository whose files the index does not hold. For an
//! explicit `projectPath` the folder is the one it names; for a call without
//! one it is the folder the session started in, when the session knows it.
//! The answer then says so ([`CodeGraphEngine::noting_worktree`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use codegraph_watch::GitBoundary;

use crate::engine::CodeGraphEngine;
use crate::protocol::ToolResult;

/// How many (folder, index root) pairs a session remembers before it starts
/// over: a session that names many files keeps its memory bounded.
const MAX_REMEMBERED: usize = 256;

/// A session's memory of [`codegraph_watch::git_boundary_below`], by the
/// folder a call started from and the index root it reached: the same folder
/// reaching another root (one that gained an index of its own) is classified
/// again.
#[derive(Debug, Default)]
pub(crate) struct BoundaryCache {
    known: Mutex<HashMap<(PathBuf, PathBuf), GitBoundary>>,
}

impl BoundaryCache {
    pub(crate) fn boundary(&self, start: &Path, root: &Path) -> GitBoundary {
        let key = (start.to_path_buf(), root.to_path_buf());
        if let Some(known) = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return known.clone();
        }
        let boundary = codegraph_watch::git_boundary_below(start, root);
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= MAX_REMEMBERED {
            known.clear();
        }
        known.insert(key, boundary.clone());
        boundary
    }
}

/// Where a tool call's answer comes from: the explicit `projectPath` it gave,
/// and the folder its walk started from when it walked up to the index root.
#[derive(Debug, Clone)]
pub(crate) struct CallOrigin {
    pub(crate) raw_project: Option<String>,
    pub(crate) walked_from: Option<PathBuf>,
    /// The folder the session started in, for a call without `projectPath`.
    pub(crate) session_start: Option<PathBuf>,
    pub(crate) boundaries: Arc<BoundaryCache>,
}

impl CallOrigin {
    /// The answer the call gets instead of `engine`'s, the open index of
    /// `root`: the not-indexed error when the folder the call walked up from
    /// is in a git repository of its own whose files the index does not hold.
    /// A failed probe of the index is the call's error.
    pub(crate) fn answer_instead(
        &self,
        engine: &CodeGraphEngine,
        root: &Path,
    ) -> Option<ToolResult> {
        let (Some(raw), Some(start)) = (self.raw_project.as_deref(), self.walked_from.as_deref())
        else {
            return None;
        };
        let GitBoundary::NestedRepository {
            root: repository,
            prefix,
        } = self.boundaries.boundary(start, root)
        else {
            return None;
        };
        match engine.store().has_files_under(&prefix) {
            Ok(true) => None,
            Ok(false) => Some(ToolResult::error(crate::roots::nested_repository_message(
                raw,
                &repository,
                root,
            ))),
            Err(error) => Some(ToolResult::error(format!("Tool execution failed: {error}"))),
        }
    }

    /// The other git worktree `root`'s index belongs to for this call, when
    /// the call's folder is in a linked worktree of `root`'s repository whose
    /// files the open index (`engine`) does not hold.
    pub(crate) fn worktree_mismatch(
        &self,
        engine: &CodeGraphEngine,
        root: &Path,
    ) -> Option<codegraph_watch::WorktreeIndexMismatch> {
        let start = match self.raw_project {
            Some(_) => self.walked_from.as_deref()?,
            None => self.session_start.as_deref()?,
        };
        let boundary = self.boundaries.boundary(start, root);
        codegraph_watch::borrowed_worktree(&boundary, root, |prefix| {
            engine.store().has_files_under(prefix)
        })
    }
}
