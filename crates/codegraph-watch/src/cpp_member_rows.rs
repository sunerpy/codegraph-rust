//! The C/C++ member rows of a project's files
//! ([`codegraph_resolve::cpp_member_rows`]): what typing a receiver in one
//! file reads of another file's text.
//!
//! An `auto` local or a chained call reads the return type another file's
//! function declaration writes (upstream #2532, #2556). The text is gone
//! once a file changes on disk, so every full index and migration writes a
//! row per C/C++ file ([`CppMemberRow`]), and a sync compares each changed
//! file's row with its new text. Seeds for the C/C++ name lane
//! ([`crate::cpp_dependents`]), which re-resolves whole every unchanged
//! C/C++ file whose text mentions one:
//!
//! - **Changed readings:** each name whose entries with a readable return
//!   type came, went, moved to another qualified name or read otherwise;
//!   every such name of the file's rows when its usings changed.
//! - **Mentions:** each name whose entry, in an unchanged file's row or a
//!   changed file's new one, writes a name the other C/C++ lanes saw change
//!   (an alias, a type that came or went, a class whose bases changed), whose
//!   lookup from the declaration may now come out otherwise.
//!
//! A name that is no identifier (`operator<<`, `~Foo`) seeds its first
//! identifier, which a call spelling it writes. The rows are written last,
//! with the other rows; an index without the C/C++ marker at its version
//! rebuilds them all, and re-resolves every C/C++ file once.
//!
//! Cost: a changed file's row reads each of its functions' first lines and
//! the three above them once; the seeds compare the rows' entries by name
//! once; the mentions, asked only when another lane saw a change, decode
//! every stored row once and read each entry's return type once.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node};
use codegraph_resolve::cpp_member_rows::{CppMemberRow, ROW_KEY_PREFIX, has_row, row_key};
use codegraph_store::Store;

use crate::cpp_dependents::identifiers;

/// `source`'s row, `None` when it records nothing: a file in neither C nor
/// C++, one with no function and no using, or one that is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<CppMemberRow> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<CppMemberRow> {
    if !has_row(language) {
        return None;
    }
    let row = CppMemberRow::of(text, nodes);
    (!row.is_empty()).then_some(row)
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, CppMemberRow)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&row_key(path), &row.encode())?;
    }
    Ok(())
}

fn read_row(store: &Store, path: &str) -> Result<Option<CppMemberRow>> {
    Ok(store
        .get_project_metadata(&row_key(path))?
        .and_then(|value| CppMemberRow::decode(&value)))
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<CppMemberRow>,
    new_row: Option<CppMemberRow>,
}

/// What a sync's changed files held for their rows.
#[derive(Debug, Default)]
pub(crate) struct CppMemberChanges {
    changes: BTreeMap<String, Change>,
}

impl CppMemberChanges {
    /// `path` changed (its old row still in the store) to `new` (its
    /// language, text and nodes), or left the index (`None`).
    pub(crate) fn note(
        &mut self,
        store: &Store,
        path: &str,
        new: Option<(Language, &SourceText, &[Node])>,
    ) -> Result<()> {
        let old_row = read_row(store, path)?;
        let new_row = match new {
            Some((language, source, nodes)) => row_of(language, source, nodes),
            None => None,
        };
        if old_row.is_none() && new_row.is_none() && !self.changes.contains_key(path) {
            return Ok(());
        }
        // A file changed twice in one sync keeps what it held before the
        // first change.
        let change = self
            .changes
            .entry(path.to_string())
            .or_insert_with(|| Change {
                old_row,
                ..Change::default()
            });
        change.new_row = new_row;
        Ok(())
    }
}

/// The name the name lane scans for a function named `name`: the name, or
/// for one that is no identifier its first identifier.
fn scan_key(name: &str) -> Option<String> {
    identifiers(name).next().map(str::to_string)
}

/// Each name's `(qualified name, reading)` entries of `row` whose return
/// type is readable, in file order. A function whose return type reads as
/// nothing (`void`, a constructor, `auto`) types no receiver, so it coming,
/// going or changing otherwise moves no reading of another file.
fn entries_by_name(row: Option<&CppMemberRow>) -> BTreeMap<&str, Vec<(&str, &str)>> {
    let mut out: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (name, qualified, reading) in row.map(|row| row.returns.as_slice()).unwrap_or_default() {
        if CppMemberRow::written_return(reading).is_empty() {
            continue;
        }
        out.entry(name.as_str())
            .or_default()
            .push((qualified.as_str(), reading.as_str()));
    }
    out
}

/// What a sync's C/C++ member rows call for.
#[derive(Debug, Default)]
pub(crate) struct CppMemberRefresh {
    /// Seeds for the C/C++ name lane: the changed readings' names.
    pub(crate) names: HashSet<String>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<CppMemberRow>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl CppMemberRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = row_key(path);
            match row {
                Some(row) if !row.is_empty() => {
                    store.set_project_metadata(&key, &row.encode())?;
                }
                _ if !self.rebuilt => {
                    store.delete_project_metadata(&key)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The names whose entries write one of `changed`, in every unchanged
    /// file's stored row and each changed file's new one: a return type
    /// written through an alias that changed, or naming a type that came or
    /// went, whose lookup from the declaration may now come out otherwise.
    pub(crate) fn mentioning(
        &self,
        store: &Store,
        changes: &CppMemberChanges,
        changed: &HashSet<String>,
    ) -> Result<HashSet<String>> {
        let mut out = HashSet::new();
        if changed.is_empty() || self.rebuilt {
            return Ok(out);
        }
        let stored = store.project_metadata_with_prefix(ROW_KEY_PREFIX)?;
        let unchanged = stored
            .into_iter()
            .filter(|(key, _)| {
                key.strip_prefix(ROW_KEY_PREFIX)
                    .is_some_and(|path| !changes.changes.contains_key(path))
            })
            .filter_map(|(_, value)| CppMemberRow::decode(&value));
        let changed_rows = changes
            .changes
            .values()
            .filter_map(|change| change.new_row.clone());
        for row in unchanged.chain(changed_rows) {
            for (name, _, reading) in &row.returns {
                let written = CppMemberRow::written_return(reading);
                if identifiers(written).any(|word| changed.contains(word))
                    && let Some(key) = scan_key(name)
                {
                    out.insert(key);
                }
            }
        }
        Ok(out)
    }
}

fn read_text(project_root: &Path, path: &str, max_file_size: u64) -> Option<String> {
    match read_stored_source(project_root, path, max_file_size) {
        Ok((_, SourceText::Text(text))) => Some(text),
        _ => None,
    }
}

/// The changed readings' names of one changed file: see the module
/// documentation.
fn seeds_of(change: &Change, seeds: &mut HashSet<String>) {
    let (old, new) = (change.old_row.as_ref(), change.new_row.as_ref());
    let old_entries = entries_by_name(old);
    let new_entries = entries_by_name(new);
    let usings_changed = old.map(|row| row.usings.as_str()) != new.map(|row| row.usings.as_str());
    for name in old_entries.keys().chain(new_entries.keys()) {
        if (usings_changed || old_entries.get(name) != new_entries.get(name))
            && let Some(key) = scan_key(name)
        {
            seeds.insert(key);
        }
    }
}

/// Read what the rows call for, after every changed file is re-extracted
/// (the store holds the new nodes; the rows are still the old ones). With
/// `bootstrap`, every row is rebuilt from disk instead, and no name is
/// seeded: every C/C++ file re-resolves then.
pub(crate) fn member_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &CppMemberChanges,
    bootstrap: bool,
) -> Result<CppMemberRefresh> {
    let mut refresh = CppMemberRefresh::default();
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if !has_row(file.language) {
                continue;
            }
            let row = match changes.changes.get(&file.path) {
                Some(change) => change.new_row.clone(),
                None => read_text(project_root, &file.path, max_file_size).and_then(|text| {
                    store
                        .nodes_by_file_path(&file.path)
                        .ok()
                        .and_then(|nodes| row_of_text(file.language, &text, &nodes))
                }),
            };
            refresh.rows.insert(file.path, row);
        }
        return Ok(refresh);
    }
    let mut seeds = HashSet::new();
    for (path, change) in &changes.changes {
        if change.old_row.is_some() || change.new_row.is_some() {
            refresh.rows.insert(path.clone(), change.new_row.clone());
        }
        seeds_of(change, &mut seeds);
    }
    refresh.names = seeds;
    Ok(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(returns: &[(&str, &str, &str)], usings: &str) -> CppMemberRow {
        CppMemberRow {
            returns: returns
                .iter()
                .map(|(name, qualified, reading)| {
                    (name.to_string(), qualified.to_string(), reading.to_string())
                })
                .collect(),
            usings: usings.to_string(),
        }
    }

    fn seeds(old: Option<CppMemberRow>, new: Option<CppMemberRow>) -> Vec<String> {
        let mut out = HashSet::new();
        seeds_of(
            &Change {
                old_row: old,
                new_row: new,
            },
            &mut out,
        );
        let mut out: Vec<String> = out.into_iter().collect();
        out.sort();
        out
    }

    #[test]
    fn a_changed_reading_seeds_its_name_alone() {
        let old = row(
            &[("Make", "ns::Make", "ItemA*"), ("Keep", "ns::Keep", "Foo")],
            "",
        );
        let new = row(
            &[("Make", "ns::Make", "ItemB*"), ("Keep", "ns::Keep", "Foo")],
            "",
        );
        assert_eq!(seeds(Some(old.clone()), Some(new)), ["Make"]);
        assert!(seeds(Some(old.clone()), Some(old.clone())).is_empty());
        // A function that came or went, or moved to another scope.
        let moved = row(
            &[
                ("Make", "other::Make", "ItemA*"),
                ("Keep", "ns::Keep", "Foo"),
            ],
            "",
        );
        assert_eq!(seeds(Some(old.clone()), Some(moved)), ["Make"]);
        assert_eq!(seeds(None, Some(old)), ["Keep", "Make"]);
    }

    #[test]
    fn overloads_compare_in_order_and_names_outside_identifiers_seed_their_first() {
        let a = row(
            &[("Get", "C::Get", "const T*"), ("Get", "C::Get", "T*")],
            "",
        );
        let b = row(
            &[("Get", "C::Get", "T*"), ("Get", "C::Get", "const T*")],
            "",
        );
        assert_eq!(seeds(Some(a), Some(b)), ["Get"]);
        let op = row(&[("operator<<", "ns::operator<<", "Stream&")], "");
        assert_eq!(seeds(None, Some(op)), ["operator"]);
        let non_ascii = row(&[("Größe", "ns::Größe", "Foo*")], "");
        assert_eq!(seeds(None, Some(non_ascii)), ["Größe"]);
    }

    #[test]
    fn changed_usings_seed_every_name_of_the_file() {
        let old = row(&[("Make", "ns::Make", "Item*")], "Directive  ns");
        let new = row(&[("Make", "ns::Make", "Item*")], "Directive  other");
        assert_eq!(seeds(Some(old), Some(new)), ["Make"]);
    }
}
