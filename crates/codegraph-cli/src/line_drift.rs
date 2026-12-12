//! Which files of a `callers`, `callees` or `impact` answer changed on disk
//! after they were last indexed (upstream `619b5a62`, #3344).
//!
//! These commands print line numbers straight from the index, with no watcher
//! behind them, so after an edit and before a sync a line can point at other
//! code. Every file whose lines an answer prints is checked against its record
//! the way the MCP views check one ([`codegraph_core::freshness`]): the same
//! size and millisecond mtime mean unchanged, with no read, and only a
//! mismatch reads the file and compares its hash, so a file written again with
//! the same bytes is not a change. A file that is gone counts as changed, and
//! so does one whose size or mtime moved and that cannot be read, and one the
//! index keeps no record of. A file that cannot be read but keeps its indexed
//! size and mtime is taken as unchanged, where the MCP views, which read every
//! file they serve, flag it. A stored path that leads outside the project
//! root, lexically or through a link, is never read and is not counted, as the
//! MCP views list its stored rows as they are.
//!
//! The changed files are named in one warning line on stderr, with or without
//! `--json`, so stdout stays as it was: first the files of the definitions,
//! in the order of `targets`, then those of the rows. Text output can print
//! them in another order. Under `--json` every entry that carries a
//! `filePath` carries `changedOnDisk` as well.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use codegraph_core::config::{Config, DEFAULT_MAX_FILE_SIZE};
use codegraph_core::display::escape_name;
use codegraph_core::freshness::{source_matches, stat_matches};
use codegraph_core::project_path::join_within_root;
use codegraph_core::source_file::read_source_file;
use codegraph_store::Store;
use serde_json::Value;

/// How many changed files the warning names before it counts the rest.
const NAMED_IN_WARNING: usize = 5;

/// The files of one answer that changed on disk since they were last indexed.
pub(crate) struct ChangedOnDisk {
    changed: HashSet<String>,
    /// The changed files: first the files of the definitions, in the order
    /// of `targets`, then those of the rows.
    order: Vec<String>,
}

impl ChangedOnDisk {
    /// Check `files`, the stored paths whose lines an answer prints, each
    /// once.
    pub(crate) fn check<'a>(
        store: &Store,
        project: &Path,
        files: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self> {
        let mut checker = Checker {
            store,
            root: project,
            canonical_root: None,
            max_file_size: None,
        };
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        for file in files {
            if seen.insert(file) && checker.changed(file)? {
                order.push(file.to_string());
            }
        }
        Ok(Self {
            changed: order.iter().cloned().collect(),
            order,
        })
    }

    /// Set `changedOnDisk` on `entry` from its `filePath`.
    pub(crate) fn mark(&self, entry: &mut Value) {
        if let Some(object) = entry.as_object_mut() {
            let changed = object
                .get("filePath")
                .and_then(Value::as_str)
                .is_some_and(|file| self.changed.contains(file));
            object.insert("changedOnDisk".to_string(), Value::Bool(changed));
        }
    }

    /// `entry` with `changedOnDisk` set from its `filePath`.
    pub(crate) fn marked(&self, mut entry: Value) -> Value {
        self.mark(&mut entry);
        entry
    }

    /// Print the warning on stderr when any file changed.
    pub(crate) fn warn(&self) {
        if let Some(warning) = self.warning() {
            eprintln!("warning: {warning}");
        }
    }

    /// The one line that names the changed files, written as text output
    /// writes a stored path: the first [`NAMED_IN_WARNING`] by name, the rest
    /// counted.
    fn warning(&self) -> Option<String> {
        let count = self.order.len();
        if count == 0 {
            return None;
        }
        let mut named = self
            .order
            .iter()
            .take(NAMED_IN_WARNING)
            .map(|file| escape_name(file))
            .collect::<Vec<_>>()
            .join(", ");
        if count > NAMED_IN_WARNING {
            named.push_str(&format!(" and {} more", count - NAMED_IN_WARNING));
        }
        Some(if count == 1 {
            format!(
                "{named} changed on disk after it was last indexed, so line numbers from it may be off; run `codegraph sync` to update the index"
            )
        } else {
            format!(
                "{count} files changed on disk after they were last indexed ({named}), so line numbers from them may be off; run `codegraph sync` to update the index"
            )
        })
    }
}

/// What checking one answer's files needs: the project, and, once a file has
/// to be read, the root's canonical form and the project's size limit.
struct Checker<'a> {
    store: &'a Store,
    root: &'a Path,
    canonical_root: Option<PathBuf>,
    max_file_size: Option<u64>,
}

impl Checker<'_> {
    /// Whether the stored path `file` changed on disk since it was last
    /// indexed.
    fn changed(&mut self, file: &str) -> Result<bool> {
        let Ok(path) = join_within_root(self.root, file) else {
            // The stored path itself leaves the root: never read, not counted.
            return Ok(false);
        };
        let record = self.store.file_by_path(file)?;
        if let Some(record) = &record
            && let Ok(metadata) = fs::metadata(&path)
            && metadata.is_file()
            && stat_matches(record, &metadata)
        {
            return Ok(false);
        }
        // Only a file that has to be read pays for following its links.
        match fs::canonicalize(&path) {
            Ok(real) if real.starts_with(self.canonical_root()) => {}
            // A link leads out of the root: never read, not counted.
            Ok(_) => return Ok(false),
            // Gone, or not readable.
            Err(_) => return Ok(true),
        }
        let Some(record) = record else {
            return Ok(true);
        };
        let max_file_size = self.max_file_size();
        Ok(match read_source_file(&path, file, max_file_size) {
            Ok((_, source)) => !source_matches(&record, &source),
            Err(_) => true,
        })
    }

    /// The project root canonicalized, or as given when that fails: a root
    /// that does not resolve holds no file that does.
    fn canonical_root(&mut self) -> &Path {
        let root = self.root;
        self.canonical_root
            .get_or_insert_with(|| fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()))
    }

    /// The project's [`project_max_file_size`], loaded once.
    fn max_file_size(&mut self) -> u64 {
        let root = self.root;
        *self
            .max_file_size
            .get_or_insert_with(|| project_max_file_size(root))
    }
}

/// The size limit the files of the project at `root` were hashed against:
/// its configured `indexing.max_file_size`, or the default when its
/// configuration does not load.
pub(crate) fn project_max_file_size(root: &Path) -> u64 {
    crate::index_paths(root)
        .and_then(|paths| Config::load_for_paths(None, &paths))
        .map(|config| config.indexing.max_file_size)
        .unwrap_or(DEFAULT_MAX_FILE_SIZE)
}
