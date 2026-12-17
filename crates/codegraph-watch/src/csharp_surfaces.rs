//! What C# resolution reads of other files (W4-CS-01,
//! [`codegraph_resolve::csharp_types`]), so that a sync re-resolves an
//! unchanged file as a fresh index would.
//!
//! A bare C# type name is visible through the `global using`s of every file
//! of its project, a nested type by bare name only from its owner or a type
//! deriving from it, and a bare member name only in the types around it, the
//! bases they list or a type a `global using static` of any file names
//! (W4-CS-02). The heads of a type's partial parts and of the bases they name
//! are read from source by name in every file, by two readers. The text is
//! gone once a file changes on disk, so every full index and migration
//! writes a row per C# file ([`CsharpSurface`]), and a sync compares a changed
//! file's row with its new text:
//!
//! - a changed file whose `global using`s or `global using static`s changed
//!   re-resolves every unchanged C# file whole (the project boundary is a
//!   `.csproj`, which is no source file);
//! - heads that came, went or changed seed a closure over every head naming
//!   one; the unchanged files declaring a C# type of a closure name
//!   re-resolve whole;
//! - a type whose owner flipped between a type and a namespace of the same
//!   name keeps its node, so its name is touched for the name lane;
//! - a method that came, went or changed its return type: a call waiting
//!   for a method of its name (through `this.`, `base.`, a typed receiver,
//!   a method group or a call's result) is retried by that name however
//!   many waiting calls share it, each at its site, its unchanged file
//!   left as it is (the name lane retries a qualified name's tail only up
//!   to a ceiling);
//! - a property, field, constant or event that came, went or moved to
//!   another type hides its bases' methods of its name from a method group
//!   or stops hiding them: its name is touched for the name lane, as an
//!   event has no node whose change would touch it, and when one went or
//!   moved, the method groups waiting for the name are retried the same
//!   way (one that only came can resolve none of them);
//! - heads that came, went or changed also give the closure's types other
//!   members through their bases: a reference parked in another file on
//!   a method a type of the closure newly reaches, or on a name a value
//!   member of a type it no longer reaches hid, is retried the same way.
//!
//! The rows are written last, with the other rows. An index without the
//! marker at [`VERSION`] re-resolves every C# file once and rebuilds the
//! rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node, NodeKind};
#[cfg(test)]
use codegraph_resolve::csharp_types::CsharpMethod;
use codegraph_resolve::csharp_types::{
    CsharpHead, CsharpSurface, SURFACE_ROW_KEY_PREFIX, csharp_owner_name, is_csharp_owner_type,
    is_csharp_type_kind, surface_row_key,
};
use codegraph_store::Store;
use codegraph_store::queries::ReferenceSite;

/// Metadata key present when no sync left a C# dependent unrefreshed.
pub const VERSION_KEY: &str = "csharp_surface_version";
/// Value of [`VERSION_KEY`]: 3 since the rows carry each file's methods
/// and their return types (2 added `global_statics` and each head's
/// `supers`, W4-CS-02).
pub const VERSION: &str = "3";

/// `source`'s surface row, `None` when it records nothing: a file that is no
/// C# file, holds nothing a row records, or is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<CsharpSurface> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<CsharpSurface> {
    if language != Language::CSharp {
        return None;
    }
    let row = CsharpSurface::of(text, nodes);
    (!row.is_empty()).then_some(row)
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, CsharpSurface)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&surface_row_key(path), &row.encode())?;
    }
    Ok(())
}

/// Whether this index needs every C# file re-resolved and its rows rebuilt.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every C# dependent is current: a full index, a migration, or
/// a sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

fn read_row(store: &Store, path: &str) -> Result<Option<CsharpSurface>> {
    Ok(store
        .get_project_metadata(&surface_row_key(path))?
        .and_then(|value| CsharpSurface::decode(&value)))
}

/// Whether the C# type `node`'s owner is a type of `nodes` (its own file):
/// what the nested-type rule reads of the candidate's file.
fn owner_is_type(node: &Node, nodes: &[Node]) -> bool {
    csharp_owner_name(&node.qualified_name)
        .is_some_and(|owner| nodes.iter().any(|other| is_csharp_owner_type(other, owner)))
}

/// The names of the C# types of a file that keep their node across the
/// change while their owner flips between a type and something else.
fn owner_flips(old_nodes: &[Node], new_nodes: &[Node]) -> BTreeSet<String> {
    let is_type =
        |node: &&Node| node.language == Language::CSharp && is_csharp_type_kind(node.kind);
    let before: HashMap<&str, bool> = old_nodes
        .iter()
        .filter(is_type)
        .map(|node| (node.id.as_str(), owner_is_type(node, old_nodes)))
        .collect();
    new_nodes
        .iter()
        .filter(is_type)
        .filter(|node| {
            before
                .get(node.id.as_str())
                .is_some_and(|&was| was != owner_is_type(node, new_nodes))
        })
        .map(|node| node.name.clone())
        .collect()
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<CsharpSurface>,
    new_row: Option<CsharpSurface>,
    /// The names of its types whose owner flipped, across every change of
    /// the file in this sync.
    owner_flips: BTreeSet<String>,
}

/// What a sync's changed files held for the C# lanes.
#[derive(Debug, Default)]
pub(crate) struct CsharpChanges {
    changes: BTreeMap<String, Change>,
}

impl CsharpChanges {
    /// `path` changed from `old_nodes` (still in the store with its old row)
    /// to `new` (its language, text and nodes), or left the index (`None`).
    pub(crate) fn note(
        &mut self,
        store: &Store,
        path: &str,
        old_nodes: &[Node],
        new: Option<(Language, &SourceText, &[Node])>,
    ) -> Result<()> {
        let old_row = read_row(store, path)?;
        let new_row = match new {
            Some((language, source, nodes)) => row_of(language, source, nodes),
            None => None,
        };
        let flips = new
            .map(|(_, _, nodes)| owner_flips(old_nodes, nodes))
            .unwrap_or_default();
        if old_row.is_none() && new_row.is_none() && flips.is_empty() {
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
        change.owner_flips.extend(flips);
        Ok(())
    }
}

/// What a sync's C# lanes call for.
#[derive(Debug, Default)]
pub(crate) struct CsharpRefresh {
    /// Unchanged files to re-resolve whole.
    pub(crate) files: BTreeSet<String>,
    /// Sites of unchanged files whose parked references to retry, each
    /// alone.
    pub(crate) sites: BTreeSet<ReferenceSite>,
    /// Names to touch for the name lane.
    pub(crate) names: BTreeSet<String>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<CsharpSurface>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl CsharpRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(SURFACE_ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = surface_row_key(path);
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
}

fn read_text(project_root: &Path, path: &str, max_file_size: u64) -> Option<String> {
    match read_stored_source(project_root, path, max_file_size) {
        Ok((_, SourceText::Text(text))) => Some(text),
        _ => None,
    }
}

/// Whether a change moved what every file of a project reads of the file:
/// its `global using`s or `global using static`s.
fn shared_usings_changed(change: &Change) -> bool {
    let globals = |row: Option<&CsharpSurface>| {
        row.map(|row| (row.globals.clone(), row.global_statics.clone()))
            .unwrap_or_default()
    };
    globals(change.old_row.as_ref()) != globals(change.new_row.as_ref())
}

/// Each name's entries of `heads`, in file order.
fn entries_by_name(heads: &[CsharpHead]) -> BTreeMap<&str, Vec<&CsharpHead>> {
    let mut out: BTreeMap<&str, Vec<&CsharpHead>> = BTreeMap::new();
    for head in heads {
        out.entry(head.name.as_str()).or_default().push(head);
    }
    out
}

/// The names whose head entries a changed file's rows differ in: an entry
/// came, went, moved to another qualified name or names other bases, or
/// same-named entries changed places.
fn seeds(changes: &CsharpChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let heads =
            |row: Option<&CsharpSurface>| row.map(|row| row.heads.clone()).unwrap_or_default();
        let old_heads = heads(change.old_row.as_ref());
        let new_heads = heads(change.new_row.as_ref());
        let old = entries_by_name(&old_heads);
        let new = entries_by_name(&new_heads);
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) {
                seeds.insert((*name).to_string());
            }
        }
    }
    seeds
}

/// The names of the methods a changed file's rows differ in: a method of
/// the name came or went, or declares another return type.
fn method_seeds(changes: &CsharpChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let by_name = |row: Option<&CsharpSurface>| {
            let mut out: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
            for method in row.map(|row| row.methods.as_slice()).unwrap_or_default() {
                out.entry(method.name.clone())
                    .or_default()
                    .push(method.returns.clone());
            }
            out
        };
        let old = by_name(change.old_row.as_ref());
        let new = by_name(change.new_row.as_ref());
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) {
                seeds.insert(name.clone());
            }
        }
    }
    seeds
}

/// The names of the properties, fields, constants and events a changed
/// file's rows differ in: one of the name came, went or moved to another
/// type.
fn value_seeds(changes: &CsharpChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let values = |row: Option<&CsharpSurface>| -> BTreeSet<String> {
            row.map(|row| row.values.iter().cloned().collect())
                .unwrap_or_default()
        };
        let old = values(change.old_row.as_ref());
        let new = values(change.new_row.as_ref());
        for qualified in old.symmetric_difference(&new) {
            let name = qualified.rsplit("::").next().unwrap_or(qualified);
            seeds.insert(name.to_string());
        }
    }
    seeds
}

/// The names of the properties, fields, constants and events a changed
/// file's rows held and no longer hold where they were: one of the name
/// went or moved to another type. One that only comes hides methods of its
/// name, so no parked reference of the name can come to resolve.
fn left_value_seeds(changes: &CsharpChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let values = |row: Option<&CsharpSurface>| -> BTreeSet<String> {
            row.map(|row| row.values.iter().cloned().collect())
                .unwrap_or_default()
        };
        let old = values(change.old_row.as_ref());
        let new = values(change.new_row.as_ref());
        for qualified in old.difference(&new) {
            let name = qualified.rsplit("::").next().unwrap_or(qualified);
            seeds.insert(name.to_string());
        }
    }
    seeds
}

/// `seeds` and the name of every head (every unchanged file's row and each
/// changed file's new one) listing a name already reached as a base to
/// either reader, until none is added.
fn closure<'r>(
    rows: impl IntoIterator<Item = &'r CsharpSurface>,
    seeds: BTreeSet<String>,
) -> BTreeSet<String> {
    let mut naming: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for row in rows {
        for head in &row.heads {
            for base in head.bases.iter().chain(&head.supers) {
                naming
                    .entry(base.as_str())
                    .or_default()
                    .insert(head.name.as_str());
            }
        }
    }
    let mut reached = seeds.clone();
    let mut queue: VecDeque<String> = seeds.into_iter().collect();
    while let Some(name) = queue.pop_front() {
        for deriving in naming.get(name.as_str()).into_iter().flatten() {
            if reached.insert((*deriving).to_string()) {
                queue.push_back((*deriving).to_string());
            }
        }
    }
    reached
}

/// Each head's name with every base its declarations list to either
/// reader, over `rows`.
fn bases_by_name<'r>(
    rows: impl IntoIterator<Item = &'r CsharpSurface>,
) -> HashMap<&'r str, BTreeSet<&'r str>> {
    let mut out: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for row in rows {
        for head in &row.heads {
            out.entry(head.name.as_str())
                .or_default()
                .extend(head.bases.iter().chain(&head.supers).map(String::as_str));
        }
    }
    out
}

/// `name` and every name its heads reach through their bases.
fn reached<'r>(bases: &HashMap<&'r str, BTreeSet<&'r str>>, name: &'r str) -> BTreeSet<&'r str> {
    let mut seen = BTreeSet::from([name]);
    let mut queue = VecDeque::from([name]);
    while let Some(next) = queue.pop_front() {
        for base in bases.get(next).into_iter().flatten() {
            if seen.insert(*base) {
                queue.push_back(*base);
            }
        }
    }
    seen
}

/// The member names a parked C# reference through a type of a closure can
/// come to resolve to as the heads change ([`reach_seeds`]).
#[derive(Debug, Default)]
struct ReachSeeds {
    /// The methods of a type the closure's types newly reach through their
    /// bases.
    methods: BTreeSet<String>,
    /// The properties, fields, constants and events of a type they no
    /// longer reach, which can have hidden a method further up from a
    /// method group.
    values: BTreeSet<String>,
}

/// The [`ReachSeeds`] of the heads' change for the types of `closure`.
/// `stored` are the unchanged files' rows.
fn reach_seeds(
    store: &Store,
    stored: &[CsharpSurface],
    changes: &CsharpChanges,
    closure: &BTreeSet<String>,
) -> Result<ReachSeeds> {
    let old_rows: Vec<&CsharpSurface> = stored
        .iter()
        .chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.old_row.as_ref()),
        )
        .collect();
    let before = bases_by_name(old_rows.iter().copied());
    let after = bases_by_name(
        stored.iter().chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.new_row.as_ref()),
        ),
    );
    let mut came: BTreeSet<&str> = BTreeSet::new();
    let mut left: BTreeSet<&str> = BTreeSet::new();
    for name in closure {
        let was = reached(&before, name.as_str());
        let now = reached(&after, name.as_str());
        came.extend(now.difference(&was));
        left.extend(was.difference(&now));
    }
    let mut out = ReachSeeds::default();
    let mut files: HashMap<String, Vec<Node>> = HashMap::new();
    for name in came {
        for node in store.nodes_by_name(name)? {
            if node.language != Language::CSharp || !is_csharp_type_kind(node.kind) {
                continue;
            }
            if !files.contains_key(&node.file_path) {
                let members = store.nodes_by_file_path(&node.file_path)?;
                files.insert(node.file_path.clone(), members);
            }
            for member in &files[&node.file_path] {
                if member.kind == NodeKind::Method
                    && member.language == Language::CSharp
                    && csharp_owner_name(&member.qualified_name)
                        == Some(node.qualified_name.as_str())
                {
                    out.methods.insert(member.name.clone());
                }
            }
        }
    }
    for row in old_rows {
        for qualified in &row.values {
            let Some(owner) = csharp_owner_name(qualified) else {
                continue;
            };
            if left.contains(owner.rsplit("::").next().unwrap_or(owner)) {
                out.values.insert(
                    qualified
                        .rsplit("::")
                        .next()
                        .unwrap_or(qualified)
                        .to_string(),
                );
            }
        }
    }
    Ok(out)
}

/// Read what the C# lanes call for, after every changed file is
/// re-extracted (the store holds the new nodes; the rows are still the old
/// ones). With `bootstrap`, every row is rebuilt from disk instead and every
/// C# file re-resolves.
pub(crate) fn csharp_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &CsharpChanges,
    reindexed: &HashSet<String>,
    removed: &BTreeSet<String>,
    bootstrap: bool,
) -> Result<CsharpRefresh> {
    let mut refresh = CsharpRefresh::default();
    let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if file.language != Language::CSharp {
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
            if unchanged(&file.path) {
                refresh.files.insert(file.path.clone());
            }
            refresh.rows.insert(file.path, row);
        }
        return Ok(refresh);
    }
    let mut globals_changed = false;
    for (path, change) in &changes.changes {
        if change.old_row.is_some() || change.new_row.is_some() {
            refresh.rows.insert(path.clone(), change.new_row.clone());
        }
        refresh.names.extend(change.owner_flips.iter().cloned());
        globals_changed |= shared_usings_changed(change);
    }
    // A C# call waiting for a method by its name (`this.Ping`,
    // `_maybe.Send`, `worker.Run`, `Make().Send`) is retried by the name
    // lane only up to a per-tail ceiling: the ones parked in unchanged files
    // on a method that came, went or changed what it returns, and the
    // method groups (`worker.Run`) parked on a name a property, field,
    // constant or event stopped hiding, are retried at their sites instead,
    // however many there are, and nothing else of their files. A value
    // member moves no call (none resolves to a property, field, constant or
    // event, nor past one). One that only comes hides, so it touches its
    // name (for the edges it takes away) and retries nothing.
    refresh.names.extend(value_seeds(changes));
    let mut members = method_seeds(changes);
    let mut values = left_value_seeds(changes);
    // Heads that came, went or changed seed a closure over every head
    // naming one, whose files re-resolve whole below; a reference parked
    // in another file on one of its types waits for a member the new bases
    // reach, retried the same way.
    let seeds = if globals_changed {
        BTreeSet::new()
    } else {
        seeds(changes)
    };
    let mut closure_types = BTreeSet::new();
    if !seeds.is_empty() {
        let stored: Vec<CsharpSurface> = store
            .project_metadata_with_prefix(SURFACE_ROW_KEY_PREFIX)?
            .into_iter()
            .filter(|(key, _)| {
                key.strip_prefix(SURFACE_ROW_KEY_PREFIX)
                    .is_some_and(|path| !changes.changes.contains_key(path))
            })
            .filter_map(|(_, value)| CsharpSurface::decode(&value))
            .collect();
        closure_types = closure(
            stored.iter().chain(
                changes
                    .changes
                    .values()
                    .filter_map(|change| change.new_row.as_ref()),
            ),
            seeds,
        );
        let reach = reach_seeds(store, &stored, changes, &closure_types)?;
        members.extend(reach.methods);
        values.extend(reach.values);
    }
    let members: Vec<String> = members.into_iter().collect();
    let values: Vec<String> = values.into_iter().collect();
    if !members.is_empty() || !values.is_empty() {
        for (language, reference) in store.unresolved_ref_sites_by_name_tails(&members, &values)? {
            if language == Language::CSharp && unchanged(&reference.file_path) {
                refresh.sites.extend(reference.site);
            }
        }
    }
    if globals_changed {
        for file in store.all_files()? {
            if file.language == Language::CSharp && unchanged(&file.path) {
                refresh.files.insert(file.path);
            }
        }
        return Ok(refresh);
    }
    for name in &closure_types {
        for node in store.nodes_by_name(name)? {
            if node.language == Language::CSharp
                && is_csharp_type_kind(node.kind)
                && unchanged(&node.file_path)
            {
                refresh.files.insert(node.file_path);
            }
        }
    }
    Ok(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::NodeKind;

    fn head(name: &str, bases: &[&str]) -> CsharpHead {
        CsharpHead {
            name: name.to_string(),
            qualified_name: format!("Lib::{name}"),
            bases: bases.iter().map(|s| s.to_string()).collect(),
            supers: bases.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn change(old: CsharpSurface, new: CsharpSurface) -> CsharpChanges {
        let mut changes = CsharpChanges::default();
        changes.changes.insert(
            "src/A.cs".to_string(),
            Change {
                old_row: Some(old),
                new_row: Some(new),
                ..Change::default()
            },
        );
        changes
    }

    fn method(name: &str, returns: Option<&str>) -> CsharpMethod {
        CsharpMethod {
            name: name.to_string(),
            returns: returns.map(str::to_string),
        }
    }

    fn methods(methods: &[(&str, Option<&str>)]) -> CsharpSurface {
        CsharpSurface {
            methods: methods
                .iter()
                .map(|(name, returns)| method(name, *returns))
                .collect(),
            ..CsharpSurface::default()
        }
    }

    #[test]
    fn a_method_that_comes_goes_or_changes_its_return_type_seeds_its_name() {
        let old = methods(&[("Make", Some("Mailer")), ("Run", None), ("Stay", None)]);
        let new = methods(&[("Make", Some("Queue")), ("Ping", None), ("Stay", None)]);
        assert_eq!(
            method_seeds(&change(old, new)),
            BTreeSet::from(["Make".to_string(), "Ping".to_string(), "Run".to_string()])
        );
        let overloads = methods(&[("Add", None), ("Add", Some("Cart"))]);
        let one = methods(&[("Add", None)]);
        assert_eq!(
            method_seeds(&change(overloads.clone(), one)),
            BTreeSet::from(["Add".to_string()])
        );
        assert!(method_seeds(&change(overloads.clone(), overloads)).is_empty());
    }

    #[test]
    fn a_value_member_that_comes_goes_or_moves_seeds_its_name() {
        let with = |values: &[&str]| CsharpSurface {
            values: values.iter().map(|s| s.to_string()).collect(),
            ..CsharpSurface::default()
        };
        assert_eq!(
            value_seeds(&change(
                with(&["Lib::Holder::Value", "Lib::Holder::Stay"]),
                with(&[
                    "Lib::Other::Value",
                    "Lib::Holder::Stay",
                    "Lib::Holder::Fired"
                ])
            )),
            BTreeSet::from(["Fired".to_string(), "Value".to_string()])
        );
    }

    /// A store holding `n` parked C# method-group values `oK.Value` and
    /// `calls` parked calls `cK.Value()` in an unchanged file, and the
    /// refresh of a change of `src/A.cs` from `old` to `new` values.
    fn value_refresh(n: usize, calls: usize, old: &[&str], new: &[&str]) -> CsharpRefresh {
        let with = |values: &[&str]| CsharpSurface {
            values: values.iter().map(|s| s.to_string()).collect(),
            ..CsharpSurface::default()
        };
        parked_refresh(n, calls, "Value", with(old), with(new))
    }

    /// A store holding `n` parked C# method-group values `oK.<member>` and
    /// `calls` parked calls `cK.<member>()` in an unchanged file, and the
    /// refresh of a change of `src/A.cs`'s row from `old` to `new`.
    fn parked_refresh(
        n: usize,
        calls: usize,
        member: &str,
        old: CsharpSurface,
        new: CsharpSurface,
    ) -> CsharpRefresh {
        let dir = std::env::temp_dir().join(format!(
            "cg-csharp-value-sites-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        let mut reader = node(NodeKind::Method, "Read", "Noise::Read", 3);
        reader.file_path = "src/Noise.cs".to_string();
        store.upsert_nodes(&[reader.clone()]).unwrap();
        let mut parked: Vec<codegraph_core::types::UnresolvedRef> = (0..n)
            .map(|k| codegraph_core::types::UnresolvedRef {
                id: None,
                from_node_id: reader.id.clone(),
                reference_name: format!("o{k}.{member}"),
                reference_kind: codegraph_core::types::EdgeKind::References,
                line: 4 + k as i64,
                col: 8,
                candidates: None,
                file_path: reader.file_path.clone(),
                language: Language::CSharp,
                is_function_ref: true,
                reference_subkind: None,
            })
            .collect();
        parked.extend((0..calls).map(|k| codegraph_core::types::UnresolvedRef {
            id: None,
            from_node_id: reader.id.clone(),
            reference_name: format!("c{k}.{member}"),
            reference_kind: codegraph_core::types::EdgeKind::Calls,
            line: 4 + (n + k) as i64,
            col: 8,
            candidates: None,
            file_path: reader.file_path.clone(),
            language: Language::CSharp,
            is_function_ref: false,
            reference_subkind: None,
        }));
        store.insert_unresolved_refs(&parked).unwrap();
        let refresh = csharp_refresh(
            &store,
            &dir,
            1 << 20,
            &change(old, new),
            &HashSet::from(["src/A.cs".to_string()]),
            &BTreeSet::new(),
            false,
        )
        .unwrap();
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
        refresh
    }

    /// A property, field, constant or event that comes only hides methods
    /// of its name, so no parked reference of the name can come to resolve:
    /// none is retried, and the name is touched for the name lane. One that
    /// goes, or moves to another type, can stop hiding them: every parked
    /// reference of the name is retried at its site.
    #[test]
    fn only_a_value_member_that_leaves_retries_the_parked_references_of_its_name() {
        let came = value_refresh(
            600,
            0,
            &["Lib::Other::Stay"],
            &["Lib::Other::Stay", "Lib::Holder::Value"],
        );
        assert_eq!(came.sites.len(), 0, "a value that comes retries no site");
        assert!(came.names.contains("Value"), "{:?}", came.names);
        let went = value_refresh(600, 0, &["Lib::Holder::Value"], &[]);
        assert_eq!(
            went.sites.len(),
            600,
            "a value that goes retries every site"
        );
        assert!(went.names.contains("Value"), "{:?}", went.names);
        let moved = value_refresh(600, 0, &["Lib::Holder::Value"], &["Lib::Other::Value"]);
        assert_eq!(
            moved.sites.len(),
            600,
            "a value that moves retries every site"
        );
        assert!(moved.names.contains("Value"), "{:?}", moved.names);
    }

    /// No call resolves to a property, field, constant or event, nor past
    /// one, so a value member that goes or moves retries the parked method
    /// groups of its name and none of the parked calls.
    #[test]
    fn a_value_member_that_leaves_retries_only_the_method_groups_of_its_name() {
        let went = value_refresh(600, 300, &["Lib::Holder::Value"], &[]);
        assert_eq!(went.sites.len(), 600, "a value that goes retries the groups");
        let moved = value_refresh(
            600,
            300,
            &["Lib::Holder::Value"],
            &["Lib::Other::Value"],
        );
        assert_eq!(
            moved.sites.len(),
            600,
            "a value that moves retries the groups"
        );
    }

    /// A type whose base list no longer reaches a middle type stops being
    /// hidden by the middle type's value member from its bases' methods:
    /// the parked method groups of the value's name are retried at their
    /// sites, and none of its parked calls.
    #[test]
    fn a_value_member_no_longer_reached_retries_only_the_method_groups_of_its_name() {
        let row = |holder_base: &str| CsharpSurface {
            heads: vec![head("Holder", &[holder_base]), head("Mid", &["Base"])],
            values: vec!["Lib::Mid::Run".to_string()],
            ..CsharpSurface::default()
        };
        let refresh = parked_refresh(600, 300, "Run", row("Mid"), row("Base"));
        assert_eq!(refresh.sites.len(), 600, "the groups alone are retried");
    }

    #[test]
    fn a_files_values_are_its_properties_fields_constants_and_events() {
        let spanning = |kind, name, qualified_name, line, end_line| Node {
            end_line,
            ..node(kind, name, qualified_name, line)
        };
        let nodes = [
            spanning(NodeKind::Class, "Owner", "Owner", 1, 11),
            node(NodeKind::Property, "Name", "Owner::Name", 3),
            node(NodeKind::Field, "_count", "Owner::_count", 4),
            node(NodeKind::Constant, "Limit", "Owner::Limit", 5),
            node(NodeKind::Method, "Run", "Owner::Run", 6),
            spanning(NodeKind::Class, "Inner", "Owner::Inner", 8, 10),
        ];
        let source = "class Owner {\n    // an event Missed;\n    public string Name { get; set; }\n    int _count;\n    const int Limit = 1;\n    void Run() { }\n    public event System.Action Fired, Done;\n    class Inner {\n        event EventHandler<int> Moved = delegate { };\n    }\n}\n";
        let row = CsharpSurface::of(source, &nodes);
        assert_eq!(
            row.values,
            [
                "Owner::Done",
                "Owner::Fired",
                "Owner::Inner::Moved",
                "Owner::Limit",
                "Owner::Name",
                "Owner::_count"
            ]
        );
    }

    #[test]
    fn a_files_methods_are_read_with_their_return_types_in_order() {
        let mut make = node(NodeKind::Method, "Make", "Owner::Make", 3);
        make.return_type = Some("Mailer".to_string());
        let mut blank = node(NodeKind::Method, "Ping", "Owner::Ping", 4);
        blank.return_type = Some(String::new());
        let nodes = vec![
            node(NodeKind::Class, "Owner", "Owner", 1),
            make,
            blank,
            node(NodeKind::Method, "Add", "Owner::Add", 5),
            node(NodeKind::Property, "Name", "Owner::Name", 6),
        ];
        let row = CsharpSurface::of("class Owner {}\n", &nodes);
        assert_eq!(
            row.methods,
            [
                method("Add", None),
                method("Make", Some("Mailer")),
                method("Ping", None)
            ]
        );
        assert!(!row.is_empty());
    }

    #[test]
    fn a_changed_head_seeds_its_name_and_closes_over_deriving_heads() {
        let old = CsharpSurface {
            heads: vec![head("Middle", &["Reader"])],
            ..CsharpSurface::default()
        };
        let new = CsharpSurface::default();
        let changes = change(old, new);
        let seeds = seeds(&changes);
        assert_eq!(seeds, BTreeSet::from(["Middle".to_string()]));
        let leaf = CsharpSurface {
            heads: vec![head("Leaf", &["Middle"]), head("Other", &["Root"])],
            ..CsharpSurface::default()
        };
        let deeper = CsharpSurface {
            heads: vec![head("Deeper", &["Leaf"])],
            ..CsharpSurface::default()
        };
        assert_eq!(
            closure([&leaf, &deeper], seeds),
            BTreeSet::from([
                "Deeper".to_string(),
                "Leaf".to_string(),
                "Middle".to_string()
            ])
        );
    }

    #[test]
    fn a_head_moving_to_another_qualified_name_seeds_its_name() {
        let old = CsharpSurface {
            heads: vec![head("Reader", &["Base"])],
            ..CsharpSurface::default()
        };
        let mut moved = head("Reader", &["Base"]);
        moved.qualified_name = "Other::Reader".to_string();
        let new = CsharpSurface {
            heads: vec![moved],
            ..CsharpSurface::default()
        };
        assert_eq!(
            seeds(&change(old, new)),
            BTreeSet::from(["Reader".to_string()])
        );
    }

    #[test]
    fn unchanged_heads_seed_nothing() {
        let row = CsharpSurface {
            globals: vec!["App.Support".to_string()],
            global_statics: vec!["App.Execution.ExpressionBuilder".to_string()],
            heads: vec![head("Reader", &["Base"])],
            methods: vec![method("Read", Some("Reader"))],
            values: vec!["Lib::Reader::Name".to_string()],
        };
        assert!(seeds(&change(row.clone(), row.clone())).is_empty());
        assert!(value_seeds(&change(row.clone(), row)).is_empty());
    }

    #[test]
    fn a_base_only_the_second_reader_sees_seeds_its_name_and_closes() {
        let mut middle = head("Middle", &[]);
        middle.supers = vec!["SpecA".to_string()];
        let mut moved = middle.clone();
        moved.supers = vec!["SpecB".to_string()];
        let changes = change(
            CsharpSurface {
                heads: vec![middle],
                ..CsharpSurface::default()
            },
            CsharpSurface {
                heads: vec![moved],
                ..CsharpSurface::default()
            },
        );
        let seeds = seeds(&changes);
        assert_eq!(seeds, BTreeSet::from(["Middle".to_string()]));
        let mut leaf = head("Leaf", &[]);
        leaf.supers = vec!["Middle".to_string()];
        let row = CsharpSurface {
            heads: vec![leaf],
            ..CsharpSurface::default()
        };
        assert_eq!(
            closure([&row], seeds),
            BTreeSet::from(["Leaf".to_string(), "Middle".to_string()])
        );
    }

    #[test]
    fn a_global_using_or_global_using_static_moving_is_a_shared_change() {
        let with = |globals: &[&str], statics: &[&str]| CsharpSurface {
            globals: globals.iter().map(|s| s.to_string()).collect(),
            global_statics: statics.iter().map(|s| s.to_string()).collect(),
            ..CsharpSurface::default()
        };
        let changed = |old: CsharpSurface, new: CsharpSurface| {
            let changes = change(old, new);
            shared_usings_changed(changes.changes.values().next().unwrap())
        };
        assert!(changed(with(&["A"], &[]), with(&["B"], &[])));
        assert!(changed(with(&[], &[]), with(&[], &["App.Builder"])));
        assert!(!changed(with(&["A"], &["S"]), with(&["A"], &["S"])));
    }

    fn node(kind: NodeKind, name: &str, qualified_name: &str, line: i64) -> Node {
        Node {
            id: format!("{kind:?}:{qualified_name}:{line}"),
            kind,
            name: name.to_string(),
            qualified_name: qualified_name.to_string(),
            file_path: "src/Owner.cs".to_string(),
            language: Language::CSharp,
            start_line: line,
            end_line: line,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: Some("public".to_string()),
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    #[test]
    fn an_owner_flipping_between_a_type_and_a_namespace_touches_the_nested_name() {
        let nested = node(NodeKind::Class, "Nested", "Owner::Nested", 3);
        let as_class = vec![node(NodeKind::Class, "Owner", "Owner", 1), nested.clone()];
        let as_namespace = vec![node(NodeKind::Namespace, "Owner", "Owner", 1), nested];
        assert_eq!(
            owner_flips(&as_class, &as_namespace),
            BTreeSet::from(["Nested".to_string()])
        );
        assert!(owner_flips(&as_class, &as_class).is_empty());
    }

    #[test]
    fn rows_round_trip() {
        let row = CsharpSurface {
            globals: vec!["Unit.Support".to_string()],
            global_statics: vec!["Unit.Support.Some".to_string()],
            heads: vec![head("Reader", &["Base", "IDisposable"])],
            methods: vec![method("Close", None), method("Open", Some("Reader"))],
            values: vec!["Unit::Reader::Fired".to_string()],
        };
        assert_eq!(CsharpSurface::decode(&row.encode()), Some(row));
        assert_eq!(CsharpSurface::decode("not json"), None);
    }
}
