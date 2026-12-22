//! What a call through a class name reads of the supertypes class heads name
//! (W5-07, upstream #2180, [`codegraph_resolve::class_heads`]), so that a
//! sync re-resolves an unchanged file as a fresh index would.
//!
//! `User.create()` reaches the method `User` inherits, walking at most five
//! levels up the supertypes each declaration's head names, read from source
//! (`declared_supertypes`). That text is gone once a file changes on disk,
//! so every full index, migration and sync writes a row per file declaring a
//! type such a walk reads, with an entry per declaration: its language, its
//! name and the supertypes its own head writes
//! ([`codegraph_resolve::class_heads::declaration_heads`]; a Python class's
//! base list is read whole, to its closing parenthesis and past a PEP 695
//! type parameter list, its type arguments left out, so an edit of a second
//! line moves the entry and an edit of a type argument alone does not). A
//! sync compares each changed file's row with its new text; the type names
//! whose entries came, went or changed are the seeds. So is a TS/JS type
//! whose head reads the same but whose `extends` or `implements`
//! references, resolved again over the store the sync has written, lead to
//! other nodes than its edges did (an import naming another module, or one
//! removed), in a changed file
//! or in an unchanged one the sync re-resolves whole (an importer of a
//! barrel whose re-exports moved, of a file that now answers its import),
//! compared once every lane has sent its files whole
//! ([`ClassHeadRefresh::compare_dependents`]): the types those edges led to
//! and lead to count among its supertypes, the edges into a changed file's
//! types that went with its old nodes included. For each seed:
//!
//! - the receivers whose walk reads the seed's head are the seed and the
//!   types below it, at most four levels down the rows' heads, before or
//!   after the change;
//! - the targets such a walk reaches through the seed are its supertypes at
//!   most five levels up, before or after;
//! - the edges to a method named like a target's re-resolve at their sites,
//!   cross-file and same-file;
//! - the unresolved references written through a receiver (`X.m`, `X::m`)
//!   are retried at their sites, however many there are (the shared tail
//!   lookup caps them);
//! - the parked calls through any receiver named like a TS/JS target's
//!   method (`s.area` for `Shape::area`) are retried at their sites, however
//!   many there are: a typed call climbs its type's own `extends` and
//!   `implements` edges (upstream #2726), from a declaration below the seed;
//! - in the languages whose calls on the caller's own class climb its
//!   resolved edges ([`codegraph_resolve::enclosing_members`]: Java, Scala,
//!   Python, TS/JS), every member a target declares counts by its name for
//!   the calls, a property, a field or a nested class as well as a method:
//!   the call edges to a member of such a name that is not a method
//!   re-resolve at their sites, and the parked bare calls of those names are
//!   retried at theirs, whatever class makes them, however many there are;
//!   and every reference made in
//!   a receiver's declaration or in a type nested in it, resolved or not,
//!   is retried at its site, as the walk's answer there may move with the
//!   seed whatever it declares (a bare call stops at a type with no
//!   resolved supertype, a walk past its budget or a Python class's bases
//!   with no consistent order leave the call to the ranking); a file whose
//!   sites are more than 1,024, or whose receivers' nodes are more than
//!   half of its own, is re-resolved whole;
//! - the calls through a Python module-level instance of a receiver
//!   (`_svc.delete(obj)` after `_svc = SceneService()`, upstream #2608), in
//!   the instance's own module, are re-resolved at their sites, resolved or
//!   not, however many there are.
//!
//! A call through such an instance also reads its class's body and its
//! supertypes' bodies (the method, an attribute or property of the name) in
//! files no head change may move, and each supertype as the file of the
//! class naming it imports it, which an import statement elsewhere may move
//! (`lib.py` re-exporting another `Base`): the calls through the instances
//! of every Python class a changed file declares, before or after the
//! change, of each name an import statement that came or went binds or
//! re-exports (`pkg/__init__.py` re-exporting another `Service`), and of
//! the classes below one of these at most five levels down the rows' heads, each level read through the names stored imports
//! bind its classes to (`from base import Base as B`, `class Child(B)`),
//! are re-resolved at their sites as well, however many there are. The
//! instances are found by the stored values of the modules' variables (`=
//! SceneService(…)`, or `= Svc(…)` where a stored import binds the class as
//! `Svc`), never by reading a file.
//!
//! The rows are written last, with the other rows. An index without the
//! marker at [`VERSION`] re-resolves every file such a walk reads once and
//! rebuilds the rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind, UnresolvedRef};
use codegraph_resolve::ReferenceResolver;
pub use codegraph_resolve::class_heads::{HeadEntry, HeadsRow, ROW_KEY_PREFIX, row_key};
use codegraph_resolve::class_heads::{declaration_heads, name_supertypes};
use codegraph_resolve::source_facts::SourceFacts;
use codegraph_store::Store;
use codegraph_store::queries::{FileReferenceSite, PythonImportAliases, ReferenceSite};

/// Metadata key present when no sync left a class-name call unrefreshed.
pub const VERSION_KEY: &str = "class_heads_version";
/// Value of [`VERSION_KEY`]: 3 since a Python entry records its base list
/// read whole, without type arguments, a factory base by its class and
/// arguments, a plain function's call by its arguments.
pub const VERSION: &str = "3";

/// How many levels up a walk from a class name goes (`inheritedClassMethod`).
const WALK_LEVELS: usize = 5;

/// The type an entry declares, as a walk reads it.
fn entry_key(entry: &HeadEntry) -> TypeKey {
    (entry.language.as_str(), entry.name.clone())
}

/// Whether a file of `language` can declare a type a walk from a class name
/// reads (the languages `declared_supertypes` reads, and the component files
/// whose scripts declare TS/JS types).
fn may_declare(language: Language) -> bool {
    matches!(
        language,
        Language::Java
            | Language::CSharp
            | Language::Kotlin
            | Language::Dart
            | Language::Swift
            | Language::ObjC
            | Language::Scala
            | Language::Pascal
            | Language::Python
            | Language::Ruby
            | Language::Php
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::Vue
            | Language::Svelte
            | Language::Astro
    )
}

/// Whether a declaration of `language` is a TS/JS one, whose typed calls
/// also climb its own `extends`/`implements` edges.
fn is_es_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::Vue
            | Language::Svelte
            | Language::Astro
    )
}

/// Whether a declaration of `language` has calls that climb its own
/// `extends`/`implements` edges: a TS/JS one's typed calls, and a call on
/// the caller's own class or what it inherits in Java, Scala, Python and
/// TS/JS ([`codegraph_resolve::enclosing_members`]).
fn climbs_edges(language: Language) -> bool {
    is_es_language(language) || codegraph_resolve::enclosing_members::walks_language(language)
}

/// `source`'s row, `None` when it records nothing: a file no walk reads, one
/// declaring no type, or one that is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<HeadsRow> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<HeadsRow> {
    if !may_declare(language) {
        return None;
    }
    let facts = SourceFacts::new(Arc::from(text));
    let mut entries: Vec<HeadEntry> = nodes
        .iter()
        .filter_map(|node| {
            declaration_heads(&facts, node).map(|heads| HeadEntry {
                language: node.language,
                name: node.name.clone(),
                heads,
            })
        })
        .collect();
    entries.sort();
    (!entries.is_empty()).then_some(HeadsRow { entries })
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, HeadsRow)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&row_key(path), &row.encode())?;
    }
    Ok(())
}

/// Whether this index needs every such file re-resolved and its rows rebuilt.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every class-name call is current: a full index, a migration,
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

fn read_row(store: &Store, path: &str) -> Result<Option<HeadsRow>> {
    Ok(store
        .get_project_metadata(&row_key(path))?
        .and_then(|value| HeadsRow::decode(&value)))
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<HeadsRow>,
    new_row: Option<HeadsRow>,
    /// The nodes each type of the old row whose calls climb its edges
    /// ([`climbs_edges`]) reached through its declarations' `extends` and
    /// `implements` edges before the change.
    old_supertypes: BTreeMap<TypeKey, BTreeSet<String>>,
}

/// What a sync's changed files held for this lane.
#[derive(Debug, Default)]
pub(crate) struct ClassHeadChanges {
    changes: BTreeMap<String, Change>,
    /// The `extends` and `implements` edges into the changed files'
    /// declarations whose calls climb them ([`climbs_edges`]) before the
    /// change, by source node: each target and its
    /// type. They went with the old nodes, and a dependent's walk climbed
    /// them.
    old_incoming: BTreeMap<String, BTreeSet<(String, TypeKey)>>,
}

impl ClassHeadChanges {
    /// `path` changed (its old row, nodes and edges still in the store, its
    /// old nodes `old_nodes`) to `new` (its language, text and nodes), or
    /// left the index (`None`).
    pub(crate) fn note(
        &mut self,
        store: &Store,
        path: &str,
        old_nodes: &[Node],
        new: Option<(Language, &SourceText, &[Node])>,
    ) -> Result<()> {
        let new_row = new.and_then(|(language, source, nodes)| row_of(language, source, nodes));
        if let Some(change) = self.changes.get_mut(path) {
            // A file changed twice in one sync keeps what it held before the
            // first change.
            change.new_row = new_row;
            return Ok(());
        }
        let old_row = read_row(store, path)?;
        if old_row.is_none() && new_row.is_none() {
            return Ok(());
        }
        // A removed file's types are seeds already: they went.
        let old_supertypes = match (&old_row, &new_row) {
            (Some(old_row), Some(_)) => edge_supertype_targets(store, old_row, old_nodes)?,
            _ => BTreeMap::new(),
        };
        if let Some(old_row) = &old_row {
            let declarations = edge_declarations(old_row, old_nodes);
            if !declarations.is_empty() {
                let ids: Vec<String> = declarations.keys().map(|id| (*id).to_string()).collect();
                for kind in [EdgeKind::Extends, EdgeKind::Implements] {
                    for edge in store.edges_by_targets_kind(&ids, kind)? {
                        if let Some(key) = declarations.get(edge.target.as_str()) {
                            self.old_incoming
                                .entry(edge.source)
                                .or_default()
                                .insert((edge.target, key.clone()));
                        }
                    }
                }
            }
        }
        self.changes.insert(
            path.to_string(),
            Change {
                old_row,
                new_row,
                old_supertypes,
            },
        );
        Ok(())
    }
}

/// Whether `node` is a declaration a row's entry records (a class, struct,
/// union or interface).
fn is_owner_kind(node: &Node) -> bool {
    matches!(
        node.kind,
        NodeKind::Class | NodeKind::Struct | NodeKind::Union | NodeKind::Interface
    )
}

/// Whether `node` is a declaration whose edges a call climbs: one a row's
/// entry records, or a Scala trait or object, an enum.
fn is_edge_owner(node: &Node) -> bool {
    is_owner_kind(node)
        || (!is_es_language(node.language)
            && matches!(
                node.kind,
                NodeKind::Trait | NodeKind::Enum | NodeKind::Module
            ))
}

/// The types `row` declares whose calls climb their edges
/// ([`climbs_edges`]), among `nodes`: each type's declarations by node id.
fn edge_declarations<'n>(row: &HeadsRow, nodes: &'n [Node]) -> HashMap<&'n str, TypeKey> {
    let types: BTreeSet<TypeKey> = row
        .entries
        .iter()
        .filter(|entry| climbs_edges(entry.language))
        .map(entry_key)
        .collect();
    if types.is_empty() {
        return HashMap::new();
    }
    nodes
        .iter()
        .filter(|node| climbs_edges(node.language) && is_edge_owner(node))
        .filter_map(|node| {
            let key = (node.language.as_str(), node.name.clone());
            types.contains(&key).then_some((node.id.as_str(), key))
        })
        .collect()
}

/// The nodes each type of `row` whose calls climb its edges reaches
/// through its declarations' `extends` and `implements` edges in the store,
/// the declarations being among `nodes`.
fn edge_supertype_targets(
    store: &Store,
    row: &HeadsRow,
    nodes: &[Node],
) -> Result<BTreeMap<TypeKey, BTreeSet<String>>> {
    let declarations = edge_declarations(row, nodes);
    let mut out: BTreeMap<TypeKey, BTreeSet<String>> = BTreeMap::new();
    if declarations.is_empty() {
        return Ok(out);
    }
    let ids: Vec<String> = declarations.keys().map(|id| (*id).to_string()).collect();
    for kind in [EdgeKind::Extends, EdgeKind::Implements] {
        for edge in store.edges_by_sources_kind(&ids, kind)? {
            if let Some(key) = declarations.get(edge.source.as_str()) {
                out.entry(key.clone()).or_default().insert(edge.target);
            }
        }
    }
    Ok(out)
}

/// What a sync's class-head lane calls for.
#[derive(Debug, Default)]
pub(crate) struct ClassHeadRefresh {
    /// Unchanged files to re-resolve whole (a rebuild).
    pub(crate) files: BTreeSet<String>,
    /// The names of the methods a walk through a seed can reach, before or
    /// after: the edges to methods of these names re-resolve at their sites.
    pub(crate) names: BTreeSet<String>,
    /// Unresolved references written through a receiver whose walk reads a
    /// seed's head, to retry at their sites.
    pub(crate) sites: Vec<FileReferenceSite>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<HeadsRow>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
    /// The seeds so far: the changed files' and the moved dependents'.
    seeded: BTreeSet<TypeKey>,
    /// The dependents whose supertype edges were compared
    /// ([`Self::compare_dependents`]).
    compared: BTreeSet<String>,
}

/// What a moved dependent's types call for: the names whose edges
/// re-resolve at their sites, and the references to retry at theirs.
#[derive(Debug, Default)]
pub(crate) struct ClassHeadSpread {
    pub(crate) names: BTreeSet<String>,
    pub(crate) sites: Vec<FileReferenceSite>,
    /// The Python receivers whose walk reads a moved head: the calls through
    /// their module-level instances re-resolve too.
    pub(crate) python_receivers: BTreeSet<String>,
}

impl ClassHeadRefresh {
    /// Compare the TS/JS supertype edges of the files of `dependents` not
    /// compared yet ([`moved_dependent_supertypes`]), and spread what the
    /// moved types call for. `None` when every one was compared already, or
    /// the rows were rebuilt (every file a walk reads re-resolves whole
    /// then). A sync calls it after every lane that sends a file whole,
    /// again for the files its spread sent whole, until it returns `None`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compare_dependents(
        &mut self,
        store: &Store,
        changes: &ClassHeadChanges,
        dependents: &BTreeSet<String>,
        reindexed: &std::collections::HashSet<String>,
        removed: &BTreeSet<String>,
        resolver: &ReferenceResolver,
        refs_of: &dyn Fn(&str) -> Result<Option<Vec<UnresolvedRef>>>,
    ) -> Result<Option<ClassHeadSpread>> {
        if self.rebuilt {
            return Ok(None);
        }
        let fresh: BTreeSet<String> = dependents.difference(&self.compared).cloned().collect();
        if fresh.is_empty() {
            return Ok(None);
        }
        self.compared.extend(fresh.iter().cloned());
        let moved =
            moved_dependent_supertypes(store, changes, &fresh, &self.seeded, resolver, refs_of)?;
        if moved.is_empty() {
            return Ok(Some(ClassHeadSpread::default()));
        }
        let seeds: BTreeSet<TypeKey> = moved.keys().cloned().collect();
        self.seeded.extend(seeds.iter().cloned());
        let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
        let stored = rows_outside(store, changes)?;
        Ok(Some(spread(
            store, &stored, changes, &seeds, &moved, &unchanged,
        )?))
    }

    /// Whether every file of `dependents` had its supertype edges compared,
    /// or none needed it (the rows were rebuilt).
    pub(crate) fn compared_every(&self, dependents: &BTreeSet<String>) -> bool {
        self.rebuilt || dependents.is_subset(&self.compared)
    }

    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = row_key(path);
            match row {
                Some(row) if !row.entries.is_empty() => {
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

/// A type as a walk reads it: its language (by name) and its name.
type TypeKey = (&'static str, String);

/// What `row` holds per type: the heads of each of its declarations, sorted.
fn heads_by_type(row: Option<&HeadsRow>) -> BTreeMap<TypeKey, Vec<&[String]>> {
    let mut out: BTreeMap<TypeKey, Vec<&[String]>> = BTreeMap::new();
    for entry in row.into_iter().flat_map(|row| &row.entries) {
        out.entry(entry_key(entry))
            .or_default()
            .push(entry.heads.as_slice());
    }
    for heads in out.values_mut() {
        heads.sort();
    }
    out
}

/// The types whose declarations a changed file's rows move: one that came,
/// went, or whose head names other supertypes.
fn seeds(changes: &ClassHeadChanges) -> BTreeSet<TypeKey> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let old = heads_by_type(change.old_row.as_ref());
        let new = heads_by_type(change.new_row.as_ref());
        for key in old.keys().chain(new.keys()) {
            if old.get(key) != new.get(key) {
                seeds.insert(key.clone());
            }
        }
    }
    seeds
}

/// Each type's supertypes, or each type's subtypes.
type Links = HashMap<TypeKey, BTreeSet<TypeKey>>;

/// The supertypes a walk reads for each type the `rows` declare, the name's
/// own supertypes included ([`name_supertypes`]) (`up`), and the types
/// naming each as one (`down`).
fn links<'r>(rows: impl IntoIterator<Item = &'r HeadsRow>) -> (Links, Links) {
    let mut written: BTreeMap<TypeKey, (Language, BTreeSet<String>)> = BTreeMap::new();
    for row in rows {
        for entry in &row.entries {
            written
                .entry(entry_key(entry))
                .or_insert_with(|| (entry.language, BTreeSet::new()))
                .1
                .extend(entry.heads.iter().cloned());
        }
    }
    let mut up: Links = HashMap::new();
    let mut down: Links = HashMap::new();
    for ((language, name), (typed, heads)) in &written {
        let extra = name_supertypes(*typed, name, !heads.is_empty());
        for head in heads.iter().chain(&extra) {
            let from = (*language, name.clone());
            let to = (*language, head.clone());
            up.entry(from.clone()).or_default().insert(to.clone());
            down.entry(to).or_default().insert(from);
        }
    }
    (up, down)
}

/// The types `links` reaches from `start` in one to `levels` steps (`start`
/// itself only when a cycle leads back to it).
fn reached(links: &Links, start: &TypeKey, levels: usize) -> BTreeSet<TypeKey> {
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::from([start.clone()]);
    let mut queue: VecDeque<(TypeKey, usize)> = VecDeque::from([(start.clone(), 0)]);
    while let Some((key, depth)) = queue.pop_front() {
        if depth == levels {
            continue;
        }
        for next in links.get(&key).into_iter().flatten() {
            out.insert(next.clone());
            if seen.insert(next.clone()) {
                queue.push_back((next.clone(), depth + 1));
            }
        }
    }
    out
}

/// The simple name of the type a member belongs to: the last `::` / `.`
/// segment before the member's own (`THorseCore` of `THorseCore::Get`).
fn member_owner_name(qualified_name: &str) -> &str {
    let Some(cut) = qualified_name.rfind("::").filter(|&cut| cut > 0) else {
        return "";
    };
    qualified_name[..cut]
        .rsplit("::")
        .next()
        .and_then(|segment| segment.rsplit('.').next())
        .unwrap_or_default()
}

/// The types of the changed files whose calls climb their edges
/// ([`climbs_edges`]), whose heads read as before but whose
/// `extends` or `implements` references now lead elsewhere, `resolver`
/// asked over the store the sync has written (an import that names another
/// module now, or one removed), each with the types its edges led to before
/// and lead to now: a typed call climbs the edges, not the names (upstream
/// #2726). A type whose heads changed is a seed already.
fn moved_supertypes(
    store: &Store,
    changes: &ClassHeadChanges,
    seeds: &BTreeSet<TypeKey>,
    resolver: &ReferenceResolver,
) -> Result<BTreeMap<TypeKey, BTreeSet<TypeKey>>> {
    let mut moved: BTreeMap<TypeKey, BTreeSet<TypeKey>> = BTreeMap::new();
    let mut context = None;
    for (path, change) in &changes.changes {
        let (Some(old_row), Some(new_row)) = (&change.old_row, &change.new_row) else {
            continue;
        };
        let old = heads_by_type(Some(old_row));
        let new = heads_by_type(Some(new_row));
        let kept: BTreeSet<TypeKey> = new_row
            .entries
            .iter()
            .filter(|entry| climbs_edges(entry.language))
            .map(entry_key)
            .filter(|key| !seeds.contains(key) && old.get(key) == new.get(key))
            .collect();
        if kept.is_empty() {
            continue;
        }
        let nodes = store.nodes_by_file_path(path)?;
        let declarations = edge_declarations(new_row, &nodes);
        let mut now: BTreeMap<TypeKey, BTreeSet<String>> = BTreeMap::new();
        if !declarations.is_empty() {
            let context = context.get_or_insert_with(|| resolver.store_context(store));
            for reference in store.unresolved_refs_by_files(std::slice::from_ref(path))? {
                if !matches!(
                    reference.reference_kind,
                    EdgeKind::Extends | EdgeKind::Implements
                ) {
                    continue;
                }
                if let Some(key) = declarations.get(reference.from_node_id.as_str()) {
                    now.entry(key.clone())
                        .or_default()
                        .extend(resolver.targets_of(&reference, &*context));
                }
            }
        }
        for key in kept {
            let before = change.old_supertypes.get(&key);
            let after = now.get(&key);
            if (before.is_none_or(BTreeSet::is_empty) && after.is_none_or(BTreeSet::is_empty))
                || before == after
            {
                continue;
            }
            let mut led_to = BTreeSet::new();
            for id in before.into_iter().chain(after).flatten() {
                if let Some(node) = store.node_by_id(id)? {
                    led_to.insert((node.language.as_str(), node.name));
                }
            }
            moved.insert(key, led_to);
        }
    }
    Ok(moved)
}

/// The types of `dependents` whose calls climb their edges
/// ([`climbs_edges`]; unchanged files the sync re-resolves
/// whole, among them every importer of a barrel whose re-exports moved, or
/// of a file that now answers its import) whose `extends` or `implements`
/// references, `resolver` asked over the
/// store the sync has written, lead to other nodes than their edges did,
/// each with the types its edges led to and lead to: a middle type whose
/// import names a barrel that now forwards another module's `Shape` moves
/// a typed call that climbs it (upstream #2726), though no head changed.
/// `refs_of` gives a dependent's references, `None` for one gone or
/// unreadable. A type already a seed is left to its seed.
fn moved_dependent_supertypes(
    store: &Store,
    changes: &ClassHeadChanges,
    dependents: &BTreeSet<String>,
    seeds: &BTreeSet<TypeKey>,
    resolver: &ReferenceResolver,
    refs_of: &dyn Fn(&str) -> Result<Option<Vec<UnresolvedRef>>>,
) -> Result<BTreeMap<TypeKey, BTreeSet<TypeKey>>> {
    let mut moved: BTreeMap<TypeKey, BTreeSet<TypeKey>> = BTreeMap::new();
    let mut context = None;
    for path in dependents {
        if changes.changes.contains_key(path) {
            continue;
        }
        let Some(row) = read_row(store, path)? else {
            continue;
        };
        if !row.entries.iter().any(|entry| climbs_edges(entry.language)) {
            continue;
        }
        let nodes = store.nodes_by_file_path(path)?;
        let declarations = edge_declarations(&row, &nodes);
        if declarations.is_empty() {
            continue;
        }
        // Before: the edges the declarations hold, and those into a changed
        // file's declarations, gone with its old nodes.
        let mut before: BTreeMap<TypeKey, BTreeMap<String, Option<TypeKey>>> = BTreeMap::new();
        let ids: Vec<String> = declarations.keys().map(|id| (*id).to_string()).collect();
        for kind in [EdgeKind::Extends, EdgeKind::Implements] {
            for edge in store.edges_by_sources_kind(&ids, kind)? {
                if let Some(key) = declarations.get(edge.source.as_str()) {
                    before
                        .entry(key.clone())
                        .or_default()
                        .insert(edge.target, None);
                }
            }
        }
        for (id, key) in &declarations {
            for (target, typed) in changes.old_incoming.get(*id).into_iter().flatten() {
                before
                    .entry(key.clone())
                    .or_default()
                    .insert(target.clone(), Some(typed.clone()));
            }
        }
        let Some(refs) = refs_of(path)? else {
            continue;
        };
        let mut after: BTreeMap<TypeKey, BTreeSet<String>> = BTreeMap::new();
        for reference in &refs {
            if !matches!(
                reference.reference_kind,
                EdgeKind::Extends | EdgeKind::Implements
            ) {
                continue;
            }
            if let Some(key) = declarations.get(reference.from_node_id.as_str()) {
                let context = context.get_or_insert_with(|| resolver.store_context(store));
                after
                    .entry(key.clone())
                    .or_default()
                    .extend(resolver.targets_of(reference, &*context));
            }
        }
        let keys: BTreeSet<&TypeKey> = before.keys().chain(after.keys()).collect();
        for key in keys {
            if seeds.contains(key) {
                continue;
            }
            let led = before.get(key);
            let leads = after.get(key);
            let led_ids: BTreeSet<&String> = led.into_iter().flat_map(BTreeMap::keys).collect();
            let lead_ids: BTreeSet<&String> = leads.into_iter().flatten().collect();
            if led_ids == lead_ids {
                continue;
            }
            let led_to = moved.entry(key.clone()).or_default();
            for (id, typed) in led.into_iter().flatten() {
                match typed {
                    Some(typed) => {
                        led_to.insert(typed.clone());
                    }
                    None => {
                        if let Some(node) = store.node_by_id(id)? {
                            led_to.insert((node.language.as_str(), node.name));
                        }
                    }
                }
            }
            for id in leads.into_iter().flatten() {
                if let Some(node) = store.node_by_id(id)? {
                    led_to.insert((node.language.as_str(), node.name));
                }
            }
        }
    }
    Ok(moved)
}

/// The most sites of parked calls a file is retried at before it is
/// re-resolved whole: matching sites to a file's references is read site by
/// site, so a file with thousands of them goes whole instead, which reads
/// each reference once.
const PARKED_SITES_PER_FILE: usize = 1024;

/// The retries of `parked` calls, by file: at their sites, or the whole
/// file (`site: None`) past [`PARKED_SITES_PER_FILE`].
fn parked_sites(parked: BTreeMap<String, Vec<ReferenceSite>>) -> Vec<FileReferenceSite> {
    let mut out = Vec::new();
    for (file_path, sites) in parked {
        if sites.len() > PARKED_SITES_PER_FILE {
            out.push(FileReferenceSite {
                file_path,
                site: None,
            });
            continue;
        }
        out.extend(sites.into_iter().map(|site| FileReferenceSite {
            file_path: file_path.clone(),
            site: Some(site),
        }));
    }
    out
}

/// Whether a node of `kind` named like a call can be what a walk from the
/// call's class answers with ([`codegraph_resolve::enclosing_members`]
/// takes any member a type declares under the name, its callables first).
fn is_walked_member(kind: NodeKind) -> bool {
    !matches!(
        kind,
        NodeKind::File
            | NodeKind::Import
            | NodeKind::Export
            | NodeKind::Route
            | NodeKind::Parameter
    )
}

/// Whether a file whose receivers hold `scoped` of its `nodes` and make
/// `sites` reference sites is re-resolved whole rather than at the sites:
/// past [`PARKED_SITES_PER_FILE`] sites, matched to its references site by
/// site, or when the receivers are more than half of the file, which then
/// costs little more whole.
fn goes_whole(sites: usize, scoped: usize, nodes: i64) -> bool {
    sites > PARKED_SITES_PER_FILE || 2 * i64::try_from(scoped).unwrap_or(i64::MAX) > nodes
}

/// The references made in the declarations of the `walked` receivers (a
/// language and a type name) and in what they nest, in the files
/// `unchanged` holds, resolved or not: at their sites, or a file whole when
/// its sites are more than [`PARKED_SITES_PER_FILE`] or the receivers' nodes
/// more than half of its own (re-resolving it whole costs little more).
fn receiver_scope_sites(
    store: &Store,
    walked: &BTreeSet<(&str, &str)>,
    unchanged: &dyn Fn(&str) -> bool,
) -> Result<Vec<FileReferenceSite>> {
    let mut scoped: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for &(language, name) in walked {
        for declaration in store.nodes_by_name(name)? {
            if declaration.language.as_str() != language || !is_edge_owner(&declaration) {
                continue;
            }
            for inner in
                store.nodes_with_qualified_prefix(&format!("{}::", declaration.qualified_name))?
            {
                if unchanged(&inner.file_path)
                    && codegraph_resolve::enclosing_members::walks_language(inner.language)
                {
                    scoped.entry(inner.file_path).or_default().insert(inner.id);
                }
            }
            if unchanged(&declaration.file_path) {
                scoped
                    .entry(declaration.file_path)
                    .or_default()
                    .insert(declaration.id);
            }
        }
    }
    let mut out = Vec::new();
    for (file_path, ids) in scoped {
        let nodes = ids.len();
        let ids: Vec<String> = ids.into_iter().collect();
        let sites = store.reference_sites_from_nodes(&ids)?;
        if sites.is_empty() {
            continue;
        }
        if goes_whole(
            sites.len(),
            nodes,
            store.node_count_by_file_path(&file_path)?,
        ) {
            out.push(FileReferenceSite {
                file_path,
                site: None,
            });
        } else {
            out.extend(sites);
        }
    }
    Ok(out)
}

/// Read what this lane calls for, after every changed file is re-extracted
/// (the store holds the new nodes; the rows are still the old ones). With
/// `bootstrap`, every row is rebuilt from disk instead and every file a walk
/// reads re-resolves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn class_head_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &ClassHeadChanges,
    reindexed: &std::collections::HashSet<String>,
    removed: &BTreeSet<String>,
    bootstrap: bool,
    stored_refs: bool,
    python_imports: &BTreeSet<String>,
    resolver: &ReferenceResolver,
) -> Result<ClassHeadRefresh> {
    let mut refresh = ClassHeadRefresh::default();
    let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if !may_declare(file.language) {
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
    for (path, change) in &changes.changes {
        refresh.rows.insert(path.clone(), change.new_row.clone());
    }
    // The Python classes the changed files declare, before or after, and the
    // classes below them and below the names the changed import statements
    // bind or re-export: a call through an instance of one reads its body,
    // and its supertypes' bodies, each supertype as the file of the class
    // naming it binds it.
    let declared: BTreeSet<String> = changes
        .changes
        .values()
        .flat_map(|change| change.old_row.iter().chain(&change.new_row))
        .flat_map(|row| &row.entries)
        .filter(|entry| entry.language == Language::Python)
        .map(|entry| entry.name.clone())
        .collect();
    let mut instance_classes: BTreeSet<String> = declared.clone();
    // A name such a statement binds or re-exports may now be another class
    // for a module that builds its instance through it (`from pkg import
    // Service`, `_svc = Service()`).
    instance_classes.extend(python_imports.iter().cloned());
    let roots: BTreeSet<String> = declared.union(python_imports).cloned().collect();
    let mut seeds = seeds(changes);
    let moved = moved_supertypes(store, changes, &seeds, resolver)?;
    seeds.extend(moved.keys().cloned());
    refresh.seeded.clone_from(&seeds);
    // The stored rows of the files the sync did not change, read once for
    // both walks below.
    let stored = if roots.is_empty() && seeds.is_empty() {
        Vec::new()
    } else {
        rows_outside(store, changes)?
    };
    let mut aliases: Option<PythonImportAliases> = None;
    if !roots.is_empty() {
        let read = store.python_import_alias_map()?;
        instance_classes.extend(python_subclasses(&stored, changes, &roots, &read));
        aliases = Some(read);
    }
    if !seeds.is_empty() {
        let ClassHeadSpread {
            names,
            sites,
            python_receivers,
        } = spread(store, &stored, changes, &seeds, &moved, &unchanged)?;
        refresh.names = names;
        refresh.sites = sites;
        instance_classes.extend(python_receivers);
    }
    if !instance_classes.is_empty() {
        let aliases = match aliases {
            Some(aliases) => aliases,
            None => store.python_import_alias_map()?,
        };
        refresh.sites.extend(python_instance_call_sites(
            store,
            &aliases.closure(&instance_classes),
            &unchanged,
            stored_refs,
        )?);
    }
    Ok(refresh)
}

/// The Python classes below one of `roots` in the rows, before or after the
/// change, at most [`WALK_LEVELS`] levels down, each level read through the
/// names imports bind its classes to (`from base import Base as B`, `class
/// Child(B)`; `aliases`): a call through an instance of one reads the body
/// of each supertype that many levels up (a method, an attribute or property
/// of the name), which a change may move with no head changed, and binds
/// each supertype as its class's file imports it, which a changed import
/// statement may move (`roots` holds the names such statements bind or
/// re-export). By name, a superset.
fn python_subclasses(
    stored: &[(String, HeadsRow)],
    changes: &ClassHeadChanges,
    roots: &BTreeSet<String>,
    aliases: &PythonImportAliases,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if roots.is_empty() {
        return out;
    }
    for after in [false, true] {
        let mut below: HashMap<&str, Vec<&str>> = HashMap::new();
        let rows = stored
            .iter()
            .map(|(_, row)| row)
            .chain(changes.changes.values().filter_map(|change| {
                if after {
                    change.new_row.as_ref()
                } else {
                    change.old_row.as_ref()
                }
            }));
        for entry in rows.flat_map(|row| &row.entries) {
            if entry.language != Language::Python {
                continue;
            }
            for head in &entry.heads {
                below
                    .entry(head.as_str())
                    .or_default()
                    .push(entry.name.as_str());
            }
        }
        let mut seen: BTreeSet<String> = aliases.closure(roots);
        let mut level = seen.clone();
        for _ in 0..WALK_LEVELS {
            let mut next = BTreeSet::new();
            for name in &level {
                for class in below.get(name.as_str()).into_iter().flatten() {
                    out.insert((*class).to_string());
                    next.insert((*class).to_string());
                }
            }
            level = aliases
                .closure(&next)
                .into_iter()
                .filter(|name| seen.insert(name.clone()))
                .collect();
            if level.is_empty() {
                break;
            }
        }
    }
    out
}

/// The stored rows of the files a sync did not change, by path.
fn rows_outside(store: &Store, changes: &ClassHeadChanges) -> Result<Vec<(String, HeadsRow)>> {
    Ok(store
        .project_metadata_with_prefix(ROW_KEY_PREFIX)?
        .into_iter()
        .filter_map(|(key, value)| {
            let path = key.strip_prefix(ROW_KEY_PREFIX)?;
            if changes.changes.contains_key(path) {
                return None;
            }
            Some((path.to_string(), HeadsRow::decode(&value)?))
        })
        .collect())
}

/// The calls through a Python module-level instance of one of `classes`
/// (`_svc.delete(obj)` after `_svc = SceneService()`, upstream #2608) in
/// each instance's own module, for the modules `unchanged` holds: what a
/// sync re-resolves at their sites when such a class's head or body may
/// read otherwise. The instances are the variables whose stored value calls
/// one of `classes` first ([`Store::python_variables_constructing`]);
/// `classes` holds the names imports bind the classes to as well.
fn python_instance_call_sites(
    store: &Store,
    classes: &BTreeSet<String>,
    unchanged: &dyn Fn(&str) -> bool,
    stored_refs: bool,
) -> Result<Vec<FileReferenceSite>> {
    let mut out = Vec::new();
    for (file, globals) in store.python_variables_constructing(classes)? {
        if unchanged(&file) {
            out.extend(python_global_call_sites(
                store,
                &file,
                &globals,
                stored_refs,
            )?);
        }
    }
    Ok(out)
}

/// The Python calls of `file` written through one of its module globals
/// `globals` (`_svc.delete`), resolved or not, each at its site, however many
/// there are; `file` whole while its stored references do not stand in for
/// its extraction (`stored_refs` false).
pub(crate) fn python_global_call_sites(
    store: &Store,
    file: &str,
    globals: &BTreeSet<String>,
    stored_refs: bool,
) -> Result<Vec<FileReferenceSite>> {
    if globals.is_empty() {
        return Ok(Vec::new());
    }
    if !stored_refs {
        return Ok(vec![FileReferenceSite {
            file_path: file.to_string(),
            site: None,
        }]);
    }
    Ok(store
        .python_call_sites_through(file, globals)?
        .into_iter()
        .map(|site| FileReferenceSite {
            file_path: file.to_string(),
            site: Some(site),
        })
        .collect())
}

/// What the `seeds` call for (`moved`: the types a moved type's edges led
/// to and lead to): the names of the methods a walk through one can reach,
/// and the references written through a receiver below one, or parked under
/// a TS/JS target's method name, to retry at their sites in the files
/// `unchanged` holds.
fn spread(
    store: &Store,
    stored: &[(String, HeadsRow)],
    changes: &ClassHeadChanges,
    seeds: &BTreeSet<TypeKey>,
    moved: &BTreeMap<TypeKey, BTreeSet<TypeKey>>,
    unchanged: &dyn Fn(&str) -> bool,
) -> Result<ClassHeadSpread> {
    let mut refresh = ClassHeadSpread::default();
    let before_rows = || {
        stored.iter().map(|(_, row)| row).chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.old_row.as_ref()),
        )
    };
    let after_rows = || {
        stored.iter().map(|(_, row)| row).chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.new_row.as_ref()),
        )
    };
    let (up_before, down_before) = links(before_rows());
    let (up_after, down_after) = links(after_rows());
    let mut receivers: BTreeSet<TypeKey> = BTreeSet::new();
    let mut targets: BTreeSet<TypeKey> = BTreeSet::new();
    for seed in seeds {
        receivers.insert(seed.clone());
        for down in [&down_before, &down_after] {
            receivers.extend(reached(down, seed, WALK_LEVELS - 1));
        }
        for up in [&up_before, &up_after] {
            targets.extend(reached(up, seed, WALK_LEVELS));
        }
    }
    // A moved type's supertypes are the types its edges led to and lead to,
    // whatever its heads write (an `implements` no row holds), and theirs.
    for led_to in moved.values() {
        for target in led_to {
            targets.insert(target.clone());
            for up in [&up_before, &up_after] {
                targets.extend(reached(up, target, WALK_LEVELS - 1));
            }
        }
    }
    // The methods of the targets, in the files declaring one now (the store
    // holds a changed file's new nodes; a removed declaration's methods took
    // their edges with them, and those re-resolve with the file's dependents).
    let declaring: BTreeSet<&str> =
        stored
            .iter()
            .map(|(path, row)| (path.as_str(), row))
            .chain(changes.changes.iter().filter_map(|(path, change)| {
                change.new_row.as_ref().map(|row| (path.as_str(), row))
            }))
            .filter(|(_, row)| {
                row.entries
                    .iter()
                    .any(|entry| targets.contains(&entry_key(entry)))
            })
            .map(|(path, _)| path)
            .collect();
    // The TS/JS ones among them, which a typed call reaches through its
    // type's own supertypes as well. A call on the caller's own class or
    // what it inherits (upstream `25776014`) climbs to every member a
    // target declares under the name, a property, a field or a nested class
    // as well as a method ([`codegraph_resolve::enclosing_members`]): in the
    // languages it walks, each member's name counts for the calls.
    let mut es_names: BTreeSet<String> = BTreeSet::new();
    let mut walk_names: BTreeSet<String> = BTreeSet::new();
    for path in declaring {
        for node in store.nodes_by_file_path(path)? {
            if !targets.contains(&(
                node.language.as_str(),
                member_owner_name(&node.qualified_name).to_string(),
            )) {
                continue;
            }
            let walked = codegraph_resolve::enclosing_members::walks_language(node.language);
            if walked && is_walked_member(node.kind) {
                walk_names.insert(node.name.clone());
            }
            if node.kind == NodeKind::Method {
                if is_es_language(node.language) {
                    es_names.insert(node.name.clone());
                }
                refresh.names.insert(node.name);
            }
        }
    }
    // The calls a member of such a name that is not a method may answer, or
    // answered, re-resolve at their sites: only its calls, as a type named so
    // is referred to by other references the walk never reads.
    let call_names: Vec<String> = walk_names
        .iter()
        .filter(|name| !refresh.names.contains(*name))
        .cloned()
        .collect();
    let mut calls: BTreeMap<String, Vec<ReferenceSite>> = BTreeMap::new();
    for call in store.reference_sites_of_call_edges_to_named_targets(&call_names)? {
        if !unchanged(&call.file_path) {
            continue;
        }
        match call.site {
            Some(site) => calls.entry(call.file_path).or_default().push(site),
            None => refresh.sites.push(call),
        }
    }
    refresh.sites.extend(parked_sites(calls));
    // A TS/JS call on a value whose type is declared below a seed (`s.area()`
    // on an interface over one that now extends `Shape`) reaches a target's
    // method through that declaration's own supertypes (upstream #2726).
    // Parked under the method's name, whatever its receiver, it is retried at
    // its site, however many calls share the name.
    let es_names: Vec<String> = es_names.into_iter().collect();
    for call in store.unresolved_calls_by_tails(&es_names, None)? {
        if call.reference_name.contains('.') && unchanged(&call.site.file_path) {
            refresh.sites.push(call.site);
        }
    }
    // One the ranking declined, past its 500-candidate ceiling, waits under
    // its bare name: those named like a target's member are retried at their
    // sites, whatever class they are made in (a head may name its base by an
    // import alias, which no row links to the seed), however many share the
    // name.
    if !walk_names.is_empty() {
        let names: Vec<String> = walk_names.into_iter().collect();
        let mut parked: BTreeMap<String, Vec<ReferenceSite>> = BTreeMap::new();
        for reference in store.unresolved_refs_by_names(&names)? {
            if reference.reference_kind == EdgeKind::Calls
                && unchanged(&reference.file_path)
                && codegraph_resolve::enclosing_members::walks_language(reference.language)
            {
                parked
                    .entry(reference.file_path)
                    .or_default()
                    .push(ReferenceSite {
                        from_node_id: reference.from_node_id,
                        line: reference.line,
                        col: reference.col,
                    });
            }
        }
        refresh.sites.extend(parked_sites(parked));
    }
    // What a seed's coming, going or moving changes for that walk is not
    // bound to the targets' names: it may stop at a supertype that declares
    // nothing (a bare Java or Scala call goes on to its outer class only
    // past a type with a resolved supertype), cross its budget, or leave a
    // Python class's bases with no consistent order. So every reference made
    // in a receiver of a language it walks, or in a type nested in one,
    // resolved or not, is retried at its site.
    let walked: BTreeSet<(&str, &str)> = receivers
        .iter()
        .filter(|(language, _)| {
            codegraph_resolve::enclosing_members::WALK_LANGUAGES
                .iter()
                .any(|walks| walks.as_str() == *language)
        })
        .map(|(language, name)| (*language, name.as_str()))
        .collect();
    if !walked.is_empty() {
        refresh
            .sites
            .extend(receiver_scope_sites(store, &walked, unchanged)?);
    }
    refresh.python_receivers = receivers
        .iter()
        .filter(|(language, _)| *language == Language::Python.as_str())
        .map(|(_, name)| name.clone())
        .collect();
    // A call written through a receiver waits for its method's name, which
    // the shared tail lookup caps at 500 per tail; the ones whose walk reads
    // a seed's head are retried at their sites, however many there are.
    let by_name: BTreeMap<&str, BTreeSet<&str>> =
        receivers
            .iter()
            .fold(BTreeMap::new(), |mut out, (language, name)| {
                out.entry(name.as_str()).or_default().insert(*language);
                out
            });
    let names: Vec<String> = by_name.keys().map(|name| (*name).to_string()).collect();
    for reference in store.unresolved_refs_by_receivers(&names)? {
        let receiver = reference
            .reference_name
            .split_once("::")
            .map(|(head, _)| head)
            .filter(|head| !head.contains('.'))
            .or_else(|| {
                reference
                    .reference_name
                    .split_once('.')
                    .map(|(head, _)| head)
            })
            .unwrap_or_default();
        if unchanged(&reference.file_path)
            && by_name
                .get(receiver)
                .is_some_and(|languages| languages.contains(reference.language.as_str()))
        {
            refresh.sites.push(FileReferenceSite {
                file_path: reference.file_path,
                site: Some(ReferenceSite {
                    from_node_id: reference.from_node_id,
                    line: reference.line,
                    col: reference.col,
                }),
            });
        }
    }
    Ok(refresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(language: Language, name: &str, heads: &[&str]) -> HeadEntry {
        HeadEntry {
            language,
            name: name.to_string(),
            heads: heads.iter().map(|head| (*head).to_string()).collect(),
        }
    }

    fn key(name: &str) -> TypeKey {
        (Language::Python.as_str(), name.to_string())
    }

    #[test]
    fn a_walk_reaches_five_levels_up_and_four_levels_down() {
        let row = HeadsRow {
            entries: (0..8)
                .map(|level| {
                    entry(
                        Language::Python,
                        &format!("T{level}"),
                        &[&format!("T{}", level + 1)],
                    )
                })
                .collect(),
        };
        let (up, down) = links([&row]);
        let up_from_t0: Vec<String> = reached(&up, &key("T0"), WALK_LEVELS)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(up_from_t0, ["T1", "T2", "T3", "T4", "T5"]);
        let down_from_t5: Vec<String> = reached(&down, &key("T5"), WALK_LEVELS - 1)
            .into_iter()
            .map(|(_, name)| name)
            .collect();
        assert_eq!(down_from_t5, ["T1", "T2", "T3", "T4"]);
    }

    #[test]
    fn a_seed_is_a_type_whose_declarations_came_went_or_changed_heads() {
        let mut changes = ClassHeadChanges::default();
        changes.changes.insert(
            "a.py".to_string(),
            Change {
                old_row: Some(HeadsRow {
                    entries: vec![
                        entry(Language::Python, "Kept", &["Base"]),
                        entry(Language::Python, "Moved", &["Base"]),
                        entry(Language::Python, "Gone", &[]),
                    ],
                }),
                new_row: Some(HeadsRow {
                    entries: vec![
                        entry(Language::Python, "Kept", &["Base"]),
                        entry(Language::Python, "Moved", &["Other"]),
                        entry(Language::Python, "New", &[]),
                    ],
                }),
                old_supertypes: BTreeMap::new(),
            },
        );
        let names: Vec<String> = seeds(&changes).into_iter().map(|(_, name)| name).collect();
        assert_eq!(names, ["Gone", "Moved", "New"]);
    }

    #[test]
    fn a_receivers_file_goes_whole_past_its_sites_limit_or_half_its_nodes() {
        // A few sites of a class that is a small part of its file.
        assert!(!goes_whole(10, 4, 100));
        // Half of the file's nodes is still sites; more goes whole.
        assert!(!goes_whole(10, 50, 100));
        assert!(goes_whole(10, 51, 100));
        // The sites limit, whatever the share.
        assert!(!goes_whole(PARKED_SITES_PER_FILE, 4, 100_000));
        assert!(goes_whole(PARKED_SITES_PER_FILE + 1, 4, 100_000));
    }

    #[test]
    fn parked_calls_past_the_limit_send_their_file_whole() {
        let site = |line: i64| ReferenceSite {
            from_node_id: "method:a".to_string(),
            line,
            col: 4,
        };
        let mut parked = BTreeMap::new();
        parked.insert(
            "few.py".to_string(),
            (0..PARKED_SITES_PER_FILE as i64)
                .map(site)
                .collect::<Vec<_>>(),
        );
        parked.insert(
            "many.py".to_string(),
            (0..=PARKED_SITES_PER_FILE as i64)
                .map(site)
                .collect::<Vec<_>>(),
        );
        let out = parked_sites(parked);
        assert_eq!(out.len(), PARKED_SITES_PER_FILE + 1);
        assert!(
            out[..PARKED_SITES_PER_FILE]
                .iter()
                .all(|retry| retry.file_path == "few.py" && retry.site.is_some())
        );
        assert_eq!(out[PARKED_SITES_PER_FILE].file_path, "many.py");
        assert!(out[PARKED_SITES_PER_FILE].site.is_none());
    }

    #[test]
    fn a_receiver_and_its_method_split_at_the_first_separator() {
        assert_eq!(member_owner_name("app::Base::create"), "Base");
        assert_eq!(member_owner_name("pkg.base.Base::create"), "Base");
        assert_eq!(member_owner_name("create"), "");
    }
}
