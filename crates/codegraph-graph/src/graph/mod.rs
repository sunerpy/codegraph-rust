//! Graph traversal over the store's resolved edge graph.
//!
//! Ports `upstream graph/traversal.ts` (`GraphTraverser`) and the
//! `findAllSymbols`/`getNodesByName` ambiguity path that `codegraph_node`
//! consumes (`upstream mcp/tools.ts:3220-3307`). Sync over rusqlite —
//! there is no async in this layer. Kept in its own module to avoid colliding
//! with the committed search `query` module (Task 21).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use codegraph_core::display::path_readings;
use codegraph_core::project_path::check_within_root;
use codegraph_core::types::{Edge, EdgeKind, Language, Node, NodeKind};
use codegraph_store::Store;
use serde::Serialize;

mod call_site_rows;

pub use call_site_rows::{
    CALL_SITES_SHOWN, CallSiteDirection, CallSiteRow, EdgeSite, call_site_lines, edge_site,
    format_call_site_lines,
};

/// The edge kinds `get_callers`, `get_callees` and `get_call_sites` read: a
/// call, a reference, an import, an instantiation and a navigation.
const CALL_EDGE_KINDS: [EdgeKind; 5] = [
    EdgeKind::Calls,
    EdgeKind::References,
    EdgeKind::Imports,
    EdgeKind::Instantiates,
    EdgeKind::Navigates,
];

// upstream graph/traversal.ts:506 — container kinds whose `contains`
// children are pulled into the impact set at the same depth as the container.
const CONTAINER_KINDS: [NodeKind; 8] = [
    NodeKind::Class,
    NodeKind::Interface,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::Trait,
    NodeKind::Protocol,
    NodeKind::Module,
    NodeKind::Enum,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Both,
}

#[derive(Debug, Clone)]
pub struct TraversalOptions {
    pub max_depth: Option<usize>,
    pub edge_kinds: Vec<EdgeKind>,
    pub node_kinds: Vec<NodeKind>,
    pub direction: Direction,
    pub limit: usize,
    pub include_start: bool,
}

impl Default for TraversalOptions {
    fn default() -> Self {
        Self {
            max_depth: None,
            edge_kinds: Vec::new(),
            node_kinds: Vec::new(),
            direction: Direction::Outgoing,
            limit: 1000,
            include_start: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Subgraph {
    pub nodes: HashMap<String, Node>,
    pub node_order: Vec<String>,
    pub edges: Vec<Edge>,
    pub roots: Vec<String>,
    /// The walk stopped at its [`ImpactBudget`]: there is more than it holds.
    pub truncated: bool,
}

impl Subgraph {
    fn empty() -> Self {
        Self {
            nodes: HashMap::new(),
            node_order: Vec::new(),
            edges: Vec::new(),
            roots: Vec::new(),
            truncated: false,
        }
    }

    fn set_node(&mut self, node: Node) {
        if !self.nodes.contains_key(&node.id) {
            self.node_order.push(node.id.clone());
        }
        self.nodes.insert(node.id.clone(), node);
    }

    pub fn ordered_nodes(&self) -> Vec<&Node> {
        self.node_order
            .iter()
            .filter_map(|id| self.nodes.get(id))
            .collect()
    }
}

/// The safety budget of an impact walk (upstream `DEFAULT_IMPACT_MAX_NODES`
/// and `DEFAULT_IMPACT_MAX_EDGES`, #3125): past it the walk adds no symbol
/// or edge and marks the answer truncated, so one high-fan-in symbol cannot
/// make a single request walk the whole graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImpactBudget {
    /// Symbols the answer holds at most, the one asked about included.
    pub max_nodes: usize,
    /// Edges the answer holds at most.
    pub max_edges: usize,
}

impl ImpactBudget {
    /// 10,000 symbols and 50,000 edges, upstream's defaults. Not configurable.
    pub const DEFAULT: Self = Self {
        max_nodes: 10_000,
        max_edges: 50_000,
    };
}

impl Default for ImpactBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The state of one impact walk.
struct ImpactWalk {
    max_depth: usize,
    budget: ImpactBudget,
    visited: HashMap<String, usize>,
    expanded: HashSet<String>,
    truncated: bool,
}

impl ImpactWalk {
    /// Keep of `edges` only as many as the edge budget has room for beside
    /// the `held` edges already in the answer; marks the walk truncated when
    /// that cuts any.
    fn cap_edges(&mut self, edges: &mut Vec<Edge>, held: usize) {
        let room = self.budget.max_edges.saturating_sub(held);
        if edges.len() > room {
            self.truncated = true;
            edges.truncate(room);
        }
    }
}

/// Order `edges` by kind, then the far end `end` names, then line and
/// column, so a walk that stops at its budget keeps the same edges whatever
/// order the store returned them in (upstream reads them `ORDER BY kind,
/// source, line, col`).
fn sort_edges_by(edges: &mut [Edge], end: impl Fn(&Edge) -> &str) {
    edges.sort_by(|a, b| {
        a.kind
            .as_str()
            .cmp(b.kind.as_str())
            .then_with(|| end(a).cmp(end(b)))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.col.cmp(&b.col))
    });
}

#[derive(Debug, Clone)]
pub struct NodeEdge {
    pub node: Node,
    pub edge: Edge,
}

#[derive(Debug, Clone)]
pub struct PathStep {
    pub node: Node,
    pub edge: Option<Edge>,
}

/// Queue accounting for one [`GraphTraverser::find_path_instrumented`] BFS
/// (#1359). `enqueued` counts pushes, so a work item enqueued more than once is
/// directly observable from a test; `duplicate_dequeues` counts items that were
/// already `visited` when popped, i.e. wasted pushes that survived to the front
/// of the queue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct PathSearchStats {
    pub enqueued: usize,
    pub dequeued: usize,
    pub duplicate_dequeues: usize,
}

/// Sentinel-prefix that L3's `godot_script` resolver stamps onto the
/// `reference_name` of a computed (statically-unconfirmable) Godot call-site.
/// Mirrors `codegraph_resolve::frameworks::godot_script::DYNAMIC_PREFIX`;
/// duplicated here because `codegraph-graph` does not depend on the resolve
/// crate, and a single source-level constant cannot be shared without that dep.
const GODOT_DYNAMIC_PREFIX: &str = "godot:dynamic:";

/// Honesty signal for the caller/dead-code surfaces: whether a symbol with no
/// static caller is nonetheless reached through a Godot dynamic/structural link,
/// plus the computed call-sites it owns that cannot be statically confirmed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GodotDynamicReach {
    /// Reasons the symbol is reachable at runtime despite zero static callers.
    /// Empty when no Godot link targets the symbol.
    pub reached_by: Vec<GodotReach>,
    /// `godot:dynamic:` sentinel reference names ORIGINATING from this symbol —
    /// computed call-sites whose target the static analysis cannot pin down.
    pub dynamic_unresolved: Vec<String>,
}

/// One way a symbol is reached through a Godot runtime link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GodotReach {
    /// A `.tscn`/`.tres`/`project.godot` reference name-matched the symbol.
    SceneOrResourceLink,
    /// The symbol's file is the script bound to an autoload singleton.
    Autoload,
}

impl GodotDynamicReach {
    pub fn is_dynamically_reachable(&self) -> bool {
        !self.reached_by.is_empty()
    }

    pub fn has_any_signal(&self) -> bool {
        !self.reached_by.is_empty() || !self.dynamic_unresolved.is_empty()
    }
}

/// A Godot `.tres`/`.tscn` resource file no indexed reference names. Keyed on
/// the repo-relative path (resource files have no `file:` graph node — orphan
/// accounting is by path, per the B0 probe finding).
///
/// `reason`/`confidence`/`note` are static, CLI-only fields (never persisted,
/// golden-neutral): `confidence` is `"low"` for Godot resource/scene files
/// (inbound refs can be data-driven and unseen by static analysis), `"high"`
/// otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrphanResource {
    pub file_path: String,
    pub reason: String,
    pub confidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A path-shaped Godot reference whose target is missing on disk under the
/// project root and is not an excluded (`.godot/`/`addons/`/`godot:dynamic:`) ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DanglingRef {
    pub from_file: String,
    pub target_path: String,
    pub line: i64,
    pub kind: String,
}

/// The reverse-dependency view for one changed resource/script path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceImpact {
    pub changed: String,
    pub affected: Vec<AffectedRef>,
}

/// One referencing site (source file + line + the graph edge kind that links it).
///
/// `target` echoes `ResourceImpact.changed` onto every row. `edge_subkind` is the
/// finer structural extraction label (Godot only; `None` otherwise).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AffectedRef {
    pub from_file: String,
    pub line: i64,
    pub edge_kind: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge_subkind: Option<String>,
}

/// One level of a type hierarchy walk: the hierarchy edges still to visit
/// from a type, in edge order, and the rows of the types at their other ends.
type TypeRelatives = (std::vec::IntoIter<Edge>, HashMap<String, Node>);

pub struct GraphTraverser<'store> {
    store: &'store Store,
}

impl<'store> GraphTraverser<'store> {
    pub fn new(store: &'store Store) -> Self {
        Self { store }
    }

    /// Ports `traverseBFS` from `upstream graph/traversal.ts:48-120`.
    /// Cycle-safe via the `visited` set; honours `max_depth`/`limit`; orders the
    /// frontier structural-edges-first (`contains` < `calls` < other) so internal
    /// structure is discovered before fanning out to references.
    pub fn traverse_bfs(
        &self,
        start_id: &str,
        options: &TraversalOptions,
    ) -> rusqlite::Result<Subgraph> {
        let Some(start_node) = self.store.node_by_id(start_id)? else {
            return Ok(Subgraph::empty());
        };

        let mut graph = Subgraph::empty();
        let mut visited: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<(Node, Option<Edge>, usize)> = VecDeque::new();
        queue.push_back((start_node.clone(), None, 0));

        if options.include_start {
            graph.set_node(start_node);
        }

        while let Some((node, edge, depth)) = queue.pop_front() {
            if graph.nodes.len() >= options.limit {
                break;
            }
            if visited.contains(&node.id) {
                continue;
            }
            visited.insert(node.id.clone());

            if let Some(edge) = edge {
                graph.edges.push(edge);
            }

            if depth_reached(depth, options.max_depth) {
                continue;
            }

            let mut adjacent =
                self.adjacent_edges(&node.id, options.direction, &options.edge_kinds)?;
            adjacent.sort_by_key(structural_priority);

            let want_ids = unvisited_neighbor_ids(&adjacent, &node.id, &visited);
            let neighbor_nodes = self.store.nodes_by_ids(&want_ids)?;

            for adj_edge in &adjacent {
                // #1089/#1090: enforce the hard node cap PER INSERTION so a
                // high-fan-out symbol whose neighbors are added in one batch can
                // never push the subgraph past `options.limit`. Checked before
                // each `set_node`, on the deterministic `structural_priority`
                // frontier order, so the truncation point is stable.
                if graph.nodes.len() >= options.limit {
                    break;
                }
                let next_id = neighbor_id(adj_edge, &node.id);
                if visited.contains(next_id) {
                    continue;
                }
                let Some(next_node) = neighbor_nodes.get(next_id) else {
                    continue;
                };
                if !options.node_kinds.is_empty() && !options.node_kinds.contains(&next_node.kind) {
                    continue;
                }
                graph.set_node(next_node.clone());
                queue.push_back((next_node.clone(), Some(adj_edge.clone()), depth + 1));
            }
        }

        graph.roots = vec![start_id.to_string()];
        Ok(graph)
    }

    /// Ports `traverseDFS` from `upstream graph/traversal.ts:129-199`.
    pub fn traverse_dfs(
        &self,
        start_id: &str,
        options: &TraversalOptions,
    ) -> rusqlite::Result<Subgraph> {
        let Some(start_node) = self.store.node_by_id(start_id)? else {
            return Ok(Subgraph::empty());
        };

        let mut graph = Subgraph::empty();
        let mut visited: HashSet<String> = HashSet::new();

        if options.include_start {
            graph.set_node(start_node.clone());
        }

        self.dfs_recursive(&start_node, 0, options, &mut graph, &mut visited)?;
        graph.roots = vec![start_id.to_string()];
        Ok(graph)
    }

    fn dfs_recursive(
        &self,
        node: &Node,
        depth: usize,
        options: &TraversalOptions,
        graph: &mut Subgraph,
        visited: &mut HashSet<String>,
    ) -> rusqlite::Result<()> {
        if visited.contains(&node.id)
            || graph.nodes.len() >= options.limit
            || depth_reached(depth, options.max_depth)
        {
            return Ok(());
        }
        visited.insert(node.id.clone());

        let adjacent = self.adjacent_edges(&node.id, options.direction, &options.edge_kinds)?;
        let want_ids = unvisited_neighbor_ids(&adjacent, &node.id, visited);
        let neighbor_nodes = self.store.nodes_by_ids(&want_ids)?;

        for edge in &adjacent {
            // #1089/#1090: enforce the hard node cap PER INSERTION (mirror of the
            // BFS fix) so a high-fan-out node cannot overshoot `options.limit`.
            if graph.nodes.len() >= options.limit {
                break;
            }
            let next_id = neighbor_id(edge, &node.id);
            if visited.contains(next_id) {
                continue;
            }
            let Some(next_node) = neighbor_nodes.get(next_id) else {
                continue;
            };
            if !options.node_kinds.is_empty() && !options.node_kinds.contains(&next_node.kind) {
                continue;
            }
            graph.set_node(next_node.clone());
            graph.edges.push(edge.clone());
            self.dfs_recursive(next_node, depth + 1, options, graph, visited)?;
        }
        Ok(())
    }

    fn adjacent_edges(
        &self,
        node_id: &str,
        direction: Direction,
        edge_kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        match direction {
            Direction::Outgoing => self.outgoing_edges(node_id, edge_kinds),
            Direction::Incoming => self.incoming_edges(node_id, edge_kinds),
            Direction::Both => {
                let mut outgoing = self.outgoing_edges(node_id, edge_kinds)?;
                let incoming = self.incoming_edges(node_id, edge_kinds)?;
                outgoing.extend(incoming);
                Ok(outgoing)
            }
        }
    }

    /// Ports `getCallers` from `upstream graph/traversal.ts:230-266`.
    /// Incoming `calls`/`references`/`imports`/`instantiates` edges, recursive
    /// to `max_depth`, cycle-safe via `visited`.
    pub fn get_callers(&self, node_id: &str, max_depth: usize) -> rusqlite::Result<Vec<NodeEdge>> {
        let mut result = Vec::new();
        let mut visited = HashMap::new();
        let mut reported = HashSet::new();
        self.callers_recursive(
            node_id,
            max_depth,
            0,
            &mut result,
            &mut visited,
            &mut reported,
        )?;
        Ok(result)
    }

    fn callers_recursive(
        &self,
        node_id: &str,
        max_depth: usize,
        current_depth: usize,
        result: &mut Vec<NodeEdge>,
        visited: &mut HashMap<String, usize>,
        reported: &mut HashSet<(String, EdgeKind)>,
    ) -> rusqlite::Result<()> {
        if current_depth >= max_depth || !enter_at_depth(visited, node_id, current_depth) {
            return Ok(());
        }

        let incoming = self.incoming_edges_kinds(node_id, &CALL_EDGE_KINDS)?;
        if incoming.is_empty() {
            return Ok(());
        }

        let source_ids: Vec<String> = incoming.iter().map(|e| e.source.clone()).collect();
        let caller_nodes = self.store.nodes_by_ids(&source_ids)?;

        // #1087 vs #1088: report one NodeEdge per DISTINCT (caller, edge-kind) so
        // a caller linked by several kinds (Calls AND References) surfaces BOTH
        // (#1087), while repeated SAME-kind sites of one caller still collapse to
        // a single row (#1088) — across the whole walk, not per parent. `visited`
        // gates only the RECURSION: a caller is expanded again only when a
        // nearer path reaches it (#1974).
        for edge in incoming {
            if let Some(caller) = caller_nodes.get(&edge.source) {
                let caller_id = caller.id.clone();
                let next_depth = current_depth + 1;
                let recurse = nearer_than_before(visited, &caller_id, next_depth);
                if reported.insert((caller_id.clone(), edge.kind)) {
                    result.push(NodeEdge {
                        node: caller.clone(),
                        edge,
                    });
                }
                if recurse {
                    self.callers_recursive(
                        &caller_id, max_depth, next_depth, result, visited, reported,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// T8 (L6) honesty signal: does a Godot dynamic/structural link reach this
    /// symbol, and which `godot:dynamic:` sentinel sites does it own?
    ///
    /// Two reachability signals (either is sufficient):
    /// 1. an unresolved reference whose `reference_name` equals the symbol's
    ///    name AND originates from a `.tscn`/`.tres`/`project.godot` file — the
    ///    Godot engine wires the target at runtime (`[connection]` handler,
    ///    scene/resource script binding, group), so name-match is the honest
    ///    link the static graph cannot turn into an edge;
    /// 2. an autoload singleton (`project.godot` `Constant`) whose post-extract
    ///    `signature` (`autoload -> <path>`) names this symbol's file.
    ///
    /// The result is empty for any symbol with no such Godot link — so the
    /// caller/dead-code surfaces stay byte-unchanged for non-Godot projects.
    pub fn godot_dynamic_reachability(&self, node: &Node) -> rusqlite::Result<GodotDynamicReach> {
        Ok(self
            .godot_dynamic_reachability_of(std::slice::from_ref(node))?
            .pop()
            .unwrap_or_default())
    }

    /// [`Self::godot_dynamic_reachability`] of each of `nodes`, in order. Each
    /// signal is read once for all of them: the unresolved references named
    /// like any of the nodes, the autoload bindings, and the unresolved
    /// references made from the nodes themselves, so a name with hundreds of
    /// definitions costs three reads, not three per definition.
    pub fn godot_dynamic_reachability_of(
        &self,
        nodes: &[Node],
    ) -> rusqlite::Result<Vec<GodotDynamicReach>> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<String> = nodes.iter().map(|n| n.name.clone()).collect();
        let scene_linked: HashSet<String> = self
            .store
            .unresolved_refs_by_names(&names)?
            .into_iter()
            .filter(|r| r.language.is_godot_non_script_file())
            .map(|r| r.reference_name)
            .collect();
        let autoload_bindings: HashSet<String> = self
            .store
            .nodes_by_kind(NodeKind::Constant)?
            .into_iter()
            .filter(|n| n.language == Language::GodotProject)
            .filter_map(|n| n.signature)
            .collect();
        let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut dynamic: HashMap<String, Vec<String>> = HashMap::new();
        for reference in self.store.unresolved_refs_from_nodes(&ids)? {
            if reference.reference_name.starts_with(GODOT_DYNAMIC_PREFIX) {
                dynamic
                    .entry(reference.from_node_id)
                    .or_default()
                    .push(reference.reference_name);
            }
        }

        Ok(nodes
            .iter()
            .map(|node| {
                let mut reached_by = Vec::new();
                if scene_linked.contains(&node.name) {
                    reached_by.push(GodotReach::SceneOrResourceLink);
                }
                if autoload_bindings.contains(&format!("autoload -> {}", node.file_path)) {
                    reached_by.push(GodotReach::Autoload);
                }
                let mut dynamic_unresolved = dynamic.get(&node.id).cloned().unwrap_or_default();
                dynamic_unresolved.sort();
                dynamic_unresolved.dedup();
                GodotDynamicReach {
                    reached_by,
                    dynamic_unresolved,
                }
            })
            .collect())
    }

    /// Ports `getCallees` from `upstream graph/traversal.ts:275-310`.
    /// Outgoing `calls`/`references`/`imports`/`instantiates` edges, recursive
    /// to `max_depth`, cycle-safe via `visited`.
    pub fn get_callees(&self, node_id: &str, max_depth: usize) -> rusqlite::Result<Vec<NodeEdge>> {
        let mut result = Vec::new();
        let mut visited = HashMap::new();
        let mut reported = HashSet::new();
        self.callees_recursive(
            node_id,
            max_depth,
            0,
            &mut result,
            &mut visited,
            &mut reported,
        )?;
        Ok(result)
    }

    fn callees_recursive(
        &self,
        node_id: &str,
        max_depth: usize,
        current_depth: usize,
        result: &mut Vec<NodeEdge>,
        visited: &mut HashMap<String, usize>,
        reported: &mut HashSet<(String, EdgeKind)>,
    ) -> rusqlite::Result<()> {
        if current_depth >= max_depth || !enter_at_depth(visited, node_id, current_depth) {
            return Ok(());
        }

        let outgoing = self.outgoing_edges_kinds(node_id, &CALL_EDGE_KINDS)?;
        if outgoing.is_empty() {
            return Ok(());
        }

        let target_ids: Vec<String> = outgoing.iter().map(|e| e.target.clone()).collect();
        let callee_nodes = self.store.nodes_by_ids(&target_ids)?;

        // #1087 vs #1088: mirror of `callers_recursive` — one NodeEdge per
        // DISTINCT (callee, edge-kind) across the walk keeps multi-kind pairs
        // while collapsing repeated same-kind sites; `visited` gates only
        // recursion, by shallowest expansion depth (#1974).
        for edge in outgoing {
            if let Some(callee) = callee_nodes.get(&edge.target) {
                let callee_id = callee.id.clone();
                let next_depth = current_depth + 1;
                let recurse = nearer_than_before(visited, &callee_id, next_depth);
                if reported.insert((callee_id.clone(), edge.kind)) {
                    result.push(NodeEdge {
                        node: callee.clone(),
                        edge,
                    });
                }
                if recurse {
                    self.callees_recursive(
                        &callee_id, max_depth, next_depth, result, visited, reported,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Ports `getCallGraph` from `upstream graph/traversal.ts:319-350`.
    pub fn get_call_graph(&self, node_id: &str, depth: usize) -> rusqlite::Result<Subgraph> {
        let Some(focal) = self.store.node_by_id(node_id)? else {
            return Ok(Subgraph::empty());
        };

        let mut graph = Subgraph::empty();
        graph.set_node(focal);

        for entry in self.get_callers(node_id, depth)? {
            graph.set_node(entry.node);
            graph.edges.push(entry.edge);
        }
        for entry in self.get_callees(node_id, depth)? {
            graph.set_node(entry.node);
            graph.edges.push(entry.edge);
        }

        graph.roots = vec![node_id.to_string()];
        Ok(graph)
    }

    /// Ports `getTypeHierarchy` from `upstream graph/traversal.ts:495-522`
    /// (`461a5d87`): the node, its ancestors, then its descendants, each
    /// direction with its own visited set (`43a4f5b9`, #2833). One set for
    /// both, as before, held the node once the ancestor walk began, so the
    /// descendant walk returned before reading an edge.
    pub fn get_type_hierarchy(&self, node_id: &str) -> rusqlite::Result<Subgraph> {
        let Some(focal) = self.store.node_by_id(node_id)? else {
            return Ok(Subgraph::empty());
        };

        let mut graph = Subgraph::empty();
        graph.set_node(focal);

        self.type_relatives(node_id, true, &mut graph)?;
        self.type_relatives(node_id, false, &mut graph)?;

        graph.roots = vec![node_id.to_string()];
        Ok(graph)
    }

    /// One direction of [`Self::get_type_hierarchy`] (`getTypeAncestors` or
    /// `getTypeDescendants`), depth first in edge order: a type is kept, with
    /// the edge that reaches it, before its own relatives are read. The walk
    /// keeps a stack of the edges still to visit at each level rather than
    /// recursing, so a chain thousands of types deep runs on a small thread
    /// stack in the order upstream's recursion visits.
    fn type_relatives(
        &self,
        node_id: &str,
        ancestors: bool,
        graph: &mut Subgraph,
    ) -> rusqlite::Result<()> {
        let mut visited = HashSet::new();
        let mut stack = Vec::new();
        stack.extend(self.type_relatives_of(node_id, ancestors, &mut visited)?);
        while let Some((related, found)) = stack.last_mut() {
            let Some(edge) = related.next() else {
                stack.pop();
                continue;
            };
            let end = if ancestors {
                &edge.target
            } else {
                &edge.source
            };
            let Some(relative) = found.get(end) else {
                continue;
            };
            if graph.nodes.contains_key(&relative.id) {
                continue;
            }
            let relative = relative.clone();
            let next = relative.id.clone();
            graph.set_node(relative);
            graph.edges.push(edge);
            stack.extend(self.type_relatives_of(&next, ancestors, &mut visited)?);
        }
        Ok(())
    }

    /// The `extends` and `implements` edges of `node_id` in one direction,
    /// with the rows of the types at their other ends; `None` for a type
    /// already visited or with no such edge.
    fn type_relatives_of(
        &self,
        node_id: &str,
        ancestors: bool,
        visited: &mut HashSet<String>,
    ) -> rusqlite::Result<Option<TypeRelatives>> {
        if !visited.insert(node_id.to_string()) {
            return Ok(None);
        }
        let kinds = [EdgeKind::Extends, EdgeKind::Implements];
        let related = if ancestors {
            self.outgoing_edges_kinds(node_id, &kinds)?
        } else {
            self.incoming_edges_kinds(node_id, &kinds)?
        };
        if related.is_empty() {
            return Ok(None);
        }
        let ends: Vec<String> = related
            .iter()
            .map(|e| {
                if ancestors {
                    e.target.clone()
                } else {
                    e.source.clone()
                }
            })
            .collect();
        let found = self.store.nodes_by_ids(&ends)?;
        Ok(Some((related.into_iter(), found)))
    }

    /// Ports `findUsages` from `upstream graph/traversal.ts:440-455`.
    pub fn find_usages(&self, node_id: &str) -> rusqlite::Result<Vec<NodeEdge>> {
        let mut result = Vec::new();
        let incoming = self.incoming_edges(node_id, &[])?;
        if incoming.is_empty() {
            return Ok(result);
        }
        let sources = self.store.nodes_by_ids(
            &incoming
                .iter()
                .map(|e| e.source.clone())
                .collect::<Vec<_>>(),
        )?;
        for edge in incoming {
            if let Some(source) = sources.get(&edge.source) {
                result.push(NodeEdge {
                    node: source.clone(),
                    edge,
                });
            }
        }
        Ok(result)
    }

    /// Ports `getImpactRadius` from `upstream graph/traversal.ts:606-722` at
    /// v1.6.4. Transitive blast radius over INCOMING dependents (excluding
    /// `contains`, per #536); container symbols also pull their `contains`
    /// children in at the same depth. Cycle-safe via `visited`; bounded by
    /// `max_depth` and by [`ImpactBudget::DEFAULT`].
    pub fn get_impact_radius(&self, node_id: &str, max_depth: usize) -> rusqlite::Result<Subgraph> {
        self.get_impact_radius_within(node_id, max_depth, ImpactBudget::DEFAULT)
    }

    /// [`Self::get_impact_radius`] within `budget` (#3125, #3248). Only a new
    /// symbol or a newly recorded edge spends it; re-expanding a symbol from a
    /// nearer depth records nothing and is free. A dependent's incoming
    /// `contains` edges are dropped before the budget applies, so they never
    /// take a slot or cut the answer. Each read is ordered by kind, far end,
    /// line and column before it spends the budget, so the cut is the same
    /// for the same graph.
    pub fn get_impact_radius_within(
        &self,
        node_id: &str,
        max_depth: usize,
        budget: ImpactBudget,
    ) -> rusqlite::Result<Subgraph> {
        let Some(focal) = self.store.node_by_id(node_id)? else {
            return Ok(Subgraph::empty());
        };

        let mut graph = Subgraph::empty();
        let mut walk = ImpactWalk {
            max_depth,
            budget,
            visited: HashMap::new(),
            expanded: HashSet::new(),
            truncated: false,
        };
        graph.set_node(focal);

        self.impact_recursive(node_id, 0, &mut graph, &mut walk)?;

        graph.roots = vec![node_id.to_string()];
        graph.truncated = walk.truncated;
        Ok(graph)
    }

    fn impact_recursive(
        &self,
        node_id: &str,
        current_depth: usize,
        graph: &mut Subgraph,
        walk: &mut ImpactWalk,
    ) -> rusqlite::Result<()> {
        if current_depth >= walk.max_depth
            || !enter_at_depth(&mut walk.visited, node_id, current_depth)
        {
            return Ok(());
        }
        // A node re-expanded from a nearer depth re-reads the same edges;
        // record them on its first expansion only (#1974).
        let first_expansion = walk.expanded.insert(node_id.to_string());

        if let Some(focal) = self.store.node_by_id(node_id)?
            && CONTAINER_KINDS.contains(&focal.kind)
        {
            let mut contains = self.outgoing_edges_kinds(node_id, &[EdgeKind::Contains])?;
            sort_edges_by(&mut contains, |edge| &edge.target);
            if first_expansion {
                walk.cap_edges(&mut contains, graph.edges.len());
            }
            if !contains.is_empty() {
                let children = self.store.nodes_by_ids(
                    &contains
                        .iter()
                        .map(|e| e.target.clone())
                        .collect::<Vec<_>>(),
                )?;
                for edge in contains {
                    if let Some(child) = children.get(&edge.target)
                        && nearer_than_before(&walk.visited, &child.id, current_depth)
                    {
                        let child_id = child.id.clone();
                        if !graph.nodes.contains_key(&child_id) {
                            if graph.nodes.len() >= walk.budget.max_nodes
                                || graph.edges.len() >= walk.budget.max_edges
                            {
                                walk.truncated = true;
                                continue;
                            }
                            graph.set_node(child.clone());
                            graph.edges.push(edge);
                        }
                        // Children are part of the same symbol: same depth.
                        self.impact_recursive(&child_id, current_depth, graph, walk)?;
                    }
                }
            }
        }

        // Every dependent edge, then the budget (#3248): `contains` goes
        // before the budget applies.
        let mut incoming: Vec<Edge> = self
            .incoming_edges(node_id, &[])?
            .into_iter()
            .filter(|e| e.kind != EdgeKind::Contains)
            .collect();
        sort_edges_by(&mut incoming, |edge| &edge.source);
        if first_expansion {
            walk.cap_edges(&mut incoming, graph.edges.len());
        }
        if incoming.is_empty() {
            return Ok(());
        }
        let sources = self.store.nodes_by_ids(
            &incoming
                .iter()
                .map(|e| e.source.clone())
                .collect::<Vec<_>>(),
        )?;

        for edge in incoming {
            if let Some(source) = sources.get(&edge.source) {
                // #1086: the direct-dependency edge is recorded even when
                // `source` is already in the subgraph via another path — it is a
                // real dependency — but only on this node's first expansion, so
                // a re-expansion never repeats it. A source is walked again only
                // when this path reaches it nearer than before (#1974). A new
                // source and a new edge each need room in the budget.
                let source_id = source.id.clone();
                let next_depth = current_depth + 1;
                let known = graph.nodes.contains_key(&source_id);
                if !known && graph.nodes.len() >= walk.budget.max_nodes {
                    walk.truncated = true;
                    continue;
                }
                if first_expansion && graph.edges.len() >= walk.budget.max_edges {
                    walk.truncated = true;
                    continue;
                }
                if !known {
                    graph.set_node(source.clone());
                }
                if first_expansion {
                    graph.edges.push(edge);
                }
                if nearer_than_before(&walk.visited, &source_id, next_depth) {
                    self.impact_recursive(&source_id, next_depth, graph, walk)?;
                }
            }
        }
        Ok(())
    }

    /// Ports `findPath` from `upstream graph/traversal.ts:550-607`.
    /// BFS shortest path over outgoing edges; cycle-safe via `visited`.
    pub fn find_path(
        &self,
        from_id: &str,
        to_id: &str,
        edge_kinds: &[EdgeKind],
    ) -> rusqlite::Result<Option<Vec<PathStep>>> {
        Ok(self.find_path_instrumented(from_id, to_id, edge_kinds)?.0)
    }

    /// [`GraphTraverser::find_path`] plus the [`PathSearchStats`] its BFS
    /// accumulated (#1359).
    ///
    /// Enqueue counts are not observable from the returned path, so the
    /// enqueue-once guard cannot be regression-tested through `find_path`
    /// alone; this is the seam that makes it assertable instead of a log line
    /// someone has to read.
    pub fn find_path_instrumented(
        &self,
        from_id: &str,
        to_id: &str,
        edge_kinds: &[EdgeKind],
    ) -> rusqlite::Result<(Option<Vec<PathStep>>, PathSearchStats)> {
        let mut stats = PathSearchStats::default();
        let Some(from_node) = self.store.node_by_id(from_id)? else {
            return Ok((None, stats));
        };
        if self.store.node_by_id(to_id)?.is_none() {
            return Ok((None, stats));
        }

        let mut visited = HashSet::new();
        // #1359: `visited` is set at DEQUEUE, so it cannot stop a fan-in layer
        // from pushing the same target once per predecessor — up to k² entries
        // (each carrying a cloned path) for a k-wide layer into k shared
        // targets. `enqueued` is the separate enqueue-once guard, mirroring
        // `traverse_bfs`'s #1090 fix, and is seeded with the start node.
        let mut enqueued: HashSet<String> = HashSet::from([from_id.to_string()]);
        let mut queue: VecDeque<(String, Vec<PathStep>)> = VecDeque::new();
        queue.push_back((
            from_id.to_string(),
            vec![PathStep {
                node: from_node,
                edge: None,
            }],
        ));
        stats.enqueued += 1;

        while let Some((node_id, path)) = queue.pop_front() {
            stats.dequeued += 1;
            if node_id == to_id {
                return Ok((Some(path), stats));
            }
            if visited.contains(&node_id) {
                stats.duplicate_dequeues += 1;
                continue;
            }
            visited.insert(node_id.clone());

            let outgoing = self.outgoing_edges(&node_id, edge_kinds)?;
            if outgoing.is_empty() {
                continue;
            }
            let want_ids: Vec<String> = outgoing
                .iter()
                .map(|e| e.target.clone())
                .filter(|id| !visited.contains(id) && !enqueued.contains(id))
                .collect();
            let next_nodes = self.store.nodes_by_ids(&want_ids)?;

            for edge in outgoing {
                if !visited.contains(&edge.target)
                    && !enqueued.contains(&edge.target)
                    && let Some(next_node) = next_nodes.get(&edge.target)
                {
                    let mut next_path = path.clone();
                    next_path.push(PathStep {
                        node: next_node.clone(),
                        edge: Some(edge.clone()),
                    });
                    enqueued.insert(edge.target.clone());
                    queue.push_back((edge.target.clone(), next_path));
                    stats.enqueued += 1;
                }
            }
        }

        Ok((None, stats))
    }

    /// Ports `getAncestors` from `upstream graph/traversal.ts:615-645`.
    pub fn get_ancestors(&self, node_id: &str) -> rusqlite::Result<Vec<Node>> {
        let mut ancestors = Vec::new();
        let mut visited = HashSet::new();
        let mut current_id = node_id.to_string();

        loop {
            if visited.contains(&current_id) {
                break;
            }
            visited.insert(current_id.clone());

            let containing = self.incoming_edges_kinds(&current_id, &[EdgeKind::Contains])?;
            let Some(first_edge) = containing.into_iter().next() else {
                break;
            };
            match self.store.node_by_id(&first_edge.source)? {
                Some(parent) => {
                    current_id = parent.id.clone();
                    ancestors.push(parent);
                }
                None => break,
            }
        }

        Ok(ancestors)
    }

    /// Ports `findCircularDependencies` from
    /// `upstream graph/queries.ts:225-263`: DFS over the forward
    /// file-dependency graph (`dependency_file_paths` adjacency) with a
    /// `visited` set + `recursion_stack`; on revisiting a node already on the
    /// stack the cycle is sliced from `path` at the cycle start. Files are
    /// iterated in sorted order (the upstream uses SQLite `ORDER BY path`) so output is
    /// deterministic.
    pub fn find_circular_dependencies(&self) -> rusqlite::Result<Vec<Vec<String>>> {
        let mut files: Vec<String> = self
            .store
            .all_files()?
            .into_iter()
            .map(|f| f.path)
            .collect();
        files.sort();

        let mut cycles: Vec<Vec<String>> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut recursion_stack: HashSet<String> = HashSet::new();

        for file in &files {
            if !visited.contains(file) {
                self.cycle_dfs(
                    file,
                    &mut Vec::new(),
                    &mut visited,
                    &mut recursion_stack,
                    &mut cycles,
                )?;
            }
        }

        Ok(cycles)
    }

    fn cycle_dfs(
        &self,
        file_path: &str,
        path: &mut Vec<String>,
        visited: &mut HashSet<String>,
        recursion_stack: &mut HashSet<String>,
        cycles: &mut Vec<Vec<String>>,
    ) -> rusqlite::Result<()> {
        if recursion_stack.contains(file_path) {
            if let Some(cycle_start) = path.iter().position(|p| p == file_path) {
                cycles.push(path[cycle_start..].to_vec());
            }
            return Ok(());
        }
        if visited.contains(file_path) {
            return Ok(());
        }

        visited.insert(file_path.to_string());
        recursion_stack.insert(file_path.to_string());

        let dependencies = self.store.dependency_file_paths(file_path)?;
        path.push(file_path.to_string());
        for dep in dependencies {
            self.cycle_dfs(&dep, path, visited, recursion_stack, cycles)?;
        }
        path.pop();

        recursion_stack.remove(file_path);
        Ok(())
    }

    /// Ports `getChildren` from `upstream graph/traversal.ts:653-665`.
    pub fn get_children(&self, node_id: &str) -> rusqlite::Result<Vec<Node>> {
        let contains = self.outgoing_edges_kinds(node_id, &[EdgeKind::Contains])?;
        if contains.is_empty() {
            return Ok(Vec::new());
        }
        let child_nodes = self.store.nodes_by_ids(
            &contains
                .iter()
                .map(|e| e.target.clone())
                .collect::<Vec<_>>(),
        )?;
        let mut children = Vec::new();
        for edge in contains {
            if let Some(child) = child_nodes.get(&edge.target) {
                children.push(child.clone());
            }
        }
        Ok(children)
    }

    fn outgoing_edges(&self, node_id: &str, kinds: &[EdgeKind]) -> rusqlite::Result<Vec<Edge>> {
        if kinds.is_empty() {
            self.store.edges_by_source_kind(node_id, None)
        } else {
            self.outgoing_edges_kinds(node_id, kinds)
        }
    }

    fn incoming_edges(&self, node_id: &str, kinds: &[EdgeKind]) -> rusqlite::Result<Vec<Edge>> {
        if kinds.is_empty() {
            self.store.edges_by_target_kind(node_id, None)
        } else {
            self.incoming_edges_kinds(node_id, kinds)
        }
    }

    fn outgoing_edges_kinds(
        &self,
        node_id: &str,
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        let mut out = Vec::new();
        for kind in kinds {
            out.extend(self.store.edges_by_source_kind(node_id, Some(*kind))?);
        }
        Ok(out)
    }

    fn incoming_edges_kinds(
        &self,
        node_id: &str,
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        let mut out = Vec::new();
        for kind in kinds {
            out.extend(self.store.edges_by_target_kind(node_id, Some(*kind))?);
        }
        Ok(out)
    }

    /// Godot `.tres`/`.tscn` resource files no indexed reference names (orphans).
    ///
    /// Read-only, golden-neutral. Per the B0 probe, godot resource files carry no
    /// `file:` graph node and their inbound references stay in `unresolved_refs`,
    /// so orphan accounting compares each resource's repo-relative path against
    /// the set of referenced paths (`unresolved_refs.reference_name` plus any
    /// resolved-edge target paths). Deterministic: sorted by `file_path`.
    pub fn find_orphan_resources(&self) -> rusqlite::Result<Vec<OrphanResource>> {
        let referenced = self.referenced_resource_paths()?;
        let mut orphans: Vec<OrphanResource> = self
            .store
            .all_files()?
            .into_iter()
            .filter(|f| {
                f.language.is_godot_non_script_file() && f.language != Language::GodotProject
            })
            .filter(|f| !referenced.contains(&normalize_rel(&f.path)))
            .map(|f| {
                let low_confidence = matches!(
                    f.language,
                    Language::GodotResource | Language::GodotScene
                );
                OrphanResource {
                    file_path: f.path,
                    reason: "no_path_reference".to_string(),
                    confidence: if low_confidence { "low" } else { "high" }.to_string(),
                    note: low_confidence.then(|| {
                        "godot resources may be referenced by data-driven numeric ids or DSL paths not followed by static analysis".to_string()
                    }),
                }
            })
            .collect();
        orphans.sort_by(|a, b| a.file_path.cmp(&b.file_path));
        Ok(orphans)
    }

    /// Path-shaped Godot references whose target is missing on disk (dangling).
    ///
    /// Read-only, golden-neutral. Source set is `all_unresolved_refs()` filtered
    /// to path-shaped names. Exclusion precedence: (1) normalized target prefix
    /// `.godot/`/`addons/` → skip; (2) `reference_name` prefix `godot:dynamic:` →
    /// skip; (3) survivors are dangling iff `normalized` leaves the project root
    /// lexically (never probed) or `project_root.join(normalized)` does not exist
    /// on disk. Deterministic: sorted by `(from_file, target_path, line)`.
    pub fn find_dangling_references(
        &self,
        project_root: &Path,
    ) -> rusqlite::Result<Vec<DanglingRef>> {
        let mut out: Vec<DanglingRef> = Vec::new();
        for reference in self.store.all_unresolved_refs()? {
            if !is_path_shaped(&reference.reference_name, reference.language) {
                continue;
            }
            if !looks_like_path(&reference.reference_name) {
                continue;
            }
            let normalized =
                strip_res_prefix(&normalize_rel(&reference.reference_name)).to_string();
            if is_excluded_prefix(&normalized) {
                continue;
            }
            if reference.reference_name.starts_with("godot:dynamic:") {
                continue;
            }
            // Prove lexical containment before probing the disk: a target that
            // leaves the root (or carries a `..` segment) is dangling unprobed.
            if check_within_root(&normalized).is_ok() && project_root.join(&normalized).exists() {
                continue;
            }
            out.push(DanglingRef {
                from_file: reference.file_path,
                target_path: normalized,
                line: reference.line,
                kind: reference.reference_kind.as_str().to_string(),
            });
        }
        out.sort_by(|a, b| {
            a.from_file
                .cmp(&b.from_file)
                .then_with(|| a.target_path.cmp(&b.target_path))
                .then_with(|| a.line.cmp(&b.line))
        });
        Ok(out)
    }

    /// Reverse-dependency (impact) list for a changed resource/script path.
    ///
    /// Read-only, golden-neutral. Lists every reference whose normalized target
    /// equals `changed_rel_path`: unresolved path refs (the godot reference home,
    /// per B0) plus any resolved incoming edges on the changed file's `file:`
    /// node (present for `.gd`/grammar files). Deterministic: sorted by
    /// `(from_file, line)`.
    pub fn resource_impact(&self, changed_rel_path: &str) -> rusqlite::Result<ResourceImpact> {
        let changed = normalize_rel(changed_rel_path);
        let mut affected: Vec<AffectedRef> = Vec::new();

        for reference in self.store.all_unresolved_refs()? {
            if strip_res_prefix(&normalize_rel(&reference.reference_name)) == changed {
                affected.push(AffectedRef {
                    from_file: reference.file_path,
                    line: reference.line,
                    edge_kind: reference.reference_kind.as_str().to_string(),
                    target: changed.clone(),
                    edge_subkind: reference
                        .reference_subkind
                        .map(|subkind| subkind.as_str().to_string()),
                });
            }
        }

        let file_id = codegraph_core::node_id::file_node_id(&changed);
        for edge in self.store.edges_by_target_kind(&file_id, None)? {
            if !matches!(
                edge.kind,
                EdgeKind::References
                    | EdgeKind::Instantiates
                    | EdgeKind::Imports
                    | EdgeKind::Extends
            ) {
                continue;
            }
            if let Some(source) = self.store.node_by_id(&edge.source)? {
                affected.push(AffectedRef {
                    from_file: source.file_path,
                    line: edge.line.unwrap_or(0),
                    edge_kind: edge.kind.as_str().to_string(),
                    target: changed.clone(),
                    edge_subkind: edge_metadata_subkind(&edge),
                });
            }
        }

        for node in self.store.nodes_by_kind(NodeKind::Import)? {
            let Some(stripped) = node.name.strip_prefix("res://") else {
                continue;
            };
            if strip_res_prefix(&normalize_rel(stripped)) != changed {
                continue;
            }
            let import_edges = self
                .store
                .edges_by_target_kind(&node.id, Some(EdgeKind::Imports))?;
            for edge in import_edges {
                affected.push(AffectedRef {
                    from_file: node.file_path.clone(),
                    line: edge.line.unwrap_or(node.start_line),
                    edge_kind: edge.kind.as_str().to_string(),
                    target: changed.clone(),
                    edge_subkind: edge_metadata_subkind(&edge),
                });
            }
        }

        affected.sort_by(|a, b| {
            a.from_file
                .cmp(&b.from_file)
                .then_with(|| a.line.cmp(&b.line))
        });
        affected.dedup();
        Ok(ResourceImpact { changed, affected })
    }

    /// The set of repo-relative resource paths referenced anywhere in the graph:
    /// every path-shaped `unresolved_refs.reference_name` plus the file path of
    /// any node that is the target of a resolved `References`/`Instantiates` edge.
    fn referenced_resource_paths(&self) -> rusqlite::Result<HashSet<String>> {
        let mut referenced: HashSet<String> = HashSet::new();
        for reference in self.store.all_unresolved_refs()? {
            if is_path_shaped(&reference.reference_name, reference.language) {
                referenced.insert(
                    strip_res_prefix(&normalize_rel(&reference.reference_name)).to_string(),
                );
            }
        }
        for node in self.store.nodes_by_kind(NodeKind::File)? {
            for kind in [EdgeKind::References, EdgeKind::Instantiates] {
                if !self
                    .store
                    .edges_by_target_kind(&node.id, Some(kind))?
                    .is_empty()
                {
                    referenced.insert(normalize_rel(&node.file_path));
                    break;
                }
            }
        }
        Ok(referenced)
    }
}

/// Normalize a stored relative path to `/`-separated form (paths are stored
/// `/`-joined by the node-id formula; this is belt-and-suspenders for any ref
/// carrying a backslash).
fn normalize_rel(path: &str) -> String {
    path.replace('\\', "/")
}

/// Strip a leading `res://` Godot project-URI scheme; return the input unchanged
/// otherwise. GDScript `extends "res://X"` / `preload("res://X")` store the ref
/// name WITH this prefix (walker.rs quote-strips but keeps the scheme), whereas
/// `.tscn`/`.tres` refs are already mapped to project-relative at extraction
/// (godot_common.rs `map_res_path`). Applied only at the unresolved-ref path
/// comparison sites so both families compare as project-relative; NOT folded
/// into the shared `normalize_rel` (6 callers) to avoid coupling.
fn strip_res_prefix(s: &str) -> &str {
    s.strip_prefix("res://").unwrap_or(s)
}

/// The `metadata.subkind` string the resolver tags onto Godot edges; `None` otherwise.
fn edge_metadata_subkind(edge: &Edge) -> Option<String> {
    edge.metadata
        .as_ref()
        .and_then(|metadata| metadata.get("subkind"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// `.godot/` and `addons/` references are engine-managed / third-party and are
/// never reported as dangling, regardless of disk state.
fn is_excluded_prefix(normalized: &str) -> bool {
    normalized.starts_with(".godot/") || normalized.starts_with("addons/")
}

/// A reference name is path-shaped when it contains `/` AND ends in a Godot
/// resource extension, OR its language is a Godot non-script file language.
fn is_path_shaped(reference_name: &str, language: Language) -> bool {
    let by_language = matches!(
        language,
        Language::GodotScene | Language::GodotResource | Language::GodotProject
    );
    let by_extension = reference_name.contains('/')
        && (reference_name.ends_with(".tres")
            || reference_name.ends_with(".tscn")
            || reference_name.ends_with(".gd")
            || reference_name.ends_with(".res"));
    by_language || by_extension
}

/// A reference name *looks like a path* — used as an ADDITIONAL dangling-only
/// gate so a bare identifier (e.g. a `[connection] method="_on_X"` signal
/// handler name, which `is_path_shaped` classifies as path-shaped purely by its
/// `GodotScene` language) is never disk-checked and reported as a missing path.
///
/// The `/` check is the PRIMARY gate: every genuine resource path reference is a
/// repo-relative resolved path and therefore contains a `/`. The resource
/// extension list is a SECONDARY, defensive signal that only matters for the
/// rare slashless-but-extension-bearing case (a resource sitting at the project
/// root, e.g. `icon.png`); it is intentionally small — the goal is to exclude
/// bare identifiers, not to enumerate every asset type.
fn looks_like_path(reference_name: &str) -> bool {
    reference_name.contains('/')
        || reference_name.ends_with(".tres")
        || reference_name.ends_with(".tscn")
        || reference_name.ends_with(".gd")
        || reference_name.ends_with(".res")
        || reference_name.ends_with(".gdshader")
        || reference_name.ends_with(".gdshaderinc")
        || reference_name.ends_with(".png")
        || reference_name.ends_with(".svg")
        || reference_name.ends_with(".ogg")
        || reference_name.ends_with(".wav")
        || reference_name.ends_with(".ttf")
}

/// Ambiguity resolution for `codegraph_node`: a bare name maps to EVERY exact
/// definition so all overloads are returned, matching
/// `upstream mcp/tools.ts:3229-3232` (`getNodesByName` exact-name
/// enumeration). Caller-side file/line disambiguation stays in the MCP layer
/// (Task 22); this primitive returns the full set.
pub fn find_all_definitions(store: &Store, name: &str) -> rusqlite::Result<Vec<Node>> {
    store.nodes_by_name(name)
}

/// One group per distinct definition (`file_path`, `qualified_name`).
///
/// Same-file overload nodes stay together while unrelated definitions with the
/// same bare name retain separate graph answers. A non-matching file filter is
/// fail-visible rather than destructive: all groups are returned and
/// `filtered_out` tells the presentation layer to disclose the fallback.
#[derive(Debug, Clone, PartialEq)]
pub struct DefinitionGroups {
    pub groups: Vec<Vec<Node>>,
    pub filtered_out: bool,
}

pub fn group_definitions(nodes: &[Node], file_filter: Option<&str>) -> DefinitionGroups {
    // The filter keeps a definition in a file any of its readings names
    // (`path_readings`): a printed path names the file it was printed for,
    // and with its `\` as a separator perhaps another, and both are kept.
    let wanted = file_filter.map(|value| {
        path_readings(value)
            .map(|reading| {
                reading
                    .replace('\\', "/")
                    .trim_start_matches("./")
                    .to_string()
            })
            .collect::<Vec<_>>()
    });
    let narrowed = wanted.as_deref().map(|wanted| {
        nodes
            .iter()
            .filter(|node| {
                wanted.iter().any(|wanted| {
                    node.file_path == *wanted || node.file_path.ends_with(&format!("/{wanted}"))
                })
            })
            .cloned()
            .collect::<Vec<_>>()
    });
    let filtered_out = narrowed.as_ref().is_some_and(Vec::is_empty);
    let pool = narrowed
        .filter(|matches| !matches.is_empty())
        .unwrap_or_else(|| nodes.to_vec());

    let mut groups: Vec<Vec<Node>> = Vec::new();
    for node in pool {
        if let Some(group) = groups.iter_mut().find(|group| {
            group.first().is_some_and(|head| {
                head.file_path == node.file_path && head.qualified_name == node.qualified_name
            })
        }) {
            group.push(node);
        } else {
            groups.push(vec![node]);
        }
    }
    DefinitionGroups {
        groups,
        filtered_out,
    }
}

/// upstream graph/traversal.ts:88-91 — frontier ordering priority
/// `contains` < `calls` < everything else.
fn structural_priority(edge: &Edge) -> u8 {
    match edge.kind {
        EdgeKind::Contains => 0,
        EdgeKind::Calls => 1,
        _ => 2,
    }
}

fn depth_reached(depth: usize, max_depth: Option<usize>) -> bool {
    max_depth.is_some_and(|max| depth >= max)
}

fn neighbor_id<'edge>(edge: &'edge Edge, node_id: &str) -> &'edge str {
    if edge.source == node_id {
        &edge.target
    } else {
        &edge.source
    }
}

fn unvisited_neighbor_ids(edges: &[Edge], node_id: &str, visited: &HashSet<String>) -> Vec<String> {
    edges
        .iter()
        .map(|e| neighbor_id(e, node_id).to_string())
        .filter(|id| !visited.contains(id))
        .collect()
}

/// Whether `depth` is nearer than any depth `node_id` was expanded at.
/// Depth-limited walks record the SHALLOWEST depth each node was expanded at,
/// so a node first reached through a longer path is expanded again when a
/// nearer path reaches it, and its own dependents within the limit are not lost
/// to edge order (upstream #1974).
fn nearer_than_before(visited: &HashMap<String, usize>, node_id: &str, depth: usize) -> bool {
    visited.get(node_id).is_none_or(|&seen| depth < seen)
}

/// Record that `node_id` is expanded at `depth`; false when it already was at
/// this depth or nearer.
fn enter_at_depth(visited: &mut HashMap<String, usize>, node_id: &str, depth: usize) -> bool {
    if !nearer_than_before(visited, node_id, depth) {
        return false;
    }
    visited.insert(node_id.to_string(), depth);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db_path(test_name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        path.push(format!(
            "codegraph-graph-mod-{test_name}-{}-{nanos}.db",
            std::process::id()
        ));
        path
    }

    fn node(id: &str, kind: NodeKind, name: &str, file_path: &str) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file_path.to_string(),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 2,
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
            updated_at: 1,
        }
    }

    fn edge(source: &str, target: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind,
            metadata: None,
            line: Some(3),
            col: Some(0),
            provenance: None,
        }
    }

    fn id_set<I: IntoIterator<Item = String>>(ids: I) -> HashSet<String> {
        ids.into_iter().collect()
    }

    #[test]
    fn subgraph_ordered_nodes_follows_insertion_order() {
        let mut graph = Subgraph::empty();
        graph.set_node(node("b", NodeKind::Function, "b", "src/x.ts"));
        graph.set_node(node("a", NodeKind::Function, "a", "src/x.ts"));
        // Re-inserting an existing id does not reorder or duplicate.
        graph.set_node(node("b", NodeKind::Function, "b", "src/x.ts"));

        let ids: Vec<&str> = graph
            .ordered_nodes()
            .iter()
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(ids, vec!["b", "a"]);
    }

    fn hierarchy_store(test_name: &str) -> Store {
        // Base <- Middle <- Leaf via `extends`; Middle implements Iface.
        let mut store = Store::open(&temp_db_path(test_name)).expect("open store");
        store
            .upsert_nodes(&[
                node("class:base", NodeKind::Class, "Base", "src/h.ts"),
                node("class:middle", NodeKind::Class, "Middle", "src/h.ts"),
                node("class:leaf", NodeKind::Class, "Leaf", "src/h.ts"),
                node("interface:iface", NodeKind::Interface, "Iface", "src/h.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[
                edge("class:middle", "class:base", EdgeKind::Extends),
                edge("class:leaf", "class:middle", EdgeKind::Extends),
                edge("class:middle", "interface:iface", EdgeKind::Implements),
            ])
            .expect("insert edges");
        store
    }

    #[test]
    fn type_hierarchy_walks_ancestors_and_descendants() {
        let store = hierarchy_store("hierarchy");
        let traverser = GraphTraverser::new(&store);

        // Each direction keeps its own visited set (43a4f5b9): from Middle we
        // get its ancestors (Base via extends, Iface via implements), the
        // focal, and Leaf, its descendant.
        let graph = traverser
            .get_type_hierarchy("class:middle")
            .expect("hierarchy");
        let got = id_set(graph.nodes.keys().cloned());
        let want = id_set(
            [
                "class:middle",
                "class:base",
                "interface:iface",
                "class:leaf",
            ]
            .map(str::to_string),
        );
        assert_eq!(got, want);
        assert_eq!(graph.roots, vec!["class:middle".to_string()]);
    }

    #[test]
    fn type_hierarchy_from_ancestor_discovers_descendants() {
        let store = hierarchy_store("hierarchy-desc");
        let traverser = GraphTraverser::new(&store);

        // Rooted at Leaf (a pure descendant), the ancestor walk climbs Middle ->
        // Base and Middle's Iface; the descendant walk finds nothing below Leaf.
        let graph = traverser
            .get_type_hierarchy("class:leaf")
            .expect("hierarchy");
        let got = id_set(graph.nodes.keys().cloned());
        assert!(got.contains("class:leaf"));
        assert!(got.contains("class:middle"));
        assert!(got.contains("class:base"));
        assert!(got.contains("interface:iface"));
    }

    /// Upstream `graph.test.ts` (43a4f5b9, #2833): the hierarchy of a type
    /// holds its subtypes and implementors, each with the edge that reaches
    /// it, and a subtype's hierarchy still holds its ancestors.
    #[test]
    fn type_hierarchy_returns_a_type_s_subtypes_and_implementors() {
        let store = hierarchy_store("hierarchy-subtypes");
        let traverser = GraphTraverser::new(&store);
        let has_edge = |graph: &Subgraph, source: &str, target: &str, kind: EdgeKind| {
            graph
                .edges
                .iter()
                .any(|e| e.source == source && e.target == target && e.kind == kind)
        };

        let from_base = traverser
            .get_type_hierarchy("class:base")
            .expect("hierarchy");
        assert_eq!(
            id_set(from_base.nodes.keys().cloned()),
            id_set(["class:base", "class:middle", "class:leaf"].map(str::to_string))
        );
        assert!(has_edge(
            &from_base,
            "class:middle",
            "class:base",
            EdgeKind::Extends
        ));
        assert!(has_edge(
            &from_base,
            "class:leaf",
            "class:middle",
            EdgeKind::Extends
        ));

        let from_iface = traverser
            .get_type_hierarchy("interface:iface")
            .expect("hierarchy");
        assert_eq!(
            id_set(from_iface.nodes.keys().cloned()),
            id_set(["interface:iface", "class:middle", "class:leaf"].map(str::to_string))
        );
        assert!(has_edge(
            &from_iface,
            "class:middle",
            "interface:iface",
            EdgeKind::Implements
        ));

        let from_middle = traverser
            .get_type_hierarchy("class:middle")
            .expect("hierarchy");
        assert_eq!(
            id_set(from_middle.nodes.keys().cloned()),
            id_set(
                [
                    "class:middle",
                    "class:base",
                    "interface:iface",
                    "class:leaf"
                ]
                .map(str::to_string)
            )
        );
    }

    /// Set to `1` in the child's environment: run the deep chain case itself.
    const DEEP_CHAIN_CHILD: &str = "CODEGRAPH_TEST_DEEP_TYPE_CHAIN_CHILD";

    /// What the child prints once both ends of each chain answered.
    const DEEP_CHAIN_DONE: &str = "deep type chain child: both ends answered";

    /// A hierarchy's nodes in order and its edges as `(source, target)`, each
    /// as a chain distance from the queried class.
    type ChainHierarchy = (Vec<usize>, Vec<(usize, usize)>);

    /// The hierarchy of each end of an `extends` chain of `levels` classes,
    /// `class:c0` the root and each next class extending the one before:
    /// its nodes in order and its edges, as `(source, target)`, in chain
    /// distances from the queried class. The root first.
    fn deep_chain_hierarchies(levels: usize) -> Vec<ChainHierarchy> {
        let path = temp_db_path(&format!("hierarchy-deep-{levels}"));
        let mut store = Store::open(&path).expect("open store");
        let nodes: Vec<Node> = (0..levels)
            .map(|i| {
                node(
                    &format!("class:c{i}"),
                    NodeKind::Class,
                    &format!("C{i}"),
                    "src/chain.ts",
                )
            })
            .collect();
        store.upsert_nodes(&nodes).expect("insert nodes");
        let edges: Vec<Edge> = (1..levels)
            .map(|i| {
                edge(
                    &format!("class:c{i}"),
                    &format!("class:c{}", i - 1),
                    EdgeKind::Extends,
                )
            })
            .collect();
        store.insert_edges(&edges).expect("insert edges");
        let traverser = GraphTraverser::new(&store);
        let hierarchies = [0, levels - 1]
            .into_iter()
            .map(|end| {
                let distance = |id: &str| {
                    let i: usize = id["class:c".len()..].parse().expect("a chain id");
                    i.abs_diff(end)
                };
                let graph = traverser
                    .get_type_hierarchy(&format!("class:c{end}"))
                    .expect("hierarchy");
                (
                    graph.node_order.iter().map(|id| distance(id)).collect(),
                    graph
                        .edges
                        .iter()
                        .map(|e| (distance(&e.source), distance(&e.target)))
                        .collect(),
                )
            })
            .collect();
        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
        hierarchies
    }

    /// The hierarchy of either end of a 3,000-level `extends` chain comes
    /// back on a 2 MiB thread, the stack of a spawned thread and of a tokio
    /// worker, and holds the whole chain in the order a 12-level chain does:
    /// from the root its subtypes, from the leaf its supertypes, nearest
    /// first. A walk that recursed once per level ran out of stack, and an
    /// overflow aborts the whole process, so the case runs in a child.
    #[test]
    fn type_hierarchy_of_either_end_of_a_deep_chain_returns_on_a_small_stack() {
        if std::env::var(DEEP_CHAIN_CHILD).as_deref() == Ok("1") {
            let answers = std::thread::Builder::new()
                .name("deep-type-chain".to_string())
                .stack_size(2 * 1024 * 1024)
                .spawn(|| [12, 3_000].map(deep_chain_hierarchies))
                .expect("spawn a 2 MiB thread")
                .join()
                .expect("the deep chain hierarchies return");
            for (levels, ends) in [12, 3_000].into_iter().zip(answers) {
                let nodes: Vec<usize> = (0..levels).collect();
                let root_edges: Vec<(usize, usize)> = (1..levels).map(|d| (d, d - 1)).collect();
                let leaf_edges: Vec<(usize, usize)> = (1..levels).map(|d| (d - 1, d)).collect();
                assert_eq!(ends[0], (nodes.clone(), root_edges), "root of {levels}");
                assert_eq!(ends[1], (nodes, leaf_edges), "leaf of {levels}");
            }
            println!("{DEEP_CHAIN_DONE}");
            return;
        }
        let output = std::process::Command::new(
            std::env::current_exe().expect("the path of this test binary"),
        )
        .args([
            "graph::tests::type_hierarchy_of_either_end_of_a_deep_chain_returns_on_a_small_stack",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DEEP_CHAIN_CHILD, "1")
        .output()
        .expect("run this test binary as a child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains(DEEP_CHAIN_DONE),
            "the child run failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
    }

    #[test]
    fn type_hierarchy_missing_node_is_empty() {
        let store = hierarchy_store("hierarchy-missing");
        let traverser = GraphTraverser::new(&store);
        let graph = traverser.get_type_hierarchy("class:ghost").expect("empty");
        assert!(graph.nodes.is_empty());
        assert!(graph.roots.is_empty());
    }

    #[test]
    fn find_usages_returns_all_incoming_sources() {
        let mut store = Store::open(&temp_db_path("usages")).expect("open store");
        store
            .upsert_nodes(&[
                node("function:target", NodeKind::Function, "target", "src/t.ts"),
                node("function:c1", NodeKind::Function, "c1", "src/t.ts"),
                node("function:c2", NodeKind::Function, "c2", "src/t.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[
                edge("function:c1", "function:target", EdgeKind::Calls),
                edge("function:c2", "function:target", EdgeKind::References),
            ])
            .expect("insert edges");

        let traverser = GraphTraverser::new(&store);
        let usages = traverser.find_usages("function:target").expect("usages");
        let got = id_set(usages.iter().map(|u| u.node.id.clone()));
        assert_eq!(
            got,
            id_set(["function:c1", "function:c2"].map(str::to_string))
        );

        // A symbol nobody references yields an empty usage list.
        let none = traverser.find_usages("function:c1").expect("no usages");
        assert!(none.is_empty());
    }

    #[test]
    fn get_call_graph_includes_focal_callers_and_callees() {
        let mut store = Store::open(&temp_db_path("callgraph")).expect("open store");
        store
            .upsert_nodes(&[
                node("function:caller", NodeKind::Function, "caller", "src/g.ts"),
                node("function:focal", NodeKind::Function, "focal", "src/g.ts"),
                node("function:callee", NodeKind::Function, "callee", "src/g.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[
                edge("function:caller", "function:focal", EdgeKind::Calls),
                edge("function:focal", "function:callee", EdgeKind::Calls),
            ])
            .expect("insert edges");

        let traverser = GraphTraverser::new(&store);
        let graph = traverser.get_call_graph("function:focal", 2).expect("cg");
        let got = id_set(graph.nodes.keys().cloned());
        assert_eq!(
            got,
            id_set(["function:caller", "function:focal", "function:callee"].map(str::to_string))
        );

        // Missing focal node yields an empty call graph.
        let empty = traverser
            .get_call_graph("function:ghost", 2)
            .expect("empty");
        assert!(empty.nodes.is_empty());
    }

    #[test]
    fn dfs_node_kinds_filter_excludes_unwanted_kinds() {
        let mut store = Store::open(&temp_db_path("dfs-filter")).expect("open store");
        store
            .upsert_nodes(&[
                node("file:src/m.ts", NodeKind::File, "m.ts", "src/m.ts"),
                node("function:fn", NodeKind::Function, "fn", "src/m.ts"),
                node("class:cls", NodeKind::Class, "Cls", "src/m.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[
                edge("file:src/m.ts", "function:fn", EdgeKind::Contains),
                edge("file:src/m.ts", "class:cls", EdgeKind::Contains),
            ])
            .expect("insert edges");

        let traverser = GraphTraverser::new(&store);
        let opts = TraversalOptions {
            node_kinds: vec![NodeKind::Function],
            ..TraversalOptions::default()
        };
        // Only the Function child passes the node_kinds gate; Class is filtered.
        let graph = traverser.traverse_dfs("file:src/m.ts", &opts).expect("dfs");
        assert!(graph.nodes.contains_key("function:fn"));
        assert!(!graph.nodes.contains_key("class:cls"));
    }

    #[test]
    fn bfs_respects_limit_and_max_depth_and_incoming_direction() {
        let mut store = Store::open(&temp_db_path("bfs-opts")).expect("open store");
        store
            .upsert_nodes(&[
                node("function:a", NodeKind::Function, "a", "src/b.ts"),
                node("function:b", NodeKind::Function, "b", "src/b.ts"),
                node("function:c", NodeKind::Function, "c", "src/b.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[
                edge("function:a", "function:b", EdgeKind::Calls),
                edge("function:b", "function:c", EdgeKind::Calls),
            ])
            .expect("insert edges");

        let traverser = GraphTraverser::new(&store);

        // limit=1 stops after the start node is recorded.
        let limited = traverser
            .traverse_bfs(
                "function:a",
                &TraversalOptions {
                    limit: 1,
                    ..TraversalOptions::default()
                },
            )
            .expect("bfs limit");
        assert_eq!(limited.nodes.len(), 1);

        // max_depth=1 reaches b but not c.
        let depth1 = traverser
            .traverse_bfs(
                "function:a",
                &TraversalOptions {
                    max_depth: Some(1),
                    ..TraversalOptions::default()
                },
            )
            .expect("bfs depth");
        assert!(depth1.nodes.contains_key("function:b"));
        assert!(!depth1.nodes.contains_key("function:c"));

        // Incoming direction from c reaches its caller b.
        let incoming = traverser
            .traverse_bfs(
                "function:c",
                &TraversalOptions {
                    direction: Direction::Incoming,
                    ..TraversalOptions::default()
                },
            )
            .expect("bfs incoming");
        assert!(incoming.nodes.contains_key("function:b"));

        // Both direction from b reaches a (incoming) and c (outgoing).
        let both = traverser
            .traverse_bfs(
                "function:b",
                &TraversalOptions {
                    direction: Direction::Both,
                    ..TraversalOptions::default()
                },
            )
            .expect("bfs both");
        assert!(both.nodes.contains_key("function:a"));
        assert!(both.nodes.contains_key("function:c"));
    }

    #[test]
    fn bfs_exclude_start_node_omits_focal() {
        let store = {
            let mut s = Store::open(&temp_db_path("bfs-nostart")).expect("open store");
            s.upsert_nodes(&[
                node("function:a", NodeKind::Function, "a", "src/b.ts"),
                node("function:b", NodeKind::Function, "b", "src/b.ts"),
            ])
            .expect("insert nodes");
            s.insert_edges(&[edge("function:a", "function:b", EdgeKind::Calls)])
                .expect("insert edges");
            s
        };
        let traverser = GraphTraverser::new(&store);
        let graph = traverser
            .traverse_bfs(
                "function:a",
                &TraversalOptions {
                    include_start: false,
                    ..TraversalOptions::default()
                },
            )
            .expect("bfs");
        assert!(!graph.nodes.contains_key("function:a"));
        assert!(graph.nodes.contains_key("function:b"));
    }

    #[test]
    fn get_ancestors_missing_node_returns_empty() {
        let store = Store::open(&temp_db_path("anc-missing")).expect("open store");
        let traverser = GraphTraverser::new(&store);
        let ancestors = traverser.get_ancestors("function:ghost").expect("anc");
        assert!(ancestors.is_empty());
    }

    #[test]
    fn get_children_of_leaf_is_empty() {
        let mut store = Store::open(&temp_db_path("children-leaf")).expect("open store");
        store
            .upsert_nodes(&[node(
                "function:leaf",
                NodeKind::Function,
                "leaf",
                "src/x.ts",
            )])
            .expect("insert node");
        let traverser = GraphTraverser::new(&store);
        assert!(
            traverser
                .get_children("function:leaf")
                .expect("kids")
                .is_empty()
        );
    }

    #[test]
    fn find_path_no_route_returns_none_and_missing_endpoints_none() {
        let mut store = Store::open(&temp_db_path("path-none")).expect("open store");
        store
            .upsert_nodes(&[
                node("function:x", NodeKind::Function, "x", "src/p.ts"),
                node("function:y", NodeKind::Function, "y", "src/p.ts"),
            ])
            .expect("insert nodes");
        let traverser = GraphTraverser::new(&store);
        // No edge between x and y -> no path.
        assert!(
            traverser
                .find_path("function:x", "function:y", &[])
                .expect("path")
                .is_none()
        );
        // Missing endpoints -> None.
        assert!(
            traverser
                .find_path("function:ghost", "function:y", &[])
                .expect("path")
                .is_none()
        );
        assert!(
            traverser
                .find_path("function:x", "function:ghost", &[])
                .expect("path")
                .is_none()
        );
    }

    #[test]
    fn godot_dynamic_reach_signal_helpers() {
        let empty = GodotDynamicReach::default();
        assert!(!empty.is_dynamically_reachable());
        assert!(!empty.has_any_signal());

        let reached = GodotDynamicReach {
            reached_by: vec![GodotReach::Autoload],
            dynamic_unresolved: Vec::new(),
        };
        assert!(reached.is_dynamically_reachable());
        assert!(reached.has_any_signal());

        // Only unresolved sentinels: not reachable, but still carries a signal.
        let sentinel = GodotDynamicReach {
            reached_by: Vec::new(),
            dynamic_unresolved: vec!["godot:dynamic:foo".to_string()],
        };
        assert!(!sentinel.is_dynamically_reachable());
        assert!(sentinel.has_any_signal());
    }

    fn godot_node(
        id: &str,
        kind: NodeKind,
        name: &str,
        file_path: &str,
        language: Language,
    ) -> Node {
        let mut n = node(id, kind, name, file_path);
        n.language = language;
        n
    }

    fn unresolved(
        from_node_id: &str,
        reference_name: &str,
        file_path: &str,
        language: Language,
    ) -> codegraph_core::types::UnresolvedRef {
        codegraph_core::types::UnresolvedRef {
            id: None,
            from_node_id: from_node_id.to_string(),
            reference_name: reference_name.to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file_path.to_string(),
            language,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    #[test]
    fn godot_reachability_via_scene_name_link_and_dynamic_sentinel() {
        let mut store = Store::open(&temp_db_path("godot-reach")).expect("open store");
        // The symbol under test plus a source node the unresolved refs originate from.
        store
            .upsert_nodes(&[
                godot_node(
                    "method:on_hit",
                    NodeKind::Method,
                    "_on_hit",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                godot_node(
                    "file:scene",
                    NodeKind::File,
                    "main.tscn",
                    "scenes/main.tscn",
                    Language::GodotScene,
                ),
            ])
            .expect("insert nodes");
        // A scene-file unresolved ref name-matching the symbol -> SceneOrResourceLink.
        // A godot:dynamic: sentinel originating from the symbol -> dynamic_unresolved.
        store
            .insert_unresolved_refs(&[
                unresolved(
                    "file:scene",
                    "_on_hit",
                    "scenes/main.tscn",
                    Language::GodotScene,
                ),
                unresolved(
                    "method:on_hit",
                    "godot:dynamic:call_deferred",
                    "src/player.gd",
                    Language::Gdscript,
                ),
            ])
            .expect("insert refs");

        let traverser = GraphTraverser::new(&store);
        let symbol = store.node_by_id("method:on_hit").unwrap().unwrap();
        let reach = traverser
            .godot_dynamic_reachability(&symbol)
            .expect("reach");

        assert!(reach.reached_by.contains(&GodotReach::SceneOrResourceLink));
        assert!(reach.is_dynamically_reachable());
        assert_eq!(
            reach.dynamic_unresolved,
            vec!["godot:dynamic:call_deferred".to_string()]
        );
    }

    #[test]
    fn godot_reachability_via_autoload_binding() {
        let mut store = Store::open(&temp_db_path("godot-autoload")).expect("open store");
        // A project.godot Constant whose signature binds an autoload to the symbol's file.
        let mut autoload = godot_node(
            "constant:autoload",
            NodeKind::Constant,
            "Game",
            "project.godot",
            Language::GodotProject,
        );
        autoload.signature = Some("autoload -> src/game.gd".to_string());
        store
            .upsert_nodes(&[
                godot_node(
                    "function:tick",
                    NodeKind::Function,
                    "tick",
                    "src/game.gd",
                    Language::Gdscript,
                ),
                autoload,
            ])
            .expect("insert nodes");

        let traverser = GraphTraverser::new(&store);
        let symbol = store.node_by_id("function:tick").unwrap().unwrap();
        let reach = traverser
            .godot_dynamic_reachability(&symbol)
            .expect("reach");

        assert!(reach.reached_by.contains(&GodotReach::Autoload));
        assert!(reach.dynamic_unresolved.is_empty());
    }

    /// Many definitions at once answer, in order, what each answers alone: a
    /// scene link by name, an autoload binding by file, the sentinels each
    /// node makes itself (sorted, deduplicated), and nothing for a plain one,
    /// with a node listed twice answered twice.
    #[test]
    fn godot_reachability_of_many_nodes_equals_each_alone() {
        let mut store = Store::open(&temp_db_path("godot-reach-many")).expect("open store");
        let mut autoload = godot_node(
            "constant:autoload",
            NodeKind::Constant,
            "Game",
            "project.godot",
            Language::GodotProject,
        );
        autoload.signature = Some("autoload -> src/game.gd".to_string());
        store
            .upsert_nodes(&[
                godot_node(
                    "method:on_hit",
                    NodeKind::Method,
                    "_on_hit",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                godot_node(
                    "method:on_hit_enemy",
                    NodeKind::Method,
                    "_on_hit",
                    "src/enemy.gd",
                    Language::Gdscript,
                ),
                godot_node(
                    "function:tick",
                    NodeKind::Function,
                    "tick",
                    "src/game.gd",
                    Language::Gdscript,
                ),
                godot_node(
                    "function:plain",
                    NodeKind::Function,
                    "plain",
                    "src/x.gd",
                    Language::Gdscript,
                ),
                godot_node(
                    "file:scene",
                    NodeKind::File,
                    "main.tscn",
                    "scenes/main.tscn",
                    Language::GodotScene,
                ),
                autoload,
            ])
            .expect("insert nodes");
        store
            .insert_unresolved_refs(&[
                unresolved(
                    "file:scene",
                    "_on_hit",
                    "scenes/main.tscn",
                    Language::GodotScene,
                ),
                unresolved(
                    "method:on_hit",
                    "godot:dynamic:emit",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                unresolved(
                    "method:on_hit",
                    "godot:dynamic:call_deferred",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                unresolved(
                    "method:on_hit",
                    "godot:dynamic:emit",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                unresolved(
                    "method:on_hit",
                    "helper",
                    "src/player.gd",
                    Language::Gdscript,
                ),
                unresolved(
                    "function:tick",
                    "godot:dynamic:get_node",
                    "src/game.gd",
                    Language::Gdscript,
                ),
                unresolved("function:plain", "tick", "src/x.gd", Language::Gdscript),
            ])
            .expect("insert refs");

        let traverser = GraphTraverser::new(&store);
        let ids = [
            "method:on_hit",
            "method:on_hit_enemy",
            "function:tick",
            "function:plain",
            "method:on_hit",
        ];
        let nodes: Vec<Node> = ids
            .iter()
            .map(|id| store.node_by_id(id).unwrap().unwrap())
            .collect();
        let alone: Vec<GodotDynamicReach> = nodes
            .iter()
            .map(|n| traverser.godot_dynamic_reachability(n).expect("reach"))
            .collect();
        let many = traverser
            .godot_dynamic_reachability_of(&nodes)
            .expect("reach");
        assert_eq!(many, alone);
        assert_eq!(
            many,
            [
                GodotDynamicReach {
                    reached_by: vec![GodotReach::SceneOrResourceLink],
                    dynamic_unresolved: vec![
                        "godot:dynamic:call_deferred".to_string(),
                        "godot:dynamic:emit".to_string(),
                    ],
                },
                GodotDynamicReach {
                    reached_by: vec![GodotReach::SceneOrResourceLink],
                    dynamic_unresolved: Vec::new(),
                },
                GodotDynamicReach {
                    reached_by: vec![GodotReach::Autoload],
                    dynamic_unresolved: vec!["godot:dynamic:get_node".to_string()],
                },
                GodotDynamicReach::default(),
                GodotDynamicReach {
                    reached_by: vec![GodotReach::SceneOrResourceLink],
                    dynamic_unresolved: vec![
                        "godot:dynamic:call_deferred".to_string(),
                        "godot:dynamic:emit".to_string(),
                    ],
                },
            ]
        );
        assert!(
            traverser
                .godot_dynamic_reachability_of(&[])
                .expect("reach")
                .is_empty()
        );
    }

    #[test]
    fn godot_reachability_absent_for_plain_symbol() {
        let mut store = Store::open(&temp_db_path("godot-none")).expect("open store");
        store
            .upsert_nodes(&[node(
                "function:plain",
                NodeKind::Function,
                "plain",
                "src/x.ts",
            )])
            .expect("insert node");
        let traverser = GraphTraverser::new(&store);
        let symbol = store.node_by_id("function:plain").unwrap().unwrap();
        let reach = traverser
            .godot_dynamic_reachability(&symbol)
            .expect("reach");
        assert!(!reach.has_any_signal());
    }

    #[test]
    fn type_hierarchy_from_pure_ancestor_returns_its_descendants() {
        // The ancestor walk from base finds no parents; the descendant walk
        // has its own visited set (43a4f5b9), so a pure ancestor's
        // hierarchy is itself and every type below it.
        let store = hierarchy_store("descendants");
        let traverser = GraphTraverser::new(&store);
        let graph = traverser
            .get_type_hierarchy("class:base")
            .expect("hierarchy");
        let got = id_set(graph.nodes.keys().cloned());
        assert_eq!(
            got,
            id_set(["class:base", "class:middle", "class:leaf"].map(str::to_string))
        );
    }

    #[test]
    fn dfs_incoming_direction_walks_callers() {
        let mut store = Store::open(&temp_db_path("dfs-incoming")).expect("open store");
        store
            .upsert_nodes(&[
                node("function:a", NodeKind::Function, "a", "src/d.ts"),
                node("function:b", NodeKind::Function, "b", "src/d.ts"),
            ])
            .expect("insert nodes");
        store
            .insert_edges(&[edge("function:a", "function:b", EdgeKind::Calls)])
            .expect("insert edges");
        let traverser = GraphTraverser::new(&store);
        let graph = traverser
            .traverse_dfs(
                "function:b",
                &TraversalOptions {
                    direction: Direction::Incoming,
                    ..TraversalOptions::default()
                },
            )
            .expect("dfs");
        assert!(graph.nodes.contains_key("function:a"));
    }
}
