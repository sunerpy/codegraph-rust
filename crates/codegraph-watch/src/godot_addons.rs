//! The default `ignore_dirs` skips `addons` only in a Godot project: the
//! folder beside a `project.godot` (`codegraph_core::config::is_godot_addons_dir`).
//! So a `project.godot` that comes or goes moves the files of the `addons/`
//! beside it in or out of scope, though none of them changed. A sync handed
//! such a `project.godot` hands the folder's files, indexed and on disk, to
//! its per-path pass, which keeps or drops each as the scan would; the
//! watcher watches the folder again when it is back in scope.
//!
//! A nested `.git` file moves its folder the same way: one that names a
//! worktree makes the folder a linked worktree, pruned whole
//! (`codegraph_core::config::is_linked_worktree_dir`), so a sync handed such
//! a `.git` hands the folder's files to its per-path pass too.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use codegraph_core::project_path::join_within_root;
use codegraph_store::Store;

use crate::policy::WatchPolicy;

/// The files of every `addons/` folder beside a `project.godot` among
/// `requested` (project paths): the indexed ones below the folder, and the
/// regular files on disk below it in the directories the policy watches,
/// without following a link. Sorted, so the per-path pass meets them in one
/// order.
pub(crate) fn files_beside_changed_projects<'a>(
    store: &Store,
    project_root: &Path,
    policy: &WatchPolicy,
    requested: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<PathBuf>> {
    let folders = requested
        .into_iter()
        .filter_map(|relative| policy.godot_addons_beside(relative))
        .collect::<BTreeSet<_>>();
    files_of_folders(store, project_root, policy, &folders)
}

/// The files of every folder holding a `.git` among `requested` (project
/// paths) whose parent the policy watches (`WatchPolicy::git_pointer_dir`),
/// found as [`files_beside_changed_projects`] finds an `addons/` folder's.
pub(crate) fn files_below_changed_git_pointers<'a>(
    store: &Store,
    project_root: &Path,
    policy: &WatchPolicy,
    requested: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<PathBuf>> {
    let folders = requested
        .into_iter()
        .filter_map(|relative| policy.git_pointer_dir(relative))
        .collect::<BTreeSet<_>>();
    files_of_folders(store, project_root, policy, &folders)
}

/// The indexed files below each of `folders` (project paths), and the
/// regular files on disk below them in the directories the policy watches,
/// sorted.
fn files_of_folders(
    store: &Store,
    project_root: &Path,
    policy: &WatchPolicy,
    folders: &BTreeSet<String>,
) -> Result<Vec<PathBuf>> {
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    let mut files = BTreeSet::new();
    for path in store.file_paths()? {
        if folders.iter().any(|folder| {
            path.strip_prefix(folder.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        }) {
            files.insert(path);
        }
    }
    for folder in folders {
        walk(project_root, policy, folder, &mut files);
    }
    Ok(files
        .into_iter()
        .map(|relative| project_root.join(relative))
        .collect())
}

/// The regular files below `folder` (a project path) on disk, in the
/// directories `policy` watches, links neither followed nor listed.
fn walk(project_root: &Path, policy: &WatchPolicy, folder: &str, files: &mut BTreeSet<String>) {
    let mut pending = vec![folder.to_string()];
    while let Some(dir) = pending.pop() {
        if !policy.should_watch_dir(&dir) {
            continue;
        }
        let Ok(path) = join_within_root(project_root, &dir) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let relative = format!("{dir}/{name}");
            if file_type.is_dir() {
                pending.push(relative);
            } else if file_type.is_file() {
                files.insert(relative);
            }
        }
    }
}
