//! Python self and cls calls. Changing an assignment in a base can affect
//! users that have no edge to that file. A helper that the base imports
//! can also appear or go away while the base file stays unchanged.
use anyhow::Result;
use codegraph_core::types::{Language, Node, NodeKind};
use codegraph_store::{
    Store,
    queries::{FileReferenceSite, PythonImportAliases},
};
use std::collections::{BTreeMap, BTreeSet};

use super::{ClassHeadChanges, HeadsRow, python_subclasses, read_row};

pub(super) fn note_targets(names: &mut BTreeSet<String>, before: &[Node], after: &[Node]) {
    fn targets(nodes: &[Node]) -> BTreeSet<(&str, &str)> {
        nodes
            .iter()
            .filter(|n| {
                n.language == Language::Python
                    && n.name == n.qualified_name
                    && matches!(
                        n.kind,
                        NodeKind::Class
                            | NodeKind::Function
                            | NodeKind::Constant
                            | NodeKind::Variable
                    )
            })
            .map(|n| (n.name.as_str(), n.id.as_str()))
            .collect()
    }
    names.extend(
        targets(before)
            .symmetric_difference(&targets(after))
            .map(|(name, _)| name.to_string()),
    );
}

/// When the base itself changes, the walk's affected names include its
/// assigned attributes as well as its declared methods.
pub(super) fn extend_names(
    store: &Store,
    changes: &ClassHeadChanges,
    base: &Node,
    old: bool,
    names: &mut BTreeSet<String>,
) -> Result<()> {
    let stored;
    let row = if let Some(change) = changes.changes.get(&base.file_path) {
        if old {
            change.old_row.as_ref()
        } else {
            change.new_row.as_ref()
        }
    } else {
        stored = read_row(store, &base.file_path)?;
        stored.as_ref()
    };
    for entry in row
        .into_iter()
        .flat_map(|row| &row.entries)
        .filter(|e| e.name == base.name)
    {
        names.extend(entry.attributes.keys().cloned());
    }
    Ok(())
}

/// Collect every changed (class, attribute) pair, including a change to
/// the callable identity alone. Ignore assignment order.
fn changes_in(
    row: Option<&HeadsRow>,
) -> BTreeMap<(&str, &str), Vec<&Option<codegraph_resolve::class_heads::PythonFunction>>> {
    let mut out = BTreeMap::new();
    for entry in row.into_iter().flat_map(|r| &r.entries) {
        for (name, target) in &entry.attributes {
            out.entry((entry.name.as_str(), name.as_str()))
                .or_insert_with(Vec::new)
                .push(target);
        }
    }
    out
}

pub(super) fn sites(
    store: &Store,
    stored: &[(String, HeadsRow)],
    changes: &ClassHeadChanges,
    aliases: Option<&PythonImportAliases>,
    stored_refs: bool,
    single_stable_class_edit: bool,
    unchanged: &dyn Fn(&str) -> bool,
) -> Result<Vec<FileReferenceSite>> {
    let mut roots = BTreeSet::new();
    let mut names = BTreeSet::new();
    for change in changes.changes.values() {
        let before = changes_in(change.old_row.as_ref());
        let after = changes_in(change.new_row.as_ref());
        for key in before.keys().chain(after.keys()) {
            if before.get(key) != after.get(key) {
                roots.insert(key.0.to_string());
                names.insert(key.1.to_string());
            }
        }
    }
    if !changes.python_targets.is_empty() {
        for entry in stored
            .iter()
            .map(|(_, row)| row)
            .chain(changes.changes.values().filter_map(|c| c.new_row.as_ref()))
            .flat_map(|r| &r.entries)
        {
            for (member, value) in &entry.attributes {
                if let Some(value) = value
                    && value.module.is_some()
                    && changes.python_targets.contains(&value.name)
                {
                    roots.insert(entry.name.clone());
                    names.insert(member.clone());
                }
            }
        }
    }
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    if single_stable_class_edit
        && stored_refs
        && let (Some(root), Some(name)) = (roots.first(), names.first())
        && roots.len() == 1
        && names.len() == 1
        && only_opaque(stored, changes, root, name)
        && !store.python_call_may_have_answer(name)?
    {
        return Ok(Vec::new());
    }
    let read;
    let aliases = match aliases {
        Some(aliases) => aliases,
        None => {
            read = store.python_import_alias_map()?;
            &read
        }
    };
    let mut impacted = python_subclasses(stored, changes, &roots, aliases);
    impacted.extend(roots);
    let paths: Vec<_> = stored
        .iter()
        .filter(|(file, row)| {
            unchanged(file)
                && row.entries.iter().any(|entry| {
                    entry.language == Language::Python && impacted.contains(&entry.name)
                })
        })
        .map(|(path, _)| path.clone())
        .collect();
    if !stored_refs {
        return Ok(paths
            .into_iter()
            .map(|file_path| FileReferenceSite {
                file_path,
                site: None,
            })
            .collect());
    }
    let mut callers = Vec::new();
    let kinds = [NodeKind::Function, NodeKind::Method, NodeKind::Class];
    for nodes in store
        .node_names_and_spans_in_files(&paths, &kinds)?
        .into_values()
    {
        let mut members: Vec<_> = nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Class && impacted.contains(&n.name))
            .map(|n| (n.start_line, n.end_line))
            .collect();
        members.sort_unstable();
        let mut through = 0;
        for (_, end) in &mut members {
            through = through.max(*end);
            *end = through;
        }
        for node in nodes {
            if let Some(i) = members
                .partition_point(|&(start, _)| start <= node.start_line)
                .checked_sub(1)
                && node.end_line <= members[i].1
            {
                callers.push(node.id);
            }
        }
    }
    store
        .stored_call_sites_from_nodes(&callers, Some(&names.into_iter().collect::<Vec<_>>()))
        .map_err(Into::into)
}

/// A lone opaque write cannot give a parked call a target. Removing one
/// cannot uncover a function bound to the same attribute in another base
/// when all of the project's bindings are opaque. Require one root in each
/// tree and the same declared heads on both sides.
fn only_opaque(
    stored: &[(String, HeadsRow)],
    changes: &ClassHeadChanges,
    root: &str,
    name: &str,
) -> bool {
    if changes.changes.len() != 1 {
        return false;
    }
    let Some(change) = changes.changes.values().next() else {
        return false;
    };
    let (Some(before), Some(after)) = (&change.old_row, &change.new_row) else {
        return false;
    };
    let count = |row: &HeadsRow| {
        row.entries
            .iter()
            .filter(|e| e.language == Language::Python && e.name == root)
            .count()
    };
    if count(before) != 1 || count(after) != 1 || stored.iter().any(|(_, row)| count(row) != 0) {
        return false;
    }
    if stored
        .iter()
        .map(|(_, row)| row)
        .chain([before, after])
        .flat_map(|r| &r.entries)
        .any(|e| e.attributes.get(name).is_some_and(Option::is_some))
    {
        return false;
    }
    let opaque = |row: &HeadsRow| {
        row.entries.iter().any(|e| {
            e.language == Language::Python && e.name == root && e.attributes.contains_key(name)
        })
    };
    opaque(before) != opaque(after)
}
