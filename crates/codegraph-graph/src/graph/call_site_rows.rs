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
        let neighbour = |edge: &Edge| -> String {
            match direction {
                CallSiteDirection::Callers => edge.source.clone(),
                CallSiteDirection::Callees => edge.target.clone(),
            }
        };
        let ids: Vec<String> = edges.iter().map(neighbour).collect();
        let nodes = self.store.nodes_by_ids(&ids)?;
        let mut rows: Vec<CallSiteRow> = Vec::new();
        let mut row_of: HashMap<String, usize> = HashMap::new();
        let mut sites: HashSet<EdgeSite> = HashSet::new();
        for edge in edges {
            let Some(node) = nodes.get(&neighbour(&edge)) else {
                continue;
            };
            if !sites.insert(edge_site(&edge)) {
                continue;
            }
            let at = match row_of.get(&node.id) {
                Some(&at) => at,
                None => {
                    row_of.insert(node.id.clone(), rows.len());
                    rows.push(CallSiteRow {
                        node: node.clone(),
                        edges: Vec::new(),
                        recursive: node.id == node_id,
                    });
                    rows.len() - 1
                }
            };
            rows[at].edges.push(edge);
        }
        Ok(rows)
    }
}

/// The lines `edges` sit on, ascending, once each. An edge with no line (or
/// line 0) adds none.
pub fn call_site_lines(edges: &[Edge]) -> Vec<i64> {
    let mut lines: Vec<i64> = edges
        .iter()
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
