//! A symbol's direct callers or callees, each with every edge that joins them
//! (upstream `getCallSites`, `src/graph/traversal.ts`, and
//! `src/graph/call-sites.ts`, #2909).
//!
//! [`GraphTraverser::get_callers`] and [`GraphTraverser::get_callees`] keep
//! one edge per neighbour and edge kind, which is what ranking, Flow, blast
//! radius, impact and the viewer read. A caller that calls the symbol on two
//! lines has two sites, though, each a line to edit when the symbol changes,
//! so the callers lists (`codegraph callers`, `codegraph_callers`) and the
//! `codegraph_node` trail read these rows instead: one per neighbour, in the
//! order `get_callers`/`get_callees` first list it, holding every edge, and
//! the symbol itself when it calls itself, flagged `recursive`.

use std::collections::{HashMap, HashSet};

use codegraph_core::types::{Edge, EdgeKind, Node};

use super::{CALL_EDGE_KINDS, GraphTraverser};

/// The call-site lines a callers list shows per caller before it counts the
/// rest (upstream `MCP_CALL_SITES_SHOWN` and `CLI_CALL_SITES_SHOWN`).
pub const CALL_SITES_SHOWN: usize = 10;

/// What makes two edges one site: source, target, kind, line and column.
pub type EdgeSite = (String, String, EdgeKind, Option<i64>, Option<i64>);

/// The [`EdgeSite`] of `edge`.
pub fn edge_site(edge: &Edge) -> EdgeSite {
    (
        edge.source.clone(),
        edge.target.clone(),
        edge.kind,
        edge.line,
        edge.col,
    )
}

/// Which neighbours [`GraphTraverser::get_call_sites`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSiteDirection {
    /// What calls the symbol: the sources of its incoming edges.
    Callers,
    /// What the symbol calls: the targets of its outgoing edges.
    Callees,
}

/// A direct caller (or callee) of a symbol with every edge between them.
#[derive(Debug, Clone)]
pub struct CallSiteRow {
    /// The caller, or for callees the callee.
    pub node: Node,
    /// Every edge between the two, once per site (source, target, kind, line
    /// and column), in the order they were read. The first is the edge
    /// `get_callers`/`get_callees` reports first for this neighbour.
    pub edges: Vec<Edge>,
    /// The symbol calls itself: this row's node is the symbol asked about.
    pub recursive: bool,
}

impl GraphTraverser<'_> {
    /// The direct callers (or callees) of `node_id`, one row per neighbour,
    /// each with every edge that joins them.
    pub fn get_call_sites(
        &self,
        node_id: &str,
        direction: CallSiteDirection,
    ) -> rusqlite::Result<Vec<CallSiteRow>> {
        let edges = match direction {
            CallSiteDirection::Callers => self.incoming_edges_kinds(node_id, &CALL_EDGE_KINDS)?,
            CallSiteDirection::Callees => self.outgoing_edges_kinds(node_id, &CALL_EDGE_KINDS)?,
        };
        if edges.is_empty() {
            return Ok(Vec::new());
        }
        let (ids, neighbour_of) = neighbours(&edges, direction);
        let nodes = self.store.nodes_by_ids(&ids)?;
        Ok(call_site_rows(node_id, edges, &ids, &neighbour_of, nodes))
    }
}

/// Each neighbour of `edges` once, in the order its first edge was read, and
/// the neighbour of every edge as an index into that list.
fn neighbours(edges: &[Edge], direction: CallSiteDirection) -> (Vec<String>, Vec<usize>) {
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut ids: Vec<String> = Vec::new();
    let neighbour_of = edges
        .iter()
        .map(|edge| {
            let id = neighbour(edge, direction);
            *index.entry(id).or_insert_with(|| {
                ids.push(id.to_string());
                ids.len() - 1
            })
        })
        .collect();
    (ids, neighbour_of)
}

/// The rows of `edges`, every edge read for `node_id` in one direction, with
/// their [`neighbours`]: one row per neighbour that has a node in `nodes`, in
/// that order, the node moved into it, holding each of its sites once, in the
/// order read. Every edge here has `node_id` at its other end, so the row and
/// the edge's kind, line and column are its whole site.
fn call_site_rows(
    node_id: &str,
    edges: Vec<Edge>,
    ids: &[String],
    neighbour_of: &[usize],
    mut nodes: HashMap<String, Node>,
) -> Vec<CallSiteRow> {
    let mut rows: Vec<CallSiteRow> = Vec::new();
    let row_of: Vec<Option<usize>> = ids
        .iter()
        .map(|id| {
            nodes.remove(id).map(|node| {
                rows.push(CallSiteRow {
                    recursive: node.id == node_id,
                    node,
                    edges: Vec::new(),
                });
                rows.len() - 1
            })
        })
        .collect();
    let mut sites: HashSet<(usize, EdgeKind, Option<i64>, Option<i64>)> =
        HashSet::with_capacity(edges.len());
    for (edge, &neighbour) in edges.into_iter().zip(neighbour_of) {
        let Some(at) = row_of[neighbour] else {
            continue;
        };
        if sites.insert((at, edge.kind, edge.line, edge.col)) {
            rows[at].edges.push(edge);
        }
    }
    rows
}

/// The end of `edge` that is not the symbol asked about.
fn neighbour(edge: &Edge, direction: CallSiteDirection) -> &str {
    match direction {
        CallSiteDirection::Callers => &edge.source,
        CallSiteDirection::Callees => &edge.target,
    }
}

/// The lines `edges` sit on, ascending, once each. An edge with no line (or
/// line 0) adds none.
pub fn call_site_lines<'a>(edges: impl IntoIterator<Item = &'a Edge>) -> Vec<i64> {
    let mut lines: Vec<i64> = edges
        .into_iter()
        .filter_map(|edge| edge.line)
        .filter(|&line| line > 0)
        .collect();
    lines.sort_unstable();
    lines.dedup();
    lines
}

/// `9, 10, 14`, or past `max` lines `9, 10, 14, +7 more`.
pub fn format_call_site_lines(lines: &[i64], max: usize) -> String {
    let shown = lines
        .iter()
        .take(max)
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if lines.len() > max {
        format!("{shown}, +{} more", lines.len() - max)
    } else {
        shown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{Language, NodeKind};

    fn at(line: Option<i64>) -> Edge {
        Edge {
            id: None,
            source: "function:a".to_string(),
            target: "function:b".to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line,
            col: None,
            provenance: None,
        }
    }

    fn site(source: &str, target: &str, kind: EdgeKind, line: i64, col: i64) -> Edge {
        Edge {
            source: source.to_string(),
            target: target.to_string(),
            kind,
            line: Some(line),
            col: Some(col),
            ..at(None)
        }
    }

    fn node(id: &str) -> Node {
        Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: "src/report.ts".to_string(),
            language: Language::TypeScript,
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
            updated_at: 1,
        }
    }

    /// The rows of `edges` read for `node_id`, as (neighbour, recursive,
    /// sites as kind, line and column).
    fn rows_of(
        node_id: &str,
        direction: CallSiteDirection,
        edges: Vec<Edge>,
        known: &[&str],
    ) -> Vec<(String, bool, Vec<(EdgeKind, Option<i64>, Option<i64>)>)> {
        let (ids, neighbour_of) = neighbours(&edges, direction);
        let nodes = known
            .iter()
            .map(|id| (id.to_string(), node(id)))
            .collect::<HashMap<_, _>>();
        call_site_rows(node_id, edges, &ids, &neighbour_of, nodes)
            .into_iter()
            .map(|row| {
                let sites = row
                    .edges
                    .iter()
                    .map(|edge| (edge.kind, edge.line, edge.col))
                    .collect();
                (row.node.id, row.recursive, sites)
            })
            .collect()
    }

    /// A site is a neighbour, a kind, a line and a column. Two edges from one
    /// caller at the same line and column are one site, kept once in the
    /// order first read; another column on that line, another kind at the
    /// same place and another caller at the same place are each a site of
    /// their own. An edge whose neighbour has no node is left out. The same
    /// holds for callees.
    #[test]
    fn a_neighbours_sites_are_kept_once_each_in_the_order_read() {
        use EdgeKind::{Calls, References};
        let (log, build, once, ghost) = ("method:log", "method:build", "function:once", "x:gone");
        let callers = vec![
            site(build, log, Calls, 9, 4),
            site(build, log, Calls, 9, 4),
            site(ghost, log, Calls, 5, 1),
            site(build, log, Calls, 9, 12),
            site(once, log, Calls, 9, 4),
            site(log, log, Calls, 3, 8),
            site(build, log, References, 9, 4),
            site(log, log, Calls, 3, 8),
            site(build, log, Calls, 9, 4),
        ];
        let build_sites = vec![
            (Calls, Some(9), Some(4)),
            (Calls, Some(9), Some(12)),
            (References, Some(9), Some(4)),
        ];
        assert_eq!(
            rows_of(
                log,
                CallSiteDirection::Callers,
                callers,
                &[log, build, once]
            ),
            [
                (build.to_string(), false, build_sites.clone()),
                (once.to_string(), false, vec![(Calls, Some(9), Some(4))]),
                (log.to_string(), true, vec![(Calls, Some(3), Some(8))]),
            ]
        );
        let callees = vec![
            site(build, log, Calls, 9, 4),
            site(build, once, Calls, 9, 4),
            site(build, log, Calls, 9, 4),
            site(build, log, Calls, 9, 12),
            site(build, log, References, 9, 4),
            site(build, ghost, Calls, 9, 4),
        ];
        assert_eq!(
            rows_of(
                build,
                CallSiteDirection::Callees,
                callees,
                &[log, build, once]
            ),
            [
                (log.to_string(), false, build_sites),
                (once.to_string(), false, vec![(Calls, Some(9), Some(4))]),
            ]
        );
    }

    #[test]
    fn call_site_lines_are_ascending_once_each_and_skip_edges_without_a_line() {
        let edges = [
            at(Some(10)),
            at(Some(9)),
            at(None),
            at(Some(10)),
            at(Some(0)),
        ];
        assert_eq!(call_site_lines(&edges), [9, 10]);
        assert!(call_site_lines(&[at(None)]).is_empty());
    }

    #[test]
    fn call_site_lines_past_the_cap_are_counted() {
        assert_eq!(format_call_site_lines(&[9, 10], 10), "9, 10");
        assert_eq!(format_call_site_lines(&[4, 5, 6], 3), "4, 5, 6");
        assert_eq!(
            format_call_site_lines(&[4, 5, 6, 7, 8], 3),
            "4, 5, 6, +2 more"
        );
        assert_eq!(format_call_site_lines(&[], 3), "");
    }
}
