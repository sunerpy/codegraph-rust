//! `codegraph implementations <symbol>`: the types that implement or extend
//! a trait, interface or class (upstream `08b187aa`, #2833). It is the first
//! question when a call crosses a trait boundary, and one `impact` cannot
//! answer, since it lists implementors with dependents and tests alike.
//!
//! The symbol is looked up and its definitions grouped as `callers` and
//! `impact` do it ([`symbol_targets`], [`group_definitions`]), keeping only
//! the definitions that can have a type hierarchy. The first definition of
//! each group is the focus of the hierarchy walk the viewer draws
//! ([`build_type_hierarchy`]), whose subtypes are listed breadth-first up to
//! `--depth` levels.
//!
//! A subtype is test code by [`TestCode`]: its path, its qualified name, and
//! for Rust the `#[cfg(test)]` modules of its source. A source is read only
//! from a file that stays inside the project through its links, is within the
//! project's `indexing.max_file_size`, and keeps the size and mtime it was
//! indexed with, or else its content hash ([`fresh_source`]); any other file
//! is judged by its path and qualified name. When the project's configuration
//! cannot be loaded, the limit falls back to the default, as the line-drift
//! check's does, so a file the index holds only as a size stamp under a lower
//! configured limit can then be read.

use std::cell::OnceCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use codegraph_core::containment::{Containment, containment};
use codegraph_core::display::{escape_name, node_name, node_qualified_name};
use codegraph_core::freshness::{source_matches, stat_matches};
use codegraph_core::project_path::join_within_root;
use codegraph_core::source_file::{SourceText, read_source_file};
use codegraph_core::types::Node;
use codegraph_graph::branch_guards::MAX_PARSE_BYTES;
use codegraph_graph::graph::group_definitions;
use codegraph_graph::hierarchy::{
    HierarchyEntry, MAX_DESCENDANT_DEPTH, MAX_DESCENDANTS, build_type_hierarchy, can_have_hierarchy,
};
use codegraph_graph::testcode::TestCode;
use codegraph_store::Store;
use serde_json::{Value, json};

use crate::line_drift::project_max_file_size;
use crate::symbol_targets;

/// One definition's answer: its group, and its subtypes up to the depth
/// asked for.
struct Definition {
    group: Vec<Node>,
    rows: Vec<Row>,
    direct_subtypes: usize,
    bounded: bool,
}

/// One subtype of a definition.
struct Row {
    entry: HierarchyEntry,
    /// The name of the supertype the subtype is reached through, from depth
    /// 2 on.
    via: Option<String>,
    test: bool,
}

pub(crate) fn cmd_implementations(
    symbol: String,
    path: Option<PathBuf>,
    file: Option<String>,
    depth: usize,
    json_output: bool,
) -> Result<()> {
    let project = crate::resolve_required_project(path)?;
    let store = crate::open_store(&project)?;
    let depth = depth.clamp(1, MAX_DESCENDANT_DEPTH);
    let found = symbol_targets::lookup_symbol_targets(&store, &project, &symbol)?.nodes;
    if found.is_empty() {
        bail!(crate::lookup_symbol_not_found_message(&symbol));
    }
    let types: Vec<Node> = found
        .iter()
        .filter(|node| can_have_hierarchy(node))
        .cloned()
        .collect();
    if types.is_empty() {
        let message = format!(
            "\"{symbol}\" is {} - not a type something can implement or extend.",
            describe(&found[0])
        );
        if json_output {
            crate::print_json_pretty(&json!({
                "symbol": symbol,
                "depth": depth,
                "targets": [],
                "ambiguous": false,
                "file": file,
                "filteredOut": false,
                "note": message,
                "definitions": [],
            }))?;
        } else {
            println!("{message}");
        }
        return Ok(());
    }

    let grouped = group_definitions(&types, file.as_deref());
    let note = grouped.filtered_out.then(|| {
        format!(
            "no definition of \"{symbol}\" matches file \"{}\" - showing all definitions instead",
            file.as_deref().unwrap_or_default()
        )
    });
    let walks: Vec<(Vec<Node>, Option<_>)> = grouped
        .groups
        .into_iter()
        .map(|group| {
            let hierarchy = build_type_hierarchy(&store, &group[0]);
            (group, hierarchy)
        })
        .collect();
    let mut tests = TestCode::new(fresh_source(&store, &project));
    tests.prepare(walks.iter().flat_map(|(_, hierarchy)| {
        hierarchy
            .iter()
            .flat_map(|hierarchy| &hierarchy.descendants)
            .filter(|entry| entry.depth <= depth)
            .map(|entry| &entry.node)
    }));
    let definitions: Vec<Definition> = walks
        .into_iter()
        .map(|(group, hierarchy)| {
            let Some(hierarchy) = hierarchy else {
                return Definition {
                    group,
                    rows: Vec::new(),
                    direct_subtypes: 0,
                    bounded: false,
                };
            };
            let mut names: HashMap<&str, &str> =
                HashMap::from([(hierarchy.focus.id.as_str(), hierarchy.focus.name.as_str())]);
            for entry in &hierarchy.descendants {
                names.insert(entry.node.id.as_str(), entry.node.name.as_str());
            }
            let rows = hierarchy
                .descendants
                .iter()
                .filter(|entry| entry.depth <= depth)
                .map(|entry| Row {
                    via: if entry.depth > 1 {
                        names
                            .get(entry.parent_id.as_str())
                            .map(|name| name.to_string())
                    } else {
                        None
                    },
                    test: tests.is_test_code(&entry.node),
                    entry: entry.clone(),
                })
                .collect();
            Definition {
                group,
                rows,
                direct_subtypes: hierarchy.direct_subtypes,
                bounded: hierarchy.bounded,
            }
        })
        .collect();

    if json_output {
        let answer = Answer {
            symbol: &symbol,
            depth,
            file: file.as_deref(),
            filtered_out: grouped.filtered_out,
            note: note.as_deref(),
        };
        print_json(&answer, &definitions)
    } else {
        print_text(depth, note.as_deref(), &definitions);
        Ok(())
    }
}

/// `kind name (language) - file:line`, upstream's `describeSymbolNode`.
fn describe(node: &Node) -> String {
    let name = if node.qualified_name.is_empty() {
        node_name(node)
    } else {
        node_qualified_name(node)
    };
    format!(
        "{} {name} ({}) - {}:{}",
        node.kind,
        node.language,
        escape_name(&node.file_path),
        node.start_line
    )
}

/// What an answer was asked and how its definitions were narrowed.
struct Answer<'a> {
    symbol: &'a str,
    depth: usize,
    file: Option<&'a str>,
    filtered_out: bool,
    note: Option<&'a str>,
}

fn print_json(answer: &Answer, definitions: &[Definition]) -> Result<()> {
    let targets: Vec<Value> = definitions
        .iter()
        .flat_map(|definition| &definition.group)
        .map(|node| crate::definition_json(std::slice::from_ref(node))["definition"].clone())
        .collect();
    let answers: Vec<Value> = definitions
        .iter()
        .map(|definition| {
            let mut value = crate::definition_json(&definition.group);
            let object = value.as_object_mut().expect("definition JSON is object");
            object.insert(
                "directSubtypes".to_string(),
                json!(definition.direct_subtypes),
            );
            object.insert("bounded".to_string(), json!(definition.bounded));
            object.insert(
                "implementations".to_string(),
                definition.rows.iter().map(row_json).collect(),
            );
            value
        })
        .collect();
    crate::print_json_pretty(&json!({
        "symbol": answer.symbol,
        "depth": answer.depth,
        "targets": targets,
        "ambiguous": definitions.len() > 1,
        "file": answer.file,
        "filteredOut": answer.filtered_out,
        "note": answer.note,
        "definitions": answers,
    }))
}

/// A subtype's JSON row, upstream's fields: `via` only from depth 2 on.
fn row_json(row: &Row) -> Value {
    let node = &row.entry.node;
    let mut value = json!({
        "name": node.name,
        "kind": node.kind,
        "filePath": node.file_path,
        "startLine": node.start_line,
        "qualifiedName": node.qualified_name,
        "language": node.language,
        "relation": row.entry.relation.as_str(),
        "depth": row.entry.depth,
        "test": row.test,
        "synthesized": row.entry.synthesized,
    });
    if let Some(via) = &row.via {
        value["via"] = json!(via);
    }
    value
}

fn print_text(depth: usize, note: Option<&str>, definitions: &[Definition]) {
    if let Some(note) = note {
        println!("Note: {note}");
    }
    for definition in definitions {
        let deeper = if depth > 1 {
            format!(", {} within {depth} levels", definition.rows.len())
        } else {
            String::new()
        };
        println!(
            "\nImplementations of {} - {} direct{deeper}:\n",
            describe(&definition.group[0]),
            definition.direct_subtypes
        );
        if definition.rows.is_empty() {
            println!("  (none in the index)");
        }
        for row in &definition.rows {
            let node = &row.entry.node;
            let tags = [
                row.test.then_some("[test]"),
                row.entry.synthesized.then_some("[synthesized]"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
            let tags = if tags.is_empty() {
                tags
            } else {
                format!("  {tags}")
            };
            let via = row
                .via
                .as_deref()
                .map(|via| format!(" {via}"))
                .unwrap_or_default();
            println!(
                "  {}{:<12}{}  {}{via}  {}:{}{tags}",
                "  ".repeat(row.entry.depth - 1),
                node.kind,
                node_name(node),
                row.entry.relation.as_str(),
                escape_name(&node.file_path),
                node.start_line
            );
        }
        if definition.bounded {
            println!(
                "\n  …the walk stops at {MAX_DESCENDANTS} subtypes or {MAX_DESCENDANT_DEPTH} levels; more exist."
            );
        }
        println!();
    }
}

/// The reader [`TestCode`] judges by: a project file's source when it may be
/// read, and `None` otherwise. A file is read only when its stored path stays
/// inside the project through its links ([`containment`]), and its source is
/// used only when it is the file its record holds: one that keeps the size and
/// millisecond mtime ([`stat_matches`]) or else the content hash
/// ([`source_matches`]) of its record, so a file written again with the same
/// bytes is still read. A file whose content changed since the last sync, or
/// one a link leads out of the project, is judged by its path alone. So is a
/// file above the project's `indexing.max_file_size`
/// ([`project_max_file_size`]), which the index holds as a size stamp rather
/// than as source, and one above [`MAX_PARSE_BYTES`], which the reading
/// judges by its path anyway: neither is read.
fn fresh_source<'a>(
    store: &'a Store,
    project: &'a Path,
) -> impl FnMut(&str) -> Option<String> + 'a {
    let canonical_root: OnceCell<Option<PathBuf>> = OnceCell::new();
    let max_bytes: OnceCell<u64> = OnceCell::new();
    move |file_path: &str| {
        let canonical_root = canonical_root
            .get_or_init(|| fs::canonicalize(project).ok())
            .as_deref()?;
        if containment(project, canonical_root, file_path) != Containment::Inside {
            return None;
        }
        let path = join_within_root(project, file_path).ok()?;
        let record = store.file_by_path(file_path).ok()??;
        let max_bytes =
            *max_bytes.get_or_init(|| project_max_file_size(project).min(MAX_PARSE_BYTES as u64));
        let (metadata, source) = read_source_file(&path, file_path, max_bytes).ok()?;
        // A file with another stamp is still the indexed one when its bytes
        // hash as the record's do: a sync that finds the same bytes keeps the
        // old stamp.
        let indexed = stat_matches(&record, &metadata) || source_matches(&record, &source);
        match source {
            SourceText::Text(text) if indexed => Some(text),
            _ => None,
        }
    }
}
