//! The call path among a bag of named symbols — a port of upstream
//! `src/graph/named-symbol-flow.ts` (`resolveNamedSymbolFlow`, `v1.6.1`).
//!
//! Two modes, expressed as options rather than two implementations:
//!
//! - **`Named`** is explore's rule: every resolved symbol is both a possible
//!   start and a possible end, at most ONE unnamed symbol may bridge two named
//!   ones, and the LONGEST chain wins. The bridge cap is what keeps the search
//!   off a god-function's fan-out — the naming is the evidence a hop is on topic.
//! - **`Directed`** is "how does X reach Y": both ends are pinned, so the search
//!   bridges freely, walks from both ends at once, and the SHORTEST path wins.
//!
//! Overloads differ for the same reason: a bare ambiguous name in `Named` mode
//! is kept only where the query also names its container; in `Directed` mode
//! every candidate for both ends is tried and the pair that connects is the
//! answer. Explore's Flow section (family F10) and the viewer's `/api/flow`
//! both ride this search, so a name resolves to the same nodes in each.

use std::collections::{HashMap, HashSet};

use codegraph_core::types::{Edge, EdgeKind, Node, NodeKind};
use codegraph_store::Store;

use crate::graph::{GraphTraverser, NodeEdge};
use crate::query::scoring::{is_query_name_token, is_test_file, split_at_cjk_switches};
use crate::symbol_lookup::{GoPackages, find_all_symbol_nodes_in};

/// Chain length ceiling, in NODES. Explore's Flow section has always used 7.
pub const DEFAULT_MAX_HOPS: usize = 7;
/// Longer ceiling for a directed question: a real path from an entry point to
/// a storage primitive runs deeper than seven frames.
pub const DIRECTED_MAX_HOPS: usize = 12;
/// At most one consecutive UNNAMED hop may bridge two named symbols.
pub const DEFAULT_MAX_BRIDGE: usize = 1;

const MAX_SEEDS: usize = 8;
const MAX_CANDIDATES_PER_TOKEN: usize = 6;
/// Candidates a DIRECTED endpoint keeps: `main` can have ten definitions, and
/// the one meant may sort seventh.
const MAX_CANDIDATES_DIRECTED: usize = 12;
const MAX_TOKENS: usize = 16;
const MAX_NAMED: usize = 40;
const MAX_DYN_NAMED: usize = 12;
const MAX_DYN_PER_TOKEN: usize = 4;
const NAMED_VISIT_CAP: usize = 1500;
const DIRECTED_VISIT_CAP: usize = 12_000;

/// Node kinds that can sit on a call chain (upstream's `constructor` has no
/// Rust kind: constructors are `method` nodes).
pub fn is_flow_callable(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Method | NodeKind::Function | NodeKind::Component | NodeKind::Route
    )
}

/// Edge kinds a flow may ride (`FLOW_EDGE_KINDS`): a call, and a
/// navigation to the screen a route renders.
fn is_flow_edge(kind: EdgeKind) -> bool {
    matches!(kind, EdgeKind::Calls | EdgeKind::Navigates)
}

/// Non-callable kinds a SYNTHESIZED edge may end at (an RTK thunk is a constant).
fn is_dyn_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Constant | NodeKind::Variable | NodeKind::Field | NodeKind::Property
    )
}

const FILE_EXTENSIONS: &[&str] = &[
    "java", "kt", "kts", "ts", "tsx", "js", "jsx", "mjs", "cjs", "cs", "py", "go", "rb", "php",
    "swift", "rs", "cpp", "cc", "cxx", "c", "h", "hpp", "scala", "lua", "dart", "vue", "svelte",
    "astro", "erl", "hrl",
];

/// Strip ONE real file extension (case-insensitive) — `Class.method` is kept.
fn strip_file_extension(token: &str) -> &str {
    if let Some((stem, ext)) = token.rsplit_once('.')
        && FILE_EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext))
    {
        return stem;
    }
    token
}

/// The token spelling [`flow_tokens`] would have produced for one word.
pub fn normalize_token(token: &str) -> String {
    strip_file_extension(token).trim().to_string()
}

/// The name tokens of a query, deduped and capped at 16: split on spaces,
/// commas and brackets, a source-file extension dropped (`Program.cs` names
/// `Program`), cut where Han, kana or Hangul meets another script
/// (`NavMeshAgent类型`), and kept when written like a plain or qualified name
/// in any script, two characters in Han, kana or Hangul (`入口`, `로그인`) and
/// three elsewhere (upstream `flowTokens` and explore's `exploreQueryTokens`,
/// #1262). A name is joined only by `.` or `::`, so a word holding a single
/// colon names nothing.
pub fn flow_tokens(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in query.split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '[' | ']'))
    {
        let token = strip_file_extension(raw).trim();
        for part in split_at_cjk_switches(token) {
            if is_query_name_token(part) && !out.iter().any(|t| t == part) {
                out.push(part.to_string());
            }
        }
    }
    out.truncate(MAX_TOKENS);
    out
}

/// A token is shape-precise when it looks like a symbol reference rather than
/// an English word that happened to exact-match a callable.
fn is_precise_token(token: &str) -> bool {
    if token.contains(['.', '_', '$', '/']) || token.contains("::") {
        return true;
    }
    let chars: Vec<char> = token.chars().collect();
    chars
        .windows(2)
        .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
        || chars.first().is_some_and(|c| c.is_ascii_uppercase())
}

/// An insertion-ordered map, as JavaScript's `Map` iterates.
#[derive(Debug, Clone)]
pub struct OrderedMap<V> {
    keys: Vec<String>,
    values: HashMap<String, V>,
}

impl<V> Default for OrderedMap<V> {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            values: HashMap::new(),
        }
    }
}

impl<V> OrderedMap<V> {
    /// `Map.set`: a new key goes last; an existing key keeps its place.
    pub fn set(&mut self, key: String, value: V) {
        if !self.values.contains_key(&key) {
            self.keys.push(key.clone());
        }
        self.values.insert(key, value);
    }
    pub fn get(&self, key: &str) -> Option<&V> {
        self.values.get(key)
    }
    pub fn contains_key(&self, key: &str) -> bool {
        self.values.contains_key(key)
    }
    pub fn len(&self) -> usize {
        self.keys.len()
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.keys.iter()
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.keys.iter().filter_map(|k| self.values.get(k))
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &V)> {
        self.keys
            .iter()
            .filter_map(|k| self.values.get(k).map(|v| (k, v)))
    }
}

#[derive(Debug, Clone)]
pub struct FlowStep {
    pub node: Node,
    /// The edge INTO this node from the previous step; `None` on the first.
    pub edge: Option<Edge>,
}

#[derive(Debug, Clone)]
pub struct FlowChain {
    pub steps: Vec<FlowStep>,
    /// For each node on the chain, the line where it calls the NEXT one.
    pub call_sites: HashMap<String, i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FlowMode {
    #[default]
    Named,
    Directed,
}

#[derive(Debug, Clone, Default)]
pub struct NamedSymbolFlowOptions {
    pub mode: FlowMode,
    /// Required in directed mode: the token the path must start at.
    pub from: Option<String>,
    /// Required in directed mode: the token the path must end at.
    pub to: Option<String>,
    pub max_hops: Option<usize>,
    /// Consecutive unnamed hops allowed; unbounded in directed mode.
    pub max_bridge: Option<usize>,
    /// Distinct chains to return.
    pub max_chains: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct NamedSymbolFlow {
    /// The query's symbol tokens, in the order they were written.
    pub tokens: Vec<String>,
    /// Every CALLABLE the tokens resolved to, by node id.
    pub named: OrderedMap<Node>,
    /// Non-callable endpoints of synthesized edges (RTK thunks and friends).
    pub dyn_named: OrderedMap<Node>,
    /// token → the node ids it resolved to.
    pub token_nodes: OrderedMap<Vec<String>>,
    /// token → its whole same-name callable family, before the container filter.
    pub token_family: OrderedMap<Vec<Node>>,
    /// Ids whose token was a (near-)unique callable name — at most 3 defs.
    pub unique_named_node_ids: HashSet<String>,
    /// Ids resolved from a shape-precise token.
    pub precise_named_ids: HashSet<String>,
    /// Chains found, best first. Empty when nothing connects.
    pub chains: Vec<FlowChain>,
}

/// Production code before test and fixture code, otherwise the index's order.
fn rank_for_directed(nodes: Vec<Node>) -> Vec<Node> {
    let mut ranked = nodes;
    ranked.sort_by_key(|n| is_test_file(&n.file_path));
    ranked
}

fn has_heuristic_edge(store: &Store, id: &str) -> rusqlite::Result<bool> {
    let heuristic = |e: &Edge| e.provenance.as_deref() == Some("heuristic");
    Ok(store.edges_by_target_kind(id, None)?.iter().any(heuristic)
        || store.edges_by_source_kind(id, None)?.iter().any(heuristic))
}

fn container_segment(qualified_name: &str) -> String {
    let lower = qualified_name.to_lowercase();
    let segs: Vec<&str> = lower
        .split("::")
        .flat_map(|s| s.split('.'))
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() >= 2 {
        segs[segs.len() - 2].to_string()
    } else {
        String::new()
    }
}

/// Resolve a query's tokens to nodes, with the overload rules in the module
/// header. No graph traversal happens here.
pub fn resolve_named_tokens(
    store: &Store,
    query: &str,
    opts: &NamedSymbolFlowOptions,
) -> rusqlite::Result<NamedSymbolFlow> {
    resolve_named_tokens_in(store, query, opts, None)
}

/// [`resolve_named_tokens`], reading a Go package qualifier also against the
/// `package` clause `go_packages` reads.
pub fn resolve_named_tokens_in(
    store: &Store,
    query: &str,
    opts: &NamedSymbolFlowOptions,
    go_packages: Option<&GoPackages<'_>>,
) -> rusqlite::Result<NamedSymbolFlow> {
    let directed = opts.mode == FlowMode::Directed;
    // A directed question names its two ends exactly, as the viewer's links
    // write a symbol's own name: an Objective-C selector (`initWithFrame:`), a
    // Ruby predicate (`valid?`), a two-letter method (`ok`, Go's `Do`). The
    // free-text filter is for a bag of words and dropped each of those,
    // leaving the other end reported as naming nothing (upstream #2262).
    let tokens = match (opts.from.as_deref(), opts.to.as_deref()) {
        (Some(from), Some(to)) if directed && !from.is_empty() && !to.is_empty() => {
            let mut tokens = vec![normalize_token(from)];
            let to = normalize_token(to);
            if !tokens.contains(&to) {
                tokens.push(to);
            }
            tokens
        }
        _ => flow_tokens(query),
    };
    let mut out = NamedSymbolFlow {
        tokens,
        ..NamedSymbolFlow::default()
    };
    if out.tokens.len() < 2 {
        return Ok(out);
    }
    // Name SEGMENTS of every token: an ambiguous simple name is kept only
    // where its container is itself named.
    let mut seg_pool: HashSet<String> = HashSet::new();
    for token in &out.tokens {
        for seg in token.to_lowercase().split("::").flat_map(|s| s.split('.')) {
            if !seg.is_empty() {
                seg_pool.insert(seg.to_string());
            }
        }
    }

    let tokens = out.tokens.clone();
    for token in &tokens {
        let hits = find_all_symbol_nodes_in(store, token, go_packages)?;
        let cands: Vec<Node> = hits
            .iter()
            .filter(|n| is_flow_callable(n.kind))
            .cloned()
            .collect();
        out.token_family.set(token.clone(), cands.clone());
        let specific = cands.len() <= 3;
        let pick: Vec<Node> = if specific || directed {
            cands
        } else {
            cands
                .into_iter()
                .filter(|n| {
                    let container = container_segment(&n.qualified_name);
                    !container.is_empty() && seg_pool.contains(&container)
                })
                .collect()
        };
        let kept: Vec<Node> = if directed {
            rank_for_directed(pick)
                .into_iter()
                .take(MAX_CANDIDATES_DIRECTED)
                .collect()
        } else {
            pick.into_iter().take(MAX_CANDIDATES_PER_TOKEN).collect()
        };
        out.token_nodes
            .set(token.clone(), kept.iter().map(|n| n.id.clone()).collect());
        let precise = is_precise_token(token);
        for node in kept {
            if specific {
                out.unique_named_node_ids.insert(node.id.clone());
            }
            if precise {
                out.precise_named_ids.insert(node.id.clone());
            }
            out.named.set(node.id.clone(), node);
        }
        // Same token, non-callable synthesized endpoints — capped per token and
        // gated on an actual heuristic edge so plain constants never qualify.
        if out.dyn_named.len() < MAX_DYN_NAMED {
            let mut token_dyn = 0;
            for node in &hits {
                if is_flow_callable(node.kind)
                    || !is_dyn_kind(node.kind)
                    || out.dyn_named.contains_key(&node.id)
                {
                    continue;
                }
                if has_heuristic_edge(store, &node.id)? {
                    if precise {
                        out.precise_named_ids.insert(node.id.clone());
                    }
                    out.dyn_named.set(node.id.clone(), node.clone());
                    token_dyn += 1;
                }
                if out.dyn_named.len() >= MAX_DYN_NAMED || token_dyn >= MAX_DYN_PER_TOKEN {
                    break;
                }
            }
        }
        if out.named.len() > MAX_NAMED {
            break;
        }
    }
    Ok(out)
}

fn call_sites_of(steps: &[FlowStep]) -> HashMap<String, i64> {
    let mut sites = HashMap::new();
    for pair in steps.windows(2) {
        if let Some(line) = pair[1].edge.as_ref().and_then(|e| e.line)
            && line > 0
        {
            sites.entry(pair[0].node.id.clone()).or_insert(line);
        }
    }
    sites
}

fn callees(traverser: &GraphTraverser<'_>, id: &str) -> rusqlite::Result<Vec<NodeEdge>> {
    traverser.get_callees(id, 1)
}

fn callers(traverser: &GraphTraverser<'_>, id: &str) -> rusqlite::Result<Vec<NodeEdge>> {
    traverser.get_callers(id, 1)
}

/// One BFS parent entry: where the walk came from, over which edge.
struct Hop {
    prev: Option<String>,
    edge: Option<Edge>,
    node: Node,
}

/// A walk's parent map: how each reached node was reached.
type Parent = HashMap<String, Hop>;

/// One route of the named walk: the hop that ends it and what it carries.
#[derive(Debug, Clone)]
struct WalkStep {
    /// The route this one extends: its index in the walk's step list.
    prev: Option<usize>,
    edge: Option<Edge>,
    node: Node,
    /// Hops from the seed.
    depth: usize,
    /// Unnamed hops the route ends on, held against `max_bridge`.
    streak: usize,
    /// Named symbols on the route, the seed and this node included.
    named: usize,
}

impl WalkStep {
    /// Whether this route beats `other` to the same node: it got there no
    /// later, through as many named symbols, ending on no more unnamed hops.
    fn beats(&self, other: &WalkStep) -> bool {
        self.depth <= other.depth && self.named >= other.named && self.streak <= other.streak
    }
}

/// What a named walk found: every route it kept, by index, and the routes
/// that reached a named symbol, in the order the walk visited them.
#[derive(Debug, Default)]
struct Walk {
    steps: Vec<WalkStep>,
    /// node id → the indices of the routes to it that no other route beats;
    /// its size is the nodes reached.
    routes: HashMap<String, Vec<usize>>,
    reached: Vec<usize>,
    /// The routes in the order the walk expands them, by index.
    queue: Vec<usize>,
    /// Where each route waits in the queue, by index.
    slot: Vec<usize>,
    /// Whether a later route at the same depth beat each route, by index.
    beaten: Vec<bool>,
}

impl Walk {
    /// Keep `step` unless a route already kept to its node beats it. The
    /// routes it beats are ones of its own depth still waiting in the queue:
    /// `step` takes the earliest of their places, so the walk visits nodes in
    /// the order it reached them, whichever route won.
    fn keep(&mut self, step: WalkStep) {
        let kept = self.routes.get(&step.node.id).cloned().unwrap_or_default();
        if kept.iter().any(|&other| self.steps[other].beats(&step)) {
            return;
        }
        let key = self.steps.len();
        let mut place: Option<usize> = None;
        let mut live: Vec<usize> = Vec::with_capacity(kept.len() + 1);
        for other in kept {
            if !step.beats(&self.steps[other]) {
                live.push(other);
                continue;
            }
            self.beaten[other] = true;
            let at = self.slot[other];
            place = Some(place.map_or(at, |p| p.min(at)));
        }
        live.push(key);
        self.routes.insert(step.node.id.clone(), live);
        self.steps.push(step);
        self.beaten.push(false);
        match place {
            Some(at) => {
                self.queue[at] = key;
                self.slot.push(at);
            }
            None => {
                self.slot.push(self.queue.len());
                self.queue.push(key);
            }
        }
    }

    /// Whether the route ending at `key` passes `node_id`: a walk back of at
    /// most `max_hops` steps.
    fn on_route(&self, key: usize, node_id: &str) -> bool {
        let mut cur = Some(key);
        while let Some(at) = cur {
            if self.steps[at].node.id == node_id {
                return true;
            }
            cur = self.steps[at].prev;
        }
        false
    }

    /// The steps of the route ending at `key`, seed first.
    fn chain(&self, key: usize) -> Vec<FlowStep> {
        let mut steps = Vec::new();
        let mut cur = Some(key);
        while let Some(at) = cur {
            steps.push(FlowStep {
                node: self.steps[at].node.clone(),
                edge: self.steps[at].edge.clone(),
            });
            cur = self.steps[at].prev;
        }
        steps.reverse();
        steps
    }
}

/// A node's callees, read once per search however many routes or seeds
/// reach it.
type CalleeCache = HashMap<String, Vec<NodeEdge>>;

fn cached_callees<'c>(
    cache: &'c mut CalleeCache,
    traverser: &GraphTraverser<'_>,
    id: &str,
) -> rusqlite::Result<&'c [NodeEdge]> {
    if !cache.contains_key(id) {
        cache.insert(id.to_string(), callees(traverser, id)?);
    }
    Ok(cache.get(id).map_or(&[], Vec::as_slice))
}

/// Breadth-first over `calls` edges — synthesized ones included. Every named
/// symbol is a destination; at most `max_bridge` unnamed symbols between two.
///
/// A node keeps every route to it that no other route to it beats: one that
/// got there no later, through as many named symbols, ending on no more
/// unnamed hops (upstream #2970). One route per node lost a named symbol: in
/// `entry → mid2 → leaf` beside `entry → mid1 → deep → leaf`, `leaf` was
/// reached first through the unnamed `mid2`, and the longer route through
/// the named `deep` was turned away, so a query naming all three got a Flow
/// without `leaf`. A longer route through fewer named symbols is still turned
/// away, so it cannot win the deepest-sink choice over a better one.
///
/// At one depth the same rule settles which route the query's naming
/// prefers, not the order the index lists callees in (#2453): an interface
/// method calls every implementation, and the route through the named one
/// beats the others. Every route at one depth is expanded before any at the
/// next, so a route beaten at its own depth is dropped before anything is
/// reached through it; the better route takes its place in the queue, so the
/// walk visits nodes in the order it reached them. A route never passes a
/// node twice: going round a cycle counts its named symbols again and would
/// out-rank the flow it repeats. The visit cap counts the nodes reached.
fn walk_calls(
    traverser: &GraphTraverser<'_>,
    cache: &mut CalleeCache,
    seed: &Node,
    named: &HashSet<String>,
    max_hops: usize,
    max_bridge: usize,
) -> rusqlite::Result<Walk> {
    let mut walk = Walk::default();
    walk.keep(WalkStep {
        prev: None,
        edge: None,
        node: seed.clone(),
        depth: 0,
        streak: 0,
        named: usize::from(named.contains(&seed.id)),
    });
    let mut head = 0;
    while head < walk.queue.len() && walk.routes.len() < NAMED_VISIT_CAP {
        let key = walk.queue[head];
        head += 1;
        if walk.beaten[key] {
            continue;
        }
        let at = &walk.steps[key];
        let (id, depth, at_streak, at_named) = (at.node.id.clone(), at.depth, at.streak, at.named);
        if id != seed.id && named.contains(&id) {
            walk.reached.push(key);
        }
        if depth + 1 >= max_hops {
            continue;
        }
        for c in cached_callees(cache, traverser, &id)? {
            if !is_flow_edge(c.edge.kind) {
                continue;
            }
            let is_named = named.contains(&c.node.id);
            // A route node is a connector: crossing one costs no bridge budget.
            let streak = if is_named {
                0
            } else if c.node.kind == NodeKind::Route {
                at_streak
            } else {
                at_streak + 1
            };
            if streak > max_bridge || walk.on_route(key, &c.node.id) {
                continue;
            }
            walk.keep(WalkStep {
                prev: Some(key),
                edge: Some(c.edge.clone()),
                node: c.node.clone(),
                depth: depth + 1,
                streak,
                named: at_named + usize::from(is_named),
            });
        }
    }
    Ok(walk)
}

fn chain_to(parent: &Parent, target: &str) -> Vec<FlowStep> {
    let mut steps = Vec::new();
    let mut cur = Some(target.to_string());
    while let Some(id) = cur {
        let Some(hop) = parent.get(&id) else {
            break;
        };
        steps.push(FlowStep {
            node: hop.node.clone(),
            edge: hop.edge.clone(),
        });
        cur = hop.prev.clone();
    }
    steps.reverse();
    steps
}

/// A short call path from `seed` to any of `sinks`, searched from BOTH ends a
/// level at a time, always expanding the smaller frontier, stopping the moment
/// the sides share a node. Nothing claims the result is shortest — only that
/// the graph records it.
fn walk_bidirectional(
    store: &Store,
    traverser: &GraphTraverser<'_>,
    seed: &Node,
    sinks: &[String],
    max_hops: usize,
) -> rusqlite::Result<Option<Vec<FlowStep>>> {
    if sinks.contains(&seed.id) {
        return Ok(None);
    }
    // forward: id → (prev, edge into it, node), in insertion order.
    let mut forward_order: Vec<String> = vec![seed.id.clone()];
    let mut forward: Parent = HashMap::new();
    forward.insert(
        seed.id.clone(),
        Hop {
            prev: None,
            edge: None,
            node: seed.clone(),
        },
    );
    // backward: id → (next towards the sink, the edge out of it); None AT a sink.
    let mut backward: HashMap<String, Option<(String, Edge)>> = HashMap::new();
    let mut back_nodes: HashMap<String, Node> = HashMap::new();
    let mut front_f: Vec<Node> = vec![seed.clone()];
    let mut front_b: Vec<Node> = Vec::new();
    for id in sinks {
        let Some(node) = store.node_by_id(id)? else {
            continue;
        };
        if backward.contains_key(id) {
            continue;
        }
        backward.insert(id.clone(), None);
        back_nodes.insert(id.clone(), node.clone());
        front_b.push(node);
    }
    if front_b.is_empty() {
        return Ok(None);
    }

    let max_edges = max_hops.saturating_sub(1).max(1);
    for _ in 0..max_edges {
        if front_f.len() <= front_b.len() {
            if forward.len() > DIRECTED_VISIT_CAP {
                break;
            }
            let mut next: Vec<Node> = Vec::new();
            for node in &front_f {
                for c in callees(traverser, &node.id)? {
                    if !is_flow_edge(c.edge.kind) || forward.contains_key(&c.node.id) {
                        continue;
                    }
                    forward_order.push(c.node.id.clone());
                    forward.insert(
                        c.node.id.clone(),
                        Hop {
                            prev: Some(node.id.clone()),
                            edge: Some(c.edge),
                            node: c.node.clone(),
                        },
                    );
                    next.push(c.node);
                }
            }
            if next.is_empty() {
                break;
            }
            front_f = next;
        } else {
            if backward.len() > DIRECTED_VISIT_CAP {
                break;
            }
            let mut next: Vec<Node> = Vec::new();
            for node in &front_b {
                for c in callers(traverser, &node.id)? {
                    if !is_flow_edge(c.edge.kind) || backward.contains_key(&c.node.id) {
                        continue;
                    }
                    backward.insert(c.node.id.clone(), Some((node.id.clone(), c.edge)));
                    back_nodes.insert(c.node.id.clone(), c.node.clone());
                    next.push(c.node);
                }
            }
            if next.is_empty() {
                break;
            }
            front_b = next;
        }

        let Some(meet) = forward_order
            .iter()
            .find(|id| backward.contains_key(*id))
            .cloned()
        else {
            continue;
        };
        // Forward half: seed → meet.
        let mut steps = chain_to(&forward, &meet);
        // Backward half: meet → sink. An entry holds the edge OUT of its node,
        // which is the edge INTO the step after it.
        let mut link = backward.get(&meet).cloned().flatten();
        while let Some((next_id, edge)) = link {
            let Some(node) = back_nodes.get(&next_id) else {
                break;
            };
            steps.push(FlowStep {
                node: node.clone(),
                edge: Some(edge),
            });
            link = backward.get(&next_id).cloned().flatten();
        }
        let reaches_sink = steps
            .last()
            .is_some_and(|last| sinks.contains(&last.node.id));
        if steps.len() < 2 || !reaches_sink {
            return Ok(None);
        }
        return Ok(if steps.len() <= max_hops {
            Some(steps)
        } else {
            None
        });
    }
    Ok(None)
}

/// The call path among a query's named symbols. Any lookup failure answers
/// with an empty flow, as upstream's does.
pub fn resolve_named_symbol_flow(
    store: &Store,
    query: &str,
    opts: &NamedSymbolFlowOptions,
) -> NamedSymbolFlow {
    resolve_named_symbol_flow_in(store, query, opts, None)
}

/// [`resolve_named_symbol_flow`], reading a Go package qualifier also against
/// the `package` clause `go_packages` reads.
pub fn resolve_named_symbol_flow_in(
    store: &Store,
    query: &str,
    opts: &NamedSymbolFlowOptions,
    go_packages: Option<&GoPackages<'_>>,
) -> NamedSymbolFlow {
    resolve_flow(store, query, opts, go_packages).unwrap_or_default()
}

fn resolve_flow(
    store: &Store,
    query: &str,
    opts: &NamedSymbolFlowOptions,
    go_packages: Option<&GoPackages<'_>>,
) -> rusqlite::Result<NamedSymbolFlow> {
    let directed = opts.mode == FlowMode::Directed;
    let mut flow = resolve_named_tokens_in(store, query, opts, go_packages)?;
    if flow.named.len() < 2 {
        return Ok(flow);
    }
    let max_hops = opts.max_hops.unwrap_or(if directed {
        DIRECTED_MAX_HOPS
    } else {
        DEFAULT_MAX_HOPS
    });
    let max_bridge = opts.max_bridge.unwrap_or(if directed {
        usize::MAX
    } else {
        DEFAULT_MAX_BRIDGE
    });
    let max_chains = opts.max_chains.unwrap_or(1).max(1);
    let named_ids: HashSet<String> = flow.named.keys().cloned().collect();
    let traverser = GraphTraverser::new(store);

    let mut found: Vec<Vec<FlowStep>> = Vec::new();
    if directed {
        let from = normalize_token(opts.from.as_deref().unwrap_or(""));
        let to = normalize_token(opts.to.as_deref().unwrap_or(""));
        let from_ids = flow.token_nodes.get(&from).cloned().unwrap_or_default();
        let to_ids = flow.token_nodes.get(&to).cloned().unwrap_or_default();
        if from_ids.is_empty() || to_ids.is_empty() {
            return Ok(flow);
        }
        // Every candidate start is searched: the one that connects IS the
        // answer to which overload was meant.
        for id in &from_ids {
            let Some(seed) = flow.named.get(id) else {
                continue;
            };
            if let Some(steps) = walk_bidirectional(store, &traverser, seed, &to_ids, max_hops)? {
                found.push(steps);
            }
        }
    } else {
        let seeds: Vec<Node> = flow.named.values().take(MAX_SEEDS).cloned().collect();
        let mut cache = CalleeCache::new();
        for seed in &seeds {
            let walk = walk_calls(
                &traverser, &mut cache, seed, &named_ids, max_hops, max_bridge,
            )?;
            // Explore's rule: the DEEPEST named sink this seed can reach; of
            // two as deep, the one whose route passes more named symbols, as
            // in the walk (#2453).
            let mut deepest: Option<&WalkStep> = None;
            let mut deepest_key = None;
            for &key in &walk.reached {
                let at = &walk.steps[key];
                if deepest.is_none_or(|d| {
                    at.depth > d.depth || (at.depth == d.depth && at.named > d.named)
                }) {
                    deepest = Some(at);
                    deepest_key = Some(key);
                }
            }
            if let Some(key) = deepest_key {
                found.push(walk.chain(key));
            }
        }
    }
    if found.is_empty() {
        return Ok(flow);
    }
    if directed {
        found.sort_by_key(|steps| steps.len());
    } else {
        found.sort_by_key(|steps| std::cmp::Reverse(steps.len()));
    }
    // A chain that is a shorter run along one already kept is the same answer
    // twice; alternatives are for genuinely different routes.
    let mut kept: Vec<String> = Vec::new();
    for steps in found {
        let key = steps
            .iter()
            .map(|s| s.node.id.as_str())
            .collect::<Vec<_>>()
            .join(">");
        if kept
            .iter()
            .any(|other| *other == key || other.contains(&key))
        {
            continue;
        }
        kept.push(key);
        let call_sites = call_sites_of(&steps);
        flow.chains.push(FlowChain { steps, call_sites });
        if flow.chains.len() >= max_chains {
            break;
        }
    }
    Ok(flow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_symbol_shaped_deduped_and_extension_free() {
        assert_eq!(
            flow_tokens("how does cmd_serve reach Store::open_for_read, (main.rs) main.rs ab x.y"),
            vec![
                "how",
                "does",
                "cmd_serve",
                "reach",
                "Store::open_for_read",
                "main",
                "x.y"
            ]
        );
        assert_eq!(flow_tokens("a:b foo/bar 9abc abc.9"), vec!["abc.9"]);
        assert_eq!(normalize_token("handler.TS"), "handler");
        // The extension is anchored at the very end, before the trim.
        assert_eq!(normalize_token(" a.ts "), "a.ts");
        assert_eq!(normalize_token("Class.method"), "Class.method");
    }

    /// Upstream `__tests__/cjk-query-tokens.test.ts` "reads names in any
    /// script as explore and Flow tokens" (#516, #1262).
    #[test]
    fn flow_tokens_read_names_in_any_script() {
        assert_eq!(flow_tokens("入口 末端"), ["入口", "末端"]);
        assert_eq!(
            flow_tokens("寻路服务.计算路径 로그인"),
            ["寻路服务.计算路径", "로그인"]
        );
        assert_eq!(flow_tokens("NavMeshAgent类型 类"), ["NavMeshAgent", "类型"]);
        assert_eq!(flow_tokens("auth.ts état на"), ["auth", "état"]);
    }

    /// The token filter before #1262, uncapped (upstream's reference copy
    /// `oldNameTokens`, its regex verbatim with JavaScript's ASCII `\w`).
    fn ascii_name_tokens(query: &str) -> Vec<String> {
        let shaped = regex::Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*(?:(?:::|\.)[A-Za-z0-9_$]+)*$")
            .expect("reference regex");
        let mut out: Vec<String> = Vec::new();
        for raw in
            query.split(|c: char| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '[' | ']'))
        {
            let token = strip_file_extension(raw).trim();
            if token.len() >= 3 && shaped.is_match(token) && !out.iter().any(|t| t == token) {
                out.push(token.to_string());
            }
        }
        out
    }

    /// The words of upstream's ASCII corpus (`cjk-query-tokens.test.ts`), and
    /// four spellings that put a separator in the wrong place.
    const ASCII_WORDS: &[&str] = &[
        "how",
        "does",
        "the",
        "auth",
        "flow",
        "reach",
        "the",
        "database",
        "scrapeLoop",
        "run",
        "UserService",
        "getCallGraph",
        "build_report",
        "MAX_RETRIES",
        "REST",
        "HTTP2",
        "app.isPackaged",
        "Session.request",
        "pkg::run",
        "src/auth/session.ts",
        "Program.cs",
        "caching",
        "eviction",
        "handlers",
        "x",
        "is",
        "to",
        "refreshTokenService",
        "tokio",
        "poll",
        "Harness::poll",
        "fn/3",
        "mod:fn",
        "v2",
        "IOStream",
        "XMLHttpRequest",
        "$state",
        "items$",
        "_private",
        "__init__",
        "a1b2c3",
        "TODO:",
        "(foo)",
        "[bar]",
        "baz,",
        "qux;",
        "\"quoted\"",
        "it's",
        "e2e/*.spec.ts",
        "stage_apply::run",
        "C++",
        "node.js",
        "--flag",
        "snake_Case_Mixed",
        "ABCDef",
        "a:::b",
        "x..y",
        "Foo::",
        "::bar",
    ];

    /// Upstream's ASCII corpus: every word, a few questions, and every
    /// three-word window of the word list.
    fn ascii_corpus() -> Vec<String> {
        let mut corpus: Vec<String> = ASCII_WORDS.iter().map(|w| (*w).to_string()).collect();
        for q in [
            "how does the order state machine work",
            "DataRequest task validate",
            "entryPoint middleStep tailStep",
            "Engine.execEvalStmt Queryable.Querier fanout.Querier NewMergeQuerier",
            "why does getUserName return null when the cache is cold?",
            "trace triggerRender -> triggerUpdate in App.tsx",
            "what calls build_report and MAX_RETRIES (see utils/report.py:120)",
        ] {
            corpus.push(q.to_string());
        }
        for window in ASCII_WORDS.windows(3) {
            corpus.push(window.join(" "));
        }
        corpus
    }

    /// An ASCII query reads exactly as before #1262.
    #[test]
    fn an_ascii_query_gives_the_same_flow_tokens() {
        for q in ascii_corpus() {
            let mut old = ascii_name_tokens(&q);
            old.truncate(MAX_TOKENS);
            assert_eq!(flow_tokens(&q), old, "{q}");
        }
    }

    fn function(id: &str) -> Node {
        Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: "src/layers.ts".to_string(),
            language: codegraph_core::types::Language::TypeScript,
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
            updated_at: 0,
        }
    }

    fn call(source: &str, target: &str) -> Edge {
        call_at(source, target, 1)
    }

    fn call_at(source: &str, target: &str, line: i64) -> Edge {
        Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line: Some(line),
            col: Some(0),
            provenance: None,
        }
    }

    /// A route that beats one waiting at its own depth takes that one's place
    /// in the queue, so nodes are expanded in the order they were first
    /// reached: `first`, reached before `second`, is expanded before it and
    /// carries the Flow to `end`, though the route that wins `first` is found
    /// after `second`.
    #[test]
    fn a_better_route_keeps_the_place_its_node_was_reached_at() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("codegraph.db")).expect("open a store");
        let nodes: Vec<Node> = [
            "begin",
            "via_unnamed",
            "via_named",
            "first",
            "second",
            "end",
        ]
        .into_iter()
        .map(function)
        .collect();
        store.upsert_nodes(&nodes).expect("insert nodes");
        store
            .insert_edges(&[
                call_at("begin", "via_unnamed", 1),
                call_at("begin", "via_named", 2),
                call_at("via_unnamed", "first", 1),
                call_at("via_named", "second", 1),
                call_at("via_named", "first", 2),
                call_at("first", "end", 1),
                call_at("second", "end", 1),
            ])
            .expect("insert edges");
        let flow = resolve_named_symbol_flow(
            &store,
            "begin via_named first second end",
            &NamedSymbolFlowOptions::default(),
        );
        let lead: Vec<&str> = flow.chains[0]
            .steps
            .iter()
            .map(|s| s.node.id.as_str())
            .collect();
        assert_eq!(lead, ["begin", "via_named", "first", "end"]);
    }

    /// A seed over six layers of `width` functions, each calling eight in the
    /// next layer and four in the one after, so most functions are reached
    /// over many routes of each length and of several lengths. Every other
    /// function is named.
    fn layered_store(dir: &std::path::Path, width: usize) -> (Store, Node, HashSet<String>) {
        const LAYERS: usize = 6;
        let mut store = Store::open(&dir.join("codegraph.db")).expect("open a store");
        let seed = function("seed");
        let id = |layer: usize, i: usize| format!("l{layer}_{i}");
        let mut nodes = vec![seed.clone()];
        let mut edges = Vec::new();
        for layer in 0..LAYERS {
            for i in 0..width {
                nodes.push(function(&id(layer, i)));
                if layer == 0 {
                    edges.push(call("seed", &id(0, i)));
                }
                for k in 0..8 {
                    if layer + 1 < LAYERS {
                        edges.push(call(&id(layer, i), &id(layer + 1, (i * 7 + k) % width)));
                    }
                }
                for k in 0..4 {
                    if layer + 2 < LAYERS {
                        edges.push(call(&id(layer, i), &id(layer + 2, (i * 5 + k) % width)));
                    }
                }
            }
        }
        store.upsert_nodes(&nodes).expect("insert nodes");
        store.insert_edges(&edges).expect("insert edges");
        let named: HashSet<String> = nodes
            .iter()
            .enumerate()
            .filter(|(at, _)| at % 2 == 0)
            .map(|(_, n)| n.id.clone())
            .collect();
        (store, seed, named)
    }

    /// Many routes of one length and of several lengths reach each node: a
    /// node keeps only routes no other beats, at most one per depth and
    /// bridge streak, none passes a node twice, the visit cap still counts
    /// the nodes reached, and the walk ends quickly.
    #[test]
    fn the_routes_a_node_keeps_are_bounded() {
        for (width, bridge) in [(40, DEFAULT_MAX_BRIDGE), (400, DEFAULT_MAX_BRIDGE), (40, 3)] {
            let dir = tempfile::tempdir().unwrap();
            let (store, seed, named) = layered_store(dir.path(), width);
            let traverser = GraphTraverser::new(&store);
            let started = std::time::Instant::now();
            let walk = walk_calls(
                &traverser,
                &mut CalleeCache::new(),
                &seed,
                &named,
                DEFAULT_MAX_HOPS,
                bridge,
            )
            .expect("walk");
            let elapsed = started.elapsed();
            assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
            // The cap is checked before each expansion, which adds at most
            // the twelve callees of one function.
            assert!(walk.routes.len() < NAMED_VISIT_CAP + 12, "{width}");
            if width == 400 {
                assert!(
                    walk.routes.len() >= NAMED_VISIT_CAP,
                    "{}",
                    walk.routes.len()
                );
            }
            let most = walk.routes.values().map(Vec::len).max().unwrap_or(0);
            assert!(
                most > 1,
                "{width}/{bridge}: the walk kept one route per node"
            );
            assert!(
                most <= DEFAULT_MAX_HOPS * (bridge + 1),
                "{width}/{bridge}: {most} routes to one node"
            );
            for kept in walk.routes.values() {
                for &a in kept {
                    let ids: Vec<String> = walk.chain(a).into_iter().map(|s| s.node.id).collect();
                    let unique: HashSet<&String> = ids.iter().collect();
                    assert_eq!(unique.len(), ids.len(), "{ids:?}");
                    for &b in kept {
                        assert!(a == b || !walk.steps[a].beats(&walk.steps[b]));
                    }
                }
            }
        }
    }

    #[test]
    fn precise_tokens_look_like_references() {
        assert!(is_precise_token("Store::open"));
        assert!(is_precise_token("openForRead"));
        assert!(is_precise_token("Store"));
        assert!(is_precise_token("open_for_read"));
        assert!(!is_precise_token("open"));
    }

    #[test]
    fn the_container_segment_is_the_one_before_the_name() {
        assert_eq!(container_segment("pkg::Store::open"), "store");
        assert_eq!(container_segment("Store.open"), "store");
        assert_eq!(container_segment("open"), "");
    }
}
