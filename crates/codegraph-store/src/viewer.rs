//! Read-only aggregate queries the browser viewer (`codegraph-ui`) answers from.
//!
//! Each is a port of the upstream query the viewer's server calls
//! (`src/db/queries.ts`, `v1.6.1`), named after it. All of them are SELECTs: the
//! viewer never writes the index.

use std::collections::{HashMap, HashSet};

use codegraph_core::types::{Edge, EdgeKind, Node, NodeKind, UnresolvedRef};
use rusqlite::{ToSql, params};

use crate::connection::Store;
use crate::queries::{SQLITE_PARAM_CHUNK_SIZE, row_to_edge, row_to_node, row_to_unresolved_ref};

/// One executable root, as `getTopCallingFiles` ranks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopCallingFile {
    pub node_id: String,
    pub file_path: String,
    pub calls: i64,
    pub reaches: i64,
    pub score: i64,
}

/// One route → handler row, as `getRoutingManifest` selects it (before the
/// test/generated filter, which needs file classification the caller owns).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingRow {
    pub url: String,
    pub route_id: String,
    pub route_file: String,
    pub route_line: i64,
    pub handler: String,
    pub handler_file: String,
    pub handler_line: i64,
    pub handler_kind: String,
}

/// Cross-file edge counts by file pair, kind and symbol names — the input the
/// module map folds into module links (upstream `aggregateModuleGraph`'s single
/// pass, grouped at file rather than module level so no temp table is needed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePairEdgeRow {
    pub source_file: String,
    pub target_file: String,
    pub kind: EdgeKind,
    pub from_name: String,
    pub to_name: String,
    /// Edges at or above the confidence floor.
    pub count: i64,
    /// Of those, the ones resolved by declaration (import / qualified name /
    /// extends / implements / confident instance-method).
    pub declared: i64,
    /// Edges below the confidence floor.
    pub uncertain: i64,
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

fn unique(ids: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    ids.iter()
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect()
}

/// The last segment of a (possibly qualified) reference name — what a plain
/// node name could match: `util.greet` → `greet`, `mod::fn` → `fn`, and for an
/// Erlang ref with a written arity (`mod::fn/2`) the arity-less name.
pub fn reference_name_tail(reference_name: &str) -> &str {
    let base = match reference_name.rsplit_once('/') {
        Some((head, arity))
            if !head.is_empty()
                && (1..=3).contains(&arity.len())
                && arity.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => reference_name,
    };
    match base.rfind(['.', ':']) {
        Some(at) => &base[at + 1..],
        None => base,
    }
}

impl Store {
    /// `getStats`' edge histogram: `SELECT kind, COUNT(*) FROM edges GROUP BY kind`.
    pub fn edge_counts_by_kind(&self) -> rusqlite::Result<Vec<(String, i64)>> {
        let mut stmt = self
            .connection()
            .prepare("SELECT kind, COUNT(*) FROM edges GROUP BY kind ORDER BY kind")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// `getLastIndexedAt`: the most recent `indexed_at` across files.
    pub fn last_indexed_at(&self) -> rusqlite::Result<Option<i64>> {
        self.connection()
            .query_row("SELECT MAX(indexed_at) FROM files", [], |row| {
                row.get::<_, Option<f64>>(0)
            })
            .map(|v| v.map(|f| f as i64))
    }

    /// `getIndexRevision`: `(MAX(indexed_at), COUNT(*))` over files — moves on a
    /// sync that only deletes, which `MAX` alone would miss.
    pub fn index_revision(&self) -> rusqlite::Result<(Option<i64>, i64)> {
        self.connection()
            .query_row("SELECT MAX(indexed_at), COUNT(*) FROM files", [], |row| {
                Ok((row.get::<_, Option<f64>>(0)?.map(|f| f as i64), row.get(1)?))
            })
    }

    /// `getFilesIndexedSince`: files re-indexed strictly after `since`, newest
    /// first, capped at `limit`, with the true total.
    pub fn files_indexed_since(
        &self,
        since: i64,
        limit: i64,
    ) -> rusqlite::Result<(Vec<String>, i64)> {
        let total: i64 = self.connection().query_row(
            "SELECT COUNT(*) FROM files WHERE indexed_at > ?",
            [since],
            |row| row.get(0),
        )?;
        let mut stmt = self.connection().prepare(
            "SELECT path FROM files WHERE indexed_at > ? ORDER BY indexed_at DESC, path LIMIT ?",
        )?;
        let rows = stmt.query_map(params![since, limit.max(0)], |row| row.get::<_, String>(0))?;
        Ok((rows.collect::<rusqlite::Result<Vec<_>>>()?, total))
    }

    /// `countGeneratedFiles`: files flagged tool-generated.
    pub fn generated_file_count(&self) -> rusqlite::Result<i64> {
        self.connection().query_row(
            "SELECT COUNT(*) FROM files WHERE generated = 1",
            [],
            |row| row.get(0),
        )
    }

    /// `PRAGMA journal_mode`.
    pub fn journal_mode(&self) -> rusqlite::Result<String> {
        self.connection()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
    }

    fn batched_edges(
        &self,
        column: &str,
        ids: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        let ids = unique(ids);
        let mut out = Vec::new();
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let mut sql = format!(
                "SELECT * FROM edges WHERE {column} IN ({})",
                placeholders(chunk.len())
            );
            let mut values: Vec<&dyn ToSql> = chunk.iter().map(|id| id as &dyn ToSql).collect();
            let kind_strs: Vec<&'static str> = kinds.iter().map(|k| k.as_str()).collect();
            if !kind_strs.is_empty() {
                sql.push_str(&format!(" AND kind IN ({})", placeholders(kind_strs.len())));
                values.extend(kind_strs.iter().map(|k| k as &dyn ToSql));
            }
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), row_to_edge)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// `getOutgoingEdgesFrom`: every edge out of any of `ids`, optionally only
    /// of `kinds`, one batched query per chunk.
    pub fn outgoing_edges_from(
        &self,
        ids: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        self.batched_edges("source", ids, kinds)
    }

    /// `getIncomingEdgesTo`: the mirror of [`Self::outgoing_edges_from`].
    pub fn incoming_edges_to(
        &self,
        ids: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<Edge>> {
        self.batched_edges("target", ids, kinds)
    }

    /// Edge counts per id in `column`, the edges `filter` (an `AND …`
    /// clause, or empty) keeps.
    fn batched_counts(
        &self,
        column: &str,
        filter: &str,
        ids: &[String],
    ) -> rusqlite::Result<HashMap<String, i64>> {
        let ids = unique(ids);
        let mut out = HashMap::new();
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT {column}, COUNT(*) FROM edges WHERE {column} IN ({}) {filter} GROUP BY {column}",
                placeholders(chunk.len())
            );
            let values: Vec<&dyn ToSql> = chunk.iter().map(|id| id as &dyn ToSql).collect();
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (id, count) = row?;
                out.insert(id, count);
            }
        }
        Ok(out)
    }

    /// `countIncomingEdges` (`getFanIn`): incoming edge count per id, a
    /// test's request onto a route left out (upstream #2100): forty tests
    /// hitting one endpoint make it no hub. The condition is upstream's; the
    /// metadata is compact JSON, so the key and value appear as written.
    pub fn count_incoming_edges(&self, ids: &[String]) -> rusqlite::Result<HashMap<String, i64>> {
        self.batched_counts(
            "target",
            "AND (metadata IS NULL OR metadata NOT LIKE '%\"synthesizedBy\":\"test-request\"%')",
            ids,
        )
    }

    /// `countOutgoingEdges` (`getFanOut`): outgoing edge count per id.
    pub fn count_outgoing_edges(&self, ids: &[String]) -> rusqlite::Result<HashMap<String, i64>> {
        self.batched_counts("source", "", ids)
    }

    /// `getTopDependedOn`: the nodes with the most distinct dependents.
    pub fn top_depended_on(&self, limit: i64) -> rusqlite::Result<Vec<(String, i64)>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.connection().prepare(
            "SELECT target, COUNT(DISTINCT source) AS dependents
               FROM edges
              WHERE kind != 'contains' AND source != target
           GROUP BY target
           ORDER BY dependents DESC, target
              LIMIT ?",
        )?;
        let rows = stmt.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// `getTopCallingFiles`: files that run something at module level, ranked by
    /// calls × (1 + distinct other files their symbols reach).
    pub fn top_calling_files(&self, limit: i64) -> rusqlite::Result<Vec<TopCallingFile>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.connection().prepare(
            "WITH tops AS (
                 SELECT n.id AS file_id, n.id AS src
                   FROM nodes n
                  WHERE n.kind = 'file'
                 UNION ALL
                 SELECT c.source AS file_id, c.target AS src
                   FROM edges c
                   JOIN nodes f ON f.id = c.source
                   JOIN nodes v ON v.id = c.target
                  WHERE c.kind = 'contains'
                    AND f.kind = 'file'
                    AND v.kind IN ('variable', 'constant')
             ),
             runs AS (
                 SELECT t.file_id AS id, COUNT(*) AS calls
                   FROM tops t
                   JOIN edges e ON e.source = t.src
                  WHERE e.kind IN ('calls', 'instantiates')
               GROUP BY t.file_id
             ),
             cand AS (
                 SELECT r.id AS id, n.file_path AS fp, r.calls AS calls
                   FROM runs r JOIN nodes n ON n.id = r.id
             ),
             wires AS (
                 SELECT sn.file_path AS fp, COUNT(DISTINCT tn.file_path) AS reaches
                   FROM edges e
                   JOIN nodes sn ON sn.id = e.source
                   JOIN nodes tn ON tn.id = e.target
                  WHERE e.kind != 'contains'
                    AND sn.file_path <> tn.file_path
                    AND sn.file_path IN (SELECT fp FROM cand)
               GROUP BY sn.file_path
             )
             SELECT c.id, c.fp, c.calls, COALESCE(w.reaches, 0),
                    c.calls * (1 + COALESCE(w.reaches, 0)) AS score
               FROM cand c LEFT JOIN wires w ON w.fp = c.fp
           ORDER BY score DESC, c.calls DESC, c.fp
              LIMIT ?",
        )?;
        let rows = stmt.query_map([limit], |row| {
            Ok(TopCallingFile {
                node_id: row.get(0)?,
                file_path: row.get(1)?,
                calls: row.get(2)?,
                reaches: row.get(3)?,
                score: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// `getFileDependentCounts`: distinct other files depending on each file.
    pub fn file_dependent_counts(&self, paths: &[String]) -> rusqlite::Result<Vec<(String, i64)>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let json = serde_json::to_string(paths).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = self.connection().prepare(
            "SELECT tn.file_path, COUNT(DISTINCT sn.file_path)
               FROM edges e
               JOIN nodes tn ON tn.id = e.target
               JOIN nodes sn ON sn.id = e.source
              WHERE e.kind != 'contains'
                AND tn.file_path IN (SELECT value FROM json_each(?))
                AND sn.file_path <> tn.file_path
           GROUP BY tn.file_path
           ORDER BY tn.file_path",
        )?;
        let rows = stmt.query_map([json], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// `getFileReachCounts`: per file, the distinct other files its symbols reach
    /// and the number of such references.
    pub fn file_reach_counts(&self, paths: &[String]) -> rusqlite::Result<Vec<(String, i64, i64)>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let json = serde_json::to_string(paths).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = self.connection().prepare(
            "SELECT sn.file_path, COUNT(DISTINCT tn.file_path), COUNT(*)
               FROM nodes sn
               JOIN edges e ON e.source = sn.id
               JOIN nodes tn ON tn.id = e.target
              WHERE sn.file_path IN (SELECT value FROM json_each(?))
                AND e.kind != 'contains'
                AND tn.file_path <> sn.file_path
           GROUP BY sn.file_path
           ORDER BY sn.file_path",
        )?;
        let rows = stmt.query_map([json], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }

    /// `getFileNodes`: the `file` nodes of `paths`.
    pub fn file_nodes(&self, paths: &[String]) -> rusqlite::Result<Vec<Node>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let json = serde_json::to_string(paths).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = self.connection().prepare(
            "SELECT * FROM nodes WHERE kind = 'file' AND file_path IN (SELECT value FROM json_each(?)) ORDER BY file_path",
        )?;
        let rows = stmt.query_map([json], row_to_node)?;
        rows.collect()
    }

    /// `getNodesByFiles`: every node in any of `paths`, one chunked `IN` query
    /// per chunk rather than one query per file (#1975). Ordered by file, line
    /// and id, so a caller that keys these by location resolves ties the same
    /// way on every run.
    pub fn nodes_in_files(&self, paths: &[String]) -> rusqlite::Result<Vec<Node>> {
        let paths = unique(paths);
        let mut out = Vec::new();
        for chunk in paths.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT * FROM nodes WHERE file_path IN ({}) ORDER BY file_path, start_line, id",
                placeholders(chunk.len())
            );
            let values: Vec<&dyn ToSql> = chunk.iter().map(|p| p as &dyn ToSql).collect();
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), row_to_node)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// `getStats().nodesByKind[kind]`: how many nodes of one kind the index holds.
    pub fn count_nodes_of_kind(&self, kind: NodeKind) -> rusqlite::Result<i64> {
        self.connection().query_row(
            "SELECT COUNT(*) FROM nodes WHERE kind = ?",
            [kind.as_str()],
            |row| row.get(0),
        )
    }

    /// `getNodesByNamePrefix`: nodes whose name starts with `prefix`, by index
    /// range scan (a LIKE would skip `idx_nodes_name`).
    pub fn nodes_by_name_prefix(&self, prefix: &str, limit: i64) -> rusqlite::Result<Vec<Node>> {
        let upper = format!("{prefix}\u{ffff}");
        let mut stmt = self.connection().prepare(
            "SELECT * FROM nodes WHERE name >= ? AND name < ? ORDER BY name, id LIMIT ?",
        )?;
        let rows = stmt.query_map(params![prefix, upper, limit], row_to_node)?;
        rows.collect()
    }

    /// `getNodesByKind`, in upstream's canonical order.
    pub fn nodes_of_kind_ordered(&self, kind: NodeKind) -> rusqlite::Result<Vec<Node>> {
        let mut stmt = self
            .connection()
            .prepare("SELECT * FROM nodes WHERE kind = ? ORDER BY file_path, start_line, id")?;
        let rows = stmt.query_map([kind.as_str()], row_to_node)?;
        rows.collect()
    }

    /// `getRoutingManifest(limit, perRoute)`'s SELECT (upstream `33dc2ae7`):
    /// route → handler rows of the first `routes` routes that serve anything,
    /// in file and line order, with every row of each. A route has a row per
    /// symbol it reaches, so a limit on rows let one inline handler's calls
    /// take the other routes' places. A screen in a Vue app is served by a
    /// `component` (upstream #2267).
    pub fn routing_manifest_rows(&self, routes: i64) -> rusqlite::Result<Vec<RoutingRow>> {
        let mut stmt = self.connection().prepare(
            "SELECT r.name, r.id, r.file_path, r.start_line,
                    h.name, h.file_path, h.start_line, h.kind
               FROM nodes r
               JOIN edges e ON e.source = r.id
               JOIN nodes h ON e.target = h.id
              WHERE r.kind = 'route'
                AND e.kind IN ('references', 'calls')
                AND h.kind IN ('function', 'method', 'class', 'constant', 'variable', 'component')
                AND r.id IN (
                    SELECT s.id FROM nodes s
                     WHERE s.kind = 'route'
                       AND EXISTS (
                           SELECT 1 FROM edges se JOIN nodes sh ON se.target = sh.id
                            WHERE se.source = s.id
                              AND se.kind IN ('references', 'calls')
                              AND sh.kind IN ('function', 'method', 'class', 'constant', 'variable', 'component'))
                  ORDER BY s.file_path, s.start_line, s.id
                     LIMIT ?)
           ORDER BY r.file_path, r.start_line, r.id, h.id",
        )?;
        let rows = stmt.query_map([routes], |row| {
            Ok(RoutingRow {
                url: row.get(0)?,
                route_id: row.get(1)?,
                route_file: row.get(2)?,
                route_line: row.get(3)?,
                handler: row.get(4)?,
                handler_file: row.get(5)?,
                handler_line: row.get(6)?,
                handler_kind: row.get(7)?,
            })
        })?;
        rows.collect()
    }

    /// The module map's single pass, grouped by FILE pair, kind and the two
    /// symbol names (upstream groups by module pair; the caller maps files to
    /// modules and folds, which is the same sum without a temp table).
    pub fn cross_file_edge_rows(
        &self,
        kinds: &[EdgeKind],
        min_confidence: f64,
    ) -> rusqlite::Result<Vec<FilePairEdgeRow>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let confidence = "COALESCE(json_extract(e.metadata, '$.confidence'), 1)";
        let declared = format!(
            "(json_extract(e.metadata, '$.resolvedBy') IN ('import', 'qualified-name') \
              OR e.kind IN ('extends', 'implements') \
              OR (json_extract(e.metadata, '$.resolvedBy') = 'instance-method' AND {confidence} >= 0.9))"
        );
        let sql = format!(
            "SELECT sn.file_path, tn.file_path, e.kind, sn.name, tn.name,
                    SUM(CASE WHEN {confidence} >= ?1 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN {confidence} >= ?1 AND {declared} THEN 1 ELSE 0 END),
                    SUM(CASE WHEN {confidence} <  ?1 THEN 1 ELSE 0 END)
               FROM edges e
               JOIN nodes sn ON sn.id = e.source
               JOIN nodes tn ON tn.id = e.target
              WHERE e.kind IN (SELECT value FROM json_each(?2))
                AND sn.file_path <> tn.file_path
           GROUP BY sn.file_path, tn.file_path, e.kind, sn.name, tn.name
           ORDER BY sn.file_path, tn.file_path, e.kind, sn.name, tn.name"
        );
        let kinds_json =
            serde_json::to_string(&kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_string());
        let mut stmt = self.connection().prepare(&sql)?;
        let rows = stmt.query_map(params![min_confidence, kinds_json], |row| {
            let kind: String = row.get(2)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                kind,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (source_file, target_file, kind, from_name, to_name, count, declared, uncertain) =
                row?;
            let Some(kind) = EdgeKind::ALL.into_iter().find(|k| k.as_str() == kind) else {
                continue;
            };
            out.push(FilePairEdgeRow {
                source_file,
                target_file,
                kind,
                from_name,
                to_name,
                count,
                declared,
                uncertain,
            });
        }
        Ok(out)
    }

    /// `getCrossFileDependencyPairs`: every ordered pair of distinct files where
    /// one reaches into the other at or above `min_confidence`.
    pub fn cross_file_dependency_pairs(
        &self,
        min_confidence: f64,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.connection().prepare(
            "SELECT DISTINCT sn.file_path, tn.file_path
               FROM edges e
               JOIN nodes sn ON sn.id = e.source
               JOIN nodes tn ON tn.id = e.target
              WHERE e.kind <> 'contains'
                AND sn.file_path <> tn.file_path
                AND COALESCE(json_extract(e.metadata, '$.confidence'), 1) >= ?
           ORDER BY sn.file_path, tn.file_path",
        )?;
        let rows = stmt.query_map([min_confidence], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// `getUnreferencedNodes`: symbols of `kinds` that no non-`contains` edge
    /// points at, with their file's generated flag — the dead-code candidates.
    pub fn unreferenced_nodes(
        &self,
        kinds: &[NodeKind],
        limit: i64,
    ) -> rusqlite::Result<Vec<(Node, bool)>> {
        if kinds.is_empty() || limit <= 0 {
            return Ok(Vec::new());
        }
        let kinds_json =
            serde_json::to_string(&kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_string());
        let mut stmt = self.connection().prepare(
            "SELECT n.*, COALESCE(f.generated, 0) AS file_generated
               FROM nodes n
               LEFT JOIN files f ON f.path = n.file_path
              WHERE n.kind IN (SELECT value FROM json_each(?1))
                AND NOT EXISTS (
                      SELECT 1 FROM edges e
                       WHERE e.target = n.id AND e.kind != 'contains' AND e.source != n.id
                    )
           ORDER BY n.file_path, n.start_line, n.name, n.id
              LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![kinds_json, limit], |row| {
            Ok((row_to_node(row)?, row.get::<_, i64>("file_generated")? != 0))
        })?;
        rows.collect()
    }

    /// `getUnresolvedNamesAmong`: which of `names` the index holds an
    /// unresolved reference to, matched on the reference name AND on its tail
    /// (`util.greet` → `greet`, `mod::fn` → `fn`, Erlang `f/1` → `f`), because
    /// the question is "could this be the name we failed to follow", and a maybe
    /// counts as a yes. One pass over the distinct reference names (the schema
    /// carries no tail column, and the name index covers the scan).
    pub fn unresolved_names_among(&self, names: &[String]) -> rusqlite::Result<HashSet<String>> {
        let wanted: HashSet<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|n| !n.is_empty())
            .collect();
        let mut found = HashSet::new();
        if wanted.is_empty() {
            return Ok(found);
        }
        let mut stmt = self
            .connection()
            .prepare("SELECT DISTINCT reference_name FROM unresolved_refs")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            let name = row?;
            if wanted.contains(name.as_str()) {
                found.insert(name.clone());
            }
            let tail = reference_name_tail(&name);
            if wanted.contains(tail) {
                found.insert(tail.to_string());
            }
        }
        Ok(found)
    }

    /// `getUnresolvedSupertypeSourcesAmong`: which of `ids` extend or implement
    /// a type the resolver could not follow — the one record that an ancestor
    /// outside the index exists (#1973).
    pub fn unresolved_supertype_sources_among(
        &self,
        ids: &[String],
    ) -> rusqlite::Result<HashSet<String>> {
        Ok(self
            .unresolved_reference_names_from(ids, &[EdgeKind::Extends, EdgeKind::Implements])?
            .into_keys()
            .collect())
    }

    /// `getUnresolvedReferenceNamesFrom`: the names each of `ids` holds an
    /// unresolved reference of `kinds` to, sorted. A reference into code
    /// outside the index leaves no edge, only this row: a decorator imported
    /// from a framework (`@HostListener`, `@Cron`) or an interface named in an
    /// `implements` clause. Pending rows count with failed ones. Ids with no
    /// such row are absent. Chunked probe over `idx_unresolved_from_node`.
    pub fn unresolved_reference_names_from(
        &self,
        ids: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<HashMap<String, Vec<String>>> {
        let ids = unique(ids);
        let mut found: HashMap<String, Vec<String>> = HashMap::new();
        if ids.is_empty() || kinds.is_empty() {
            return Ok(found);
        }
        let kind_strs: Vec<&'static str> = kinds.iter().map(|k| k.as_str()).collect();
        for chunk in ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT DISTINCT from_node_id, reference_name FROM unresolved_refs
                  WHERE from_node_id IN ({})
                    AND reference_kind IN ({})",
                placeholders(chunk.len()),
                placeholders(kind_strs.len())
            );
            let mut values: Vec<&dyn ToSql> = chunk.iter().map(|id| id as &dyn ToSql).collect();
            values.extend(kind_strs.iter().map(|k| k as &dyn ToSql));
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, name) = row?;
                found.entry(id).or_default().push(name);
            }
        }
        for names in found.values_mut() {
            names.sort();
            names.dedup();
        }
        Ok(found)
    }

    /// `getUnresolvedReferenceSourcesNamed`: every node holding an unresolved
    /// reference of `kinds` to each of `names`, the mirror of
    /// [`Self::unresolved_reference_names_from`] keyed by the name. For
    /// `implements`, every class that names an interface outside the index.
    /// Names nothing refers to are absent. Chunked probe over
    /// `idx_unresolved_name`.
    pub fn unresolved_reference_sources_named(
        &self,
        names: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<HashMap<String, HashSet<String>>> {
        let names: Vec<String> = unique(names)
            .into_iter()
            .filter(|name| !name.is_empty())
            .collect();
        let mut found: HashMap<String, HashSet<String>> = HashMap::new();
        if names.is_empty() || kinds.is_empty() {
            return Ok(found);
        }
        let kind_strs: Vec<&'static str> = kinds.iter().map(|k| k.as_str()).collect();
        for chunk in names.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT DISTINCT reference_name, from_node_id FROM unresolved_refs
                  WHERE reference_name IN ({})
                    AND reference_kind IN ({})",
                placeholders(chunk.len()),
                placeholders(kind_strs.len())
            );
            let mut values: Vec<&dyn ToSql> = chunk.iter().map(|name| name as &dyn ToSql).collect();
            values.extend(kind_strs.iter().map(|k| k as &dyn ToSql));
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (name, id) = row?;
                found.entry(name).or_default().insert(id);
            }
        }
        Ok(found)
    }

    /// `getAmbiguousReferencedNames`: which of `names` are carried by MORE THAN
    /// ONE symbol, at least one of which something points at (self-edges
    /// counted — a self-edge is the fingerprint of a same-file mis-resolution).
    pub fn ambiguous_referenced_names(
        &self,
        names: &[String],
    ) -> rusqlite::Result<HashSet<String>> {
        let names: Vec<String> = unique(names)
            .into_iter()
            .filter(|n| !n.is_empty())
            .collect();
        let mut found = HashSet::new();
        for chunk in names.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT name FROM (
                     SELECT n.name AS name,
                            EXISTS (SELECT 1 FROM edges e WHERE e.target = n.id AND e.kind != 'contains') AS referenced
                       FROM nodes n
                      WHERE n.name IN ({})
                 )
               GROUP BY name
                 HAVING COUNT(*) > 1 AND SUM(referenced) > 0",
                placeholders(chunk.len())
            );
            let values: Vec<&dyn ToSql> = chunk.iter().map(|n| n as &dyn ToSql).collect();
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| row.get::<_, String>(0))?;
            for row in rows {
                found.insert(row?);
            }
        }
        Ok(found)
    }

    /// `getLanguagesWithExports`: which of `languages` the index records an
    /// export marker for. A language with none (Rust `pub` is not recorded;
    /// Python and C have no such concept) is one the exported filter cannot run
    /// on, and the caller must say so rather than claim outside-unreachability.
    pub fn languages_with_exports(
        &self,
        languages: &[String],
    ) -> rusqlite::Result<HashSet<String>> {
        let languages: Vec<String> = unique(languages)
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect();
        let mut found = HashSet::new();
        for chunk in languages.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT language, MAX(is_exported) FROM nodes WHERE language IN ({}) GROUP BY language",
                placeholders(chunk.len())
            );
            let values: Vec<&dyn ToSql> = chunk.iter().map(|l| l as &dyn ToSql).collect();
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
            })?;
            for row in rows {
                let (language, any) = row?;
                if any == Some(1) {
                    found.insert(language);
                }
            }
        }
        Ok(found)
    }

    /// The names the references that resolved at these sites were written
    /// with — `prisma.user.create` where the edge only says `create` — by
    /// `(from_node_id, line, col)`, each site's names in id order. Upstream
    /// keeps the name on a `calls` edge's metadata (`refName`); this index
    /// keeps it on the resolved reference. One query per chunk of sources,
    /// through `idx_resolved_refs_site`.
    pub fn resolved_reference_names_at(
        &self,
        sites: &[(String, i64, i64)],
    ) -> rusqlite::Result<HashMap<(String, i64, i64), Vec<String>>> {
        let mut out: HashMap<(String, i64, i64), Vec<String>> = HashMap::new();
        if sites.is_empty() {
            return Ok(out);
        }
        let wanted: std::collections::HashSet<(&str, i64, i64)> = sites
            .iter()
            .map(|(source, line, col)| (source.as_str(), *line, *col))
            .collect();
        let sources: Vec<String> = sites.iter().map(|(source, _, _)| source.clone()).collect();
        for chunk in unique(&sources).chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let sql = format!(
                "SELECT from_node_id, line, col, reference_name FROM resolved_refs WHERE from_node_id IN ({}) ORDER BY from_node_id, line, col, id",
                placeholders(chunk.len())
            );
            let values: Vec<&dyn ToSql> = chunk.iter().map(|id| id as &dyn ToSql).collect();
            let mut stmt = self.connection().prepare(&sql)?;
            let rows = stmt.query_map(values.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (source, line, col, name) = row?;
                if wanted.contains(&(source.as_str(), line, col)) {
                    out.entry((source, line, col)).or_default().push(name);
                }
            }
        }
        Ok(out)
    }

    /// `getUnresolvedReferencesFrom`: references from one symbol that never
    /// resolved to an indexed node, in line order.
    pub fn unresolved_refs_from(&self, from_node_id: &str) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self.connection().prepare(
            "SELECT * FROM unresolved_refs WHERE from_node_id = ? ORDER BY line, col, id",
        )?;
        let rows = stmt.query_map([from_node_id], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// `getUnresolvedReferencesInFile`: every unresolved reference in a file, in
    /// line order, capped.
    pub fn unresolved_refs_in_file(
        &self,
        file_path: &str,
        limit: i64,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self.connection().prepare(
            "SELECT * FROM unresolved_refs WHERE file_path = ? ORDER BY line, col, id LIMIT ?",
        )?;
        let rows = stmt.query_map(params![file_path, limit], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// `findNodesByNameSubstring`: nodes whose name contains `substring` (SQLite
    /// LIKE, ASCII-case-insensitive), shortest name first.
    pub fn nodes_by_name_substring(
        &self,
        substring: &str,
        limit: i64,
    ) -> rusqlite::Result<Vec<Node>> {
        let mut stmt = self.connection().prepare(
            "SELECT * FROM nodes WHERE name LIKE ? ORDER BY length(name) ASC, name, file_path, start_line, id LIMIT ?",
        )?;
        let rows = stmt.query_map(params![format!("%{substring}%"), limit], row_to_node)?;
        rows.collect()
    }
}

#[cfg(test)]
mod tests {
    use codegraph_core::types::Language;

    use super::*;

    fn node(id: &str) -> Node {
        Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: format!("src/{id}.ts"),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 1,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    /// The names written at a resolved site come back for that site only,
    /// in id order, through the site index.
    #[test]
    fn resolved_reference_names_come_back_by_site() {
        let dir = std::env::temp_dir().join(format!(
            "codegraph-store-viewer-ref-names-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        store.upsert_nodes(&["caller", "other"].map(node)).unwrap();
        for (id, source, name, line, col) in [
            (1, "caller", "prisma.user.create", 3, 4),
            (2, "caller", "user.create", 3, 4),
            (3, "caller", "log", 5, 2),
            (4, "other", "prisma.user.create", 3, 4),
        ] {
            store
                .connection()
                .execute(
                    "INSERT INTO resolved_refs (id, from_node_id, reference_name, reference_kind, line, col, file_path, language) VALUES (?1, ?2, ?3, 'calls', ?4, ?5, 'src/caller.ts', 'typescript')",
                    params![id, source, name, line, col],
                )
                .unwrap();
        }
        let names = store
            .resolved_reference_names_at(&[
                ("caller".to_string(), 3, 4),
                ("caller".to_string(), 9, 9),
            ])
            .unwrap();
        assert_eq!(
            names.get(&("caller".to_string(), 3, 4)),
            Some(&vec![
                "prisma.user.create".to_string(),
                "user.create".to_string()
            ])
        );
        assert_eq!(names.len(), 1, "{names:?}");
        assert!(store.resolved_reference_names_at(&[]).unwrap().is_empty());
        let plan: Vec<String> = store
            .connection()
            .prepare(
                "EXPLAIN QUERY PLAN SELECT from_node_id, line, col, reference_name FROM resolved_refs WHERE from_node_id IN (?, ?) ORDER BY from_node_id, line, col, id",
            )
            .unwrap()
            .query_map(params!["caller", "other"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("idx_resolved_refs_site")),
            "{plan:?}"
        );
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A test's request onto a route is left out of the route's fan-in;
    /// every other edge counts, another synthesized one, one without
    /// metadata and one whose metadata is no JSON alike. Fan-out is not
    /// filtered.
    #[test]
    fn fan_in_leaves_out_a_tests_requests() {
        let dir = std::env::temp_dir().join(format!(
            "codegraph-store-viewer-fan-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        store
            .upsert_nodes(&["route", "test", "client", "plain", "broken"].map(node))
            .unwrap();
        for (source, metadata) in [
            (
                "test",
                Some(r#"{"callee":"$this->get","channel":"http","synthesizedBy":"test-request"}"#),
            ),
            (
                "client",
                Some(r#"{"channel":"http","synthesizedBy":"http-client"}"#),
            ),
            ("plain", None),
            ("broken", Some("not json")),
        ] {
            store
                .connection()
                .execute(
                    "INSERT INTO edges (source, target, kind, metadata, line, col) VALUES (?1, 'route', 'calls', ?2, 1, 0)",
                    params![source, metadata],
                )
                .unwrap();
        }
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let fan_in = store
            .count_incoming_edges(&ids(&["route", "test"]))
            .unwrap();
        assert_eq!(fan_in.get("route"), Some(&3));
        assert_eq!(fan_in.get("test"), None);
        let fan_out = store
            .count_outgoing_edges(&ids(&["test", "client", "plain", "broken"]))
            .unwrap();
        for source in ["test", "client", "plain", "broken"] {
            assert_eq!(fan_out.get(source), Some(&1), "{source}");
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
