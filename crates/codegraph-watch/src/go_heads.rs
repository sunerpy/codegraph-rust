//! What a Go call reads of other files' type declarations (W4-GO-01,
//! [`codegraph_resolve::go_packages`]), so that a sync re-resolves an
//! unchanged file as a fresh index would.
//!
//! A receiver typed by its declaration reaches the methods its declaring
//! package has, then those of the types its declaration embeds or, for an
//! alias, of the type it names (W4-GO-02), read from that declaration's text;
//! a field chain `s.db.CreateItem()` reaches the method on the type the
//! field's declaration names (upstream #2361, #1276); a call through a
//! package-level variable or constant reaches the method of the type its
//! spec, in any file of the package, is declared with (upstream #2667). The
//! text is gone once a file changes on disk, so every full index and
//! migration writes a row per Go file with an entry per type declaration and
//! per package-level value ([`HeadRow`]: what it embeds, every name it
//! mentions, a digest of its text, the imports its qualifiers are bound
//! to). A sync compares a changed file's row with its new text: a type
//! whose entries changed, and every name its old or new declaration
//! mentions, seed the embedding closures above them, before the change and
//! after it. Every method of a type of those closures is touched for the
//! name lane, and the unchanged Go files holding an unresolved call written
//! with a receiver ending in one re-resolve whole, however many there are.
//! A package-level value whose entries changed is read only by the calls
//! written through it in its own package, which are retried at their sites
//! ([`moved_values`]).
//!
//! A method a type comes to declare or no longer declares settles calls parked
//! on its name (upstream #2489, #2706): the name lane retries a parked call
//! of the method's name only while at most 500 share it, so the lane reads
//! every one of them and retries at its site each call whose receiver
//! resolution may read as a type that reaches the method, or as a local named
//! like a standard-library package, which calls the project's one method of
//! the name ([`waiting_sites`]). Such a local whose value a function hands
//! out calls none of the project's methods when the function is declared to
//! return first a type from outside the project or a predeclared one: a
//! function whose first result moved (a bare one read through its file's
//! dot imports too), and may name no project type before or after, or whose
//! result is an alias another file's change moved, in its own package or
//! one its file dot-imports ([`moved_aliases`]), re-resolves whole each
//! unchanged file that binds such a local from it ([`source_dependents`]).
//!
//! The rows are written last, with the other rows. An index without the
//! marker at [`VERSION`] re-resolves every Go file once and rebuilds the
//! rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node, NodeKind, UnresolvedRef};
use codegraph_resolve::go_packages::{
    GoOwnersWords, HEAD_ROW_KEY_PREFIX, HeadEntry, HeadRow, go_dot_import_dirs,
    go_file_takes_stdlib_named_local_from, go_function_first_result, go_import_package_dir,
    go_qualifier_names_a_dir, go_text_may_bind_stdlib_named_local_from, head_row_key,
    is_go_outside_import_path, is_go_predeclared_type, is_go_reference_through_an_outside_package,
    is_go_stdlib_named_local_call_at, is_go_stdlib_package_name, package_dir_of,
};
use codegraph_resolve::source_facts::SourceFacts;
use codegraph_resolve::{RefView, StoreResolutionContext};
use codegraph_store::Store;
use codegraph_store::queries::{FileReferenceSite, ReferenceSite, UnresolvedRefGroup};

#[cfg(test)]
thread_local! {
    /// The steps the method-set retry has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The sites the method-set retry has given on this thread.
    static WAITING_SITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The reads of a file's waiting calls the method-set retry has made on
    /// this thread.
    static ROW_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps of the method-set retry, in a test build only; other
/// builds compile nothing. A check of one waiting call counts one, and so
/// does each owner, layer name or called name the retry reads for it, so a
/// retry whose steps grow with the owners for every call fails the tests
/// that bound them, however loaded the machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// The steps counted on this thread since the last call, which resets them.
#[cfg(test)]
pub(crate) fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}

/// The sites the method-set retry gave on this thread since the last call,
/// which resets them.
#[cfg(test)]
pub(crate) fn take_waiting_sites() -> usize {
    WAITING_SITES.with(|sites| sites.replace(0))
}

/// The reads of a file's waiting calls the method-set retry made on this
/// thread since the last call, which resets them.
#[cfg(test)]
pub(crate) fn take_row_reads() -> usize {
    ROW_READS.with(|reads| reads.replace(0))
}

/// [`go_refs_by_members`]'s rows by file and name, counted, ordered by file
/// and name.
fn go_ref_groups_by_members(
    store: &Store,
    members: &BTreeSet<String>,
) -> Result<Vec<UnresolvedRefGroup>> {
    const SQL_MEMBERS: usize = 32;
    if members.len() <= SQL_MEMBERS {
        let members: Vec<String> = members.iter().cloned().collect();
        return Ok(store.unresolved_ref_groups_of_language_by_members(Language::Go, &members)?);
    }
    let members: HashSet<String> = members.iter().cloned().collect();
    Ok(store.unresolved_ref_groups_of_language_by_member_set(Language::Go, &members)?)
}

/// The parked references a Go lane asks for by their member (the part
/// after the last `.`), with no ceiling: a few members are matched in SQL,
/// many in one pass over the Go references' names. The same rows either
/// way, in id order.
fn go_refs_by_members(store: &Store, members: &BTreeSet<String>) -> Result<Vec<UnresolvedRef>> {
    const SQL_MEMBERS: usize = 32;
    if members.len() <= SQL_MEMBERS {
        let members: Vec<String> = members.iter().cloned().collect();
        return Ok(store.unresolved_refs_of_language_by_members(Language::Go, &members)?);
    }
    let members: HashSet<String> = members.iter().cloned().collect();
    Ok(store.unresolved_refs_of_language_by_member_set(Language::Go, &members)?)
}

/// Metadata key present when no sync left a Go dependent unrefreshed.
pub const VERSION_KEY: &str = "go_heads_version";
/// Value of [`VERSION_KEY`].
pub const VERSION: &str = "2";

/// `source`'s head row, `None` when it records nothing: a file that is no Go
/// file, declares no type, or is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<HeadRow> {
    match source {
        SourceText::Text(text) => row_of_text(language, text, nodes),
        SourceText::Oversize(_) | SourceText::MpegTransportStream | SourceText::Unreadable(_) => {
            None
        }
    }
}

fn row_of_text(language: Language, text: &str, nodes: &[Node]) -> Option<HeadRow> {
    if language != Language::Go {
        return None;
    }
    let row = HeadRow::of(text, nodes);
    (!row.is_empty()).then_some(row)
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, HeadRow)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&head_row_key(path), &row.encode())?;
    }
    Ok(())
}

/// Whether this index needs every Go file re-resolved and its rows rebuilt.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every Go dependent is current: a full index, a migration, or a
/// sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

fn read_row(store: &Store, path: &str) -> Result<Option<HeadRow>> {
    Ok(store
        .get_project_metadata(&head_row_key(path))?
        .and_then(|value| HeadRow::decode(&value)))
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<HeadRow>,
    new_row: Option<HeadRow>,
    /// The names of the package-level variables and constants, and of the
    /// types, the file declared before the change and after it: which of
    /// its entries are values.
    old_values: BTreeSet<String>,
    new_values: BTreeSet<String>,
    old_types: BTreeSet<String>,
    new_types: BTreeSet<String>,
    /// The Go methods the file declared before the change and after it, by
    /// qualified name (`Store::Fetch`).
    old_methods: BTreeSet<String>,
    new_methods: BTreeSet<String>,
    /// What the file's functions said they return before the change and say
    /// after it.
    old_results: Results,
    new_results: Results,
}

/// What a Go file's functions say they return first, as the rule for a
/// local named like a standard-library package reads it (`GetSlogger` ->
/// `zap.SugaredLogger`), with what reads such a result: the file's import
/// specs, which bind its qualifier, and its type aliases, which may name a
/// type from outside the project.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Results {
    functions: BTreeMap<String, Vec<String>>,
    /// The import specs as written (`zap "go.uber.org/zap"`), sorted.
    imports: Vec<String>,
    aliases: BTreeSet<String>,
}

/// A function's first result with the import paths its qualifier is bound
/// to in the function's file.
type FirstResult = (String, Vec<String>);

impl Results {
    fn of(nodes: &[Node]) -> Self {
        let mut results = Self::default();
        for node in nodes.iter().filter(|node| node.language == Language::Go) {
            match node.kind {
                NodeKind::Function => {
                    if let Some(named) = go_function_first_result(node) {
                        results
                            .functions
                            .entry(node.name.clone())
                            .or_default()
                            .push(named);
                    }
                }
                NodeKind::Import => results.imports.push(
                    node.signature
                        .clone()
                        .unwrap_or_else(|| format!("{:?}", node.name)),
                ),
                NodeKind::TypeAlias => {
                    results.aliases.insert(node.name.clone());
                }
                _ => {}
            }
        }
        for facts in results.functions.values_mut() {
            facts.sort();
        }
        results.imports.sort();
        results
    }

    /// Each function's first results, each with the import paths the file
    /// binds its qualifier to, as resolution reads the file's imports; a
    /// bare one with the paths the file dot-imports, whose packages
    /// resolution reads a bare name in after the file's own.
    fn facts(&self) -> BTreeMap<&str, Vec<FirstResult>> {
        let mut bindings: HashMap<String, Vec<String>> = HashMap::new();
        if !self.imports.is_empty()
            && self
                .functions
                .values()
                .flatten()
                .any(|named| named.contains('.'))
        {
            let text = format!("package p\n\nimport (\n{}\n)\n", self.imports.join("\n"));
            for import in
                codegraph_resolve::import_resolver::extract_import_mappings(&text, Language::Go)
            {
                bindings
                    .entry(import.local_name)
                    .or_default()
                    .push(import.source);
            }
        }
        let dot_imports: Vec<String> = self
            .imports
            .iter()
            .filter_map(|spec| {
                let path = spec.strip_prefix('.')?;
                path.starts_with(char::is_whitespace)
                    .then(|| path.trim().trim_matches('"').to_string())
            })
            .collect();
        self.functions
            .iter()
            .map(|(name, results)| {
                let facts = results
                    .iter()
                    .map(|named| {
                        let mut sources = match named.split_once('.') {
                            Some((qualifier, _)) => {
                                bindings.get(qualifier).cloned().unwrap_or_default()
                            }
                            None => dot_imports.clone(),
                        };
                        sources.sort();
                        (named.clone(), sources)
                    })
                    .collect();
                (name.as_str(), facts)
            })
            .collect()
    }

    /// The functions whose first results `self` and `other` say
    /// differently, of those `judged` may read as having none of the
    /// project's methods on either side ([`may_have_no_project_methods`]):
    /// a function whose results only ever name the project's own types
    /// moves no local's answer.
    fn moved(
        &self,
        other: &Self,
        mut judged: impl FnMut(&FirstResult) -> bool,
    ) -> BTreeSet<String> {
        let (before, after) = (self.facts(), other.facts());
        let mut out = BTreeSet::new();
        for name in before.keys().chain(after.keys()) {
            let (old, new) = (before.get(name), after.get(name));
            if old != new && old.into_iter().chain(new).flatten().any(&mut judged) {
                out.insert((*name).to_string());
            }
        }
        out
    }
}

/// Whether a function's first result, as [`Results::facts`] gives it, may be
/// one the rule for a local named like a standard-library package reads as
/// having none of the project's methods: a predeclared type, a type through
/// an import of a package from outside the project (`outside`) or through a
/// name more than one import is bound to, or a type `aliases` may declare
/// as an alias, which may name such a type. A qualifier bound to no import
/// reads as a type resolution can't tell, which keeps the project's
/// methods.
fn may_have_no_project_methods(
    (named, sources): &FirstResult,
    outside: impl Fn(&str) -> bool,
    mut aliases: impl FnMut(&str) -> bool,
) -> bool {
    match named.split_once('.') {
        None => is_go_predeclared_type(named) || aliases(named),
        Some((_, name)) => match sources.as_slice() {
            [] => false,
            [source] => outside(source) || aliases(name),
            _ => true,
        },
    }
}

/// The qualified names of the Go methods among `nodes`.
fn go_methods(nodes: &[Node]) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|node| {
            node.language == Language::Go
                && node.kind == NodeKind::Method
                && node.qualified_name.contains("::")
        })
        .map(|node| node.qualified_name.clone())
        .collect()
}

/// What a sync's changed files held for the Go lane.
#[derive(Debug, Default)]
pub(crate) struct GoChanges {
    changes: BTreeMap<String, Change>,
    /// The files holding a call into a function whose result changed, read
    /// before the change moved the call's edge.
    calling_files: BTreeSet<String>,
}

impl GoChanges {
    /// `path` changed (its old row still in the store, its old nodes
    /// `old_nodes`) to `new` (its language, text and nodes), or left the
    /// index (`None`).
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
        let old_methods = go_methods(old_nodes);
        let new_methods = new.map_or_else(BTreeSet::new, |(_, _, nodes)| go_methods(nodes));
        let old_results = Results::of(old_nodes);
        let new_results = new.map_or_else(Results::default, |(_, _, nodes)| Results::of(nodes));
        // The calls into a function whose result moved, read while their
        // edges still lead to it: of every function a result could read as
        // having no project method, any import not the project's by its
        // path taken for one from outside it (the module table is read at
        // the refresh, which judges again).
        let mut aliases: HashMap<String, bool> = HashMap::new();
        let mut alias = |name: &str| -> bool {
            if old_results.aliases.contains(name) || new_results.aliases.contains(name) {
                return true;
            }
            if let Some(known) = aliases.get(name) {
                return *known;
            }
            let found = store.nodes_by_name(name).is_ok_and(|nodes| {
                nodes
                    .iter()
                    .any(|node| node.language == Language::Go && node.kind == NodeKind::TypeAlias)
            });
            aliases.insert(name.to_string(), found);
            found
        };
        let sources: Vec<String> = old_results
            .moved(&new_results, |result| {
                may_have_no_project_methods(
                    result,
                    |source| !(source.starts_with('.') || source.contains("/internal/")),
                    &mut alias,
                )
            })
            .into_iter()
            .collect();
        if !sources.is_empty() {
            for site in store.reference_sites_of_edges_to_named_targets(&sources)? {
                self.calling_files.insert(site.file_path);
            }
        }
        if old_row.is_none()
            && new_row.is_none()
            && old_methods.is_empty()
            && new_methods.is_empty()
            && old_results == new_results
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
                old_values: go_names(old_nodes, is_go_value_kind),
                old_types: go_names(old_nodes, is_go_head_type_kind),
                old_methods,
                old_results,
                ..Change::default()
            });
        change.new_row = new_row;
        if let Some((_, _, nodes)) = new {
            change.new_values = go_names(nodes, is_go_value_kind);
            change.new_types = go_names(nodes, is_go_head_type_kind);
        } else {
            change.new_values.clear();
            change.new_types.clear();
        }
        change.new_methods = new_methods;
        change.new_results = new_results;
        Ok(())
    }
}

/// Whether a node of this kind is a package-level variable or constant,
/// whose head entry types the calls made through it.
fn is_go_value_kind(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Variable | NodeKind::Constant)
}

/// Whether a node of this kind is a type declaration with a head entry.
fn is_go_head_type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Struct | NodeKind::Interface | NodeKind::TypeAlias
    )
}

/// The names of the Go nodes among `nodes` whose kind `of` takes.
fn go_names(nodes: &[Node], of: fn(NodeKind) -> bool) -> BTreeSet<String> {
    nodes
        .iter()
        .filter(|node| node.language == Language::Go && of(node.kind))
        .map(|node| node.name.clone())
        .collect()
}

/// What a sync's Go lane calls for.
#[derive(Debug, Default)]
pub(crate) struct GoRefresh {
    /// Unchanged files to re-resolve whole.
    pub(crate) files: BTreeSet<String>,
    /// Names to touch for the name lane: those of the methods of the types
    /// whose embeddings, or whose fields' and embeddings' types, moved.
    pub(crate) names: BTreeSet<String>,
    /// Calls in unchanged files to retry at their sites: those waiting for a
    /// method a type came to declare or no longer declares.
    pub(crate) sites: Vec<FileReferenceSite>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<HeadRow>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl GoRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(HEAD_ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = head_row_key(path);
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

/// Each type name's entries of `row`, sorted.
fn entries_by_name(row: Option<&HeadRow>) -> BTreeMap<&str, Vec<&HeadEntry>> {
    let mut out: BTreeMap<&str, Vec<&HeadEntry>> = BTreeMap::new();
    for entry in row.into_iter().flat_map(|row| &row.entries) {
        out.entry(entry.name.as_str()).or_default().push(entry);
    }
    out
}

/// The type names a changed file's rows move: each type whose entries
/// changed (it came, went, or its declaration's text did), and every name
/// its old or new declaration mentions. A package-level value's entry
/// seeds nothing here: what reads it is [`moved_values`]'s.
fn seeds(changes: &GoChanges) -> BTreeSet<String> {
    let mut seeds = BTreeSet::new();
    for change in changes.changes.values() {
        let old = entries_by_name(change.old_row.as_ref());
        let new = entries_by_name(change.new_row.as_ref());
        for name in old.keys().chain(new.keys()) {
            let (before, after) = (old.get(name), new.get(name));
            if before == after || !change.is_type(name) {
                continue;
            }
            seeds.insert((*name).to_string());
            for entry in before.into_iter().chain(after).flatten() {
                seeds.extend(entry.mentions.iter().cloned());
            }
        }
    }
    seeds
}

impl Change {
    /// Whether the file's entry `name` is, or may be, a type's: a name the
    /// file declares no value of, before or after, is one.
    fn is_type(&self, name: &str) -> bool {
        self.old_types.contains(name)
            || self.new_types.contains(name)
            || !(self.old_values.contains(name) || self.new_values.contains(name))
    }

    /// Whether the file's entry `name` is a package-level value's.
    fn is_value(&self, name: &str) -> bool {
        self.old_values.contains(name) || self.new_values.contains(name)
    }
}

/// The package-level values whose entries a sync's changed files moved (a
/// value came, went, or the text its type is read from or its file's
/// package clause did), by the directory of the package that declares
/// them. A call through one is read by those entries only in the files of
/// that package ([`codegraph_resolve::go_packages`]'s package-value
/// reading: a plain receiver no local, parameter or import binds), so
/// those are the calls they move.
fn moved_values(changes: &GoChanges) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, change) in &changes.changes {
        let old = entries_by_name(change.old_row.as_ref());
        let new = entries_by_name(change.new_row.as_ref());
        for name in old.keys().chain(new.keys()) {
            if old.get(name) != new.get(name) && change.is_value(name) {
                out.entry(package_dir_of(path))
                    .or_default()
                    .insert((*name).to_string());
            }
        }
    }
    out
}

/// The calls written through a value of `values` in the unchanged Go files
/// of its package, at their sites, when the stored references stand in for
/// the files' extraction; otherwise each such file that holds the name goes
/// whole. As many as there are calls through the values.
fn value_sites(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    values: &BTreeMap<String, BTreeSet<String>>,
    unchanged: &impl Fn(&str) -> bool,
    stored_refs: bool,
    refresh: &mut GoRefresh,
) -> Result<()> {
    for file in store.file_paths_of_language(Language::Go)? {
        let Some(names) = values.get(&package_dir_of(&file)) else {
            continue;
        };
        if !unchanged(&file) {
            continue;
        }
        if stored_refs {
            for site in store.stored_refs_through_names(&file, names)? {
                refresh.sites.push(FileReferenceSite {
                    file_path: file.clone(),
                    site: Some(site),
                });
            }
        } else if read_text(project_root, &file, max_file_size)
            .is_none_or(|text| names.iter().any(|name| text.contains(name.as_str())))
        {
            refresh.files.insert(file);
        }
    }
    Ok(())
}

/// What the type entries of `rows` embed, by type name.
fn embeddings<'r>(rows: impl IntoIterator<Item = &'r HeadRow>) -> HashMap<&'r str, Vec<&'r str>> {
    let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
    for row in rows {
        for entry in &row.entries {
            let embeds = out.entry(entry.name.as_str()).or_default();
            for embedded in &entry.embeds {
                if !embeds.contains(&embedded.as_str()) {
                    embeds.push(embedded.as_str());
                }
            }
        }
    }
    out
}

/// `seeds` and every type they embed, transitively, by name.
fn closure(embeds: &HashMap<&str, Vec<&str>>, seeds: &BTreeSet<String>) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    let mut queue: VecDeque<String> = seeds.iter().cloned().collect();
    while let Some(name) = queue.pop_front() {
        if reached.contains(&name) {
            continue;
        }
        if let Some(embedded) = embeds.get(name.as_str()) {
            queue.extend(embedded.iter().map(|s| (*s).to_string()));
        }
        reached.insert(name);
    }
    reached
}

/// Read what the Go lane calls for, after every changed file is re-extracted
/// (the store holds the new nodes; the rows are still the old ones). With
/// `bootstrap`, every row is rebuilt from disk instead and every Go file
/// re-resolves. `stored_refs` says whether an unchanged file's stored
/// references stand in for its extraction, so that its calls can be
/// retried at their sites.
#[allow(clippy::too_many_arguments)]
pub(crate) fn go_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &GoChanges,
    reindexed: &HashSet<String>,
    removed: &BTreeSet<String>,
    stored_refs: bool,
    bootstrap: bool,
) -> Result<GoRefresh> {
    let mut refresh = GoRefresh::default();
    let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if file.language != Language::Go {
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
        if change.old_row.is_some() || change.new_row.is_some() {
            refresh.rows.insert(path.clone(), change.new_row.clone());
        }
    }
    // Resolution's own readers answer the lane's questions, over the
    // store this sync has written.
    let context = StoreResolutionContext::new(store, project_root.to_string_lossy())
        .with_max_file_size(max_file_size);
    let values = moved_values(changes);
    if !values.is_empty() {
        value_sites(
            store,
            project_root,
            max_file_size,
            &values,
            &unchanged,
            stored_refs,
            &mut refresh,
        )?;
    }
    let seeds = seeds(changes);
    let moved = moved_methods(changes);
    let mut sources = result_sources(store, &context, changes)?;
    // The functions whose result is an alias a changed file moved, and the
    // files whose edges lead into them: their own files did not change.
    let aliased = alias_result_functions(store, &context, changes)?;
    let mut calling_files = BTreeSet::new();
    if !aliased.is_empty() {
        let names: Vec<String> = aliased.iter().cloned().collect();
        for site in store.reference_sites_of_edges_to_named_targets(&names)? {
            calling_files.insert(site.file_path);
        }
        sources.extend(aliased);
    }
    if !sources.is_empty() {
        refresh.files.extend(source_dependents(
            store,
            &context,
            changes,
            &sources,
            &calling_files,
            &unchanged,
        )?);
    }
    if seeds.is_empty() && moved.is_empty() {
        return Ok(refresh);
    }
    let stored: Vec<HeadRow> = store
        .project_metadata_with_prefix(HEAD_ROW_KEY_PREFIX)?
        .into_iter()
        .filter(|(key, _)| {
            key.strip_prefix(HEAD_ROW_KEY_PREFIX)
                .is_some_and(|path| !changes.changes.contains_key(path))
        })
        .filter_map(|(_, value)| HeadRow::decode(&value))
        .collect();
    if !moved.is_empty() {
        let rows = stored.iter().chain(
            changes
                .changes
                .values()
                .flat_map(|change| change.old_row.iter().chain(&change.new_row)),
        );
        refresh
            .sites
            .extend(waiting_sites(store, &context, rows, &moved, &unchanged)?);
    }
    if seeds.is_empty() {
        return Ok(refresh);
    }
    let before = embeddings(
        stored.iter().chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.old_row.as_ref()),
        ),
    );
    let after = embeddings(
        stored.iter().chain(
            changes
                .changes
                .values()
                .filter_map(|change| change.new_row.as_ref()),
        ),
    );
    let mut types = closure(&before, &seeds);
    types.extend(closure(&after, &seeds));
    // The methods of each type, wherever in its package they are declared.
    for name in &types {
        for node in store.nodes_with_qualified_prefix(&format!("{name}::"))? {
            if node.language == Language::Go && node.kind == NodeKind::Method {
                refresh.names.insert(node.name);
            }
        }
    }
    // A call written with a receiver waits for its tail, which the shared
    // tail lookup caps: the unchanged files holding one re-resolve whole.
    if !refresh.names.is_empty() {
        for reference in go_refs_by_members(store, &refresh.names)? {
            if unchanged(&reference.file_path) {
                refresh.files.insert(reference.file_path);
            }
        }
    }
    Ok(refresh)
}

/// The functions whose first result moved in a sync's changed files, of
/// those whose result, before the change or after it, may read as having
/// none of the project's methods ([`may_have_no_project_methods`]): through
/// an import resolution reads as a package from outside the project, or a
/// type an alias of the project may declare.
fn result_sources(
    store: &Store,
    context: &StoreResolutionContext<'_>,
    changes: &GoChanges,
) -> Result<BTreeSet<String>> {
    let mut sources = BTreeSet::new();
    if changes
        .changes
        .values()
        .all(|change| change.old_results == change.new_results)
    {
        return Ok(sources);
    }
    // The aliases the changed files declared before the change, which the
    // store no longer holds, and the ones any file declares now.
    let changed_aliases: BTreeSet<&str> = changes
        .changes
        .values()
        .flat_map(|change| {
            change
                .old_results
                .aliases
                .iter()
                .chain(&change.new_results.aliases)
        })
        .map(String::as_str)
        .collect();
    let mut stored_aliases: HashMap<String, bool> = HashMap::new();
    let mut alias = |name: &str| -> bool {
        if changed_aliases.contains(name) {
            return true;
        }
        if let Some(known) = stored_aliases.get(name) {
            return *known;
        }
        let found = store.nodes_by_name(name).is_ok_and(|nodes| {
            nodes
                .iter()
                .any(|node| node.language == Language::Go && node.kind == NodeKind::TypeAlias)
        });
        stored_aliases.insert(name.to_string(), found);
        found
    };
    for (path, change) in &changes.changes {
        if change.old_results == change.new_results {
            continue;
        }
        sources.extend(change.old_results.moved(&change.new_results, |result| {
            may_have_no_project_methods(
                result,
                |source| is_go_outside_import_path(source, path, context),
                &mut alias,
            )
        }));
    }
    Ok(sources)
}

/// The type aliases a sync's changed files moved, by name, with the
/// directories of the packages declaring them: an alias whose entry changed
/// (it came or went, its target or the import its target is written through
/// did) or that a struct, an interface or a defined type of the name became,
/// or became one of. What a function returning one returns first is read
/// through that declaration ([`may_have_no_project_methods`]'s alias), in a
/// file the function's own `Results` don't hold. Only an alias that may name
/// no project type before the change or after it (`may_name_none`, of the
/// path and the alias's entry) moves that reading: one of a project type
/// before and after has the project's methods either way.
fn moved_aliases(
    changes: &GoChanges,
    may_name_none: impl Fn(&str, &HeadEntry) -> bool,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, change) in &changes.changes {
        let aliases: BTreeSet<&String> = change
            .old_results
            .aliases
            .iter()
            .chain(&change.new_results.aliases)
            .collect();
        if aliases.is_empty() {
            continue;
        }
        let old = entries_by_name(change.old_row.as_ref());
        let new = entries_by_name(change.new_row.as_ref());
        for name in aliases {
            let (before, after) = (old.get(name.as_str()), new.get(name.as_str()));
            if before == after
                && change.old_results.aliases.contains(name)
                    == change.new_results.aliases.contains(name)
            {
                continue;
            }
            // The sides on which the name is an alias; one with no entry
            // can't be read, so it may name anything.
            let side = |aliased: bool, entries: Option<&Vec<&HeadEntry>>| {
                aliased
                    && entries.is_none_or(|entries| {
                        entries.iter().any(|entry| may_name_none(path, entry))
                    })
            };
            if side(change.old_results.aliases.contains(name), before)
                || side(change.new_results.aliases.contains(name), after)
            {
                out.entry(name.clone())
                    .or_default()
                    .insert(package_dir_of(path));
            }
        }
    }
    out
}

/// The Go functions declared to return first an alias [`moved_aliases`]
/// gives: by its bare name in the alias's package or in a package their
/// file dot-imports (where resolution's `go_written_type` reads a bare
/// name), or through a qualifier their file binds to that package. Read from the functions whose
/// signature writes the name, so as many as write it; one pass over the
/// project's Go functions when many aliases moved at once.
fn alias_result_functions(
    store: &Store,
    context: &StoreResolutionContext<'_>,
    changes: &GoChanges,
) -> Result<BTreeSet<String>> {
    const PER_NAME: usize = 32;
    // An alias declaration names no project type when its target is no
    // named type of a project package: written bare (a predeclared type, a
    // literal), or through a qualifier no import of a project package binds
    // (resolution's `alias_target`). Its entry lists the imports its
    // qualifiers are listed under.
    let aliases = moved_aliases(changes, |path, entry| {
        let mut qualifiers = BTreeSet::new();
        entry.imports.is_empty()
            || entry.imports.iter().any(|import| {
                let (qualifier, source) = import.split_once('=').unwrap_or(("", import));
                !qualifiers.insert(qualifier)
                    || go_import_package_dir(source, Some(path), context).is_none()
            })
    });
    let mut out = BTreeSet::new();
    if aliases.is_empty() {
        return Ok(out);
    }
    let functions: Vec<Node> = if aliases.len() <= PER_NAME {
        let mut found: BTreeMap<String, Node> = BTreeMap::new();
        for name in aliases.keys() {
            for node in store.nodes_of_kind_whose_signature_holds(NodeKind::Function, name)? {
                found.insert(node.id.clone(), node);
            }
        }
        found.into_values().collect()
    } else {
        store.nodes_of_kinds_in_languages(&[NodeKind::Function], &[Language::Go])?
    };
    for node in functions {
        if node.language != Language::Go || out.contains(&node.name) {
            continue;
        }
        let Some(named) = go_function_first_result(&node) else {
            continue;
        };
        let returns_one = match named.split_once('.') {
            None => aliases.get(&named).is_some_and(|dirs| {
                dirs.contains(&package_dir_of(&node.file_path))
                    || go_dot_import_dirs(&node.file_path, context)
                        .iter()
                        .any(|dir| dirs.contains(dir))
            }),
            Some((qualifier, name)) => aliases.get(name).is_some_and(|dirs| {
                go_qualifier_names_a_dir(qualifier, &node.file_path, context, dirs)
            }),
        };
        if returns_one {
            out.insert(node.name);
        }
    }
    Ok(out)
}

/// The methods a sync's changed files came to declare or no longer declare,
/// by name, with the types that declare them (`Fetch` -> `Store`).
fn moved_methods(changes: &GoChanges) -> BTreeMap<String, BTreeSet<String>> {
    let mut moved: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for change in changes.changes.values() {
        for qualified in change.old_methods.symmetric_difference(&change.new_methods) {
            if let Some((owner, name)) = qualified.rsplit_once("::") {
                moved
                    .entry(name.to_string())
                    .or_default()
                    .insert(owner.to_string());
            }
        }
    }
    moved
}

/// The unchanged Go files that bind a local named like a standard-library
/// package from a call of one of `sources`, functions whose declared result
/// changed or names an alias that moved: those whose edges led into one of
/// them before the change (`calling_files` for the latter, whose edges a
/// sync leaves), or that hold a parked call of one's name, read through the
/// scope reader
/// resolution uses. A file's text is tested first for a binding the scope
/// reader may record ([`go_text_may_bind_stdlib_named_local_from`]); only
/// then are its scopes read.
fn source_dependents(
    store: &Store,
    context: &StoreResolutionContext<'_>,
    changes: &GoChanges,
    sources: &BTreeSet<String>,
    calling_files: &BTreeSet<String>,
    unchanged: &impl Fn(&str) -> bool,
) -> Result<BTreeSet<String>> {
    let names: Vec<String> = sources.iter().cloned().collect();
    let mut candidates = changes.calling_files.clone();
    candidates.extend(calling_files.iter().cloned());
    for reference in store
        .unresolved_refs_by_names(&names)?
        .into_iter()
        .chain(go_refs_by_members(store, sources)?)
    {
        if reference.language == Language::Go {
            candidates.insert(reference.file_path);
        }
    }
    let mut out = BTreeSet::new();
    for path in candidates {
        if !unchanged(&path) || !path.ends_with(".go") {
            continue;
        }
        let Some(facts) = codegraph_resolve::types::ResolutionContext::source_facts(context, &path)
        else {
            continue;
        };
        if !go_text_may_bind_stdlib_named_local_from(facts.source(), sources) {
            continue;
        }
        if go_file_takes_stdlib_named_local_from(&path, sources, context) == Some(true) {
            out.insert(path);
        }
    }
    Ok(out)
}

/// The type and value names whose declarations reach a type, read from the
/// head rows: through what they embed, without end, and a field or value
/// declared with the type, one hop of a receiver's chain at a time.
struct Reach<'r> {
    embedded_by: HashMap<&'r str, Vec<&'r str>>,
    mentioned_by: HashMap<&'r str, Vec<&'r str>>,
    layers: HashMap<String, Vec<BTreeSet<String>>>,
}

impl<'r> Reach<'r> {
    fn of(rows: impl IntoIterator<Item = &'r HeadRow>) -> Self {
        let mut embedded_by: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut mentioned_by: HashMap<&str, Vec<&str>> = HashMap::new();
        for row in rows {
            for entry in &row.entries {
                for embedded in &entry.embeds {
                    embedded_by
                        .entry(embedded.as_str())
                        .or_default()
                        .push(entry.name.as_str());
                }
                for mentioned in &entry.mentions {
                    mentioned_by
                        .entry(mentioned.as_str())
                        .or_default()
                        .push(entry.name.as_str());
                }
            }
        }
        Self {
            embedded_by,
            mentioned_by,
            layers: HashMap::new(),
        }
    }

    /// `names` and every type that embeds one of them, transitively.
    fn embedding_closure(&self, names: BTreeSet<String>) -> BTreeSet<String> {
        let mut reached = BTreeSet::new();
        let mut queue: VecDeque<String> = names.into_iter().collect();
        while let Some(name) = queue.pop_front() {
            if reached.contains(&name) {
                continue;
            }
            if let Some(by) = self.embedded_by.get(name.as_str()) {
                queue.extend(by.iter().map(|s| (*s).to_string()));
            }
            reached.insert(name);
        }
        reached
    }

    /// Layer `depth` of the names that reach a method of `owner`: `owner`
    /// and what embeds it at 0, then each layer adding what declares a field
    /// or a value with a name of the layer before it, and what embeds that.
    fn layer(&mut self, owner: &str, depth: usize) -> &BTreeSet<String> {
        if !self.layers.contains_key(owner) {
            let first = self.embedding_closure(BTreeSet::from([owner.to_string()]));
            self.layers.insert(owner.to_string(), vec![first]);
        }
        while self.layers[owner].len() <= depth {
            let last = self.layers[owner].last().expect("a first layer");
            let mut next = last.clone();
            for name in last {
                if let Some(by) = self.mentioned_by.get(name.as_str()) {
                    next.extend(by.iter().map(|s| (*s).to_string()));
                }
            }
            let next = self.embedding_closure(next);
            let settled = &next == last;
            let layers = self.layers.get_mut(owner).expect("layers");
            layers.push(next);
            if settled {
                // Every deeper layer is this one.
                let last = layers.last().cloned().expect("a layer");
                while layers.len() <= depth {
                    layers.push(last.clone());
                }
            }
        }
        &self.layers[owner][depth]
    }
}

/// The words of a file a waiting call is written in.
fn words_of(text: &str) -> HashSet<String> {
    let mut words = HashSet::new();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_alphabetic() || bytes[at] == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            if start == 0 || !bytes[start - 1].is_ascii_digit() {
                words.insert(text[start..at].to_string());
            }
        } else {
            at += 1;
        }
    }
    words
}

/// Whether `words` hold one of `names`.
fn names_any(words: &HashSet<String>, names: &BTreeSet<String>) -> bool {
    if names.len() < words.len() {
        names.iter().any(|name| words.contains(name))
    } else {
        words.iter().any(|word| names.contains(word))
    }
}

/// The functions and methods a receiver calls on its way (`newStore` in
/// `newStore()`, `Open` in `db.Open().Tx()`).
fn called_names(receiver: &str) -> Vec<&str> {
    let bytes = receiver.as_bytes();
    let mut out = Vec::new();
    for (at, _) in receiver.match_indices('(') {
        let mut start = at;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            start -= 1;
        }
        if start < at {
            out.push(&receiver[start..at]);
        }
    }
    out
}

/// What the method-set retry reads once per moved method, for every call
/// of its name: the words of the types that came to declare it or no
/// longer do, and each layer of the names reaching one of them
/// ([`Reach::layer`]), merged over those types.
struct Wanted {
    words: GoOwnersWords,
    layers: HashMap<usize, BTreeSet<String>>,
}

impl Wanted {
    fn of(owners: &BTreeSet<String>) -> Self {
        step!(owners.len());
        Self {
            words: GoOwnersWords::of(owners.iter().map(String::as_str)),
            layers: HashMap::new(),
        }
    }

    fn layer(
        &mut self,
        reach: &mut Reach<'_>,
        owners: &BTreeSet<String>,
        depth: usize,
    ) -> &BTreeSet<String> {
        self.layers.entry(depth).or_insert_with(|| {
            let mut merged = BTreeSet::new();
            for owner in owners {
                let layer = reach.layer(owner, depth);
                step!(layer.len());
                merged.extend(layer.iter().cloned());
            }
            merged
        })
    }
}

/// The view resolution reads a parked reference through.
fn view_of(reference: &UnresolvedRef) -> RefView {
    RefView {
        row_id: reference.id,
        from_node_id: reference.from_node_id.clone(),
        reference_name: reference.reference_name.clone(),
        reference_kind: reference.reference_kind,
        line: reference.line,
        column: reference.col,
        file_path: reference.file_path.clone(),
        language: reference.language,
        is_function_ref: reference.is_function_ref,
        reference_subkind: reference.reference_subkind,
    }
}

/// The sites of the unresolved Go calls of a method in `moved` (by name,
/// with the types that came to declare it or no longer do) in unchanged
/// files that resolution may now settle otherwise, however many share the
/// name. A call is retried when its receiver may be read as a type reaching
/// the method: its file names a type or value of [`Reach::layer`] for its
/// receiver's dots (a parameter, local, method receiver or assertion
/// written with the type, a package-level value or field declared with it,
/// a type embedding it), a call on its way returns such a type, or its
/// receiver shares a word with the type's name (a guess by the receiver's
/// name); and when its receiver is a local named like a standard-library
/// package, which calls the project's one method of the name whatever its
/// type. Never a call resolution keeps off every Go node: one written
/// through an import of a package from outside the project with no local
/// of the name where it is written (`assert.Equal(…)`). The types of a
/// method are read together, once ([`Wanted`]), so each call is tested
/// once however many types moved the method, and a file's words once for
/// each method and depth. A file's calls of one name share all of that but
/// what is read at a call's site, so they are tested together: their rows
/// are read only when a site decides ([`Store::unresolved_ref_groups_of_language_by_members`]),
/// a file's once for all its names a site decides
/// ([`Store::unresolved_refs_of_language_in_file`]), a file's text only for
/// a group the receiver's name and the calls on its way leave open, and a
/// call's scope and qualifier only once its file would retry it, through
/// resolution's own readers. The sites come in the waiting calls' order.
fn waiting_sites<'r>(
    store: &Store,
    context: &StoreResolutionContext<'_>,
    rows: impl IntoIterator<Item = &'r HeadRow>,
    moved: &BTreeMap<String, BTreeSet<String>>,
    unchanged: &impl Fn(&str) -> bool,
) -> Result<Vec<FileReferenceSite>> {
    let members: BTreeSet<String> = moved.keys().cloned().collect();
    let groups: Vec<UnresolvedRefGroup> = go_ref_groups_by_members(store, &members)?
        .into_iter()
        .filter(|group| unchanged(&group.file_path))
        .collect();
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let mut reach = Reach::of(rows);
    let mut wanted: HashMap<&str, Wanted> = HashMap::new();
    // Per file, its text (`None` for one that can't be read) and, read the
    // first time a large layer asks, its words; and whether they name a
    // layer, by method and depth.
    let mut files: HashMap<String, Option<FileWords>> = HashMap::new();
    let mut file_hits: HashMap<(String, &str, usize), bool> = HashMap::new();
    let mut results: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut result_hits: HashMap<(String, &str, usize), bool> = HashMap::new();
    // Per file, the names whose calls a site decides, and how.
    let mut deciding: BTreeMap<String, HashMap<String, GroupTest>> = BTreeMap::new();
    for group in groups {
        step!(group.rows);
        let Some((receiver, member)) = group.reference_name.rsplit_once('.') else {
            continue;
        };
        let Some((member, owners)) = moved.get_key_value(member) else {
            continue;
        };
        let member = member.as_str();
        // A receiver of `n` dots is declared with a type `n + 1` layers out:
        // `s` holds a type of the first layer, or is a value declared with
        // one, which is in the second.
        let depth = receiver.matches('.').count() + 1;
        let want = wanted.entry(member).or_insert_with(|| Wanted::of(owners));
        // What needs no file text first: the receiver's name, and the
        // results of the calls on its way.
        let mut every = want.words.may_name_one(receiver);
        if !every {
            for called in called_names(receiver) {
                step!(1);
                if !results.contains_key(called) {
                    let returned = store
                        .nodes_by_name(called)?
                        .into_iter()
                        .filter(|node| {
                            node.language == Language::Go
                                && matches!(node.kind, NodeKind::Function | NodeKind::Method)
                        })
                        .filter_map(|node| node.return_type)
                        .collect();
                    results.insert(called.to_string(), returned);
                }
                let key = (called.to_string(), member, depth);
                let hit = match result_hits.get(&key) {
                    Some(hit) => *hit,
                    None => {
                        let layer = want.layer(&mut reach, owners, depth);
                        let hit = results[called]
                            .iter()
                            .any(|returned| layer.contains(returned));
                        result_hits.insert(key, hit);
                        hit
                    }
                };
                if hit {
                    every = true;
                    break;
                }
            }
        }
        // Otherwise the file's text: one the lane can't read is retried
        // whole, as resolution reads what it can of it.
        let mut named = false;
        if !every {
            let words = files.entry(group.file_path.clone()).or_insert_with(|| {
                codegraph_resolve::types::ResolutionContext::source_facts(context, &group.file_path)
                    .map(FileWords::new)
            });
            match words {
                None => every = true,
                Some(words) => {
                    named = *file_hits
                        .entry((group.file_path.clone(), member, depth))
                        .or_insert_with(|| {
                            step!(1);
                            words.names_any(want.layer(&mut reach, owners, depth))
                        });
                }
            }
        }
        // A call its file's words leave open is retried only through a
        // standard-library package's name, read at its site.
        let stdlib_named = receiver.split_once('.').map_or(receiver, |(name, _)| name);
        let through_stdlib_name = is_go_stdlib_package_name(stdlib_named);
        if !every && !named && !through_stdlib_name {
            continue;
        }
        deciding.entry(group.file_path).or_default().insert(
            group.reference_name,
            GroupTest {
                every,
                named,
                through_stdlib_name,
            },
        );
    }
    // A file's waiting calls are read once, for all the names it holds that
    // a site decides.
    let mut sites: Vec<(Option<i64>, FileReferenceSite)> = Vec::new();
    for (file_path, tests) in deciding {
        #[cfg(test)]
        ROW_READS.with(|reads| reads.set(reads.get() + 1));
        for reference in
            store.unresolved_refs_of_language_in_file(Language::Go, &file_path, |name| {
                tests.contains_key(name)
            })?
        {
            let Some(test) = tests.get(&reference.reference_name) else {
                continue;
            };
            let retry = test.every || {
                // The scopes are read only for a call through a
                // standard-library package's name, and the call's
                // qualifier only for a call its file would retry.
                let view = view_of(&reference);
                (test.named
                    || (test.through_stdlib_name
                        && is_go_stdlib_named_local_call_at(&view, context)))
                    && !is_go_reference_through_an_outside_package(&view, context)
            };
            if retry {
                sites.push((
                    reference.id,
                    FileReferenceSite {
                        file_path: reference.file_path,
                        site: Some(ReferenceSite {
                            from_node_id: reference.from_node_id,
                            line: reference.line,
                            col: reference.col,
                        }),
                    },
                ));
            }
        }
    }
    sites.sort_by_key(|(id, _)| *id);
    let sites: Vec<FileReferenceSite> = sites.into_iter().map(|(_, site)| site).collect();
    #[cfg(test)]
    WAITING_SITES.with(|count| count.set(count.get() + sites.len()));
    Ok(sites)
}

/// What the method-set retry read for a file's calls of one name before
/// reading any of them: every call is retried, the file names a layer
/// reaching a type of the method (a call is retried unless written through
/// a package from outside the project), or the receiver is written through
/// a standard-library package's name (a call is retried as read at its
/// site).
#[derive(Clone, Copy)]
struct GroupTest {
    every: bool,
    named: bool,
    through_stdlib_name: bool,
}

/// A waiting call's file as the method-set retry tests it for the names of
/// a layer: its text, and the words [`words_of`] reads in it once a layer
/// too large to look for name by name asks.
struct FileWords {
    facts: Arc<SourceFacts>,
    words: Option<HashSet<String>>,
}

impl FileWords {
    /// The most names looked for one by one in the text.
    const BY_NAME: usize = 16;

    fn new(facts: Arc<SourceFacts>) -> Self {
        Self { facts, words: None }
    }

    /// Whether the file's words hold one of `names` ([`names_any`] over
    /// [`words_of`]): for a few names, each looked for in the text as a word
    /// `words_of` reads.
    fn names_any(&mut self, names: &BTreeSet<String>) -> bool {
        if names.len() <= Self::BY_NAME {
            let text = self.facts.source();
            return names.iter().any(|name| text_has_word(text, name));
        }
        let facts = &self.facts;
        names_any(
            self.words.get_or_insert_with(|| words_of(facts.source())),
            names,
        )
    }
}

/// Whether [`words_of`] reads `name` in `text`: `name` is a word it reads
/// (an ASCII letter or `_`, then ASCII letters, digits and `_`), written
/// with no such byte, or a digit, right before it and none of those right
/// after it.
fn text_has_word(text: &str, name: &str) -> bool {
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let name_bytes = name.as_bytes();
    if !name_bytes
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        || !name_bytes.iter().all(|b| word(*b))
    {
        return false;
    }
    let bytes = text.as_bytes();
    text.match_indices(name).any(|(at, _)| {
        let end = at + name.len();
        (at == 0 || !word(bytes[at - 1])) && (end == bytes.len() || !word(bytes[end]))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, embeds: &[&str], mentions: &[&str], digest: &str) -> HeadEntry {
        HeadEntry {
            name: name.to_string(),
            embeds: embeds.iter().map(|s| s.to_string()).collect(),
            mentions: mentions.iter().map(|s| s.to_string()).collect(),
            digest: digest.to_string(),
            imports: Vec::new(),
        }
    }

    fn row(entries: Vec<HeadEntry>) -> HeadRow {
        let mut entries = entries;
        entries.sort();
        HeadRow { entries }
    }

    fn change(old: Option<HeadRow>, new: Option<HeadRow>) -> GoChanges {
        let mut changes = GoChanges::default();
        changes.changes.insert(
            "internal/handlers/server.go".to_string(),
            Change {
                old_row: old,
                new_row: new,
                ..Change::default()
            },
        );
        changes
    }

    /// A name looked for in a file's text is found exactly when the words
    /// the method-set retry reads in it hold the name.
    #[test]
    fn a_name_is_found_in_a_text_as_its_words_hold_it() {
        let texts = [
            "package h\n\nfunc Use(t *T0) {\n\tt.Describe() // T0 9T1 T1x _T2 x.T3\n}\n",
            "type W struct{ *v2.Op }\nvar s = \"Store\"; n := 3Store + Store9 + StoreÜ + ÜStore\n",
            "Store\n_ 9 a_b9 __x x__ Ü",
            "",
        ];
        let names = [
            "T0", "T1", "T1x", "_T2", "T3", "Describe", "Op", "v2", "Store", "Store9", "a_b9",
            "__x", "x__", "_", "9", "3Store", "StoreÜ", "Ü", "x", "h", "",
        ];
        for text in texts {
            let words = words_of(text);
            for name in names {
                assert_eq!(
                    text_has_word(text, name),
                    words.contains(name),
                    "{name:?} in {text:?}"
                );
            }
        }
    }

    /// An alias moves when its entry changes or it becomes, or stops being,
    /// an alias; an edit that leaves its entry as it was moves none.
    #[test]
    fn an_alias_moves_with_its_entry_or_its_kind() {
        let aliased = |old: &[&str], new: &[&str], mut changes: GoChanges| {
            for change in changes.changes.values_mut() {
                change.old_results.aliases = old.iter().map(|s| s.to_string()).collect();
                change.new_results.aliases = new.iter().map(|s| s.to_string()).collect();
            }
            moved_aliases(&changes, |_, _| true)
        };
        let dir = "internal/handlers".to_string();
        let mut retargeted = entry("ZapLogger", &[], &["zap"], "b");
        retargeted.imports = vec!["zap=go.uber.org/zap".to_string()];
        let mut project = entry("ZapLogger", &[], &["zap"], "b");
        project.imports = vec!["zap=example.com/app/zap".to_string()];
        assert_eq!(
            aliased(
                &["ZapLogger"],
                &["ZapLogger"],
                change(
                    Some(row(vec![project.clone()])),
                    Some(row(vec![retargeted]))
                )
            ),
            BTreeMap::from([("ZapLogger".to_string(), BTreeSet::from([dir.clone()]))])
        );
        // A struct of the name became the alias, whatever the entry says.
        assert_eq!(
            aliased(
                &[],
                &["ZapLogger"],
                change(
                    Some(row(vec![project.clone()])),
                    Some(row(vec![project.clone()]))
                )
            ),
            BTreeMap::from([("ZapLogger".to_string(), BTreeSet::from([dir]))])
        );
        // The file changed elsewhere.
        assert!(
            aliased(
                &["ZapLogger"],
                &["ZapLogger"],
                change(Some(row(vec![project.clone()])), Some(row(vec![project])))
            )
            .is_empty()
        );
    }

    #[test]
    fn a_retyped_field_seeds_the_type_and_what_it_mentions() {
        let retyped = change(
            Some(row(vec![entry("server", &[], &["server", "store"], "a")])),
            Some(row(vec![entry("server", &[], &["cache", "server"], "b")])),
        );
        assert_eq!(
            seeds(&retyped),
            BTreeSet::from(["cache", "server", "store"].map(str::to_string))
        );
        let same = change(
            Some(row(vec![entry("server", &[], &["server"], "a")])),
            Some(row(vec![entry("server", &[], &["server"], "a")])),
        );
        assert!(seeds(&same).is_empty());
    }

    /// A package-level value's entry seeds no type: the calls through the
    /// value, in its package, are what it moves; a type's entry beside it
    /// still seeds.
    #[test]
    fn a_retyped_package_value_moves_its_packages_calls_and_seeds_no_type() {
        let mut retyped = change(
            Some(row(vec![
                entry("DefaultSDConfig", &[], &["SDConfig"], "a"),
                entry("server", &[], &["server"], "b"),
            ])),
            Some(row(vec![
                entry("DefaultSDConfig", &[], &["ECSDiscovery", "SDConfig"], "c"),
                entry("server", &[], &["server"], "b"),
            ])),
        );
        let file = retyped
            .changes
            .get_mut("internal/handlers/server.go")
            .expect("the change");
        file.old_values = BTreeSet::from(["DefaultSDConfig".to_string()]);
        file.new_values = file.old_values.clone();
        file.old_types = BTreeSet::from(["server".to_string()]);
        file.new_types = file.old_types.clone();
        assert!(seeds(&retyped).is_empty());
        assert_eq!(
            moved_values(&retyped),
            BTreeMap::from([(
                "internal/handlers".to_string(),
                BTreeSet::from(["DefaultSDConfig".to_string()])
            )])
        );
        // A name the file declares no value of is a type's.
        let typed = change(
            Some(row(vec![entry("server", &[], &["store"], "a")])),
            Some(row(vec![entry("server", &[], &["cache"], "b")])),
        );
        assert_eq!(
            seeds(&typed),
            BTreeSet::from(["cache", "server", "store"].map(str::to_string))
        );
        assert!(moved_values(&typed).is_empty());
    }

    fn results(functions: &[(&str, &str)], imports: &[&str], aliases: &[&str]) -> Results {
        let mut out = Results::default();
        for (name, named) in functions {
            out.functions
                .entry((*name).to_string())
                .or_default()
                .push((*named).to_string());
        }
        out.imports = imports.iter().map(|spec| (*spec).to_string()).collect();
        out.aliases = aliases.iter().map(|alias| (*alias).to_string()).collect();
        out
    }

    /// A function's first result moves a local's answer only when it moved
    /// and, before or after, may read as having none of the project's
    /// methods: a predeclared type, a type through an outside import or
    /// through a name two imports share, or a type an alias may be. A
    /// retargeted import moves the results written through it.
    #[test]
    fn a_function_moves_only_a_result_that_may_have_no_project_methods() {
        let outside = |source: &str| source == "go.uber.org/zap";
        let judged = |result: &FirstResult| {
            may_have_no_project_methods(result, outside, |name: &str| name == "ZapLogger")
        };
        let zap = "\"go.uber.org/zap\"";
        let before = results(
            &[
                ("GetSlogger", "zap.SugaredLogger"),
                ("Level", "string"),
                ("Store", "Store"),
                ("Open", "Store"),
                ("Alias", "Store"),
            ],
            &[zap],
            &[],
        );
        let after = results(
            &[
                ("GetSlogger", "Logger"),
                ("Level", "int"),
                ("Store", "Cache"),
                ("Open", "Store"),
                ("Alias", "ZapLogger"),
            ],
            &[zap],
            &[],
        );
        assert_eq!(
            before.moved(&after, judged),
            BTreeSet::from(["Alias", "GetSlogger", "Level"].map(str::to_string))
        );
        // The same result through an import bound to the project's package.
        let retargeted = results(
            &[("GetSlogger", "zap.SugaredLogger")],
            &["zap \"example.com/app/zap\""],
            &[],
        );
        let outside_zap = results(&[("GetSlogger", "zap.SugaredLogger")], &[zap], &[]);
        assert_eq!(
            outside_zap.moved(&retargeted, judged),
            BTreeSet::from(["GetSlogger".to_string()])
        );
        let project_zap = results(
            &[("GetSlogger", "zap.Store")],
            &["zap \"example.com/app/zap\""],
            &[],
        );
        assert!(retargeted.moved(&project_zap, judged).is_empty());
        // Two imports under one name can't be told apart.
        let twice = results(
            &[("Get", "v2.Op")],
            &["\"example.com/app/site/v2\"", "\"math/rand/v2\""],
            &[],
        );
        assert_eq!(
            twice.moved(&Results::default(), judged),
            BTreeSet::from(["Get".to_string()])
        );
    }

    #[test]
    fn a_binding_is_looked_for_on_a_line_declaring_a_package_name_from_the_function() {
        let functions = BTreeSet::from(["GetSlogger".to_string(), "New".to_string()]);
        let binds = |text: &str| go_text_may_bind_stdlib_named_local_from(text, &functions);
        assert!(binds("\tlog := global.GetSlogger()\n"));
        assert!(binds("\tvar log, err = global.GetSlogger()\n"));
        assert!(binds("var (\n\tlog = global.GetSlogger()\n)\n"));
        assert!(!binds("\tlogger := global.GetSlogger()\n"));
        assert!(!binds("\tlog.Info(global.GetSlogger())\n"));
        assert!(!binds("\tlog := global.Other()\n\tGetSlogger()\n"));
        // A package's name after the `=` declares nothing of its name.
        assert!(!binds("\terr := errors.New(\"x\")\n"));
        assert!(!binds("\tif log == GetSlogger() {\n"));
        // A binding after another `:=` or `=` of its line.
        assert!(binds(
            "\tcleanup := func() { log := global.GetSlogger(); log.Info(\"x\") }\n"
        ));
        assert!(binds(
            "\tsrv.OnStop = func() { log := global.GetSlogger(); log.Info(\"x\") }\n"
        ));
        assert!(binds(
            "var hook = func() { var log = global.GetSlogger(); log.Info(\"x\") }\n"
        ));
    }

    #[test]
    fn the_closure_follows_embeddings() {
        let rows = [
            row(vec![entry("server", &["BaseAPI"], &[], "a")]),
            row(vec![entry("BaseAPI", &["Logger"], &[], "b")]),
            row(vec![entry("Other", &["Unrelated"], &[], "c")]),
        ];
        let embeds = embeddings(rows.iter());
        assert_eq!(
            closure(&embeds, &BTreeSet::from(["server".to_string()])),
            BTreeSet::from(["BaseAPI", "Logger", "server"].map(str::to_string))
        );
    }

    #[test]
    fn the_reach_follows_embeddings_whole_and_one_field_or_value_a_layer() {
        let rows = [
            row(vec![
                entry("Store", &[], &["Store"], "a"),
                entry("Mid", &["Store"], &["Mid", "Store"], "b"),
                entry("Outer", &["Mid"], &["Mid", "Outer"], "c"),
                entry("Server", &[], &["Server", "Store"], "d"),
                entry("App", &[], &["App", "Server"], "e"),
                entry("st", &[], &["Store"], "f"),
            ]),
            row(vec![entry("Other", &[], &["Other"], "g")]),
        ];
        let mut reach = Reach::of(rows.iter());
        let names = |set: &BTreeSet<String>| set.iter().cloned().collect::<Vec<_>>();
        assert_eq!(names(reach.layer("Store", 0)), ["Mid", "Outer", "Store"]);
        assert_eq!(
            names(reach.layer("Store", 1)),
            ["Mid", "Outer", "Server", "Store", "st"]
        );
        assert_eq!(
            names(reach.layer("Store", 2)),
            ["App", "Mid", "Outer", "Server", "Store", "st"]
        );
        assert_eq!(
            names(reach.layer("Store", 5)),
            names(reach.layer("Store", 2))
        );
        assert_eq!(names(reach.layer("Other", 3)), ["Other"]);
    }

    #[test]
    fn a_receiver_calls_the_names_before_its_parentheses() {
        assert_eq!(called_names("openDB()"), ["openDB"]);
        assert_eq!(called_names("db.Open().Tx()"), ["Open", "Tx"]);
        assert!(called_names("s.db").is_empty());
    }

    #[test]
    fn only_go_files_with_a_type_have_rows() {
        let text = SourceText::Text("package x\n\nfunc f() {}\n".to_string());
        assert!(row_of(Language::Go, &text, &[]).is_none());
        assert!(row_of(Language::Rust, &text, &[]).is_none());
    }
}
