//! The calls on the caller's own class, or on what it inherits, that a sync
//! retries when the `extends` and `implements` edges such a call climbs
//! ([`codegraph_resolve::enclosing_members`]: Java, Scala, Python, TS/JS)
//! may move.
//!
//! A seed's change moves those edges in a few places, each read as the sync
//! will resolve it: a changed file's type, its references resolved over the
//! store the sync has written; an unchanged type whose edge led into a
//! changed file, that reference resolved again unless the type it led to is
//! still there under the same name; an unchanged type whose reference names
//! a type that came, went or was renamed, resolved again; and the types of a
//! dependent the sync re-resolves whole whose edges moved, every reference
//! to a supertype resolved again, in place of the edge its site held. Each is compared
//! with what it held before (the changed files' types as they were, the
//! edges into them that went with their old nodes). The types whose direct
//! supertypes differ, and the types below one at most as many edges as
//! their own walk climbs levels ([`enclosing_members::supertype_levels`]:
//! five for Python, whose walk also reads whether the types at its last
//! level have bases, four for the others), along the edges of either side
//! (so a head naming its base through an import alias is reached), are the
//! receivers. Each receiver's walk is read
//! before and after ([`enclosing_members::walk_order`]), and the calls made
//! in its declaration or in a type nested in it that may now answer
//! otherwise are retried at their sites, resolved or not, however many share
//! a name:
//!
//! - when its order (Python's) is formed on one side only, or its walk is cut
//!   at its budget on one side only, those named like a member of any of its
//!   supertypes on either side;
//! - else those named like a member of a supertype in the part of the walk
//!   that differs, past what both sides start with alike and before what
//!   they end with alike;
//! - and, for Java and Scala, every call when it is cut on one side only or
//!   has resolved supertypes on one side only: a bare call goes on to the
//!   class it is nested in only past a supertype, and within the budget.
//!
//! The work is the receivers' calls of those names. A file whose sites are
//! more than half of its references is re-resolved whole instead. The
//! references of an unchanged file are its stored ones while they stand in
//! for its extraction, else its extraction's, as the sync reads them.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use anyhow::Result;
use codegraph_core::types::{Edge, EdgeKind, Node, UnresolvedRef};
use codegraph_resolve::ReferenceResolver;
use codegraph_resolve::context::StoreResolutionContext;
use codegraph_resolve::enclosing_members::{self, MOST_SUPERTYPE_LEVELS, WalkOrder};
use codegraph_store::Store;
use codegraph_store::queries::{FileReferenceSite, ReferenceSite};

use super::{ClassHeadChanges, is_edge_owner, is_walked_member};

/// The edges a walk climbs.
const SUPERTYPE_KINDS: [EdgeKind; 2] = [EdgeKind::Extends, EdgeKind::Implements];

/// A type as a walk reads its members: its file, qualified name and kind. A
/// type that moved to another line is the same type.
type Identity = (String, String, &'static str);

fn identity(node: &Node) -> Identity {
    (
        node.file_path.clone(),
        node.qualified_name.clone(),
        node.kind.as_str(),
    )
}

/// Whether `node` is a type whose calls the walk reads.
fn is_walked_type(node: &Node) -> bool {
    enclosing_members::walks_language(node.language) && is_edge_owner(node)
}

/// The qualified name of what declares `name` in `qualified_name`
/// (`Owner::name`).
fn owner_of<'q>(qualified_name: &'q str, name: &str) -> Option<&'q str> {
    let cut = qualified_name.len().checked_sub(name.len() + 2)?;
    (cut > 0
        && qualified_name.is_char_boundary(cut)
        && qualified_name[cut..].strip_prefix("::") == Some(name))
    .then(|| &qualified_name[..cut])
}

/// A changed file's type as it was before the change.
#[derive(Debug)]
struct OldType {
    node: Arc<Node>,
    /// Its `extends` and `implements` edges.
    supertypes: Vec<Edge>,
    /// The names of what it declares.
    members: Arc<BTreeSet<String>>,
}

/// The changed files' types as they were before the change, which a walk
/// read: they went with the old nodes.
#[derive(Debug, Default)]
pub(super) struct OldTypes {
    types: HashMap<String, OldType>,
    /// The `extends` and `implements` edges into them.
    incoming: Vec<Edge>,
}

impl OldTypes {
    /// The `extends` and `implements` edges into the changed files' old
    /// types.
    pub(super) fn incoming(&self) -> &[Edge] {
        &self.incoming
    }

    /// Note `old_nodes`, a changed file's nodes before the change, their
    /// edges still in the store.
    pub(super) fn note(&mut self, store: &Store, old_nodes: &[Node]) -> Result<()> {
        let types: Vec<&Node> = old_nodes
            .iter()
            .filter(|node| is_walked_type(node))
            .collect();
        if types.is_empty() {
            return Ok(());
        }
        let mut members: HashMap<&str, BTreeSet<String>> = HashMap::new();
        for node in old_nodes {
            if is_walked_member(node.kind)
                && let Some(owner) = owner_of(&node.qualified_name, &node.name)
            {
                members.entry(owner).or_default().insert(node.name.clone());
            }
        }
        let ids: Vec<String> = types.iter().map(|node| node.id.clone()).collect();
        let mut out: HashMap<String, Vec<Edge>> = HashMap::new();
        for kind in SUPERTYPE_KINDS {
            for edge in store.edges_by_sources_kind(&ids, kind)? {
                out.entry(edge.source.clone()).or_default().push(edge);
            }
            self.incoming
                .extend(store.edges_by_targets_kind(&ids, kind)?);
        }
        for node in types {
            self.types.insert(
                node.id.clone(),
                OldType {
                    node: Arc::new(node.clone()),
                    supertypes: out.remove(&node.id).unwrap_or_default(),
                    members: Arc::new(
                        members
                            .get(node.qualified_name.as_str())
                            .cloned()
                            .unwrap_or_default(),
                    ),
                },
            );
        }
        Ok(())
    }
}

/// Supertype lists, in the order a walk reads them.
type Supertypes = Arc<Vec<Arc<Node>>>;

/// The type graph before and after the change, read as the sync will
/// resolve it, each list read once.
struct Model<'a> {
    store: &'a Store,
    changes: &'a ClassHeadChanges,
    resolver: &'a ReferenceResolver,
    context: OnceCell<StoreResolutionContext<'a>>,
    /// Unchanged types' references to their supertypes that the sync
    /// resolves again.
    again: HashMap<String, Vec<UnresolvedRef>>,
    /// The edges into a changed file's old types that lead to the same type
    /// after, by source.
    kept: HashMap<String, Vec<Edge>>,
    /// The edges into the changed files' old types, by source.
    incoming_from: HashMap<String, Vec<Edge>>,
    nodes: RefCell<HashMap<String, Option<Arc<Node>>>>,
    before: RefCell<HashMap<String, Supertypes>>,
    after: RefCell<HashMap<String, Supertypes>>,
    changed_refs: RefCell<HashMap<String, Arc<Vec<UnresolvedRef>>>>,
    members: RefCell<HashMap<String, Arc<BTreeSet<String>>>>,
    /// The first store error a read inside a walk met.
    error: RefCell<Option<anyhow::Error>>,
}

impl<'a> Model<'a> {
    /// `result`'s value; an error is kept for [`Self::check`] and reads as
    /// the default.
    fn kept_error<T: Default>(&self, result: rusqlite::Result<T>) -> T {
        result.unwrap_or_else(|error| {
            self.error.borrow_mut().get_or_insert(error.into());
            T::default()
        })
    }

    fn check(&self) -> Result<()> {
        match self.error.borrow_mut().take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn is_changed(&self, path: &str) -> bool {
        self.changes.changes.contains_key(path)
    }

    /// The node `id` in the store, as it is after the change.
    fn node(&self, id: &str) -> Option<Arc<Node>> {
        if let Some(found) = self.nodes.borrow().get(id) {
            return found.clone();
        }
        let found = self.kept_error(self.store.node_by_id(id)).map(Arc::new);
        self.nodes
            .borrow_mut()
            .insert(id.to_string(), found.clone());
        found
    }

    /// The node `id` before the change: a changed file's old type, else the
    /// store's.
    fn node_before(&self, id: &str) -> Option<Arc<Node>> {
        match self.changes.old_types.types.get(id) {
            Some(old) => Some(Arc::clone(&old.node)),
            None => self.node(id),
        }
    }

    fn stored_edges(&self, id: &str) -> Vec<Edge> {
        let mut edges = Vec::new();
        for kind in SUPERTYPE_KINDS {
            edges.extend(self.kept_error(self.store.edges_by_source_kind(id, Some(kind))));
        }
        edges
    }

    fn resolve(&self, reference: &UnresolvedRef) -> Vec<String> {
        let context = self
            .context
            .get_or_init(|| self.resolver.store_context(self.store));
        self.resolver.targets_of(reference, context)
    }

    /// The new references of the changed file `path`.
    fn changed_refs(&self, path: &str) -> Arc<Vec<UnresolvedRef>> {
        if let Some(refs) = self.changed_refs.borrow().get(path) {
            return Arc::clone(refs);
        }
        let refs = Arc::new(
            self.kept_error(
                self.store
                    .unresolved_refs_by_files(std::slice::from_ref(&path.to_string())),
            ),
        );
        self.changed_refs
            .borrow_mut()
            .insert(path.to_string(), Arc::clone(&refs));
        refs
    }

    /// Each edge's target, in the order the clauses write them (the store
    /// context's), each edge once.
    fn ordered(
        &self,
        mut edges: Vec<(Option<i64>, Option<i64>, String, &'static str)>,
        lookup: impl Fn(&str) -> Option<Arc<Node>>,
    ) -> Supertypes {
        edges.sort();
        edges.dedup();
        Arc::new(
            edges
                .iter()
                .filter_map(|(_, _, target, _)| lookup(target))
                .collect(),
        )
    }

    /// `id`'s supertypes before the change.
    fn before(&self, id: &str) -> Supertypes {
        if let Some(found) = self.before.borrow().get(id) {
            return Arc::clone(found);
        }
        let edges: Vec<Edge> = match self.changes.old_types.types.get(id) {
            Some(old) => old.supertypes.clone(),
            None => match self.node(id) {
                Some(node) if !self.is_changed(&node.file_path) => {
                    let mut edges = self.stored_edges(id);
                    edges.extend(self.incoming_from.get(id).into_iter().flatten().cloned());
                    edges
                }
                _ => Vec::new(),
            },
        };
        let found = self.ordered(
            edges
                .into_iter()
                .map(|edge| (edge.line, edge.col, edge.target, edge.kind.as_str()))
                .collect(),
            |target| self.node_before(target),
        );
        self.before
            .borrow_mut()
            .insert(id.to_string(), Arc::clone(&found));
        found
    }

    /// `id`'s supertypes after the change.
    fn after(&self, id: &str) -> Supertypes {
        if let Some(found) = self.after.borrow().get(id) {
            return Arc::clone(found);
        }
        let mut edges: Vec<(Option<i64>, Option<i64>, String, &'static str)> = Vec::new();
        let resolved =
            |reference: &UnresolvedRef,
             edges: &mut Vec<(Option<i64>, Option<i64>, String, &'static str)>| {
                for target in self.resolve(reference) {
                    edges.push((
                        Some(reference.line),
                        Some(reference.col),
                        target,
                        reference.reference_kind.as_str(),
                    ));
                }
            };
        match self.node(id) {
            Some(node) if self.is_changed(&node.file_path) => {
                for reference in self.changed_refs(&node.file_path).iter() {
                    if reference.from_node_id == id
                        && SUPERTYPE_KINDS.contains(&reference.reference_kind)
                    {
                        resolved(reference, &mut edges);
                    }
                }
            }
            Some(_) => {
                let again = self.again.get(id);
                let sites: HashSet<(i64, i64)> = again
                    .into_iter()
                    .flatten()
                    .map(|reference| (reference.line, reference.col))
                    .collect();
                for edge in self.stored_edges(id) {
                    let at = edge.line.zip(edge.col);
                    if !at.is_some_and(|at| sites.contains(&at)) {
                        edges.push((edge.line, edge.col, edge.target, edge.kind.as_str()));
                    }
                }
                for reference in again.into_iter().flatten() {
                    resolved(reference, &mut edges);
                }
                // A kept edge's reference resolved again (its dependent is
                // re-resolved whole) answers for its site instead.
                for edge in self.kept.get(id).into_iter().flatten() {
                    let at = edge.line.zip(edge.col);
                    if !at.is_some_and(|at| sites.contains(&at)) {
                        edges.push((edge.line, edge.col, edge.target.clone(), edge.kind.as_str()));
                    }
                }
            }
            None => {}
        }
        let found = self.ordered(edges, |target| self.node(target));
        self.after
            .borrow_mut()
            .insert(id.to_string(), Arc::clone(&found));
        found
    }

    /// The names of what `node` declares, before the change when `old` and
    /// it is a changed file's old type.
    fn members(&self, node: &Node, old: bool) -> Arc<BTreeSet<String>> {
        if old && let Some(old) = self.changes.old_types.types.get(&node.id) {
            return Arc::clone(&old.members);
        }
        if let Some(found) = self.members.borrow().get(&node.id) {
            return Arc::clone(found);
        }
        let found: BTreeSet<String> = self
            .kept_error(
                self.store
                    .nodes_with_qualified_prefix(&format!("{}::", node.qualified_name)),
            )
            .into_iter()
            .filter(|member| {
                member.file_path == node.file_path
                    && is_walked_member(member.kind)
                    && owner_of(&member.qualified_name, &member.name)
                        == Some(node.qualified_name.as_str())
            })
            .map(|member| member.name)
            .collect();
        let found = Arc::new(found);
        self.members
            .borrow_mut()
            .insert(node.id.clone(), Arc::clone(&found));
        found
    }
}

/// What may move for the calls in a receiver: the supertypes whose members'
/// names they may now reach otherwise, each read before (`true`) or after,
/// and whether every call does (a Java or Scala bare call).
struct Moves {
    types: Vec<(Arc<Node>, bool)>,
    every_call: bool,
}

/// How the walk of a type of a language whose bare calls walk (`bare`)
/// moves from `before` to `after`.
fn moves(before: &WalkOrder, after: &WalkOrder, bare: bool) -> Option<Moves> {
    let read = |order: &WalkOrder| -> Vec<Identity> {
        order.supertypes.iter().map(|node| identity(node)).collect()
    };
    let (was, now) = (read(before), read(after));
    if was == now
        && before.cut == after.cut
        && before.stopped == after.stopped
        && before.has_direct == after.has_direct
    {
        return None;
    }
    // No call is answered through the supertypes on either side.
    if before.stopped && after.stopped {
        return None;
    }
    let side = |order: &WalkOrder, range: std::ops::Range<usize>, old: bool| {
        order.supertypes[range]
            .iter()
            .map(move |node| (Arc::clone(node), old))
            .collect::<Vec<_>>()
    };
    let mut every_call = bare && before.has_direct != after.has_direct;
    let types = if before.stopped != after.stopped || before.cut != after.cut {
        every_call |= bare && before.cut != after.cut;
        let mut types = side(before, 0..was.len(), true);
        types.extend(side(after, 0..now.len(), false));
        types
    } else {
        let prefix = was.iter().zip(&now).take_while(|(a, b)| a == b).count();
        let room = was.len().min(now.len()) - prefix;
        let suffix = was
            .iter()
            .rev()
            .zip(now.iter().rev())
            .take(room)
            .take_while(|(a, b)| a == b)
            .count();
        let mut types = side(before, prefix..was.len() - suffix, true);
        types.extend(side(after, prefix..now.len() - suffix, false));
        types
    };
    Some(Moves { types, every_call })
}

/// The references of unchanged files, as the sync reads them: the stored
/// ones while they stand in for the files' extractions, else each file's
/// extraction (`refs_of`), read once.
struct RefSource<'a> {
    store: &'a Store,
    stored: bool,
    refs_of: &'a dyn Fn(&str) -> Result<Option<Vec<UnresolvedRef>>>,
    files: RefCell<HashMap<String, Option<Arc<Vec<UnresolvedRef>>>>>,
}

impl RefSource<'_> {
    /// Every reference of `path`, `None` for a file gone or unreadable.
    fn of_file(&self, path: &str) -> Result<Option<Arc<Vec<UnresolvedRef>>>> {
        if let Some(found) = self.files.borrow().get(path) {
            return Ok(found.clone());
        }
        let found = (self.refs_of)(path)?.map(Arc::new);
        self.files
            .borrow_mut()
            .insert(path.to_string(), found.clone());
        Ok(found)
    }

    /// The references to supertypes at `sites`, of the files `file_of`
    /// gives their sources.
    fn supertypes_at(
        &self,
        sites: &BTreeSet<ReferenceSite>,
        file_of: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Vec<UnresolvedRef>> {
        if self.stored {
            return Ok(self
                .store
                .stored_refs_at_sites(sites)?
                .into_iter()
                .filter(|reference| SUPERTYPE_KINDS.contains(&reference.reference_kind))
                .collect());
        }
        let mut by_file: BTreeMap<String, HashSet<(&str, i64, i64)>> = BTreeMap::new();
        for site in sites {
            if let Some(file) = file_of(&site.from_node_id) {
                by_file.entry(file).or_default().insert((
                    site.from_node_id.as_str(),
                    site.line,
                    site.col,
                ));
            }
        }
        let mut out = Vec::new();
        for (file, wanted) in by_file {
            for reference in self.of_file(&file)?.iter().flat_map(|refs| refs.iter()) {
                if SUPERTYPE_KINDS.contains(&reference.reference_kind)
                    && wanted.contains(&(
                        reference.from_node_id.as_str(),
                        reference.line,
                        reference.col,
                    ))
                {
                    out.push(reference.clone());
                }
            }
        }
        Ok(out)
    }

    /// The references to supertypes the declarations `ids` make, in the
    /// files `files`.
    fn supertypes_of(
        &self,
        ids: &[String],
        files: &BTreeSet<String>,
    ) -> Result<Vec<UnresolvedRef>> {
        if self.stored {
            return Ok(self
                .store
                .stored_refs_from_nodes_of_kinds(ids, &SUPERTYPE_KINDS)?);
        }
        let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut out = Vec::new();
        for file in files {
            for reference in self.of_file(file)?.iter().flat_map(|refs| refs.iter()) {
                if SUPERTYPE_KINDS.contains(&reference.reference_kind)
                    && ids.contains(reference.from_node_id.as_str())
                {
                    out.push(reference.clone());
                }
            }
        }
        Ok(out)
    }

    /// The sites of the calls `scope`, nodes of `file`, make: those named in
    /// `names`, or every one. `None` for a file whose references cannot be
    /// read, which goes whole.
    fn call_sites(
        &self,
        file: &str,
        scope: &[String],
        names: Option<&[String]>,
    ) -> Result<Option<Vec<FileReferenceSite>>> {
        if self.stored {
            return Ok(Some(self.store.stored_call_sites_from_nodes(scope, names)?));
        }
        let Some(refs) = self.of_file(file)? else {
            return Ok(None);
        };
        let scope: HashSet<&str> = scope.iter().map(String::as_str).collect();
        let names: Option<HashSet<&str>> =
            names.map(|names| names.iter().map(String::as_str).collect());
        Ok(Some(
            refs.iter()
                .filter(|reference| {
                    reference.reference_kind == EdgeKind::Calls
                        && scope.contains(reference.from_node_id.as_str())
                        && names
                            .as_ref()
                            .is_none_or(|names| names.contains(reference.reference_name.as_str()))
                })
                .map(|reference| FileReferenceSite {
                    file_path: file.to_string(),
                    site: Some(ReferenceSite {
                        from_node_id: reference.from_node_id.clone(),
                        line: reference.line,
                        col: reference.col,
                    }),
                })
                .collect(),
        ))
    }

    /// How many references `file` makes.
    fn count(&self, file: &str) -> Result<i64> {
        if self.stored {
            return Ok(self.store.stored_ref_count_by_file_path(file)?);
        }
        Ok(self
            .of_file(file)?
            .map_or(0, |refs| i64::try_from(refs.len()).unwrap_or(i64::MAX)))
    }
}

/// What [`walk_retry_sites`] reads besides the store and the changes.
pub(super) struct WalkInputs<'a> {
    pub(super) resolver: &'a ReferenceResolver,
    /// The files the sync did not re-extract.
    pub(super) unchanged: &'a dyn Fn(&str) -> bool,
    /// Whether the stored references stand in for the unchanged files'
    /// extractions.
    pub(super) stored_refs: bool,
    /// An unchanged file's references as the sync reads them.
    pub(super) refs_of: &'a dyn Fn(&str) -> Result<Option<Vec<UnresolvedRef>>>,
    /// The declarations, in dependents the sync re-resolves whole or at
    /// sites, of the types whose supertype edges moved, a seed's namesakes
    /// too.
    pub(super) moved: &'a [String],
    /// What the walks read of the changed files themselves, once a sync.
    pub(super) memo: &'a RefCell<WalkMemo>,
}

/// What the walks read of the changed files themselves: the same however
/// many times a sync compares its dependents (the store holds the changed
/// files' new nodes and every other edge throughout), so it is read once.
#[derive(Debug)]
struct ChangedPart {
    /// Whether the changed files held or hold no type a walk reads.
    empty: bool,
    /// The types whose supertypes the changed files may move: their own
    /// types, before and after, and the unchanged types whose references to
    /// their supertypes the sync resolves again.
    read: BTreeSet<String>,
    /// Those references.
    again: Vec<UnresolvedRef>,
    kept: HashMap<String, Vec<Edge>>,
    incoming_from: HashMap<String, Vec<Edge>>,
    /// Each edge after the change of a type of `read`, by supertype then
    /// type: how the types below one are reached.
    links: Vec<(String, String)>,
}

/// The changed files' part of the walks a sync reads once
/// ([`walk_retry_sites`]).
#[derive(Debug, Default)]
pub(super) struct WalkMemo {
    part: Option<ChangedPart>,
}

/// The changed files' part of the walks ([`ChangedPart`]); fills `model`'s
/// kept and incoming edges.
fn changed_part(
    changes: &ClassHeadChanges,
    unchanged: &dyn Fn(&str) -> bool,
    model: &mut Model<'_>,
    refs: &RefSource<'_>,
) -> Result<ChangedPart> {
    #[cfg(test)]
    tests::note_changed_part();
    let store = model.store;
    let old = &changes.old_types;
    // The changed files' types after the change.
    let mut new_types: Vec<Node> = Vec::new();
    for path in changes.changes.keys() {
        new_types.extend(
            store
                .nodes_by_file_path(path)?
                .into_iter()
                .filter(is_walked_type),
        );
    }
    if old.types.is_empty() && new_types.is_empty() {
        return Ok(ChangedPart {
            empty: true,
            read: BTreeSet::new(),
            again: Vec::new(),
            kept: HashMap::new(),
            incoming_from: HashMap::new(),
            links: Vec::new(),
        });
    }
    // The names of the types that came, went or were renamed: a reference
    // naming one may now lead elsewhere.
    let mut named: BTreeMap<&str, [BTreeSet<Identity>; 2]> = BTreeMap::new();
    for old in old.types.values() {
        named.entry(old.node.name.as_str()).or_default()[0].insert(identity(&old.node));
    }
    for node in &new_types {
        named.entry(node.name.as_str()).or_default()[1].insert(identity(node));
    }
    let moved_names: Vec<String> = named
        .into_iter()
        .filter(|(_, [was, now])| was != now)
        .map(|(name, _)| name.to_string())
        .collect();
    let moved_names_set: HashSet<&str> = moved_names.iter().map(String::as_str).collect();
    // The sites of unchanged types' references to their supertypes that the
    // sync resolves again.
    let mut again_sites: BTreeSet<ReferenceSite> = BTreeSet::new();
    let is_unchanged = |source: &str, model: &Model<'_>| {
        model
            .node(source)
            .is_some_and(|node| unchanged(&node.file_path) && !model.is_changed(&node.file_path))
    };
    for edge in &old.incoming {
        model
            .incoming_from
            .entry(edge.source.clone())
            .or_default()
            .push(edge.clone());
        let Some(was) = old.types.get(&edge.target) else {
            continue;
        };
        let same = model
            .node(&edge.target)
            .is_some_and(|now| identity(&now) == identity(&was.node));
        match (edge.line, edge.col) {
            (Some(line), Some(col))
                if !same || moved_names_set.contains(was.node.name.as_str()) =>
            {
                if is_unchanged(&edge.source, model) {
                    again_sites.insert(ReferenceSite {
                        from_node_id: edge.source.clone(),
                        line,
                        col,
                    });
                }
            }
            // Only an unchanged type's supertypes read the edges it keeps: a
            // changed file's type reads its new references, a removed one
            // nothing, so the source is not looked up for them.
            _ => model
                .kept
                .entry(edge.source.clone())
                .or_default()
                .push(edge.clone()),
        }
    }
    let mut again: Vec<UnresolvedRef> = Vec::new();
    if !moved_names.is_empty() {
        for reference in store.unresolved_refs_by_names(&moved_names)? {
            if SUPERTYPE_KINDS.contains(&reference.reference_kind)
                && enclosing_members::walks_language(reference.language)
                && unchanged(&reference.file_path)
                && !model.is_changed(&reference.file_path)
            {
                again.push(reference);
            }
        }
        for name in &moved_names {
            let ids: Vec<String> = store
                .nodes_by_name(name)?
                .into_iter()
                .filter(|node| !model.is_changed(&node.file_path))
                .map(|node| node.id)
                .collect();
            for kind in SUPERTYPE_KINDS {
                for edge in store.edges_by_targets_kind(&ids, kind)? {
                    if let (Some(line), Some(col)) = (edge.line, edge.col)
                        && is_unchanged(&edge.source, model)
                    {
                        again_sites.insert(ReferenceSite {
                            from_node_id: edge.source,
                            line,
                            col,
                        });
                    }
                }
            }
        }
    }
    again.extend(refs.supertypes_at(&again_sites, &|source| {
        model.node(source).map(|node| node.file_path.clone())
    })?);
    // A type that only keeps edges into a changed file's types is not read:
    // the edges it keeps lead to the same types, at the same sites, either
    // side.
    let mut read: BTreeSet<String> = BTreeSet::new();
    read.extend(new_types.iter().map(|node| node.id.clone()));
    read.extend(old.types.keys().cloned());
    read.extend(again.iter().map(|reference| reference.from_node_id.clone()));
    read.extend(again_sites.iter().map(|site| site.from_node_id.clone()));
    model.check()?;
    Ok(ChangedPart {
        empty: false,
        read,
        again,
        kept: model.kept.clone(),
        incoming_from: model.incoming_from.clone(),
        links: Vec::new(),
    })
}

/// The sites to retry for the calls on the caller's own class below the
/// types whose supertype edges this sync moves (see the module comment).
pub(super) fn walk_retry_sites(
    store: &Store,
    changes: &ClassHeadChanges,
    inputs: &WalkInputs<'_>,
) -> Result<Vec<FileReferenceSite>> {
    let unchanged = inputs.unchanged;
    let moved = inputs.moved;
    let old = &changes.old_types;
    let mut model = Model {
        store,
        changes,
        resolver: inputs.resolver,
        context: OnceCell::new(),
        again: HashMap::new(),
        kept: HashMap::new(),
        incoming_from: HashMap::new(),
        nodes: RefCell::new(HashMap::new()),
        before: RefCell::new(HashMap::new()),
        after: RefCell::new(HashMap::new()),
        changed_refs: RefCell::new(HashMap::new()),
        members: RefCell::new(HashMap::new()),
        error: RefCell::new(None),
    };
    let refs = RefSource {
        store,
        stored: inputs.stored_refs,
        refs_of: inputs.refs_of,
        files: RefCell::new(HashMap::new()),
    };
    let mut memo = inputs.memo.borrow_mut();
    // The first call reads the changed files' part; a later one, for the
    // dependents compared since, reads only the types they moved.
    let first = memo.part.is_none();
    if first {
        memo.part = Some(changed_part(changes, unchanged, &mut model, &refs)?);
    }
    let Some(part) = memo.part.as_mut() else {
        return Ok(Vec::new());
    };
    if part.empty && moved.is_empty() {
        return Ok(Vec::new());
    }
    if !first {
        model.kept.clone_from(&part.kept);
        model.incoming_from.clone_from(&part.incoming_from);
    }
    let mut again: Vec<UnresolvedRef> = part.again.clone();
    let moved_files: BTreeSet<String> = moved
        .iter()
        .filter_map(|id| model.node(id).map(|node| node.file_path.clone()))
        .collect();
    again.extend(refs.supertypes_of(moved, &moved_files)?);
    let mut seen_again: HashSet<(String, i64, i64, String)> = HashSet::new();
    for reference in again {
        if seen_again.insert((
            reference.from_node_id.clone(),
            reference.line,
            reference.col,
            reference.reference_name.clone(),
        )) {
            model
                .again
                .entry(reference.from_node_id.clone())
                .or_default()
                .push(reference);
        }
    }
    let model = model;
    // Every type whose supertypes this call may move, and those that do.
    let mut read: BTreeSet<String> = if first {
        part.read.clone()
    } else {
        BTreeSet::new()
    };
    read.extend(moved.iter().cloned());
    let identities =
        |list: &Supertypes| -> Vec<Identity> { list.iter().map(|node| identity(node)).collect() };
    let roots: Vec<String> = read
        .iter()
        .filter(|id| identities(&model.before(id)) != identities(&model.after(id)))
        .cloned()
        .collect();
    if first {
        part.links = part
            .read
            .iter()
            .flat_map(|id| {
                model
                    .after(id)
                    .iter()
                    .map(|supertype| (supertype.id.clone(), id.clone()))
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    model.check()?;
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    // The types below a root, along the edges of either side.
    let mut below: HashMap<String, Vec<String>> = HashMap::new();
    for edge in &old.incoming {
        below
            .entry(edge.target.clone())
            .or_default()
            .push(edge.source.clone());
    }
    for (id, was) in &old.types {
        for edge in &was.supertypes {
            below
                .entry(edge.target.clone())
                .or_default()
                .push(id.clone());
        }
    }
    for (supertype, id) in &part.links {
        below.entry(supertype.clone()).or_default().push(id.clone());
    }
    for id in moved {
        for supertype in model.after(id).iter() {
            below
                .entry(supertype.id.clone())
                .or_default()
                .push(id.clone());
        }
    }
    // Each receiver with how many edges below a root it is.
    let mut receivers: BTreeMap<String, usize> =
        roots.iter().map(|root| (root.clone(), 0)).collect();
    let mut frontier = roots;
    for depth in 1..=MOST_SUPERTYPE_LEVELS {
        let mut next = Vec::new();
        let mut reach = |source: String, next: &mut Vec<String>| {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                receivers.entry(source.clone())
            {
                entry.insert(depth);
                next.push(source);
            }
        };
        for kind in SUPERTYPE_KINDS {
            for edge in store.edges_by_targets_kind(&frontier, kind)? {
                reach(edge.source, &mut next);
            }
        }
        for id in &frontier {
            for source in below.get(id).into_iter().flatten() {
                reach(source.clone(), &mut next);
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    // Each receiver's calls that may move, by file.
    let mut sites: BTreeMap<String, BTreeSet<FileReferenceSite>> = BTreeMap::new();
    let mut whole: BTreeSet<String> = BTreeSet::new();
    for (id, &depth) in &receivers {
        let Some(node) = model.node(id) else {
            continue;
        };
        // A type further below than its walk climbs reads none of the moved
        // supertypes.
        if !is_walked_type(&node)
            || depth > enclosing_members::supertype_levels(node.language)
            || !unchanged(&node.file_path)
            || model.is_changed(&node.file_path)
        {
            continue;
        }
        let before = enclosing_members::walk_order(&node, &|id| model.before(id).to_vec());
        let after = enclosing_members::walk_order(&node, &|id| model.after(id).to_vec());
        let Some(moves) = moves(
            &before,
            &after,
            enclosing_members::walks_bare_calls(node.language),
        ) else {
            continue;
        };
        let names: Option<Vec<String>> = if moves.every_call {
            None
        } else {
            let mut names: BTreeSet<String> = BTreeSet::new();
            for (supertype, old) in &moves.types {
                names.extend(model.members(supertype, *old).iter().cloned());
                if supertype.language == codegraph_core::types::Language::Python {
                    super::attributes::extend_names(store, changes, supertype, *old, &mut names)?;
                }
            }
            if names.is_empty() {
                continue;
            }
            Some(names.into_iter().collect())
        };
        let mut scope: Vec<String> = vec![node.id.clone()];
        scope.extend(
            store
                .nodes_with_qualified_prefix(&format!("{}::", node.qualified_name))?
                .into_iter()
                .filter(|inner| inner.file_path == node.file_path)
                .map(|inner| inner.id),
        );
        match refs.call_sites(&node.file_path, &scope, names.as_deref())? {
            Some(found) => {
                for site in found {
                    sites
                        .entry(site.file_path.clone())
                        .or_default()
                        .insert(site);
                }
            }
            None => {
                whole.insert(node.file_path.clone());
            }
        }
    }
    model.check()?;
    let mut out: Vec<FileReferenceSite> = whole
        .iter()
        .map(|file_path| FileReferenceSite {
            file_path: file_path.clone(),
            site: None,
        })
        .collect();
    for (file_path, file_sites) in sites {
        if whole.contains(&file_path) {
            continue;
        }
        let count = i64::try_from(file_sites.len()).unwrap_or(i64::MAX);
        if count.saturating_mul(2) > refs.count(&file_path)? {
            out.push(FileReferenceSite {
                file_path,
                site: None,
            });
        } else {
            out.extend(file_sites);
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    thread_local! {
        /// How many times this thread read the changed files' part of the
        /// walks ([`walk_retry_sites`]).
        static CHANGED_PARTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(in crate::class_heads) fn note_changed_part() {
        CHANGED_PARTS.with(|parts| parts.set(parts.get() + 1));
    }

    /// The reads of the changed files' part since the last call.
    pub(in crate::class_heads) fn take_changed_parts() -> usize {
        CHANGED_PARTS.with(|parts| parts.replace(0))
    }

    fn order(names: &[&str]) -> WalkOrder {
        WalkOrder {
            supertypes: names
                .iter()
                .map(|name| {
                    Arc::new(Node {
                        id: format!("class:{name}"),
                        kind: codegraph_core::types::NodeKind::Class,
                        name: (*name).to_string(),
                        qualified_name: (*name).to_string(),
                        file_path: "a.py".to_string(),
                        language: codegraph_core::types::Language::Python,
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
                    })
                })
                .collect(),
            has_direct: !names.is_empty(),
            cut: false,
            stopped: false,
        }
    }

    fn names(moves: &Moves) -> Vec<(String, bool)> {
        moves
            .types
            .iter()
            .map(|(node, old)| (node.name.clone(), *old))
            .collect()
    }

    #[test]
    fn only_the_part_of_a_walk_that_differs_moves_its_calls() {
        // A base gained in the middle: the types after it are read later,
        // what both sides start and end with alike is not.
        let moved = moves(
            &order(&["A", "B", "C"]),
            &order(&["A", "X", "B", "C"]),
            false,
        )
        .unwrap();
        assert_eq!(names(&moved), [("X".to_string(), false)]);
        assert!(!moved.every_call);
        // Reordered: every type between the first and last alike.
        let moved = moves(
            &order(&["A", "B", "C", "D"]),
            &order(&["A", "C", "B", "D"]),
            false,
        )
        .unwrap();
        assert_eq!(
            names(&moved),
            [
                ("B".to_string(), true),
                ("C".to_string(), true),
                ("C".to_string(), false),
                ("B".to_string(), false)
            ]
        );
        // The same walk moves nothing.
        assert!(moves(&order(&["A", "B"]), &order(&["A", "B"]), true).is_none());
    }

    #[test]
    fn an_order_formed_or_cut_on_one_side_only_moves_every_supertypes_members() {
        let mut stopped = order(&["A", "B"]);
        stopped.stopped = true;
        let moved = moves(&order(&["A", "B"]), &stopped, false).unwrap();
        assert_eq!(moved.types.len(), 4);
        assert!(!moved.every_call);
        // Stopped on both sides: nothing is answered through them either way.
        let mut other = order(&["A"]);
        other.stopped = true;
        assert!(moves(&stopped, &other, false).is_none());
        // Cut on one side: a bare call may go on outward on the other.
        let mut cut = order(&["A", "B"]);
        cut.cut = true;
        let moved = moves(&order(&["A", "B"]), &cut, true).unwrap();
        assert_eq!(moved.types.len(), 4);
        assert!(moved.every_call);
    }

    #[test]
    fn supertypes_that_come_or_all_go_move_every_bare_call() {
        let moved = moves(&order(&[]), &order(&["A"]), true).unwrap();
        assert!(moved.every_call);
        assert_eq!(names(&moved), [("A".to_string(), false)]);
        let moved = moves(&order(&["A"]), &order(&[]), false).unwrap();
        assert!(!moved.every_call);
        assert_eq!(names(&moved), [("A".to_string(), true)]);
    }
}
