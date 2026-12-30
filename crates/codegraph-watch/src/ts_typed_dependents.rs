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
//! file. Each such file is read once, up to its last refreshed line, in
//! steps linear in what is read ([`step!`]); the parked member calls of a
//! namespace importer are one query over those files.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::EdgeKind;
use codegraph_store::Store;
use codegraph_store::queries::ReferenceSite;

#[cfg(test)]
thread_local! {
    /// The steps the line readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only: each byte a line reader looks
/// at. The tests bound the steps by the text read, so a reading that grows
/// faster than its input fails them however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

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
        let (indexed, namespace) = reads_at(&text, &lines, last);
        if indexed {
            found.whole.insert(file.clone());
        } else if namespace {
            found.namespace_importers.insert(file.clone());
        }
    }
    found
}

/// Whether one of `text`'s `lines` (1-based, the last `last`) writes an
/// indexed type, and whether one writes a namespace import: the text is read
/// from its start to the first line that writes an indexed type, or to
/// `last`.
fn reads_at(text: &str, lines: &BTreeSet<usize>, last: usize) -> (bool, bool) {
    let mut namespace = false;
    let mut indexed = false;
    for (index, line) in text.split('\n').take(last).enumerate() {
        step!(line.len() + 1);
        if !lines.contains(&(index + 1)) {
            continue;
        }
        indexed |= writes_indexed_type(line);
        namespace |= writes_namespace_import(line);
        if indexed {
            break;
        }
    }
    (indexed, namespace)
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
    step!(line.len());
    line.match_indices('*').any(|(at, _)| {
        let rest = line[at + 1..].trim_start();
        step!(line.len() - at - rest.len());
        rest.strip_prefix("as")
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
        step!(1);
        if b != b'[' {
            return false;
        }
        let before = line[..at].trim_end();
        let after = line[at + 1..].trim_start();
        step!(at - before.len() + (line.len() - at - 1 - after.len()));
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

    /// The readers' steps are linear in the text: `n` lines, each a site,
    /// with brackets and stars after runs of spaces that write neither an
    /// indexed type nor a namespace import, so every line is read whole.
    #[test]
    fn the_line_readers_take_steps_linear_in_the_text() {
        let line = "let y = items        [        0 ] *        count * as1 [ i ];\n";
        let measure = |n: usize| {
            let text = line.repeat(n);
            let lines: BTreeSet<usize> = (1..=n).collect();
            STEPS.with(|steps| steps.set(0));
            assert_eq!(reads_at(&text, &lines, n), (false, false));
            STEPS.with(std::cell::Cell::get)
        };
        let small = measure(200);
        let large = measure(2000);
        assert!(
            large <= small * 11,
            "steps grew faster than the text: {small} for 200 lines, {large} for 2000"
        );
    }

    #[test]
    fn the_scan_stops_at_an_indexed_type_and_sees_a_namespace_import_before_it() {
        let text = "import * as lib from './lib';\nlet ed: Widget['input'];\nimport * as other from './o';\n";
        let all: BTreeSet<usize> = (1..=3).collect();
        assert_eq!(reads_at(text, &all, 3), (true, true));
        let only_first: BTreeSet<usize> = [1].into_iter().collect();
        assert_eq!(reads_at(text, &only_first, 1), (false, true));
        let last_only: BTreeSet<usize> = [3].into_iter().collect();
        assert_eq!(
            reads_at("let a = 1;\nlet b = 2;\nlet c = 3;\n", &last_only, 3),
            (false, false)
        );
    }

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
