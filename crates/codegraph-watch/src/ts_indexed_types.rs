//! Which unchanged TS/JS files read a changed file's property declarations
//! through an indexed type, so that a sync re-resolves them as a fresh index
//! would (B-TS3, upstream #2640).
//!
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
//! No rows: the dependent sites say which files hold an edge into a changed
//! file. Each such file is read once, up to its last refreshed line, and only
//! when one of its sites' lines may hold an indexed type.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_store::queries::ReferenceSite;

/// The files of `dependent_sites` to re-resolve whole: those of the
/// JavaScript family one of whose sites is on a line that writes an indexed
/// type ([`writes_indexed_type`]).
pub(crate) fn indexed_type_readers(
    project_root: &Path,
    max_file_size: u64,
    dependent_sites: &BTreeMap<String, BTreeSet<ReferenceSite>>,
) -> BTreeSet<String> {
    let mut readers = BTreeSet::new();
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
        if text
            .split('\n')
            .take(last)
            .enumerate()
            .any(|(index, line)| lines.contains(&(index + 1)) && writes_indexed_type(line))
        {
            readers.insert(file.clone());
        }
    }
    readers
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
    fn only_javascript_family_files_are_read() {
        assert!(is_esm_family_path("src/use.ts"));
        assert!(is_esm_family_path("src/Use.TSX"));
        assert!(is_esm_family_path("lib/a.mjs"));
        assert!(!is_esm_family_path("src/App.vue"));
        assert!(!is_esm_family_path("app.py"));
        assert!(!is_esm_family_path("Makefile"));
    }
}
