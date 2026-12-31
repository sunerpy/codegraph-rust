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
//! The file declaring the property may import the property's class through
//! a barrel: when the surface lane re-resolves the declaring file whole (a
//! barrel it imports through moved), the files whose sites into the
//! declaring file are on a line writing an indexed type go whole too
//! ([`indexed_readers`]).
//!
//! A type read through the import (G24, B 29): a local typed as
//! `lib.LRUCache`, or built as `new lib.LRUCache()`, after `import * as lib
//! from './lru-cache'`, or typed through an alias or a default import, calls
//! a method of the class the import binds, and while it declares none the
//! call is parked under its method's name, which a sync retries only while
//! few parked calls share it. An edit of the module refreshes the import's
//! site; a dependent of the JavaScript family one of whose refreshed sites
//! is on a line that writes such a binding (`* as lib`, `A as Named`,
//! `import T from`) has its parked member calls retried at their sites,
//! however many share a name.
//!
//! A class such a call reaches past the file it imports may gain the
//! method: the supertype of the class the import binds, a class a barrel
//! renames (`export { A as Named }`), an indexed type's property class read
//! through a namespace barrel. The call holds no edge into the edited file,
//! and its file's imports into it may not be refreshed, so every parked
//! call of the JavaScript family whose method's name a changed file's class
//! gained (a method it did not declare, by qualified name) is retried at
//! its site, however many share the name ([`gained_method_call_sites`]).
//! So is every call of the family through an imported value whose
//! declaration types it (`export const sys: ts.System`, `new System()`):
//! while the class lacks the method the call links the value itself
//! (`resolvedBy` `import`), an edge into the value's file, not the class's.
//!
//! No rows: the dependent sites say which files hold an edge into a changed
//! file. Each such file is read once, up to its last refreshed line, in
//! steps linear in what is read ([`step!`]); the indexed hop reads one query
//! of edges into each file it starts from; the parked member calls are one
//! query over the files they are retried for. The gained-method retry runs
//! only when a class gained a method: one scan of the names of the parked
//! references written with a `.` or `:`, then a row read and a retry for
//! each one whose name ends in a gained name, linear in those references;
//! and one pass over the `calls` edges import resolution made into
//! constants and variables, a site read for each and a retry for each
//! whose name ends in a gained name, linear in those edges.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{EdgeKind, Node, NodeKind};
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
    /// a binding the type is read through ([`writes_renamed_binding`]): their
    /// parked member calls are retried at their sites.
    pub(crate) renamed_importers: BTreeSet<String>,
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
        let (indexed, renamed) = reads_at(&text, &lines, last);
        if indexed {
            found.whole.insert(file.clone());
        } else if renamed {
            found.renamed_importers.insert(file.clone());
        }
    }
    found
}

/// Whether one of `text`'s `lines` (1-based, the last `last`) writes an
/// indexed type, and whether one writes a binding a type is read through:
/// the text is read from its start to the first line that writes an indexed
/// type, or to `last`.
fn reads_at(text: &str, lines: &BTreeSet<usize>, last: usize) -> (bool, bool) {
    let mut renamed = false;
    let mut indexed = false;
    for (index, line) in text.split('\n').take(last).enumerate() {
        step!(line.len() + 1);
        if !lines.contains(&(index + 1)) {
            continue;
        }
        indexed |= writes_indexed_type(line);
        renamed |= writes_renamed_binding(line);
        if indexed {
            break;
        }
    }
    (indexed, renamed)
}

/// Note under `file` the names of the TS/JS methods `after` declares that
/// `before` did not, by qualified name: what a call parked on the class may
/// now find.
pub(crate) fn note_gained_methods(
    gained: &mut BTreeMap<String, BTreeSet<String>>,
    file: &str,
    before: &[Node],
    after: &[Node],
) {
    if !is_esm_family_path(file) {
        return;
    }
    let had: BTreeSet<&str> = before
        .iter()
        .filter(|node| node.kind == NodeKind::Method)
        .map(|node| node.qualified_name.as_str())
        .collect();
    for node in after {
        if node.kind == NodeKind::Method && !had.contains(node.qualified_name.as_str()) {
            gained
                .entry(file.to_string())
                .or_default()
                .insert(node.name.clone());
        }
    }
}

/// The files of the JavaScript family to re-resolve whole because they read
/// an indexed type through one of `through`: one of their sites into it is
/// on a line that writes an indexed type ([`typed_dependents`]), or has no
/// coordinates to tell.
pub(crate) fn indexed_readers(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    through: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut sites: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    let mut whole = BTreeSet::new();
    for file in through.iter().filter(|file| is_esm_family_path(file)) {
        for found in store.reference_sites_dependent_on_file(file)? {
            match found.site {
                Some(site) => {
                    sites.entry(found.file_path).or_default().insert(site);
                }
                None if is_esm_family_path(&found.file_path) => {
                    whole.insert(found.file_path);
                }
                None => {}
            }
        }
    }
    whole.extend(typed_dependents(project_root, max_file_size, &sites).whole);
    Ok(whole)
}

/// The sites of the parked references of the JavaScript family whose
/// name's tail (`n.run`, `this.w.run`, `new C().run`) is one of `gained`,
/// the methods a changed file's class gained, with no ceiling: what a call
/// typed past the file it imports may now find. With them, the sites of
/// the calls of that family through an imported value whose tail is one of
/// `gained` (`sys.readFile` linked to an imported `sys` while its class
/// lacked the method): one step per such reference, linear in them.
pub(crate) fn gained_method_call_sites(
    store: &Store,
    gained: &[String],
) -> Result<BTreeMap<String, BTreeSet<ReferenceSite>>> {
    let mut sites: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    let parked = store
        .unresolved_ref_sites_by_name_tails(gained, &[])?
        .into_iter()
        .map(|(_, found)| found);
    let through_values = store.imported_value_call_sites_by_name_tails(gained)?;
    for found in parked.chain(through_values) {
        step!(1);
        if let Some(site) = found.site
            && is_esm_family_path(&found.file_path)
        {
            sites.entry(found.file_path).or_default().insert(site);
        }
    }
    Ok(sites)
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

/// Whether `line` writes a binding a type is read through rather than by
/// its declaration's name: a namespace import or re-export (`* as lib`), an
/// alias (`{ A as Named }`, `{ default as X }`) or a default import (`import
/// T from`, `import T, { a } from`).
fn writes_renamed_binding(line: &str) -> bool {
    writes_namespace_import(line) || writes_alias(line) || writes_default_import(line)
}

/// Whether `line` writes `name as name`: an identifier, `as` between
/// whitespace, and an identifier's first character.
fn writes_alias(line: &str) -> bool {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    line.match_indices(" as").any(|(at, _)| {
        let before = line[..at].trim_end();
        let after = &line[at + 3..];
        let rest = after.trim_start();
        step!(at - before.len() + after.len() - rest.len() + 1);
        before.ends_with(is_name)
            && after.starts_with(char::is_whitespace)
            && rest.starts_with(|c: char| is_name(c) && !c.is_ascii_digit())
    })
}

/// Whether `line` starts an import whose first binding is a default import:
/// `import`, then, past `type`, an identifier that is not `from`.
fn writes_default_import(line: &str) -> bool {
    step!(line.len());
    let Some(rest) = line.trim_start().strip_prefix("import") else {
        return false;
    };
    if !rest.starts_with(char::is_whitespace) {
        return false;
    }
    let rest = rest.trim_start();
    let rest = rest.strip_prefix("type ").map_or(rest, str::trim_start);
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    let after = rest[word.len()..].trim_start();
    !word.is_empty()
        && word != "from"
        && !word.starts_with(|c: char| c.is_ascii_digit())
        && (after.starts_with(',') || after.starts_with("from"))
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
        let line =
            "let y = items        [        0 ] *        count * as1 [ i ]    9 as        ( ;\n";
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

    /// The gained-method retry reads each parked reference whose name ends
    /// in a gained name once, however many share it: 600 and 6000 parked
    /// `n.run()` calls, with a tenth as many of another method and of
    /// another language, take steps linear in what is read, and every call
    /// of the JavaScript family past the 500 tail ceiling is returned; so
    /// is each of a tenth as many `v.run()` calls linked to an imported
    /// constant `v` by import resolution, and none of as many `v.other()`.
    #[test]
    fn the_gained_method_retry_takes_steps_linear_in_the_parked_calls() {
        use codegraph_core::types::{Language, UnresolvedRef};
        let dir = std::env::temp_dir().join(format!(
            "cg-ts-gained-retry-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let node = |id: &str, file: &str, language: Language| Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: file.to_string(),
            language,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let parked =
            |from: &str, name: String, line: usize, file: &str, language: Language| UnresolvedRef {
                id: None,
                from_node_id: from.to_string(),
                reference_name: name,
                reference_kind: EdgeKind::Calls,
                line: i64::try_from(line).expect("line"),
                col: 2,
                candidates: None,
                file_path: file.to_string(),
                language,
                is_function_ref: false,
                reference_subkind: None,
            };
        let measure = |n: usize| -> (usize, usize) {
            let mut store = Store::open(&dir.join(format!("index-{n}.db"))).expect("open");
            store
                .upsert_nodes(&[
                    node("function:noise", "src/noise.ts", Language::TypeScript),
                    node("function:py", "app.py", Language::Python),
                ])
                .expect("nodes");
            let mut rows = Vec::new();
            for index in 0..n {
                let name = format!("n{index}.run");
                rows.push(parked(
                    "function:noise",
                    name,
                    index + 1,
                    "src/noise.ts",
                    Language::TypeScript,
                ));
            }
            for index in 0..n / 10 {
                let other = format!("o{index}.other");
                rows.push(parked(
                    "function:noise",
                    other,
                    n + index + 1,
                    "src/noise.ts",
                    Language::TypeScript,
                ));
                let python = format!("p{index}.run");
                rows.push(parked(
                    "function:py",
                    python,
                    index + 1,
                    "app.py",
                    Language::Python,
                ));
            }
            store.insert_unresolved_refs(&rows).expect("refs");
            // Calls through an imported constant, linked to it and kept as
            // resolved references at their sites.
            let mut value = node("constant:v", "src/value.ts", Language::TypeScript);
            value.kind = NodeKind::Constant;
            store
                .upsert_nodes(&[
                    value,
                    node("function:use", "src/use.ts", Language::TypeScript),
                ])
                .expect("value nodes");
            let mut linked = Vec::new();
            let mut edges = Vec::new();
            for index in 0..n / 10 {
                for (offset, method) in [(0, "run"), (n, "other")] {
                    let line = offset + index + 1;
                    linked.push(parked(
                        "function:use",
                        format!("v.{method}"),
                        line,
                        "src/use.ts",
                        Language::TypeScript,
                    ));
                    edges.push(codegraph_core::types::Edge {
                        id: None,
                        source: "function:use".to_string(),
                        target: "constant:v".to_string(),
                        kind: EdgeKind::Calls,
                        metadata: Some(
                            serde_json::json!({ "confidence": 0.9, "resolvedBy": "import" }),
                        ),
                        line: Some(i64::try_from(line).expect("line")),
                        col: Some(2),
                        provenance: None,
                    });
                }
            }
            store.insert_unresolved_refs(&linked).expect("linked refs");
            store.insert_edges(&edges).expect("edges");
            let moved: Vec<i64> = store
                .all_unresolved_refs()
                .expect("rows")
                .into_iter()
                .filter(|row| row.file_path == "src/use.ts")
                .filter_map(|row| row.id)
                .collect();
            store
                .delete_resolved_unresolved_refs(&moved)
                .expect("resolved");
            STEPS.with(|steps| steps.set(0));
            let sites = gained_method_call_sites(&store, &["run".to_string()]).expect("sites");
            assert_eq!(
                sites.keys().collect::<Vec<_>>(),
                ["src/noise.ts", "src/use.ts"]
            );
            assert_eq!(sites["src/use.ts"].len(), n / 10);
            assert!(
                sites["src/use.ts"]
                    .iter()
                    .all(|site| site.line <= n as i64 / 10)
            );
            (
                STEPS.with(std::cell::Cell::get),
                sites.values().map(BTreeSet::len).sum(),
            )
        };
        let (small, small_sites) = measure(600);
        let (large, large_sites) = measure(6000);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!((small_sites, large_sites), (660, 6600));
        assert!(
            large <= small * 11,
            "steps grew faster than the parked calls: {small} for 600, {large} for 6000"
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
    fn renamed_bindings_are_a_namespace_an_alias_or_a_default_import() {
        for line in [
            "import * as lib from './lib';",
            "import { A as Named } from './x';",
            "  default as X,",
            "import T from './d';",
            "import type T, { a } from './d';",
        ] {
            assert!(writes_renamed_binding(line), "{line}");
        }
        for line in [
            "import { A } from './x';",
            "import type { A } from './x';",
            "import './side-effect';",
            "import(x).then(go);",
            "importer from;",
            "const n = a * asNumber;",
            "const r = 9 as (number);",
        ] {
            assert!(!writes_renamed_binding(line), "{line}");
        }
    }

    #[test]
    fn gained_methods_are_those_a_class_did_not_declare() {
        let node = |kind: NodeKind, name: &str, qualified: &str| Node {
            id: format!("{}:{qualified}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: qualified.to_string(),
            file_path: "src/a.ts".to_string(),
            language: codegraph_core::types::Language::TypeScript,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let before = [
            node(NodeKind::Class, "A", "A"),
            node(NodeKind::Method, "run", "A::run"),
        ];
        let after = [
            node(NodeKind::Class, "A", "A"),
            node(NodeKind::Method, "run", "A::run"),
            node(NodeKind::Method, "get", "A::get"),
            node(NodeKind::Method, "run", "B::run"),
            node(NodeKind::Function, "free", "free"),
        ];
        let mut gained = BTreeMap::new();
        note_gained_methods(&mut gained, "src/a.ts", &before, &after);
        note_gained_methods(&mut gained, "src/a.py", &before, &after);
        let names: BTreeSet<String> = ["get", "run"].map(String::from).into();
        assert_eq!(gained, BTreeMap::from([("src/a.ts".to_string(), names)]));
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
