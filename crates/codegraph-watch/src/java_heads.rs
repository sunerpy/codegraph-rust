//! What Java resolution reads of other files (W4-JVM-01,
//! [`codegraph_resolve::java_scope`]), so that a sync re-resolves an
//! unchanged file as a fresh index would.
//!
//! A bare Java call reaches the methods of the supertypes the heads of the
//! classes around it name, and a bare type name the nested types of their
//! ancestors; both walks read the heads from source, by type name, in every
//! file. The text is gone once a file changes on disk, so every full index
//! and migration writes a row per Java file with what its heads say
//! ([`HeadRow`]), and a sync compares a changed file's row with its new text:
//! the names whose entries changed seed a closure over every head naming
//! one, and the unchanged files declaring a type of a closure name, or an
//! anonymous class instantiating one, re-resolve whole.
//!
//! A written name means the types of the name a head's file has in reach,
//! so a type that came, went, took another qualified name or is now read in
//! another package (its row records the package resolution reads where it
//! is not the one the type's qualified name carries) can move what a head
//! writing its name means, though its own head names nothing and no row
//! records it. Only the heads whose meaning of the name moved seed, and only
//! by the types in it that write a name: a type whose head writes nothing
//! adds no name to any walk ([`JavaNamesakes`]). Their closure re-resolves,
//! at their sites, the references inside the unchanged types of a closure
//! name and the anonymous classes instantiating one, since a site walks up
//! from the types around it by line.
//!
//! An import from outside the project owns its name, and "outside" is read
//! from the packages the project's Java, Kotlin and Scala files declare. A
//! sync that makes a package appear in the project, or leave it, re-resolves
//! every unchanged Java file importing from under it.
//!
//! The rows are written last, with the other rows. An index without the
//! marker at [`VERSION`] re-resolves every Java file once and rebuilds the
//! rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node, NodeKind};
use codegraph_resolve::java_scope::{
    HEAD_ROW_KEY_PREFIX, HeadEntry, HeadRow, HeadScope, JavaNamesakes, ScopeKeys, declared_package,
    head_row_key,
};
use codegraph_store::Store;
use serde::Deserialize;

/// Metadata key present when no sync left a Java dependent unrefreshed.
pub const VERSION_KEY: &str = "java_type_heads_version";
/// Value of [`VERSION_KEY`].
pub const VERSION: &str = "3";

/// `source`'s head row, `None` when it records nothing: a file that is no
/// Java file, holds no type whose head names anything, or is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<HeadRow> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<HeadRow> {
    if language != Language::Java {
        return None;
    }
    let row = HeadRow::of(text, nodes);
    (!row.is_empty()).then_some(row)
}

/// `source`'s head row as the store holds it ([`HeadRow::encode`]), `None`
/// when it records nothing ([`row_of`]): what a full index or a migration
/// keeps of each file until it writes the rows, one string in place of the
/// row's package, imports and names.
pub fn encoded_row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<String> {
    row_of(language, source, nodes).map(|row| row.encode())
}

/// Write the rows of a full index or a migration (any order), each encoded
/// ([`encoded_row_of`]).
pub fn write_index_rows(store: &Store, rows: &mut [(String, String)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&head_row_key(path), row)?;
    }
    Ok(())
}

/// Whether this index needs every Java file re-resolved and its rows rebuilt.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every Java dependent is current: a full index, a migration,
/// or a sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

fn is_jvm(language: Language) -> bool {
    matches!(
        language,
        Language::Java | Language::Kotlin | Language::Scala
    )
}

/// The named Java types `nodes` declare, by simple and qualified name, in
/// order: the types a supertype name written in a head can mean (an
/// anonymous class's name is never written).
fn types_of(nodes: &[Node]) -> Vec<(String, String)> {
    let mut types: Vec<(String, String)> = nodes
        .iter()
        .filter(|node| {
            node.language == Language::Java
                && matches!(
                    node.kind,
                    NodeKind::Class | NodeKind::Interface | NodeKind::Enum
                )
                && !node.name.starts_with('<')
        })
        .map(|node| (node.name.clone(), node.qualified_name.clone()))
        .collect();
    types.sort();
    types
}

/// The packages `nodes` declare: their Java, Kotlin and Scala namespaces.
fn packages_of(nodes: &[Node]) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|node| node.kind == NodeKind::Namespace && is_jvm(node.language))
        .map(|node| node.qualified_name.clone())
        .collect()
}

/// The package resolution reads a file of `nodes` in, whose row is `row`:
/// what the row records ([`HeadRow::read_package`]), else the package its
/// package declaration gives its types' qualified names. A file declaring
/// more than one package always has it recorded.
fn read_package(row: Option<&HeadRow>, nodes: &[Node]) -> String {
    row.and_then(|row| row.read_package.clone())
        .or_else(|| declared_package(nodes).map(str::to_string))
        .unwrap_or_default()
}

fn read_row(store: &Store, path: &str) -> Result<Option<HeadRow>> {
    let row = store
        .get_project_metadata(&head_row_key(path))?
        .and_then(|value| HeadRow::decode(&value));
    #[cfg(test)]
    if row.is_some() {
        crate::sync::tests::note_java_scoped_row_read();
    }
    Ok(row)
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    /// Its row before the change.
    old_row: Option<HeadRow>,
    /// Its row after the change; `None` once removed or empty.
    new_row: Option<HeadRow>,
    old_packages: BTreeSet<String>,
    new_packages: BTreeSet<String>,
    /// Its Java types before the change, by simple and qualified name.
    old_types: Vec<(String, String)>,
    /// Its Java types after the change.
    new_types: Vec<(String, String)>,
    /// The package resolution read it in before the change ([`read_package`]).
    old_package: String,
    /// The package resolution reads it in after the change.
    new_package: String,
}

/// What a sync's changed files held for the Java lanes.
#[derive(Debug, Default)]
pub(crate) struct JavaChanges {
    changes: BTreeMap<String, Change>,
}

impl JavaChanges {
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
        let old_packages = packages_of(old_nodes);
        let old_types = types_of(old_nodes);
        let old_package = read_package(old_row.as_ref(), old_nodes);
        let (new_row, new_packages, new_types, new_package) = match new {
            Some((language, source, nodes)) => {
                let row = row_of(language, source, nodes);
                let package = read_package(row.as_ref(), nodes);
                (row, packages_of(nodes), types_of(nodes), package)
            }
            None => (None, BTreeSet::new(), Vec::new(), String::new()),
        };
        if old_row.is_none()
            && new_row.is_none()
            && old_packages.is_empty()
            && new_packages.is_empty()
            && old_types.is_empty()
            && new_types.is_empty()
        {
            return Ok(());
        }
        // A file changed twice in one sync keeps what it held before the
        // first change.
        let change = self
            .changes
            .entry(path.to_string())
            .or_insert_with(|| Change {
                old_row,
                old_packages,
                old_types,
                old_package,
                ..Change::default()
            });
        change.new_row = new_row;
        change.new_packages = new_packages;
        change.new_types = new_types;
        change.new_package = new_package;
        Ok(())
    }
}

/// What a sync's Java lanes call for.
#[derive(Debug, Default)]
pub(crate) struct JavaRefresh {
    /// Unchanged files to re-resolve whole.
    pub(crate) files: BTreeSet<String>,
    /// Unchanged files none of `files` holds, and the lines in each of the
    /// types whose ancestor walks moved, each its first and last line: the
    /// references there re-resolve at their sites.
    pub(crate) spans: BTreeMap<String, Vec<(i64, i64)>>,
    /// Rows to write once the sync's resolution is persisted, encoded
    /// ([`HeadRow::encode`]; `None` deletes), so a sync rebuilding every
    /// row holds one string a file.
    rows: BTreeMap<String, Option<String>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl JavaRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(HEAD_ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = head_row_key(path);
            match row {
                Some(row) => {
                    store.set_project_metadata(&key, row)?;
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

/// `row` as [`JavaRefresh::write_rows`] writes it: encoded, `None` for no
/// row or an empty one, which no row records.
fn encoded(row: Option<&HeadRow>) -> Option<String> {
    row.filter(|row| !row.is_empty()).map(HeadRow::encode)
}

fn read_text(project_root: &Path, path: &str, max_file_size: u64) -> Option<String> {
    match read_stored_source(project_root, path, max_file_size) {
        Ok((_, SourceText::Text(text))) => Some(text),
        _ => None,
    }
}

/// Each name's entries, in file order.
fn entries_by_name(row: Option<&HeadRow>) -> BTreeMap<&str, Vec<&HeadEntry>> {
    let mut out: BTreeMap<&str, Vec<&HeadEntry>> = BTreeMap::new();
    for entry in row.into_iter().flat_map(|row| &row.entries) {
        out.entry(entry.name.as_str()).or_default().push(entry);
    }
    out
}

/// The names whose entries a changed file's rows differ in: an entry came,
/// went or reads other names, or same-named entries changed places; and
/// every entry's name when the file's package or imports changed, which
/// decide the types each name its heads write can mean.
fn seeds(changes: &JavaChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        if let (Some(old), Some(new)) = (&change.old_row, &change.new_row)
            && old.scope != new.scope
        {
            seeds.extend(
                old.entries
                    .iter()
                    .chain(&new.entries)
                    .map(|entry| entry.name.clone()),
            );
        }
        let old = entries_by_name(change.old_row.as_ref());
        let new = entries_by_name(change.new_row.as_ref());
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) {
                seeds.insert((*name).to_string());
            }
        }
    }
    seeds
}

/// The simple names whose Java types the sync's changed files hold
/// differently, all of them taken together: a type came or went, took
/// another qualified name, or is read in another package (the namesakes of
/// a name are parted by package as resolution reads it). A type moving to
/// another changed file read in the same package keeps what its name means.
fn type_seeds(changes: &JavaChanges) -> BTreeSet<String> {
    let mut before: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    let mut after: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for change in changes.changes.values() {
        for (name, qualified) in &change.old_types {
            before
                .entry(name)
                .or_default()
                .push((qualified, &change.old_package));
        }
        for (name, qualified) in &change.new_types {
            after
                .entry(name)
                .or_default()
                .push((qualified, &change.new_package));
        }
    }
    for types in before.values_mut().chain(after.values_mut()) {
        types.sort_unstable();
    }
    before
        .keys()
        .chain(after.keys())
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| (*name).to_string())
        .collect()
}

/// A stored row read without its scope ([`HeadRow`]): what the lanes read
/// of every row. A file's package and imports are read only where a head of
/// it writes a name a sync's type changes seed ([`moved_writers`]), one
/// file at a time, so a sync never holds every file's imports.
#[derive(Deserialize)]
struct StoredRow {
    entries: Vec<HeadEntry>,
    #[serde(default)]
    read_package: Option<String>,
}

/// Every row the store holds, by path, without its scope: the unchanged
/// files' and the changed files' old ones.
fn stored_rows(store: &Store) -> Result<BTreeMap<String, StoredRow>> {
    Ok(store
        .project_metadata_with_prefix(HEAD_ROW_KEY_PREFIX)?
        .into_iter()
        .filter_map(|(key, value)| {
            let path = key.strip_prefix(HEAD_ROW_KEY_PREFIX)?.to_string();
            serde_json::from_str::<StoredRow>(&value)
                .ok()
                .map(|row| (path, row))
        })
        .collect())
}

/// Each name some head writes, by either reader, with the names of the
/// entries writing it: every stored row's and the changed files' new rows'.
fn naming(
    rows: &BTreeMap<String, StoredRow>,
    changes: &JavaChanges,
) -> HashMap<String, BTreeSet<String>> {
    let mut naming: HashMap<String, BTreeSet<String>> = HashMap::new();
    for entry in rows.values().flat_map(|row| &row.entries).chain(
        changes
            .changes
            .values()
            .filter_map(|change| change.new_row.as_ref())
            .flat_map(|row| &row.entries),
    ) {
        for written in entry.names() {
            naming
                .entry(written.to_string())
                .or_default()
                .insert(entry.name.clone());
        }
    }
    naming
}

/// `seeds` and the name of every entry whose head names one of the names
/// already reached, until none is added.
fn closure(
    naming: &HashMap<String, BTreeSet<String>>,
    seeds: BTreeSet<String>,
) -> BTreeSet<String> {
    let mut reached = seeds.clone();
    let mut queue: VecDeque<String> = seeds.into_iter().collect();
    while let Some(name) = queue.pop_front() {
        for deriving in naming.get(&name).into_iter().flatten() {
            if reached.insert(deriving.clone()) {
                queue.push_back(deriving.clone());
            }
        }
    }
    reached
}

fn is_java_type(node: &Node) -> bool {
    node.language == Language::Java
        && matches!(
            node.kind,
            NodeKind::Class | NodeKind::Interface | NodeKind::Enum
        )
}

/// The qualified names of the Java types whose heads write a name to the
/// ancestor walk: the `entries` with ancestors.
fn headed<'r>(entries: impl Iterator<Item = &'r HeadEntry>) -> HashSet<&'r str> {
    entries
        .filter(|entry| !entry.ancestors.is_empty())
        .map(|entry| entry.qualified_name.as_str())
        .collect()
}

/// The package resolution reads an unchanged file declaring the Java type
/// `node` in: its row's record, else the package its declaration gives
/// the type's qualified name, the qualified name's first segment when the
/// file declares that namespace (`declared`, each namespace's files, read
/// once).
fn unchanged_read_package(
    store: &Store,
    rows: &BTreeMap<String, StoredRow>,
    node: &Node,
    declared: &mut HashMap<String, HashSet<String>>,
) -> Result<String> {
    if let Some(package) = rows
        .get(&node.file_path)
        .and_then(|row| row.read_package.as_ref())
    {
        return Ok(package.clone());
    }
    let Some((first, _)) = node.qualified_name.split_once("::") else {
        return Ok(String::new());
    };
    if !declared.contains_key(first) {
        let files = store
            .nodes_by_qualified_name(first)?
            .into_iter()
            .filter(|namespace| {
                namespace.kind == NodeKind::Namespace && namespace.language == Language::Java
            })
            .map(|namespace| namespace.file_path)
            .collect();
        declared.insert(first.to_string(), files);
    }
    Ok(if declared[first].contains(&node.file_path) {
        first.to_string()
    } else {
        String::new()
    })
}

/// The names of `names` the heads of `entries` write to the ancestor walk,
/// each with the names of the entries writing it.
fn written<'r>(
    entries: &'r [HeadEntry],
    names: &BTreeSet<String>,
) -> BTreeMap<&'r str, BTreeSet<&'r str>> {
    let mut written: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in entries {
        for name in entry
            .ancestors
            .iter()
            .filter(|written| names.contains(*written))
        {
            written
                .entry(name.as_str())
                .or_default()
                .insert(entry.name.as_str());
        }
    }
    written
}

/// `name`'s Java types before and after the changes ([`JavaNamesakes`]),
/// each by qualified name and read package: its unchanged files' and each
/// changed file's on that side.
fn namesakes_of(
    store: &Store,
    changes: &JavaChanges,
    rows: &BTreeMap<String, StoredRow>,
    name: &str,
    declared: &mut HashMap<String, HashSet<String>>,
) -> Result<(JavaNamesakes, JavaNamesakes)> {
    let mut unchanged_types = Vec::new();
    for node in store.nodes_by_name(name)? {
        if is_java_type(&node) && !changes.changes.contains_key(&node.file_path) {
            let package = unchanged_read_package(store, rows, &node, declared)?;
            unchanged_types.push((node.qualified_name, package));
        }
    }
    let side = |old: bool| -> Vec<(&str, &str)> {
        let changed_types = changes.changes.values().flat_map(|change| {
            let (types, package) = if old {
                (&change.old_types, &change.old_package)
            } else {
                (&change.new_types, &change.new_package)
            };
            types
                .iter()
                .filter(|(simple, _)| simple == name)
                .map(move |(_, qualified)| (qualified.as_str(), package.as_str()))
        });
        unchanged_types
            .iter()
            .map(|(qualified, package)| (qualified.as_str(), package.as_str()))
            .chain(changed_types)
            .collect()
    };
    Ok((
        JavaNamesakes::new(side(true)),
        JavaNamesakes::new(side(false)),
    ))
}

/// How many types a name's namesakes before and after the changes hold.
#[cfg(test)]
fn namesakes_types(sides: &(JavaNamesakes, JavaNamesakes)) -> usize {
    sides.0.all().count() + sides.1.all().count()
}

/// Where the heads of a file writing a name after a sync's changes read
/// it in: an unchanged file's scope is in its stored row, read when the
/// file's turn comes; a changed file's in its new row.
enum WriterScope<'r> {
    Stored(&'r str),
    New(&'r HeadScope),
}

/// The writer files' scope keys that can be a seed name's part keys, each
/// once, by index.
#[derive(Default)]
struct WriterKeys {
    index: HashMap<String, u32>,
    text: Vec<String>,
}

impl WriterKeys {
    fn id(&mut self, key: &str) -> u32 {
        if let Some(&id) = self.index.get(key) {
            return id;
        }
        let id = u32::try_from(self.text.len()).expect("under 2^32 writer keys");
        self.index.insert(key.to_string(), id);
        self.text.push(key.to_string());
        id
    }
}

/// One writer file's keys among [`WriterKeys`], by index, sorted.
struct FileKeys<'k> {
    keys: &'k WriterKeys,
    ids: &'k [u32],
}

impl ScopeKeys for FileKeys<'_> {
    fn key_count(&self) -> usize {
        self.ids.len()
    }

    fn each_key(&self) -> impl Iterator<Item = &str> {
        self.ids
            .iter()
            .map(|&id| self.keys.text[id as usize].as_str())
    }

    fn has_key(&self, key: &str) -> bool {
        self.keys
            .index
            .get(key)
            .is_some_and(|id| self.ids.binary_search(id).is_ok())
    }
}

/// The names of the heads whose meaning of one of `names` its types'
/// changes ([`type_seeds`]) move. Each name's types before and after the
/// changes ([`namesakes_of`]) are compared; a head writing the name moved
/// when the types it means, in its file's scope, that write a name differ.
/// A type whose head writes nothing adds no name to a walk, so gson's
/// `TypeToken` renamed moves nothing. An anonymous class instantiating a
/// name starts its walk from all the name's types, so it moves only when
/// one whose head writes a name comes, goes or takes another qualified
/// name, which moves that type's row, and the row's lane sends the
/// anonymous class whole.
///
/// A meaning depends on a file's scope only through the keys that are one
/// of the name's part keys, so the lane runs in four passes, each holding
/// one file's scope or one name's types at a time. The first lists the
/// files whose heads write one of the names and what each writes; a name
/// no head writes is not read. The second reads each written name's types
/// on both sides, notes a hash of each of their part keys, and drops them.
/// The third reads the writer files one at a time, an unchanged file's
/// scope from its stored row, builds its keys once, keeps by index those
/// whose hash is noted, and drops the scope and the keys before the next
/// file's. The fourth reads each name's types again and compares, for each
/// file writing it, its two meanings in the keys the file kept, then drops
/// them. So the lane holds, beside the rows, one name's types or one
/// file's keys, the hashes of the names' part keys, and each writer file's
/// kept keys, by index, each distinct one once. A stored row whose scope
/// does not read moves every head of it writing a name. A name costs two
/// reads of its types and, for each file writing it, two meanings looked
/// up from the fewer of the file's kept keys and the name's part keys.
fn moved_writers(
    store: &Store,
    changes: &JavaChanges,
    rows: &BTreeMap<String, StoredRow>,
    names: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let changed = |path: &str| changes.changes.contains_key(path);
    let unchanged_rows = || rows.iter().filter(|(path, _)| !changed(path));
    let headed_before = headed(
        unchanged_rows().flat_map(|(_, row)| &row.entries).chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.old_row.as_ref())
                .flat_map(|row| &row.entries),
        ),
    );
    let headed_after = headed(
        unchanged_rows().flat_map(|(_, row)| &row.entries).chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.new_row.as_ref())
                .flat_map(|row| &row.entries),
        ),
    );
    // The files whose heads write a name after the changes, the unchanged
    // files' and the changed files' new rows, each with where its scope
    // is, and for each name the files writing it with the entries that do.
    let mut writer_scopes: Vec<WriterScope> = Vec::new();
    let mut writers: BTreeMap<&str, Vec<(usize, BTreeSet<&str>)>> = BTreeMap::new();
    for (entries, scope) in unchanged_rows()
        .map(|(path, row)| (row.entries.as_slice(), WriterScope::Stored(path)))
        .chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.new_row.as_ref())
                .map(|row| (row.entries.as_slice(), WriterScope::New(&row.scope))),
        )
    {
        let written = written(entries, names);
        if written.is_empty() {
            continue;
        }
        let file = writer_scopes.len();
        writer_scopes.push(scope);
        for (name, entries) in written {
            writers.entry(name).or_default().push((file, entries));
        }
    }
    let hasher = RandomState::new();
    let mut declared = HashMap::new();
    let mut part_keys: HashSet<u64> = HashSet::new();
    for &name in writers.keys() {
        let sides = namesakes_of(store, changes, rows, name, &mut declared)?;
        #[cfg(test)]
        crate::sync::tests::note_java_namesakes_built(namesakes_types(&sides));
        for key in sides.0.part_keys().chain(sides.1.part_keys()) {
            part_keys.insert(hasher.hash_one(key));
        }
        #[cfg(test)]
        crate::sync::tests::note_java_namesakes_dropped(namesakes_types(&sides));
    }
    let mut kept = WriterKeys::default();
    let mut file_keys: Vec<Option<Box<[u32]>>> = Vec::with_capacity(writer_scopes.len());
    for scope in &writer_scopes {
        let stored;
        let scope = match scope {
            WriterScope::New(scope) => Some(*scope),
            WriterScope::Stored(path) => {
                stored = read_row(store, path)?;
                stored.as_ref().map(|row| &row.scope)
            }
        };
        file_keys.push(scope.map(|scope| {
            #[cfg(test)]
            crate::sync::tests::note_java_writer_scope(scope);
            let keys = scope.keys();
            #[cfg(test)]
            crate::sync::tests::note_java_writer_keys_built();
            let mut ids: Vec<u32> = keys
                .iter()
                .filter(|key| part_keys.contains(&hasher.hash_one(key.as_str())))
                .map(|key| kept.id(key))
                .collect();
            drop(keys);
            #[cfg(test)]
            crate::sync::tests::note_java_writer_keys_dropped(1);
            ids.sort_unstable();
            #[cfg(test)]
            crate::sync::tests::note_java_writer_keys_kept(ids.len());
            ids.into_boxed_slice()
        }));
    }
    drop(part_keys);
    let writing = |meant: BTreeSet<&str>, headed: &HashSet<&str>| -> BTreeSet<String> {
        meant
            .into_iter()
            .filter(|qualified| headed.contains(qualified))
            .map(str::to_string)
            .collect()
    };
    let mut moved = BTreeSet::new();
    for (name, files) in writers {
        let sides = namesakes_of(store, changes, rows, name, &mut declared)?;
        #[cfg(test)]
        crate::sync::tests::note_java_namesakes_built(namesakes_types(&sides));
        let (before, after) = &sides;
        for (file, entries) in files {
            let moves = match &file_keys[file] {
                Some(ids) => {
                    let keys = FileKeys { keys: &kept, ids };
                    writing(before.meaning(&keys), &headed_before)
                        != writing(after.meaning(&keys), &headed_after)
                }
                None => true,
            };
            if moves {
                moved.extend(entries.into_iter().map(str::to_string));
            }
        }
        #[cfg(test)]
        crate::sync::tests::note_java_namesakes_dropped(namesakes_types(&sides));
    }
    Ok(moved)
}

/// The lines of the unchanged Java types of a `named` name and of the
/// anonymous classes instantiating one, by file, each its first and last
/// line, sorted and merged: the references whose sites read those types
/// around them lie there.
fn dependent_spans(
    store: &Store,
    named: &BTreeSet<String>,
    unchanged: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, Vec<(i64, i64)>>> {
    let mut spans: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    for name in named {
        for node in store.nodes_by_name(name)? {
            if is_java_type(&node) && unchanged(&node.file_path) {
                spans
                    .entry(node.file_path)
                    .or_default()
                    .push((node.start_line, node.end_line));
            }
        }
    }
    for name in named {
        for node in store.nodes_by_name_prefix(&format!("<{name}$anon@"), i64::MAX)? {
            if node.language == Language::Java
                && node.kind == NodeKind::Class
                && unchanged(&node.file_path)
            {
                spans
                    .entry(node.file_path)
                    .or_default()
                    .push((node.start_line, node.end_line));
            }
        }
    }
    for lines in spans.values_mut() {
        lines.sort_unstable();
        let mut merged: Vec<(i64, i64)> = Vec::with_capacity(lines.len());
        for &(first, last) in lines.iter() {
            match merged.last_mut() {
                Some((_, end)) if first <= end.saturating_add(1) => *end = (*end).max(last),
                _ => merged.push((first, last)),
            }
        }
        *lines = merged;
    }
    Ok(spans)
}

/// The unchanged files declaring a Java type of a `closure` name, or an
/// anonymous class instantiating one.
fn head_dependents(
    store: &Store,
    closure: &BTreeSet<String>,
    unchanged: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for name in closure {
        for node in store.nodes_by_name(name)? {
            if node.language == Language::Java
                && matches!(
                    node.kind,
                    NodeKind::Class | NodeKind::Interface | NodeKind::Enum
                )
                && unchanged(&node.file_path)
            {
                files.insert(node.file_path);
            }
        }
        for node in store.nodes_by_name_prefix(&format!("<{name}$anon@"), i64::MAX)? {
            if node.language == Language::Java
                && node.kind == NodeKind::Class
                && unchanged(&node.file_path)
            {
                files.insert(node.file_path);
            }
        }
    }
    Ok(files)
}

/// The packages whose presence in the project the sync flipped: declared
/// before the change and by no file after it, or the other way round.
fn flipped_packages(
    store: &Store,
    changes: &JavaChanges,
    unchanged: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let mut sides: BTreeMap<&str, (bool, bool)> = BTreeMap::new();
    for change in changes.changes.values() {
        for package in &change.old_packages {
            sides.entry(package).or_default().0 = true;
        }
        for package in &change.new_packages {
            sides.entry(package).or_default().1 = true;
        }
    }
    let mut flipped = BTreeSet::new();
    for (package, (before, after)) in sides {
        if before == after {
            continue;
        }
        let elsewhere = store.nodes_by_qualified_name(package)?.iter().any(|node| {
            node.kind == NodeKind::Namespace && is_jvm(node.language) && unchanged(&node.file_path)
        });
        if !elsewhere {
            flipped.insert(package.to_string());
        }
    }
    Ok(flipped)
}

/// The unchanged Java and Kotlin files with an import binding from under a
/// `flipped` package, read from their text as resolution reads them (Kotlin
/// since W4-JVM-03, upstream #2196).
fn import_dependents(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    flipped: &BTreeSet<String>,
    unchanged: impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let prefixes: Vec<String> = flipped
        .iter()
        .map(|package| format!("{package}."))
        .collect();
    let mut files = BTreeSet::new();
    for file in store.all_files()? {
        if !matches!(file.language, Language::Java | Language::Kotlin) || !unchanged(&file.path) {
            continue;
        }
        let Some(text) = read_text(project_root, &file.path, max_file_size) else {
            continue;
        };
        if codegraph_resolve::import_resolver::extract_import_mappings(&text, file.language)
            .iter()
            .any(|mapping| {
                prefixes
                    .iter()
                    .any(|prefix| mapping.source.starts_with(prefix))
            })
        {
            files.insert(file.path);
        }
    }
    Ok(files)
}

/// Read what the Java lanes call for, after every changed file is
/// re-extracted (the store holds the new nodes; the rows are still the old
/// ones). With `bootstrap`, every row is rebuilt from disk instead and every
/// Java file re-resolves.
pub(crate) fn java_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &JavaChanges,
    reindexed: &HashSet<String>,
    removed: &BTreeSet<String>,
    bootstrap: bool,
) -> Result<JavaRefresh> {
    let mut refresh = JavaRefresh::default();
    let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if file.language != Language::Java {
                continue;
            }
            let row = match changes.changes.get(&file.path) {
                Some(change) => encoded(change.new_row.as_ref()),
                None => read_text(project_root, &file.path, max_file_size).and_then(|text| {
                    store.nodes_by_file_path(&file.path).ok().and_then(|nodes| {
                        encoded(row_of_text(file.language, &text, &nodes).as_ref())
                    })
                }),
            };
            if unchanged(&file.path) {
                refresh.files.insert(file.path.clone());
            }
            refresh.rows.insert(file.path, row);
        }
        return Ok(refresh);
    }
    for (path, change) in &changes.changes {
        if change.old_row.is_some() || change.new_row.is_some() {
            refresh
                .rows
                .insert(path.clone(), encoded(change.new_row.as_ref()));
        }
    }
    let seeds = seeds(changes);
    let types = type_seeds(changes);
    let mut spans = BTreeMap::new();
    if !seeds.is_empty() || !types.is_empty() {
        let rows = stored_rows(store)?;
        let naming = naming(&rows, changes);
        if !seeds.is_empty() {
            let closure = closure(&naming, seeds);
            refresh
                .files
                .extend(head_dependents(store, &closure, unchanged)?);
        }
        if !types.is_empty() {
            let moved = moved_writers(store, changes, &rows, &types)?;
            if !moved.is_empty() {
                let closure = closure(&naming, moved);
                spans = dependent_spans(store, &closure, unchanged)?;
            }
        }
    }
    let flipped = flipped_packages(store, changes, unchanged)?;
    if !flipped.is_empty() {
        refresh.files.extend(import_dependents(
            store,
            project_root,
            max_file_size,
            &flipped,
            unchanged,
        )?);
    }
    spans.retain(|path, _| !refresh.files.contains(path));
    refresh.spans = spans;
    Ok(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, supertypes: &[&str]) -> HeadEntry {
        HeadEntry {
            name: name.to_string(),
            qualified_name: format!("app::{name}"),
            supertypes: supertypes.iter().map(|s| s.to_string()).collect(),
            ancestors: supertypes.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn change(old: Vec<HeadEntry>, new: Vec<HeadEntry>) -> JavaChanges {
        let mut changes = JavaChanges::default();
        changes.changes.insert(
            "src/A.java".to_string(),
            Change {
                old_row: (!old.is_empty()).then_some(HeadRow {
                    entries: old,
                    ..HeadRow::default()
                }),
                new_row: (!new.is_empty()).then_some(HeadRow {
                    entries: new,
                    ..HeadRow::default()
                }),
                ..Change::default()
            },
        );
        changes
    }

    #[test]
    fn a_changed_head_seeds_its_name() {
        let changes = change(
            vec![entry("Base", &["Root"])],
            vec![entry("Base", &["Other"])],
        );
        assert_eq!(seeds(&changes), BTreeSet::from(["Base".to_string()]));
    }

    #[test]
    fn an_unchanged_head_seeds_nothing() {
        let changes = change(
            vec![entry("Base", &["Root"])],
            vec![entry("Base", &["Root"])],
        );
        assert!(seeds(&changes).is_empty());
    }

    #[test]
    fn same_named_entries_changing_places_seed_their_name() {
        let a = HeadEntry {
            qualified_name: "app::A::Node".to_string(),
            ..entry("Node", &["X"])
        };
        let b = HeadEntry {
            qualified_name: "app::B::Node".to_string(),
            ..entry("Node", &["Y"])
        };
        let changes = change(vec![a.clone(), b.clone()], vec![b, a]);
        assert_eq!(seeds(&changes), BTreeSet::from(["Node".to_string()]));
    }

    #[test]
    fn an_added_or_removed_head_seeds_its_name() {
        let added = change(Vec::new(), vec![entry("Fresh", &["Base"])]);
        assert_eq!(seeds(&added), BTreeSet::from(["Fresh".to_string()]));
        let removed = change(vec![entry("Gone", &["Base"])], Vec::new());
        assert_eq!(seeds(&removed), BTreeSet::from(["Gone".to_string()]));
    }

    #[test]
    fn a_changed_import_seeds_every_name_of_the_file() {
        let row = |imports: &[&str]| HeadRow {
            entries: vec![entry("Mid", &["Base"]), entry("Other", &["Root"])],
            scope: codegraph_resolve::java_scope::HeadScope {
                package: "m".to_string(),
                single: imports.iter().map(|s| s.to_string()).collect(),
                demand: Vec::new(),
            },
            read_package: None,
        };
        let mut changes = JavaChanges::default();
        changes.changes.insert(
            "src/m/Mid.java".to_string(),
            Change {
                old_row: Some(row(&["x.Base"])),
                new_row: Some(row(&["y.Base"])),
                ..Change::default()
            },
        );
        assert_eq!(
            seeds(&changes),
            BTreeSet::from(["Mid".to_string(), "Other".to_string()])
        );
        let mut same = JavaChanges::default();
        same.changes.insert(
            "src/m/Mid.java".to_string(),
            Change {
                old_row: Some(row(&["x.Base"])),
                new_row: Some(row(&["x.Base"])),
                ..Change::default()
            },
        );
        assert!(seeds(&same).is_empty());
    }

    /// A changed file's path and its types before and after, by simple and
    /// qualified name.
    type Typed<'s> = (&'s str, &'s [(&'s str, &'s str)], &'s [(&'s str, &'s str)]);

    fn typed(files: &[Typed<'_>]) -> JavaChanges {
        let types = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(name, qualified)| (name.to_string(), qualified.to_string()))
                .collect()
        };
        let mut changes = JavaChanges::default();
        for (path, old, new) in files {
            changes.changes.insert(
                path.to_string(),
                Change {
                    old_types: types(old),
                    new_types: types(new),
                    ..Change::default()
                },
            );
        }
        changes
    }

    #[test]
    fn a_type_that_came_went_or_moved_package_seeds_its_name() {
        let added = typed(&[("src/c/Top.java", &[], &[("Top", "c::Top")])]);
        assert_eq!(type_seeds(&added), BTreeSet::from(["Top".to_string()]));
        let removed = typed(&[("src/c/Top.java", &[("Top", "c::Top")], &[])]);
        assert_eq!(type_seeds(&removed), BTreeSet::from(["Top".to_string()]));
        let moved = typed(&[("src/c/Top.java", &[("Top", "c::Top")], &[("Top", "d::Top")])]);
        assert_eq!(type_seeds(&moved), BTreeSet::from(["Top".to_string()]));
        let doubled = typed(&[
            ("src/c/Top.java", &[("Top", "c::Top")], &[("Top", "c::Top")]),
            ("src/c/Again.java", &[], &[("Top", "c::Top")]),
        ]);
        assert_eq!(type_seeds(&doubled), BTreeSet::from(["Top".to_string()]));
    }

    #[test]
    fn a_type_kept_or_moved_to_another_changed_file_seeds_nothing() {
        let kept = typed(&[(
            "src/c/Top.java",
            &[("Top", "c::Top"), ("Inner", "c::Top::Inner")],
            &[("Inner", "c::Top::Inner"), ("Top", "c::Top")],
        )]);
        assert!(type_seeds(&kept).is_empty());
        let moved = typed(&[
            ("src/c/Top.java", &[("Top", "c::Top")], &[]),
            ("src/c/Moved.java", &[], &[("Top", "c::Top")]),
        ]);
        assert!(type_seeds(&moved).is_empty());
    }

    /// A changed file's path, its types (by simple and qualified name) and
    /// the package it is read in, before and after.
    type Read<'s> = (
        &'s str,
        (&'s [(&'s str, &'s str)], &'s str),
        (&'s [(&'s str, &'s str)], &'s str),
    );

    fn read(files: &[Read<'_>]) -> JavaChanges {
        let types = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(name, qualified)| (name.to_string(), qualified.to_string()))
                .collect()
        };
        let mut changes = JavaChanges::default();
        for (path, (old, old_package), (new, new_package)) in files {
            changes.changes.insert(
                path.to_string(),
                Change {
                    old_types: types(old),
                    new_types: types(new),
                    old_package: old_package.to_string(),
                    new_package: new_package.to_string(),
                    ..Change::default()
                },
            );
        }
        changes
    }

    #[test]
    fn a_type_read_in_another_package_seeds_its_name() {
        let edited = read(&[(
            "src/n/Top.java",
            (&[("Top", "Top")], "zz"),
            (&[("Top", "Top")], ""),
        )]);
        assert_eq!(type_seeds(&edited), BTreeSet::from(["Top".to_string()]));
        let moved = read(&[
            ("src/n/Top.java", (&[("Top", "Top")], "zz"), (&[], "")),
            ("src/m/Top.java", (&[], ""), (&[("Top", "Top")], "")),
        ]);
        assert_eq!(type_seeds(&moved), BTreeSet::from(["Top".to_string()]));
        let same = read(&[
            ("src/n/Top.java", (&[("Top", "Top")], "zz"), (&[], "")),
            ("src/m/Top.java", (&[], ""), (&[("Top", "Top")], "zz")),
        ]);
        assert!(type_seeds(&same).is_empty());
    }

    #[test]
    fn the_read_package_is_recorded_only_where_the_declaration_gives_another() {
        let node = |kind: NodeKind, name: &str, qualified: &str| Node {
            id: format!("{}:{qualified}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: qualified.to_string(),
            file_path: "src/n/Top.java".to_string(),
            language: Language::Java,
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
        let top = node(NodeKind::Class, "Top", "Top");
        let block =
            "public class Top {\n    String s = \"\"\"\n        package zz;\n        \"\"\";\n}\n";
        let row = HeadRow::of(block, std::slice::from_ref(&top));
        assert_eq!(row.read_package.as_deref(), Some("zz"));
        assert!(!row.is_empty());
        assert_eq!(read_package(Some(&row), std::slice::from_ref(&top)), "zz");
        let plain = HeadRow::of("public class Top {\n}\n", std::slice::from_ref(&top));
        assert!(plain.is_empty());
        assert_eq!(read_package(None, std::slice::from_ref(&top)), "");
        let packaged = [
            node(NodeKind::Namespace, "a.b", "a.b"),
            node(NodeKind::Class, "Top", "a.b::Top"),
        ];
        let declared = HeadRow::of("package a.b;\n\npublic class Top {\n}\n", &packaged);
        assert!(declared.is_empty());
        assert_eq!(read_package(None, &packaged), "a.b");
        let spaced = [
            node(NodeKind::Namespace, "a . b", "a . b"),
            node(NodeKind::Class, "Top", "a . b::Top"),
        ];
        let unread = HeadRow::of("package a . b;\n\npublic class Top {\n}\n", &spaced);
        assert_eq!(unread.read_package.as_deref(), Some(""));
        assert_eq!(read_package(Some(&unread), &spaced), "");
        let none = HeadRow::of(block, &[]);
        assert!(
            none.is_empty(),
            "a file declaring no Java type records nothing"
        );
    }

    #[test]
    fn rows_round_trip() {
        let row = HeadRow {
            entries: vec![entry("Base", &["Root"]), entry("Child", &["Base"])],
            ..HeadRow::default()
        };
        assert_eq!(HeadRow::decode(&row.encode()), Some(row.clone()));
        assert!(!row.encode().contains("read_package"));
        let read = HeadRow {
            read_package: Some("zz".to_string()),
            ..row
        };
        assert_eq!(HeadRow::decode(&read.encode()), Some(read));
        assert_eq!(HeadRow::decode("not json"), None);
    }

    /// A full index keeps each row encoded and writes it as kept; a sync
    /// reads every row back without its scope, and one file's whole row,
    /// scope included, when it asks for that file.
    #[test]
    fn index_rows_are_written_as_kept_and_read_back_without_their_scopes() {
        let row = HeadRow {
            entries: vec![entry("Child", &["Base"])],
            scope: HeadScope {
                package: "q".to_string(),
                single: vec!["a.Base".to_string()],
                demand: vec!["z".to_string()],
            },
            read_package: Some("zz".to_string()),
        };
        let path = "src/q/Child.java";
        let dir = crate::sync::tests::TestDir::new("java-index-rows");
        let store = Store::open(&crate::sync::default_db_path(dir.path()).unwrap()).unwrap();
        write_index_rows(&store, &mut [(path.to_string(), row.encode())]).unwrap();
        assert_eq!(
            store.get_project_metadata(&head_row_key(path)).unwrap(),
            Some(row.encode())
        );
        let stored = stored_rows(&store).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[path].entries, row.entries);
        assert_eq!(stored[path].read_package, row.read_package);
        assert_eq!(read_row(&store, path).unwrap(), Some(row));
    }
}
