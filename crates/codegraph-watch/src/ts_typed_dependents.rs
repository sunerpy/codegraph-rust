//! What unchanged TS/JS files read of a changed file through a typed
//! receiver, so that a sync re-resolves them as a fresh index would (B-TS3).
//!
//! An indexed type (upstream #2640):
//! A local or parameter annotated as one of a type's properties (`ed:
//! Widget['inputEditor']`) calls a method of the type that property is
//! declared with, read from the text of the file declaring `Widget`, and the
//! call's edge leads to a third file. An edit of the declaring file deletes
//! its nodes, so every edge into it, the annotation's reference to `Widget`
//! among them, is refreshed at its site ([`crate::sync`]'s dependent sites);
//! the call's own edge is not. A dependent file of the JavaScript family one
//! of whose refreshed sites is on a line that writes an indexed type
//! (`Name['key']`, `Name["key"]`) is re-resolved whole instead.
//!
//! A namespace import (G24): a local typed as `lib.LRUCache`, or built as
//! `new lib.LRUCache()`, after `import * as lib from './lru-cache'`, calls a
//! method of the class that module declares, and while it declares none the
//! call is parked under its method's name, which a sync retries only while
//! few parked calls share it. An edit of the module refreshes the import's
//! site; a dependent of the JavaScript family one of whose refreshed sites
//! is on a line that writes a namespace import (`* as lib`) has its parked
//! member calls retried at their sites, however many share a name.
//!
//! No rows: the dependent sites say which files hold an edge into a changed
//! file. Each such file is read once, up to its last refreshed line.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::EdgeKind;
use codegraph_store::Store;
use codegraph_store::queries::ReferenceSite;

/// What the dependents of a sync's changed files read through a typed
/// receiver ([`typed_dependents`]).
#[derive(Debug, Default)]
pub(crate) struct TypedDependents {
    /// The files to re-resolve whole: one of their refreshed sites is on a
    /// line that writes an indexed type ([`writes_indexed_type`]).
    pub(crate) whole: BTreeSet<String>,
    /// The other files one of whose refreshed sites is on a line that writes
    /// a namespace import ([`writes_namespace_import`]): their parked member
    /// calls are retried at their sites.
    pub(crate) namespace_importers: BTreeSet<String>,
}

/// [`TypedDependents`] of the files of `dependent_sites` of the JavaScript
/// family.
pub(crate) fn typed_dependents(
    project_root: &Path,
    max_file_size: u64,
    dependent_sites: &BTreeMap<String, BTreeSet<ReferenceSite>>,
) -> TypedDependents {
    let mut found = TypedDependents::default();
    for (file, sites) in dependent_sites {
        if sites.is_empty() || !is_esm_family_path(file) {
            continue;
        }
        let lines: BTreeSet<usize> = sites
            .iter()
            .filter_map(|site| usize::try_from(site.line).ok())
            .filter(|line| *line > 0)
            .collect();
        let Some(&last) = lines.last() else {
            continue;
        };
        let Ok((_, SourceText::Text(text))) = read_stored_source(project_root, file, max_file_size)
        else {
            continue;
        };
        let mut namespace = false;
        let mut indexed = false;
        for (index, line) in text.split('\n').take(last).enumerate() {
            if !lines.contains(&(index + 1)) {
                continue;
            }
            indexed |= writes_indexed_type(line);
            namespace |= writes_namespace_import(line);
            if indexed {
                break;
            }
        }
        if indexed {
            found.whole.insert(file.clone());
        } else if namespace {
            found.namespace_importers.insert(file.clone());
        }
    }
    found
}

/// The sites of the parked member calls (`cache.get`) of `files`.
pub(crate) fn parked_member_call_sites(
    store: &Store,
    files: &BTreeSet<String>,
) -> Result<BTreeMap<String, BTreeSet<ReferenceSite>>> {
    let files: Vec<String> = files.iter().cloned().collect();
    let mut sites: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    for reference in store.unresolved_refs_by_files(&files)? {
        if reference.reference_kind == EdgeKind::Calls && reference.reference_name.contains('.') {
            sites
                .entry(reference.file_path)
                .or_default()
                .insert(ReferenceSite {
                    from_node_id: reference.from_node_id,
                    line: reference.line,
                    col: reference.col,
                });
        }
    }
    Ok(sites)
}

/// Whether `line` writes a namespace import or re-export, `* as name`.
fn writes_namespace_import(line: &str) -> bool {
    line.match_indices('*').any(|(at, _)| {
        line[at + 1..]
            .trim_start()
            .strip_prefix("as")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    })
}

/// Whether a file is of the languages whose typed calls read an indexed
/// type (TypeScript, JavaScript, their JSX forms and ArkTS), by its name.
fn is_esm_family_path(file: &str) -> bool {
    let Some((_, extension)) = file.rsplit_once('.') else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "ets"
    )
}

/// Whether `line` writes an indexed type: a name or a type argument list's
/// `>`, then past whitespace `[` and, past whitespace, a quote
/// (`Widget['inputEditor']`, `Emitter<T>['event']`).
fn writes_indexed_type(line: &str) -> bool {
    let bytes = line.as_bytes();
    let is_name = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    bytes.iter().enumerate().any(|(at, &b)| {
        if b != b'[' {
            return false;
        }
        let before = line[..at].trim_end();
        let after = line[at + 1..].trim_start();
        before
            .as_bytes()
            .last()
            .copied()
            .is_some_and(|b| is_name(b) || b == b'>')
            && (after.starts_with('\'') || after.starts_with('"'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_types_are_a_name_a_bracket_and_a_quote() {
        assert!(writes_indexed_type(
            "export function edit(ed: Widget['inputEditor']) {"
        ));
        assert!(writes_indexed_type("let x: Emitter<T> [ \"event\" ];"));
        assert!(writes_indexed_type("let x: Props [ \"event\" ];"));
        assert!(!writes_indexed_type("const first = items[0];"));
        assert!(!writes_indexed_type("const list = ['a', 'b'];"));
        assert!(!writes_indexed_type("f(['a'])"));
    }

    #[test]
    fn namespace_imports_are_a_star_and_as() {
        assert!(writes_namespace_import("import * as lib from './lib';"));
        assert!(writes_namespace_import("export *  as  ns from './ns';"));
        assert!(!writes_namespace_import("import { a as b } from './lib';"));
        assert!(!writes_namespace_import("const n = a * asNumber;"));
        assert!(!writes_namespace_import("/* asides */"));
    }

    #[test]
    fn only_javascript_family_files_are_read() {
        assert!(is_esm_family_path("src/use.ts"));
        assert!(is_esm_family_path("src/Use.TSX"));
        assert!(is_esm_family_path("lib/a.mjs"));
        assert!(!is_esm_family_path("src/App.vue"));
        assert!(!is_esm_family_path("app.py"));
        assert!(!is_esm_family_path("Makefile"));
    }
}
