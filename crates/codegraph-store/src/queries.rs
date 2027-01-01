use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use codegraph_core::file_class::is_manual_mock_path;
use codegraph_core::types::{
    Edge, EdgeKind, FileRecord, Language, Node, NodeKind, ReferenceSubkind, UnresolvedRef,
};
use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, TransactionBehavior, named_params, params,
};
use serde_json::Value;

use crate::change_log::SynthesizedEdge;
use crate::connection::Store;

/// Whether the edge row `$alias` names is one the synthesis stage owns
/// (`metadata.synthesizedBy`, W7-14), in the expression schema 9's
/// `idx_edges_synthesis_site` is partial on. Every other edge is the base
/// graph: a fresh index resolves before any synthesized edge exists, so a
/// sync's site machinery neither selects nor deletes one, and only
/// [`Store::replace_synthesized_edges`] and node deletion remove them.
macro_rules! synthesized_edge {
    ($alias:literal) => {
        concat!(
            "CASE WHEN json_valid(",
            $alias,
            "metadata) THEN json_extract(",
            $alias,
            "metadata, '$.synthesizedBy') END IS NOT NULL"
        )
    };
}

pub(crate) const SQLITE_PARAM_CHUNK_SIZE: usize = 500;

/// The needles one statement of [`Store::stored_ref_names_through`] tests a
/// name against: each is one `instr` term of an `OR`, whose parse tree
/// grows a level per term, and SQLite refuses a tree deeper than 1000
/// (`SQLITE_MAX_EXPR_DEPTH`). 200 leaves room for the rest of the filter
/// and leaves 300 of [`SQLITE_PARAM_CHUNK_SIZE`] parameters for paths.
pub(crate) const NEEDLES_PER_STATEMENT: usize = 200;

/// The line ranges one statement of [`Store::stored_ref_names_of_file_in_lines`]
/// tests: two parameters each, the file one more, and an `OR` of their tests
/// inside SQLite's expression depth.
pub(crate) const LINE_RANGES_PER_STATEMENT: usize = 200;

/// Env var name (#1231): set to `1` to opt out of bulk-index WAL-checkpoint
/// deferral and keep SQLite's default `wal_autocheckpoint` interval.
pub const CODEGRAPH_NO_WAL_DEFER: &str = "CODEGRAPH_NO_WAL_DEFER";

/// Env var name (#1231): soft WAL-growth threshold in MB that triggers the
/// bulk-index [`Store::checkpoint_wal_if_over`] fold. Non-numeric / non-positive
/// falls back to [`DEFAULT_WAL_VALVE_MB`].
pub const CODEGRAPH_WAL_VALVE_MB: &str = "CODEGRAPH_WAL_VALVE_MB";

/// Default WAL-valve fold threshold in MB (#1231, mirrors upstream 256).
pub const DEFAULT_WAL_VALVE_MB: u64 = 256;

fn wal_defer_disabled() -> bool {
    matches!(std::env::var(CODEGRAPH_NO_WAL_DEFER), Ok(v) if v == "1")
}

/// Resolve the WAL-valve fold threshold in BYTES from `CODEGRAPH_WAL_VALVE_MB`
/// (#1231); non-numeric / non-positive → [`DEFAULT_WAL_VALVE_MB`].
pub fn wal_valve_threshold_bytes() -> u64 {
    let raw = std::env::var(CODEGRAPH_WAL_VALVE_MB).ok();
    wal_valve_threshold_bytes_from_raw(raw.as_deref())
}

fn wal_valve_threshold_bytes_from_raw(raw: Option<&str>) -> u64 {
    raw.and_then(|value| value.parse::<u64>().ok())
        .filter(|&mb| mb > 0)
        .and_then(|mb| mb.checked_mul(1024 * 1024))
        .filter(|&bytes| i64::try_from(bytes).is_ok())
        .unwrap_or(DEFAULT_WAL_VALVE_MB * 1024 * 1024)
}

/// SQLite's compiled-in `wal_autocheckpoint` interval, in pages.
const SQLITE_DEFAULT_AUTOCHECKPOINT_PAGES: i64 = 1000;

/// The `wal_autocheckpoint` interval of an incremental sync
/// ([`Store::defer_wal_checkpoints_to_valve`]): `threshold_bytes` in pages of
/// `page_size` bytes, never below SQLite's default.
fn sync_autocheckpoint_pages(threshold_bytes: u64, page_size: i64) -> i64 {
    let pages = u64::try_from(page_size)
        .ok()
        .filter(|&size| size > 0)
        .map_or(0, |size| threshold_bytes / size);
    i64::try_from(pages)
        .unwrap_or(i64::MAX)
        .max(SQLITE_DEFAULT_AUTOCHECKPOINT_PAGES)
}

#[cfg(test)]
mod wal_valve_threshold_tests {
    use super::{
        DEFAULT_WAL_VALVE_MB, SQLITE_DEFAULT_AUTOCHECKPOINT_PAGES, sync_autocheckpoint_pages,
        wal_valve_threshold_bytes_from_raw,
    };

    #[test]
    fn sync_autocheckpoint_interval_is_the_valve_in_pages_and_never_below_the_default() {
        let valve = DEFAULT_WAL_VALVE_MB * 1024 * 1024;
        assert_eq!(sync_autocheckpoint_pages(valve, 4096), 65_536);
        assert_eq!(sync_autocheckpoint_pages(valve, 65_536), 4096);
        // A valve smaller than SQLite's default interval keeps the default.
        assert_eq!(
            sync_autocheckpoint_pages(1024 * 1024, 4096),
            SQLITE_DEFAULT_AUTOCHECKPOINT_PAGES
        );
        for page_size in [0, -1] {
            assert_eq!(
                sync_autocheckpoint_pages(valve, page_size),
                SQLITE_DEFAULT_AUTOCHECKPOINT_PAGES
            );
        }
    }

    #[test]
    fn raw_threshold_resolver_accepts_positive_megabytes() {
        assert_eq!(wal_valve_threshold_bytes_from_raw(Some("1")), 1024 * 1024);
        assert_eq!(
            wal_valve_threshold_bytes_from_raw(Some("64")),
            64 * 1024 * 1024
        );
    }

    #[test]
    fn raw_threshold_resolver_falls_back_for_invalid_values() {
        let fallback = DEFAULT_WAL_VALVE_MB * 1024 * 1024;
        for raw in [None, Some(""), Some("invalid"), Some("0")] {
            assert_eq!(wal_valve_threshold_bytes_from_raw(raw), fallback);
        }
        let overflow = u64::MAX.to_string();
        assert_eq!(
            wal_valve_threshold_bytes_from_raw(Some(&overflow)),
            fallback
        );
        let sqlite_integer_overflow = (i64::MAX as u64 / (1024 * 1024) + 1).to_string();
        assert_eq!(
            wal_valve_threshold_bytes_from_raw(Some(&sqlite_integer_overflow)),
            fallback
        );
    }
}

/// The files of one language: how many there are, and how many yielded a
/// symbol ([`Store::parsed_file_counts`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedFileCount {
    pub language: Language,
    pub files: i64,
    pub parsed: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreCounts {
    pub node_count: i64,
    pub edge_count: i64,
    pub file_count: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    pub node: Node,
    pub score: f64,
}

/// A search's `path:` and `name:` filters, lowercased once (upstream #3018).
///
/// The values of one family are OR'd and the two families AND'd; each value
/// is a literal, case-insensitive substring of a node's file path or name.
/// Rust decides each row ([`FieldFilters::passes`]), since `to_lowercase`
/// folds Unicode where SQLite's `lower()` folds ASCII only, and a `%` or `_`
/// in the value stays literal. Each statement's SQL only narrows the rows
/// that reach Rust ([`FieldFilters::append_sql`]), so a source applies the
/// filters before its own limit and offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldFilters {
    paths: Vec<String>,
    names: Vec<String>,
}

impl FieldFilters {
    /// The filters for these `path:` and `name:` values, or `None` when there
    /// are none.
    pub fn new(paths: &[String], names: &[String]) -> Option<Self> {
        if paths.is_empty() && names.is_empty() {
            return None;
        }
        Some(Self {
            paths: paths.iter().map(|path| path.to_lowercase()).collect(),
            names: names.iter().map(|name| name.to_lowercase()).collect(),
        })
    }

    /// Whether a node of this name passes the `name:` values.
    pub fn passes_name(&self, name: &str) -> bool {
        if self.names.is_empty() {
            return true;
        }
        let lowered = name.to_lowercase();
        self.names
            .iter()
            .any(|value| lowered.contains(value.as_str()))
    }

    /// Whether a node of this name in this file passes the filters.
    pub fn passes(&self, name: &str, file_path: &str) -> bool {
        if !self.paths.is_empty() {
            let lowered = file_path.to_lowercase();
            if !self
                .paths
                .iter()
                .any(|value| lowered.contains(value.as_str()))
            {
                return false;
            }
        }
        self.passes_name(name)
    }

    /// WHERE terms (each starting with ` AND `) that keep every row the
    /// filters could pass, so SQLite drops most of the others before they
    /// reach [`FieldFilters::passes`]. On text of printable ASCII alone,
    /// SQLite's `lower()` and `instr()` agree exactly with `to_lowercase` and
    /// `contains`, so a printable ASCII value is tested in SQL. Text holding
    /// any other character goes on to Rust whatever it holds, and that is the
    /// only text a value with another character can match. `instr` reads the
    /// value literally, so `%` and `_` need no escaping.
    fn append_sql(
        &self,
        sql: &mut String,
        params: &mut Vec<Box<dyn ToSql>>,
        path_column: &str,
        name_column: &str,
    ) {
        append_family_sql(sql, params, path_column, &self.paths);
        append_family_sql(sql, params, name_column, &self.names);
    }
}

/// The WHERE term of one filter family (see [`FieldFilters::append_sql`]);
/// nothing when the family has no values.
fn append_family_sql(
    sql: &mut String,
    params: &mut Vec<Box<dyn ToSql>>,
    column: &str,
    values: &[String],
) {
    if values.is_empty() {
        return;
    }
    let mut terms: Vec<String> = Vec::new();
    for value in values {
        if !value.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            continue;
        }
        terms.push(format!("instr(lower({column}), ?) > 0"));
        params.push(Box::new(value.clone()));
    }
    terms.push(format!("{column} GLOB '*[^ -~]*'"));
    sql.push_str(&format!(" AND ({})", terms.join(" OR ")));
}

/// One page of the rows `stmt` returns that pass `filters`: up to `limit` of
/// them (no limit when negative, as SQLite reads a negative LIMIT), after
/// skipping the first `offset` that pass, so a source's limit and offset count
/// only what the filters let through. The statement has no LIMIT or OFFSET of
/// its own; its rows are stepped one at a time and the read stops once the
/// page is full.
fn filtered_page<T>(
    stmt: &mut rusqlite::Statement<'_>,
    params: &[&dyn ToSql],
    filters: &FieldFilters,
    limit: i64,
    offset: i64,
    map: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
    node_of: impl Fn(&T) -> &Node,
) -> rusqlite::Result<Vec<T>> {
    let mut page = Vec::new();
    if limit == 0 {
        return Ok(page);
    }
    let mut skipped = 0i64;
    let mut rows = stmt.query(params)?;
    while let Some(row) = rows.next()? {
        let item = map(row)?;
        let node = node_of(&item);
        if !filters.passes(&node.name, &node.file_path) {
            continue;
        }
        if skipped < offset {
            skipped += 1;
            continue;
        }
        page.push(item);
        if limit > 0 && page.len() as i64 >= limit {
            break;
        }
    }
    Ok(page)
}

/// One complete source-site group for reference refresh. A site can own several
/// sibling refs and edges, so these coordinates are a correlation key for the
/// whole group rather than an identity for one reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReferenceSite {
    pub from_node_id: String,
    pub line: i64,
    pub col: i64,
}

/// A node's kind, names and lines ([`Store::node_names_and_spans_in_file`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeNamesSpan {
    pub id: String,
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    pub start_line: i64,
    pub end_line: i64,
}

/// A stored reference's site, name and kind
/// ([`Store::stored_ref_names_of_file`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRefName {
    pub site: ReferenceSite,
    pub reference_name: String,
    pub reference_kind: EdgeKind,
}

/// A source file and either one precise reference site or a whole-file fallback.
/// `site = None` means at least one historical non-`contains` edge had a NULL
/// line or column, so a caller cannot safely select a narrower group.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileReferenceSite {
    pub file_path: String,
    pub site: Option<ReferenceSite>,
}

/// One file's unresolved references of one name, counted together
/// ([`Store::unresolved_ref_groups_of_language_by_members`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnresolvedRefGroup {
    pub file_path: String,
    pub reference_name: String,
    /// How many rows the file holds of the name.
    pub rows: usize,
}

/// A family of references a framework lane of a sync reads in bulk
/// ([`Store::lane_references`], W7-19d, W7-19e, W7-19g).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneReferences {
    /// A PHP route's references: Laravel's, the only resolver that makes
    /// PHP routes.
    PhpRoutes,
    /// A YAML route's references in a `*.routing.yml` file: Drupal's.
    DrupalRoutingFiles,
    /// The PHP references to a Drupal hook, named `hook_X`.
    PhpHooks,
    /// The PHP references named `{class}::...`, Laravel's `Model::method`.
    PhpStaticCalls(String),
    /// A Ruby route's references: Rails', the only resolver that makes Ruby
    /// routes.
    RubyRoutes,
    /// A Swift route's references: Vapor's, the only resolver that makes
    /// Swift routes.
    SwiftRoutes,
    /// The references of a route the JavaScript routers make (React Router,
    /// Vue Router, Angular, TanStack, Next.js, Expo Router, SvelteKit),
    /// whose lazily loaded modules a sync follows (W7-23).
    JsRoutes,
    /// The references written in one of these languages: what the React
    /// Native and Swift-Objective-C bridges read, which their lane narrows
    /// by name (W7-21).
    Languages(Vec<Language>),
}

impl LaneReferences {
    /// The family's `WHERE` clause and its parameters: a prefix is a range,
    /// which an index on its column serves.
    fn predicate(&self) -> (Cow<'static, str>, Vec<String>) {
        // `:` is followed by `;`: the ids of the routes are the ones from
        // `route:` up to `route;`.
        match self {
            Self::PhpRoutes => (
                "from_node_id >= 'route:' AND from_node_id < 'route;' AND language = 'php'".into(),
                Vec::new(),
            ),
            Self::DrupalRoutingFiles => (
                "from_node_id >= 'route:' AND from_node_id < 'route;' \
                 AND language = 'yaml' AND substr(file_path, -12) = '.routing.yml'"
                    .into(),
                Vec::new(),
            ),
            // `_` is followed by a backtick.
            Self::PhpHooks => (
                "reference_name >= 'hook_' AND reference_name < 'hook`' AND language = 'php'"
                    .into(),
                Vec::new(),
            ),
            // `:` is followed by `;`: the names starting `{class}::`.
            Self::PhpStaticCalls(class) => (
                "reference_name >= ?1 AND reference_name < ?2 AND language = 'php'".into(),
                vec![format!("{class}::"), format!("{class}:;")],
            ),
            Self::RubyRoutes => (
                "from_node_id >= 'route:' AND from_node_id < 'route;' AND language = 'ruby'".into(),
                Vec::new(),
            ),
            Self::SwiftRoutes => (
                "from_node_id >= 'route:' AND from_node_id < 'route;' AND language = 'swift'"
                    .into(),
                Vec::new(),
            ),
            Self::JsRoutes => (
                "from_node_id >= 'route:' AND from_node_id < 'route;' \
                 AND language IN ('tsx', 'jsx', 'typescript', 'javascript', 'vue')"
                    .into(),
                Vec::new(),
            ),
            // No language is a clause that holds for no row.
            Self::Languages(languages) if languages.is_empty() => ("0".into(), Vec::new()),
            Self::Languages(languages) => (
                format!(
                    "language IN ({})",
                    std::iter::repeat_n("?", languages.len())
                        .collect::<Vec<_>>()
                        .join(",")
                )
                .into(),
                languages
                    .iter()
                    .map(|language| language.as_str().to_string())
                    .collect(),
            ),
        }
    }
}

/// A method's id, name, language, file and first line: what a pass pairing
/// methods by name reads of each (W7-21's cost revision).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodHeader {
    pub id: String,
    pub name: String,
    pub language: Language,
    pub file_path: String,
    pub start_line: i64,
}

/// A node's id, name, file and lines: what a pass reading declarations by
/// their names and spans takes of each, not the whole row (W7-24 cost,
/// OD-B73).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSpan {
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub start_line: i64,
    pub end_line: i64,
}

/// The answers of the whole-table node scans a read-only open has run:
/// [`Store::seedable_nodes_by_name_infix`] by lowercase needle and limit, and
/// [`Store::distinct_non_file_node_names`]. One explore asks the same scan
/// from its entry-point search, its exact targets and its Flow, and on a large
/// index each scan reads every node. A read-only open serves the database it
/// opened, under a shared lease it holds until it drops, so a second scan
/// would read the same rows. A writer's or a legacy open's database can change
/// between two scans, so those Stores never keep an answer.
#[derive(Debug, Default)]
pub(crate) struct NodeScans {
    infix: RefCell<HashMap<(String, i64), Vec<Node>>>,
    distinct_names: RefCell<Option<Vec<(String, NodeKind)>>>,
    #[cfg(any(test, feature = "test-hooks"))]
    counts: RefCell<NodeScanCounts>,
}

/// How often a Store ran each scan `NodeScans` keeps, and each statement of
/// [`Store::names_of_several_nodes`], whose answers it does not keep (test
/// builds only).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeScanCounts {
    /// [`Store::seedable_nodes_by_name_infix`] scans, by lowercase needle and
    /// limit.
    pub infix: BTreeMap<(String, i64), usize>,
    /// [`Store::distinct_non_file_node_names`] reads.
    pub distinct_names: usize,
    /// [`Store::names_of_several_nodes`] statements, one per chunk of names.
    pub several_nodes_statements: usize,
}

#[cfg(any(test, feature = "test-hooks"))]
impl NodeScans {
    fn count_infix(&self, key: &(String, i64)) {
        *self
            .counts
            .borrow_mut()
            .infix
            .entry(key.clone())
            .or_default() += 1;
    }

    fn count_distinct_names(&self) {
        self.counts.borrow_mut().distinct_names += 1;
    }

    fn count_several_nodes_statement(&self) {
        self.counts.borrow_mut().several_nodes_statements += 1;
    }
}

/// [`Store::methods_named`]'s query: each name's rows of `idx_nodes_name`,
/// whose kind and language it tests unindexed (`+`). Left to itself the
/// planner, which has no row statistics for these tables, walks the
/// language index instead, every method of the language for each name.
const METHODS_NAMED_SQL: &str = "SELECT n.* FROM json_each(?1) AS k CROSS JOIN nodes AS n \
     ON n.name = k.value WHERE +n.kind = 'method' AND +n.language = ?2";

/// [`Store::methods_by_first_keyword`]'s query: each keyword's rows of
/// `idx_nodes_name` equal to it, and those from `keyword:` up to `keyword;`
/// (`;` follows `:`), compared byte for byte; the kind and language tested
/// as [`METHODS_NAMED_SQL`] tests them.
const METHODS_BY_FIRST_KEYWORD_SQL: &str = "SELECT n.* FROM json_each(?1) AS k \
     CROSS JOIN nodes AS n ON n.name = k.value \
     WHERE +n.kind = 'method' AND +n.language = ?2 \
     UNION ALL SELECT n.* FROM json_each(?1) AS k \
     CROSS JOIN nodes AS n ON n.name >= k.value || ':' AND n.name < k.value || ';' \
     WHERE +n.kind = 'method' AND +n.language = ?2";

/// [`Store::names_of_several_nodes`]'s statement for `names` names, then
/// `uncounted` kinds: each name's rows of `idx_nodes_name`, whose kind it
/// tests unindexed (`+`), so the planner never walks the kind index instead,
/// then the names more than one row is left of.
fn names_of_several_nodes_sql(names: usize, uncounted: usize) -> String {
    let slots = |count: usize| {
        std::iter::repeat_n("?", count)
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "SELECT name FROM nodes WHERE name IN ({}) AND +kind NOT IN ({}) \
         GROUP BY name HAVING count(*) > 1",
        slots(names),
        slots(uncounted)
    )
}

/// One reference of a [`LaneReferences`] family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneReference {
    /// Where it is, always with its site: neither table holds a reference
    /// without a line and column.
    pub site: FileReferenceSite,
    pub reference_name: String,
    pub reference_kind: EdgeKind,
    /// Whether it is a row of `resolved_refs` rather than `unresolved_refs`.
    pub resolved: bool,
}

/// A `navigates` edge a router's resolver drew, at its site, with the name of
/// a reference resolved there ([`Store::navigation_sites`], W7-23b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationSite {
    /// Where the edge's reference is, always with its site.
    pub site: FileReferenceSite,
    /// The name of a reference `resolved_refs` holds at the site; `None`
    /// when it holds none there (rows that predate the table), which a
    /// caller reads as any name rather than skip the call.
    pub reference_name: Option<String>,
}

/// [`Store::navigation_sites`]'s query: the `navigates` edges through
/// `idx_edges_kind`, the provenance tested unindexed (`+`: nearly every edge
/// has none, and left to itself the planner, which has no row statistics,
/// may walk `idx_edges_provenance`), each edge's source for its file, and
/// the references resolved at its site through `idx_resolved_refs_site`.
const NAVIGATION_SITES_SQL: &str = "SELECT DISTINCT n.file_path, e.source, e.line, e.col, \
     r.reference_name FROM edges AS e CROSS JOIN nodes AS n ON n.id = e.source \
     LEFT JOIN resolved_refs AS r \
     ON r.from_node_id = e.source AND r.line = e.line AND r.col = e.col \
     WHERE e.kind = 'navigates' AND +e.provenance IS NULL \
     AND e.line IS NOT NULL AND e.col IS NOT NULL \
     ORDER BY n.file_path, e.source, e.line, e.col, r.reference_name";

/// The same for the files of the JSON array `?1`: their nodes through
/// `idx_nodes_file_path`, the nodes' `navigates` edges through
/// `idx_edges_source_kind`.
const NAVIGATION_SITES_IN_FILES_SQL: &str = "SELECT DISTINCT n.file_path, e.source, e.line, \
     e.col, r.reference_name FROM json_each(?1) AS f \
     CROSS JOIN nodes AS n ON n.file_path = f.value \
     CROSS JOIN edges AS e ON e.source = n.id AND e.kind = 'navigates' \
     LEFT JOIN resolved_refs AS r \
     ON r.from_node_id = e.source AND r.line = e.line AND r.col = e.col \
     WHERE +e.provenance IS NULL AND e.line IS NOT NULL AND e.col IS NOT NULL \
     ORDER BY n.file_path, e.source, e.line, e.col, r.reference_name";

/// [`Store::unresolved_calls_by_tails`]'s whole-name query: each tail's rows
/// of `idx_unresolved_name`.
const CALLS_NAMED_SQL: &str = "SELECT r.file_path, r.from_node_id, r.line, r.col, \
     r.reference_name FROM json_each(?1) AS t \
     CROSS JOIN unresolved_refs AS r ON r.reference_name = t.value \
     WHERE r.reference_kind = 'calls'";

/// Its query of the calls written through a receiver (`history.push`): one
/// pass over the rows, as [`Store::unresolved_refs_retried_by_names`] reads
/// them.
const CALLS_THROUGH_RECEIVERS_SQL: &str = "SELECT file_path, from_node_id, line, col, \
     reference_name FROM unresolved_refs WHERE reference_kind = 'calls' \
     AND (instr(reference_name, '.') > 0 OR instr(reference_name, ':') > 0)";

/// Its query for the files of the JSON array `?1`: their rows of
/// `idx_unresolved_file_path`.
const CALLS_IN_FILES_SQL: &str = "SELECT r.file_path, r.from_node_id, r.line, r.col, \
     r.reference_name FROM json_each(?1) AS f \
     CROSS JOIN unresolved_refs AS r ON r.file_path = f.value \
     WHERE r.reference_kind = 'calls'";

impl Store {
    /// Ports `insertNode` / `insertNodes` / `updateNode` from `upstream db/queries.ts:243-382`.
    /// Uses one batched transaction and an upsert that fires the FTS update trigger on conflicts.
    pub fn upsert_nodes(&mut self, nodes: &[Node]) -> rusqlite::Result<()> {
        validate_nodes(nodes)?;
        let tx = self.conn.transaction()?;
        upsert_nodes_in(&tx, nodes)?;
        tx.commit()
    }

    /// Ports `deleteNode` from `upstream db/queries.ts:384-394`.
    pub fn delete_node(&self, id: &str) -> rusqlite::Result<usize> {
        self.conn.execute("DELETE FROM nodes WHERE id = ?", [id])
    }

    /// Ports `deleteNodesByFile` from `upstream db/queries.ts:396-410`.
    /// Edge cleanup is delegated to the schema's `ON DELETE CASCADE` foreign keys.
    pub fn delete_nodes_by_file_path(&self, file_path: &str) -> rusqlite::Result<usize> {
        self.conn
            .execute("DELETE FROM nodes WHERE file_path = ?", [file_path])
    }

    /// Ports `getNodeById` from `upstream db/queries.ts:412-436`. The
    /// statement is prepared once per connection (W7-25 cost, OD-B75): explore
    /// asks for nodes one at a time, many times a request.
    pub fn node_by_id(&self, id: &str) -> rusqlite::Result<Option<Node>> {
        self.conn
            .prepare_cached("SELECT * FROM nodes WHERE id = ?")?
            .query_row([id], row_to_node)
            .optional()
    }

    /// Ports `getNodesByFile` from `upstream db/queries.ts:530-541`.
    pub fn nodes_by_file_path(&self, file_path: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE file_path = ? ORDER BY start_line",
            [file_path],
        )
    }

    /// The kind and the [`NodeSpan`] of each node of `file_path`, by start
    /// line: [`Self::nodes_by_file_path`]'s rows without the rest of each row
    /// (W7-25 cost, OD-B75).
    pub fn node_kinds_and_spans_in_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<(NodeKind, NodeSpan)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT kind, id, name, file_path, start_line, end_line FROM nodes \
             WHERE file_path = ? ORDER BY start_line",
        )?;
        let rows = stmt.query_map([file_path], |row| {
            Ok((
                parse_node_kind(row.get::<_, String>(0)?)?,
                NodeSpan {
                    id: row.get(1)?,
                    name: row.get(2)?,
                    file_path: row.get(3)?,
                    start_line: row.get(4)?,
                    end_line: row.get(5)?,
                },
            ))
        })?;
        rows.collect()
    }

    /// The kind, names and lines of each node of `file_path`, by start line:
    /// [`Self::nodes_by_file_path`]'s rows without the rest of each row.
    pub fn node_names_and_spans_in_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<NodeNamesSpan>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, kind, name, qualified_name, start_line, end_line FROM nodes \
             WHERE file_path = ? ORDER BY start_line",
        )?;
        let rows = stmt.query_map([file_path], |row| {
            Ok(NodeNamesSpan {
                id: row.get(0)?,
                kind: parse_node_kind(row.get::<_, String>(1)?)?,
                name: row.get(2)?,
                qualified_name: row.get(3)?,
                start_line: row.get(4)?,
                end_line: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    /// [`Self::node_names_and_spans_in_file`]'s rows of `kinds` for each of
    /// `file_paths` at once, in chunks under SQLite's parameter limit: the
    /// rows by file, each file's in no particular order. A path with no such
    /// node has no entry. The `+` keeps the kind index out of the plan: the
    /// files' own rows are fewer than a kind's.
    pub fn node_names_and_spans_in_files(
        &self,
        file_paths: &[String],
        kinds: &[NodeKind],
    ) -> rusqlite::Result<HashMap<String, Vec<NodeNamesSpan>>> {
        let mut out: HashMap<String, Vec<NodeNamesSpan>> = HashMap::new();
        if kinds.is_empty() {
            return Ok(out);
        }
        let mut unique = file_paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let kinds: Vec<&'static str> = kinds.iter().map(|kind| kind.as_str()).collect();
        let chunk_size = SQLITE_PARAM_CHUNK_SIZE.saturating_sub(kinds.len()).max(1);
        for chunk in unique.chunks(chunk_size) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let kind_placeholders = std::iter::repeat_n("?", kinds.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT file_path, id, kind, name, qualified_name, start_line, end_line FROM nodes \
                 WHERE file_path IN ({placeholders}) AND +kind IN ({kind_placeholders})"
            );
            let mut params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            params.extend(kinds.iter().map(|kind| kind as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    NodeNamesSpan {
                        id: row.get(1)?,
                        kind: parse_node_kind(row.get::<_, String>(2)?)?,
                        name: row.get(3)?,
                        qualified_name: row.get(4)?,
                        start_line: row.get(5)?,
                        end_line: row.get(6)?,
                    },
                ))
            })?;
            for row in rows {
                let (file, node) = row?;
                out.entry(file).or_default().push(node);
            }
        }
        Ok(out)
    }

    /// Whether `file_path` holds a node of a kind not among `kinds` (W7-25
    /// cost, OD-B75): one probe of the file's own rows instead of reading
    /// them all. The `+` keeps the kind index out of the plan, as
    /// [`Self::callables_by_file_path`] does.
    pub fn file_has_node_outside_kinds(
        &self,
        file_path: &str,
        kinds: &[NodeKind],
    ) -> rusqlite::Result<bool> {
        let slots = std::iter::repeat_n("?", kinds.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM nodes WHERE file_path = ? AND +kind NOT IN ({slots}))"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let values = std::iter::once(file_path).chain(kinds.iter().map(|kind| kind.as_str()));
        stmt.query_row(rusqlite::params_from_iter(values), |row| row.get(0))
    }

    /// The functions and methods of `file_path`, by start line: the file's
    /// rows of [`Self::nodes_by_file_path`] of those kinds (W5-08). The `+`
    /// keeps the kind index out of the plan, so the file's own index walks
    /// its rows, as it does for every node of the file.
    pub fn callables_by_file_path(&self, file_path: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE file_path = ? AND +kind IN ('function', 'method') \
             ORDER BY start_line",
            [file_path],
        )
    }

    /// The functions, methods and components of `file_path`, by start line:
    /// the file's rows of [`Self::nodes_by_file_path`] a synthesis pass can
    /// take as a call's enclosing function (W7-15d), read as
    /// [`Self::callables_by_file_path`] reads its own.
    pub fn enclosing_candidates_by_file_path(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE file_path = ? \
             AND +kind IN ('function', 'method', 'component') ORDER BY start_line",
            [file_path],
        )
    }

    /// The structs, unions, functions and methods of `file_path`, by start
    /// line: the file's rows of [`Self::nodes_by_file_path`] of those kinds,
    /// read as [`Self::callables_by_file_path`] reads its own (W7-17a).
    pub fn layouts_and_callables_by_file_path(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE file_path = ? \
             AND +kind IN ('struct', 'union', 'function', 'method') ORDER BY start_line",
            [file_path],
        )
    }

    /// The classes, methods and properties of `file_paths`: each file's
    /// rows of [`Self::nodes_by_file_path`] of those kinds, read a chunk of
    /// [`SQLITE_PARAM_CHUNK_SIZE`] distinct paths at a time (W7-18d's cost
    /// revision: the Angular pass reads its component files with this, not
    /// with a query a file). The rows come in no promised order.
    pub fn classes_and_members_by_file_paths(
        &self,
        file_paths: &[String],
    ) -> rusqlite::Result<Vec<Node>> {
        let mut out = Vec::new();
        let mut unique = file_paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT * FROM nodes WHERE file_path IN ({placeholders}) \
                 AND +kind IN ('class', 'method', 'property')"
            );
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            // Each field's column found once for the statement, as
            // `query_nodes` does (W5-08): by name on every row, the read
            // cost more than one query a file.
            let columns = NodeColumns::of(&stmt)?;
            let rows = stmt.query_map(params.as_slice(), |row| columns.node(row))?;
            for node in rows {
                out.push(node?);
            }
        }
        Ok(out)
    }

    /// The methods of `file_path` in the order [`Self::nodes_by_file_path`]
    /// lists them: the same walk of the file's own index, the other rows
    /// skipped (W5-08).
    pub fn methods_by_file_path(&self, file_path: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE file_path = ? AND +kind = 'method' ORDER BY start_line",
            [file_path],
        )
    }

    /// The functions and methods whose name GLOBs one of `globs`, LIKEs one
    /// of `likes` (case-insensitive in ASCII) or is one of `names`: the
    /// superset of a synthesis pass's name pattern it narrows itself,
    /// rather than every callable of the project (W7-14; upstream #610).
    /// Unordered.
    pub fn callables_named_like(
        &self,
        globs: &[&str],
        likes: &[&str],
        names: &[&str],
    ) -> rusqlite::Result<Vec<Node>> {
        let mut conditions = Vec::new();
        conditions.extend(globs.iter().map(|_| "name GLOB ?".to_string()));
        conditions.extend(likes.iter().map(|_| "name LIKE ?".to_string()));
        if !names.is_empty() {
            conditions.push(format!("name IN ({})", vec!["?"; names.len()].join(",")));
        }
        if conditions.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT * FROM nodes WHERE kind IN ('function', 'method') AND ({})",
            conditions.join(" OR ")
        );
        let values = globs.iter().chain(likes).chain(names);
        query_nodes(&self.conn, &sql, rusqlite::params_from_iter(values))
    }

    /// The functions and methods written in one of `languages` (W7-14).
    /// Unordered.
    pub fn callables_in_languages(&self, languages: &[Language]) -> rusqlite::Result<Vec<Node>> {
        if languages.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT * FROM nodes WHERE kind IN ('function', 'method') AND language IN ({})",
            std::iter::repeat_n("?", languages.len())
                .collect::<Vec<_>>()
                .join(",")
        );
        let values = languages.iter().map(|language| language.as_str());
        query_nodes(&self.conn, &sql, rusqlite::params_from_iter(values))
    }

    /// The nodes of `kinds` written in `languages` (the filter of upstream
    /// `iterateNodesByKindIn`, W7-15). Unordered.
    pub fn nodes_of_kinds_in_languages(
        &self,
        kinds: &[NodeKind],
        languages: &[Language],
    ) -> rusqlite::Result<Vec<Node>> {
        if kinds.is_empty() || languages.is_empty() {
            return Ok(Vec::new());
        }
        let slots = |count: usize| {
            std::iter::repeat_n("?", count)
                .collect::<Vec<_>>()
                .join(",")
        };
        let sql = format!(
            "SELECT * FROM nodes WHERE kind IN ({}) AND language IN ({})",
            slots(kinds.len()),
            slots(languages.len())
        );
        let values = kinds
            .iter()
            .map(|kind| kind.as_str())
            .chain(languages.iter().map(|language| language.as_str()));
        query_nodes(&self.conn, &sql, rusqlite::params_from_iter(values))
    }

    /// [`Store::nodes_of_kinds_in_languages`]'s nodes as [`NodeSpan`]s,
    /// unordered: five columns of each instead of the whole row (W7-24 cost,
    /// OD-B73: the Nix option pass read 7349 whole rows of nix-darwin on
    /// every sync).
    pub fn node_spans_of_kinds_in_languages(
        &self,
        kinds: &[NodeKind],
        languages: &[Language],
    ) -> rusqlite::Result<Vec<NodeSpan>> {
        if kinds.is_empty() || languages.is_empty() {
            return Ok(Vec::new());
        }
        let slots = |count: usize| {
            std::iter::repeat_n("?", count)
                .collect::<Vec<_>>()
                .join(",")
        };
        let sql = format!(
            "SELECT id, name, file_path, start_line, end_line FROM nodes \
             WHERE kind IN ({}) AND language IN ({})",
            slots(kinds.len()),
            slots(languages.len())
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let values = kinds
            .iter()
            .map(|kind| kind.as_str())
            .chain(languages.iter().map(|language| language.as_str()));
        let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
            Ok(NodeSpan {
                id: row.get(0)?,
                name: row.get(1)?,
                file_path: row.get(2)?,
                start_line: row.get(3)?,
                end_line: row.get(4)?,
            })
        })?;
        rows.collect()
    }

    /// The methods written in `language` named one of `names` (W7-21's cost
    /// revision): the rows of the name index, no other method read.
    /// Unordered.
    pub fn methods_named(
        &self,
        language: Language,
        names: &[String],
    ) -> rusqlite::Result<Vec<Node>> {
        self.methods_keyed(METHODS_NAMED_SQL, language, names.iter())
    }

    /// The methods written in `language` whose name up to its first `:` is
    /// one of `keywords`, an Objective-C selector's first keyword (W7-21's
    /// cost revision): a name equal to the keyword, or one starting
    /// `keyword:`. A keyword holding a `:` is no name's first keyword and
    /// reads none. Unordered.
    pub fn methods_by_first_keyword(
        &self,
        language: Language,
        keywords: &[String],
    ) -> rusqlite::Result<Vec<Node>> {
        self.methods_keyed(
            METHODS_BY_FIRST_KEYWORD_SQL,
            language,
            keywords.iter().filter(|keyword| !keyword.contains(':')),
        )
    }

    /// The `language` methods `sql` reads for the distinct `keys`.
    fn methods_keyed<'k>(
        &self,
        sql: &str,
        language: Language,
        keys: impl Iterator<Item = &'k String>,
    ) -> rusqlite::Result<Vec<Node>> {
        let keys: BTreeSet<&str> = keys.map(String::as_str).collect();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let keys = serde_json::to_string(&keys)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        query_nodes(&self.conn, sql, params![keys, language.as_str()])
    }

    /// The [`MethodHeader`]s of the methods written in `languages` (W7-21's
    /// cost revision): the rows [`Self::nodes_of_kinds_in_languages`] reads
    /// for them, five columns of each. Unordered.
    pub fn method_headers_in_languages(
        &self,
        languages: &[Language],
    ) -> rusqlite::Result<Vec<MethodHeader>> {
        if languages.is_empty() {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT id, name, language, file_path, start_line FROM nodes \
             WHERE kind = 'method' AND language IN ({})",
            std::iter::repeat_n("?", languages.len())
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(languages.iter().map(|language| language.as_str())),
            |row| {
                Ok(MethodHeader {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    language: parse_language(row.get::<_, String>(2)?)?,
                    file_path: row.get(3)?,
                    start_line: row.get(4)?,
                })
            },
        )?;
        rows.collect()
    }

    /// The `calls` edges into any of `targets` whose source is written in
    /// one of `languages` (W7-21's cost revision): from each distinct target
    /// through `idx_edges_target_kind` to its source's row, of which the
    /// language alone is read. Unordered.
    pub fn calls_into_from_languages(
        &self,
        targets: &[String],
        languages: &[Language],
    ) -> rusqlite::Result<Vec<Edge>> {
        let targets: BTreeSet<&str> = targets.iter().map(String::as_str).collect();
        if targets.is_empty() || languages.is_empty() {
            return Ok(Vec::new());
        }
        let targets = serde_json::to_string(&targets)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        let sql = format!(
            "SELECT e.* FROM json_each(?1) AS t \
             CROSS JOIN edges AS e ON e.target = t.value AND e.kind = 'calls' \
             CROSS JOIN nodes AS s ON s.id = e.source WHERE +s.language IN ({})",
            (2..languages.len() + 2)
                .map(|slot| format!("?{slot}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        let values = std::iter::once(targets).chain(
            languages
                .iter()
                .map(|language| language.as_str().to_string()),
        );
        query_edges(&self.conn, &sql, rusqlite::params_from_iter(values))
    }

    /// The nodes of `kind` whose signature holds `text` (W7-16a): a superset
    /// the caller narrows by its own pattern. A node without a signature
    /// holds nothing. Unordered.
    pub fn nodes_of_kind_whose_signature_holds(
        &self,
        kind: NodeKind,
        text: &str,
    ) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE kind = ?1 AND instr(signature, ?2) > 0",
            rusqlite::params![kind.as_str(), text],
        )
    }

    /// The `language` nodes whose decorator list may hold `decorator`: its
    /// JSON text contains the quoted name, a superset the caller narrows by
    /// the exact list (upstream `iterateNodesByLanguageWithDecorator`, W7-14).
    /// Unordered.
    pub fn nodes_with_decorator(
        &self,
        language: Language,
        decorator: &str,
    ) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE language = ?1 AND decorators LIKE '%' || ?2 || '%'",
            rusqlite::params![language.as_str(), format!("\"{decorator}\"")],
        )
    }

    /// The Python variables whose stored value starts with a call of one of
    /// `callees` by its last name (`= SceneService(…)`, `= models.Store()`),
    /// or by a name a Python import binds one to ([`Self::python_import_aliases`]:
    /// `= Svc()` after `from scene import SceneService as Svc`), each file's
    /// names sorted: the module-level instances of a class whose calls a sync
    /// re-resolves when the class changes (upstream #2608). One read of the
    /// variables and one of the aliasing imports through `idx_nodes_kind`; a
    /// value is read only up to the call's `(`.
    pub fn python_constructed_globals(
        &self,
        callees: &BTreeSet<String>,
    ) -> rusqlite::Result<BTreeMap<String, BTreeSet<String>>> {
        if callees.is_empty() {
            return Ok(BTreeMap::new());
        }
        let callees = self.python_import_aliases(callees)?;
        self.python_variables_constructing(&callees)
    }

    /// The Python variables whose stored value starts with a call of one of
    /// `callees` by its last name, as [`Self::python_constructed_globals`]
    /// reads them, with no import alias added: `callees` already holds every
    /// name the caller means.
    pub fn python_variables_constructing(
        &self,
        callees: &BTreeSet<String>,
    ) -> rusqlite::Result<BTreeMap<String, BTreeSet<String>>> {
        let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        if callees.is_empty() {
            return Ok(out);
        }
        // `+language`: the kind index reads the variables only; the language
        // index would read every Python node.
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, name, signature FROM nodes \
             WHERE kind = 'variable' AND +language = 'python' AND signature LIKE '= %(%'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let signature = text_column(row, 2)?;
            if constructed_callee(signature).is_some_and(|callee| callees.contains(callee)) {
                out.entry(text_column(row, 0)?.to_string())
                    .or_default()
                    .insert(text_column(row, 1)?.to_string());
            }
        }
        Ok(out)
    }

    /// `names` and every name a Python import binds one of them to under
    /// another (`from scene import SceneService as Svc` binds `Svc`), and so
    /// on through imports of such a name (a package that re-exports the
    /// class as `Scene`, imported elsewhere `as S`): the names a module's
    /// value can call one of `names` by. Read from the stored statements
    /// (`signature`) of the Python imports that write `as`, by name only,
    /// whatever module each imports from: a superset.
    pub fn python_import_aliases(
        &self,
        names: &BTreeSet<String>,
    ) -> rusqlite::Result<BTreeSet<String>> {
        Ok(self.python_import_alias_map()?.closure(names))
    }

    /// Every name the stored Python imports bind another name to under `as`
    /// ([`PythonImportAliases`]), read once from the import statements that
    /// write `as`.
    pub fn python_import_alias_map(&self) -> rusqlite::Result<PythonImportAliases> {
        // The full-text index the node triggers keep holds the token `as` of
        // every signature that holds ` as ` in any case, so it finds a
        // superset of those imports without reading every import's row; the
        // `LIKE` keeps exactly them.
        let mut stmt = self.conn.prepare_cached(
            "SELECT signature FROM nodes WHERE rowid IN \
             (SELECT rowid FROM nodes_fts WHERE nodes_fts MATCH 'signature : \"as\"') \
             AND +kind = 'import' AND +language = 'python' AND signature LIKE '% as %'",
        )?;
        let mut rows = stmt.query([])?;
        let mut aliases = PythonImportAliases::default();
        while let Some(row) = rows.next()? {
            for (imported, local) in python_from_import_aliases(text_column(row, 0)?) {
                if imported != local {
                    aliases.by_name.entry(imported).or_default().insert(local);
                }
            }
        }
        Ok(aliases)
    }

    /// The sites of `file`'s stored Python `calls` references, resolved or
    /// not, written through one of `receivers` (`_svc.delete` through
    /// `_svc`), in row order: the sites [`Self::stored_refs_of_file`] holds
    /// for them, read without the rest of each row.
    pub fn python_call_sites_through(
        &self,
        file: &str,
        receivers: &BTreeSet<String>,
    ) -> rusqlite::Result<Vec<ReferenceSite>> {
        let mut out = Vec::new();
        if receivers.is_empty() {
            return Ok(out);
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, from_node_id, line, col, reference_name FROM unresolved_refs \
             WHERE file_path = ?1 AND reference_kind = 'calls' AND language = 'python' \
             UNION ALL SELECT id, from_node_id, line, col, reference_name FROM resolved_refs \
             WHERE file_path = ?1 AND reference_kind = 'calls' AND language = 'python' \
             ORDER BY id",
        )?;
        let mut rows = stmt.query([file])?;
        while let Some(row) = rows.next()? {
            let through = text_column(row, 4)?
                .split_once('.')
                .is_some_and(|(receiver, _)| receivers.contains(receiver));
            if through {
                out.push(ReferenceSite {
                    from_node_id: text_column(row, 1)?.to_string(),
                    line: row.get(2)?,
                    col: row.get(3)?,
                });
            }
        }
        Ok(out)
    }

    /// Whether a function or method has the qualified name `qualified`
    /// (W5-08): the qualified-name index's rows, none of them read.
    pub fn has_callable_named(&self, qualified: &str) -> rusqlite::Result<bool> {
        self.conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM nodes WHERE qualified_name = ?1 \
                 AND +kind IN ('function', 'method'))",
            )?
            .query_row([qualified], |row| row.get(0))
    }

    /// Count of nodes whose `file_path` matches, for the displayed file-level
    /// symbol total. Reads the live `nodes` table (which includes framework
    /// marker nodes added after the initial extractor), so it can exceed the
    /// stored `files.node_count`; it never writes that column.
    pub fn node_count_by_file_path(&self, path: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT COUNT(*) FROM nodes WHERE file_path = ?1",
            [path],
            |row| row.get(0),
        )
    }

    /// Ports `getNodesByKind` from `upstream db/queries.ts:695-704`.
    pub fn nodes_by_kind(&self, kind: NodeKind) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE kind = ?",
            [kind.as_str()],
        )
    }

    /// Ports `getNodesByName` from `upstream db/queries.ts:730-739`.
    pub fn nodes_by_name(&self, name: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(&self.conn, "SELECT * FROM nodes WHERE name = ?", [name])
    }

    /// The names among `names` that more than one node carries, the nodes
    /// of an `uncounted` kind aside. A name compares as in
    /// [`Self::nodes_by_name`], byte for byte. One statement per chunk of
    /// names under SQLite's parameter limit, which seeks each name in
    /// `idx_nodes_name` and reads only the rows' kinds
    /// ([`names_of_several_nodes_sql`]); no answer is kept.
    pub fn names_of_several_nodes(
        &self,
        names: &[&str],
        uncounted: &[NodeKind],
    ) -> rusqlite::Result<HashSet<String>> {
        let mut out = HashSet::new();
        let mut unique = names.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let kinds: Vec<&str> = uncounted.iter().map(|kind| kind.as_str()).collect();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - kinds.len()) {
            #[cfg(any(test, feature = "test-hooks"))]
            self.node_scans.count_several_nodes_statement();
            let mut params: Vec<&dyn ToSql> = chunk.iter().map(|name| name as &dyn ToSql).collect();
            params.extend(kinds.iter().map(|kind| kind as &dyn ToSql));
            let mut stmt = self
                .conn
                .prepare(&names_of_several_nodes_sql(chunk.len(), kinds.len()))?;
            for name in stmt.query_map(params.as_slice(), |row| row.get::<_, String>(0))? {
                out.insert(name?);
            }
        }
        Ok(out)
    }

    /// Ports `getNodesByLowerName` from `upstream db/queries.ts:754-765`.
    /// The SQL expression mirrors `idx_nodes_lower_name`, so SQLite performs an
    /// index seek. `lower(?)` keeps parameter folding on SQLite's ASCII rules
    /// and does not require callers to lowercase first.
    pub fn nodes_by_lower_name(&self, name: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE lower(name) = lower(?)",
            [name],
        )
    }

    /// Ports `getNodesByQualifiedNameExact` from `upstream db/queries.ts:741-752`.
    pub fn nodes_by_qualified_name(&self, qualified_name: &str) -> rusqlite::Result<Vec<Node>> {
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE qualified_name = ?",
            [qualified_name],
        )
    }

    /// The nodes whose qualified name starts with `prefix` (`server::` for
    /// the members of `server`), read as an index range so the
    /// `qualified_name` index serves it.
    pub fn nodes_with_qualified_prefix(&self, prefix: &str) -> rusqlite::Result<Vec<Node>> {
        let mut upper = prefix.to_string();
        match upper.pop() {
            Some(last) => match char::from_u32(u32::from(last) + 1) {
                Some(next) => upper.push(next),
                None => return Ok(Vec::new()),
            },
            None => return Ok(Vec::new()),
        }
        query_nodes(
            &self.conn,
            "SELECT * FROM nodes WHERE qualified_name >= ?1 AND qualified_name < ?2 ORDER BY id",
            [prefix, upper.as_str()],
        )
    }

    /// Ports `getNodesByIds` from `upstream db/queries.ts:453-488`.
    /// Batch node lookup keyed by id, chunked under SQLite's parameter limit
    /// (`SELECT * FROM nodes WHERE id IN (...)`), returned as an id -> node map.
    /// The upstream per-connection LRU cache is intentionally omitted — the Rust
    /// `Store` does no node caching, so this is the cache-miss SQL path only.
    pub fn nodes_by_ids(&self, ids: &[String]) -> rusqlite::Result<HashMap<String, Node>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        // upstream db/queries.ts:494 — dedup before chunking.
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT * FROM nodes WHERE id IN ({placeholders})");
            let params = chunk.iter().map(|id| id as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_node)?;
            for node in rows {
                let node = node?;
                out.insert(node.id.clone(), node);
            }
        }
        Ok(out)
    }

    /// The subset of `paths` whose file row has `generated = 1`. Batched and
    /// chunked like [`Self::nodes_by_ids`]; a path with no row is simply absent
    /// from the result.
    ///
    /// Reports ONLY what is stored: the union with the path convention
    /// (`is_generated_file`) is the CALLER's job, so this stays a faithful view
    /// of the column and the partial `idx_files_generated` index serves it.
    pub fn generated_paths_among(&self, paths: &[String]) -> rusqlite::Result<HashSet<String>> {
        let mut out = HashSet::new();
        if paths.is_empty() {
            return Ok(out);
        }
        let mut unique = paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql =
                format!("SELECT path FROM files WHERE generated = 1 AND path IN ({placeholders})");
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), |row| row.get::<_, String>(0))?;
            for path in rows {
                out.insert(path?);
            }
        }
        Ok(out)
    }

    /// Ports the FTS SQL from `searchNodesFTS` in `upstream db/queries.ts:986-1052`.
    /// Keeps the upstream FTS5 escaping/prefix rules, BM25 weights, `ORDER BY score LIMIT/OFFSET`.
    pub fn search_nodes_fts(
        &self,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> rusqlite::Result<Vec<SearchResult>> {
        let fts_query = fts_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        let fts_limit = std::cmp::max(limit * 5, 100);
        let mut stmt = self.conn.prepare(
            r#"
            SELECT nodes.*, bm25(nodes_fts, 0, 20, 5, 1, 2) as score
            FROM nodes_fts
            JOIN nodes ON nodes_fts.id = nodes.id
            WHERE nodes_fts MATCH ?
            ORDER BY score LIMIT ? OFFSET ?
            "#,
        )?;
        let rows = stmt.query_map(params![fts_query, fts_limit, offset], |row| {
            Ok(SearchResult {
                node: row_to_node(row)?,
                score: row.get::<_, f64>("score")?.abs(),
            })
        })?;
        rows.collect()
    }

    /// Ports the full `searchNodesFTS` shape from `upstream db/queries.ts:989-1052`,
    /// including the optional `kind`/`language` `IN (...)` filters that the 3-arg
    /// [`Store::search_nodes_fts`] omits. Keeps the upstream FTS5 escaping/prefix rules,
    /// BM25 weights `bm25(nodes_fts, 0, 20, 5, 1, 2)`, and `ORDER BY score LIMIT/OFFSET`.
    /// With `filters`, the limit and offset count only the rows that pass them
    /// (upstream #3018); without, the statement is the one above.
    pub fn search_nodes_fts_filtered(
        &self,
        query: &str,
        kinds: &[NodeKind],
        languages: &[Language],
        limit: i64,
        offset: i64,
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<SearchResult>> {
        let fts_query = fts_query(query);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        // upstream db/queries.ts:1018 — Math.max(limit * 5, 100).
        let fts_limit = std::cmp::max(limit * 5, 100);

        let mut sql = String::from(
            r#"
            SELECT nodes.*, bm25(nodes_fts, 0, 20, 5, 1, 2) as score
            FROM nodes_fts
            JOIN nodes ON nodes_fts.id = nodes.id
            WHERE nodes_fts MATCH ?
            "#,
        );
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(fts_query)];
        append_kind_language_filters(
            &mut sql,
            &mut params,
            "nodes.kind",
            "nodes.language",
            kinds,
            languages,
        );
        if let Some(filters) = filters {
            filters.append_sql(&mut sql, &mut params, "nodes.file_path", "nodes.name");
            sql.push_str(" ORDER BY score");
        } else {
            // upstream db/queries.ts:1039 — ORDER BY score LIMIT ? OFFSET ?.
            sql.push_str(" ORDER BY score LIMIT ? OFFSET ?");
            params.push(Box::new(fts_limit));
            params.push(Box::new(offset));
        }

        // upstream db/queries.ts:1048-1051 — a failed FTS query returns empty.
        let mut stmt = match self.conn.prepare(&sql) {
            Ok(stmt) => stmt,
            Err(_) => return Ok(Vec::new()),
        };
        let param_refs: Vec<&dyn ToSql> = params.iter().map(AsRef::as_ref).collect();
        let map = |row: &Row<'_>| {
            Ok(SearchResult {
                node: row_to_node(row)?,
                // upstream db/queries.ts:1046 — bm25 returns negative scores.
                score: row.get::<_, f64>("score")?.abs(),
            })
        };
        if let Some(filters) = filters {
            return filtered_page(
                &mut stmt,
                &param_refs,
                filters,
                fts_limit,
                offset,
                map,
                |result| &result.node,
            );
        }
        let mapped = stmt.query_map(param_refs.as_slice(), map);
        match mapped {
            Ok(rows) => rows.collect(),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// Ports `searchNodesLike` from `upstream db/queries.ts:1058-1112`.
    /// Substring/prefix `LIKE` fallback used when FTS returns nothing; keeps the exact
    /// CASE score ladder and `ORDER BY score DESC, length(name) ASC LIMIT ? OFFSET ?`.
    /// With `filters`, the limit and offset count only the rows that pass them.
    pub fn search_nodes_like(
        &self,
        query: &str,
        kinds: &[NodeKind],
        languages: &[Language],
        limit: i64,
        offset: i64,
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<SearchResult>> {
        let mut sql = String::from(
            r#"
            SELECT nodes.*,
              CASE
                WHEN name = ? THEN 1.0
                WHEN name LIKE ? THEN 0.9
                WHEN name LIKE ? THEN 0.8
                WHEN qualified_name LIKE ? THEN 0.7
                ELSE 0.5
              END as score
            FROM nodes
            WHERE (
              name LIKE ? OR
              qualified_name LIKE ? OR
              name LIKE ?
            )
            "#,
        );
        // upstream db/queries.ts:1079-1091 — exact, startsWith, contains variants.
        let exact_match = query.to_string();
        let starts_with = format!("{query}%");
        let contains = format!("%{query}%");
        let mut params: Vec<Box<dyn ToSql>> = vec![
            Box::new(exact_match),
            Box::new(starts_with.clone()),
            Box::new(contains.clone()),
            Box::new(contains.clone()),
            Box::new(contains.clone()),
            Box::new(contains),
            Box::new(starts_with),
        ];
        append_kind_language_filters(&mut sql, &mut params, "kind", "language", kinds, languages);
        if let Some(filters) = filters {
            filters.append_sql(&mut sql, &mut params, "file_path", "name");
            sql.push_str(" ORDER BY score DESC, length(name) ASC");
        } else {
            // upstream db/queries.ts:1103 — ORDER BY score DESC, length(name) ASC.
            sql.push_str(" ORDER BY score DESC, length(name) ASC LIMIT ? OFFSET ?");
            params.push(Box::new(limit));
            params.push(Box::new(offset));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn ToSql> = params.iter().map(AsRef::as_ref).collect();
        let map = |row: &Row<'_>| {
            Ok(SearchResult {
                node: row_to_node(row)?,
                score: row.get::<_, f64>("score")?,
            })
        };
        if let Some(filters) = filters {
            return filtered_page(
                &mut stmt,
                &param_refs,
                filters,
                limit,
                offset,
                map,
                |result| &result.node,
            );
        }
        let rows = stmt.query_map(param_refs.as_slice(), map)?;
        rows.collect()
    }

    /// Ports `searchAllByFilters` from `upstream db/queries.ts:900-920`.
    /// Filter-only candidate set (no FTS text); `ORDER BY name LIMIT ? OFFSET ?`,
    /// each scored `1`. With `filters`, a page of the rows that pass them
    /// (upstream #3018, which also made this source honour its offset).
    pub fn search_all_by_filters(
        &self,
        kinds: &[NodeKind],
        languages: &[Language],
        limit: i64,
        offset: i64,
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<SearchResult>> {
        let mut sql = String::from("SELECT * FROM nodes WHERE 1=1");
        let mut params: Vec<Box<dyn ToSql>> = Vec::new();
        append_kind_language_filters(&mut sql, &mut params, "kind", "language", kinds, languages);
        if let Some(filters) = filters {
            filters.append_sql(&mut sql, &mut params, "file_path", "name");
            sql.push_str(" ORDER BY name");
        } else {
            // upstream db/queries.ts:916 — ORDER BY name LIMIT ? (#3018: OFFSET ?).
            sql.push_str(" ORDER BY name LIMIT ? OFFSET ?");
            params.push(Box::new(limit));
            params.push(Box::new(offset));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn ToSql> = params.iter().map(AsRef::as_ref).collect();
        let map = |row: &Row<'_>| {
            Ok(SearchResult {
                node: row_to_node(row)?,
                // upstream db/queries.ts:919 — score: 1.
                score: 1.0,
            })
        };
        if let Some(filters) = filters {
            return filtered_page(
                &mut stmt,
                &param_refs,
                filters,
                limit,
                offset,
                map,
                |result| &result.node,
            );
        }
        let rows = stmt.query_map(param_refs.as_slice(), map)?;
        rows.collect()
    }

    /// Ports the exact-name supplement query from `upstream db/queries.ts:834-845`.
    /// `lower(name) = lower(?)` plus optional kind/language `IN (...)`;
    /// `LIMIT 20`. The matching expression pins the planner to
    /// `idx_nodes_lower_name`, including misses.
    /// With `filters`, the 20 count only the rows that pass them.
    pub fn nodes_by_exact_name_nocase(
        &self,
        name: &str,
        kinds: &[NodeKind],
        languages: &[Language],
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<Node>> {
        self.nodes_by_name_equal(
            "lower(name) = lower(?)",
            name,
            kinds,
            languages,
            20,
            filters,
        )
    }

    /// Ports the fuzzy follow-up query from `upstream db/queries.ts:962-972`.
    /// `name = ?` plus optional kind/language `IN (...)`; `LIMIT 5`. With
    /// `filters`, the 5 count only the rows that pass them.
    pub fn nodes_by_exact_name_filtered(
        &self,
        name: &str,
        kinds: &[NodeKind],
        languages: &[Language],
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<Node>> {
        self.nodes_by_name_equal("name = ?", name, kinds, languages, 5, filters)
    }

    /// `SELECT * FROM nodes WHERE <equality>` plus the kind/language and
    /// field filters, up to `limit` rows (the exact-name supplement's 20 and
    /// the fuzzy follow-up's 5).
    fn nodes_by_name_equal(
        &self,
        equality: &str,
        name: &str,
        kinds: &[NodeKind],
        languages: &[Language],
        limit: i64,
        filters: Option<&FieldFilters>,
    ) -> rusqlite::Result<Vec<Node>> {
        let mut sql = format!("SELECT * FROM nodes WHERE {equality}");
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(name.to_string())];
        append_kind_language_filters(&mut sql, &mut params, "kind", "language", kinds, languages);
        if let Some(filters) = filters {
            filters.append_sql(&mut sql, &mut params, "file_path", "name");
        } else {
            // upstream db/queries.ts:844 and :972 — LIMIT 20 and LIMIT 5.
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn ToSql> = params.iter().map(AsRef::as_ref).collect();
        if let Some(filters) = filters {
            return filtered_page(
                &mut stmt,
                &param_refs,
                filters,
                limit,
                0,
                row_to_node,
                |node| node,
            );
        }
        let rows = stmt.query_map(param_refs.as_slice(), row_to_node)?;
        rows.collect()
    }

    /// Callable/variable/constant definitions whose name CONTAINS `needle` as a
    /// substring, fetched as a SEPARATE batch from the FTS/LIKE ladder
    /// (upstream `1de7e8f` #1319 plus v1.6.0 variable seeding).
    ///
    /// `needle` is matched lowercase against both `lower(name)` and its
    /// separator-stripped form, so a `user_profile_id` query reaches a
    /// `userProfileId`-humped name and a `userProfileId` query reaches a
    /// `user_profile_id`-separated one. Substring containment is only the
    /// CANDIDATE gate; the caller still applies the segment-boundary filter, so
    /// an incidental namesake never becomes a match. `ORDER BY` puts the
    /// shortest name first, then orders by name, path and line, so the
    /// candidate order does not depend on SQLite's row order, except between
    /// rows that tie on all four.
    ///
    /// A read-only open scans once for each needle and limit (`NodeScans`).
    /// Each limit is a scan of its own: SQLite promises no order between rows
    /// that tie, so a shorter answer is not cut from a longer one.
    pub fn seedable_nodes_by_name_infix(
        &self,
        needle: &str,
        limit: i64,
    ) -> rusqlite::Result<Vec<Node>> {
        let key = (needle.to_lowercase(), limit);
        let keep = self.reads_a_snapshot();
        if keep && let Some(nodes) = self.node_scans.infix.borrow().get(&key) {
            return Ok(nodes.clone());
        }
        #[cfg(any(test, feature = "test-hooks"))]
        self.node_scans.count_infix(&key);
        let pattern = format!("%{}%", key.0);
        let mut stmt = self.conn.prepare(
            r#"
            SELECT * FROM nodes
            WHERE kind IN ('function', 'method', 'component', 'variable', 'constant')
              AND (
                lower(name) LIKE ?
                OR replace(replace(replace(lower(name), '_', ''), '-', ''), '.', '') LIKE ?
              )
            ORDER BY length(name) ASC, name ASC, file_path ASC, start_line ASC
            LIMIT ?
            "#,
        )?;
        let nodes = stmt
            .query_map(params![pattern, pattern, key.1], row_to_node)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if keep {
            self.node_scans
                .infix
                .borrow_mut()
                .insert(key, nodes.clone());
        }
        Ok(nodes)
    }

    /// Whether any node's name, qualified name, signature or docstring holds an
    /// FTS token starting with `word` — the posting-list half of upstream's
    /// `getExploreMissDiagnostics` (#1904). `word` must be letters/digits only.
    pub fn fts_any_column_has_prefix(&self, word: &str) -> rusqlite::Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM nodes_fts WHERE nodes_fts MATCH ?1)",
            params![format!(
                "{{name qualified_name signature docstring}} : \"{word}\"*"
            )],
            |row| row.get::<_, bool>(0),
        )
    }

    /// Up to `limit` names of non-file, non-import nodes whose NAME holds an FTS
    /// token starting with one of `words` (letters/digits only), in index order
    /// (#1904's retry candidates).
    pub fn fts_name_prefix_names(
        &self,
        words: &[String],
        limit: usize,
    ) -> rusqlite::Result<Vec<String>> {
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = format!(
            "name : ({})",
            words
                .iter()
                .map(|word| format!("\"{word}\"*"))
                .collect::<Vec<_>>()
                .join(" OR ")
        );
        let mut stmt = self.conn.prepare(
            "SELECT n.name FROM nodes_fts JOIN nodes n ON n.rowid = nodes_fts.rowid \
             WHERE nodes_fts MATCH ?1 AND n.kind NOT IN ('file', 'import') \
             ORDER BY nodes_fts.rowid LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![pattern, limit as i64], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect()
    }

    /// Ports `getAllNodeNames` from `upstream db/queries.ts:1655-1661`.
    /// `SELECT DISTINCT name FROM nodes` — the candidate name set for fuzzy fallback.
    pub fn all_node_names(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT name FROM nodes")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>("name"))?;
        rows.collect()
    }

    /// The fuzzy fallback's name list under `path:`/`name:` filters (upstream
    /// #3018): the distinct names, in name order, that `name:` lets through.
    /// `path:` is left to the per-name lookup
    /// ([`Store::nodes_by_exact_name_filtered`]): testing it here would read
    /// every row behind the name index (0.64 s against 0.012 s on a
    /// 358,640-node index), where `name:` alone keeps the scan on the covering
    /// index.
    pub fn node_names_passing(&self, filters: &FieldFilters) -> rusqlite::Result<Vec<String>> {
        let mut sql = String::from("SELECT DISTINCT name FROM nodes WHERE 1=1");
        let mut params: Vec<Box<dyn ToSql>> = Vec::new();
        append_family_sql(&mut sql, &mut params, "name", &filters.names);
        sql.push_str(" ORDER BY name");
        let mut stmt = self.conn.prepare(&sql)?;
        let param_refs: Vec<&dyn ToSql> = params.iter().map(AsRef::as_ref).collect();
        let mut names = Vec::new();
        for name in stmt.query_map(param_refs.as_slice(), |row| row.get::<_, String>("name"))? {
            let name = name?;
            if filters.passes_name(&name) {
                names.push(name);
            }
        }
        Ok(names)
    }

    /// Distinct segmentable node names (kind is neither `file` nor `import`) —
    /// the query-time source for the prompt-hook MEDIUM tier, the golden-neutral
    /// substitution for upstream's index-time `name_segment_vocab` table (#1136,
    /// #1144 `isSegmentableKind`). `file`/`import` are excluded (no prose signal;
    /// can't be surfaced as a real symbol). `ORDER BY name` keeps it
    /// deterministic; the `MIN(kind)` representative is advisory (the caller
    /// re-verifies via [`Store::nodes_by_name`]). A read-only open reads them
    /// once (`NodeScans`).
    pub fn distinct_non_file_node_names(&self) -> rusqlite::Result<Vec<(String, NodeKind)>> {
        let keep = self.reads_a_snapshot();
        if keep && let Some(names) = self.node_scans.distinct_names.borrow().as_ref() {
            return Ok(names.clone());
        }
        #[cfg(any(test, feature = "test-hooks"))]
        self.node_scans.count_distinct_names();
        let mut stmt = self.conn.prepare(
            "SELECT name, MIN(kind) AS kind FROM nodes \
             WHERE kind != 'file' AND kind != 'import' \
             GROUP BY name ORDER BY name",
        )?;
        let names = stmt
            .query_map([], |row| {
                let name = row.get::<_, String>("name")?;
                let kind = parse_node_kind(row.get::<_, String>("kind")?)?;
                Ok((name, kind))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if keep {
            *self.node_scans.distinct_names.borrow_mut() = Some(names.clone());
        }
        Ok(names)
    }

    /// How often this Store ran each scan `NodeScans` keeps, and each
    /// statement of [`Self::names_of_several_nodes`] (test builds only).
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn node_scan_counts(&self) -> NodeScanCounts {
        self.node_scans.counts.borrow().clone()
    }

    /// Ports `insertEdge` / `insertEdges` from `upstream db/queries.ts:1255-1298`.
    /// Inserts in one transaction, skips edges whose endpoints are absent, and uses `INSERT OR IGNORE`.
    pub fn insert_edges(&mut self, edges: &[Edge]) -> rusqlite::Result<()> {
        if edges.is_empty() {
            return Ok(());
        }
        // Snapshot endpoint existence INSIDE a `BEGIN IMMEDIATE` transaction so the
        // FK filter and the inserts observe one write-locked, delete-free view.
        // Reading it before the transaction let a concurrent writer (daemon
        // catch-up sync on one connection, watcher sync on another) delete an
        // endpoint between the snapshot and the insert: the edge passed the stale
        // filter but tripped `FOREIGN KEY constraint failed`, aborting the sync.
        // Dropping a genuinely-absent endpoint stays byte-identical to before.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_edges_in(&tx, edges)?;
        tx.commit()
    }

    /// Replace every synthesized edge with `edges` in ONE `BEGIN IMMEDIATE`
    /// transaction (W7-14, upstream `SynthesisStage.publish`), leaving the
    /// rows that deleting the old ones and inserting `edges` as
    /// [`Self::insert_edges`] inserts them would leave: an edge whose
    /// identity (`idx_edges_identity`) a base edge holds is ignored, and of
    /// two with one identity the first goes in. It writes only the
    /// difference (W7-18c0): a stored synthesized row equal to the edge of
    /// its identity keeps its row and id, the other stored ones go first, and
    /// the rest of `edges` comes after them, so an unchanged stage rewrites
    /// nothing. Returns how many rows went and how many came. The synthesis
    /// marker is the caller's: a sync writes it only after its last other
    /// write.
    pub fn replace_synthesized_edges(
        &mut self,
        edges: &[Edge],
    ) -> rusqlite::Result<(usize, usize)> {
        self.replace_synthesized_edges_and_rows(edges, &[], &[])
    }

    /// [`Self::replace_synthesized_edges`], and in the same transaction the
    /// `project_metadata` rows whose key starts with one of `cleared` deleted
    /// and each of `rows` written: the synthesis stage's records of what it
    /// read beside its edges (W9-00 row 27).
    pub fn replace_synthesized_edges_and_rows(
        &mut self,
        edges: &[Edge],
        cleared: &[&str],
        rows: &[(String, String)],
    ) -> rusqlite::Result<(usize, usize)> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The edge of each identity `INSERT OR IGNORE` writes: the first.
        let mut wanted: Vec<(&Edge, Option<String>)> = Vec::with_capacity(edges.len());
        let mut of_identity: HashMap<EdgeIdentity<'_>, usize> = HashMap::new();
        for edge in edges {
            let identity = EdgeIdentity::of_edge(edge);
            if of_identity.contains_key(&identity) {
                continue;
            }
            let metadata = edge
                .metadata
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(json_to_sql_error)?;
            of_identity.insert(identity, wanted.len());
            wanted.push((edge, metadata));
        }
        let mut kept = vec![false; wanted.len()];
        let mut stale = Vec::new();
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT id, source, target, kind, metadata, line, col, provenance \
                 FROM edges WHERE {SYNTHESIZED}"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let stored = StoredEdge {
                    id: row.get(0)?,
                    source: row.get(1)?,
                    target: row.get(2)?,
                    kind: row.get(3)?,
                    metadata: row.get(4)?,
                    line: row.get(5)?,
                    col: row.get(6)?,
                    provenance: row.get(7)?,
                };
                match of_identity.get(&stored.identity()) {
                    Some(&at) if stored.writes(wanted[at].0, wanted[at].1.as_deref()) => {
                        kept[at] = true;
                    }
                    _ => stale.push(stored.id),
                }
            }
        }
        for chunk in stale.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            tx.execute(
                &format!("DELETE FROM edges WHERE id IN ({placeholders})"),
                rusqlite::params_from_iter(chunk),
            )?;
        }
        let rest: Vec<&Edge> = wanted
            .iter()
            .zip(&kept)
            .filter(|(_, kept)| !**kept)
            .map(|((edge, _), _)| *edge)
            .collect();
        let inserted = insert_edge_refs_in(&tx, &rest)?;
        for prefix in cleared {
            tx.execute(
                "DELETE FROM project_metadata WHERE substr(key, 1, ?2) = ?1",
                params![prefix, prefix.chars().count() as i64],
            )?;
        }
        write_metadata_rows(&tx, rows)?;
        tx.commit()?;
        Ok((stale.len(), inserted))
    }

    /// Write `edges` back, synthesized rows a sync's cascade dropped (W9-00
    /// row 27), as [`Self::replace_synthesized_edges`] inserts the rest of
    /// its edges: one whose node is gone is skipped, and one whose identity
    /// an edge holds now is ignored. In the same transaction each of `rows`
    /// is written to `project_metadata`. Returns how many rows came.
    pub fn restore_synthesized_edges(
        &mut self,
        edges: &[SynthesizedEdge],
        rows: &[(String, String)],
    ) -> rusqlite::Result<usize> {
        if edges.is_empty() && rows.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let endpoint_ids = edges
            .iter()
            .flat_map(|edge| [edge.source.as_str(), edge.target.as_str()])
            .collect::<Vec<_>>();
        let existing_node_ids = existing_node_ids(&tx, &endpoint_ids)?;
        let mut inserted = 0;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO edges (source, target, kind, metadata, line, col, provenance) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for edge in edges {
                if !existing_node_ids.contains(&edge.source)
                    || !existing_node_ids.contains(&edge.target)
                {
                    continue;
                }
                inserted += stmt.execute(params![
                    edge.source,
                    edge.target,
                    edge.kind,
                    edge.metadata,
                    edge.line,
                    edge.col,
                    edge.provenance,
                ])?;
            }
        }
        write_metadata_rows(&tx, rows)?;
        tx.commit()?;
        Ok(inserted)
    }

    /// How many synthesized edges the index holds.
    pub fn synthesized_edge_count(&self) -> rusqlite::Result<usize> {
        let count: i64 = self.conn.query_row(
            &format!("SELECT count(*) FROM edges WHERE {SYNTHESIZED}"),
            [],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or_default())
    }

    /// Whether `text LIKE pattern` holds, with SQLite's own operator (the
    /// synthesis stage asks a changed node's name of a recorded lookup's
    /// pattern, W9-00 row 27).
    pub fn sql_like(&self, text: &str, pattern: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row("SELECT ?1 LIKE ?2", params![text, pattern], |row| {
                row.get(0)
            })
    }

    /// Whether `text GLOB pattern` holds, with SQLite's own operator.
    pub fn sql_glob(&self, text: &str, pattern: &str) -> rusqlite::Result<bool> {
        self.conn
            .query_row("SELECT ?1 GLOB ?2", params![text, pattern], |row| {
                row.get(0)
            })
    }

    /// Ports `getOutgoingEdges` from `upstream db/queries.ts:1310-1337`.
    pub fn edges_by_source_kind(
        &self,
        source_id: &str,
        kind: Option<EdgeKind>,
    ) -> rusqlite::Result<Vec<Edge>> {
        match kind {
            Some(kind) => query_edges(
                &self.conn,
                "SELECT * FROM edges WHERE source = ? AND kind = ?",
                params![source_id, kind.as_str()],
            ),
            None => query_edges(
                &self.conn,
                "SELECT * FROM edges WHERE source = ?",
                params![source_id],
            ),
        }
    }

    /// Every edge of `kind`, ordered by row id.
    ///
    /// This is the bulk counterpart to [`Self::edges_by_source_kind`]. Callers
    /// that need one graph-wide edge class should issue one indexed query rather
    /// than one query per source node.
    pub fn edges_by_kind(&self, kind: EdgeKind) -> rusqlite::Result<Vec<Edge>> {
        query_edges(
            &self.conn,
            "SELECT * FROM edges WHERE kind = ? ORDER BY id",
            [kind.as_str()],
        )
    }

    /// Ports `getIncomingEdges` from `upstream db/queries.ts:1339-1354`.
    pub fn edges_by_target_kind(
        &self,
        target_id: &str,
        kind: Option<EdgeKind>,
    ) -> rusqlite::Result<Vec<Edge>> {
        match kind {
            Some(kind) => query_edges(
                &self.conn,
                "SELECT * FROM edges WHERE target = ? AND kind = ?",
                params![target_id, kind.as_str()],
            ),
            None => query_edges(
                &self.conn,
                "SELECT * FROM edges WHERE target = ?",
                params![target_id],
            ),
        }
    }

    /// The edges of `kinds` whose two ends are both among `ids` (upstream
    /// `findEdgesBetweenNodes`, the edge recovery at the end of
    /// `findRelevantContext`): each id's own rows of `idx_edges_source_kind`,
    /// the target tested against the same list unindexed (`+e.target`, or
    /// the planner probes the identity index once per id and kind for every
    /// target). Ordered by `(source, target, kind, line, col)`.
    pub fn edges_among(&self, ids: &[String], kinds: &[EdgeKind]) -> rusqlite::Result<Vec<Edge>> {
        if ids.is_empty() || kinds.is_empty() {
            return Ok(Vec::new());
        }
        let ids: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
        let ids = serde_json::to_string(&ids)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(ids)];
        for kind in kinds {
            params.push(Box::new(kind.as_str()));
        }
        let mut stmt = self.conn.prepare(&edges_among_sql(kinds.len()))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(params.iter().map(|param| param.as_ref())),
            row_to_edge,
        )?;
        rows.collect()
    }

    /// The edges of `kind` into any of `targets`: what
    /// [`Self::edges_by_target_kind`] returns for each, read with one query
    /// a chunk of [`SQLITE_PARAM_CHUNK_SIZE`] distinct targets (W7-15b). The
    /// rows into one target keep that query's order, as both read
    /// `idx_edges_target_kind`; the targets come in no particular order.
    pub fn edges_by_targets_kind(
        &self,
        targets: &[String],
        kind: EdgeKind,
    ) -> rusqlite::Result<Vec<Edge>> {
        self.edges_by_ends_kind("target", targets, kind)
    }

    /// The edges of `kind` out of any of `sources`, as
    /// [`Self::edges_by_targets_kind`] reads into its targets
    /// (`idx_edges_source_kind`).
    pub fn edges_by_sources_kind(
        &self,
        sources: &[String],
        kind: EdgeKind,
    ) -> rusqlite::Result<Vec<Edge>> {
        self.edges_by_ends_kind("source", sources, kind)
    }

    fn edges_by_ends_kind(
        &self,
        end: &str,
        ids: &[String],
        kind: EdgeKind,
    ) -> rusqlite::Result<Vec<Edge>> {
        let mut unique: Vec<&str> = ids.iter().map(String::as_str).collect();
        unique.sort_unstable();
        unique.dedup();
        let kind = kind.as_str();
        let mut edges = Vec::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT * FROM edges WHERE {end} IN ({placeholders}) AND kind = ?");
            let mut params = chunk.iter().map(|id| id as &dyn ToSql).collect::<Vec<_>>();
            params.push(&kind);
            edges.extend(query_edges_once(&self.conn, &sql, params.as_slice())?);
        }
        Ok(edges)
    }

    /// Ports `upsertFile` from `upstream db/queries.ts:1426-1455`.
    pub fn upsert_file(&self, file: &FileRecord) -> rusqlite::Result<usize> {
        let errors = json_array_or_null(&file.errors)?;
        self.conn.execute(
            r#"
            INSERT INTO files (path, content_hash, language, size, modified_at, indexed_at, node_count, errors, generated)
            VALUES (@path, @contentHash, @language, @size, @modifiedAt, @indexedAt, @nodeCount, @errors, @generated)
            ON CONFLICT(path) DO UPDATE SET
              content_hash = @contentHash,
              language = @language,
              size = @size,
              modified_at = @modifiedAt,
              indexed_at = @indexedAt,
              node_count = @nodeCount,
              errors = @errors,
              generated = @generated
            "#,
            named_params! {
                "@path": file.path,
                "@contentHash": file.content_hash,
                "@language": file.language.as_str(),
                "@size": file.size,
                "@modifiedAt": file.modified_at,
                "@indexedAt": file.indexed_at,
                "@nodeCount": file.node_count,
                "@errors": errors,
                "@generated": i64::from(file.generated),
            },
        )
    }

    /// Ports `deleteFile` from `upstream db/queries.ts:1457-1468`.
    /// Deletes nodes first so FK cascades remove their edges, then deletes the file row.
    pub fn delete_file_record(&mut self, file_path: &str) -> rusqlite::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM nodes WHERE file_path = ?", [file_path])?;
        tx.execute("DELETE FROM files WHERE path = ?", [file_path])?;
        tx.commit()
    }

    /// Ports `getFileByPath` from `upstream db/queries.ts:1470-1479`.
    pub fn file_by_path(&self, file_path: &str) -> rusqlite::Result<Option<FileRecord>> {
        self.conn
            .query_row(
                "SELECT * FROM files WHERE path = ?",
                [file_path],
                row_to_file,
            )
            .optional()
    }

    /// Whether any indexed file lies below `dir`, a project-relative folder
    /// spelled with `/` (upstream `hasFilesUnder`, #2110): one range probe on
    /// the `path` primary key, `dir/` up to `dir0` (`0` is the byte after
    /// `/`), whatever the size of the index. An empty `dir` is the project
    /// root, which holds every file.
    pub fn has_files_under(&self, dir: &str) -> rusqlite::Result<bool> {
        let dir = dir.trim_end_matches('/');
        if dir.is_empty() {
            return self
                .conn
                .query_row("SELECT EXISTS(SELECT 1 FROM files)", [], |row| row.get(0));
        }
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM files WHERE path >= ?1 AND path < ?2)",
            [format!("{dir}/"), format!("{dir}0")],
            |row| row.get(0),
        )
    }

    /// Ports `getAllFiles` from `upstream db/queries.ts:1481-1490`.
    pub fn all_files(&self) -> rusqlite::Result<Vec<FileRecord>> {
        let mut stmt = self.conn.prepare("SELECT * FROM files ORDER BY path")?;
        let rows = stmt.query_map([], row_to_file)?;
        rows.collect()
    }

    /// The paths of the files of `language`, in path order (W4-DART-03b: a
    /// sync lane reading every Dart file's text needs no other column).
    pub fn file_paths_of_language(&self, language: Language) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM files WHERE language = ?1 ORDER BY path")?;
        let rows = stmt.query_map([language.as_str()], |row| row.get(0))?;
        rows.collect()
    }

    /// Every file's path, in path order (upstream `getAllFilePaths`): the
    /// synthesis stage's Delphi form pass needs no other column.
    pub fn file_paths(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT path FROM files ORDER BY path")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    /// The paths of the Jest or Vitest manual mocks, the files
    /// [`is_manual_mock_path`] names, in path order: what the synthesis
    /// merge guards against. A mock's directory segment is followed by `/`,
    /// so its lower-cased path holds `__mocks__/`, and only such rows leave
    /// SQLite; a project without a mock reads none. `instr` matches no
    /// wildcard (`LIKE` reads `_` as any character) and `lower` makes the
    /// match independent of `PRAGMA case_sensitive_like`; the predicate then
    /// drops a row whose segment only ends in the name (`x__mocks__/`).
    pub fn manual_mock_file_paths(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT path FROM files WHERE instr(lower(path), '__mocks__/') > 0 ORDER BY path",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut paths = Vec::new();
        for path in rows {
            let path = path?;
            if is_manual_mock_path(&path) {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    /// The distinct languages of the files (upstream
    /// `getDistinctFileLanguages`), which gate the synthesis passes.
    pub fn file_languages(&self) -> rusqlite::Result<Vec<Language>> {
        let mut stmt = self.conn.prepare("SELECT DISTINCT language FROM files")?;
        let rows = stmt.query_map([], |row| parse_language(row.get::<_, String>(0)?))?;
        rows.collect()
    }

    /// Files stored with no nodes or with recorded extraction errors: the only
    /// rows that can be missing their symbols (upstream #2336's
    /// `getFilesWithoutNodesOrWithErrors`). A healthy index has few, so this
    /// stays cheap on a large one.
    pub fn files_without_nodes_or_with_errors(&self) -> rusqlite::Result<Vec<FileRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM files WHERE node_count = 0 OR errors IS NOT NULL ORDER BY path",
        )?;
        let rows = stmt.query_map([], row_to_file)?;
        rows.collect()
    }

    /// Every node in the graph, ordered by id for a deterministic export.
    pub fn all_nodes(&self) -> rusqlite::Result<Vec<Node>> {
        query_nodes(&self.conn, "SELECT * FROM nodes ORDER BY id", [])
    }

    /// Every edge in the graph, ordered by rowid for a deterministic export.
    pub fn all_edges(&self) -> rusqlite::Result<Vec<Edge>> {
        query_edges(&self.conn, "SELECT * FROM edges ORDER BY id", [])
    }

    /// Ports `insertUnresolvedRef` / batch wrapper from `upstream db/queries.ts:1518-1552`.
    ///
    /// Skips refs whose `from_node_id` is absent from `nodes` (like
    /// [`Self::insert_edges`] does for endpoints): the column is an
    /// `ON DELETE CASCADE` FK to `nodes(id)`, and a node-id collision during
    /// `upsert_nodes` (two distinct nodes hashing to the same id) can leave a
    /// ref pointing at an id that never materialized — inserting it raises
    /// `FOREIGN KEY constraint failed` and aborts the whole index. An orphan ref
    /// could never resolve anyway, so dropping it is golden-neutral (the
    /// equivalence oracle does not compare `unresolved_refs`).
    pub fn insert_unresolved_refs(&mut self, refs: &[UnresolvedRef]) -> rusqlite::Result<()> {
        if refs.is_empty() {
            return Ok(());
        }

        // Snapshot `from_node_id` existence INSIDE a `BEGIN IMMEDIATE` transaction
        // (see `insert_edges`): a concurrent writer deleting the source node
        // between an out-of-transaction snapshot and the insert would trip
        // `FOREIGN KEY constraint failed` and abort the sync. Dropping a
        // genuinely-absent source stays byte-identical to before.
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_unresolved_refs_in_connection(&tx, refs)?;
        tx.commit()
    }

    /// Ports `getUnresolvedReferences` from `upstream db/queries.ts:1588-1603`.
    pub fn all_unresolved_refs(&self) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self.conn.prepare("SELECT * FROM unresolved_refs")?;
        let rows = stmt.query_map([], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// Every unresolved reference of `kind`, in row order.
    pub fn unresolved_refs_of_kind(&self, kind: EdgeKind) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM unresolved_refs WHERE reference_kind = ? ORDER BY id")?;
        let rows = stmt.query_map([kind.as_str()], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// Read one rowid-ordered batch of unresolved references with `id > after_id`.
    ///
    /// `id` is the rowid alias (`INTEGER PRIMARY KEY AUTOINCREMENT`), so
    /// `WHERE id > ? ORDER BY id` walks the SAME ascending order that
    /// `all_unresolved_refs`'s bare `SELECT *` returns implicitly. Advancing the
    /// cursor by the last id seen steps past retained (unresolvable) rows without
    /// deleting them, so the final `unresolved_refs` set equals the all-at-once pass.
    pub fn unresolved_refs_batch(
        &self,
        after_id: i64,
        limit: usize,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id > ? ORDER BY id LIMIT ?")?;
        let rows = stmt.query_map(params![after_id, limit as i64], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// One rowid-ordered batch of the unresolved references with `id >
    /// after_id` whose kind is one of `kinds` (`within`) or none of them.
    pub fn unresolved_refs_batch_by_kinds(
        &self,
        after_id: i64,
        limit: usize,
        kinds: &[EdgeKind],
        within: bool,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let listed = kinds.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
        let sql = format!(
            "SELECT * FROM unresolved_refs WHERE id > ? AND (reference_kind IN ({listed})) = ? \
             ORDER BY id LIMIT ?"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut values: Vec<rusqlite::types::Value> = vec![after_id.into()];
        values.extend(kinds.iter().map(|kind| kind.as_str().to_string().into()));
        values.push(within.into());
        values.push((limit as i64).into());
        let rows = stmt.query_map(rusqlite::params_from_iter(values), row_to_unresolved_ref)?;
        rows.collect()
    }

    /// Count rows currently in `unresolved_refs`. Sizes the resolve-phase
    /// progress bar; read AFTER framework refs are inserted or the bar overflows.
    pub fn unresolved_refs_count(&self) -> rusqlite::Result<i64> {
        self.conn
            .query_row("SELECT count(*) FROM unresolved_refs", [], |row| row.get(0))
    }

    /// Ports `deleteSpecificResolvedReferences` from `upstream db/queries.ts:1716-1727`
    /// (row-id form, #1269/#1270 / upstream `e871c49`).
    ///
    /// Deletes EXACTLY the rows named by `row_ids` in a single transaction. `id` is
    /// the table's `INTEGER PRIMARY KEY AUTOINCREMENT`, so each id addresses one
    /// row and nothing else.
    ///
    /// The previous key — `(from_node_id, reference_name, reference_kind)` — is NOT
    /// unique: two calls to the same name from the same enclosing node differ only
    /// in `line`/`col`/`id`, and the tuple-keyed `DELETE` carried no `LIMIT`, so
    /// resolving ONE of them deleted BOTH and the sibling's edge was silently lost.
    /// Keying on the row id removes that whole class of loss, and with it the need
    /// for any `id <= max_id` batch guard: an id from batch N cannot name a row in
    /// batch N+1, so a per-batch caller is already precise.
    ///
    /// Each row moves whole into `resolved_refs`, keeping its id (schema 10,
    /// W5-09e): with the rows still unresolved, they stay every reference of
    /// the file's last extraction. The ids move a chunk at a time, one
    /// statement each way (W5-09g); an id listed twice moves once, since its
    /// first move deleted the row the second would select.
    pub fn delete_resolved_unresolved_refs(&mut self, row_ids: &[i64]) -> rusqlite::Result<()> {
        if row_ids.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for chunk in row_ids.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let params = chunk.iter().map(|id| id as &dyn ToSql).collect::<Vec<_>>();
            tx.prepare_cached(&format!(
                "INSERT OR IGNORE INTO resolved_refs ({UNRESOLVED_REF_COLUMNS}) \
                 SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs WHERE id IN ({placeholders})"
            ))?
            .execute(params.as_slice())?;
            tx.prepare_cached(&format!(
                "DELETE FROM unresolved_refs WHERE id IN ({placeholders})"
            ))?
            .execute(params.as_slice())?;
        }
        tx.commit()
    }

    /// [`Self::stored_refs_of_file`] at `sites` only: every stored reference
    /// whose source and coordinate are one of them, by id and without it.
    pub fn stored_refs_at_sites(
        &self,
        sites: &BTreeSet<ReferenceSite>,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        stored_refs_at_sites_in(&self.conn, sites)
    }

    /// Every reference of `file_path`'s last extraction, the rows resolution
    /// moved into `resolved_refs` and the ones still in `unresolved_refs`, by
    /// id and without it (W5-09e): what re-extracting the unchanged file would
    /// give, as each site's multiset of references. Only valid while the
    /// `resolved_refs_version` marker is.
    pub fn stored_refs_of_file(&self, file_path: &str) -> rusqlite::Result<Vec<UnresolvedRef>> {
        stored_refs_of_file_in(&self.conn, file_path)
    }

    /// [`Self::stored_refs_of_file`] limited to the references whose name
    /// holds `needle`: a lane that looks for names written with it (a Dart
    /// `_name`) leaves the file's other rows in SQLite, read through the
    /// file-path indexes. The same rows, in id order, as filtering the whole
    /// list by `reference_name.contains(needle)`.
    pub fn stored_refs_of_file_holding(
        &self,
        file_path: &str,
        needle: &str,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self.conn.prepare_cached(&stored_refs_holding_sql())?;
        let rows = stmt.query_map(params![file_path, needle], row_to_unresolved_ref)?;
        rows.map(|row| {
            row.map(|mut reference| {
                reference.id = None;
                reference
            })
        })
        .collect()
    }

    /// The sites, names and kinds of [`Self::stored_refs_of_file`]'s rows,
    /// in the same order, without the rest of a row: for a lane that picks
    /// sites by a reference's name.
    pub fn stored_ref_names_of_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<StoredRefName>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, from_node_id, reference_name, reference_kind, line, col FROM unresolved_refs \
             WHERE file_path = ?1 UNION ALL SELECT id, from_node_id, reference_name, reference_kind, \
             line, col FROM resolved_refs WHERE file_path = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([file_path], |row| {
            let raw_kind = row.get::<_, String>(3)?;
            let reference_kind = if raw_kind == "function_ref" {
                EdgeKind::References
            } else {
                parse_edge_kind(raw_kind)?
            };
            Ok(StoredRefName {
                site: ReferenceSite {
                    from_node_id: row.get(1)?,
                    line: row.get(4)?,
                    col: row.get(5)?,
                },
                reference_name: row.get(2)?,
                reference_kind,
            })
        })?;
        rows.collect()
    }

    /// [`Self::stored_ref_names_of_file`]'s rows of `file_path` on the lines
    /// of `ranges` (1-based, inclusive), each row once however many ranges
    /// hold its line, in no particular order: for a lane that reads the
    /// references near the lines writing a name, not a whole file's. The
    /// ranges are merged first, and a statement tests at most
    /// [`LINE_RANGES_PER_STATEMENT`] of them.
    pub fn stored_ref_names_of_file_in_lines(
        &self,
        file_path: &str,
        ranges: &[(i64, i64)],
    ) -> rusqlite::Result<Vec<StoredRefName>> {
        let mut merged: Vec<(i64, i64)> = ranges
            .iter()
            .filter(|(first, last)| first <= last)
            .copied()
            .collect();
        merged.sort_unstable();
        let mut ranges: Vec<(i64, i64)> = Vec::with_capacity(merged.len());
        for (first, last) in merged {
            match ranges.last_mut() {
                Some(open) if first <= open.1.saturating_add(1) => open.1 = open.1.max(last),
                _ => ranges.push((first, last)),
            }
        }
        let mut out = Vec::new();
        for chunk in ranges.chunks(LINE_RANGES_PER_STATEMENT) {
            let lines = (0..chunk.len())
                .map(|at| format!("line BETWEEN ?{} AND ?{}", 2 + 2 * at, 3 + 2 * at))
                .collect::<Vec<_>>()
                .join(" OR ");
            let sql = format!(
                "SELECT from_node_id, reference_name, reference_kind, line, col FROM \
                 unresolved_refs WHERE file_path = ?1 AND ({lines}) UNION ALL SELECT \
                 from_node_id, reference_name, reference_kind, line, col FROM resolved_refs \
                 WHERE file_path = ?1 AND ({lines})"
            );
            let mut params: Vec<&dyn ToSql> = Vec::with_capacity(1 + 2 * chunk.len());
            params.push(&file_path);
            for (first, last) in chunk {
                params.push(first);
                params.push(last);
            }
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), |row| {
                let raw_kind = row.get::<_, String>(2)?;
                let reference_kind = if raw_kind == "function_ref" {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok(StoredRefName {
                    site: ReferenceSite {
                        from_node_id: row.get(0)?,
                        line: row.get(3)?,
                        col: row.get(4)?,
                    },
                    reference_name: row.get(1)?,
                    reference_kind,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// [`Self::stored_ref_names_of_file`]'s rows of each of `file_paths` whose
    /// name holds one of `needles` (`instr`, case-sensitive) and that read a
    /// name through another: a member access or a qualifier (the name holds
    /// `.`, `->` or `::`). At once, by file, each file's in
    /// [`Self::stored_refs_of_file`] order, a row once however many needles
    /// it holds. For a lane that tells from the references naming a type
    /// through another name whether a file can be left alone. No needle, no
    /// rows.
    ///
    /// A statement tests at most [`NEEDLES_PER_STATEMENT`] needles, so the
    /// `OR` of their tests stays inside SQLite's expression depth, and the
    /// paths and needles of one fill at most [`SQLITE_PARAM_CHUNK_SIZE`]
    /// parameters per table.
    pub fn stored_ref_names_through(
        &self,
        file_paths: &[String],
        needles: &[String],
    ) -> rusqlite::Result<HashMap<String, Vec<StoredRefName>>> {
        let mut out: HashMap<String, Vec<StoredRefName>> = HashMap::new();
        if needles.is_empty() {
            return Ok(out);
        }
        let mut unique = file_paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        // Each file's rows by their order key: (id, table), the unresolved
        // table's first, as one statement's ORDER BY gives them.
        let mut rows_of: HashMap<String, BTreeMap<(i64, u8), StoredRefName>> = HashMap::new();
        for needles in needles.chunks(NEEDLES_PER_STATEMENT) {
            self.stored_ref_names_through_chunk(&unique, needles, &mut rows_of)?;
        }
        for (file, rows) in rows_of {
            out.insert(file, rows.into_values().collect());
        }
        Ok(out)
    }

    /// [`Self::stored_ref_names_through`] for at most
    /// [`NEEDLES_PER_STATEMENT`] `needles`, into `rows_of`.
    fn stored_ref_names_through_chunk(
        &self,
        unique: &[String],
        needles: &[String],
        rows_of: &mut HashMap<String, BTreeMap<(i64, u8), StoredRefName>>,
    ) -> rusqlite::Result<()> {
        let chunk_size = SQLITE_PARAM_CHUNK_SIZE.saturating_sub(needles.len()).max(1);
        let names = needles
            .iter()
            .map(|_| "instr(reference_name, ?) > 0")
            .collect::<Vec<_>>()
            .join(" OR ");
        for chunk in unique.chunks(chunk_size) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let filter = format!(
                "file_path IN ({placeholders}) AND ({names}) AND (instr(reference_name, '.') > 0 \
                 OR instr(reference_name, '->') > 0 OR instr(reference_name, '::') > 0)"
            );
            let sql = format!(
                "SELECT file_path, id, from_node_id, reference_name, reference_kind, line, col, 0 \
                 FROM unresolved_refs WHERE {filter} UNION ALL SELECT file_path, id, from_node_id, \
                 reference_name, reference_kind, line, col, 1 FROM resolved_refs WHERE {filter}"
            );
            let mut params: Vec<&dyn ToSql> = Vec::with_capacity(2 * (chunk.len() + needles.len()));
            for _ in 0..2 {
                params.extend(chunk.iter().map(|p| p as &dyn ToSql));
                params.extend(needles.iter().map(|n| n as &dyn ToSql));
            }
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), |row| {
                let raw_kind = row.get::<_, String>(4)?;
                let reference_kind = if raw_kind == "function_ref" {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, i64>(1)?, row.get::<_, u8>(7)?),
                    StoredRefName {
                        site: ReferenceSite {
                            from_node_id: row.get(2)?,
                            line: row.get(5)?,
                            col: row.get(6)?,
                        },
                        reference_name: row.get(3)?,
                        reference_kind,
                    },
                ))
            })?;
            for row in rows {
                let (file, key, reference) = row?;
                rows_of.entry(file).or_default().insert(key, reference);
            }
        }
        Ok(())
    }

    /// Ports `getUnresolvedReferencesByFiles` from `upstream db/queries.ts:1663-1694`.
    /// A single-file call uses the same `file_path IN (...)` shape as the upstream chunked path.
    pub fn unresolved_refs_by_file_path(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM unresolved_refs WHERE file_path IN (?)")?;
        let rows = stmt.query_map([file_path], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// Multi-file form of [`Store::unresolved_refs_by_file_path`] mirroring the
    /// chunked `file_path IN (...)` shape of the upstream `getUnresolvedReferencesByFiles`
    /// (`upstream db/queries.ts:1663-1694`). Backs the incremental
    /// resolve path during `sync`: only refs whose source file was re-extracted
    /// (changed files + their dependents) are re-resolved, instead of the whole
    /// `unresolved_refs` table. Results are deduplicated by the file set and
    /// returned in SQLite scan order per chunk.
    pub fn unresolved_refs_by_files(
        &self,
        file_paths: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut out = Vec::new();
        if file_paths.is_empty() {
            return Ok(out);
        }
        let mut unique = file_paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!("SELECT * FROM unresolved_refs WHERE file_path IN ({placeholders})");
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_unresolved_ref)?;
            for reference in rows {
                out.push(reference?);
            }
        }
        Ok(out)
    }

    /// The unresolved references made from any of `node_ids`
    /// (`from_node_id IN (...)`, backed by `idx_unresolved_from_node`), in
    /// chunks under SQLite's parameter limit. The ids are deduplicated first;
    /// rows come in SQLite scan order per chunk.
    pub fn unresolved_refs_from_nodes(
        &self,
        node_ids: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut out = Vec::new();
        if node_ids.is_empty() {
            return Ok(out);
        }
        let mut unique = node_ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql =
                format!("SELECT * FROM unresolved_refs WHERE from_node_id IN ({placeholders})");
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_unresolved_ref)?;
            for reference in rows {
                out.push(reference?);
            }
        }
        Ok(out)
    }

    /// Read every persisted unresolved row in the selected source-site groups.
    /// Sites are sorted and deduplicated first; rows within each group are ordered
    /// by physical row id so sibling multiplicity is preserved deterministically.
    pub fn unresolved_refs_by_sites(
        &self,
        sites: &[ReferenceSite],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let unique = sites.iter().cloned().collect::<BTreeSet<_>>();
        let mut out = Vec::new();
        // No index holds a row's coordinate, so each source's rows are read
        // once for all of its sites, in id order, and put in site order.
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs WHERE from_node_id = ?1 \
             ORDER BY id"
        ))?;
        for (source, coordinates) in sites_by_source(&unique) {
            let mut found = Vec::new();
            let mut rows = stmt.query([source])?;
            while let Some(row) = rows.next()? {
                if coordinates.contains(&ref_row_coordinate(row)?) {
                    found.push(row_to_unresolved_ref_columns(row)?);
                }
            }
            found.sort_by_key(|reference| (reference.line, reference.col));
            out.extend(found);
        }
        Ok(out)
    }

    /// Delete every persisted unresolved sibling in the selected source-site
    /// groups. No target-name or edge-kind predicate may split a site group.
    pub fn delete_unresolved_refs_at_sites(
        &mut self,
        sites: &[ReferenceSite],
    ) -> rusqlite::Result<usize> {
        let unique = sites.iter().cloned().collect::<BTreeSet<_>>();
        if unique.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut removed = 0;
        {
            let mut stmt = tx.prepare_cached(
                r#"DELETE FROM unresolved_refs
                WHERE from_node_id = ?1 AND line = ?2 AND col = ?3"#,
            )?;
            for site in unique {
                removed += stmt.execute(params![site.from_node_id, site.line, site.col])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Fetch unresolved references whose `reference_name` is in `names`, chunked
    /// under SQLite's parameter limit (`reference_name IN (...)`, backed by
    /// `idx_unresolved_name`). Used by the incremental resolve path to cover the
    /// equivalence danger case: a ref in an UNCHANGED file that was previously
    /// unresolved but should now resolve because a changed file added/removed a
    /// symbol with that name. Returns rows in SQLite scan order per chunk.
    pub fn unresolved_refs_by_names(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut out = Vec::new();
        if names.is_empty() {
            return Ok(out);
        }
        let mut unique = names.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql =
                format!("SELECT * FROM unresolved_refs WHERE reference_name IN ({placeholders})");
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_unresolved_ref)?;
            for reference in rows {
                out.push(reference?);
            }
        }
        Ok(out)
    }

    /// The unresolved references of `language`, in id order: a lane whose
    /// language writes tails the shared tail lookup cannot read (an
    /// Objective-C keyword selector, `cache.storeImage:forKey:`) filters them
    /// itself.
    pub fn unresolved_refs_of_language(
        &self,
        language: Language,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self
            .conn
            .prepare("SELECT * FROM unresolved_refs WHERE language = ?1 ORDER BY id")?;
        let rows = stmt.query_map([language.as_str()], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// The files of `language` whose `extends` or `implements` references
    /// name `name`, resolved (to a node of that name) or parked (W4-DART-02).
    pub fn files_with_inheritance_refs_to(
        &self,
        language: Language,
        name: &str,
    ) -> rusqlite::Result<BTreeSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.file_path FROM edges e \
             JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target \
             WHERE e.kind IN ('extends', 'implements') AND t.name = ?2 AND s.language = ?1 \
             UNION SELECT file_path FROM unresolved_refs \
             WHERE reference_kind IN ('extends', 'implements') AND reference_name = ?2 \
             AND language = ?1",
        )?;
        stmt.query_map(params![language.as_str(), name], |row| row.get(0))?
            .collect()
    }

    /// The names `file`'s `extends` and `implements` references write: the
    /// target's name of a resolved one, the reference's own of a parked one
    /// (W4-DART-02).
    pub fn inheritance_ref_names_in_file(&self, file: &str) -> rusqlite::Result<BTreeSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name FROM edges e \
             JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target \
             WHERE e.kind IN ('extends', 'implements') AND s.file_path = ?1 \
             UNION SELECT reference_name FROM unresolved_refs \
             WHERE reference_kind IN ('extends', 'implements') AND file_path = ?1",
        )?;
        stmt.query_map(params![file], |row| row.get(0))?.collect()
    }

    /// The unresolved references of `language` written with a receiver,
    /// `receiver.member`, whose member (the text after the last `.`) is one of
    /// `members`, in id order and with no ceiling: a lane that knows which
    /// members can have moved retries every call of them (W4-PHP-01). The
    /// match runs in SQL, so the language's other references are never read.
    pub fn unresolved_refs_of_language_by_members(
        &self,
        language: Language,
        members: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut unique: Vec<&str> = members
            .iter()
            .map(String::as_str)
            .filter(|member| !member.is_empty() && !member.contains('.'))
            .collect();
        unique.sort_unstable();
        unique.dedup();
        let mut out: BTreeMap<i64, UnresolvedRef> = BTreeMap::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - 1) {
            let clauses = (0..chunk.len())
                .map(|index| format!("reference_name GLOB ?{}", index + 2))
                .collect::<Vec<_>>()
                .join(" OR ");
            let sql = format!(
                "SELECT * FROM unresolved_refs WHERE language = ?1 AND ({clauses}) ORDER BY id"
            );
            let patterns: Vec<String> = chunk.iter().map(|member| member_glob(member)).collect();
            let language = language.as_str();
            let mut params: Vec<&dyn ToSql> = vec![&language];
            params.extend(patterns.iter().map(|p| p as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            for reference in stmt.query_map(params.as_slice(), row_to_unresolved_ref)? {
                let reference = reference?;
                if let Some(id) = reference.id {
                    out.insert(id, reference);
                }
            }
        }
        Ok(out.into_values().collect())
    }

    /// [`Self::unresolved_refs_of_language_by_members`] in one pass over the
    /// language's names, for a lane with many members: each name's part
    /// after its last `.` is looked up in `members`, where the `GLOB` form
    /// matches every row against every member, and a row is read whole
    /// only once it matches. The same rows, in id order.
    pub fn unresolved_refs_of_language_by_member_set(
        &self,
        language: Language,
        members: &HashSet<String>,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut ids = Vec::new();
        {
            let mut stmt = self.conn.prepare_cached(
                "SELECT id, reference_name FROM unresolved_refs \
                 WHERE language = ?1 AND instr(reference_name, '.') > 0 ORDER BY id",
            )?;
            let mut rows = stmt.query([language.as_str()])?;
            while let Some(row) = rows.next()? {
                let name = text_column(row, 1)?;
                if name
                    .rsplit_once('.')
                    .is_some_and(|(_, member)| !member.is_empty() && members.contains(member))
                {
                    ids.push(row.get::<_, i64>(0)?);
                }
            }
        }
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id = ?1")?;
        ids.into_iter()
            .map(|id| by_id.query_row([id], row_to_unresolved_ref))
            .collect()
    }

    /// [`Self::unresolved_refs_of_language_by_members`]'s rows by file and
    /// name, counted, ordered by file and name: a lane that decides a name's
    /// calls in a file together reads the rows only of the groups it must
    /// decide call by call ([`Self::unresolved_refs_of_language_in_file`]).
    pub fn unresolved_ref_groups_of_language_by_members(
        &self,
        language: Language,
        members: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRefGroup>> {
        let mut unique: Vec<&str> = members
            .iter()
            .map(String::as_str)
            .filter(|member| !member.is_empty() && !member.contains('.'))
            .collect();
        unique.sort_unstable();
        unique.dedup();
        let mut out: BTreeMap<(String, String), usize> = BTreeMap::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - 1) {
            let clauses = (0..chunk.len())
                .map(|index| format!("reference_name GLOB ?{}", index + 2))
                .collect::<Vec<_>>()
                .join(" OR ");
            let sql = format!(
                "SELECT file_path, reference_name, COUNT(*) FROM unresolved_refs \
                 WHERE language = ?1 AND ({clauses}) GROUP BY file_path, reference_name"
            );
            let patterns: Vec<String> = chunk.iter().map(|member| member_glob(member)).collect();
            let language = language.as_str();
            let mut params: Vec<&dyn ToSql> = vec![&language];
            params.extend(patterns.iter().map(|p| p as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            let mut rows = stmt.query(params.as_slice())?;
            while let Some(row) = rows.next()? {
                let count: i64 = row.get(2)?;
                *out.entry((row.get(0)?, row.get(1)?)).or_default() +=
                    usize::try_from(count).unwrap_or(0);
            }
        }
        Ok(out
            .into_iter()
            .map(|((file_path, reference_name), rows)| UnresolvedRefGroup {
                file_path,
                reference_name,
                rows,
            })
            .collect())
    }

    /// [`Self::unresolved_ref_groups_of_language_by_members`] in one pass
    /// over the language's groups, for a lane with many members, as
    /// [`Self::unresolved_refs_of_language_by_member_set`] reads the rows:
    /// the same groups, in the same order.
    pub fn unresolved_ref_groups_of_language_by_member_set(
        &self,
        language: Language,
        members: &HashSet<String>,
    ) -> rusqlite::Result<Vec<UnresolvedRefGroup>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT file_path, reference_name, COUNT(*) FROM unresolved_refs \
             WHERE language = ?1 AND instr(reference_name, '.') > 0 \
             GROUP BY file_path, reference_name",
        )?;
        let mut rows = stmt.query([language.as_str()])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let name = text_column(row, 1)?;
            if name
                .rsplit_once('.')
                .is_some_and(|(_, member)| !member.is_empty() && members.contains(member))
            {
                let count: i64 = row.get(2)?;
                out.push(UnresolvedRefGroup {
                    file_path: row.get(0)?,
                    reference_name: name.to_string(),
                    rows: usize::try_from(count).unwrap_or(0),
                });
            }
        }
        out.sort();
        Ok(out)
    }

    /// The unresolved references of `language` in `file_path` whose name
    /// `keep` accepts, in id order: the groups of
    /// [`Self::unresolved_ref_groups_of_language_by_members`] a lane decides
    /// call by call in one file, read in one pass over the file's rows
    /// however many names it keeps. A row is read whole only once its name
    /// is kept.
    pub fn unresolved_refs_of_language_in_file(
        &self,
        language: Language,
        file_path: &str,
        keep: impl Fn(&str) -> bool,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self
            .conn
            .prepare_cached(&unresolved_refs_of_language_in_file_sql())?;
        let mut rows = stmt.query(params![file_path, language.as_str()])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            if keep(text_column(row, REF_NAME_COLUMN)?) {
                out.push(row_to_unresolved_ref_columns(row)?);
            }
        }
        Ok(out)
    }

    /// The unresolved references written in `language` through one of
    /// `receivers`, named `<receiver>.<…>` (`Provider.autoDispose`), in id
    /// order: a sync retries those whose receiver's type came or went
    /// (W4-DART-03), which the tail lookup never names.
    pub fn unresolved_refs_of_language_through(
        &self,
        language: Language,
        receivers: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut unique: Vec<&str> = receivers
            .iter()
            .map(String::as_str)
            .filter(|receiver| !receiver.is_empty())
            .collect();
        unique.sort_unstable();
        unique.dedup();
        let mut out: BTreeMap<i64, UnresolvedRef> = BTreeMap::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - 1) {
            let clauses = (0..chunk.len())
                .map(|index| format!("reference_name GLOB ?{}", index + 2))
                .collect::<Vec<_>>()
                .join(" OR ");
            let sql = format!(
                "SELECT * FROM unresolved_refs WHERE language = ?1 AND ({clauses}) ORDER BY id"
            );
            // `*`, `?` and `[` are GLOB's own; a bracket makes each literal.
            let patterns: Vec<String> = chunk
                .iter()
                .map(|receiver| {
                    let mut escaped = String::new();
                    for c in receiver.chars() {
                        match c {
                            '*' => escaped.push_str("[*]"),
                            '?' => escaped.push_str("[?]"),
                            '[' => escaped.push_str("[[]"),
                            _ => escaped.push(c),
                        }
                    }
                    escaped.push_str(".*");
                    escaped
                })
                .collect();
            let language = language.as_str();
            let mut params: Vec<&dyn ToSql> = vec![&language];
            params.extend(patterns.iter().map(|p| p as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            for reference in stmt.query_map(params.as_slice(), row_to_unresolved_ref)? {
                let reference = reference?;
                if let Some(id) = reference.id {
                    out.insert(id, reference);
                }
            }
        }
        Ok(out.into_values().collect())
    }

    /// The unresolved references written in one of `languages`, whose names
    /// ignore case, named like one of `names` in any ASCII case (SQLite's
    /// `lower`, as the case-insensitive node lookup folds), in id order: a
    /// sync retries `\HELPER()` once a `helper` comes or goes (W4-PHP-02). No
    /// index folds case, so those languages' rows are scanned.
    pub fn unresolved_refs_by_folded_names(
        &self,
        languages: &[Language],
        names: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if languages.is_empty() || names.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique = names.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let languages: Vec<&str> = languages.iter().map(|language| language.as_str()).collect();
        let language_slots = std::iter::repeat_n("?", languages.len())
            .collect::<Vec<_>>()
            .join(",");
        let mut out: BTreeMap<i64, UnresolvedRef> = BTreeMap::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - languages.len()) {
            let name_slots = std::iter::repeat_n("lower(?)", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT * FROM unresolved_refs WHERE language IN ({language_slots}) \
                 AND lower(reference_name) IN ({name_slots}) ORDER BY id"
            );
            let mut params: Vec<&dyn ToSql> = languages
                .iter()
                .map(|language| language as &dyn ToSql)
                .collect();
            params.extend(chunk.iter().map(|name| name as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            for reference in stmt.query_map(params.as_slice(), row_to_unresolved_ref)? {
                let reference = reference?;
                if let Some(id) = reference.id {
                    out.insert(id, reference);
                }
            }
        }
        Ok(out.into_values().collect())
    }

    /// Sites of the surviving non-`contains` edges whose source is written in
    /// one of `languages` and whose target is named like one of `names` in
    /// any ASCII case, in either file relation: a case-insensitive language's
    /// fuzzy match keeps a target only while it is the one node of its name in
    /// any case, so a namesake that comes, goes or changes in another case
    /// moves it (W4-PHP-03).
    pub fn reference_sites_of_edges_to_folded_targets(
        &self,
        languages: &[Language],
        names: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        if languages.is_empty() || names.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique = names.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let languages: Vec<&str> = languages.iter().map(|language| language.as_str()).collect();
        let mut out = BTreeSet::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE - languages.len()) {
            let sql = folded_target_sites_sql(chunk.len(), languages.len());
            let mut params: Vec<&dyn ToSql> = chunk.iter().map(|name| name as &dyn ToSql).collect();
            params.extend(languages.iter().map(|language| language as &dyn ToSql));
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The unresolved PHP calls through a class written with a namespace
    /// (`F\FirstName::make()`, recorded `F\FirstName.make`), in id order: a
    /// sync retries those through a class whose name came or went, with no
    /// ceiling (W4-PHP-02).
    pub fn unresolved_php_calls_through_qualified_classes(
        &self,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut stmt = self.conn.prepare(
            "SELECT * FROM unresolved_refs WHERE language = 'php' AND reference_kind = 'calls' \
             AND instr(reference_name, '\\') > 0 AND instr(reference_name, '.') > 0 ORDER BY id",
        )?;
        let rows = stmt.query_map([], row_to_unresolved_ref)?;
        rows.collect()
    }

    /// The language and the site of each row of
    /// [`Self::unresolved_refs_by_name_tails`] with no ceiling whose name is
    /// written as a `::` path that `keep` accepts, in the same id order. Only
    /// the id and the name of each `::` path are scanned, from the covering
    /// `idx_unresolved_name`; the columns a site needs are read for a name
    /// `keep` accepts that can end in one of `names` (the tail is told from
    /// the name alone unless it holds a `/`, and checked again with the
    /// row's kind).
    pub fn unresolved_path_ref_sites_by_name_tails(
        &self,
        names: &[String],
        keep: impl Fn(&str) -> bool,
    ) -> rusqlite::Result<Vec<(Language, FileReferenceSite)>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference_name FROM unresolved_refs WHERE instr(reference_name, '::') > 0",
        )?;
        // Each name is read where SQLite holds it, never copied.
        let mut ids = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name = row.get_ref(1)?.as_str()?;
            let base = strip_erlang_arity(name);
            let tail = base.rfind(['.', ':']).map_or(base, |at| &base[at + 1..]);
            if (name.contains('/') || names.contains(tail)) && keep(name) {
                ids.push(row.get::<_, i64>(0)?);
            }
        }
        drop(rows);
        ids.sort_unstable();
        let mut by_id = self.conn.prepare_cached(
            "SELECT reference_name, reference_kind, language, file_path, from_node_id, line, col \
             FROM unresolved_refs WHERE id = ?1",
        )?;
        let mut out = Vec::new();
        for id in ids {
            let (name, kind, language, site) = by_id.query_row([id], |row| {
                let raw_kind = row.get::<_, String>(1)?;
                let kind = if raw_kind == "function_ref" {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok((
                    row.get::<_, String>(0)?,
                    kind,
                    parse_language(row.get::<_, String>(2)?)?,
                    FileReferenceSite {
                        file_path: row.get(3)?,
                        site: Some(ReferenceSite {
                            from_node_id: row.get(4)?,
                            line: row.get(5)?,
                            col: row.get(6)?,
                        }),
                    },
                ))
            })?;
            let tail = reference_name_tail_of(&name, kind);
            if tail != name && names.contains(tail) {
                out.push((language, site));
            }
        }
        Ok(out)
    }

    /// The language and site of each reference
    /// [`Self::unresolved_refs_by_name_tails`] reads for `names` with no
    /// ceiling, and of each function value it reads for `value_names`, in
    /// the same id order. Only the id and the name of each row written with
    /// a `.` or `:` are scanned, from the covering `idx_unresolved_name`;
    /// the columns a site needs are read for a name that can end in one of
    /// the names (the tail is told from the name alone unless it holds a
    /// `/`), and the tail is checked again with the row's kind.
    pub fn unresolved_ref_sites_by_name_tails(
        &self,
        names: &[String],
        value_names: &[String],
    ) -> rusqlite::Result<Vec<(Language, FileReferenceSite)>> {
        if names.is_empty() && value_names.is_empty() {
            return Ok(Vec::new());
        }
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        let value_names: HashSet<&str> = value_names.iter().map(String::as_str).collect();
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference_name FROM unresolved_refs \
             WHERE instr(reference_name, '.') > 0 OR instr(reference_name, ':') > 0",
        )?;
        // Each name is read where SQLite holds it, never copied.
        let mut ids = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name = row.get_ref(1)?.as_str()?;
            let base = strip_erlang_arity(name);
            let tail = base.rfind(['.', ':']).map_or(base, |at| &base[at + 1..]);
            if name.contains('/') || names.contains(tail) || value_names.contains(tail) {
                ids.push(row.get::<_, i64>(0)?);
            }
        }
        drop(rows);
        ids.sort_unstable();
        let mut by_id = self.conn.prepare_cached(
            "SELECT reference_name, reference_kind, language, file_path, from_node_id, line, col \
             FROM unresolved_refs WHERE id = ?1",
        )?;
        let mut out = Vec::new();
        for id in ids {
            let (name, kind, function_value, language, site) = by_id.query_row([id], |row| {
                let raw_kind = row.get::<_, String>(1)?;
                let function_value = raw_kind == "function_ref";
                let kind = if function_value {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok((
                    row.get::<_, String>(0)?,
                    kind,
                    function_value,
                    parse_language(row.get::<_, String>(2)?)?,
                    FileReferenceSite {
                        file_path: row.get(3)?,
                        site: Some(ReferenceSite {
                            from_node_id: row.get(4)?,
                            line: row.get(5)?,
                            col: row.get(6)?,
                        }),
                    },
                ))
            })?;
            let tail = reference_name_tail_of(&name, kind);
            if tail != name
                && (names.contains(tail) || (function_value && value_names.contains(tail)))
            {
                out.push((language, site));
            }
        }
        Ok(out)
    }

    /// The sites of the `calls` edges import resolution made into another
    /// file's constant or variable (`sys.readFile()` on an imported `sys`)
    /// whose qualified reference at the site ends in one of `names`: one pass
    /// over those edges, a site read each. Sorted, each site once.
    pub fn imported_value_call_sites_by_name_tails(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        // CROSS JOIN pins the order: from the value nodes to the edges into
        // them, never from every `calls` edge (`idx_edges_kind`).
        let mut stmt = self.conn.prepare_cached(
            r#"SELECT s.file_path, e.source, e.line, e.col
            FROM nodes t
            CROSS JOIN edges e ON e.target = t.id AND e.kind = 'calls'
            CROSS JOIN nodes s ON s.id = e.source
            WHERE t.kind IN ('constant', 'variable') AND s.file_path <> t.file_path
                AND e.line IS NOT NULL AND e.col IS NOT NULL
                AND (CASE WHEN json_valid(e.metadata)
                    THEN json_extract(e.metadata, '$.resolvedBy') END) = 'import'"#,
        )?;
        let edges = stmt
            .query_map([], row_to_file_reference_site)?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        let mut at = self.conn.prepare_cached(
            "SELECT reference_name FROM resolved_refs \
             WHERE from_node_id = ?1 AND line = ?2 AND col = ?3 AND reference_kind = 'calls'",
        )?;
        let mut out = Vec::new();
        for found in edges {
            let Some(site) = &found.site else { continue };
            let mut rows = at.query(params![site.from_node_id, site.line, site.col])?;
            let mut gained = false;
            while let Some(row) = rows.next()? {
                let name = row.get_ref(0)?.as_str()?;
                let tail = reference_name_tail_of(name, EdgeKind::Calls);
                gained |= tail != name && names.contains(tail);
            }
            if gained {
                out.push(found);
            }
        }
        Ok(out)
    }

    /// The unresolved references written with a qualifier (`User.create`,
    /// `objectType.IsEnum`) whose [`reference_name_tail`] is one of `names`,
    /// the symbol names a sync's changed files touched (upstream #1240's
    /// `name_tail` retry). The whole-name lookup,
    /// [`Self::unresolved_refs_by_names`], never matches them. A tail more
    /// than `per_key_ceiling` such references share is skipped, as
    /// upstream's per-name ceiling skips names that common; C# method-group
    /// values are counted apart ([`is_csharp_member_value`]).
    pub fn unresolved_refs_by_name_tails(
        &self,
        names: &[String],
        per_key_ceiling: usize,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        // Every dotted or colon reference's name, kind and language first,
        // the rest of a row read only for the ones chosen (W5-08): the same
        // rows, the same order.
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference_name, reference_kind, language FROM unresolved_refs \
             WHERE instr(reference_name, '.') > 0 OR instr(reference_name, ':') > 0 ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let raw_kind = row.get::<_, String>(2)?;
                let name = row.get::<_, String>(1)?;
                let language = text_column(row, 3)?;
                let value = is_csharp_member_value(&raw_kind, language);
                let uncapped = wakes_past_the_tail_ceiling(&raw_kind, &name, language);
                let kind = if raw_kind == "function_ref" {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok((row.get::<_, i64>(0)?, name, kind, value, uncapped))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut buckets: BTreeMap<(String, bool), Vec<usize>> = BTreeMap::new();
        let mut chosen = BTreeSet::new();
        for (index, (_, name, kind, value, uncapped)) in rows.iter().enumerate() {
            let tail = reference_name_tail(name, *kind);
            if tail != *name && names.contains(tail.as_str()) {
                if *uncapped {
                    chosen.insert(index);
                } else {
                    buckets.entry((tail, *value)).or_default().push(index);
                }
            }
        }
        for indexes in buckets.values() {
            if indexes.len() <= per_key_ceiling {
                chosen.extend(indexes.iter().copied());
            }
        }
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id = ?1")?;
        chosen
            .into_iter()
            .map(|index| by_id.query_row([rows[index].0], row_to_unresolved_ref))
            .collect()
    }

    /// The parked references whose [`reference_name_tail`] is `name`, or
    /// that are written as `name` whole, leaving out the kinds in
    /// `exclude_kinds`: at most `limit` of them in file, line, column and id
    /// order, and how many there are in all (upstream
    /// `getFailedReferencesByTail`, #3407: a reference the resolver gave up
    /// on, `h.ServeHTTP()` through an interface, `x.update()` on a receiver
    /// it could not type). These are the rows of
    /// [`Self::unresolved_refs_by_names`] for `name` and of
    /// [`Self::unresolved_refs_by_name_tails`] for `name` with no ceiling,
    /// and the references written as a path with neither `.` nor `:`
    /// (`lib/helper`), which that lookup does not read. A `references`
    /// reference written as a path ends in its file's stem here
    /// (`snippets/price.liquid` -> `price`), where upstream's stored tail is
    /// the file's name (`price.liquid`), a route's `module:<stem>`, or the
    /// whole path when it has no extension, so upstream's lookup does not
    /// return those rows for the stem.
    ///
    /// There is no tail column to look up, so one scan of the covering
    /// `idx_unresolved_name` reads every name that holds `name` (a tail is
    /// part of its name), and a row is read whole only for a name that can
    /// end in it: `name` itself, one written as a path, or one whose part
    /// after its last `.` or `:`, an Erlang arity dropped, is `name`.
    pub fn unresolved_refs_by_name_tail(
        &self,
        name: &str,
        exclude_kinds: &[EdgeKind],
        limit: usize,
    ) -> rusqlite::Result<(Vec<UnresolvedRef>, usize)> {
        if name.is_empty() {
            return Ok((Vec::new(), 0));
        }
        let mut stmt = self.conn.prepare_cached(UNRESOLVED_NAMES_HOLDING)?;
        let candidates = stmt
            .query_map([name], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id = ?1")?;
        let mut found = Vec::new();
        for (id, reference_name) in candidates {
            if !may_end_in(&reference_name, name) {
                continue;
            }
            let reference = by_id.query_row([id], row_to_unresolved_ref)?;
            if exclude_kinds.contains(&reference.reference_kind) {
                continue;
            }
            if reference.reference_name == name
                || reference_name_tail_of(&reference.reference_name, reference.reference_kind)
                    == name
            {
                found.push(reference);
            }
        }
        found.sort_by(|a, b| {
            (&a.file_path, a.line, a.col, a.id).cmp(&(&b.file_path, b.line, b.col, b.id))
        });
        let total = found.len();
        found.truncate(limit);
        Ok((found, total))
    }

    /// The parked references a sync retries by the names its changed files
    /// touched that the whole-name lookup ([`Self::unresolved_refs_by_names`])
    /// never matches, found in one pass over the table (W5-08), each row once
    /// in id order: a qualified reference by its tail, a tail more than
    /// `tail_ceiling` share skipped, C# method-group values counted apart
    /// ([`Self::unresolved_refs_by_name_tails`]); a PHP call written `\helper()` by its name, and a name of
    /// `folded_languages`, in any ASCII case
    /// ([`Self::unresolved_refs_by_folded_names`]); and a PHP call through a
    /// class written with a namespace whose class or member is one of the
    /// names ([`Self::unresolved_php_calls_through_qualified_classes`]).
    pub fn unresolved_refs_retried_by_names(
        &self,
        names: &[String],
        tail_ceiling: usize,
        folded_languages: &[Language],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let exact: HashSet<&str> = names.iter().map(String::as_str).collect();
        // SQLite's `lower` folds ASCII letters only, as `to_ascii_lowercase`.
        let folded: HashSet<String> = names.iter().map(|name| name.to_ascii_lowercase()).collect();
        let rooted: HashSet<String> = names
            .iter()
            .map(|name| format!("\\{name}").to_ascii_lowercase())
            .collect();
        let php = Language::Php.as_str();
        let mut languages: Vec<&str> = folded_languages
            .iter()
            .map(|language| language.as_str())
            .chain([php])
            .collect();
        languages.sort_unstable();
        languages.dedup();
        let folded_languages: HashSet<&str> = folded_languages
            .iter()
            .map(|language| language.as_str())
            .collect();
        let sql = format!(
            "SELECT id, reference_name, reference_kind, language FROM unresolved_refs \
             WHERE instr(reference_name, '.') > 0 OR instr(reference_name, ':') > 0 \
             OR language IN ({}) ORDER BY id",
            std::iter::repeat_n("?", languages.len())
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut tails: HashMap<(String, bool), Vec<i64>> = HashMap::new();
        let mut chosen = BTreeSet::new();
        {
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(rusqlite::params_from_iter(languages.iter()))?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let name = text_column(row, 1)?;
                let raw_kind = text_column(row, 2)?;
                let language = text_column(row, 3)?;
                if name.contains(['.', ':']) {
                    let tail = reference_name_tail_of(name, edge_kind_of(raw_kind)?);
                    if tail != name && exact.contains(tail) {
                        if wakes_past_the_tail_ceiling(raw_kind, name, language) {
                            chosen.insert(id);
                        } else {
                            let value = is_csharp_member_value(raw_kind, language);
                            tails.entry((tail.to_string(), value)).or_default().push(id);
                        }
                    }
                }
                let is_php = language == php;
                let in_any_case = (is_php || folded_languages.contains(language)) && {
                    let lowered = name.to_ascii_lowercase();
                    (is_php && rooted.contains(&lowered))
                        || (folded_languages.contains(language) && folded.contains(&lowered))
                };
                let through_class = is_php
                    && raw_kind == "calls"
                    && name.contains('\\')
                    && name.rsplit_once('.').is_some_and(|(class, member)| {
                        exact.contains(member)
                            || class
                                .rsplit('\\')
                                .next()
                                .is_some_and(|class| exact.contains(class))
                    });
                if in_any_case || through_class {
                    chosen.insert(id);
                }
            }
        }
        for ids in tails.values() {
            if ids.len() <= tail_ceiling {
                chosen.extend(ids.iter().copied());
            }
        }
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id = ?1")?;
        chosen
            .into_iter()
            .map(|id| by_id.query_row([id], row_to_unresolved_ref))
            .collect()
    }

    /// The unresolved references written through one of `receivers`
    /// (`User.create`, `User::create`): a name that starts with the receiver
    /// and then `.` or `::`, each found by a range over `idx_unresolved_name`,
    /// however many there are (W5-07). Each row once, ordered by id.
    pub fn unresolved_refs_by_receivers(
        &self,
        receivers: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut out: BTreeMap<i64, UnresolvedRef> = BTreeMap::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT * FROM unresolved_refs WHERE reference_name >= ?1 AND reference_name < ?2",
        )?;
        for receiver in receivers {
            // The byte after each separator bounds the range: `.` is 0x2E and
            // `/` 0x2F, `:` is 0x3A and `;` 0x3B.
            for (low, high) in [
                (format!("{receiver}."), format!("{receiver}/")),
                (format!("{receiver}::"), format!("{receiver}:;")),
            ] {
                for reference in stmt.query_map(params![low, high], row_to_unresolved_ref)? {
                    let reference = reference?;
                    if let Some(id) = reference.id {
                        out.entry(id).or_insert(reference);
                    }
                }
            }
        }
        Ok(out.into_values().collect())
    }

    /// The parked imports a sync that adds files should retry (upstream
    /// `getRetryableFailedImports`, #2392). An import names a file, a folder or
    /// a namespace, which the symbol-name lookup cannot match, so it is found by
    /// `path_keys` (each added file's [`import_path_keys`]) as its tail or its
    /// whole name, and by `names` (the namespaces and modules the changed files
    /// declare) as its whole name when its tail is something else. A
    /// reference written as a path is looked up as an import is. A key more
    /// than `per_key_ceiling` rows share is skipped, as the symbol lookup's
    /// keys are.
    pub fn retryable_failed_imports(
        &self,
        path_keys: &[String],
        names: &[String],
        per_key_ceiling: usize,
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if path_keys.is_empty() && names.is_empty() {
            return Ok(Vec::new());
        }
        let path_keys: HashSet<&str> = path_keys.iter().map(String::as_str).collect();
        let names: HashSet<&str> = names.iter().map(String::as_str).collect();
        // Each candidate row's id, name and kind first, read without copying,
        // the rest of a row only for the ones chosen (W5-09): the same rows in
        // the same order.
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference_name, reference_kind FROM unresolved_refs \
             WHERE reference_kind = 'imports' \
             OR (reference_kind = 'references' AND instr(reference_name, '/') > 0) ORDER BY id",
        )?;
        // One bucket per (lookup, key), counted against the ceiling apiece.
        let mut buckets: BTreeMap<(u8, String), Vec<i64>> = BTreeMap::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let name = text_column(row, 1)?;
            let tail = reference_name_tail_of(name, edge_kind_of(text_column(row, 2)?)?);
            if path_keys.contains(tail) {
                buckets.entry((0, tail.to_string())).or_default().push(id);
            }
            if path_keys.contains(name) {
                buckets.entry((1, name.to_string())).or_default().push(id);
            }
            if names.contains(name) && tail != name {
                buckets.entry((2, name.to_string())).or_default().push(id);
            }
        }
        drop(rows);
        let mut chosen = BTreeSet::new();
        for ids in buckets.values() {
            if ids.len() <= per_key_ceiling {
                chosen.extend(ids.iter().copied());
            }
        }
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM unresolved_refs WHERE id = ?1")?;
        chosen
            .into_iter()
            .map(|id| by_id.query_row([id], row_to_unresolved_ref))
            .collect()
    }

    /// The failed `imports` references a sync that adds files resolves
    /// again where they are written (upstream #2528), which no added file's
    /// key finds: a scoped package (`@acme/common`), which a `tsconfig` path
    /// or a workspace member maps to a file under another name than its last
    /// segment, and an import of the importing file's own folder or the one
    /// above (`.`, `./`, `..`, `../`), whose tail names nothing, and a
    /// Python module written relative to the importer's package (`...`,
    /// `.models`, `..sub.mod`), which names a file only through where it is
    /// written and which the tail ceiling would leave out of a crowded key.
    /// Each distinct name, file and language once, by name then file: one
    /// scan of the failed imports, through no per-key ceiling, since the
    /// caller keeps only those that now resolve to an added file.
    pub fn failed_js_module_imports(&self) -> rusqlite::Result<Vec<(String, String, Language)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT reference_name, file_path, language FROM unresolved_refs \
             WHERE reference_kind = 'imports' \
             AND (reference_name IN ('.', './', '..', '../') \
             OR (reference_name GLOB '@?*/?*' AND reference_name NOT GLOB '@*/*/*') \
             OR (language = 'python' AND reference_name GLOB '.*')) \
             ORDER BY reference_name, file_path, language",
        )?;
        stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                parse_language(row.get::<_, String>(2)?)?,
            ))
        })?
        .collect()
    }

    /// Python from-imports with an alias, including names already resolved
    /// through a star import. An added submodule can displace that answer.
    /// Read each statement once, however many names it imports.
    pub fn python_aliased_imports(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT file_path, signature FROM nodes \
             WHERE kind = 'import' AND language = 'python' AND signature GLOB 'from*' \
             AND signature GLOB '*[' || char(9, 10, 13, 32) || ']as[' || char(9, 10, 13, 32) || ']*' \
             ORDER BY file_path, signature",
        )?;
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    /// The resolved imports a sync that adds files reads again (W7-27, the
    /// resolved counterpart of [`Self::retryable_failed_imports`]): an added
    /// file can come ahead of a resolved import's answer, which no edge into
    /// a changed file and no touched name reaches. The rows of
    /// `resolved_refs` the parked lookup would take from `unresolved_refs`
    /// for `path_keys`, by their tail or their whole name, with no per-key
    /// ceiling: a key left out would leave an import a fresh index answers
    /// another way. One scan of `resolved_refs`, which no index holds by
    /// name; in id order.
    pub fn resolved_imports_naming(
        &self,
        path_keys: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if path_keys.is_empty() {
            return Ok(Vec::new());
        }
        let path_keys: HashSet<&str> = path_keys.iter().map(String::as_str).collect();
        // Each row's id, name and kind first, read without copying, the
        // rest of a row only for the ones chosen, as the parked lookup does.
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, reference_name, reference_kind FROM resolved_refs \
             WHERE reference_kind = 'imports' \
             OR (reference_kind = 'references' AND instr(reference_name, '/') > 0) ORDER BY id",
        )?;
        let mut chosen = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let name = text_column(row, 1)?;
            let tail = reference_name_tail_of(name, edge_kind_of(text_column(row, 2)?)?);
            if path_keys.contains(tail) || path_keys.contains(name) {
                chosen.push(id);
            }
        }
        drop(rows);
        let mut by_id = self
            .conn
            .prepare_cached("SELECT * FROM resolved_refs WHERE id = ?1")?;
        chosen
            .into_iter()
            .map(|id| by_id.query_row([id], row_to_unresolved_ref))
            .collect()
    }

    /// The targets of the edges of `kind` written at a reference site
    /// (`source`, `line`, `col`), other than synthesized ones, sorted: what
    /// a resolved reference there answered (W7-27).
    pub fn edge_targets_at_site(
        &self,
        source: &str,
        line: i64,
        col: i64,
        kind: EdgeKind,
    ) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT e.target FROM edges e WHERE e.source = ?1 AND e.line = ?2 \
             AND e.col = ?3 AND e.kind = ?4 AND NOT ({SYNTHESIZED_E}) ORDER BY e.target"
        ))?;
        let rows = stmt.query_map(params![source, line, col, kind.as_str()], |row| {
            row.get::<_, String>(0)
        })?;
        rows.collect()
    }

    /// The JavaScript-family files whose import of `file` holds a binding that
    /// does not resolve into it (upstream #2450): another file X with an
    /// `imports` edge into `file`'s file node, X's `import` node around that
    /// edge's line, and within that node's lines either an unresolved
    /// `imports` reference other than the statement's own path (`W` of
    /// `import { Widget as W } from './widgets/Widget'` while the module
    /// declares no `Widget`) or an `imports` edge from X that import
    /// resolution did not make (`resolvedBy` other than `import`: `W` matched
    /// by its name, to a namesake in the module or elsewhere). The statement's
    /// edge to the file node itself is its path, not a binding. An edit that
    /// gives the module what such a binding imports reaches it by no name, as
    /// the binding is written under its own. Read it before `file`'s old
    /// nodes go: the edges into them go with them. Sorted, each file once.
    pub fn importers_with_unbound_bindings(&self, file: &str) -> rusqlite::Result<Vec<String>> {
        // CROSS JOIN pins the order: from the file's node to the edges into
        // it, never from every `imports` edge (`idx_edges_kind`).
        let mut stmt = self.conn.prepare_cached(
            r#"SELECT DISTINCT s.file_path
            FROM nodes f
            CROSS JOIN edges e ON e.target = f.id AND e.kind = 'imports'
            CROSS JOIN nodes s ON s.id = e.source
            CROSS JOIN nodes i ON i.file_path = s.file_path AND i.kind = 'import'
                AND i.start_line <= e.line AND e.line <= i.end_line
            WHERE f.file_path = ?1 AND f.kind = 'file' AND s.file_path <> ?1
                AND i.language IN
                    ('typescript', 'tsx', 'javascript', 'jsx', 'arkts', 'svelte', 'vue', 'astro')
                AND (
                    EXISTS (
                        SELECT 1 FROM unresolved_refs u
                        WHERE u.file_path = s.file_path AND u.reference_kind = 'imports'
                            AND u.line BETWEEN i.start_line AND i.end_line
                            AND u.reference_name <> i.name
                    )
                    OR EXISTS (
                        SELECT 1 FROM nodes x
                        CROSS JOIN edges b ON b.source = x.id AND b.kind = 'imports'
                        WHERE x.file_path = s.file_path
                            AND b.line BETWEEN i.start_line AND i.end_line
                            AND b.target <> f.id
                            AND (CASE WHEN json_valid(b.metadata)
                                THEN json_extract(b.metadata, '$.resolvedBy') END)
                                IS NOT 'import'
                    )
                )
            ORDER BY 1"#,
        )?;
        let rows = stmt.query_map([file], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Ports `getStats` count SQL from `upstream db/queries.ts:1746-1756`.
    pub fn counts(&self) -> rusqlite::Result<StoreCounts> {
        self.conn.query_row(
            r#"
            SELECT
              (SELECT COUNT(*) FROM nodes) AS node_count,
              (SELECT COUNT(*) FROM edges) AS edge_count,
              (SELECT COUNT(*) FROM files) AS file_count
            "#,
            [],
            |row| {
                Ok(StoreCounts {
                    node_count: row.get("node_count")?,
                    edge_count: row.get("edge_count")?,
                    file_count: row.get("file_count")?,
                })
            },
        )
    }

    /// Reclaim on-disk space after a full index by folding the WAL back into the
    /// main database file and truncating the `-wal` sidecar (`wal_checkpoint(TRUNCATE)`).
    /// This is a pure space-reclaim no-op on content: nodes, edges, FTS rows, and the
    /// `.schema` (including `sqlite_master` statement order) stay byte-identical, so it
    /// preserves golden byte-equivalence.
    ///
    /// `VACUUM` is intentionally NOT run here. VACUUM rewrites `sqlite_master`, which
    /// reorders the schema statements (all tables first, then indexes, then the FTS
    /// virtual table + triggers) relative to the upstream creation order. That reorder is
    /// content-preserving for data but breaks the order-sensitive Tier-1 `.schema`
    /// equivalence oracle (verified: even VACUUMing the upstream golden DB reorders its
    /// `.schema`). The checkpoint keeps the file compact while staying golden-equivalent.
    ///
    /// `PRAGMA incremental_vacuum` returns freelist pages to the OS without rewriting
    /// `sqlite_master`, so it shrinks fragmented auto_vacuum=INCREMENTAL DBs (the fresh
    /// DBs this port now creates) while preserving `.schema` order. On a legacy
    /// auto_vacuum=NONE DB it is a safe no-op, so old indexes are unaffected.
    ///
    /// Must be called with no active transaction.
    pub fn compact(&self) -> rusqlite::Result<()> {
        self.conn
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        // `PRAGMA incremental_vacuum` performs its work as its result is stepped; the
        // statement must be iterated to completion to reclaim ALL freelist pages.
        // rusqlite's `execute_batch` does not fully drive that iteration (it reclaims
        // only one page), so prepare + drain the rows explicitly.
        let mut stmt = self.conn.prepare("PRAGMA incremental_vacuum")?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Tune THIS connection for a from-scratch bulk index: drop `synchronous` to
    /// `OFF`, grow the page cache, stop memory-mapping the file, and (unless opted
    /// out) DEFER WAL auto-checkpointing for the whole run (#1231). This trades crash durability
    /// for throughput during the one-shot full index, which is always safe because
    /// the full-index path starts from an empty DB (`index --force` removes the file
    /// first) and is re-runnable from scratch on failure.
    ///
    /// WAL deferral (`wal_autocheckpoint=0`): SQLite's default 1000-page
    /// auto-checkpoint re-writes hot B-tree/FTS pages into the main DB file over and
    /// over during a bulk index — the dominant disk cost on HDD-class storage. With
    /// autocheckpoint off, the store becomes near-sequential WAL appends; WAL growth
    /// is bounded instead by [`Store::checkpoint_wal_if_over`], and the final
    /// [`Store::restore_default_pragmas`] / [`Store::compact`] folds the WAL back with
    /// one `wal_checkpoint(TRUNCATE)`. Set `CODEGRAPH_NO_WAL_DEFER=1` to keep the
    /// default autocheckpoint interval.
    ///
    /// No memory map (`mmap_size=0`): the page cache already holds the pages a
    /// full index writes and reads back, so mapping the file as well counted the
    /// database twice in peak RSS (once as cache, once as mapped file pages)
    /// without making the index faster.
    ///
    /// `synchronous`, `cache_size`, `mmap_size`, and `wal_autocheckpoint` are all
    /// durability/scheduling knobs only: none alters committed content, so golden
    /// byte-equivalence is preserved. `wal_autocheckpoint` is a per-connection
    /// setting, so a later reopen of this DB resets to the compiled default (1000).
    /// MUST be scoped to the CLI full-index connection — never the shared
    /// `Store::open` defaults used by sync/daemon/watch. Pair with
    /// [`Store::restore_default_pragmas`] (via a Drop guard) so the restore runs on
    /// both the happy and the error path.
    pub fn set_bulk_index_pragmas(&self) -> rusqlite::Result<()> {
        self.conn.pragma_update(None, "synchronous", "OFF")?;
        self.conn.pragma_update(None, "cache_size", -262_144)?;
        self.conn.pragma_update(None, "mmap_size", 0_i64)?;
        if !wal_defer_disabled() {
            self.conn.pragma_update(None, "wal_autocheckpoint", 0)?;
        }
        Ok(())
    }

    /// Let THIS incremental-sync connection's WAL grow to the WAL valve
    /// threshold (`CODEGRAPH_WAL_VALVE_MB`, never below SQLite's default 1000
    /// pages) before SQLite checkpoints it on its own. A sync ends with
    /// [`Store::finish_current_mutation`]'s `wal_checkpoint(TRUNCATE)`, which
    /// folds every frame the sync wrote, so the default 1000-page
    /// auto-checkpoints before it only copied pages that later transactions of
    /// the same sync wrote again, each with its own WAL and database `fsync`.
    /// Commit points and `synchronous=NORMAL` are unchanged, and a crash still
    /// leaves the committed prefix of the sync's transactions, as it could
    /// before the first auto-checkpoint. A per-connection setting, so the next
    /// open starts from the default again. Set `CODEGRAPH_NO_WAL_DEFER=1` to
    /// keep the default interval.
    pub fn defer_wal_checkpoints_to_valve(&self) -> rusqlite::Result<()> {
        if wal_defer_disabled() {
            return Ok(());
        }
        let page_size: i64 = self
            .conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;
        self.conn.pragma_update(
            None,
            "wal_autocheckpoint",
            sync_autocheckpoint_pages(wal_valve_threshold_bytes(), page_size),
        )
    }

    /// Size in bytes of the `-wal` sidecar, or 0 when it does not exist (non-WAL
    /// mode, in-memory DB, or nothing written since the last checkpoint+reset).
    /// Drives the [`Store::checkpoint_wal_if_over`] valve (#1231).
    pub fn wal_size_bytes(&self) -> crate::connection::Result<u64> {
        Self::wal_size_bytes_for_path(self.path())
    }

    /// WAL-valve fold (#1231): when the `-wal` sidecar has grown past
    /// `threshold_bytes`, fold it back into the main DB with one
    /// `wal_checkpoint(TRUNCATE)` and report `true`; otherwise a cheap no-op
    /// returning `false`. Called between bulk-write batches while
    /// `wal_autocheckpoint=0` is in effect, so unbounded WAL growth (which fills
    /// the disk and makes every later read page through a multi-GB WAL) is capped
    /// without paying the default per-1000-page checkpoint churn. TRUNCATE is
    /// content-preserving — it only relocates already-committed frames — so index
    /// output stays byte-identical. Safe here because the bulk index holds the
    /// sole connection (no concurrent reader pins the WAL).
    ///
    /// Must be called with no active transaction.
    pub fn checkpoint_wal_if_over(&self, threshold_bytes: u64) -> crate::connection::Result<bool> {
        if self.wal_size_bytes()? <= threshold_bytes {
            return Ok(false);
        }
        self.conn
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")
            .map_err(|source| crate::connection::StoreError::CheckpointWal {
                path: self.path().to_path_buf(),
                source,
            })?;
        Ok(true)
    }

    /// Undo [`Store::set_bulk_index_pragmas`]: checkpoint the WAL back into the main
    /// file (truncating the `-wal` sidecar) and restore `synchronous=NORMAL` so any
    /// later reopen of this DB sees the shared default durability. The checkpoint
    /// leaves the on-disk file in the same compact, no-stray-`-wal` shape a NORMAL
    /// run produces.
    ///
    /// Must be called with no active transaction.
    pub fn restore_default_pragmas(&self) -> rusqlite::Result<()> {
        self.conn
            .pragma_update(None, "wal_checkpoint", "TRUNCATE")?;
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(())
    }

    /// Ports `getMetadata` from `upstream db/queries.ts:1798-1804`.
    pub fn get_project_metadata(&self, key: &str) -> rusqlite::Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT value FROM project_metadata WHERE key = ?",
                [key],
                |row| row.get(0),
            )
            .optional()
    }

    /// The byte length of `key`'s `project_metadata` value, `None` without
    /// the row (W9-00 row 27). SQLite's `octet_length` takes it from the
    /// row's header and never reads a value's overflow pages.
    pub fn project_metadata_bytes(&self, key: &str) -> rusqlite::Result<Option<u64>> {
        let bytes: Option<Option<i64>> = self
            .conn
            .query_row(
                "SELECT octet_length(value) FROM project_metadata WHERE key = ?",
                [key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(bytes.flatten().and_then(|bytes| u64::try_from(bytes).ok()))
    }

    /// Ports `setMetadata` from `upstream db/queries.ts:1806-1813`.
    pub fn set_project_metadata(&self, key: &str, value: &str) -> rusqlite::Result<usize> {
        self.conn.execute(
            "INSERT INTO project_metadata (key, value, updated_at) VALUES (?, ?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now_millis()],
        )
    }

    /// Delete a `project_metadata` row. Missing key is a no-op (returns 0).
    /// Complements [`Self::set_project_metadata`] for flags whose ABSENCE is the
    /// healthy state (see [`Self::clear_resolution_incomplete`]).
    pub fn delete_project_metadata(&self, key: &str) -> rusqlite::Result<usize> {
        self.conn
            .execute("DELETE FROM project_metadata WHERE key = ?", [key])
    }

    /// Every `project_metadata` row whose key starts with `prefix`, by key:
    /// a range of the key's index ([`prefix_key_range`]), so the other rows
    /// stay unread.
    pub fn project_metadata_with_prefix(
        &self,
        prefix: &str,
    ) -> rusqlite::Result<Vec<(String, String)>> {
        let read = |row: &Row<'_>| -> rusqlite::Result<(String, String)> {
            Ok((row.get(0)?, row.get(1)?))
        };
        match prefix_key_range(prefix) {
            Some(past) => {
                let mut stmt = self.conn.prepare(
                    "SELECT key, value FROM project_metadata WHERE key >= ?1 AND key < ?2 \
                     ORDER BY key",
                )?;
                let rows = stmt.query_map(params![prefix, past], read)?;
                rows.collect()
            }
            None => {
                let mut stmt = self.conn.prepare(
                    "SELECT key, value FROM project_metadata WHERE substr(key, 1, ?2) = ?1 \
                     ORDER BY key",
                )?;
                let rows = stmt.query_map(params![prefix, prefix.chars().count() as i64], read)?;
                rows.collect()
            }
        }
    }

    /// Delete every `project_metadata` row whose key starts with `prefix`.
    pub fn delete_project_metadata_with_prefix(&self, prefix: &str) -> rusqlite::Result<usize> {
        match prefix_key_range(prefix) {
            Some(past) => self.conn.execute(
                "DELETE FROM project_metadata WHERE key >= ?1 AND key < ?2",
                params![prefix, past],
            ),
            None => self.conn.execute(
                "DELETE FROM project_metadata WHERE substr(key, 1, ?2) = ?1",
                params![prefix, prefix.chars().count() as i64],
            ),
        }
    }

    /// `project_metadata` key for the incomplete-resolution MARKER (#1187).
    ///
    /// A full-index resolution pass SETS this at its start and DELETES it only on
    /// successful completion. A crash / Ctrl-C / #1122 watchdog kill mid-resolve
    /// therefore leaves the marker present, which is the signal that some
    /// `unresolved_refs` were never processed into edges (the interrupted-index
    /// "too-small blast radius" of the #1187 field report). This is deliberately
    /// distinct from "rows at rest": Rust RETAINS unresolvable rows as live retry
    /// state (#1240), so a bare row count is NOT a sound orphan signal here — the
    /// marker is.
    pub const RESOLUTION_INCOMPLETE_KEY: &'static str = "resolution_incomplete";

    /// Set the incomplete-resolution marker (#1187). Called at the START of a
    /// full-index resolution pass; cleared by [`Self::clear_resolution_incomplete`]
    /// only when that pass completes.
    pub fn set_resolution_incomplete(&self) -> rusqlite::Result<usize> {
        self.set_project_metadata(Self::RESOLUTION_INCOMPLETE_KEY, "1")
    }

    /// Clear the incomplete-resolution marker (#1187). Absence of the row is the
    /// healthy state, so this DELETEs rather than writing a sentinel — keeping the
    /// healthy `project_metadata` set identical to a pre-#1187 index.
    pub fn clear_resolution_incomplete(&self) -> rusqlite::Result<usize> {
        self.delete_project_metadata(Self::RESOLUTION_INCOMPLETE_KEY)
    }

    /// Whether the incomplete-resolution marker is set (#1187). `true` means a
    /// resolution pass was interrupted mid-run and the index is partial until the
    /// next `sync` sweeps it.
    pub fn is_resolution_incomplete(&self) -> rusqlite::Result<bool> {
        Ok(self
            .get_project_metadata(Self::RESOLUTION_INCOMPLETE_KEY)?
            .is_some())
    }

    /// `getStats` node-kind aggregation
    /// (`upstream db/queries.ts:1758-1763`):
    /// `SELECT kind, COUNT(*) FROM nodes GROUP BY kind`. Returned in SQLite's
    /// GROUP BY order (ascending by `kind` string), which `codegraph_status`
    /// renders directly (`tools.ts:2917-2923`).
    pub fn node_counts_by_kind(&self) -> rusqlite::Result<Vec<(String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT kind, COUNT(*) as count FROM nodes GROUP BY kind")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        rows.collect()
    }

    /// `getStats` file-language aggregation
    /// (`upstream db/queries.ts:1773-1778`):
    /// `SELECT language, COUNT(*) FROM files GROUP BY language`.
    pub fn file_counts_by_language(&self) -> rusqlite::Result<Vec<(String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT language, COUNT(*) as count FROM files GROUP BY language")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        rows.collect()
    }

    /// For each language, in language order, how many files it has and how
    /// many yielded a symbol: a node other than the file's own (upstream
    /// `getParsedFileCounts`, #3096). A stored node count above one settles a
    /// row, so `nodes` is probed only for the rest, such as a file whose one
    /// symbol a framework pass added. Only `status` runs it.
    pub fn parsed_file_counts(&self) -> rusqlite::Result<Vec<ParsedFileCount>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT f.language, COUNT(*),
                SUM(CASE
                    WHEN f.node_count > 1 THEN 1
                    WHEN EXISTS (
                        SELECT 1 FROM nodes n WHERE n.file_path = f.path AND n.kind <> 'file'
                    ) THEN 1
                    ELSE 0
                END)
            FROM files f
            GROUP BY f.language
            ORDER BY f.language"#,
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ParsedFileCount {
                language: parse_language(row.get::<_, String>(0)?)?,
                files: row.get(1)?,
                parsed: row.get(2)?,
            })
        })?;
        rows.collect()
    }

    /// Ports `getDependentFilePaths` from
    /// `upstream db/queries.ts:1392-1402`: every file containing a
    /// symbol that has a cross-file edge (any kind except `contains`) INTO a
    /// symbol of `file_path`. Backs `getFileDependents`
    /// (`graph/queries.ts:134-143`) → the blast-radius / file-mode "used by"
    /// note. Returns DISTINCT source file paths in SQLite scan order.
    pub fn dependent_file_paths(&self, file_path: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT DISTINCT src.file_path AS fp
            FROM edges e
            JOIN nodes tgt ON tgt.id = e.target
            JOIN nodes src ON src.id = e.source
            WHERE tgt.file_path = ?1
              AND e.kind != 'contains'
              AND src.file_path != ?1"#,
        )?;
        let rows = stmt.query_map([file_path], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// [`Self::dependent_file_paths`] without the edges that cross a process
    /// boundary: those whose metadata carries a `tier`, which the tier pass
    /// writes on a client's HTTP call onto its route and on a socket event
    /// between a client and its server. A queue job's or an in-process
    /// event's edge carries none and is still followed. Ports
    /// `getDependentFilePaths(filePath, { skipTiers: true })` (upstream
    /// `db/queries.ts` @ `461a5d87`, #3402), which `affected` walks by
    /// default: a test on the other side of such an edge mocks that boundary.
    pub fn dependent_file_paths_within_process(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT DISTINCT src.file_path AS fp
            FROM edges e
            JOIN nodes tgt ON tgt.id = e.target
            JOIN nodes src ON src.id = e.source
            WHERE tgt.file_path = ?1
              AND e.kind != 'contains'
              AND src.file_path != ?1
              AND (e.metadata IS NULL OR json_extract(e.metadata, '$.tier') IS NULL)"#,
        )?;
        let rows = stmt.query_map([file_path], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Source-site groups of every cross-file non-`contains` edge INTO a node in
    /// `file_path`, captured before that target file's node cascade. A NULL edge
    /// coordinate is returned as a whole-file fallback instead of being invented.
    pub fn reference_sites_dependent_on_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut stmt = self.conn.prepare(&format!(
            r#"SELECT src.file_path, e.source, e.line, e.col
            FROM edges e
            JOIN nodes tgt ON tgt.id = e.target
            JOIN nodes src ON src.id = e.source
            WHERE tgt.file_path = ?1
              AND e.kind != 'contains'
              AND NOT ({SYNTHESIZED_E})
              AND src.file_path != ?1
            ORDER BY src.file_path, e.source, e.line, e.col"#,
        ))?;
        let rows = stmt.query_map([file_path], row_to_file_reference_site)?;
        let mut out = BTreeSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out.into_iter().collect())
    }

    /// The import bindings other files hold into `file_path` (W7-31's lane
    /// B): the reference sites of the `imports` edges from another file's
    /// file node to a node of `file_path`, each with the importer's
    /// language. A NULL coordinate gives the importer whole (`site: None`),
    /// as [`Self::reference_sites_dependent_on_file`] does for the same
    /// edge. Sorted and deduplicated.
    pub fn import_binding_sites_into_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<(FileReferenceSite, Language)>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            r#"SELECT src.file_path, e.source, e.line, e.col, src.language
            FROM edges e
            JOIN nodes tgt ON tgt.id = e.target
            JOIN nodes src ON src.id = e.source
            WHERE tgt.file_path = ?1
              AND e.kind = 'imports'
              AND src.kind = 'file'
              AND src.file_path != ?1
              AND NOT ({SYNTHESIZED_E})
            ORDER BY src.file_path, e.source, e.line, e.col"#,
        ))?;
        let rows = stmt.query_map([file_path], |row| {
            Ok((
                row_to_file_reference_site(row)?,
                parse_language(row.get::<_, String>(4)?)?,
            ))
        })?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (site, language) = row?;
            out.insert(site, language);
        }
        Ok(out.into_iter().collect())
    }

    /// The sites in `file_path` of its stored references written through
    /// one of `names` (`logger.info` through `logger`), from both reference
    /// tables, of every kind but `imports` (W7-31's lane B): what a binding
    /// of one of the names reads through it. Read by file, not by a scan of
    /// either table, in one pass over the file's references however many
    /// names: a reference is written through a name when the part of its
    /// name before one of its dots is that name. Sorted and deduplicated.
    pub fn stored_refs_through_names(
        &self,
        file_path: &str,
        names: &BTreeSet<String>,
    ) -> rusqlite::Result<Vec<ReferenceSite>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(test)]
        THROUGH_NAMES_READS.with(|reads| reads.set(reads.get() + 1));
        let mut stmt = self.conn.prepare_cached(
            "SELECT reference_name, from_node_id, line, col FROM resolved_refs \
             WHERE file_path = ?1 AND reference_kind != 'imports' \
             UNION ALL SELECT reference_name, from_node_id, line, col FROM unresolved_refs \
             WHERE file_path = ?1 AND reference_kind != 'imports'",
        )?;
        let mut out = BTreeSet::new();
        let mut rows = stmt.query([file_path])?;
        while let Some(row) = rows.next()? {
            let name = text_column(row, 0)?;
            if name
                .match_indices('.')
                .any(|(at, _)| names.contains(&name[..at]))
            {
                out.insert(ReferenceSite {
                    from_node_id: row.get(1)?,
                    line: row.get(2)?,
                    col: row.get(3)?,
                });
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The sites in `file_path` of its stored references, from both
    /// reference tables, whose line lies in one of `spans` (each its first
    /// and last line): the references whose sites read the types around
    /// them by line, which the Java head lane retries when one of those
    /// types' ancestor walks moved. Read by file, not by a scan of either
    /// table. Sorted and deduplicated.
    pub fn stored_ref_sites_in_lines(
        &self,
        file_path: &str,
        spans: &[(i64, i64)],
    ) -> rusqlite::Result<Vec<ReferenceSite>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT from_node_id, line, col FROM resolved_refs \
             WHERE file_path = ?1 AND line BETWEEN ?2 AND ?3 \
             UNION SELECT from_node_id, line, col FROM unresolved_refs \
             WHERE file_path = ?1 AND line BETWEEN ?2 AND ?3",
        )?;
        let mut out = BTreeSet::new();
        for &(first, last) in spans {
            let rows = stmt.query_map(params![file_path, first, last], |row| {
                Ok(ReferenceSite {
                    from_node_id: row.get(0)?,
                    line: row.get(1)?,
                    col: row.get(2)?,
                })
            })?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The reference sites of the edges into the nodes `ids` names, other
    /// than `contains` edges, each with its source's file (W7-09d); a NULL
    /// coordinate gives its file whole (`site: None`). Sorted and
    /// deduplicated.
    pub fn reference_sites_of_edges_to_targets(
        &self,
        ids: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = BTreeSet::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                r#"SELECT src.file_path, e.source, e.line, e.col
                FROM edges e
                JOIN nodes src ON src.id = e.source
                WHERE e.target IN ({placeholders})
                  AND e.kind != 'contains'
                  AND NOT ({SYNTHESIZED_E})
                ORDER BY src.file_path, e.source, e.line, e.col"#
            );
            let params = chunk.iter().map(|id| id as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// Bring the nodes no single file's extraction makes in line with what
    /// a framework's cross-file pass wants, in one transaction (W7-09d):
    /// re-open the reference sites `reopen` names, each sibling group's
    /// edges deleted and its stored references back in `unresolved_refs`
    /// (a whole file for a `None` site), then delete the nodes `remove`
    /// names, their edges and references going with them, and insert
    /// `insert` with `refs` pending. A crash leaves the store as it was or
    /// with every part applied.
    pub fn replace_cross_file_nodes(
        &mut self,
        remove: &[String],
        insert: &[Node],
        refs: &[UnresolvedRef],
        reopen: &[FileReferenceSite],
    ) -> rusqlite::Result<()> {
        validate_nodes(insert)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for affected in reopen {
            match &affected.site {
                Some(site) => {
                    let sites = BTreeSet::from([site.clone()]);
                    let stored = stored_refs_at_sites_in(&tx, &sites)?;
                    replace_site_resolution_in(&tx, std::slice::from_ref(site), &stored)?;
                }
                None => {
                    let stored = stored_refs_of_file_in(&tx, &affected.file_path)?;
                    replace_file_resolution_in(&tx, &affected.file_path, &stored)?;
                }
            }
        }
        {
            let mut delete = tx.prepare_cached("DELETE FROM nodes WHERE id = ?")?;
            for id in remove {
                delete.execute([id])?;
            }
        }
        upsert_nodes_in(&tx, insert)?;
        insert_unresolved_refs_in_connection(&tx, refs)?;
        tx.commit()
    }

    /// `(id, file_path, signature)` of every Python function and method, in
    /// id order. Sync reads the parameters a pytest fixture can feed.
    pub fn python_callable_signatures(&self) -> rusqlite::Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT id, file_path, COALESCE(signature, '')
            FROM nodes
            WHERE language = 'python' AND kind IN ('function', 'method')
            ORDER BY id"#,
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }

    /// The reference sites of everything `node_ids` reference: their
    /// non-`contains` edges and their unresolved rows, sorted and
    /// deduplicated.
    pub fn reference_sites_from_nodes(
        &self,
        node_ids: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut unique = node_ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = BTreeSet::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            for sql in [
                format!(
                    r#"SELECT src.file_path, e.source, e.line, e.col
                    FROM edges e
                    JOIN nodes src ON src.id = e.source
                    WHERE e.kind != 'contains' AND NOT ({SYNTHESIZED_E})
                      AND e.source IN ({placeholders})"#
                ),
                format!(
                    r#"SELECT file_path, from_node_id, line, col
                    FROM unresolved_refs
                    WHERE from_node_id IN ({placeholders})"#
                ),
            ] {
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
                for row in rows {
                    out.insert(row?);
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The sites of the stored `calls` references `node_ids` make, resolved
    /// or not, each with its file: those named in `names` when given, every
    /// one when `None`. Sorted and deduplicated. Only valid while the
    /// `resolved_refs_version` marker is ([`Self::stored_refs_of_file`]).
    pub fn stored_call_sites_from_nodes(
        &self,
        node_ids: &[String],
        names: Option<&[String]>,
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut unique = node_ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = BTreeSet::new();
        if unique.is_empty() || names.is_some_and(<[String]>::is_empty) {
            return Ok(Vec::new());
        }
        // The names go as one JSON array, so the sources fill the chunks.
        let names = names.map(|names| serde_json::Value::from(names.to_vec()).to_string());
        let filter = if names.is_some() {
            "AND reference_name IN (SELECT value FROM json_each(?1))"
        } else {
            ""
        };
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = (0..chunk.len())
                .map(|at| format!("?{}", at + 2))
                .collect::<Vec<_>>()
                .join(",");
            let mut params: Vec<&dyn ToSql> = Vec::with_capacity(chunk.len() + 1);
            let none = String::new();
            params.push(names.as_ref().unwrap_or(&none));
            params.extend(chunk.iter().map(|id| id as &dyn ToSql));
            for table in ["resolved_refs", "unresolved_refs"] {
                let sql = format!(
                    "SELECT file_path, from_node_id, line, col FROM {table} \
                     WHERE from_node_id IN ({placeholders}) AND reference_kind = 'calls' {filter}"
                );
                let mut stmt = self.conn.prepare(&sql)?;
                let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
                for row in rows {
                    out.insert(row?);
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The stored references of `kinds` that `node_ids` make, resolved or
    /// not, by id and without it ([`Self::stored_refs_of_file`]).
    pub fn stored_refs_from_nodes_of_kinds(
        &self,
        node_ids: &[String],
        kinds: &[EdgeKind],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        let mut unique = node_ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = Vec::new();
        let kinds = serde_json::Value::from(
            kinds
                .iter()
                .map(|kind| kind.as_str().to_string())
                .collect::<Vec<_>>(),
        )
        .to_string();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = (0..chunk.len())
                .map(|at| format!("?{}", at + 2))
                .collect::<Vec<_>>()
                .join(",");
            let mut params: Vec<&dyn ToSql> = Vec::with_capacity(chunk.len() + 1);
            params.push(&kinds);
            params.extend(chunk.iter().map(|id| id as &dyn ToSql));
            let sql = format!(
                "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs \
                 WHERE from_node_id IN ({placeholders}) \
                   AND reference_kind IN (SELECT value FROM json_each(?1)) \
                 UNION ALL SELECT {UNRESOLVED_REF_COLUMNS} FROM resolved_refs \
                 WHERE from_node_id IN ({placeholders}) \
                   AND reference_kind IN (SELECT value FROM json_each(?1))"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_unresolved_ref)?;
            for row in rows {
                out.push(row?);
            }
        }
        out.sort_by_key(|reference| reference.id);
        for reference in &mut out {
            reference.id = None;
        }
        Ok(out)
    }

    /// How many references `file_path`'s last extraction made, the stored
    /// ones resolved and not ([`Self::stored_refs_of_file`]).
    pub fn stored_ref_count_by_file_path(&self, file_path: &str) -> rusqlite::Result<i64> {
        self.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM unresolved_refs WHERE file_path = ?1) \
                  + (SELECT COUNT(*) FROM resolved_refs WHERE file_path = ?1)",
            [file_path],
            |row| row.get(0),
        )
    }

    /// The source sites of the function-value `references` edges
    /// (`{"fnRef": true}`) whose source lies in one of `file_paths`, sorted
    /// and deduplicated. Sync refreshes the ones that read through a Python
    /// module global whose writes changed.
    pub fn function_ref_sites_in_files(
        &self,
        file_paths: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut unique = file_paths.to_vec();
        unique.sort_unstable();
        unique.dedup();
        let mut out = BTreeSet::new();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                r#"SELECT src.file_path, e.source, e.line, e.col
                FROM edges e
                JOIN nodes src ON src.id = e.source
                WHERE e.kind = 'references'
                  AND json_extract(e.metadata, '$.fnRef') = 1
                  AND src.file_path IN ({placeholders})"#
            );
            let params = chunk.iter().map(|p| p as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out.into_iter().collect())
    }

    /// The names of the unresolved references a Spring config key can bind
    /// ([`CONFIG_KEY_REFERENCE`]), sorted and deduplicated: a sync that
    /// changed a config file retries them by their whole names (W7-19c).
    /// One scan of `unresolved_refs`; no index holds the gate.
    pub fn unresolved_config_key_names(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT reference_name FROM unresolved_refs \
             WHERE {CONFIG_KEY_REFERENCE} ORDER BY reference_name"
        ))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// The sites of the resolved references a Spring config key can bind
    /// ([`CONFIG_KEY_REFERENCE`]), sorted and deduplicated: a sync that
    /// changed a config file refreshes them (W7-19c). One scan of
    /// `resolved_refs`.
    pub fn resolved_config_key_sites(&self) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT DISTINCT file_path, from_node_id, line, col FROM resolved_refs \
             WHERE {CONFIG_KEY_REFERENCE} ORDER BY file_path, from_node_id, line, col"
        ))?;
        let rows = stmt.query_map([], row_to_file_reference_site)?;
        rows.collect()
    }

    /// The sites of every Lua and Luau `imports` reference, resolved (an
    /// `imports` edge out of a Lua node) or parked in `unresolved_refs`,
    /// sorted and deduplicated, an edge with no line or column as its whole
    /// file: a sync whose custom Lua module roots changed resolves them again
    /// (W9-02). One scan of the `imports` edges and one of the parked
    /// references; it runs only for such a sync.
    pub fn lua_import_sites(&self) -> rusqlite::Result<Vec<FileReferenceSite>> {
        let mut stmt = self.conn.prepare(
            "SELECT n.file_path, e.source, e.line, e.col FROM edges e \
             JOIN nodes n ON n.id = e.source \
             WHERE e.kind = 'imports' AND n.language IN ('lua', 'luau') \
             UNION SELECT file_path, from_node_id, line, col FROM unresolved_refs \
             WHERE reference_kind = 'imports' AND language IN ('lua', 'luau') \
             ORDER BY 1, 2, 3, 4",
        )?;
        let rows = stmt.query_map([], row_to_file_reference_site)?;
        rows.collect()
    }

    /// The files holding a Terraform reference through a module's boundary
    /// (`module.M:file`, `module.M:var.X`, `module.M:output.O`,
    /// `module.M:remote-output.O`), resolved or not, sorted: a sync that
    /// changed a Terraform file re-resolves them whole (W7-24c). One scan of
    /// each reference table, which no index holds by name.
    pub fn terraform_module_reference_files(&self) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT file_path FROM unresolved_refs \
             WHERE language = 'terraform' AND substr(reference_name, 1, 7) = 'module.' \
             AND instr(reference_name, ':') > 0 \
             UNION SELECT file_path FROM resolved_refs \
             WHERE language = 'terraform' AND substr(reference_name, 1, 7) = 'module.' \
             AND instr(reference_name, ':') > 0 \
             ORDER BY file_path",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Whether a Python call of this attribute might have a previous
    /// answer or a namesake to fall back to. Every import containing the
    /// name is a possible alias. Only a negative answer allows skipping a
    /// lookup, and only with a current resolved-reference marker.
    pub fn python_call_may_have_answer(&self, name: &str) -> rusqlite::Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM nodes WHERE name=?1) \
             OR EXISTS(SELECT 1 FROM nodes WHERE kind='import' AND language='python' \
                       AND (signature IS NULL OR instr(signature,?1)>0)) \
             OR EXISTS(SELECT 1 FROM resolved_refs WHERE reference_name=?1)",
            [name],
            |row| row.get(0),
        )
    }

    /// The sites of the resolved references named one of `names`, sorted and
    /// deduplicated: a sync refreshes the Play actions whose candidates
    /// moved (W7-19c). One scan of `resolved_refs`, which no index holds by
    /// name.
    pub fn resolved_reference_sites_named(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let names = serde_json::to_string(names)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT file_path, from_node_id, line, col FROM resolved_refs \
             WHERE reference_name IN (SELECT value FROM json_each(?1)) \
             ORDER BY file_path, from_node_id, line, col",
        )?;
        let rows = stmt.query_map([names], row_to_file_reference_site)?;
        rows.collect()
    }

    /// The references of one framework lane's family, the unresolved ones
    /// then the resolved ones, each sorted by site and deduplicated: a sync
    /// re-resolves the ones its changes moved, and an index without the
    /// lane's marker every one (W7-19d). The route families read a range of
    /// the tables' `from_node_id` indexes; the others scan `resolved_refs`,
    /// which no index holds by name.
    pub fn lane_references(&self, family: &LaneReferences) -> rusqlite::Result<Vec<LaneReference>> {
        let (predicate, params) = family.predicate();
        let mut out = Vec::new();
        for (table, resolved) in [("unresolved_refs", false), ("resolved_refs", true)] {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT DISTINCT file_path, from_node_id, line, col, reference_name, \
                 reference_kind FROM {table} WHERE {predicate} \
                 ORDER BY file_path, from_node_id, line, col, reference_name, reference_kind"
            ))?;
            let map = |row: &Row<'_>| {
                let raw_kind = row.get::<_, String>(5)?;
                let reference_kind = if raw_kind == "function_ref" {
                    EdgeKind::References
                } else {
                    parse_edge_kind(raw_kind)?
                };
                Ok(LaneReference {
                    site: row_to_file_reference_site(row)?,
                    reference_name: row.get(4)?,
                    reference_kind,
                    resolved,
                })
            };
            let rows = stmt.query_map(rusqlite::params_from_iter(params.iter()), map)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// The files holding a dynamic `import(…)` call, which the extractor
    /// records as a `calls` reference named `import` (W7-23): a module-level
    /// value a React route or tag renders lazily loads its module so. Such a
    /// reference stays unresolved unless a node is named `import`, so
    /// `resolved_refs`, which no index holds by name, is read only then.
    pub fn files_with_dynamic_imports(&self) -> rusqlite::Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT file_path FROM unresolved_refs \
             WHERE reference_name = 'import' AND reference_kind = 'calls'",
        )?;
        for file in stmt.query_map([], |row| row.get::<_, String>(0))? {
            out.insert(file?);
        }
        let named: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM nodes WHERE name = 'import')",
            [],
            |row| row.get(0),
        )?;
        if named {
            let mut stmt = self.conn.prepare_cached(
                "SELECT DISTINCT file_path FROM resolved_refs \
                 WHERE reference_name = 'import' AND reference_kind = 'calls'",
            )?;
            for file in stmt.query_map([], |row| row.get::<_, String>(0))? {
                out.insert(file?);
            }
        }
        Ok(out)
    }

    /// The `references` references of `files` named like a module-level
    /// constant or variable of their own file (`qualified_name = name`), or
    /// a route's `layout:` reference to one, the unresolved ones then the
    /// resolved ones, each by id: what React's Pattern 1 and its layout
    /// lookup read through a declared value (upstream `declaredComponent`,
    /// W7-23).
    pub fn same_file_value_references(
        &self,
        files: &[String],
    ) -> rusqlite::Result<Vec<UnresolvedRef>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let files = serde_json::to_string(files)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        let mut out = Vec::new();
        for table in ["unresolved_refs", "resolved_refs"] {
            let mut stmt = self.conn.prepare(&format!(
                "SELECT r.* FROM json_each(?1) AS f CROSS JOIN {table} AS r \
                 ON r.file_path = f.value \
                 WHERE r.reference_kind = 'references' \
                 AND EXISTS (SELECT 1 FROM nodes AS n WHERE n.file_path = r.file_path \
                 AND (n.name = r.reference_name OR 'layout:' || n.name = r.reference_name) \
                 AND n.kind IN ('constant', 'variable') AND n.qualified_name = n.name) \
                 ORDER BY r.id"
            ))?;
            for reference in stmt.query_map([&files], row_to_unresolved_ref)? {
                out.push(reference?);
            }
        }
        Ok(out)
    }

    /// The parked `calls` references whose name's tail is one of `tails`,
    /// sorted by site and deduplicated (upstream `getFailedCallsByTail`,
    /// #2425, W7-23b): the navigation calls (`navigate`, `history.push`) a
    /// sync looks through when a route they may name changed; the caller
    /// decides on each whole name. A name that is a tail itself is read
    /// through `idx_unresolved_name`, a name written through a receiver in
    /// one pass over the table. `files` narrows to those files' rows, read
    /// through `idx_unresolved_file_path`. No ceiling: a call left out is a
    /// sync that differs from a fresh index (OD-B42).
    pub fn unresolved_calls_by_tails(
        &self,
        tails: &[String],
        files: Option<&[String]>,
    ) -> rusqlite::Result<Vec<LaneReference>> {
        if tails.is_empty() || files.is_some_and(<[String]>::is_empty) {
            return Ok(Vec::new());
        }
        let wanted: HashSet<&str> = tails.iter().map(String::as_str).collect();
        let mut found: BTreeSet<(String, String, i64, i64, String)> = BTreeSet::new();
        let mut read = |sql: &str, json: Option<String>| -> rusqlite::Result<()> {
            let mut stmt = self.conn.prepare_cached(sql)?;
            let mut rows = match &json {
                Some(json) => stmt.query([json])?,
                None => stmt.query([])?,
            };
            while let Some(row) = rows.next()? {
                let name: String = row.get(4)?;
                if wanted.contains(reference_name_tail_of(&name, EdgeKind::Calls)) {
                    found.insert((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, name));
                }
            }
            Ok(())
        };
        match files {
            Some(files) => read(CALLS_IN_FILES_SQL, Some(to_json_array(files)?))?,
            None => {
                read(CALLS_NAMED_SQL, Some(to_json_array(tails)?))?;
                read(CALLS_THROUGH_RECEIVERS_SQL, None)?;
            }
        }
        Ok(found
            .into_iter()
            .map(
                |(file_path, from_node_id, line, col, reference_name)| LaneReference {
                    site: FileReferenceSite {
                        file_path,
                        site: Some(ReferenceSite {
                            from_node_id,
                            line,
                            col,
                        }),
                    },
                    reference_name,
                    reference_kind: EdgeKind::Calls,
                    resolved: false,
                },
            )
            .collect())
    }

    /// The `navigates` edges a router's resolver drew (no provenance: a
    /// synthesizer's are `heuristic`), each at its site with the name of
    /// every reference resolved there, sorted by site and deduplicated
    /// (upstream `getResolvedNavigations`, #2425, W7-23b): a sync sends such
    /// a call back when a route it may name changed. `files` narrows to the
    /// edges whose source is in one of them. A conditional's arms are edges
    /// of one site, which is read once.
    pub fn navigation_sites(
        &self,
        files: Option<&[String]>,
    ) -> rusqlite::Result<Vec<NavigationSite>> {
        let map = |row: &Row<'_>| {
            Ok(NavigationSite {
                site: row_to_file_reference_site(row)?,
                reference_name: row.get(4)?,
            })
        };
        match files {
            Some([]) => Ok(Vec::new()),
            Some(files) => {
                let mut stmt = self.conn.prepare_cached(NAVIGATION_SITES_IN_FILES_SQL)?;
                let rows = stmt.query_map([to_json_array(files)?], map)?;
                rows.collect()
            }
            None => {
                let mut stmt = self.conn.prepare_cached(NAVIGATION_SITES_SQL)?;
                let rows = stmt.query_map([], map)?;
                rows.collect()
            }
        }
    }

    /// Ports `getDependencyFilePaths` from
    /// `upstream db/queries.ts:1410-1420`: the OUTGOING twin of
    /// `dependent_file_paths` — every file containing a symbol that a symbol of
    /// `file_path` has a cross-file edge (any kind except `contains`) INTO.
    /// Backs `getFileDependencies` (`graph/queries.ts:118-124`) and the cycle
    /// detector's adjacency. Returns DISTINCT target file paths in SQLite scan
    /// order.
    pub fn dependency_file_paths(&self, file_path: &str) -> rusqlite::Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            r#"SELECT DISTINCT tgt.file_path AS fp
            FROM edges e
            JOIN nodes src ON src.id = e.source
            JOIN nodes tgt ON tgt.id = e.target
            WHERE src.file_path = ?1
              AND e.kind != 'contains'
              AND tgt.file_path != ?1"#,
        )?;
        let rows = stmt.query_map([file_path], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Ports `getFileImportPairs` (upstream #3099): every ordered pair of
    /// distinct files where the first imports the second, once each, sorted
    /// by importer, then imported file. The graph circular imports are read
    /// from (`codegraph_graph::file_cycles`).
    ///
    /// Only `imports` edges, which import resolution made from a statement in
    /// the file, and not the synthesis stage's. Every other cross-file edge
    /// says something ran or was mentioned there, and a loop of those is not
    /// a circular import: an interface's call fans out to a test's fake that
    /// implements it, two pages link to each other, and the files of one Go
    /// package call each other freely.
    pub fn file_import_pairs(&self) -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(&format!(
            r#"SELECT DISTINCT src.file_path, tgt.file_path
            FROM edges e
            JOIN nodes src ON src.id = e.source
            JOIN nodes tgt ON tgt.id = e.target
            WHERE e.kind = 'imports'
              AND src.file_path <> tgt.file_path
              AND NOT ({SYNTHESIZED_E})
            ORDER BY src.file_path, tgt.file_path"#
        ))?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect()
    }

    /// The Godot path-keyed reverse-dependency lane for `dependent_file_paths`:
    /// files carrying an `unresolved_refs` row whose normalized `reference_name`
    /// targets `file_path`, restricted to the Godot structural subkinds
    /// (`script_attach`/`scene_instance`/`ext_resource`/`group_member`/
    /// `signal_method`/`autoload`). Reuses the `resource_impact` (`audit --impact`)
    /// data source: a `.tscn`/`.tres`/`project.godot` owns no `file:` node so its
    /// refs never reach `edges`. A non-Godot ref has `reference_subkind = NULL` and
    /// is never returned, so other languages stay byte-unchanged; `gdscript_load_path`
    /// is excluded because those refs already resolve to real `edges`.
    /// Golden-neutral; returns DISTINCT referrers in scan order (caller sorts/dedups).
    pub fn dependent_file_paths_unresolved(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<String>> {
        let target = strip_res_scheme(&file_path.replace('\\', "/")).to_string();
        let allow: [&str; 6] = [
            ReferenceSubkind::ScriptAttach.as_str(),
            ReferenceSubkind::SceneInstance.as_str(),
            ReferenceSubkind::ExtResource.as_str(),
            ReferenceSubkind::GroupMember.as_str(),
            ReferenceSubkind::SignalMethod.as_str(),
            ReferenceSubkind::Autoload.as_str(),
        ];
        let placeholders = std::iter::repeat_n("?", allow.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT DISTINCT file_path, reference_name FROM unresolved_refs \
             WHERE reference_subkind IN ({placeholders})"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let params = allow.iter().map(|s| s as &dyn ToSql).collect::<Vec<_>>();
        let rows = stmt.query_map(params.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (from_file, reference_name) = row?;
            if strip_res_scheme(&reference_name.replace('\\', "/")) == target {
                out.push(from_file);
            }
        }
        Ok(out)
    }

    /// The Godot `run/main_scene` reverse-dependency lane. The main-scene ref is
    /// emitted UNTAGGED (`reference_subkind = NULL`), so
    /// [`Self::dependent_file_paths_unresolved`]'s 6-subkind allow-list — which
    /// guards other-language byte-stability — deliberately excludes it. This
    /// dedicated lane surfaces it without loosening that allow-list: it matches
    /// only `unresolved_refs` rows whose OWNING file is a `project.godot`
    /// (basename gate) AND whose `reference_subkind IS NULL` AND whose
    /// `res://`-stripped, `/`-normalized `reference_name` equals `file_path`. The
    /// `project.godot` origin gate means a non-Godot None-subkind ref is never
    /// returned, so other languages stay byte-unchanged. Golden-neutral; returns
    /// DISTINCT referrers in scan order (caller sorts/dedups).
    pub fn dependent_file_paths_main_scene(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<String>> {
        let target = strip_res_scheme(&file_path.replace('\\', "/")).to_string();
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT file_path, reference_name FROM unresolved_refs \
             WHERE reference_subkind IS NULL",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (from_file, reference_name) = row?;
            if !is_project_godot_path(&from_file) {
                continue;
            }
            if strip_res_scheme(&reference_name.replace('\\', "/")) == target {
                out.push(from_file);
            }
        }
        Ok(out)
    }

    /// Godot loader-side reverse-dependency lane. A GDScript
    /// `preload/load("res://X")` RESOLVES to an `import:` node whose `name` is the
    /// `res://` path and whose `file_path` is the LOADER script. When `X` is a
    /// scene/resource it owns no `file:` node, so the resolved `imports` edge
    /// terminates on that `import:` node and `dependent_file_paths` (which keys on
    /// a target `file:` node) never surfaces the loader. This matches `import:`
    /// nodes whose `res://`-stripped, `/`-normalized name equals `file_path` and
    /// returns their owning loader paths. Only names carrying the `res://` scheme
    /// match, so non-Godot import nodes are never returned and other languages stay
    /// byte-unchanged. Golden-neutral; returns referrers in scan order (caller
    /// sorts/dedups).
    pub fn dependent_file_paths_via_import_name(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<String>> {
        let target = file_path.replace('\\', "/");
        let mut out = Vec::new();
        for node in self.nodes_by_kind(NodeKind::Import)? {
            let Some(stripped) = node.name.strip_prefix("res://") else {
                continue;
            };
            if stripped.replace('\\', "/") == target {
                out.push(node.file_path);
            }
        }
        Ok(out)
    }

    /// Delete every resolution-produced edge whose SOURCE node lives in
    /// `file_path`. Extraction produces only `contains` edges and same-file
    /// value references (`references` with `{"valueRef": true}` and no
    /// coordinates); every other edge comes from reference resolution. Used
    /// only by incremental sync's correctness-first whole-file fallback;
    /// normal unchanged dependents use [`Self::delete_resolved_edges_at_sites`].
    /// Extraction edges are left intact because the file's nodes are not
    /// re-extracted.
    pub fn delete_resolved_edges_from_file(&self, file_path: &str) -> rusqlite::Result<usize> {
        self.conn.execute(
            &format!(
                r#"DELETE FROM edges
            WHERE id IN (
              SELECT e.id
              FROM edges e
              JOIN nodes src ON src.id = e.source
              WHERE src.file_path = ?1
                AND {RESOLUTION_EDGE}
            )"#
            ),
            [file_path],
        )
    }

    /// Delete every non-`contains` edge in the selected source-site groups while
    /// preserving extraction edges, other sites, and edges from other sources.
    /// The predicate deliberately excludes target, kind, and metadata because
    /// resolution can promote edge kinds and every sibling at a site is rebuilt.
    pub fn delete_resolved_edges_at_sites(
        &mut self,
        sites: &[ReferenceSite],
    ) -> rusqlite::Result<usize> {
        let unique = sites.iter().cloned().collect::<BTreeSet<_>>();
        if unique.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut removed = 0;
        {
            let mut stmt = tx.prepare_cached(&format!(
                r#"DELETE FROM edges
                WHERE source = ?1 AND line = ?2 AND col = ?3
                  AND kind != 'contains' AND NOT ({SYNTHESIZED})"#
            ))?;
            for site in unique {
                removed += stmt.execute(params![site.from_node_id, site.line, site.col])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Atomically replace every resolution-produced edge and unresolved row for
    /// one source file with the freshly extracted references (#1833 / #1849).
    ///
    /// Incremental sync previously committed the two DELETE operations before
    /// attempting the INSERT. A disk/trigger/constraint failure during that
    /// insertion permanently removed the last committed relationship. Keeping
    /// all three operations in one `BEGIN IMMEDIATE` transaction makes the old
    /// graph answer survive any failed requeue.
    pub fn replace_resolution_state_from_file(
        &mut self,
        file_path: &str,
        refs: &[UnresolvedRef],
    ) -> rusqlite::Result<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = replace_file_resolution_in(&tx, file_path, refs)?;
        tx.commit()?;
        Ok(removed)
    }

    /// Apply `replacements` in order in ONE `BEGIN IMMEDIATE` transaction:
    /// the statements of [`Self::replace_resolution_state_from_file`] and
    /// [`Self::replace_resolution_state_at_sites`], committed once for every
    /// dependent of a sync instead of once per file (W5-09a). A failure keeps
    /// every old answer, as each file's own transaction did for that file.
    pub fn replace_resolution_states(
        &mut self,
        replacements: &[ResolutionReplacement],
    ) -> rusqlite::Result<()> {
        if replacements.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for replacement in replacements {
            match replacement {
                ResolutionReplacement::File { file_path, refs } => {
                    replace_file_resolution_in(&tx, file_path, refs)?;
                }
                ResolutionReplacement::Sites { sites, refs } => {
                    replace_site_resolution_in(&tx, sites, refs)?;
                }
            }
        }
        tx.commit()
    }

    /// Atomically replace the resolution state of selected source-site sibling
    /// groups with freshly extracted references (#1833 / #1849).
    ///
    /// Target, edge kind, and reference name are intentionally absent from the
    /// predicates: resolution may promote an edge kind, and every sibling at one
    /// source coordinate must move together to preserve multiplicity.
    pub fn replace_resolution_state_at_sites(
        &mut self,
        sites: &[ReferenceSite],
        refs: &[UnresolvedRef],
    ) -> rusqlite::Result<usize> {
        if sites.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = replace_site_resolution_in(&tx, sites, refs)?;
        tx.commit()?;
        Ok(removed)
    }

    /// Distinct source files of every resolution-produced edge whose TARGET node
    /// is named one of `names`. When a synced file changes the set of nodes
    /// sharing a name, the exact-name resolution of refs that already resolved to
    /// that name (in any file, including the referencing file itself) can change
    /// confidence or pick a different target, but those edges survive untouched.
    /// This path-level graph query remains available to existing callers; selective
    /// sync uses [`Self::reference_sites_of_edges_to_named_targets`] so unrelated
    /// refs in the same file retain row identity. `contains` edges are excluded;
    /// results are in SQLite scan order per chunk.
    pub fn source_files_of_edges_to_named_targets(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<String>> {
        let mut out = Vec::new();
        if names.is_empty() {
            return Ok(out);
        }
        let mut unique = names.to_vec();
        unique.sort_unstable();
        unique.dedup();
        for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                r#"SELECT DISTINCT src.file_path AS fp
                FROM edges e
                JOIN nodes tgt ON tgt.id = e.target
                JOIN nodes src ON src.id = e.source
                WHERE tgt.name IN ({placeholders})
                  AND e.kind != 'contains'
                  AND NOT ({SYNTHESIZED_E})"#
            );
            let params = chunk.iter().map(|n| n as &dyn ToSql).collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), |row| row.get::<_, String>(0))?;
            for path in rows {
                out.push(path?);
            }
        }
        Ok(out)
    }

    /// The `calls` edges whose source is a node of `file_path` that have a
    /// site, with the name of the node each reaches (W4-DART-03b: a sync tells
    /// the chain links among a file's calls by the member each names). The
    /// `CROSS JOIN` keeps the file's nodes the outer loop: left to itself the
    /// planner walks every `calls` edge of the project through the kind index.
    pub fn call_sites_in_file(
        &self,
        file_path: &str,
    ) -> rusqlite::Result<Vec<(String, i64, i64, String)>> {
        let mut stmt = self.conn.prepare(&format!(
            r#"SELECT e.source, e.line, e.col, tgt.name
            FROM nodes src
            CROSS JOIN edges e ON e.source = src.id
            JOIN nodes tgt ON tgt.id = e.target
            WHERE src.file_path = ?1 AND e.kind = 'calls'
              AND e.line IS NOT NULL AND e.col IS NOT NULL
              AND NOT ({SYNTHESIZED_E})
            ORDER BY e.source, e.line, e.col, tgt.name"#,
        ))?;
        let rows = stmt.query_map([file_path], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect()
    }

    /// Precise source-site counterpart of
    /// [`Self::source_files_of_edges_to_named_targets`]. Returns surviving
    /// cross-file non-`contains` edges whose target name is selected. Multiple
    /// matching sibling edges collapse to one site group; NULL coordinates expose
    /// a whole-file fallback rather than silently skipping that source file.
    pub fn reference_sites_of_edges_to_named_targets(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        self.reference_sites_to_named_targets(names, "!=")
    }

    /// Same-file counterpart of
    /// [`Self::reference_sites_of_edges_to_named_targets`]: surviving
    /// non-`contains` edges whose source and target share a file and whose
    /// target name is selected. An exact-name resolution's confidence counts every
    /// node of that name in the project, so a competitor arriving in or leaving
    /// another file changes an edge inside a file nobody touched. Sync selects
    /// only names whose candidates changed, not names whose nodes merely moved: a
    /// candidate outside the referencing file is scored without its position, and
    /// the same-file target outranks it either way.
    pub fn reference_sites_of_same_file_edges_to_named_targets(
        &self,
        names: &[String],
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        self.reference_sites_to_named_targets(names, "=")
    }

    /// The body of both named-target site queries; `file_relation` is the SQL
    /// operator relating the edge's source and target files, `!=` or `=`.
    fn reference_sites_to_named_targets(
        &self,
        names: &[String],
        file_relation: &str,
    ) -> rusqlite::Result<Vec<FileReferenceSite>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique_names = names.to_vec();
        unique_names.sort_unstable();
        unique_names.dedup();
        let mut out = BTreeSet::new();
        for chunk in unique_names.chunks(SQLITE_PARAM_CHUNK_SIZE) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                r#"SELECT src.file_path, e.source, e.line, e.col
                FROM edges e
                JOIN nodes tgt ON tgt.id = e.target
                JOIN nodes src ON src.id = e.source
                WHERE tgt.name IN ({placeholders})
                  AND e.kind != 'contains'
                  AND NOT ({SYNTHESIZED_E})
                  AND src.file_path {file_relation} tgt.file_path
                ORDER BY src.file_path, e.source, e.line, e.col"#
            );
            let params = chunk
                .iter()
                .map(|name| name as &dyn ToSql)
                .collect::<Vec<_>>();
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params.as_slice(), row_to_file_reference_site)?;
            for row in rows {
                out.insert(row?);
            }
        }
        Ok(out.into_iter().collect())
    }
}

/// SQL predicate over edge alias `e`: an edge reference resolution produced.
/// Extraction produces `contains` edges and same-file value references (a
/// `references` edge with `{"valueRef": true}` and no coordinates), which a
/// re-resolution of an unchanged file must keep.
const RESOLUTION_EDGE: &str = concat!(
    "e.kind != 'contains' AND NOT (e.kind = 'references' AND e.line IS NULL AND CASE WHEN json_valid(e.metadata) THEN json_extract(e.metadata, '$.valueRef') END = 1) AND NOT (",
    synthesized_edge!("e."),
    ")"
);

/// [`synthesized_edge`] for an unaliased `edges` row.
const SYNTHESIZED: &str = synthesized_edge!("");
/// [`synthesized_edge`] for an `edges` row aliased `e`.
const SYNTHESIZED_E: &str = synthesized_edge!("e.");

/// The references a Spring config key can bind (upstream
/// `springResolver.resolve`'s two gates, W7-19c): `references` written in
/// Java or Kotlin whose names hold a `.` and no `::` (#1180), and the
/// `:prefix` ones of the languages Spring reads.
const CONFIG_KEY_REFERENCE: &str = "((reference_kind = 'references' \
    AND language IN ('java', 'kotlin') \
    AND instr(reference_name, '.') > 0 \
    AND instr(reference_name, '::') = 0) \
    OR (substr(reference_name, -7) = ':prefix' \
    AND language IN ('java', 'kotlin', 'yaml', 'properties')))";

/// `values` as the JSON array a `json_each(?)` reads.
fn to_json_array(values: &[String]) -> rusqlite::Result<String> {
    serde_json::to_string(values)
        .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))
}

fn row_to_file_reference_site(row: &Row<'_>) -> rusqlite::Result<FileReferenceSite> {
    let file_path = row.get(0)?;
    let from_node_id = row.get(1)?;
    let line = row.get::<_, Option<i64>>(2)?;
    let col = row.get::<_, Option<i64>>(3)?;
    let site = match (line, col) {
        (Some(line), Some(col)) => Some(ReferenceSite {
            from_node_id,
            line,
            col,
        }),
        _ => None,
    };
    Ok(FileReferenceSite { file_path, site })
}

fn query_nodes<P>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<Vec<Node>>
where
    P: rusqlite::Params,
{
    // A statement prepared once per connection, and each field's column
    // found once per statement rather than by name on every row (W5-08):
    // the same values [`row_to_node`] reads.
    let mut stmt = conn.prepare_cached(sql)?;
    let columns = NodeColumns::of(&stmt)?;
    let rows = stmt.query_map(params, |row| columns.node(row))?;
    rows.collect()
}

/// The column each [`Node`] field is read from in one statement's rows.
struct NodeColumns {
    id: usize,
    kind: usize,
    name: usize,
    qualified_name: usize,
    file_path: usize,
    language: usize,
    start_line: usize,
    end_line: usize,
    start_column: usize,
    end_column: usize,
    docstring: usize,
    signature: usize,
    visibility: usize,
    is_exported: usize,
    is_async: usize,
    is_static: usize,
    is_abstract: usize,
    decorators: usize,
    type_parameters: usize,
    return_type: usize,
    updated_at: usize,
}

impl NodeColumns {
    fn of(stmt: &rusqlite::Statement<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: stmt.column_index("id")?,
            kind: stmt.column_index("kind")?,
            name: stmt.column_index("name")?,
            qualified_name: stmt.column_index("qualified_name")?,
            file_path: stmt.column_index("file_path")?,
            language: stmt.column_index("language")?,
            start_line: stmt.column_index("start_line")?,
            end_line: stmt.column_index("end_line")?,
            start_column: stmt.column_index("start_column")?,
            end_column: stmt.column_index("end_column")?,
            docstring: stmt.column_index("docstring")?,
            signature: stmt.column_index("signature")?,
            visibility: stmt.column_index("visibility")?,
            is_exported: stmt.column_index("is_exported")?,
            is_async: stmt.column_index("is_async")?,
            is_static: stmt.column_index("is_static")?,
            is_abstract: stmt.column_index("is_abstract")?,
            decorators: stmt.column_index("decorators")?,
            type_parameters: stmt.column_index("type_parameters")?,
            return_type: stmt.column_index("return_type")?,
            updated_at: stmt.column_index("updated_at")?,
        })
    }

    /// [`row_to_node`] of `row`, by the columns found.
    fn node(&self, row: &Row<'_>) -> rusqlite::Result<Node> {
        Ok(Node {
            id: row.get(self.id)?,
            kind: parse_node_kind(row.get::<_, String>(self.kind)?)?,
            name: row.get(self.name)?,
            qualified_name: row.get(self.qualified_name)?,
            file_path: row.get(self.file_path)?,
            language: parse_language(row.get::<_, String>(self.language)?)?,
            start_line: row.get(self.start_line)?,
            end_line: row.get(self.end_line)?,
            start_column: row.get(self.start_column)?,
            end_column: row.get(self.end_column)?,
            docstring: row.get(self.docstring)?,
            signature: row.get(self.signature)?,
            visibility: row.get(self.visibility)?,
            is_exported: row.get::<_, i64>(self.is_exported)? == 1,
            is_async: row.get::<_, i64>(self.is_async)? == 1,
            is_static: row.get::<_, i64>(self.is_static)? == 1,
            is_abstract: row.get::<_, i64>(self.is_abstract)? == 1,
            decorators: parse_json_array(row.get(self.decorators)?)?,
            type_parameters: parse_json_array(row.get(self.type_parameters)?)?,
            return_type: row.get(self.return_type)?,
            updated_at: row.get(self.updated_at)?,
        })
    }
}

/// The edges `sql` reads, its statement prepared once per connection, as
/// [`query_nodes`] prepares its own (W7-25 cost, OD-B75: one explore reads
/// a node's edges hundreds of times with the same few statements). For a
/// statement whose text changes with its arguments, [`query_edges_once`].
fn query_edges<P>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<Vec<Edge>>
where
    P: rusqlite::Params,
{
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params, row_to_edge)?;
    rows.collect()
}

/// [`query_edges`] for a statement whose text changes with its arguments (a
/// list of placeholders as long as a chunk), prepared each time so that it
/// does not push the fixed statements out of the connection's cache.
fn query_edges_once<P>(conn: &Connection, sql: &str, params: P) -> rusqlite::Result<Vec<Edge>>
where
    P: rusqlite::Params,
{
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, row_to_edge)?;
    rows.collect()
}

pub(crate) fn row_to_node(row: &Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: row.get("id")?,
        kind: parse_node_kind(row.get::<_, String>("kind")?)?,
        name: row.get("name")?,
        qualified_name: row.get("qualified_name")?,
        file_path: row.get("file_path")?,
        language: parse_language(row.get::<_, String>("language")?)?,
        start_line: row.get("start_line")?,
        end_line: row.get("end_line")?,
        start_column: row.get("start_column")?,
        end_column: row.get("end_column")?,
        docstring: row.get("docstring")?,
        signature: row.get("signature")?,
        visibility: row.get("visibility")?,
        is_exported: row.get::<_, i64>("is_exported")? == 1,
        is_async: row.get::<_, i64>("is_async")? == 1,
        is_static: row.get::<_, i64>("is_static")? == 1,
        is_abstract: row.get::<_, i64>("is_abstract")? == 1,
        decorators: parse_json_array(row.get("decorators")?)?,
        type_parameters: parse_json_array(row.get("type_parameters")?)?,
        return_type: row.get("return_type")?,
        updated_at: row.get("updated_at")?,
    })
}

pub(crate) fn row_to_edge(row: &Row<'_>) -> rusqlite::Result<Edge> {
    Ok(Edge {
        id: row.get("id")?,
        source: row.get("source")?,
        target: row.get("target")?,
        kind: parse_edge_kind(row.get::<_, String>("kind")?)?,
        metadata: parse_json_value(row.get("metadata")?)?,
        line: row.get("line")?,
        col: row.get("col")?,
        provenance: row.get("provenance")?,
    })
}

pub(crate) fn row_to_file(row: &Row<'_>) -> rusqlite::Result<FileRecord> {
    Ok(FileRecord {
        path: row.get("path")?,
        content_hash: row.get("content_hash")?,
        language: parse_language(row.get::<_, String>("language")?)?,
        size: row.get("size")?,
        modified_at: millis_column(row, "modified_at")?,
        indexed_at: millis_column(row, "indexed_at")?,
        node_count: row.get("node_count")?,
        errors: parse_json_array(row.get("errors")?)?,
        generated: row.get::<_, i64>("generated")? != 0,
    })
}

/// Read a millisecond timestamp column tolerating either INTEGER or REAL
/// storage. The upstream writes `Date.now()` (a JS number) into `files.modified_at`,
/// which SQLite stores as REAL with sub-millisecond fraction
/// (`upstream db/queries.ts` upserts; see golden mini DB where
/// `typeof(modified_at) = real`). A plain `i64` get fails on those rows, so
/// floor a REAL to its integer millisecond value.
fn millis_column(row: &Row<'_>, name: &str) -> rusqlite::Result<i64> {
    use rusqlite::types::ValueRef;
    match row.get_ref(name)? {
        ValueRef::Integer(i) => Ok(i),
        ValueRef::Real(f) => Ok(f as i64),
        ValueRef::Null => Ok(0),
        other => Err(rusqlite::Error::InvalidColumnType(
            row.as_ref().column_index(name).unwrap_or(0),
            name.to_string(),
            other.data_type(),
        )),
    }
}

/// The key just past every key that starts with `prefix`: the prefix with its
/// last char one past. Keys compare as UTF-8 bytes (the column's `BINARY`
/// order), which is the order of their chars, so a key starts with `prefix`
/// exactly when it is at least `prefix` and less than this one. `None` for an
/// empty prefix, or one whose last char has no char past it.
fn prefix_key_range(prefix: &str) -> Option<String> {
    let last = prefix.chars().next_back()?;
    let past = char::from_u32(u32::from(last) + 1)?;
    Some(format!(
        "{}{past}",
        &prefix[..prefix.len() - last.len_utf8()]
    ))
}

/// The tail a parked reference waits under (upstream `referenceNameTail`,
/// #1240, #2392): the part a new symbol's plain name could match, after the
/// last `.` or `:` (`util.greet` -> `greet`, `mod::fn/2` -> `fn`, an Erlang
/// arity dropped). An import, or a reference written as a path, names a FILE,
/// so its tail is the path's last segment cut at its first dot
/// (`package:app/b.dart` -> `b`, `./foo` -> `foo`, `inc/db.php` -> `db`): the
/// stem [`import_path_keys`] takes from a file that could satisfy it.
pub fn reference_name_tail(reference_name: &str, reference_kind: EdgeKind) -> String {
    reference_name_tail_of(reference_name, reference_kind).to_string()
}

/// [`reference_name_tail`] as the part of the name it is.
fn reference_name_tail_of(reference_name: &str, reference_kind: EdgeKind) -> &str {
    // A reference written as a path, but not an Erlang `fun mod:f/2` value.
    let path_reference = reference_kind == EdgeKind::References
        && reference_name.contains('/')
        && strip_erlang_arity(reference_name) == reference_name;
    if reference_kind == EdgeKind::Imports || path_reference {
        let path = reference_name.trim_end_matches('/');
        if let Some(slash) = path.rfind('/') {
            let stem = file_name_stem(&path[slash + 1..]);
            // `..` and `.` name a folder only through the importing file.
            if !stem.chars().all(|c| c == '.') {
                return stem;
            }
        }
    }
    let base = strip_erlang_arity(reference_name);
    match base.rfind(['.', ':']) {
        Some(idx) => &base[idx + 1..],
        None => base,
    }
}

/// The scan [`Store::unresolved_refs_by_name_tail`] starts from: the id and
/// name of every parked reference whose name holds `?1`, read from the
/// covering `idx_unresolved_name` alone.
pub(crate) const UNRESOLVED_NAMES_HOLDING: &str =
    "SELECT id, reference_name FROM unresolved_refs WHERE instr(reference_name, ?1) > 0";

/// Whether `reference_name` can have `name` as its [`reference_name_tail`]
/// or be `name` itself, judged from the name alone: it is `name`, it is
/// written as a path (whose tail is a file stem, read with its kind), or
/// its part after the last `.` or `:`, an Erlang arity dropped, is `name`.
fn may_end_in(reference_name: &str, name: &str) -> bool {
    if reference_name == name || reference_name.contains('/') {
        return true;
    }
    let base = strip_erlang_arity(reference_name);
    base.rfind(['.', ':'])
        .is_some_and(|at| &base[at + 1..] == name)
}

/// `name` without a trailing `/<1-3 digits>` arity (`f/1` -> `f`).
fn strip_erlang_arity(name: &str) -> &str {
    match name.rsplit_once('/') {
        Some((base, arity))
            if !base.is_empty()
                && (1..=3).contains(&arity.len())
                && arity.chars().all(|c| c.is_ascii_digit()) =>
        {
            base
        }
        _ => name,
    }
}

/// A file or folder name up to its first dot past the first character:
/// `b.dart` -> `b`, `types.d.ts` -> `types`, `.eslintrc.js` -> `.eslintrc`.
fn file_name_stem(name: &str) -> &str {
    match name.get(1..).and_then(|rest| rest.find('.')) {
        Some(dot) => &name[..dot + 1],
        None => name,
    }
}

/// What an import of the file at `file_path` can be written as (upstream
/// `importPathKeys`, #2392): its name (`b.h`, a bare include) and stem (`b`,
/// the tail of `a/b.h`, `./b`, `pkg.b`), and the same two for its folder,
/// which an import names for its index file (`./ui` -> `ui/index.ts`, `pkg`
/// -> `pkg/__init__.py`) or as a Go package.
pub fn import_path_keys(file_path: &str) -> Vec<String> {
    let parts: Vec<&str> = file_path.split('/').collect();
    let mut keys: Vec<String> = Vec::new();
    for name in &parts[parts.len().saturating_sub(2)..] {
        for key in [*name, file_name_stem(name)] {
            if !key.is_empty() && !keys.iter().any(|existing| existing == key) {
                keys.push(key.to_string());
            }
        }
    }
    keys
}

/// The module path a route's reference to the module it lazily loads names
/// (upstream `MODULE_REFERENCE`, #2422): React Router's
/// `lazy-import:<path>`, Vue Router's and Angular's `import:<path>#<export>`
/// (the path may hold a `#` itself, as vben's `#/views/…` alias does), each
/// also behind `layout:`. Only a `references` or a `calls` reference names a
/// module so: Vue Router's route names the component it renders as a call.
pub fn route_module_path(reference_name: &str, reference_kind: EdgeKind) -> Option<&str> {
    if !matches!(reference_kind, EdgeKind::References | EdgeKind::Calls) {
        return None;
    }
    let name = reference_name
        .strip_prefix("layout:")
        .unwrap_or(reference_name);
    if let Some(path) = name.strip_prefix("lazy-import:") {
        return (!path.is_empty()).then_some(path);
    }
    let (path, export) = name.strip_prefix("import:")?.rsplit_once('#')?;
    (!path.is_empty() && !export.is_empty()).then_some(path)
}

/// The key a route's module path waits under (upstream `moduleTail`): the
/// path's last segment up to its first dot past the first character,
/// `./pages/Team` -> `Team`, `@/views/error/404.vue` -> `404`, the one
/// [`import_path_keys`] gives a file that could be the module; `None` when
/// that is only dots (`..`, `.`), which name a folder only through the
/// route file's location.
pub fn route_module_stem(module_path: &str) -> Option<&str> {
    let trimmed = module_path.trim_end_matches('/');
    let segment = trimmed
        .rfind('/')
        .map_or(trimmed, |slash| &trimmed[slash + 1..]);
    let stem = file_name_stem(segment);
    (!stem.chars().all(|c| c == '.')).then_some(stem)
}

/// The names stored Python imports bind other names to under `as` (`from
/// scene import SceneService as Svc` binds `SceneService` as `Svc`), by the
/// imported name, whatever module each import reads it from
/// ([`Store::python_import_alias_map`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PythonImportAliases {
    by_name: BTreeMap<String, BTreeSet<String>>,
}

impl PythonImportAliases {
    /// `names` and every name an import binds one of them to, and so on
    /// through imports of such a name.
    pub fn closure(&self, names: &BTreeSet<String>) -> BTreeSet<String> {
        let mut out = names.clone();
        let mut queue: Vec<String> = names.iter().cloned().collect();
        while let Some(name) = queue.pop() {
            for local in self.by_name.get(&name).into_iter().flatten() {
                if out.insert(local.clone()) {
                    queue.push(local.clone());
                }
            }
        }
        out
    }
}

/// The last name of the callee a stored value signature `= a.b.Cls(…)` calls
/// first, `Cls`, parentheses around the value skipped (`= (Cls())`); `None`
/// when the value does not start with a dotted name and `(`.
fn constructed_callee(signature: &str) -> Option<&str> {
    let value = signature
        .strip_prefix("= ")?
        .trim_start_matches(|c: char| c == '(' || c.is_whitespace());
    let end = value
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
        .unwrap_or(value.len());
    let (callee, rest) = value.split_at(end);
    if !rest.trim_start().starts_with('(') {
        return None;
    }
    let last = callee.rsplit('.').next()?;
    (!last.is_empty() && !last.starts_with(|c: char| c.is_ascii_digit())).then_some(last)
}

/// The `(imported, local)` names a Python `from … import` statement binds
/// under `as` (`from scene import (SceneService as Svc, Other)` binds
/// `SceneService` as `Svc`), comments and line breaks read through; none
/// for an `import` statement, which binds modules only.
fn python_from_import_aliases(statement: &str) -> Vec<(String, String)> {
    let code: String = statement
        .lines()
        .map(|line| line.split_once('#').map_or(line, |(code, _)| code))
        .collect::<Vec<_>>()
        .join(" ");
    let Some(rest) = code.trim_start().strip_prefix("from") else {
        return Vec::new();
    };
    let Some((_, names)) = rest.split_once(" import ") else {
        return Vec::new();
    };
    let is_name = |text: &str| {
        !text.is_empty()
            && !text.starts_with(|c: char| c.is_ascii_digit())
            && text.chars().all(|c| c.is_alphanumeric() || c == '_')
    };
    names
        .replace(['(', ')', '\\'], " ")
        .split(',')
        .filter_map(|piece| {
            let mut words = piece.split_whitespace();
            let (imported, keyword, local) = (words.next()?, words.next()?, words.next()?);
            (keyword == "as" && words.next().is_none() && is_name(imported) && is_name(local))
                .then(|| (imported.to_string(), local.to_string()))
        })
        .collect()
}

/// A text column of `row`, borrowed rather than copied.
/// Whether a parked row is a C# method-group value through a receiver
/// (`oN.Count`, upstream #3391): most are property and enum reads, which
/// link nothing, and a project holds many of a tail. They are counted
/// against the per-tail retry ceiling apart from every other row, so they
/// never push a call of the same tail, in C# or in another language, past
/// it; the C# lane retries them past it (`csharp_surfaces`).
fn is_csharp_member_value(raw_kind: &str, language: &str) -> bool {
    raw_kind == "function_ref" && language == Language::CSharp.as_str()
}

/// Whether a parked row is a JS/TS call that wakes by its tail however many
/// rows share it: one on an element of a field (`this.items[].save`) or on a
/// constructed object (`new Item().save`, `new ns.Item().save`). The
/// bare name such a call was recorded under before woke it with no ceiling
/// (the whole-name lookup), and the sync retries it as it did (B-TS3).
fn wakes_past_the_tail_ceiling(raw_kind: &str, name: &str, language: &str) -> bool {
    raw_kind == "calls"
        && [
            Language::TypeScript,
            Language::Tsx,
            Language::JavaScript,
            Language::Jsx,
        ]
        .iter()
        .any(|family| family.as_str() == language)
        && ((name.starts_with("this.") && name.contains("[]."))
            || (name.starts_with("new ") && name.contains("().")))
}

fn text_column<'row>(row: &'row Row<'_>, index: usize) -> rusqlite::Result<&'row str> {
    let value = row.get_ref(index)?;
    value
        .as_str()
        .map_err(|_| rusqlite::Error::InvalidColumnType(index, String::new(), value.data_type()))
}

/// The edge kind a stored `reference_kind` reads as, a function reference's
/// as `references` ([`row_to_unresolved_ref`]).
fn edge_kind_of(raw_kind: &str) -> rusqlite::Result<EdgeKind> {
    if raw_kind == "function_ref" {
        return Ok(EdgeKind::References);
    }
    edge_kind_named(raw_kind).ok_or_else(|| enum_error(raw_kind.to_string(), "edge kind"))
}

/// The columns `unresolved_refs` and `resolved_refs` share, in table order.
const UNRESOLVED_REF_COLUMNS: &str = "id, from_node_id, reference_name, reference_kind, line, col, \
     candidates, file_path, language, reference_subkind";
// Test builds only: the reads of a file's stored references that
// `Store::stored_refs_through_names` has made on this thread.
#[cfg(test)]
thread_local! {
    static THROUGH_NAMES_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Where [`UNRESOLVED_REF_COLUMNS`] puts `reference_name`.
const REF_NAME_COLUMN: usize = 2;
/// Where [`UNRESOLVED_REF_COLUMNS`] puts `line` and `col`.
const REF_LINE_COLUMN: usize = 4;
const REF_COL_COLUMN: usize = 5;

/// [`Store::unresolved_refs_of_language_in_file`]'s query: a file's rows of
/// a language, through `idx_unresolved_file_path`, in id order.
fn unresolved_refs_of_language_in_file_sql() -> String {
    format!(
        "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs \
         WHERE file_path = ?1 AND language = ?2 ORDER BY id"
    )
}

/// [`row_to_unresolved_ref`] of a row read with [`UNRESOLVED_REF_COLUMNS`],
/// by position.
fn row_to_unresolved_ref_columns(row: &Row<'_>) -> rusqlite::Result<UnresolvedRef> {
    let raw_kind = text_column(row, 3)?;
    let is_function_ref = raw_kind == "function_ref";
    let reference_kind = if is_function_ref {
        EdgeKind::References
    } else {
        parse_edge_kind(raw_kind.to_string())?
    };
    Ok(UnresolvedRef {
        id: row.get(0)?,
        from_node_id: row.get(1)?,
        reference_name: row.get(2)?,
        reference_kind,
        line: row.get(REF_LINE_COLUMN)?,
        col: row.get(REF_COL_COLUMN)?,
        candidates: parse_optional_json_array(row.get(6)?)?,
        file_path: row.get(7)?,
        language: parse_language(row.get::<_, String>(8)?)?,
        is_function_ref,
        reference_subkind: parse_reference_subkind(row.get(9)?)?,
    })
}

/// The `GLOB` pattern of a name whose part after its last `.` is `member`:
/// `*`, `?` and `[` are GLOB's own, and a bracket makes each literal.
fn member_glob(member: &str) -> String {
    let mut escaped = String::from("*.");
    for c in member.chars() {
        match c {
            '*' => escaped.push_str("[*]"),
            '?' => escaped.push_str("[?]"),
            '[' => escaped.push_str("[[]"),
            _ => escaped.push(c),
        }
    }
    escaped
}

pub(crate) fn row_to_unresolved_ref(row: &Row<'_>) -> rusqlite::Result<UnresolvedRef> {
    let raw_kind = row.get::<_, String>("reference_kind")?;
    let is_function_ref = raw_kind == "function_ref";
    let reference_kind = if is_function_ref {
        EdgeKind::References
    } else {
        parse_edge_kind(raw_kind)?
    };
    Ok(UnresolvedRef {
        id: row.get("id")?,
        from_node_id: row.get("from_node_id")?,
        reference_name: row.get("reference_name")?,
        reference_kind,
        line: row.get("line")?,
        col: row.get("col")?,
        candidates: parse_optional_json_array(row.get("candidates")?)?,
        file_path: row.get("file_path")?,
        language: parse_language(row.get::<_, String>("language")?)?,
        is_function_ref,
        reference_subkind: parse_reference_subkind(row.get("reference_subkind")?)?,
    })
}

fn bool_to_i64(value: bool) -> i64 {
    i64::from(value)
}

fn json_array_or_null(values: &[String]) -> rusqlite::Result<Option<String>> {
    if values.is_empty() {
        Ok(None)
    } else {
        serde_json::to_string(values)
            .map(Some)
            .map_err(json_to_sql_error)
    }
}

fn parse_json_array(raw: Option<String>) -> rusqlite::Result<Vec<String>> {
    parse_optional_json_array(raw).map(Option::unwrap_or_default)
}

fn parse_optional_json_array(raw: Option<String>) -> rusqlite::Result<Option<Vec<String>>> {
    raw.map(|text| serde_json::from_str(&text).map_err(json_to_sql_error))
        .transpose()
}

fn parse_json_value(raw: Option<String>) -> rusqlite::Result<Option<Value>> {
    raw.map(|text| serde_json::from_str(&text).map_err(json_to_sql_error))
        .transpose()
}

fn json_to_sql_error(error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

fn enum_error(value: String, ty: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidParameterName(format!("unknown {ty}: {value}"))
}

fn parse_node_kind(value: String) -> rusqlite::Result<NodeKind> {
    let kind = match value.as_str() {
        "file" => NodeKind::File,
        "module" => NodeKind::Module,
        "class" => NodeKind::Class,
        "struct" => NodeKind::Struct,
        "interface" => NodeKind::Interface,
        "trait" => NodeKind::Trait,
        "protocol" => NodeKind::Protocol,
        "function" => NodeKind::Function,
        "method" => NodeKind::Method,
        "property" => NodeKind::Property,
        "field" => NodeKind::Field,
        "variable" => NodeKind::Variable,
        "constant" => NodeKind::Constant,
        "enum" => NodeKind::Enum,
        "enum_member" => NodeKind::EnumMember,
        "type_alias" => NodeKind::TypeAlias,
        "namespace" => NodeKind::Namespace,
        "parameter" => NodeKind::Parameter,
        "import" => NodeKind::Import,
        "export" => NodeKind::Export,
        "route" => NodeKind::Route,
        "component" => NodeKind::Component,
        "union" => NodeKind::Union,
        _ => return Err(enum_error(value, "node kind")),
    };
    Ok(kind)
}

fn parse_edge_kind(value: String) -> rusqlite::Result<EdgeKind> {
    edge_kind_named(&value).ok_or_else(|| enum_error(value, "edge kind"))
}

/// The edge kind a stored name is, if any.
fn edge_kind_named(value: &str) -> Option<EdgeKind> {
    let kind = match value {
        "contains" => EdgeKind::Contains,
        "calls" => EdgeKind::Calls,
        "imports" => EdgeKind::Imports,
        "exports" => EdgeKind::Exports,
        "extends" => EdgeKind::Extends,
        "implements" => EdgeKind::Implements,
        "references" => EdgeKind::References,
        "type_of" => EdgeKind::TypeOf,
        "returns" => EdgeKind::Returns,
        "instantiates" => EdgeKind::Instantiates,
        "overrides" => EdgeKind::Overrides,
        "decorates" => EdgeKind::Decorates,
        "navigates" => EdgeKind::Navigates,
        _ => return None,
    };
    Some(kind)
}

fn parse_reference_subkind(value: Option<String>) -> rusqlite::Result<Option<ReferenceSubkind>> {
    let Some(text) = value else {
        return Ok(None);
    };
    let subkind = match text.as_str() {
        "script_attach" => ReferenceSubkind::ScriptAttach,
        "scene_instance" => ReferenceSubkind::SceneInstance,
        "ext_resource" => ReferenceSubkind::ExtResource,
        "group_member" => ReferenceSubkind::GroupMember,
        "signal_method" => ReferenceSubkind::SignalMethod,
        "gdscript_load_path" => ReferenceSubkind::GdscriptLoadPath,
        "autoload" => ReferenceSubkind::Autoload,
        _ => return Err(enum_error(text, "reference subkind")),
    };
    Ok(Some(subkind))
}

fn strip_res_scheme(s: &str) -> &str {
    s.strip_prefix("res://").unwrap_or(s)
}

fn is_project_godot_path(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .is_some_and(|base| base == "project.godot")
}

fn parse_language(value: String) -> rusqlite::Result<Language> {
    let language = match value.as_str() {
        "typescript" => Language::TypeScript,
        "javascript" => Language::JavaScript,
        "tsx" => Language::Tsx,
        "jsx" => Language::Jsx,
        "arkts" => Language::ArkTs,
        "python" => Language::Python,
        "go" => Language::Go,
        "rust" => Language::Rust,
        "java" => Language::Java,
        "c" => Language::C,
        "cpp" => Language::Cpp,
        "csharp" => Language::CSharp,
        "razor" => Language::Razor,
        "php" => Language::Php,
        "ruby" => Language::Ruby,
        "swift" => Language::Swift,
        "kotlin" => Language::Kotlin,
        "dart" => Language::Dart,
        "svelte" => Language::Svelte,
        "vue" => Language::Vue,
        "astro" => Language::Astro,
        "liquid" => Language::Liquid,
        "pascal" => Language::Pascal,
        "scala" => Language::Scala,
        "lua" => Language::Lua,
        "luau" => Language::Luau,
        "objc" => Language::ObjC,
        "r" => Language::R,
        "solidity" => Language::Solidity,
        "nix" => Language::Nix,
        "terraform" => Language::Terraform,
        "erlang" => Language::Erlang,
        "cfml" => Language::Cfml,
        "yaml" => Language::Yaml,
        "twig" => Language::Twig,
        "xml" => Language::Xml,
        "properties" => Language::Properties,
        "gdscript" => Language::Gdscript,
        "godot_scene" => Language::GodotScene,
        "godot_resource" => Language::GodotResource,
        "godot_project" => Language::GodotProject,
        "unknown" => Language::Unknown,
        _ => return Err(enum_error(value, "language")),
    };
    Ok(language)
}

/// The body of [`Store::stored_refs_at_sites`], in `conn`.
fn stored_refs_at_sites_in(
    conn: &Connection,
    sites: &BTreeSet<ReferenceSite>,
) -> rusqlite::Result<Vec<UnresolvedRef>> {
    let mut out = Vec::new();
    // An unresolved row is found by its source alone (no index holds its
    // coordinate), so each source's rows are read once for all of its sites;
    // a resolved one by the site index.
    let mut unresolved = conn.prepare_cached(&format!(
        "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs WHERE from_node_id = ?1"
    ))?;
    for (source, coordinates) in sites_by_source(sites) {
        let mut rows = unresolved.query([source])?;
        while let Some(row) = rows.next()? {
            if coordinates.contains(&ref_row_coordinate(row)?) {
                out.push(row_to_unresolved_ref_columns(row)?);
            }
        }
    }
    let mut resolved = conn.prepare_cached(&format!(
        "SELECT {UNRESOLVED_REF_COLUMNS} FROM resolved_refs \
         WHERE from_node_id = ?1 AND line = ?2 AND col = ?3"
    ))?;
    for site in sites {
        for reference in resolved.query_map(
            params![site.from_node_id, site.line, site.col],
            row_to_unresolved_ref_columns,
        )? {
            out.push(reference?);
        }
    }
    out.sort_by_key(|reference| reference.id);
    for reference in &mut out {
        reference.id = None;
    }
    Ok(out)
}

/// The body of [`Store::stored_refs_of_file`], in `conn`.
/// The statement of [`Store::stored_refs_of_file_holding`]: `?1` the file,
/// `?2` the text a name must hold.
fn stored_refs_holding_sql() -> String {
    format!(
        "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs \
         WHERE file_path = ?1 AND instr(reference_name, ?2) > 0 \
         UNION ALL SELECT {UNRESOLVED_REF_COLUMNS} FROM resolved_refs \
         WHERE file_path = ?1 AND instr(reference_name, ?2) > 0 \
         ORDER BY id"
    )
}

fn stored_refs_of_file_in(
    conn: &Connection,
    file_path: &str,
) -> rusqlite::Result<Vec<UnresolvedRef>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {UNRESOLVED_REF_COLUMNS} FROM unresolved_refs WHERE file_path = ?1 \
         UNION ALL SELECT {UNRESOLVED_REF_COLUMNS} FROM resolved_refs WHERE file_path = ?1 \
         ORDER BY id"
    ))?;
    let rows = stmt.query_map([file_path], row_to_unresolved_ref)?;
    rows.map(|row| {
        row.map(|mut reference| {
            reference.id = None;
            reference
        })
    })
    .collect()
}

/// The body of [`Store::upsert_nodes`], in `conn`: the nodes' own transaction
/// or a caller's.
fn upsert_nodes_in(conn: &Connection, nodes: &[Node]) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(
        r#"
                INSERT INTO nodes (
                  id, kind, name, qualified_name, file_path, language,
                  start_line, end_line, start_column, end_column,
                  docstring, signature, visibility,
                  is_exported, is_async, is_static, is_abstract,
                  decorators, type_parameters, return_type, updated_at
                ) VALUES (
                  @id, @kind, @name, @qualifiedName, @filePath, @language,
                  @startLine, @endLine, @startColumn, @endColumn,
                  @docstring, @signature, @visibility,
                  @isExported, @isAsync, @isStatic, @isAbstract,
                  @decorators, @typeParameters, @returnType, @updatedAt
                )
                ON CONFLICT(id) DO UPDATE SET
                  kind = excluded.kind,
                  name = excluded.name,
                  qualified_name = excluded.qualified_name,
                  file_path = excluded.file_path,
                  language = excluded.language,
                  start_line = excluded.start_line,
                  end_line = excluded.end_line,
                  start_column = excluded.start_column,
                  end_column = excluded.end_column,
                  docstring = excluded.docstring,
                  signature = excluded.signature,
                  visibility = excluded.visibility,
                  is_exported = excluded.is_exported,
                  is_async = excluded.is_async,
                  is_static = excluded.is_static,
                  is_abstract = excluded.is_abstract,
                  decorators = excluded.decorators,
                  type_parameters = excluded.type_parameters,
                  return_type = excluded.return_type,
                  updated_at = excluded.updated_at
                "#,
    )?;

    for node in nodes {
        let decorators = json_array_or_null(&node.decorators)?;
        let type_parameters = json_array_or_null(&node.type_parameters)?;
        stmt.execute(named_params! {
            "@id": node.id,
            "@kind": node.kind.as_str(),
            "@name": node.name,
            "@qualifiedName": node.qualified_name,
            "@filePath": node.file_path,
            "@language": node.language.as_str(),
            "@startLine": node.start_line,
            "@endLine": node.end_line,
            "@startColumn": node.start_column,
            "@endColumn": node.end_column,
            "@docstring": node.docstring,
            "@signature": node.signature,
            "@visibility": node.visibility,
            "@isExported": bool_to_i64(node.is_exported),
            "@isAsync": bool_to_i64(node.is_async),
            "@isStatic": bool_to_i64(node.is_static),
            "@isAbstract": bool_to_i64(node.is_abstract),
            "@decorators": decorators,
            "@typeParameters": type_parameters,
            "@returnType": node.return_type,
            "@updatedAt": node.updated_at,
        })?;
    }
    Ok(())
}

fn validate_nodes(nodes: &[Node]) -> rusqlite::Result<()> {
    for node in nodes {
        if node.id.is_empty()
            || node.name.is_empty()
            || node.file_path.is_empty()
            || node.qualified_name.is_empty()
        {
            return Err(rusqlite::Error::InvalidParameterName(format!(
                "node has missing required fields: {}",
                node.id
            )));
        }
    }
    Ok(())
}

/// The body of [`Store::insert_edges`] in `tx`: every edge of `edges` whose
/// endpoints both exist, `INSERT OR IGNORE`d; how many rows went in.
fn insert_edges_in(tx: &Connection, edges: &[Edge]) -> rusqlite::Result<usize> {
    insert_edge_refs_in(tx, &edges.iter().collect::<Vec<_>>())
}

/// Each of `rows` written to `project_metadata`, its key's old row replaced.
fn write_metadata_rows(tx: &Connection, rows: &[(String, String)]) -> rusqlite::Result<()> {
    let now = now_millis();
    for (key, value) in rows {
        tx.execute(
            "INSERT INTO project_metadata (key, value, updated_at) VALUES (?, ?, ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            params![key, value, now],
        )?;
    }
    Ok(())
}

/// [`insert_edges_in`] over borrowed edges.
fn insert_edge_refs_in(tx: &Connection, edges: &[&Edge]) -> rusqlite::Result<usize> {
    if edges.is_empty() {
        return Ok(0);
    }
    let endpoint_ids = edges
        .iter()
        .flat_map(|edge| [edge.source.as_str(), edge.target.as_str()])
        .collect::<Vec<_>>();
    let existing_node_ids = existing_node_ids(tx, &endpoint_ids)?;
    let mut rows = Vec::new();
    for &edge in edges {
        if !existing_node_ids.contains(&edge.source) || !existing_node_ids.contains(&edge.target) {
            continue;
        }
        let metadata = edge
            .metadata
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(json_to_sql_error)?;
        rows.push((edge, metadata, edge.kind.as_str()));
    }
    // Many rows a statement, in order: each statement journals the pages it
    // writes once, however many rows it writes there.
    insert_rows(
        tx,
        "INSERT OR IGNORE INTO edges (source, target, kind, metadata, line, col, provenance) VALUES ",
        7,
        &rows,
        |(edge, metadata, kind), params| {
            params.push(&edge.source);
            params.push(&edge.target);
            params.push(kind);
            params.push(metadata);
            params.push(&edge.line);
            params.push(&edge.col);
            params.push(&edge.provenance);
        },
    )
}

/// Insert `rows` through `insert` (`INSERT … VALUES `), `columns`
/// parameters a row, `bind` pushing one row's in column order; the rows
/// changed. The rows go in their order, as one statement each would write
/// them, in statements of [`ROWS_PER_INSERT`] rows while that many are
/// left, then of fewer: so few statements are cached for a table.
fn insert_rows<T>(
    conn: &Connection,
    insert: &str,
    columns: usize,
    rows: &[T],
    bind: impl for<'a> Fn(&'a T, &mut Vec<&'a dyn ToSql>),
) -> rusqlite::Result<usize> {
    let tuple = format!("({})", vec!["?"; columns].join(", "));
    let mut changed = 0;
    let mut rest = rows;
    while !rest.is_empty() {
        let count = ROWS_PER_INSERT
            .into_iter()
            .find(|&count| count <= rest.len())
            .unwrap_or(1);
        let (chunk, after) = rest.split_at(count);
        let mut params: Vec<&dyn ToSql> = Vec::with_capacity(count * columns);
        for row in chunk {
            bind(row, &mut params);
        }
        let sql = format!("{insert}{}", vec![tuple.as_str(); count].join(", "));
        changed += conn.prepare_cached(&sql)?.execute(params.as_slice())?;
        rest = after;
    }
    Ok(changed)
}

/// The rows one `INSERT` of [`insert_rows`] writes, the largest first: with
/// nine parameters a row, well under SQLite's parameter limit.
const ROWS_PER_INSERT: [usize; 3] = [48, 8, 1];

/// An edge's identity, as `idx_edges_identity` keys it: `(source, target,
/// kind, IFNULL(line, -1), IFNULL(col, -1))`.
#[derive(PartialEq, Eq, Hash)]
struct EdgeIdentity<'e> {
    source: &'e str,
    target: &'e str,
    kind: &'e str,
    line: i64,
    col: i64,
}

impl<'e> EdgeIdentity<'e> {
    fn of_edge(edge: &'e Edge) -> Self {
        EdgeIdentity {
            source: &edge.source,
            target: &edge.target,
            kind: edge.kind.as_str(),
            line: edge.line.unwrap_or(-1),
            col: edge.col.unwrap_or(-1),
        }
    }
}

/// A stored synthesized edge row, its metadata as the stored text.
struct StoredEdge {
    id: i64,
    source: String,
    target: String,
    kind: String,
    metadata: Option<String>,
    line: Option<i64>,
    col: Option<i64>,
    provenance: Option<String>,
}

impl StoredEdge {
    fn identity(&self) -> EdgeIdentity<'_> {
        EdgeIdentity {
            source: &self.source,
            target: &self.target,
            kind: &self.kind,
            line: self.line.unwrap_or(-1),
            col: self.col.unwrap_or(-1),
        }
    }

    /// Whether inserting `edge`, its metadata serialized as `metadata`,
    /// would write this row's every column but the id.
    fn writes(&self, edge: &Edge, metadata: Option<&str>) -> bool {
        self.source == edge.source
            && self.target == edge.target
            && self.kind == edge.kind.as_str()
            && self.line == edge.line
            && self.col == edge.col
            && self.provenance == edge.provenance
            && self.metadata.as_deref() == metadata
    }
}

/// [`Store::edges_among`]'s query for `kinds` edge kinds: the id list is
/// `?1`, the kinds `?2…`.
fn edges_among_sql(kinds: usize) -> String {
    let kind_slots = (0..kinds)
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "SELECT e.* FROM json_each(?1) AS s \
         CROSS JOIN edges AS e ON e.source = s.value \
         WHERE e.kind IN ({kind_slots}) \
           AND +e.target IN (SELECT value FROM json_each(?1)) \
         ORDER BY e.source, e.target, e.kind, e.line, e.col"
    )
}

/// The query of [`Store::reference_sites_of_edges_to_folded_targets`] for
/// `names` names and `languages` languages, its parameters in that order.
/// `CROSS JOIN` keeps the targets the outer loop, found through the
/// lower-name index: left to itself, with no row statistics for these
/// tables, the planner takes the language filter for the selective one from
/// four names on and walks every node of those languages and its edges
/// (W7-19d cost revision). From the targets it costs what the exact-name
/// query a sync runs for the same names costs.
fn folded_target_sites_sql(names: usize, languages: usize) -> String {
    let name_slots = std::iter::repeat_n("lower(?)", names)
        .collect::<Vec<_>>()
        .join(",");
    let language_slots = std::iter::repeat_n("?", languages)
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"SELECT src.file_path, e.source, e.line, e.col
        FROM nodes tgt
        CROSS JOIN edges e ON e.target = tgt.id
        CROSS JOIN nodes src ON src.id = e.source
        WHERE lower(tgt.name) IN ({name_slots})
          AND src.language IN ({language_slots})
          AND e.kind != 'contains'
          AND NOT ({SYNTHESIZED_E})
        ORDER BY src.file_path, e.source, e.line, e.col"#
    )
}

fn existing_node_ids(
    conn: &Connection,
    ids: &[&str],
) -> rusqlite::Result<std::collections::HashSet<String>> {
    let mut out = std::collections::HashSet::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let mut unique = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    for chunk in unique.chunks(SQLITE_PARAM_CHUNK_SIZE) {
        let placeholders = std::iter::repeat_n("?", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!("SELECT id FROM nodes WHERE id IN ({placeholders})");
        let params = chunk.iter().map(|id| id as &dyn ToSql).collect::<Vec<_>>();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params.as_slice(), |row| row.get::<_, String>(0))?;
        for id in rows {
            out.insert(id?);
        }
    }
    Ok(out)
}

/// One dependent's resolution state to replace in
/// [`Store::replace_resolution_states`].
#[derive(Debug, Clone)]
pub enum ResolutionReplacement {
    /// Every resolution edge and stored reference of the file, by these
    /// references ([`Store::replace_resolution_state_from_file`]).
    File {
        file_path: String,
        refs: Vec<UnresolvedRef>,
    },
    /// The site groups, by these references
    /// ([`Store::replace_resolution_state_at_sites`]).
    Sites {
        sites: Vec<ReferenceSite>,
        refs: Vec<UnresolvedRef>,
    },
}

/// The body of [`Store::replace_resolution_state_from_file`], in `tx`.
fn replace_file_resolution_in(
    tx: &Connection,
    file_path: &str,
    refs: &[UnresolvedRef],
) -> rusqlite::Result<usize> {
    let removed = tx.execute(
        &format!(
            r#"DELETE FROM edges
            WHERE id IN (
              SELECT e.id
              FROM edges e
              JOIN nodes src ON src.id = e.source
              WHERE src.file_path = ?1
                AND {RESOLUTION_EDGE}
            )"#
        ),
        [file_path],
    )?;
    tx.execute(
        "DELETE FROM unresolved_refs WHERE file_path = ?1",
        [file_path],
    )?;
    tx.execute(
        "DELETE FROM resolved_refs WHERE file_path = ?1",
        [file_path],
    )?;
    insert_unresolved_refs_in_connection(tx, refs)?;
    Ok(removed)
}

/// The body of [`Store::replace_resolution_state_at_sites`], in `tx`.
fn replace_site_resolution_in(
    tx: &Connection,
    sites: &[ReferenceSite],
    refs: &[UnresolvedRef],
) -> rusqlite::Result<usize> {
    let unique = sites.iter().cloned().collect::<BTreeSet<_>>();
    if unique.is_empty() {
        return Ok(0);
    }
    let mut removed = 0;
    {
        // The edges and unresolved rows at a site are found by their source
        // alone (no index holds the coordinate): each source's are read once
        // for all of its sites and the ones there deleted by id, as deleting
        // by source and coordinate would delete them.
        let mut edges_of = tx.prepare_cached(&format!(
            r#"SELECT id, line, col FROM edges
                WHERE source = ?1 AND kind != 'contains' AND NOT ({SYNTHESIZED})"#
        ))?;
        let mut delete_edge = tx.prepare_cached("DELETE FROM edges WHERE id = ?1")?;
        let mut refs_of =
            tx.prepare_cached("SELECT id, line, col FROM unresolved_refs WHERE from_node_id = ?1")?;
        let mut delete_ref = tx.prepare_cached("DELETE FROM unresolved_refs WHERE id = ?1")?;
        let mut delete_resolved = tx.prepare_cached(
            r#"DELETE FROM resolved_refs
                WHERE from_node_id = ?1 AND line = ?2 AND col = ?3"#,
        )?;
        for (source, coordinates) in sites_by_source(&unique) {
            for id in ids_at_coordinates(&mut edges_of, source, &coordinates)? {
                removed += delete_edge.execute([id])?;
            }
            for id in ids_at_coordinates(&mut refs_of, source, &coordinates)? {
                delete_ref.execute([id])?;
            }
        }
        for site in &unique {
            delete_resolved.execute(params![site.from_node_id.as_str(), site.line, site.col])?;
        }
    }
    insert_unresolved_refs_in_connection(tx, refs)?;
    Ok(removed)
}

/// `sites` grouped by source, each with the set of its coordinates, in
/// source order.
fn sites_by_source(sites: &BTreeSet<ReferenceSite>) -> BTreeMap<&str, HashSet<(i64, i64)>> {
    let mut out: BTreeMap<&str, HashSet<(i64, i64)>> = BTreeMap::new();
    for site in sites {
        out.entry(site.from_node_id.as_str())
            .or_default()
            .insert((site.line, site.col));
    }
    out
}

/// The ids `rows` (`SELECT id, line, col … WHERE <source> = ?1`) reads for
/// `source` at one of `coordinates`; a row without a coordinate is at none.
fn ids_at_coordinates(
    rows: &mut rusqlite::CachedStatement<'_>,
    source: &str,
    coordinates: &HashSet<(i64, i64)>,
) -> rusqlite::Result<Vec<i64>> {
    let mut out = Vec::new();
    let mut found = rows.query([source])?;
    while let Some(row) = found.next()? {
        let (line, col) = (row.get::<_, Option<i64>>(1)?, row.get::<_, Option<i64>>(2)?);
        if let (Some(line), Some(col)) = (line, col)
            && coordinates.contains(&(line, col))
        {
            out.push(row.get(0)?);
        }
    }
    Ok(out)
}

/// The `(line, col)` of a row read with [`UNRESOLVED_REF_COLUMNS`].
fn ref_row_coordinate(row: &Row<'_>) -> rusqlite::Result<(i64, i64)> {
    Ok((row.get(REF_LINE_COLUMN)?, row.get(REF_COL_COLUMN)?))
}

/// Insert unresolved references through `conn`, which may be either the Store's
/// connection or a caller-owned transaction. Keeping the statement body here is
/// what lets incremental sync compose edge deletion, stale-ref deletion, and
/// fresh-ref insertion into one crash-safe transaction.
fn insert_unresolved_refs_in_connection(
    conn: &Connection,
    refs: &[UnresolvedRef],
) -> rusqlite::Result<()> {
    if refs.is_empty() {
        return Ok(());
    }
    let from_ids = refs
        .iter()
        .map(|unresolved| unresolved.from_node_id.as_str())
        .collect::<Vec<_>>();
    let existing_node_ids = existing_node_ids(conn, &from_ids)?;
    let mut rows = Vec::new();
    for unresolved in refs {
        if !existing_node_ids.contains(&unresolved.from_node_id) {
            continue;
        }
        let candidates = unresolved
            .candidates
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(json_to_sql_error)?;
        let reference_kind = if unresolved.is_function_ref {
            "function_ref"
        } else {
            unresolved.reference_kind.as_str()
        };
        rows.push((
            unresolved,
            candidates,
            reference_kind,
            unresolved.language.as_str(),
            unresolved.reference_subkind.map(|s| s.as_str()),
        ));
    }
    insert_rows(
        conn,
        "INSERT INTO unresolved_refs (from_node_id, reference_name, reference_kind, line, col, \
         candidates, file_path, language, reference_subkind) VALUES ",
        9,
        &rows,
        |(unresolved, candidates, kind, language, subkind), params| {
            params.push(&unresolved.from_node_id);
            params.push(&unresolved.reference_name);
            params.push(kind);
            params.push(&unresolved.line);
            params.push(&unresolved.col);
            params.push(candidates);
            params.push(&unresolved.file_path);
            params.push(language);
            params.push(subkind);
        },
    )?;
    Ok(())
}

/// The terms a full-text search for `query` is made of, in order and repeats
/// included: its words, split at whitespace and at the FTS5 syntax characters
/// `' " * ( ) : ^` (so at `::` too), without the operator words `AND`, `OR`,
/// `NOT` and `NEAR`.
///
/// The syntax characters separate words as the index's tokenizer separates
/// them in what it stores (it splits text at anything but letters and
/// digits): `leaf(entry)` is stored as `leaf` and `entry`, and dropping the
/// characters instead glued a pasted call into one word no symbol has
/// (`leafentry`, upstream #3069). `::` separates words the same way (#173).
pub fn fts_terms(query: &str) -> impl Iterator<Item = &str> {
    query
        .split(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '*' | '(' | ')' | ':' | '^'))
        .filter(|term| !term.is_empty())
        .filter(|term| {
            !matches!(
                term.to_ascii_uppercase().as_str(),
                "AND" | "OR" | "NOT" | "NEAR"
            )
        })
}

/// `query` as an FTS5 MATCH expression: one quoted prefix term per term of
/// [`fts_terms`], OR'd.
fn fts_query(query: &str) -> String {
    fts_terms(query)
        .map(|term| format!("\"{term}\"*"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn append_kind_language_filters(
    sql: &mut String,
    params: &mut Vec<Box<dyn ToSql>>,
    kind_column: &str,
    language_column: &str,
    kinds: &[NodeKind],
    languages: &[Language],
) {
    if !kinds.is_empty() {
        let placeholders = vec!["?"; kinds.len()].join(",");
        sql.push_str(&format!(" AND {kind_column} IN ({placeholders})"));
        for kind in kinds {
            params.push(Box::new(kind.as_str().to_string()));
        }
    }
    if !languages.is_empty() {
        let placeholders = vec!["?"; languages.len()].join(",");
        sql.push_str(&format!(" AND {language_column} IN ({placeholders})"));
        for language in languages {
            params.push(Box::new(language.as_str().to_string()));
        }
    }
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock must be after Unix epoch")
        .as_millis()
        .try_into()
        .expect("current epoch milliseconds must fit in i64")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActiveFullRebuild, RebuildKind, begin_full_rebuild};
    use codegraph_core::IndexPaths;
    use std::ops::{Deref, DerefMut};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// A fresh database path in the temporary folder. Dropping it removes the
    /// database and the sidecars SQLite may leave beside it, so a test that
    /// opens stores on the path itself keeps it alive past their last one.
    struct TempDbPath(PathBuf);

    impl Deref for TempDbPath {
        type Target = Path;

        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDbPath {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let file = crate::connection::database_sidecar_path(&self.0, suffix);
                match std::fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    // The test is already failing; a second panic would abort.
                    Err(_) if std::thread::panicking() => {}
                    Err(error) => panic!("remove {}: {error}", file.display()),
                }
            }
        }
    }

    fn temp_db_path(test_name: &str) -> TempDbPath {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "codegraph-store-{test_name}-{}-{}.db",
            std::process::id(),
            now_millis()
        ));
        TempDbPath(path)
    }

    /// A store on a [`TempDbPath`]. Fields drop in declaration order, so the
    /// store closes its connection before the path removes the files: Windows
    /// refuses to delete a file that is still open.
    struct TempStore {
        store: Store,
        _path: TempDbPath,
    }

    impl Deref for TempStore {
        type Target = Store;

        fn deref(&self) -> &Store {
            &self.store
        }
    }

    impl DerefMut for TempStore {
        fn deref_mut(&mut self) -> &mut Store {
            &mut self.store
        }
    }

    fn store(test_name: &str) -> TempStore {
        let path = temp_db_path(test_name);
        let store = Store::open(&path).expect("open temp store");
        TempStore { store, _path: path }
    }

    /// A value's byte length (W9-00 row 27): its UTF-8 bytes, for a value
    /// past a page, and `None` without the row. SQLite codes the column read
    /// for `octet_length` with `OPFLAG_BYTELENARG`, which takes the length
    /// from the row's header and leaves the overflow pages unread.
    #[test]
    fn project_metadata_bytes_reads_a_length_from_the_row_header() {
        let store = store("metadata-bytes");
        store
            .set_project_metadata("big", &"\u{e9}".repeat(5000))
            .unwrap();
        assert_eq!(store.project_metadata_bytes("big").unwrap(), Some(10_000));
        assert_eq!(store.project_metadata_bytes("missing").unwrap(), None);
        let flags: Vec<i64> = store
            .conn
            .prepare("EXPLAIN SELECT octet_length(value) FROM project_metadata WHERE key = ?")
            .unwrap()
            .query_map(["big"], |row| {
                Ok((row.get::<_, String>(1)?, row.get::<_, i64>(6)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .filter(|(opcode, _)| opcode == "Column")
            .map(|(_, p5)| p5)
            .collect();
        assert!(flags.iter().any(|p5| p5 & 0xc0 == 0xc0), "{flags:?}");
    }

    /// A prefix read and delete take exactly the keys that start with the
    /// prefix, at the edges of its range too: the key that is the prefix,
    /// one whose next char is past the prefix's last, a shorter one, one
    /// past it by a non-ASCII char, and a prefix that is not ASCII or ends
    /// in the last ASCII char.
    #[test]
    fn project_metadata_prefix_takes_the_keys_at_the_edges_of_its_range() {
        let keys = [
            "rust_module:",
            "rust_module:src/a.rs",
            "rust_module:\u{e9}.rs",
            "rust_module:\u{10ffff}",
            "rust_module;x",
            "rust_module",
            "rust_modulf:",
            "rust_modulE:x",
            "\u{e9}:a",
            "\u{e9}:",
            "\u{e9};",
            "\u{ea}",
            "a~",
            "a~b",
            "a\u{7f}",
            "b",
        ];
        let prefixes = [
            "rust_module:",
            "rust_module",
            "rust_mod",
            "\u{e9}:",
            "\u{e9}",
            "a~",
            "a",
            "",
            "zz",
        ];
        let read = store("metadata-prefix-edges");
        for key in keys {
            read.set_project_metadata(key, key).unwrap();
        }
        for (index, prefix) in prefixes.into_iter().enumerate() {
            let mut expected: Vec<(String, String)> = keys
                .iter()
                .filter(|key| key.starts_with(prefix))
                .map(|key| ((*key).to_string(), (*key).to_string()))
                .collect();
            expected.sort();
            assert_eq!(
                read.project_metadata_with_prefix(prefix).unwrap(),
                expected,
                "{prefix:?}"
            );
            let delete = store(&format!("metadata-prefix-delete-{index}"));
            for key in keys {
                delete.set_project_metadata(key, key).unwrap();
            }
            assert_eq!(
                delete.delete_project_metadata_with_prefix(prefix).unwrap(),
                expected.len(),
                "{prefix:?}"
            );
            for key in keys {
                assert_eq!(
                    delete.get_project_metadata(key).unwrap().is_some(),
                    !key.starts_with(prefix),
                    "{prefix:?} {key:?}"
                );
            }
        }
    }

    #[test]
    fn project_metadata_prefix_reads_and_deletes_only_its_rows() {
        let store = store("metadata-prefix");
        for (key, value) in [
            ("surface:src/b.ts", "2"),
            ("surface:src/a.ts", "1"),
            ("surfaces", "other"),
            ("indexed_with_version", "0.1.0"),
        ] {
            store.set_project_metadata(key, value).unwrap();
        }
        assert_eq!(
            store.project_metadata_with_prefix("surface:").unwrap(),
            [
                ("surface:src/a.ts".to_string(), "1".to_string()),
                ("surface:src/b.ts".to_string(), "2".to_string()),
            ]
        );
        assert_eq!(
            store
                .delete_project_metadata_with_prefix("surface:")
                .unwrap(),
            2
        );
        assert!(
            store
                .project_metadata_with_prefix("surface:")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store.get_project_metadata("surfaces").unwrap().as_deref(),
            Some("other")
        );
        assert_eq!(
            store
                .get_project_metadata("indexed_with_version")
                .unwrap()
                .as_deref(),
            Some("0.1.0")
        );
    }

    fn node(id: &str, name: &str, file_path: &str) -> Node {
        Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: name.to_string(),
            qualified_name: format!("{file_path}::{name}"),
            file_path: file_path.to_string(),
            language: Language::Rust,
            start_line: 1,
            end_line: 3,
            start_column: 0,
            end_column: 1,
            docstring: Some(format!("doc for {name}")),
            signature: Some(format!("fn {name}()")),
            visibility: Some("public".to_string()),
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: vec!["test_attr".to_string()],
            type_parameters: vec!["T".to_string()],
            return_type: Some("usize".to_string()),
            updated_at: 1,
        }
    }

    fn file(path: &str) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: "hash".to_string(),
            language: Language::Rust,
            size: 42,
            modified_at: 1,
            indexed_at: 2,
            node_count: 1,
            errors: vec!["warn".to_string()],
            generated: false,
        }
    }

    #[test]
    fn upsert_file_round_trips_the_generated_flag() {
        let store = store("generated-round-trip");

        let mut rec = file("payroll.go");
        rec.generated = true;
        store.upsert_file(&rec).unwrap();
        assert!(store.file_by_path("payroll.go").unwrap().unwrap().generated);

        // Re-upserting the SAME path with a false verdict must overwrite it. This
        // half is what catches a missing `ON CONFLICT ... DO UPDATE SET generated`:
        // without it the row keeps its stale `1` forever.
        rec.generated = false;
        store.upsert_file(&rec).unwrap();
        assert!(!store.file_by_path("payroll.go").unwrap().unwrap().generated);

        // And back again, so the update is not one-directional.
        rec.generated = true;
        store.upsert_file(&rec).unwrap();
        assert!(store.file_by_path("payroll.go").unwrap().unwrap().generated);
    }

    /// The Python variables a constructed-global lookup returns: those whose
    /// stored value starts with a call of a named class by its last name,
    /// parentheses around it skipped, or by a name a Python import binds
    /// the class to (`from scene import SceneService as Svc`), through a
    /// package that re-exports it under another name too; never another
    /// language's, another kind of node, a factory of another name, a value
    /// that calls nothing or another class's alias.
    #[test]
    fn python_constructed_globals_read_the_callee_of_a_stored_value() {
        let mut store = store("python-constructed-globals");
        let mut nodes = Vec::new();
        for (id, name, file, signature) in [
            ("variable:a", "_svc", "svc.py", "= SceneService()"),
            (
                "variable:b",
                "conn",
                "db.py",
                "= models.SceneService(url, pool=4)",
            ),
            ("variable:c", "wrapped", "svc.py", "= (SceneService())"),
            ("variable:d", "made", "svc.py", "= make_service()"),
            ("variable:e", "plain", "svc.py", "= SceneService"),
            ("variable:f", "other", "other.py", "= Other()"),
            ("variable:g", "spaced", "svc.py", "= SceneService (1)"),
            ("variable:j", "aliased", "alias.py", "= Svc()"),
            ("variable:k", "chained", "app.py", "= S(1)"),
            ("variable:l", "unrelated", "alias.py", "= O()"),
        ] {
            let mut row = node(id, name, file);
            row.kind = NodeKind::Variable;
            row.language = Language::Python;
            row.signature = Some(signature.to_string());
            nodes.push(row);
        }
        for (id, file, signature) in [
            (
                "import:a",
                "alias.py",
                "from scene import (\n    SceneService as Svc,  # the service\n    Other as O,\n)",
            ),
            (
                "import:b",
                "pkg/__init__.py",
                "from .scene import SceneService as Scene",
            ),
            ("import:c", "app.py", "from pkg import Scene as S"),
            ("import:d", "mod.py", "import scene as SceneService2"),
        ] {
            let mut row = node(id, "scene", file);
            row.kind = NodeKind::Import;
            row.language = Language::Python;
            row.signature = Some(signature.to_string());
            nodes.push(row);
        }
        let mut function = node("function:h", "factory", "svc.py");
        function.language = Language::Python;
        function.signature = Some("= SceneService()".to_string());
        nodes.push(function);
        let mut rust = node("variable:i", "rusty", "lib.rs");
        rust.kind = NodeKind::Variable;
        rust.signature = Some("= SceneService()".to_string());
        nodes.push(rust);
        store.upsert_nodes(&nodes).unwrap();
        let callees = BTreeSet::from(["SceneService".to_string()]);
        let found = store.python_constructed_globals(&callees).unwrap();
        let expected: BTreeMap<String, BTreeSet<String>> = BTreeMap::from([
            (
                "alias.py".to_string(),
                BTreeSet::from(["aliased".to_string()]),
            ),
            (
                "app.py".to_string(),
                BTreeSet::from(["chained".to_string()]),
            ),
            ("db.py".to_string(), BTreeSet::from(["conn".to_string()])),
            (
                "svc.py".to_string(),
                ["_svc", "spaced", "wrapped"]
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            ),
        ]);
        assert_eq!(found, expected);
        assert!(
            store
                .python_constructed_globals(&BTreeSet::new())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn generated_paths_among_returns_only_flagged_paths() {
        let store = store("generated-paths-among");

        let mut flagged = file("api.pb.go");
        flagged.generated = true;
        store.upsert_file(&flagged).unwrap();
        store.upsert_file(&file("handwritten.go")).unwrap();

        let asked = vec![
            "api.pb.go".to_string(),
            "handwritten.go".to_string(),
            // A path with NO row at all is simply absent, never an error.
            "never_indexed.go".to_string(),
        ];
        let got = store.generated_paths_among(&asked).unwrap();
        assert_eq!(got, HashSet::from(["api.pb.go".to_string()]));

        // An EMPTY slice returns an empty set. MEASURED: `chunks()` on an empty
        // slice yields ZERO chunks, so the loop body never runs and no `IN ()`
        // syntax error is reachable — the early return saves an allocation and a
        // sort, it is not what makes this correct. Asserted anyway: the contract
        // is "no rows", and a future rewrite that builds SQL before chunking
        // would break it.
        assert!(store.generated_paths_among(&[]).unwrap().is_empty());
    }

    #[test]
    fn generated_paths_among_crosses_the_parameter_chunk_boundary() {
        let store = store("generated-paths-chunked");

        // More paths than SQLITE_PARAM_CHUNK_SIZE, with flagged rows placed in the
        // FIRST and LAST chunk, so a loop that only ever runs once still fails.
        let total = SQLITE_PARAM_CHUNK_SIZE * 2 + 7;
        let mut asked = Vec::with_capacity(total);
        for i in 0..total {
            let path = format!("gen/f{i:04}.go");
            let mut rec = file(&path);
            rec.generated = i == 0 || i == total - 1;
            store.upsert_file(&rec).unwrap();
            asked.push(path);
        }

        let got = store.generated_paths_among(&asked).unwrap();
        assert_eq!(
            got,
            HashSet::from([
                "gen/f0000.go".to_string(),
                format!("gen/f{:04}.go", total - 1),
            ])
        );
    }

    #[test]
    fn files_under_a_folder_are_found_by_its_prefix_alone() {
        let store = store("files-under");
        assert!(!store.has_files_under("").unwrap(), "an empty index");
        for path in [
            "nested-sibling.ts",
            "nested0/x.ts",
            "nest/x.ts",
            "wt/src/a.ts",
        ] {
            store.upsert_file(&file(path)).unwrap();
        }
        // `nested-sibling.ts` and `nested0/` sort right around `nested/`.
        assert!(!store.has_files_under("nested").unwrap());
        assert!(!store.has_files_under("nested/").unwrap());
        store.upsert_file(&file("nested/lib/deep.ts")).unwrap();
        assert!(store.has_files_under("nested").unwrap());
        assert!(store.has_files_under("nested/lib").unwrap());
        assert!(!store.has_files_under("nested/li").unwrap());
        assert!(store.has_files_under("wt").unwrap());
        assert!(store.has_files_under("wt/src").unwrap());
        assert!(
            !store.has_files_under("Wt").unwrap(),
            "paths compare as stored"
        );
        assert!(store.has_files_under("").unwrap());
    }

    #[test]
    fn a_kinds_nodes_are_read_by_what_their_signature_holds() {
        let mut store = store("signature-holds");
        store.upsert_file(&file("src/thunks.ts")).unwrap();
        let mut thunk = node("constant:thunk", "fetchUser", "src/thunks.ts");
        thunk.kind = NodeKind::Constant;
        thunk.signature = Some("= createAsyncThunk('user/fetch', async () => {".to_string());
        let mut lower = node("constant:lower", "other", "src/thunks.ts");
        lower.kind = NodeKind::Constant;
        lower.signature = Some("= createasyncthunk()".to_string());
        let mut unsigned = node("constant:unsigned", "bare", "src/thunks.ts");
        unsigned.kind = NodeKind::Constant;
        unsigned.signature = None;
        let mut function = node("function:thunk", "makeThunk", "src/thunks.ts");
        function.signature = Some("(Thunk t)".to_string());
        store
            .upsert_nodes(&[thunk.clone(), lower, unsigned, function])
            .unwrap();
        // Of the constants, the one whose signature holds the text, case
        // and all; a function's signature is another kind's.
        assert_eq!(
            store
                .nodes_of_kind_whose_signature_holds(NodeKind::Constant, "Thunk")
                .unwrap(),
            vec![thunk]
        );
        assert!(
            store
                .nodes_of_kind_whose_signature_holds(NodeKind::Constant, "missing")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_files_layouts_and_callables_are_its_rows_of_those_kinds() {
        let mut store = store("layouts-and-callables");
        store.upsert_file(&file("src/ops.c")).unwrap();
        store.upsert_file(&file("src/other.c")).unwrap();
        let mut nodes = Vec::new();
        for (index, kind) in [
            NodeKind::Function,
            NodeKind::Struct,
            NodeKind::Variable,
            NodeKind::Union,
            NodeKind::Method,
            NodeKind::Field,
            NodeKind::Import,
        ]
        .into_iter()
        .enumerate()
        {
            let mut row = node(&format!("{}:{index}", kind.as_str()), "n", "src/ops.c");
            row.kind = kind;
            // Later kinds start earlier: the rows come back by line.
            row.start_line = 20 - index as i64;
            nodes.push(row);
        }
        nodes.push(node("function:other", "n", "src/other.c"));
        store.upsert_nodes(&nodes).unwrap();
        let read = store
            .layouts_and_callables_by_file_path("src/ops.c")
            .unwrap();
        let mut expected: Vec<Node> = store
            .nodes_by_file_path("src/ops.c")
            .unwrap()
            .into_iter()
            .filter(|row| {
                matches!(
                    row.kind,
                    NodeKind::Struct | NodeKind::Union | NodeKind::Function | NodeKind::Method
                )
            })
            .collect();
        expected.sort_by_key(|row| row.start_line);
        assert_eq!(read, expected);
        assert_eq!(read.len(), 4);
    }

    /// The classes, methods and properties of many files read at once
    /// (W7-18d's cost revision) are each file's rows of those kinds, past a
    /// chunk's worth of paths; a path asked twice is read once, a file not
    /// asked is not read, and no path reads nothing.
    #[test]
    fn many_files_classes_and_members_are_their_rows_of_those_kinds() {
        let mut store = store("classes-and-members");
        let paths: Vec<String> = (0..SQLITE_PARAM_CHUNK_SIZE + 3)
            .map(|at| format!("src/c{at:04}.ts"))
            .collect();
        let mut nodes = Vec::new();
        for path in paths.iter().chain(["src/unasked.ts".to_string()].iter()) {
            store.upsert_file(&file(path)).unwrap();
            for (index, kind) in [
                NodeKind::Class,
                NodeKind::Method,
                NodeKind::Property,
                NodeKind::Function,
                NodeKind::Field,
                NodeKind::Import,
            ]
            .into_iter()
            .enumerate()
            {
                let mut row = node(&format!("{}:{path}:{index}", kind.as_str()), "n", path);
                row.kind = kind;
                row.start_line = 20 - index as i64;
                nodes.push(row);
            }
        }
        store.upsert_nodes(&nodes).unwrap();
        let mut asked = paths.clone();
        asked.push(paths[7].clone());
        let mut read = store.classes_and_members_by_file_paths(&asked).unwrap();
        let mut expected: Vec<Node> = paths
            .iter()
            .flat_map(|path| store.nodes_by_file_path(path).unwrap())
            .filter(|row| {
                matches!(
                    row.kind,
                    NodeKind::Class | NodeKind::Method | NodeKind::Property
                )
            })
            .collect();
        read.sort_by(|a, b| a.id.cmp(&b.id));
        expected.sort_by(|a, b| a.id.cmp(&b.id));
        assert_eq!(read, expected);
        assert_eq!(read.len(), 3 * paths.len());
        assert!(
            store
                .classes_and_members_by_file_paths(&[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn round_trip_insert_then_read_by_id_name_and_file() {
        let mut store = store("round-trip");
        store.upsert_file(&file("src/lib.rs")).unwrap();
        let inserted = node("function:one", "calculateTotal", "src/lib.rs");

        store.upsert_nodes(std::slice::from_ref(&inserted)).unwrap();

        assert_eq!(
            store.node_by_id("function:one").unwrap(),
            Some(inserted.clone())
        );
        assert_eq!(
            store.nodes_by_name("calculateTotal").unwrap(),
            vec![inserted.clone()]
        );
        assert_eq!(
            store.nodes_by_file_path("src/lib.rs").unwrap(),
            vec![inserted]
        );
        assert_eq!(
            store.file_by_path("src/lib.rs").unwrap(),
            Some(file("src/lib.rs"))
        );
    }

    #[test]
    fn union_node_round_trips_kind_through_sqlite() {
        // `parse_node_kind` is a string match with a rejecting `_` arm, so a new
        // NodeKind that extraction can WRITE but this cannot READ fails only at
        // runtime, with `unknown node kind: union`. The extractor never round-trips
        // through SQLite, so no extraction test can catch that.
        let mut store = store("union-round-trip");
        store.upsert_file(&file("src/bits.rs")).unwrap();
        let mut inserted = node("union:bits", "Bits", "src/bits.rs");
        inserted.kind = NodeKind::Union;

        store.upsert_nodes(std::slice::from_ref(&inserted)).unwrap();

        let read_back = store.node_by_id("union:bits").unwrap();
        assert_eq!(read_back, Some(inserted.clone()));
        assert_eq!(read_back.unwrap().kind, NodeKind::Union);
    }

    #[test]
    fn gdscript_node_round_trips_language_through_sqlite() {
        let mut store = store("gdscript-round-trip");
        store.upsert_file(&file("scripts/player.gd")).unwrap();
        let mut inserted = node("function:gd", "ready", "scripts/player.gd");
        inserted.language = Language::Gdscript;

        store.upsert_nodes(std::slice::from_ref(&inserted)).unwrap();

        let read_back = store.node_by_id("function:gd").unwrap();
        assert_eq!(read_back, Some(inserted.clone()));
        assert_eq!(read_back.unwrap().language, Language::Gdscript);
    }

    #[test]
    fn batch_1000_nodes_commits_and_mid_batch_validation_error_rolls_back() {
        let mut batch_store = store("batch");
        let nodes = (0..1000)
            .map(|i| node(&format!("function:{i}"), &format!("f{i}"), "src/batch.rs"))
            .collect::<Vec<_>>();
        batch_store.upsert_nodes(&nodes).unwrap();
        assert_eq!(batch_store.counts().unwrap().node_count, 1000);

        let mut rollback_store = store("batch-rollback");
        let mut poisoned = nodes;
        poisoned[500].name.clear();
        assert!(rollback_store.upsert_nodes(&poisoned).is_err());
        assert_eq!(rollback_store.counts().unwrap().node_count, 0);
    }

    #[test]
    fn cascade_delete_node_removes_edges() {
        let mut store = store("cascade");
        let source = node("function:source", "source", "src/a.rs");
        let target = node("function:target", "target", "src/a.rs");
        store.upsert_nodes(&[source, target]).unwrap();
        store
            .insert_edges(&[Edge {
                id: None,
                source: "function:source".to_string(),
                target: "function:target".to_string(),
                kind: EdgeKind::Calls,
                metadata: Some(serde_json::json!({"kind":"direct"})),
                line: Some(2),
                col: Some(4),
                provenance: Some("tree-sitter".to_string()),
            }])
            .unwrap();
        assert_eq!(store.counts().unwrap().edge_count, 1);

        store.delete_node("function:target").unwrap();

        assert_eq!(store.counts().unwrap().edge_count, 0);
    }

    #[test]
    fn fts_terms_split_at_whitespace_and_the_syntax_characters() {
        assert_eq!(
            fts_terms("leaf(entry)  Engine::ServeHTTP \"q\" it's a*b^c AND or Near not x:y")
                .collect::<Vec<_>>(),
            [
                "leaf",
                "entry",
                "Engine",
                "ServeHTTP",
                "q",
                "it",
                "s",
                "a",
                "b",
                "c",
                "x",
                "y"
            ]
        );
        assert_eq!(fts_terms("a.b-c, d").collect::<Vec<_>>(), ["a.b-c,", "d"]);
        assert_eq!(fts_terms(" ()::'\" ").count(), 0);
        assert_eq!(
            fts_query("leaf(entry) OR x"),
            "\"leaf\"* OR \"entry\"* OR \"x\"*"
        );
    }

    #[test]
    fn fts_sync_insert_update_delete_tracks_name_docstring_and_signature() {
        let mut store = store("fts");
        let mut n = node("function:search", "AlphaSearch", "src/search.rs");
        n.docstring = Some("needle documentation".to_string());
        n.signature = Some("fn alpha_signature()".to_string());
        store.upsert_nodes(&[n.clone()]).unwrap();

        assert_eq!(
            store.search_nodes_fts("Alpha", 10, 0).unwrap()[0].node.id,
            n.id
        );
        assert_eq!(
            store.search_nodes_fts("needle", 10, 0).unwrap()[0].node.id,
            n.id
        );
        assert_eq!(
            store.search_nodes_fts("alpha_signature", 10, 0).unwrap()[0]
                .node
                .id,
            n.id
        );

        n.name = "BetaSearch".to_string();
        n.qualified_name = "src/search.rs::BetaSearch".to_string();
        n.docstring = Some("haystack documentation".to_string());
        n.signature = Some("fn beta_signature()".to_string());
        store.upsert_nodes(&[n.clone()]).unwrap();

        assert!(store.search_nodes_fts("Alpha", 10, 0).unwrap().is_empty());
        assert_eq!(
            store.search_nodes_fts("Beta", 10, 0).unwrap()[0].node.id,
            n.id
        );

        store.delete_node(&n.id).unwrap();
        assert!(store.search_nodes_fts("Beta", 10, 0).unwrap().is_empty());
    }

    #[test]
    fn case_insensitive_name_lookup_uses_lower_name_shape() {
        let mut store = store("case");
        let n = node("function:case", "CamelCase", "src/case.rs");
        store.upsert_nodes(std::slice::from_ref(&n)).unwrap();

        assert_eq!(store.nodes_by_lower_name("camelcase").unwrap(), vec![n]);
    }

    #[test]
    fn edges_by_source_kind_filters_outgoing_edges() {
        let mut store = store("edges");
        let source = node("function:source", "source", "src/e.rs");
        let target = node("function:target", "target", "src/e.rs");
        let other = node("function:other", "other", "src/e.rs");
        store.upsert_nodes(&[source, target, other]).unwrap();
        store
            .insert_edges(&[
                Edge {
                    id: None,
                    source: "function:source".to_string(),
                    target: "function:target".to_string(),
                    kind: EdgeKind::Calls,
                    metadata: None,
                    line: None,
                    col: None,
                    provenance: None,
                },
                Edge {
                    id: None,
                    source: "function:source".to_string(),
                    target: "function:other".to_string(),
                    kind: EdgeKind::References,
                    metadata: None,
                    line: None,
                    col: None,
                    provenance: None,
                },
            ])
            .unwrap();

        let calls = store
            .edges_by_source_kind("function:source", Some(EdgeKind::Calls))
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].target, "function:target");
    }

    #[test]
    fn edges_by_kind_returns_only_requested_kind_in_row_order() {
        let mut store = store("edges-by-kind");
        let source = node("function:source", "source", "src/e.rs");
        let first = node("function:first", "first", "src/e.rs");
        let second = node("function:second", "second", "src/e.rs");
        let third = node("function:third", "third", "src/e.rs");
        store.upsert_nodes(&[source, first, second, third]).unwrap();
        store
            .insert_edges(&[
                Edge {
                    id: None,
                    source: "function:source".to_string(),
                    target: "function:first".to_string(),
                    kind: EdgeKind::Extends,
                    metadata: None,
                    line: None,
                    col: None,
                    provenance: None,
                },
                Edge {
                    id: None,
                    source: "function:source".to_string(),
                    target: "function:second".to_string(),
                    kind: EdgeKind::Implements,
                    metadata: None,
                    line: None,
                    col: None,
                    provenance: None,
                },
                Edge {
                    id: None,
                    source: "function:source".to_string(),
                    target: "function:third".to_string(),
                    kind: EdgeKind::Extends,
                    metadata: None,
                    line: None,
                    col: None,
                    provenance: None,
                },
            ])
            .unwrap();

        let extends = store.edges_by_kind(EdgeKind::Extends).unwrap();
        assert_eq!(
            extends
                .iter()
                .map(|edge| edge.target.as_str())
                .collect::<Vec<_>>(),
            vec!["function:first", "function:third"]
        );
        let implements = store.edges_by_kind(EdgeKind::Implements).unwrap();
        assert_eq!(implements.len(), 1);
        assert_eq!(implements[0].target, "function:second");
    }

    #[test]
    fn unresolved_refs_and_metadata_round_trip() {
        let mut store = store("unresolved");
        let n = node("function:source", "source", "src/u.rs");
        store.upsert_nodes(&[n]).unwrap();
        let unresolved = UnresolvedRef {
            id: None,
            from_node_id: "function:source".to_string(),
            reference_name: "Missing".to_string(),
            reference_kind: EdgeKind::References,
            line: 9,
            col: 2,
            candidates: Some(vec!["candidate".to_string()]),
            file_path: "src/u.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(std::slice::from_ref(&unresolved))
            .unwrap();

        assert_eq!(store.all_unresolved_refs().unwrap().len(), 1);
        let by_file = store.unresolved_refs_by_file_path("src/u.rs").unwrap();
        assert_eq!(by_file[0].reference_name, unresolved.reference_name);
        let extends = UnresolvedRef {
            reference_name: "Base".to_string(),
            reference_kind: EdgeKind::Extends,
            ..unresolved.clone()
        };
        store
            .insert_unresolved_refs(std::slice::from_ref(&extends))
            .unwrap();
        let of_kind = store.unresolved_refs_of_kind(EdgeKind::Extends).unwrap();
        assert_eq!(
            of_kind
                .iter()
                .map(|reference| reference.reference_name.as_str())
                .collect::<Vec<_>>(),
            ["Base"]
        );
        assert_eq!(
            store
                .unresolved_refs_of_kind(EdgeKind::References)
                .unwrap()
                .len(),
            1
        );

        assert_eq!(store.get_project_metadata("root").unwrap(), None);
        store.set_project_metadata("root", "/tmp/project").unwrap();
        store.set_project_metadata("root", "/tmp/project2").unwrap();
        assert_eq!(
            store.get_project_metadata("root").unwrap(),
            Some("/tmp/project2".to_string())
        );
    }

    /// The stored references of a file inside the lines asked, from both
    /// tables, once each; another file's and those outside are left out.
    #[test]
    fn stored_ref_sites_in_lines_reads_both_tables_of_one_file() {
        let mut store = store("sites-in-lines");
        store
            .upsert_nodes(&[
                node("method:in", "inside", "src/A.java"),
                node("method:other", "other", "src/B.java"),
            ])
            .unwrap();
        let reference = |from: &str, line: i64, col: i64, file: &str| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line,
            col,
            candidates: None,
            file_path: file.to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                reference("method:in", 3, 4, "src/A.java"),
                reference("method:in", 5, 2, "src/A.java"),
                reference("method:in", 9, 1, "src/A.java"),
                reference("method:other", 4, 0, "src/B.java"),
            ])
            .unwrap();
        // The first two move into `resolved_refs`, as a resolution pass
        // moves the ones it resolves; then another row at line 4.
        let resolved: Vec<i64> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .filter(|reference| reference.line < 6 && reference.file_path == "src/A.java")
            .filter_map(|reference| reference.id)
            .collect();
        assert_eq!(resolved.len(), 2);
        store.delete_resolved_unresolved_refs(&resolved).unwrap();
        store
            .insert_unresolved_refs(&[reference("method:in", 4, 7, "src/A.java")])
            .unwrap();
        let site = |line: i64, col: i64| ReferenceSite {
            from_node_id: "method:in".to_string(),
            line,
            col,
        };
        assert_eq!(
            store
                .stored_ref_sites_in_lines("src/A.java", &[(3, 4), (4, 5)])
                .unwrap(),
            [site(3, 4), site(4, 7), site(5, 2)]
        );
        assert_eq!(
            store
                .stored_ref_sites_in_lines("src/A.java", &[(6, 8)])
                .unwrap(),
            []
        );
        assert!(
            store
                .stored_ref_sites_in_lines("src/A.java", &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn concurrent_endpoint_delete_does_not_abort_insert_edges() {
        // Given: a db with two nodes and a second connection that deletes the
        // edge's target, mimicking the daemon catch-up sync racing the watcher.
        let path = temp_db_path("concurrent-edge-fk");
        let mut store = Store::open(&path).unwrap();
        store.upsert_file(&file("a.rs")).unwrap();
        store
            .upsert_nodes(&[
                node("function:src", "src", "a.rs"),
                node("function:dst", "dst", "a.rs"),
            ])
            .unwrap();

        let deleter = Store::open(&path).unwrap();
        deleter
            .connection()
            .execute("DELETE FROM nodes WHERE id = 'function:dst'", [])
            .unwrap();

        // When: inserting an edge whose target the other connection just removed.
        let edge = Edge {
            id: None,
            source: "function:src".to_string(),
            target: "function:dst".to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line: Some(1),
            col: Some(0),
            provenance: None,
        };
        let result = store.insert_edges(std::slice::from_ref(&edge));

        // Then: the sync survives — the now-absent endpoint is dropped, not raised
        // as `FOREIGN KEY constraint failed`.
        assert!(
            result.is_ok(),
            "insert_edges aborted on a concurrently-deleted endpoint: {:?}",
            result.err()
        );
        assert!(store.all_edges().unwrap().is_empty());
    }

    #[test]
    fn concurrent_source_delete_does_not_abort_insert_unresolved_refs() {
        // Given: a db with a node and a second connection that deletes it.
        let path = temp_db_path("concurrent-ref-fk");
        let mut store = Store::open(&path).unwrap();
        store.upsert_file(&file("a.rs")).unwrap();
        store
            .upsert_nodes(&[node("function:src", "src", "a.rs")])
            .unwrap();

        let deleter = Store::open(&path).unwrap();
        deleter
            .connection()
            .execute("DELETE FROM nodes WHERE id = 'function:src'", [])
            .unwrap();

        // When: inserting a ref whose source the other connection just removed.
        let unresolved = UnresolvedRef {
            id: None,
            from_node_id: "function:src".to_string(),
            reference_name: "gone".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        let result = store.insert_unresolved_refs(std::slice::from_ref(&unresolved));

        // Then: the orphan ref is dropped, the sync is not aborted by an FK error.
        assert!(
            result.is_ok(),
            "insert_unresolved_refs aborted on a concurrently-deleted source: {:?}",
            result.err()
        );
        assert!(store.all_unresolved_refs().unwrap().is_empty());
    }

    #[test]
    fn concurrent_writers_never_abort_insert_edges_with_stale_snapshot() {
        // Given: two connections to one db racing the exact daemon-catch-up vs
        // watcher-sync pattern — one repeatedly deletes and re-inserts the edge's
        // target while the other repeatedly inserts an edge to it. Pre-fix the
        // endpoint snapshot was read on an autocommit connection, so a delete
        // committed between that read and the insert tripped `FOREIGN KEY
        // constraint failed`; `BEGIN IMMEDIATE` serialises the writers so the
        // snapshot and inserts see one consistent view.
        let path = temp_db_path("concurrent-stale-snapshot");
        {
            let mut seed = Store::open(&path).unwrap();
            seed.upsert_file(&file("a.rs")).unwrap();
            seed.upsert_nodes(&[node("function:src", "src", "a.rs")])
                .unwrap();
        }

        // Stops and joins the churn thread on every way out of the test, a
        // failed assertion included, so the thread's connection is closed and
        // it cannot recreate the database after `path` removes it.
        struct StopAndJoin(
            std::sync::Arc<std::sync::atomic::AtomicBool>,
            Option<std::thread::JoinHandle<()>>,
        );
        impl Drop for StopAndJoin {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(handle) = self.1.take() {
                    let _ = handle.join();
                }
            }
        }

        let churn_path = path.to_path_buf();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let churn_stop = std::sync::Arc::clone(&stop);
        let mut churn = StopAndJoin(
            std::sync::Arc::clone(&stop),
            Some(std::thread::spawn(move || {
                let mut churner = Store::open(&churn_path).unwrap();
                let dst = node("function:dst", "dst", "a.rs");
                while !churn_stop.load(std::sync::atomic::Ordering::Relaxed) {
                    // Lock contention against the writer's IMMEDIATE transaction is
                    // expected; a real concurrent writer just retries, so ignore it.
                    let _ = churner.upsert_nodes(std::slice::from_ref(&dst));
                    let _ = churner
                        .connection()
                        .execute("DELETE FROM nodes WHERE id = 'function:dst'", []);
                }
            })),
        );

        // When: the other writer inserts an edge to the churned endpoint many times.
        let mut writer = Store::open(&path).unwrap();
        let edge = Edge {
            id: None,
            source: "function:src".to_string(),
            target: "function:dst".to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line: Some(1),
            col: Some(0),
            provenance: None,
        };
        let mut aborted: Option<String> = None;
        for _ in 0..2_000 {
            if let Err(err) = writer.insert_edges(std::slice::from_ref(&edge)) {
                aborted = Some(err.to_string());
                break;
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        churn.1.take().expect("the churn thread").join().unwrap();

        // Then: no iteration ever aborted with a foreign-key error.
        assert!(
            aborted.is_none(),
            "insert_edges aborted under a concurrent endpoint deleter: {aborted:?}"
        );
    }

    fn edge(source: &str, target: &str, kind: EdgeKind) -> Edge {
        Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind,
            metadata: None,
            line: None,
            col: None,
            provenance: None,
        }
    }

    fn synthesized(source: &str, target: &str, line: Option<i64>, col: Option<i64>) -> Edge {
        Edge {
            metadata: Some(
                serde_json::json!({"synthesizedBy": "callback", "registeredAt": "src/a.rs:1"}),
            ),
            line,
            col,
            provenance: Some("heuristic".to_string()),
            ..edge(source, target, EdgeKind::Calls)
        }
    }

    /// An edge as `(source, target, kind, line, col, synthesized)`.
    type EdgeRow = (String, String, String, Option<i64>, Option<i64>, bool);

    fn edge_rows(store: &Store) -> Vec<EdgeRow> {
        let mut rows: Vec<_> = store
            .all_edges()
            .unwrap()
            .into_iter()
            .filter(|edge| edge.kind != EdgeKind::Contains)
            .map(|edge| {
                let synthesized = edge
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.get("synthesizedBy").is_some());
                (
                    edge.source,
                    edge.target,
                    edge.kind.as_str().to_string(),
                    edge.line,
                    edge.col,
                    synthesized,
                )
            })
            .collect();
        rows.sort();
        rows
    }

    /// Writing back the synthesized edges a cascade dropped (W9-00 row 27)
    /// inserts each as stored, its metadata text and provenance kept, skips
    /// one whose node is gone, ignores one whose identity an edge holds, and
    /// writes the rows beside them; the count is of the synthesized edges
    /// the index holds.
    #[test]
    fn restore_synthesized_edges_writes_back_what_a_cascade_dropped() {
        let mut store = store("restore-synthesized");
        store
            .upsert_nodes(&[
                node("function:a", "alpha", "src/a.rs"),
                node("function:b", "beta", "src/b.rs"),
            ])
            .unwrap();
        store
            .insert_edges(&[Edge {
                line: Some(3),
                col: Some(4),
                ..edge("function:a", "function:b", EdgeKind::Calls)
            }])
            .unwrap();
        let dropped = |source: &str, target: &str, line: Option<i64>| SynthesizedEdge {
            source: source.to_string(),
            target: target.to_string(),
            kind: "calls".to_string(),
            metadata: Some(
                r#"{"synthesizedBy":"callback","registeredAt":"src/a.rs:1"}"#.to_string(),
            ),
            line,
            col: line.map(|_| 4),
            provenance: Some("heuristic".to_string()),
        };
        let inserted = store
            .restore_synthesized_edges(
                &[
                    dropped("function:b", "function:a", None),
                    dropped("function:a", "function:b", Some(3)),
                    dropped("function:a", "function:gone", None),
                ],
                &[("synthesis_pass:x".to_string(), "{}".to_string())],
            )
            .unwrap();
        assert_eq!(inserted, 1);
        assert_eq!(store.synthesized_edge_count().unwrap(), 1);
        let written = store
            .all_edges()
            .unwrap()
            .into_iter()
            .find(|edge| edge.source == "function:b")
            .unwrap();
        assert_eq!(written.provenance.as_deref(), Some("heuristic"));
        assert_eq!(
            written.metadata,
            Some(serde_json::json!({"synthesizedBy": "callback", "registeredAt": "src/a.rs:1"}))
        );
        assert_eq!(
            store
                .get_project_metadata("synthesis_pass:x")
                .unwrap()
                .as_deref(),
            Some("{}")
        );
        assert_eq!(store.restore_synthesized_edges(&[], &[]).unwrap(), 0);
    }

    /// The replacement swaps the synthesized edges alone (W7-14): the base
    /// edge stays, the old synthesized edge goes, and a new one whose
    /// identity the base edge holds is ignored.
    #[test]
    fn replace_synthesized_edges_swaps_only_synthesized_edges() {
        let mut store = store("replace-synthesized");
        store
            .upsert_nodes(&[
                node("function:a", "alpha", "src/a.rs"),
                node("function:b", "beta", "src/b.rs"),
                node("function:c", "gamma", "src/c.rs"),
            ])
            .unwrap();
        let base = Edge {
            line: Some(3),
            col: Some(4),
            ..edge("function:a", "function:b", EdgeKind::Calls)
        };
        store
            .insert_edges(&[base, synthesized("function:a", "function:c", None, None)])
            .unwrap();
        let (removed, inserted) = store
            .replace_synthesized_edges(&[
                synthesized("function:a", "function:b", Some(3), Some(4)),
                synthesized("function:b", "function:c", Some(1), None),
            ])
            .unwrap();
        assert_eq!((removed, inserted), (1, 1));
        let calls = |source: &str, target: &str, line, col, synthesized| {
            (
                source.to_string(),
                target.to_string(),
                "calls".to_string(),
                line,
                col,
                synthesized,
            )
        };
        assert_eq!(
            edge_rows(&store),
            [
                calls("function:a", "function:b", Some(3), Some(4), false),
                calls("function:b", "function:c", Some(1), None, true),
            ]
        );
        // The delete reads the partial index schema 9 made for these rows.
        let plan: Vec<String> = store
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN DELETE FROM edges WHERE {SYNTHESIZED}"
            ))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("idx_edges_synthesis_site")),
            "{plan:?}"
        );
    }

    /// The replacement as W7-14 wrote it, the reference the difference write
    /// must match row for row: every synthesized edge deleted, `edges`
    /// inserted as `insert_edges` inserts them.
    fn rewrite_synthesized_edges(store: &mut Store, edges: &[Edge]) {
        let tx = store
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        tx.execute(&format!("DELETE FROM edges WHERE {SYNTHESIZED}"), [])
            .unwrap();
        insert_edges_in(&tx, edges).unwrap();
        tx.commit().unwrap();
    }

    /// An edge row's every column but the id.
    type EdgeContent = (
        String,
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
    );

    fn edge_contents(store: &Store) -> Vec<EdgeContent> {
        store
            .conn
            .prepare(
                "SELECT source, target, kind, metadata, line, col, provenance FROM edges \
                 ORDER BY source, target, kind, metadata, line, col, provenance",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Each edge row's id by `(source, target, line, col)`.
    fn edge_ids(store: &Store) -> BTreeMap<(String, String, Option<i64>, Option<i64>), i64> {
        store
            .conn
            .prepare("SELECT source, target, line, col, id FROM edges")
            .unwrap()
            .query_map([], |row| {
                Ok((
                    (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn registered_at(edge: Edge, at: &str) -> Edge {
        Edge {
            metadata: Some(serde_json::json!({"synthesizedBy": "callback", "registeredAt": at})),
            ..edge
        }
    }

    /// The difference write (W7-18c0): an unchanged synthesized edge keeps
    /// its row and id; one whose metadata, provenance, line or column
    /// changed is replaced; one the stage no longer makes goes; a new one
    /// comes; and the rows are the full rewrite's.
    #[test]
    fn replace_synthesized_edges_keeps_the_rows_of_unchanged_edges() {
        let nodes = [
            node("function:a", "alpha", "src/a.rs"),
            node("function:b", "beta", "src/b.rs"),
            node("function:c", "gamma", "src/c.rs"),
            node("function:d", "delta", "src/d.rs"),
        ];
        let base = Edge {
            line: Some(3),
            col: Some(4),
            ..edge("function:a", "function:b", EdgeKind::Calls)
        };
        let before = [
            synthesized("function:a", "function:c", Some(1), None),
            synthesized("function:b", "function:c", Some(2), None),
            synthesized("function:c", "function:d", None, None),
            synthesized("function:a", "function:d", Some(5), Some(6)),
            synthesized("function:b", "function:d", Some(1), Some(1)),
        ];
        let after = [
            synthesized("function:a", "function:c", Some(1), None),
            registered_at(
                synthesized("function:b", "function:c", Some(2), None),
                "src/b.rs:9",
            ),
            Edge {
                provenance: None,
                ..synthesized("function:c", "function:d", None, None)
            },
            synthesized("function:a", "function:d", Some(5), Some(7)),
            synthesized("function:d", "function:a", Some(1), None),
        ];
        let mut reference = store("replace-difference-reference");
        let mut store = store("replace-difference");
        for target in [&mut store, &mut reference] {
            target.upsert_nodes(&nodes).unwrap();
            target.insert_edges(std::slice::from_ref(&base)).unwrap();
        }
        store.replace_synthesized_edges(&before).unwrap();
        rewrite_synthesized_edges(&mut reference, &before);
        let ids = edge_ids(&store);
        let counts = store.replace_synthesized_edges(&after).unwrap();
        rewrite_synthesized_edges(&mut reference, &after);
        assert_eq!(counts, (4, 4));
        assert_eq!(edge_contents(&store), edge_contents(&reference));
        let now = edge_ids(&store);
        let key = |source: &str, target: &str, line, col| {
            (source.to_string(), target.to_string(), line, col)
        };
        // The base edge and the unchanged synthesized edge keep their rows.
        for kept in [
            key("function:a", "function:b", Some(3), Some(4)),
            key("function:a", "function:c", Some(1), None),
        ] {
            assert_eq!(now[&kept], ids[&kept], "{kept:?}");
        }
        // The changed ones are new rows.
        for changed in [
            key("function:b", "function:c", Some(2), None),
            key("function:c", "function:d", None, None),
        ] {
            assert!(now[&changed] > ids[&changed], "{changed:?}");
        }
        assert!(!now.contains_key(&key("function:b", "function:d", Some(1), Some(1))));
        // Unchanged, the stage writes nothing.
        assert_eq!(store.replace_synthesized_edges(&after).unwrap(), (0, 0));
        assert_eq!(edge_ids(&store), now);
    }

    /// Of two edges with one identity the first is written, as `INSERT OR
    /// IGNORE` writes it, even when the stored row is the second; an edge
    /// whose identity a base edge holds is ignored and the base row stays;
    /// an edge with an endpoint missing is skipped.
    #[test]
    fn replace_synthesized_edges_writes_what_insert_or_ignore_writes() {
        let mut store = store("replace-first-of-identity");
        store
            .upsert_nodes(&[
                node("function:a", "alpha", "src/a.rs"),
                node("function:b", "beta", "src/b.rs"),
                node("function:c", "gamma", "src/c.rs"),
            ])
            .unwrap();
        let base = Edge {
            line: Some(3),
            col: Some(4),
            ..edge("function:a", "function:b", EdgeKind::Calls)
        };
        store.insert_edges(&[base]).unwrap();
        let first = registered_at(
            synthesized("function:b", "function:c", Some(1), None),
            "src/b.rs:1",
        );
        let second = registered_at(
            synthesized("function:b", "function:c", Some(1), None),
            "src/b.rs:2",
        );
        store
            .replace_synthesized_edges(std::slice::from_ref(&second))
            .unwrap();
        let base_id = edge_ids(&store)[&(
            "function:a".to_string(),
            "function:b".to_string(),
            Some(3),
            Some(4),
        )];
        let counts = store
            .replace_synthesized_edges(&[
                first.clone(),
                second,
                synthesized("function:a", "function:b", Some(3), Some(4)),
                synthesized("function:a", "function:missing", Some(1), None),
            ])
            .unwrap();
        assert_eq!(counts, (1, 1));
        let rows = edge_contents(&store);
        let metadata = |at: &str| {
            Some(
                serde_json::to_string(
                    &serde_json::json!({"synthesizedBy": "callback", "registeredAt": at}),
                )
                .unwrap(),
            )
        };
        assert_eq!(
            rows,
            [
                (
                    "function:a".to_string(),
                    "function:b".to_string(),
                    "calls".to_string(),
                    None,
                    Some(3),
                    Some(4),
                    None,
                ),
                (
                    "function:b".to_string(),
                    "function:c".to_string(),
                    "calls".to_string(),
                    metadata("src/b.rs:1"),
                    Some(1),
                    None,
                    Some("heuristic".to_string()),
                ),
            ]
        );
        assert_eq!(
            edge_ids(&store)[&(
                "function:a".to_string(),
                "function:b".to_string(),
                Some(3),
                Some(4),
            )],
            base_id
        );
    }

    /// The difference write leaves the rows the full rewrite leaves, over
    /// generated histories: base edges, then stage runs, each keeping,
    /// changing (metadata, provenance, line or column), dropping and
    /// reordering the last run's edges and adding new ones, whose lists
    /// repeat identities, collide with base edges and name missing nodes.
    #[test]
    fn replace_synthesized_edges_matches_the_full_rewrite() {
        let mut seed: u64 = 0x5eed_7a18_c000_0001;
        let mut next = move |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        let ids = ["function:a", "function:b", "function:c", "function:d"];
        let nodes: Vec<Node> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| node(id, &format!("n{i}"), &format!("src/n{i}.rs")))
            .collect();
        let pick = |next: &mut dyn FnMut(u64) -> u64, synthesized_edge: bool| {
            let end = |next: &mut dyn FnMut(u64) -> u64| {
                // One in nine names a node the store does not hold.
                if next(9) == 0 {
                    "function:missing"
                } else {
                    ids[next(ids.len() as u64) as usize]
                }
            };
            let source = end(next);
            let target = end(next);
            let line = [None, Some(1), Some(-1)][next(3) as usize];
            let col = [None, Some(0), Some(-1)][next(3) as usize];
            let base = Edge {
                line,
                col,
                ..edge(source, target, EdgeKind::Calls)
            };
            if !synthesized_edge {
                return base;
            }
            Edge {
                metadata: Some(serde_json::json!({
                    "synthesizedBy": "callback",
                    "registeredAt": format!("src/x.rs:{}", next(2)),
                })),
                provenance: [Some("heuristic".to_string()), None][next(2) as usize].clone(),
                ..base
            }
        };
        let synthesized_rows = |store: &Store| -> usize {
            store
                .conn
                .query_row(
                    &format!("SELECT count(*) FROM edges WHERE {SYNTHESIZED}"),
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap() as usize
        };
        let mut kept = 0;
        for case in 0..120 {
            let mut reference = store(&format!("replace-generated-{case}-reference"));
            let mut store = store(&format!("replace-generated-{case}"));
            let bases: Vec<Edge> = (0..next(4)).map(|_| pick(&mut next, false)).collect();
            let mut runs: Vec<Vec<Edge>> =
                vec![(0..next(8)).map(|_| pick(&mut next, true)).collect()];
            for _ in 0..3 {
                let mut run = Vec::new();
                for edge in runs.last().unwrap() {
                    match next(7) {
                        0 => {}
                        1 => run.push(registered_at(edge.clone(), "src/x.rs:9")),
                        2 => run.push(Edge {
                            provenance: None,
                            ..edge.clone()
                        }),
                        3 => run.push(Edge {
                            col: edge.col.map_or(Some(-1), |_| None),
                            ..edge.clone()
                        }),
                        4 => run.push(Edge {
                            line: edge.line.map_or(Some(-1), |_| None),
                            ..edge.clone()
                        }),
                        _ => run.push(edge.clone()),
                    }
                }
                for _ in 0..next(3) {
                    let at = next(run.len() as u64 + 1) as usize;
                    run.insert(at, pick(&mut next, true));
                }
                if run.len() > 1 && next(2) == 0 {
                    let at = next(run.len() as u64) as usize;
                    let moved = run.remove(at);
                    run.push(moved);
                }
                runs.push(run);
            }
            for target in [&mut store, &mut reference] {
                target.upsert_nodes(&nodes).unwrap();
                target.insert_edges(&bases).unwrap();
            }
            for run in &runs {
                let stored = synthesized_rows(&store);
                let (removed, _) = store.replace_synthesized_edges(run).unwrap();
                kept += stored - removed;
                rewrite_synthesized_edges(&mut reference, run);
                assert_eq!(
                    edge_contents(&store),
                    edge_contents(&reference),
                    "case {case}"
                );
            }
        }
        // The histories keep rows, not only rewrite them.
        assert!(kept > 100, "{kept} rows kept");
    }

    /// A sync's site machinery never selects or deletes a synthesized edge
    /// (W7-14): a fresh index resolves before any exists.
    #[test]
    fn synthesized_edges_are_outside_the_sync_site_machinery() {
        let mut store = store("synthesized-sites");
        store
            .upsert_nodes(&[
                node("function:x", "xray", "src/x.rs"),
                node("function:y", "yankee", "src/y.rs"),
                node("function:z", "zulu", "src/z.rs"),
            ])
            .unwrap();
        let base = Edge {
            line: Some(2),
            col: Some(1),
            ..edge("function:x", "function:y", EdgeKind::Calls)
        };
        store
            .insert_edges(&[
                base,
                synthesized("function:x", "function:y", Some(7), Some(3)),
                synthesized("function:z", "function:y", None, None),
            ])
            .unwrap();
        let base_site = FileReferenceSite {
            file_path: "src/x.rs".to_string(),
            site: Some(ReferenceSite {
                from_node_id: "function:x".to_string(),
                line: 2,
                col: 1,
            }),
        };
        assert_eq!(
            store.reference_sites_dependent_on_file("src/y.rs").unwrap(),
            std::slice::from_ref(&base_site)
        );
        assert_eq!(
            store
                .reference_sites_of_edges_to_targets(&["function:y".to_string()])
                .unwrap(),
            std::slice::from_ref(&base_site)
        );
        assert_eq!(
            store
                .reference_sites_of_edges_to_named_targets(&["yankee".to_string()])
                .unwrap(),
            std::slice::from_ref(&base_site)
        );
        assert_eq!(
            store
                .reference_sites_of_edges_to_folded_targets(
                    &[Language::Rust],
                    &["YANKEE".to_string()]
                )
                .unwrap(),
            std::slice::from_ref(&base_site)
        );
        assert_eq!(
            store
                .reference_sites_from_nodes(&["function:x".to_string(), "function:z".to_string()])
                .unwrap(),
            [base_site]
        );
        assert_eq!(
            store
                .source_files_of_edges_to_named_targets(&["yankee".to_string()])
                .unwrap(),
            ["src/x.rs".to_string()]
        );
        assert_eq!(
            store.call_sites_in_file("src/x.rs").unwrap(),
            [("function:x".to_string(), 2, 1, "yankee".to_string())]
        );
        let synthesized_site = ReferenceSite {
            from_node_id: "function:x".to_string(),
            line: 7,
            col: 3,
        };
        assert_eq!(
            store
                .delete_resolved_edges_at_sites(std::slice::from_ref(&synthesized_site))
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .replace_resolution_state_at_sites(&[synthesized_site], &[])
                .unwrap(),
            0
        );
        assert_eq!(
            store.delete_resolved_edges_from_file("src/z.rs").unwrap(),
            0
        );
        assert_eq!(
            store
                .replace_resolution_state_from_file("src/z.rs", &[])
                .unwrap(),
            0
        );
        assert_eq!(
            store.delete_resolved_edges_from_file("src/x.rs").unwrap(),
            1
        );
        let left: Vec<_> = edge_rows(&store).into_iter().map(|row| row.5).collect();
        assert_eq!(left, [true, true], "only the base edge went");
    }

    /// Every edge kind, `navigates` included, reads back as the kind written:
    /// the parser and `EdgeKind::ALL` stay in step.
    #[test]
    fn every_edge_kind_reads_back_as_written() {
        let mut store = store("edge-kinds");
        let a = node("function:a", "alpha", "src/a.rs");
        let b = node("function:b", "beta", "src/b.rs");
        store.upsert_nodes(&[a, b]).unwrap();
        let written: Vec<Edge> = EdgeKind::ALL
            .into_iter()
            .map(|kind| edge("function:a", "function:b", kind))
            .collect();
        store.insert_edges(&written).unwrap();
        let mut read: Vec<&'static str> = store
            .all_edges()
            .unwrap()
            .into_iter()
            .map(|edge| edge.kind.as_str())
            .collect();
        read.sort_unstable();
        let mut expected = EdgeKind::ALL.map(EdgeKind::as_str).to_vec();
        expected.sort_unstable();
        assert_eq!(read, expected);
    }

    #[test]
    fn node_lookups_by_kind_qualified_name_and_ids() {
        let mut store = store("node-lookups");
        let a = node("function:a", "alpha", "src/a.rs");
        let mut b = node("class:b", "Beta", "src/b.rs");
        b.kind = NodeKind::Class;
        store.upsert_nodes(&[a.clone(), b.clone()]).unwrap();

        assert_eq!(
            store.nodes_by_kind(NodeKind::Function).unwrap(),
            vec![a.clone()]
        );
        assert_eq!(
            store.nodes_by_kind(NodeKind::Class).unwrap(),
            vec![b.clone()]
        );
        assert!(store.nodes_by_kind(NodeKind::Enum).unwrap().is_empty());

        assert_eq!(
            store.nodes_by_qualified_name("src/a.rs::alpha").unwrap(),
            vec![a.clone()]
        );
        assert!(store.nodes_by_qualified_name("missing").unwrap().is_empty());

        assert!(store.nodes_by_ids(&[]).unwrap().is_empty());
        let map = store
            .nodes_by_ids(&[
                "function:a".to_string(),
                "class:b".to_string(),
                "function:a".to_string(),
                "does:not-exist".to_string(),
            ])
            .unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("function:a"), Some(&a));
        assert_eq!(map.get("class:b"), Some(&b));

        assert_eq!(store.node_count_by_file_path("src/a.rs").unwrap(), 1);
        assert_eq!(store.node_count_by_file_path("nope").unwrap(), 0);
    }

    #[test]
    fn all_node_names_returns_distinct_names() {
        let mut store = store("all-names");
        store
            .upsert_nodes(&[
                node("function:a", "shared", "src/a.rs"),
                node("function:b", "shared", "src/b.rs"),
                node("function:c", "unique", "src/c.rs"),
            ])
            .unwrap();
        let mut names = store.all_node_names().unwrap();
        names.sort();
        assert_eq!(names, vec!["shared".to_string(), "unique".to_string()]);
    }

    #[test]
    fn seedable_infix_includes_variables_constants_and_folds_separators() {
        let mut store = store("callable-infix");
        let mut cls = node("class:holder", "UserProfileIdHolder", "src/holder.rs");
        cls.kind = NodeKind::Class;
        let mut var = node("variable:v", "userProfileId", "src/var.rs");
        var.kind = NodeKind::Variable;
        let mut constant = node("constant:c", "USER_PROFILE_ID", "src/constant.rs");
        constant.kind = NodeKind::Constant;
        store
            .upsert_nodes(&[
                node("function:long", "updateUserProfileIdMapping", "src/b.rs"),
                node("function:short", "userProfileId2", "src/a.rs"),
                node("function:snake", "read_user_profile_id", "src/c.rs"),
                node("function:other", "unrelated", "src/d.rs"),
                cls,
                var,
                constant,
            ])
            .unwrap();

        let hits = store
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        let names: Vec<&str> = hits.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "userProfileId",
                "userProfileId2",
                "USER_PROFILE_ID",
                "read_user_profile_id",
                "updateUserProfileIdMapping"
            ],
            "seedable kinds only, shortest name first; the separator-stripped form matches snake_case"
        );

        assert!(
            store
                .seedable_nodes_by_name_infix("userprofileid", 1)
                .unwrap()
                .len()
                == 1,
            "the limit is honoured"
        );
        assert!(
            store
                .seedable_nodes_by_name_infix("nosuchneedle", 50)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn distinct_non_file_node_names_omits_file_and_import() {
        let mut store = store("distinct-non-file");
        store.upsert_file(&file("src/svc.rs")).unwrap();
        let mut file_node = node("file:src/svc.rs", "svc.rs", "src/svc.rs");
        file_node.kind = NodeKind::File;
        let mut import_node = node("import:react", "React", "src/svc.rs");
        import_node.kind = NodeKind::Import;
        let svc = node("function:svc", "CheckoutService", "src/svc.rs");
        store.upsert_nodes(&[file_node, import_node, svc]).unwrap();

        let names = store.distinct_non_file_node_names().unwrap();
        let just_names: Vec<String> = names.iter().map(|(n, _)| n.clone()).collect();
        assert_eq!(just_names, vec!["CheckoutService".to_string()]);
        assert_eq!(names[0].1, NodeKind::Function);
    }

    // === The node scans a read-only open keeps ==============================

    /// A project folder in the temporary folder, removed with the index built
    /// in it when it drops. Declare it before the Stores that open its index,
    /// so they close first: Windows refuses to delete an open file.
    struct TempProject(PathBuf);

    impl TempProject {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "codegraph-store-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).expect("create the project folder");
            Self(
                path.canonicalize()
                    .expect("canonicalize the project folder"),
            )
        }

        fn paths(&self) -> IndexPaths {
            IndexPaths::resolve(&self.0, None).expect("resolve the index paths")
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            match std::fs::remove_dir_all(&self.0) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // The test is already failing; a second panic would abort.
                Err(_) if std::thread::panicking() => {}
                Err(error) => panic!("remove {}: {error}", self.0.display()),
            }
        }
    }

    fn lease_deadline() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    /// The rebuild writer of a new index in `project`.
    fn rebuild_writer(project: &TempProject) -> ActiveFullRebuild {
        begin_full_rebuild(
            &project.paths(),
            RebuildKind::ExplicitInit,
            lease_deadline(),
            || false,
        )
        .expect("begin the rebuild")
        .open_store()
        .expect("open the rebuild target")
    }

    /// A project with a `Current` index of `nodes`, built through the real
    /// rebuild finalizer.
    fn indexed_project(label: &str, nodes: &[Node]) -> TempProject {
        let project = TempProject::new(label);
        let mut rebuild = rebuild_writer(&project);
        rebuild.upsert_nodes(nodes).expect("write the nodes");
        rebuild.finish().expect("finish the rebuild");
        project
    }

    fn open_read_only(project: &TempProject) -> Store {
        Store::open_for_read(&project.paths(), lease_deadline(), || false)
            .expect("open the index read-only")
    }

    /// The nodes of `seedable_infix_includes_variables_constants_and_folds_separators`.
    fn profile_id_nodes() -> Vec<Node> {
        let mut cls = node("class:holder", "UserProfileIdHolder", "src/holder.rs");
        cls.kind = NodeKind::Class;
        let mut var = node("variable:v", "userProfileId", "src/var.rs");
        var.kind = NodeKind::Variable;
        let mut constant = node("constant:c", "USER_PROFILE_ID", "src/constant.rs");
        constant.kind = NodeKind::Constant;
        vec![
            node("function:long", "updateUserProfileIdMapping", "src/b.rs"),
            node("function:short", "userProfileId2", "src/a.rs"),
            node("function:snake", "read_user_profile_id", "src/c.rs"),
            node("function:other", "unrelated", "src/d.rs"),
            cls,
            var,
            constant,
        ]
    }

    /// A seedable node `profile_id_nodes`'s needle reaches, named apart.
    fn profile_id_loader() -> Node {
        node("function:loader", "userProfileIdLoader", "src/loader.rs")
    }

    fn names_of(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(|n| n.name.as_str()).collect()
    }

    /// The infix scans `store` ran, as (needle, limit, scans).
    fn infix_scans(store: &Store) -> Vec<(String, i64, usize)> {
        store
            .node_scan_counts()
            .infix
            .into_iter()
            .map(|((needle, limit), scans)| (needle, limit, scans))
            .collect()
    }

    /// A read-only open scans the nodes for one needle and limit once and
    /// answers the same needle and limit again from that scan.
    #[test]
    fn a_read_only_open_scans_one_infix_once() {
        let project = indexed_project("infix-once", &profile_id_nodes());
        let store = open_read_only(&project);
        let first = store
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        let second = store
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        assert_eq!(
            names_of(&first),
            [
                "userProfileId",
                "userProfileId2",
                "USER_PROFILE_ID",
                "read_user_profile_id",
                "updateUserProfileIdMapping"
            ]
        );
        assert_eq!(second, first);
        assert_eq!(infix_scans(&store), [("userprofileid".to_string(), 50, 1)]);
    }

    /// Two limits are two scans, each answered as a query of its own would
    /// be. A shorter answer is not cut from a longer one: the order ends at
    /// the start line, and rows that tie up to there have no order between
    /// them that two queries must agree on.
    #[test]
    fn two_limits_are_two_scans() {
        let nodes: Vec<Node> = (0..55)
            .map(|i| {
                node(
                    &format!("function:p{i:02}"),
                    &format!("userProfileId{i:02}"),
                    &format!("src/p{i:02}.rs"),
                )
            })
            .collect();
        let project = indexed_project("two-limits", &nodes);
        let alone_50 = open_read_only(&project)
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        let alone_60 = open_read_only(&project)
            .seedable_nodes_by_name_infix("userprofileid", 60)
            .unwrap();
        assert_eq!((alone_50.len(), alone_60.len()), (50, 55));

        let store = open_read_only(&project);
        for _ in 0..2 {
            assert_eq!(
                store
                    .seedable_nodes_by_name_infix("userprofileid", 50)
                    .unwrap(),
                alone_50
            );
            assert_eq!(
                store
                    .seedable_nodes_by_name_infix("userprofileid", 60)
                    .unwrap(),
                alone_60
            );
        }
        assert_eq!(
            infix_scans(&store),
            [
                ("userprofileid".to_string(), 50, 1),
                ("userprofileid".to_string(), 60, 1)
            ]
        );
    }

    /// Scans `store`, writes `profile_id_loader`, and scans again: the second
    /// scan reads the node the write added.
    fn assert_rescans_after_a_write(store: &mut Store) {
        let loader = profile_id_loader();
        let before = store
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        assert!(!names_of(&before).contains(&"userProfileIdLoader"));
        store.upsert_nodes(std::slice::from_ref(&loader)).unwrap();
        let after = store
            .seedable_nodes_by_name_infix("userprofileid", 50)
            .unwrap();
        assert!(
            names_of(&after).contains(&"userProfileIdLoader"),
            "the second scan reads the new node: {:?}",
            names_of(&after)
        );
        assert_eq!(infix_scans(store), [("userprofileid".to_string(), 50, 2)]);
    }

    /// A legacy open and a writer never answer an infix scan from an earlier
    /// one: their database changes between two scans.
    #[test]
    fn a_write_store_never_remembers_an_infix_scan() {
        let mut legacy = store("infix-legacy");
        legacy.upsert_nodes(&profile_id_nodes()).unwrap();
        assert_rescans_after_a_write(&mut legacy);

        let project = TempProject::new("infix-writer");
        let mut rebuild = rebuild_writer(&project);
        rebuild.upsert_nodes(&profile_id_nodes()).unwrap();
        assert_rescans_after_a_write(&mut rebuild);
        rebuild.finish().expect("finish the rebuild");
    }

    /// A read-only open reads the distinct node names once.
    #[test]
    fn a_read_only_open_reads_the_distinct_names_once() {
        let project = indexed_project("names-once", &profile_id_nodes());
        let store = open_read_only(&project);
        let first = store.distinct_non_file_node_names().unwrap();
        assert_eq!(
            first
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            [
                "USER_PROFILE_ID",
                "UserProfileIdHolder",
                "read_user_profile_id",
                "unrelated",
                "updateUserProfileIdMapping",
                "userProfileId",
                "userProfileId2"
            ]
        );
        assert_eq!(store.distinct_non_file_node_names().unwrap(), first);
        assert_eq!(store.node_scan_counts().distinct_names, 1);
    }

    /// Reads `store`'s distinct names, writes `profile_id_loader`, and reads
    /// them again: the second read has the new name.
    fn assert_rereads_names_after_a_write(store: &mut Store) {
        fn has_loader(store: &Store) -> bool {
            store
                .distinct_non_file_node_names()
                .unwrap()
                .iter()
                .any(|(name, _)| name == "userProfileIdLoader")
        }
        assert!(!has_loader(store));
        store
            .upsert_nodes(std::slice::from_ref(&profile_id_loader()))
            .unwrap();
        assert!(has_loader(store), "the second read has the new name");
        assert_eq!(store.node_scan_counts().distinct_names, 2);
    }

    /// A legacy open and a writer read the distinct names anew each time.
    #[test]
    fn a_write_store_never_remembers_the_distinct_names() {
        let mut legacy = store("names-legacy");
        legacy.upsert_nodes(&profile_id_nodes()).unwrap();
        assert_rereads_names_after_a_write(&mut legacy);

        let project = TempProject::new("names-writer");
        let mut rebuild = rebuild_writer(&project);
        rebuild.upsert_nodes(&profile_id_nodes()).unwrap();
        assert_rereads_names_after_a_write(&mut rebuild);
        rebuild.finish().expect("finish the rebuild");
    }

    #[test]
    fn search_variants_filter_by_kind_and_language() {
        let mut store = store("search-variants");
        let mut func = node("function:f", "SearchTarget", "src/f.rs");
        func.docstring = Some("primary target".to_string());
        let mut class = node("class:c", "SearchTarget", "src/c.py");
        class.kind = NodeKind::Class;
        class.language = Language::Python;
        store.upsert_nodes(&[func.clone(), class.clone()]).unwrap();

        let filtered = store
            .search_nodes_fts_filtered("SearchTarget", &[NodeKind::Function], &[], 10, 0, None)
            .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].node.id, "function:f");

        let by_lang = store
            .search_nodes_fts_filtered("SearchTarget", &[], &[Language::Python], 10, 0, None)
            .unwrap();
        assert_eq!(by_lang.len(), 1);
        assert_eq!(by_lang[0].node.id, "class:c");

        assert!(
            store
                .search_nodes_fts_filtered("", &[], &[], 10, 0, None)
                .unwrap()
                .is_empty()
        );
        assert!(store.search_nodes_fts("   ", 10, 0).unwrap().is_empty());

        let like = store
            .search_nodes_like("Search", &[], &[], 10, 0, None)
            .unwrap();
        assert_eq!(like.len(), 2);
        assert!(like.iter().all(|r| r.score > 0.0));

        let all = store
            .search_all_by_filters(&[NodeKind::Function], &[], 10, 0, None)
            .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].score, 1.0);
        assert_eq!(all[0].node.id, "function:f");
    }

    #[test]
    fn exact_name_lookups_nocase_and_filtered() {
        let mut store = store("exact-name");
        store
            .upsert_nodes(&[
                node("function:x", "Widget", "src/x.rs"),
                node("function:y", "Widget", "src/y.rs"),
            ])
            .unwrap();

        let nocase = store
            .nodes_by_exact_name_nocase("widget", &[], &[], None)
            .unwrap();
        assert_eq!(nocase.len(), 2);

        let filtered = store
            .nodes_by_exact_name_filtered("Widget", &[NodeKind::Function], &[Language::Rust], None)
            .unwrap();
        assert_eq!(filtered.len(), 2);
        assert!(
            store
                .nodes_by_exact_name_filtered("missing", &[], &[], None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn exact_name_queries_seek_lower_name_index_for_hits_misses_and_filters() {
        let mut store = store("exact-name-plan");
        store
            .upsert_nodes(&[
                node("function:x", "HandleRequest", "src/x.rs"),
                node("function:y", "handlerequest", "src/y.rs"),
            ])
            .unwrap();

        let ids = store
            .nodes_by_lower_name("HANDLEREQUEST")
            .unwrap()
            .into_iter()
            .map(|node| node.id)
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 2, "caller casing must not affect lookup");

        fn plan(store: &Store, sql: &str, params: &[&dyn ToSql]) -> String {
            let explained = format!("EXPLAIN QUERY PLAN {sql}");
            let mut stmt = store.conn.prepare(&explained).unwrap();
            let details = stmt
                .query_map(params, |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            details.join(" | ")
        }

        let miss = plan(
            &store,
            "SELECT * FROM nodes WHERE lower(name) = lower(?) LIMIT 20",
            &[&"not-a-symbol"],
        );
        assert!(
            miss.contains("SEARCH nodes") && miss.contains("idx_nodes_lower_name"),
            "miss regressed to a scan: {miss}"
        );

        let filtered = plan(
            &store,
            "SELECT * FROM nodes WHERE lower(name) = lower(?) \
             AND kind IN (?) AND language IN (?) LIMIT 20",
            &[&"HandleRequest", &"function", &"rust"],
        );
        assert!(
            filtered.contains("SEARCH nodes") && filtered.contains("idx_nodes_lower_name"),
            "filtered lookup regressed to a scan: {filtered}"
        );
    }

    #[test]
    fn parse_language_accepts_nix() {
        assert_eq!(parse_language("nix".to_string()).unwrap(), Language::Nix);
    }

    #[test]
    fn parse_language_accepts_terraform() {
        assert_eq!(
            parse_language("terraform".to_string()).unwrap(),
            Language::Terraform
        );
    }

    #[test]
    fn parse_language_accepts_erlang() {
        assert_eq!(
            parse_language("erlang".to_string()).unwrap(),
            Language::Erlang
        );
    }

    #[test]
    fn parse_language_accepts_cfml() {
        assert_eq!(parse_language("cfml".to_string()).unwrap(), Language::Cfml);
    }

    #[test]
    fn edges_by_target_and_all_getters() {
        let mut store = store("edges-target");
        store
            .upsert_nodes(&[
                node("function:src", "src", "e.rs"),
                node("function:dst", "dst", "e.rs"),
            ])
            .unwrap();
        store
            .insert_edges(&[
                edge("function:src", "function:dst", EdgeKind::Calls),
                edge("function:src", "function:dst", EdgeKind::References),
            ])
            .unwrap();

        let incoming = store
            .edges_by_target_kind("function:dst", Some(EdgeKind::Calls))
            .unwrap();
        assert_eq!(incoming.len(), 1);
        assert_eq!(incoming[0].kind, EdgeKind::Calls);
        let all_incoming = store.edges_by_target_kind("function:dst", None).unwrap();
        assert_eq!(all_incoming.len(), 2);
        let all_outgoing = store.edges_by_source_kind("function:src", None).unwrap();
        assert_eq!(all_outgoing.len(), 2);

        assert_eq!(store.all_nodes().unwrap().len(), 2);
        assert_eq!(store.all_edges().unwrap().len(), 2);
    }

    #[test]
    fn insert_edges_empty_is_noop() {
        let mut store = store("edges-empty");
        store.insert_edges(&[]).unwrap();
        assert_eq!(store.all_edges().unwrap().len(), 0);
    }

    #[test]
    fn insert_edges_dedups_identical_edge_identity() {
        let mut store = store("edges-dedup");
        store
            .upsert_nodes(&[
                node("function:src", "src", "e.rs"),
                node("function:dst", "dst", "e.rs"),
            ])
            .unwrap();

        let mut e = edge("function:src", "function:dst", EdgeKind::Calls);
        e.line = Some(5);
        e.col = Some(3);
        store.insert_edges(std::slice::from_ref(&e)).unwrap();
        store.insert_edges(std::slice::from_ref(&e)).unwrap();

        assert_eq!(
            store.all_edges().unwrap().len(),
            1,
            "same edge identity inserted twice must collapse to one row"
        );
    }

    #[test]
    fn insert_edges_dedups_null_coordinate_edge_identity() {
        let mut store = store("edges-dedup-null");
        store
            .upsert_nodes(&[
                node("file:e.rs", "e.rs", "e.rs"),
                node("function:dst", "dst", "e.rs"),
            ])
            .unwrap();

        let e = edge("file:e.rs", "function:dst", EdgeKind::Contains);
        store.insert_edges(std::slice::from_ref(&e)).unwrap();
        store.insert_edges(std::slice::from_ref(&e)).unwrap();

        assert_eq!(
            store.all_edges().unwrap().len(),
            1,
            "coordinate-less edge (NULL line/col) identity must dedup via IFNULL folding"
        );
    }

    #[test]
    fn insert_edges_keeps_distinct_identities_apart() {
        let mut store = store("edges-distinct");
        store
            .upsert_nodes(&[
                node("function:src", "src", "e.rs"),
                node("function:dst", "dst", "e.rs"),
            ])
            .unwrap();

        let mut a = edge("function:src", "function:dst", EdgeKind::Calls);
        a.line = Some(5);
        a.col = Some(3);
        let mut b = edge("function:src", "function:dst", EdgeKind::Calls);
        b.line = Some(6);
        b.col = Some(3);
        let c = edge("function:src", "function:dst", EdgeKind::References);
        store.insert_edges(&[a, b, c]).unwrap();

        assert_eq!(
            store.all_edges().unwrap().len(),
            3,
            "differing line, or differing kind, are distinct edge identities"
        );
    }

    #[test]
    fn file_records_delete_and_aggregations() {
        let mut store = store("files-agg");
        store.upsert_file(&file("src/a.rs")).unwrap();
        let mut py = file("src/b.py");
        py.language = Language::Python;
        store.upsert_file(&py).unwrap();
        store
            .upsert_nodes(&[node("function:a", "a", "src/a.rs")])
            .unwrap();

        let files = store.all_files().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "src/a.rs");

        let by_lang = store.file_counts_by_language().unwrap();
        assert!(by_lang.contains(&("rust".to_string(), 1)));
        assert!(by_lang.contains(&("python".to_string(), 1)));

        let by_kind = store.node_counts_by_kind().unwrap();
        assert_eq!(by_kind, vec![("function".to_string(), 1)]);

        store.delete_file_record("src/a.rs").unwrap();
        assert_eq!(store.file_by_path("src/a.rs").unwrap(), None);
        assert_eq!(store.node_count_by_file_path("src/a.rs").unwrap(), 0);
        assert_eq!(store.all_files().unwrap().len(), 1);
    }

    #[test]
    fn parsed_file_counts_count_the_files_that_yielded_a_symbol() {
        let mut store = store("parsed-file-counts");
        let mut with_symbols = file("src/a.ts");
        with_symbols.language = Language::TypeScript;
        with_symbols.node_count = 2;
        // One stored node: the file's own, unless a later pass added one.
        let mut file_node_only = file("src/b.ts");
        file_node_only.language = Language::TypeScript;
        file_node_only.node_count = 1;
        let mut framework_symbol = file("src/c.ts");
        framework_symbol.language = Language::TypeScript;
        framework_symbol.node_count = 1;
        let mut lua = file("tools/x.lua");
        lua.language = Language::Lua;
        lua.node_count = 1;
        // Over the size limit: stored without being read.
        let mut huge = file("src/huge.ts");
        huge.language = Language::TypeScript;
        huge.node_count = 0;
        for record in [
            &with_symbols,
            &file_node_only,
            &framework_symbol,
            &lua,
            &huge,
        ] {
            store.upsert_file(record).unwrap();
        }
        let mut file_node = node("file:src/b.ts", "b.ts", "src/b.ts");
        file_node.kind = NodeKind::File;
        store
            .upsert_nodes(&[file_node, node("function:c", "c", "src/c.ts")])
            .unwrap();

        assert_eq!(
            store.parsed_file_counts().unwrap(),
            [
                ParsedFileCount {
                    language: Language::Lua,
                    files: 1,
                    parsed: 0,
                },
                ParsedFileCount {
                    language: Language::TypeScript,
                    files: 4,
                    parsed: 2,
                },
            ]
        );
    }

    #[test]
    fn file_paths_and_languages_read_one_column_each() {
        let store = store("files-paths-languages");
        for (path, language) in [
            ("src/b.py", Language::Python),
            ("src/a.rs", Language::Rust),
            ("src/c.rs", Language::Rust),
        ] {
            let mut rec = file(path);
            rec.language = language;
            store.upsert_file(&rec).unwrap();
        }
        assert_eq!(
            store.file_paths().unwrap(),
            ["src/a.rs", "src/b.py", "src/c.rs"]
        );
        let mut languages = store.file_languages().unwrap();
        languages.sort_by_key(|language| language.as_str());
        assert_eq!(languages, [Language::Python, Language::Rust]);
    }

    /// The query keeps exactly the paths `is_manual_mock_path` names, in
    /// path order, whatever `PRAGMA case_sensitive_like` says: `_` is no
    /// wildcard (`xxmocksxx/`), the segment is whole (`x__mocks__/`), a
    /// file named `__mocks__.ts` is no mock, and the case is ASCII's any.
    #[test]
    fn manual_mock_file_paths_are_the_files_under_a_mocks_directory() {
        let store = store("manual-mock-paths");
        let paths = [
            "__mocks__/fs.ts",
            "__mock__/x.ts",
            "mocks/x.ts",
            "src/__MOCKS__/x.ts",
            "src/__Mocks__/nested/deep.ts",
            "src/__mocks__.ts",
            "src/__mocks__/x.ts",
            "src/__mocks__x/x.ts",
            "src/x__mocks__/x.ts",
            "src/xxmocksxx/x.ts",
            "src/xxmocksxx__mocks__.ts",
        ];
        for path in paths {
            store.upsert_file(&file(path)).unwrap();
        }
        let expected: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|path| is_manual_mock_path(path))
            .collect();
        assert_eq!(
            expected,
            [
                "__mocks__/fs.ts",
                "src/__MOCKS__/x.ts",
                "src/__Mocks__/nested/deep.ts",
                "src/__mocks__/x.ts",
            ]
        );
        assert_eq!(store.manual_mock_file_paths().unwrap(), expected);
        store
            .conn
            .execute_batch("PRAGMA case_sensitive_like = ON")
            .unwrap();
        assert_eq!(store.manual_mock_file_paths().unwrap(), expected);
    }

    #[test]
    fn unresolved_ref_batch_and_multi_key_reads() {
        let mut store = store("unresolved-batch");
        store
            .upsert_nodes(&[
                node("function:src1", "src1", "a.rs"),
                node("function:src2", "src2", "b.rs"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, file: &str, lang: Language| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                mk("function:src1", "Target", "a.rs", Language::Rust),
                mk("function:src2", "Other", "b.rs", Language::Rust),
            ])
            .unwrap();

        assert_eq!(store.unresolved_refs_count().unwrap(), 2);

        let first = store.unresolved_refs_batch(0, 1).unwrap();
        assert_eq!(first.len(), 1);
        let after = store
            .unresolved_refs_batch(first[0].id.unwrap(), 10)
            .unwrap();
        assert_eq!(after.len(), 1);

        assert!(store.unresolved_refs_by_files(&[]).unwrap().is_empty());
        assert!(store.unresolved_refs_by_names(&[]).unwrap().is_empty());
        let by_files = store
            .unresolved_refs_by_files(&["a.rs".to_string(), "b.rs".to_string(), "a.rs".to_string()])
            .unwrap();
        assert_eq!(by_files.len(), 2);
        let by_names = store
            .unresolved_refs_by_names(&["Target".to_string()])
            .unwrap();
        assert_eq!(by_names.len(), 1);
        assert_eq!(by_names[0].reference_name, "Target");
    }

    /// W7-09d: the sites of the edges into chosen nodes, and the one
    /// transaction that re-opens them, deletes the nodes and inserts their
    /// replacements with pending references.
    #[test]
    fn cross_file_nodes_are_replaced_with_the_sites_into_them_reopened() {
        let mut store = store("cross-file-nodes");
        store
            .upsert_nodes(&[
                node("route:old", "/old", "routes.js"),
                node("function:nav", "nav", "nav.js"),
                node("function:other", "other", "nav.js"),
            ])
            .unwrap();
        let edge = |source: &str, target: &str, line: Option<i64>| Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line,
            col: line.map(|_| 4),
            provenance: None,
        };
        store
            .insert_edges(&[
                edge("function:nav", "route:old", Some(2)),
                // A sibling at the same site, which goes back with it.
                edge("function:nav", "function:other", Some(2)),
                edge("function:other", "route:old", None),
            ])
            .unwrap();
        let reference = |from: &str, name: &str, file: &str, line: i64| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 4,
            candidates: None,
            file_path: file.to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[reference("function:nav", "navigate", "nav.js", 2)])
            .unwrap();
        let row_ids: Vec<i64> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .filter_map(|reference| reference.id)
            .collect();
        store.delete_resolved_unresolved_refs(&row_ids).unwrap();
        let sites = store
            .reference_sites_of_edges_to_targets(&["route:old".to_string()])
            .unwrap();
        assert_eq!(
            sites,
            [
                FileReferenceSite {
                    file_path: "nav.js".to_string(),
                    site: None,
                },
                FileReferenceSite {
                    file_path: "nav.js".to_string(),
                    site: Some(ReferenceSite {
                        from_node_id: "function:nav".to_string(),
                        line: 2,
                        col: 4,
                    }),
                },
            ]
        );
        assert!(
            store
                .reference_sites_of_edges_to_targets(&[])
                .unwrap()
                .is_empty()
        );

        let replacement = node("route:new", "/new", "routes.js");
        store
            .replace_cross_file_nodes(
                &["route:old".to_string()],
                std::slice::from_ref(&replacement),
                &[reference("route:new", "Page", "routes.js", 1)],
                &sites[1..],
            )
            .unwrap();
        assert!(store.node_by_id("route:old").unwrap().is_none());
        assert_eq!(store.node_by_id("route:new").unwrap(), Some(replacement));
        // Every edge at the re-opened site went, and its reference is pending
        // again; the new node's reference is pending too.
        let edges: Vec<(String, String)> = store
            .all_edges()
            .unwrap()
            .into_iter()
            .map(|edge| (edge.source, edge.target))
            .collect();
        assert!(edges.is_empty(), "{edges:?}");
        let mut pending: Vec<(String, String)> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .map(|reference| (reference.from_node_id, reference.reference_name))
            .collect();
        pending.sort();
        assert_eq!(
            pending,
            [
                ("function:nav".to_string(), "navigate".to_string()),
                ("route:new".to_string(), "Page".to_string()),
            ]
        );
        assert!(store.stored_refs_of_file("nav.js").unwrap().len() == 1);
    }

    #[test]
    fn edge_sites_are_found_by_folded_target_names_in_both_file_relations() {
        let mut store = store("folded-targets");
        let php = |id: &str, name: &str, file: &str| {
            let mut n = node(id, name, file);
            n.language = Language::Php;
            n
        };
        let mut js = node("function:js", "caller", "c.js");
        js.language = Language::JavaScript;
        store
            .upsert_nodes(&[
                php("function:render", "render", "view.php"),
                php("function:FormatPrice", "FormatPrice", "helpers.php"),
                php("function:local", "Local", "view.php"),
                js.clone(),
            ])
            .unwrap();
        let edge = |source: &str, target: &str, line: i64| Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind: EdgeKind::Calls,
            metadata: None,
            line: Some(line),
            col: Some(0),
            provenance: None,
        };
        store
            .insert_edges(&[
                edge("function:render", "function:FormatPrice", 2),
                edge("function:render", "function:local", 3),
                edge("function:js", "function:FormatPrice", 4),
            ])
            .unwrap();
        let sites = |names: &[&str]| -> Vec<(String, i64)> {
            let names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
            store
                .reference_sites_of_edges_to_folded_targets(&[Language::Php], &names)
                .unwrap()
                .into_iter()
                .map(|s| (s.file_path, s.site.map_or(0, |site| site.line)))
                .collect()
        };
        // Cross-file and same-file edges, from the languages asked for only.
        assert_eq!(sites(&["formatPRICE"]), [("view.php".to_string(), 2)]);
        assert_eq!(sites(&["LOCAL"]), [("view.php".to_string(), 3)]);
        assert!(sites(&["price"]).is_empty());
    }

    /// The folded-name site query walks from the targets, through the
    /// lower-name index, whatever the number of names (W7-19d cost
    /// revision): left to itself the planner, which has no row statistics
    /// for these tables, takes the language filter for the selective one
    /// from four names on and walks every node of those languages and its
    /// edges, 25 ms on koel for names no edge reaches.
    #[test]
    fn folded_target_sites_walk_from_the_targets_through_the_lower_name_index() {
        let store = store("folded-target-plan");
        let names = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"];
        let languages = ["php", "pascal", "cfml"];
        let sql = folded_target_sites_sql(names.len(), languages.len());
        let mut params: Vec<&dyn ToSql> = names.iter().map(|name| name as &dyn ToSql).collect();
        params.extend(languages.iter().map(|language| language as &dyn ToSql));
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let steps = stmt
            .query_map(params.as_slice(), |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            steps
                .first()
                .is_some_and(|step| step.starts_with("SEARCH tgt USING INDEX idx_nodes_lower_name")),
            "the targets are not the outer loop: {steps:?}"
        );
        assert!(
            !steps.iter().any(|step| step.contains("idx_nodes_language")),
            "the language index drives the query: {steps:?}"
        );
    }

    /// W7-23b: the navigation sites are read from the `navigates` edges
    /// through the kind index, each edge's references at its site through
    /// the site index; a file's from its nodes through the file index and
    /// their edges through `idx_edges_source_kind`. Left to itself the
    /// planner, which has no row statistics, may take `idx_edges_provenance`
    /// for the provenance test: nearly every edge has none.
    #[test]
    fn navigation_sites_read_the_navigates_edges_through_the_kind_index() {
        let store = store("navigation-sites-plan");
        let steps = |sql: &str, params: &[&dyn ToSql]| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            stmt.query_map(params, |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        let all = steps(NAVIGATION_SITES_SQL, &[]);
        assert!(
            all.first()
                .is_some_and(|step| step.starts_with("SEARCH e USING INDEX idx_edges_kind")),
            "the edges are not read by kind: {all:?}"
        );
        assert!(
            all.iter()
                .any(|step| step.contains("idx_resolved_refs_site")),
            "the references are not read by site: {all:?}"
        );
        assert!(
            !all.iter().any(|step| step.contains("idx_edges_provenance")),
            "the provenance index drives the query: {all:?}"
        );
        let files = "[\"src/a.tsx\"]";
        let in_files = steps(NAVIGATION_SITES_IN_FILES_SQL, &[&files]);
        assert!(
            in_files
                .iter()
                .any(|step| step.contains("idx_nodes_file_path"))
                && in_files
                    .iter()
                    .any(|step| step.contains("idx_edges_source_kind"))
                && in_files
                    .iter()
                    .any(|step| step.contains("idx_resolved_refs_site")),
            "a file's sites are not read from its nodes: {in_files:?}"
        );
    }

    #[test]
    fn unresolved_refs_are_found_by_folded_names_and_qualified_php_classes() {
        let mut store = store("folded-names");
        store
            .upsert_nodes(&[
                node("function:src1", "src1", "a.php"),
                node("function:src2", "src2", "b.js"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, file: &str, lang: Language| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                mk("function:src1", "\\HELPER", "a.php", Language::Php),
                mk("function:src1", "\\helper", "a.php", Language::Php),
                mk("function:src1", "\\helperx", "a.php", Language::Php),
                mk("function:src1", "F\\FirstName.make", "a.php", Language::Php),
                mk("function:src1", "Plain.make", "a.php", Language::Php),
                mk("function:src2", "\\HELPER", "b.js", Language::JavaScript),
            ])
            .unwrap();
        let folded: Vec<String> = store
            .unresolved_refs_by_folded_names(&[Language::Php], &["\\Helper".to_string()])
            .unwrap()
            .into_iter()
            .map(|reference| reference.reference_name)
            .collect();
        // Any ASCII case of the whole name, and only the languages asked for.
        assert_eq!(folded, ["\\HELPER", "\\helper"]);
        assert!(
            store
                .unresolved_refs_by_folded_names(&[], &["\\helper".to_string()])
                .unwrap()
                .is_empty()
        );
        let qualified: Vec<String> = store
            .unresolved_php_calls_through_qualified_classes()
            .unwrap()
            .into_iter()
            .map(|reference| reference.reference_name)
            .collect();
        assert_eq!(qualified, ["F\\FirstName.make"]);
    }

    /// W7-19c: the references a Spring config key can bind, unresolved by
    /// name and resolved by site, and the resolved sites of a name set.
    #[test]
    fn config_key_references_and_named_resolved_sites() {
        let mut store = store("config-key-refs");
        store
            .upsert_nodes(&[
                node("constant:a", "a", "A.java"),
                node("constant:k", "k", "B.kt"),
                node("route:r", "r", "conf/routes"),
            ])
            .unwrap();
        let mk =
            |from: &str, name: &str, kind: EdgeKind, line: i64, file: &str, language: Language| {
                UnresolvedRef {
                    id: None,
                    from_node_id: from.to_string(),
                    reference_name: name.to_string(),
                    reference_kind: kind,
                    line,
                    col: 0,
                    candidates: None,
                    file_path: file.to_string(),
                    language,
                    is_function_ref: false,
                    reference_subkind: None,
                }
            };
        let refs = vec![
            mk(
                "constant:a",
                "jwt.secret",
                EdgeKind::References,
                1,
                "A.java",
                Language::Java,
            ),
            mk(
                "constant:a",
                "app.cache:prefix",
                EdgeKind::References,
                2,
                "A.java",
                Language::Java,
            ),
            mk(
                "constant:a",
                "list.add",
                EdgeKind::Calls,
                3,
                "A.java",
                Language::Java,
            ),
            mk(
                "constant:a",
                "a::b.c",
                EdgeKind::References,
                4,
                "A.java",
                Language::Java,
            ),
            mk(
                "constant:a",
                "Prefix",
                EdgeKind::References,
                5,
                "A.java",
                Language::Java,
            ),
            mk(
                "constant:k",
                "server.port",
                EdgeKind::References,
                1,
                "B.kt",
                Language::Kotlin,
            ),
            mk(
                "constant:k",
                "x:PREFIX",
                EdgeKind::References,
                2,
                "B.kt",
                Language::Kotlin,
            ),
            mk(
                "route:r",
                "Home.index",
                EdgeKind::References,
                1,
                "conf/routes",
                Language::Scala,
            ),
            mk(
                "route:r",
                "s:prefix",
                EdgeKind::References,
                2,
                "conf/routes",
                Language::Scala,
            ),
        ];
        store.insert_unresolved_refs(&refs).unwrap();
        assert_eq!(
            store.unresolved_config_key_names().unwrap(),
            ["app.cache:prefix", "jwt.secret", "server.port"]
        );
        assert!(store.resolved_config_key_sites().unwrap().is_empty());
        // `jwt.secret`, `server.port` and `Home.index` resolve.
        let ids: Vec<i64> = ["A.java", "B.kt", "conf/routes"]
            .into_iter()
            .flat_map(|file| store.unresolved_refs_by_file_path(file).unwrap())
            .filter(|reference| {
                matches!(
                    reference.reference_name.as_str(),
                    "jwt.secret" | "server.port" | "Home.index"
                )
            })
            .map(|reference| reference.id.unwrap())
            .collect();
        store.delete_resolved_unresolved_refs(&ids).unwrap();
        assert_eq!(
            store.unresolved_config_key_names().unwrap(),
            ["app.cache:prefix"]
        );
        let site = |file: &str, from: &str, line: i64| FileReferenceSite {
            file_path: file.to_string(),
            site: Some(ReferenceSite {
                from_node_id: from.to_string(),
                line,
                col: 0,
            }),
        };
        assert_eq!(
            store.resolved_config_key_sites().unwrap(),
            [
                site("A.java", "constant:a", 1),
                site("B.kt", "constant:k", 1)
            ]
        );
        assert_eq!(
            store
                .resolved_reference_sites_named(&["Home.index".to_string(), "nope".to_string()])
                .unwrap(),
            [site("conf/routes", "route:r", 1)]
        );
        assert!(
            store
                .resolved_reference_sites_named(&[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_python_attribute_call_needs_retry_for_any_namesake_alias_or_previous_answer() {
        let mut store = store("python-call-answers");
        let alias = Node {
            kind: NodeKind::Import,
            language: Language::Python,
            signature: Some("from helper import (\n    run as go,\n)".to_string()),
            ..node("import:lib", "helper", "caller.py")
        };
        store
            .upsert_nodes(&[
                node("function:ping", "ping", "lib.py"),
                node("method:run", "run", "caller.py"),
                alias,
            ])
            .unwrap();
        assert!(store.python_call_may_have_answer("ping").unwrap());
        assert!(store.python_call_may_have_answer("go").unwrap());
        let call = UnresolvedRef {
            id: None,
            from_node_id: "method:run".to_string(),
            reference_name: "process".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 2,
            col: 5,
            candidates: None,
            file_path: "caller.py".to_string(),
            language: Language::Python,
            is_function_ref: false,
            reference_subkind: None,
        };
        store.insert_unresolved_refs(&[call]).unwrap();
        assert!(!store.python_call_may_have_answer("process").unwrap());
        let parked = store.unresolved_refs_by_file_path("caller.py").unwrap();
        store
            .delete_resolved_unresolved_refs(&[parked[0].id.unwrap()])
            .unwrap();
        assert!(store.python_call_may_have_answer("process").unwrap());
    }

    /// The stored references of given nodes, resolved and not: their call
    /// sites, by name or all of them; their references of given kinds, by id
    /// and without it; and a file's count.
    #[test]
    fn stored_references_of_nodes_read_by_kind_and_name() {
        let mut store = store("stored-refs-of-nodes");
        store
            .upsert_nodes(&[
                node("class:k", "K", "a.py"),
                node("method:k", "run", "a.py"),
                node("method:o", "other", "a.py"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, kind: EdgeKind, line: i64| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line,
            col: 4,
            candidates: None,
            file_path: "a.py".to_string(),
            language: Language::Python,
            is_function_ref: false,
            reference_subkind: None,
        };
        let written = vec![
            mk("class:k", "Base", EdgeKind::Extends, 1),
            mk("method:k", "ping", EdgeKind::Calls, 2),
            mk("method:k", "pong", EdgeKind::Calls, 3),
            mk("method:k", "ping", EdgeKind::References, 4),
            mk("method:o", "ping", EdgeKind::Calls, 5),
            mk("class:k", "Face", EdgeKind::Implements, 6),
        ];
        store.insert_unresolved_refs(&written).unwrap();
        let ids: Vec<i64> = store
            .unresolved_refs_by_file_path("a.py")
            .unwrap()
            .into_iter()
            .map(|reference| reference.id.unwrap())
            .collect();
        // `Base` and the first `ping` call resolved.
        store
            .delete_resolved_unresolved_refs(&[ids[0], ids[1]])
            .unwrap();
        let site = |from: &str, line: i64| FileReferenceSite {
            file_path: "a.py".to_string(),
            site: Some(ReferenceSite {
                from_node_id: from.to_string(),
                line,
                col: 4,
            }),
        };
        let scope = ["method:k".to_string(), "class:k".to_string()];
        assert_eq!(
            store
                .stored_call_sites_from_nodes(&scope, Some(&["ping".to_string()]))
                .unwrap(),
            [site("method:k", 2)],
            "a call of the name, resolved; not a reference of it, nor another node's call"
        );
        assert_eq!(
            store.stored_call_sites_from_nodes(&scope, None).unwrap(),
            [site("method:k", 2), site("method:k", 3)]
        );
        assert!(
            store
                .stored_call_sites_from_nodes(&scope, Some(&[]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .stored_refs_from_nodes_of_kinds(
                    &["class:k".to_string()],
                    &[EdgeKind::Extends, EdgeKind::Implements]
                )
                .unwrap(),
            [written[0].clone(), written[5].clone()]
        );
        assert_eq!(store.stored_ref_count_by_file_path("a.py").unwrap(), 6);
        assert_eq!(store.stored_ref_count_by_file_path("b.py").unwrap(), 0);
    }

    /// W5-09e: a reference resolution takes out of `unresolved_refs` moves
    /// whole into `resolved_refs`, keeping its id, once even when listed
    /// twice; with the rows still unresolved they are every reference of the
    /// file, which the stored reads return by id and without it, per file or
    /// per site.
    #[test]
    fn resolved_references_move_whole_and_read_back_as_extracted() {
        let mut store = store("resolved-refs-move");
        store
            .upsert_nodes(&[
                node("function:a", "a", "a.ts"),
                node("function:b", "b", "b.ts"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, line: i64, file: &str| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 2,
            candidates: Some(vec!["x".to_string()]),
            file_path: file.to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        let written = vec![
            mk("function:a", "one", 1, "a.ts"),
            mk("function:a", "two", 2, "a.ts"),
            mk("function:a", "two", 2, "a.ts"),
            mk("function:a", "three", 3, "a.ts"),
            mk("function:b", "other", 1, "b.ts"),
        ];
        store.insert_unresolved_refs(&written).unwrap();
        let ids: Vec<i64> = store
            .unresolved_refs_by_file_path("a.ts")
            .unwrap()
            .into_iter()
            .map(|reference| reference.id.unwrap())
            .collect();
        // The first `two` and `three` resolve; `three` is listed twice.
        store
            .delete_resolved_unresolved_refs(&[ids[1], ids[3], ids[3]])
            .unwrap();
        let moved: Vec<(i64, String)> = store
            .connection()
            .prepare("SELECT id, reference_name FROM resolved_refs ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            moved,
            [(ids[1], "two".to_string()), (ids[3], "three".to_string())]
        );
        let back = store.stored_refs_of_file("a.ts").unwrap();
        let expected: Vec<UnresolvedRef> = written[..4].to_vec();
        assert_eq!(back, expected, "every reference, by id, without it");
        let site = |from: &str, line: i64| ReferenceSite {
            from_node_id: from.to_string(),
            line,
            col: 2,
        };
        let at_sites = store
            .stored_refs_at_sites(&BTreeSet::from([site("function:a", 2)]))
            .unwrap();
        assert_eq!(at_sites, written[1..3].to_vec(), "the site's multiset");

        // A site replacement and a whole-file replacement clear the stored
        // references they replace; deleting a file's node cascades.
        store
            .replace_resolution_state_at_sites(&[site("function:a", 2)], &[])
            .unwrap();
        assert_eq!(
            store.stored_refs_of_file("a.ts").unwrap(),
            vec![written[0].clone(), written[3].clone()]
        );
        store
            .replace_resolution_state_from_file("a.ts", &written[..1])
            .unwrap();
        assert_eq!(
            store.stored_refs_of_file("a.ts").unwrap(),
            written[..1].to_vec()
        );
        let b_ids: Vec<i64> = store
            .unresolved_refs_by_file_path("b.ts")
            .unwrap()
            .into_iter()
            .map(|reference| reference.id.unwrap())
            .collect();
        store.delete_resolved_unresolved_refs(&b_ids).unwrap();
        store
            .connection()
            .execute("DELETE FROM nodes WHERE id = 'function:b'", [])
            .unwrap();
        assert!(store.stored_refs_of_file("b.ts").unwrap().is_empty());
    }

    /// The stored references of a file holding a text are the whole list's
    /// that hold it, resolved and parked, in id order, read through each
    /// table's file-path index rather than a scan of either table.
    #[test]
    fn stored_references_holding_a_text_are_read_by_file() {
        let mut store = store("stored-refs-holding");
        store
            .upsert_nodes(&[
                node("function:a", "a", "a.dart"),
                node("function:b", "b", "b.dart"),
            ])
            .unwrap();
        let mk = |name: &str, line: i64, file: &str| UnresolvedRef {
            id: None,
            from_node_id: if file == "a.dart" {
                "function:a"
            } else {
                "function:b"
            }
            .to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 2,
            candidates: None,
            file_path: file.to_string(),
            language: Language::Dart,
            is_function_ref: false,
            reference_subkind: None,
        };
        let written = vec![
            mk("_helper", 1, "a.dart"),
            mk("run", 2, "a.dart"),
            mk("g._local", 3, "a.dart"),
            mk("Box.make", 4, "a.dart"),
            mk("_other", 1, "b.dart"),
        ];
        store.insert_unresolved_refs(&written).unwrap();
        let ids: Vec<i64> = store
            .unresolved_refs_by_file_path("a.dart")
            .unwrap()
            .into_iter()
            .map(|reference| reference.id.unwrap())
            .collect();
        store.delete_resolved_unresolved_refs(&ids[2..3]).unwrap();
        let whole: Vec<UnresolvedRef> = store
            .stored_refs_of_file("a.dart")
            .unwrap()
            .into_iter()
            .filter(|reference| reference.reference_name.contains('_'))
            .collect();
        assert_eq!(whole, vec![written[0].clone(), written[2].clone()]);
        assert_eq!(
            store.stored_refs_of_file_holding("a.dart", "_").unwrap(),
            whole
        );
        assert!(
            store
                .stored_refs_of_file_holding("a.dart", "$")
                .unwrap()
                .is_empty()
        );
        let steps: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", stored_refs_holding_sql()))
            .unwrap()
            .query_map(params!["a.dart", "_"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for index in ["idx_unresolved_file_path", "idx_resolved_refs_file_path"] {
            assert!(
                steps.iter().any(|step| step.contains(index)),
                "{index} not used: {steps:?}"
            );
        }
        assert!(
            !steps.iter().any(|step| step.starts_with("SCAN")),
            "a table is scanned: {steps:?}"
        );
    }

    /// W5-09a: the replacements of a sync's dependents applied in one
    /// transaction leave what applying them one by one does, each of them
    /// replacing what it covers: the stored references (resolved ones too)
    /// and resolution edges at a site, and of a whole file.
    #[test]
    fn batched_resolution_replacements_match_one_by_one() {
        let mk = |from: &str, name: &str, line: i64, file: &str| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        let build = |name: &str| {
            let mut store = store(name);
            store
                .upsert_nodes(&[
                    node("function:a", "a", "a.ts"),
                    node("function:b", "b", "b.ts"),
                    node("function:t", "t", "t.ts"),
                ])
                .unwrap();
            store
                .insert_unresolved_refs(&[
                    mk("function:a", "x", 1, "a.ts"),
                    mk("function:a", "t", 2, "a.ts"),
                    mk("function:b", "t", 1, "b.ts"),
                ])
                .unwrap();
            // `t` resolves at both sites: its edges are written and its rows
            // move into `resolved_refs`.
            let resolved: Vec<i64> = ["a.ts", "b.ts"]
                .into_iter()
                .flat_map(|file| store.unresolved_refs_by_file_path(file).unwrap())
                .filter(|reference| reference.reference_name == "t")
                .map(|reference| reference.id.unwrap())
                .collect();
            let call = |source: &str, line: i64| Edge {
                line: Some(line),
                col: Some(0),
                ..edge(source, "function:t", EdgeKind::Calls)
            };
            store
                .insert_edges(&[call("function:a", 2), call("function:b", 1)])
                .unwrap();
            store.delete_resolved_unresolved_refs(&resolved).unwrap();
            store
        };
        let site = ReferenceSite {
            from_node_id: "function:a".to_string(),
            line: 2,
            col: 0,
        };
        let a_now = vec![mk("function:a", "u", 2, "a.ts")];
        let b_now = vec![mk("function:b", "v", 1, "b.ts")];
        let mut one = build("replace-one-by-one");
        one.replace_resolution_state_at_sites(std::slice::from_ref(&site), &a_now)
            .unwrap();
        one.replace_resolution_state_from_file("b.ts", &b_now)
            .unwrap();
        let mut batched = build("replace-batched");
        batched
            .replace_resolution_states(&[
                ResolutionReplacement::Sites {
                    sites: vec![site],
                    refs: a_now.clone(),
                },
                ResolutionReplacement::File {
                    file_path: "b.ts".to_string(),
                    refs: b_now.clone(),
                },
            ])
            .unwrap();
        let state = |store: &Store| {
            let edges: i64 = store
                .connection()
                .query_row("SELECT COUNT(*) FROM edges", [], |row| row.get(0))
                .unwrap();
            (
                store.stored_refs_of_file("a.ts").unwrap(),
                store.stored_refs_of_file("b.ts").unwrap(),
                edges,
            )
        };
        assert_eq!(state(&batched), state(&one));
        assert_eq!(
            state(&batched),
            (
                vec![mk("function:a", "x", 1, "a.ts"), a_now[0].clone()],
                b_now,
                0
            ),
            "each replacement replaced what it covers"
        );
    }

    /// W5-09g: a move spanning several chunks, with ids repeated inside a
    /// chunk and across chunks, leaves both tables as moving the rows one by
    /// one does: each listed row moved once, whole and with its id, and every
    /// other row still unresolved.
    #[test]
    fn a_move_across_chunks_moves_each_listed_row_once() {
        let mut store = store("resolved-refs-chunks");
        store
            .upsert_nodes(&[node("function:a", "a", "a.ts")])
            .unwrap();
        let refs: Vec<UnresolvedRef> = (0..3_000)
            .map(|i| UnresolvedRef {
                id: None,
                from_node_id: "function:a".to_string(),
                reference_name: format!("r{i}"),
                reference_kind: EdgeKind::Calls,
                line: i + 1,
                col: 0,
                candidates: None,
                file_path: "a.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            })
            .collect();
        store.insert_unresolved_refs(&refs).unwrap();
        let ids: Vec<i64> = store
            .unresolved_refs_by_file_path("a.ts")
            .unwrap()
            .into_iter()
            .map(|reference| reference.id.unwrap())
            .collect();
        // Every third row, in reverse, then a repeat of some of them: the
        // repeats land in the same chunk and in later ones.
        let mut listed: Vec<i64> = ids.iter().copied().step_by(3).rev().collect();
        listed.extend(ids.iter().copied().step_by(9));
        assert!(listed.len() > 2 * SQLITE_PARAM_CHUNK_SIZE);
        store.delete_resolved_unresolved_refs(&listed).unwrap();

        let id_list = |sql: &str| -> Vec<i64> {
            store
                .connection()
                .prepare(sql)
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let moved: BTreeSet<i64> = ids.iter().copied().step_by(3).collect();
        assert_eq!(
            id_list("SELECT id FROM resolved_refs ORDER BY id"),
            moved.iter().copied().collect::<Vec<_>>()
        );
        assert_eq!(
            id_list("SELECT id FROM unresolved_refs ORDER BY id"),
            ids.iter()
                .copied()
                .filter(|id| !moved.contains(id))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            store.stored_refs_of_file("a.ts").unwrap(),
            refs,
            "every row, whole, by id"
        );
    }

    #[test]
    fn the_one_pass_retry_reads_what_the_four_lookups_read() {
        let mut store = store("one-pass-retry");
        store
            .upsert_nodes(&[
                node("function:php", "php", "a.php"),
                node("function:pas", "pas", "b.pas"),
                node("function:js", "js", "c.js"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, kind: EdgeKind, lang: Language| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line: 1,
            col: 0,
            candidates: None,
            file_path: String::new(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None,
        };
        let php = |name: &str, kind| mk("function:php", name, kind, Language::Php);
        let pas = |name: &str| mk("function:pas", name, EdgeKind::Calls, Language::Pascal);
        let js = |name: &str, kind| mk("function:js", name, kind, Language::JavaScript);
        let mut function_ref = js("util.helper", EdgeKind::References);
        function_ref.is_function_ref = true;
        store
            .insert_unresolved_refs(&[
                php("\\HELPER", EdgeKind::Calls),
                php("\\helperx", EdgeKind::Calls),
                php("Helper", EdgeKind::Calls),
                php("F\\FirstName.make", EdgeKind::Calls),
                php("F\\Other.helper", EdgeKind::Calls),
                php("F\\Other.other", EdgeKind::Calls),
                php("F\\FirstName.make", EdgeKind::References),
                pas("HELPER"),
                pas("Unit.Helper"),
                js("\\HELPER", EdgeKind::Calls),
                js("HELPER", EdgeKind::Calls),
                js("a.helper", EdgeKind::Calls),
                js("b.helper", EdgeKind::Calls),
                js("c.helper", EdgeKind::Calls),
                function_ref,
                js("./lib/helper.js", EdgeKind::Imports),
                js("mod:make/2", EdgeKind::Calls),
                js("x.make", EdgeKind::Calls),
                js("helper", EdgeKind::Calls),
            ])
            .unwrap();
        let folded_languages = [Language::Php, Language::Pascal, Language::Cfml];
        let ids = |refs: Vec<UnresolvedRef>| -> Vec<i64> {
            refs.into_iter()
                .map(|reference| reference.id.unwrap())
                .collect()
        };
        let four = |names: &[String], ceiling: usize| -> Vec<i64> {
            let rooted: Vec<String> = names.iter().map(|name| format!("\\{name}")).collect();
            let wanted: HashSet<&str> = names.iter().map(String::as_str).collect();
            let mut out = BTreeSet::new();
            out.extend(ids(store
                .unresolved_refs_by_name_tails(names, ceiling)
                .unwrap()));
            out.extend(ids(store
                .unresolved_refs_by_folded_names(&[Language::Php], &rooted)
                .unwrap()));
            out.extend(ids(store
                .unresolved_refs_by_folded_names(&folded_languages, names)
                .unwrap()));
            if !names.is_empty() {
                out.extend(ids(store
                    .unresolved_php_calls_through_qualified_classes()
                    .unwrap()
                    .into_iter()
                    .filter(|reference| {
                        reference
                            .reference_name
                            .rsplit_once('.')
                            .is_some_and(|(class, member)| {
                                wanted.contains(member)
                                    || class
                                        .rsplit('\\')
                                        .next()
                                        .is_some_and(|class| wanted.contains(class))
                            })
                    })
                    .collect()));
            }
            out.into_iter().collect()
        };
        let one = |names: &[String], ceiling: usize| -> Vec<String> {
            store
                .unresolved_refs_retried_by_names(names, ceiling, &folded_languages)
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).to_string()).collect() };
        for list in [
            &["helper"][..],
            &["Helper"],
            &["make"],
            &["FirstName"],
            &["helper", "make"],
            &["Other"],
            &["nothing"],
            &[],
        ] {
            for ceiling in [1, 3, 500] {
                let names = names(list);
                let read = store
                    .unresolved_refs_retried_by_names(&names, ceiling, &folded_languages)
                    .unwrap();
                assert_eq!(ids(read), four(&names, ceiling), "{list:?} at {ceiling}");
            }
        }
        // Not vacuous: each lane reads its own rows.
        assert_eq!(
            one(&names(&["helper"]), 500),
            [
                "\\HELPER",
                "Helper",
                "F\\Other.helper",
                "HELPER",
                "a.helper",
                "b.helper",
                "c.helper",
                "util.helper",
                "./lib/helper.js",
            ]
        );
        // Six qualified references share the tail `helper`: past a ceiling of
        // three the tail lane reads none of them, the PHP class lane still
        // its own. A tail matches in its own case only.
        assert_eq!(
            one(&names(&["helper"]), 3),
            ["\\HELPER", "Helper", "F\\Other.helper", "HELPER"]
        );
        assert_eq!(
            one(&names(&["Helper"]), 500),
            ["\\HELPER", "Helper", "HELPER", "Unit.Helper"]
        );
        assert_eq!(
            one(&names(&["make"]), 500),
            [
                "F\\FirstName.make",
                "F\\FirstName.make",
                "mod:make/2",
                "x.make"
            ]
        );
        assert_eq!(one(&names(&["FirstName"]), 500), ["F\\FirstName.make"]);
    }

    /// C# method-group values through a receiver (`oN.Count`, C#
    /// `function_ref` rows, mostly property reads) are counted against the
    /// tail ceiling apart from every other row: past it they wake none of
    /// themselves, and they never push the calls of the tail, in C# or in
    /// another language, past it.
    #[test]
    fn csharp_method_group_values_count_against_the_tail_ceiling_apart() {
        let mut store = store("csharp-value-tail");
        let mut go = node("function:go", "go", "w.go");
        go.language = Language::Go;
        let mut cs = node("function:cs", "cs", "n.cs");
        cs.language = Language::CSharp;
        store.upsert_nodes(&[go, cs]).unwrap();
        let mk =
            |from: &str, name: String, language: Language, is_function_ref: bool| UnresolvedRef {
                id: None,
                from_node_id: from.to_string(),
                reference_name: name,
                reference_kind: if is_function_ref {
                    EdgeKind::References
                } else {
                    EdgeKind::Calls
                },
                line: 1,
                col: 0,
                candidates: None,
                file_path: String::new(),
                language,
                is_function_ref,
                reference_subkind: None,
            };
        let mut rows = vec![
            mk("function:go", "w.Count".to_string(), Language::Go, false),
            mk(
                "function:cs",
                "x.Count".to_string(),
                Language::CSharp,
                false,
            ),
        ];
        for index in 0..501 {
            rows.push(mk(
                "function:cs",
                format!("o{index}.Count"),
                Language::CSharp,
                true,
            ));
        }
        store.insert_unresolved_refs(&rows).unwrap();
        let names = vec!["Count".to_string()];
        let retried = |ceiling: usize| -> Vec<String> {
            store
                .unresolved_refs_retried_by_names(&names, ceiling, &[])
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        let by_tails = |ceiling: usize| -> Vec<String> {
            store
                .unresolved_refs_by_name_tails(&names, ceiling)
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        // The two calls share one tail, Go's and C#'s alike, as before; the
        // 501 values are past the ceiling on their own.
        assert_eq!(retried(500), ["w.Count", "x.Count"]);
        assert_eq!(by_tails(500), ["w.Count", "x.Count"]);
        assert!(retried(1).is_empty());
        assert!(by_tails(1).is_empty());
        assert_eq!(retried(2), ["w.Count", "x.Count"]);
        // At 501 the values wake too.
        assert_eq!(retried(501).len(), 503);
        assert_eq!(by_tails(501).len(), 503);
    }

    /// A JS/TS call on an element of a field (`this.items[].save`) or on a
    /// constructed object (`new Item().save`) wakes by its tail past the
    /// ceiling, and the calls it shares the tail with count without it: the
    /// bare name such a call was recorded under before woke it with no
    /// ceiling. A name that is neither shape, or such a shape outside the JS
    /// family, counts as before.
    #[test]
    fn js_element_and_constructed_receiver_calls_wake_past_the_tail_ceiling() {
        let mut store = store("js-shape-tail");
        let mut ts = node("method:ts", "first", "Holder::first");
        ts.language = Language::TypeScript;
        let mut py = node("function:py", "py", "py");
        py.language = Language::Python;
        store.upsert_nodes(&[ts, py]).unwrap();
        let mk = |from: &str, name: String, language: Language| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name,
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: String::new(),
            language,
            is_function_ref: false,
            reference_subkind: None,
        };
        let mut rows = vec![
            mk(
                "method:ts",
                "this.items[].save".to_string(),
                Language::TypeScript,
            ),
            mk(
                "method:ts",
                "new Item().save".to_string(),
                Language::TypeScript,
            ),
            mk(
                "method:ts",
                "new ns.Item().save".to_string(),
                Language::TypeScript,
            ),
            mk(
                "function:py",
                "new Item().save".to_string(),
                Language::Python,
            ),
        ];
        for index in 0..500 {
            rows.push(mk(
                "method:ts",
                format!("n{index}.save"),
                Language::TypeScript,
            ));
        }
        store.insert_unresolved_refs(&rows).unwrap();
        let names = vec!["save".to_string()];
        let retried = |ceiling: usize| -> Vec<String> {
            store
                .unresolved_refs_retried_by_names(&names, ceiling, &[])
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        let by_tails = |ceiling: usize| -> Vec<String> {
            store
                .unresolved_refs_by_name_tails(&names, ceiling)
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        let shapes = ["this.items[].save", "new Item().save", "new ns.Item().save"];
        // 500 plain calls and the Python row, 501 in one bucket: past the
        // ceiling. The three shapes wake on their own.
        assert_eq!(retried(500), shapes);
        assert_eq!(by_tails(500), shapes);
        assert_eq!(retried(1), shapes);
        // At 501 the bucket wakes too, in id order after the shapes.
        assert_eq!(retried(501).len(), 504);
        assert_eq!(by_tails(501).len(), 504);
    }

    /// The path retry reads the language and the site of each row of the
    /// tail lookup with no ceiling whose name is a `::` path its filter
    /// keeps, in id order, whatever the kind or a `/`, an arity or a leading
    /// `::` makes of the tail.
    #[test]
    fn the_path_retry_reads_the_path_rows_of_the_tail_lookup() {
        let mut store = store("path-retry");
        store
            .upsert_nodes(&[node("function:rs", "rs", "src/a.rs")])
            .unwrap();
        let written = [
            ("crate::util::take", EdgeKind::Calls),
            ("Widget::take", EdgeKind::Calls),
            ("x.take", EdgeKind::Calls),
            ("take", EdgeKind::Calls),
            ("::take", EdgeKind::Calls),
            ("crate::a::take/2", EdgeKind::Calls),
            ("crate::lib/take.rs", EdgeKind::References),
            ("crate::lib/give.rs", EdgeKind::Calls),
            ("crate::util::helper", EdgeKind::Imports),
            ("a::b.take", EdgeKind::Calls),
            ("crate::util::take", EdgeKind::References),
            ("crate::util::give", EdgeKind::Calls),
        ];
        // Each row on a line of its own, which tells a site's row.
        let refs: Vec<UnresolvedRef> = written
            .iter()
            .zip(1..)
            .map(|(&(name, kind), line)| UnresolvedRef {
                id: None,
                from_node_id: "function:rs".to_string(),
                reference_name: name.to_string(),
                reference_kind: kind,
                line,
                col: 4,
                candidates: None,
                file_path: "src/a.rs".to_string(),
                language: Language::Rust,
                is_function_ref: false,
                reference_subkind: None,
            })
            .collect();
        store.insert_unresolved_refs(&refs).unwrap();
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).to_string()).collect() };
        let lower_owner = |name: &str| {
            let segs: Vec<&str> = name.trim_start_matches("::").split("::").collect();
            segs.len() >= 2
                && segs[segs.len() - 2]
                    .chars()
                    .next()
                    .is_some_and(|first| !first.is_ascii_uppercase())
        };
        let read =
            |list: &[&str], keep: &dyn Fn(&str) -> bool| -> Vec<(Language, FileReferenceSite)> {
                store
                    .unresolved_path_ref_sites_by_name_tails(&names(list), keep)
                    .unwrap()
            };
        let read_names = |list: &[&str], keep: &dyn Fn(&str) -> bool| -> Vec<&str> {
            read(list, keep)
                .into_iter()
                .map(|(_, site)| written[site.site.unwrap().line as usize - 1].0)
                .collect()
        };
        for list in [
            &["take"][..],
            &["give"],
            &["helper", "take"],
            &["b.take"],
            &["give.rs"],
            &["rs"],
            &["nothing"],
            &[],
        ] {
            let any = |_: &str| true;
            let keeps: [&dyn Fn(&str) -> bool; 2] = [&any, &lower_owner];
            for keep in keeps {
                let tails: Vec<(Language, FileReferenceSite)> = store
                    .unresolved_refs_by_name_tails(&names(list), usize::MAX)
                    .unwrap()
                    .into_iter()
                    .filter(|reference| {
                        reference.reference_name.contains("::") && keep(&reference.reference_name)
                    })
                    .map(|reference| {
                        (
                            reference.language,
                            FileReferenceSite {
                                file_path: reference.file_path,
                                site: Some(ReferenceSite {
                                    from_node_id: reference.from_node_id,
                                    line: reference.line,
                                    col: reference.col,
                                }),
                            },
                        )
                    })
                    .collect();
                assert_eq!(read(list, keep), tails, "{list:?}");
            }
        }
        // Not vacuous: a kind, a `/` and an arity each tell the tail.
        assert_eq!(
            read_names(&["take"], &lower_owner),
            [
                "crate::util::take",
                "crate::a::take/2",
                "crate::lib/take.rs",
                "a::b.take",
                "crate::util::take"
            ]
        );
        assert_eq!(read_names(&["take"], &|_| true)[1], "Widget::take");
        assert_eq!(read_names(&["give"], &|_| true), ["crate::util::give"]);
        assert_eq!(read_names(&["rs"], &|_| true), ["crate::lib/give.rs"]);
        assert_eq!(
            read(&["give"], &|_| true),
            [(
                Language::Rust,
                FileReferenceSite {
                    file_path: "src/a.rs".to_string(),
                    site: Some(ReferenceSite {
                        from_node_id: "function:rs".to_string(),
                        line: 12,
                        col: 4,
                    }),
                }
            )]
        );
    }

    /// The rows at sites are read site by site in site order, each site's
    /// in id order, though several sites share a source and rows of other
    /// sites and sources are written between theirs.
    #[test]
    fn rows_at_sites_sharing_a_source_come_in_site_then_id_order() {
        let mut store = store("sites-by-source");
        store
            .upsert_nodes(&[
                node("function:a", "a", "src/a.rs"),
                node("function:b", "b", "src/b.rs"),
            ])
            .unwrap();
        let row = |name: &str, source: &str, line: i64, col: i64| UnresolvedRef {
            id: None,
            from_node_id: source.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col,
            candidates: None,
            file_path: format!("src/{}.rs", &source["function:".len()..]),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                row("a1", "function:a", 5, 1),
                row("b1", "function:b", 2, 2),
                row("a2", "function:a", 3, 2),
                row("a3", "function:a", 5, 1),
                row("b2", "function:b", 1, 1),
                row("a4", "function:a", 3, 2),
                row("b3", "function:b", 2, 2),
                row("a5", "function:a", 7, 0),
                row("a6", "function:a", 3, 9),
            ])
            .unwrap();
        let site = |source: &str, line: i64, col: i64| ReferenceSite {
            from_node_id: source.to_string(),
            line,
            col,
        };
        let read = store
            .unresolved_refs_by_sites(&[
                site("function:a", 5, 1),
                site("function:a", 3, 2),
                site("function:b", 2, 2),
                site("function:b", 1, 1),
                site("function:a", 9, 9),
                site("function:a", 3, 2),
            ])
            .unwrap();
        assert_eq!(
            read.iter()
                .map(|reference| reference.reference_name.as_str())
                .collect::<Vec<_>>(),
            ["a2", "a4", "a1", "a3", "b2", "b1", "b3"]
        );
        let ids: Vec<i64> = read.iter().map(|reference| reference.id.unwrap()).collect();
        assert!(
            ids[0] < ids[1] && ids[2] < ids[3] && ids[5] < ids[6],
            "{ids:?}"
        );
        assert_eq!(read[4], {
            let mut b2 = row("b2", "function:b", 1, 1);
            b2.id = Some(ids[4]);
            b2
        });
    }

    /// The site lookup by tails reads the language and the site of each row
    /// the tail lookup with no ceiling reads, in id order, whatever the
    /// kind, a `/`, an arity or a `::` makes of the tail.
    #[test]
    fn the_site_lookup_by_tails_reads_the_rows_of_the_tail_lookup() {
        let mut store = store("site-tails");
        store
            .upsert_nodes(&[
                node("function:rs", "rs", "src/a.rs"),
                node("method:cs", "cs", "src/A.cs"),
            ])
            .unwrap();
        let written = [
            ("crate::util::take", EdgeKind::Calls, Language::Rust),
            ("x.take", EdgeKind::Calls, Language::Rust),
            ("take", EdgeKind::Calls, Language::Rust),
            ("crate::a::take/2", EdgeKind::Calls, Language::Rust),
            ("crate::lib/take.rs", EdgeKind::References, Language::Rust),
            ("./lib/take.js", EdgeKind::Imports, Language::Rust),
            ("a.b/take", EdgeKind::Calls, Language::Rust),
            ("worker.Run", EdgeKind::References, Language::CSharp),
            ("_maybe.Run", EdgeKind::Calls, Language::CSharp),
            ("this.Run", EdgeKind::Calls, Language::CSharp),
            ("Make().Run", EdgeKind::Calls, Language::CSharp),
            ("Run", EdgeKind::Calls, Language::CSharp),
            ("w.Count", EdgeKind::References, Language::CSharp),
            ("a.b.take", EdgeKind::Calls, Language::CSharp),
        ];
        let refs: Vec<UnresolvedRef> = written
            .iter()
            .zip(1..)
            .map(|(&(name, kind, language), line)| UnresolvedRef {
                id: None,
                from_node_id: if language == Language::CSharp {
                    "method:cs".to_string()
                } else {
                    "function:rs".to_string()
                },
                reference_name: name.to_string(),
                reference_kind: kind,
                line,
                col: 4,
                candidates: None,
                file_path: if language == Language::CSharp {
                    "src/A.cs".to_string()
                } else {
                    "src/a.rs".to_string()
                },
                language,
                is_function_ref: kind == EdgeKind::References && language == Language::CSharp,
                reference_subkind: None,
            })
            .collect();
        store.insert_unresolved_refs(&refs).unwrap();
        let names =
            |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).to_string()).collect() };
        let read = |list: &[&str]| {
            store
                .unresolved_ref_sites_by_name_tails(&names(list), &[])
                .unwrap()
        };
        for list in [
            &["take"][..],
            &["Run"],
            &["Run", "Count", "take"],
            &["b.take"],
            &["take.rs", "rs", "js"],
            &["nothing"],
            &[],
        ] {
            let tails: Vec<(Language, FileReferenceSite)> = store
                .unresolved_refs_by_name_tails(&names(list), usize::MAX)
                .unwrap()
                .into_iter()
                .map(|reference| {
                    (
                        reference.language,
                        FileReferenceSite {
                            file_path: reference.file_path,
                            site: Some(ReferenceSite {
                                from_node_id: reference.from_node_id,
                                line: reference.line,
                                col: reference.col,
                            }),
                        },
                    )
                })
                .collect();
            assert_eq!(read(list), tails, "{list:?}");
        }
        // Not vacuous: the rows of a tail, of every kind and language.
        let lines = |list: &[&str]| -> Vec<i64> {
            read(list)
                .into_iter()
                .map(|(_, site)| site.site.unwrap().line)
                .collect()
        };
        assert_eq!(lines(&["take"]), [1, 2, 4, 5, 6, 14]);
        assert_eq!(lines(&["Run"]), [8, 9, 10, 11]);
        // A value name reads the function values of its tail alone.
        let values = |list: &[&str], value_list: &[&str]| -> Vec<i64> {
            store
                .unresolved_ref_sites_by_name_tails(&names(list), &names(value_list))
                .unwrap()
                .into_iter()
                .map(|(_, site)| site.site.unwrap().line)
                .collect()
        };
        assert_eq!(values(&[], &["Run", "Count"]), [8, 13]);
        assert_eq!(values(&["take"], &["Run"]), [1, 2, 4, 5, 6, 8, 14]);
        assert_eq!(values(&["Run"], &["Run"]), [8, 9, 10, 11]);
    }

    /// The calls through an imported value a gained method may move: an
    /// edge import resolution made into a constant or variable of another
    /// file whose reference at the site ends in a gained name. An edge of
    /// another resolution, into a function, into the caller's own file, of
    /// another tail or with no reference at its site is none.
    #[test]
    fn the_imported_value_calls_of_a_gained_tail_are_their_edges_into_values() {
        let mut store = store("imported-value-calls");
        let mut value = node("constant:v", "v", "src/value.ts");
        value.kind = NodeKind::Constant;
        let mut local = node("variable:w", "w", "src/use.ts");
        local.kind = NodeKind::Variable;
        store
            .upsert_nodes(&[
                value,
                local,
                node("function:f", "f", "src/value.ts"),
                node("function:use", "use", "src/use.ts"),
            ])
            .unwrap();
        // (reference, target, resolvedBy, line)
        let written = [
            ("v.run", "constant:v", "import", 1),
            ("v.other", "constant:v", "import", 2),
            ("v.run", "constant:v", "exact-match", 3),
            ("f.run", "function:f", "import", 4),
            ("w.run", "variable:w", "import", 5),
            ("v.a.run", "constant:v", "import", 6),
        ];
        let refs: Vec<UnresolvedRef> = written
            .iter()
            .map(|&(name, _, _, line)| UnresolvedRef {
                id: None,
                from_node_id: "function:use".to_string(),
                reference_name: name.to_string(),
                reference_kind: EdgeKind::Calls,
                line,
                col: 4,
                candidates: None,
                file_path: "src/use.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            })
            .collect();
        store.insert_unresolved_refs(&refs).unwrap();
        let ids: Vec<i64> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .filter_map(|row| row.id)
            .collect();
        store.delete_resolved_unresolved_refs(&ids).unwrap();
        let mut edges: Vec<Edge> = written
            .iter()
            .map(|&(_, target, by, line)| Edge {
                id: None,
                source: "function:use".to_string(),
                target: target.to_string(),
                kind: EdgeKind::Calls,
                metadata: Some(serde_json::json!({ "confidence": 0.9, "resolvedBy": by })),
                line: Some(line),
                col: Some(4),
                provenance: None,
            })
            .collect();
        // An edge with no reference at its site.
        edges.push(Edge {
            line: Some(7),
            ..edges[0].clone()
        });
        store.insert_edges(&edges).unwrap();
        let lines = |list: &[&str]| -> Vec<i64> {
            let names: Vec<String> = list.iter().map(|n| (*n).to_string()).collect();
            store
                .imported_value_call_sites_by_name_tails(&names)
                .unwrap()
                .into_iter()
                .map(|found| {
                    assert_eq!(found.file_path, "src/use.ts");
                    found.site.unwrap().line
                })
                .collect()
        };
        assert_eq!(lines(&["run"]), [1, 6]);
        assert_eq!(lines(&["other", "run"]), [1, 2, 6]);
        assert_eq!(lines(&["nothing"]), Vec::<i64>::new());
        assert_eq!(lines(&[]), Vec::<i64>::new());
    }

    /// The one-symbol answer's tail lookup reads the rows the two retry
    /// lookups read for one name, `unresolved_refs_by_names` and
    /// `unresolved_refs_by_name_tails` with no ceiling, plus a reference
    /// written as a path with neither `.` nor `:`, which the tails scan
    /// skips and whose tail (a file stem) is the name too: every row whose
    /// `reference_name_tail`, or whole name, is the name. It leaves out the
    /// excluded kinds, orders by file, line, column and id, and counts what
    /// its limit cuts.
    #[test]
    fn the_tail_lookup_reads_every_reference_ending_in_a_name() {
        let mut store = store("tail-lookup");
        store
            .upsert_nodes(&[
                node("function:a", "a", "a.ts"),
                node("function:b", "b", "b.erl"),
            ])
            .unwrap();
        let mk = |from: &str, file: &str, name: &str, kind: EdgeKind, line: i64, col: i64| {
            UnresolvedRef {
                id: None,
                from_node_id: from.to_string(),
                reference_name: name.to_string(),
                reference_kind: kind,
                line,
                col,
                candidates: None,
                file_path: file.to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            }
        };
        let a = |name: &str, kind, line, col| mk("function:a", "a.ts", name, kind, line, col);
        let b = |name: &str, kind, line, col| mk("function:b", "b.erl", name, kind, line, col);
        store
            .insert_unresolved_refs(&[
                b("mod:helper/2", EdgeKind::Calls, 3, 0),
                a("util.helper", EdgeKind::Calls, 9, 4),
                a("helper", EdgeKind::Calls, 2, 0),
                a("x.helpers", EdgeKind::Calls, 1, 0),
                a("helper.other", EdgeKind::Calls, 1, 0),
                a("./lib/helper.js", EdgeKind::Imports, 1, 0),
                a("lib/helper", EdgeKind::References, 4, 0),
                a("a::b::helper", EdgeKind::Calls, 9, 1),
                a("y.helper", EdgeKind::References, 9, 1),
                a("Helper", EdgeKind::Calls, 5, 0),
                a("unrelated", EdgeKind::Calls, 6, 0),
            ])
            .unwrap();
        let names = |refs: &[UnresolvedRef]| -> Vec<String> {
            refs.iter().map(|r| r.reference_name.clone()).collect()
        };
        let (all, total) = store
            .unresolved_refs_by_name_tail("helper", &[], usize::MAX)
            .unwrap();
        assert_eq!(total, all.len());
        assert_eq!(
            names(&all),
            [
                "./lib/helper.js",
                "helper",
                "lib/helper",
                "a::b::helper",
                "y.helper",
                "util.helper",
                "mod:helper/2",
            ]
        );
        // The two retry lookups' rows, and the path-only name besides.
        let wanted = ["helper".to_string()];
        let mut union: BTreeSet<i64> = store
            .unresolved_refs_by_names(&wanted)
            .unwrap()
            .iter()
            .chain(
                &store
                    .unresolved_refs_by_name_tails(&wanted, usize::MAX)
                    .unwrap(),
            )
            .map(|r| r.id.unwrap())
            .collect();
        let path_only: Vec<UnresolvedRef> = all
            .iter()
            .filter(|r| r.reference_name.contains('/') && !r.reference_name.contains(['.', ':']))
            .cloned()
            .collect();
        assert_eq!(names(&path_only), ["lib/helper"]);
        union.extend(path_only.iter().map(|r| r.id.unwrap()));
        assert_eq!(
            all.iter().map(|r| r.id.unwrap()).collect::<BTreeSet<_>>(),
            union
        );
        // Every row read whole matches what the table holds.
        for reference in &all {
            let id = reference.id.unwrap();
            let stored: UnresolvedRef = store
                .conn
                .query_row(
                    "SELECT * FROM unresolved_refs WHERE id = ?1",
                    [id],
                    row_to_unresolved_ref,
                )
                .unwrap();
            assert_eq!(&stored, reference);
        }

        let (cut, total) = store
            .unresolved_refs_by_name_tail("helper", &[EdgeKind::Imports], 3)
            .unwrap();
        assert_eq!(total, 6, "the import is left out of the count too");
        assert_eq!(names(&cut), ["helper", "lib/helper", "a::b::helper"]);
        let (none, zero) = store
            .unresolved_refs_by_name_tail("helper", &[], 0)
            .unwrap();
        assert!(none.is_empty());
        assert_eq!(zero, 7);
        assert_eq!(
            store.unresolved_refs_by_name_tail("", &[], 10).unwrap(),
            (Vec::new(), 0)
        );
        assert_eq!(
            store
                .unresolved_refs_by_name_tail("missing", &[], 10)
                .unwrap(),
            (Vec::new(), 0)
        );
    }

    /// The tail lookup's scan reads the covering name index alone: SQLite
    /// never visits the table for a name that does not hold the one asked
    /// for.
    #[test]
    fn the_tail_lookup_scans_the_covering_name_index() {
        let store = store("tail-lookup-plan");
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {UNRESOLVED_NAMES_HOLDING}"))
            .unwrap()
            .query_map(["helper"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            plan,
            ["SCAN unresolved_refs USING COVERING INDEX idx_unresolved_name"]
        );
    }

    #[test]
    fn unresolved_refs_of_a_language_are_found_by_their_member() {
        let mut store = store("by-members");
        store
            .upsert_nodes(&[
                node("function:src1", "src1", "a.php"),
                node("function:src2", "src2", "b.rb"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, file: &str, lang: Language| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                mk("function:src1", "page.save", "a.php", Language::Php),
                mk("function:src1", "this.repo.save", "a.php", Language::Php),
                mk("function:src1", "page.saveAll", "a.php", Language::Php),
                mk("function:src1", "save", "a.php", Language::Php),
                mk("function:src1", "x.a_b", "a.php", Language::Php),
                mk("function:src1", "x.a*b", "a.php", Language::Php),
                mk("function:src2", "page.save", "b.rb", Language::Ruby),
            ])
            .unwrap();
        // The one-pass form reads the same rows, in the same order.
        let names = |members: &[&str]| -> Vec<String> {
            let members: Vec<String> = members.iter().map(|m| (*m).to_string()).collect();
            let found: Vec<UnresolvedRef> = store
                .unresolved_refs_of_language_by_members(Language::Php, &members)
                .unwrap();
            let set: HashSet<String> = members.iter().cloned().collect();
            let scanned = store
                .unresolved_refs_of_language_by_member_set(Language::Php, &set)
                .unwrap();
            assert_eq!(found, scanned, "{members:?}");
            // Grouped by file and name, both forms count the same rows, and
            // each group's rows are those rows of the file and the name.
            let groups = store
                .unresolved_ref_groups_of_language_by_members(Language::Php, &members)
                .unwrap();
            assert_eq!(
                groups,
                store
                    .unresolved_ref_groups_of_language_by_member_set(Language::Php, &set)
                    .unwrap(),
                "{members:?}"
            );
            // A file's rows of its groups' names, read once, hold each
            // group's rows, in id order; one name's are that group's.
            let mut by_file: BTreeMap<&str, Vec<&UnresolvedRefGroup>> = BTreeMap::new();
            for group in &groups {
                by_file
                    .entry(group.file_path.as_str())
                    .or_default()
                    .push(group);
            }
            let mut regrouped: Vec<UnresolvedRef> = Vec::new();
            for (file, groups) in by_file {
                let kept: HashSet<&str> = groups
                    .iter()
                    .map(|group| group.reference_name.as_str())
                    .collect();
                let rows = store
                    .unresolved_refs_of_language_in_file(Language::Php, file, |name| {
                        kept.contains(name)
                    })
                    .unwrap();
                assert!(
                    rows.windows(2).all(|pair| pair[0].id < pair[1].id),
                    "{rows:?}"
                );
                for group in groups {
                    let named = store
                        .unresolved_refs_of_language_in_file(Language::Php, file, |name| {
                            name == group.reference_name
                        })
                        .unwrap();
                    assert_eq!(named.len(), group.rows, "{group:?}");
                    assert_eq!(
                        named,
                        rows.iter()
                            .filter(|reference| reference.reference_name == group.reference_name)
                            .cloned()
                            .collect::<Vec<_>>(),
                        "{group:?}"
                    );
                }
                regrouped.extend(rows);
            }
            regrouped.sort_by_key(|reference| reference.id);
            assert_eq!(regrouped, found, "{members:?}");
            found
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        // The member after the last `.`, whole: not a bare name, not a longer
        // member, not another language's.
        assert_eq!(names(&["save"]), ["page.save", "this.repo.save"]);
        // GLOB's own characters match only themselves.
        assert_eq!(names(&["a*b"]), ["x.a*b"]);
        assert_eq!(
            names(&["a_b", "save"]),
            ["page.save", "this.repo.save", "x.a_b"]
        );
        assert!(names(&[]).is_empty());
        assert!(names(&["repo.save"]).is_empty());
        // A file's rows are its language's only.
        let in_file = |language: Language, file: &str| -> Vec<String> {
            store
                .unresolved_refs_of_language_in_file(language, file, |_| true)
                .unwrap()
                .into_iter()
                .map(|reference| reference.reference_name)
                .collect()
        };
        assert!(in_file(Language::Php, "b.rb").is_empty());
        assert_eq!(in_file(Language::Ruby, "b.rb"), ["page.save"]);
        assert_eq!(in_file(Language::Php, "a.php").len(), 6);
    }

    /// A file's stored references through several names come from one read
    /// of the file's references, however many names: the sites of the
    /// references of both tables, of every kind but `imports`, whose name
    /// starts with one of the names and a `.`, as each name's own prefix
    /// query reads them.
    #[test]
    fn a_files_references_through_names_are_read_once_for_all_the_names() {
        let mut store = store("through-names");
        store
            .upsert_nodes(&[
                node("function:a", "a", "a.go"),
                node("function:b", "b", "b.go"),
            ])
            .unwrap();
        let mk = |from: &str, name: &str, kind: EdgeKind, line: i64, file: &str| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line,
            col: 1,
            candidates: None,
            file_path: file.to_string(),
            language: Language::Go,
            is_function_ref: false,
            reference_subkind: None,
        };
        let mut refs: Vec<UnresolvedRef> = (0..40)
            .map(|i| mk("function:a", &format!("v{i}.M"), EdgeKind::Calls, i, "a.go"))
            .collect();
        for (line, name, kind) in [
            (100, "v1.x.y", EdgeKind::Calls),
            (101, "v10x.M", EdgeKind::Calls),
            (102, "w.v1.M", EdgeKind::Calls),
            (103, "v1", EdgeKind::References),
            (104, "ü.M", EdgeKind::Calls),
            (105, "v2.M", EdgeKind::Imports),
            (106, ".M", EdgeKind::Calls),
            (107, "w.x", EdgeKind::References),
        ] {
            refs.push(mk("function:a", name, kind, line, "a.go"));
        }
        refs.push(mk("function:b", "v1.M", EdgeKind::Calls, 1, "b.go"));
        store.insert_unresolved_refs(&refs).unwrap();
        // Every other row moves into `resolved_refs`; one site keeps a row
        // in each table.
        let moved: Vec<i64> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .filter_map(|reference| reference.id)
            .filter(|id| id % 2 == 0)
            .collect();
        store.delete_resolved_unresolved_refs(&moved).unwrap();
        // An import left in each table: `v2.M` moved, `v3.M` stays.
        store
            .insert_unresolved_refs(&[
                mk("function:a", "v1.M", EdgeKind::Calls, 1, "a.go"),
                mk("function:a", "v3.M", EdgeKind::Imports, 108, "a.go"),
            ])
            .unwrap();
        assert!(
            store
                .all_unresolved_refs()
                .unwrap()
                .iter()
                .any(|reference| reference.reference_name == "v3.M")
        );
        let resolved_imports: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM resolved_refs WHERE reference_name = 'v2.M'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(resolved_imports, 1);
        let by_prefix = |names: &BTreeSet<String>| -> Vec<ReferenceSite> {
            let mut stmt = store
                .conn
                .prepare(
                    "SELECT from_node_id, line, col FROM resolved_refs \
                     WHERE file_path = ?1 AND reference_kind != 'imports' \
                       AND substr(reference_name, 1, ?3) = ?2 \
                     UNION SELECT from_node_id, line, col FROM unresolved_refs \
                     WHERE file_path = ?1 AND reference_kind != 'imports' \
                       AND substr(reference_name, 1, ?3) = ?2",
                )
                .unwrap();
            let mut out = BTreeSet::new();
            for name in names {
                let prefix = format!("{name}.");
                let width = i64::try_from(prefix.chars().count()).unwrap();
                for site in stmt
                    .query_map(params!["a.go", prefix, width], |row| {
                        Ok(ReferenceSite {
                            from_node_id: row.get(0)?,
                            line: row.get(1)?,
                            col: row.get(2)?,
                        })
                    })
                    .unwrap()
                {
                    out.insert(site.unwrap());
                }
            }
            out.into_iter().collect()
        };
        let names = |names: &[&str]| -> BTreeSet<String> {
            names.iter().map(|name| (*name).to_string()).collect()
        };
        let all: BTreeSet<String> = (0..40).map(|i| format!("v{i}")).collect();
        for names in [
            names(&["v1"]),
            names(&["v1", "v10x"]),
            names(&["v1.x", "w"]),
            names(&["ü", ""]),
            names(&["v2", "v1.x.y", "x"]),
            names(&["v2", "v3"]),
            names(&[]),
            all.clone(),
        ] {
            assert_eq!(
                store.stored_refs_through_names("a.go", &names).unwrap(),
                by_prefix(&names),
                "{names:?}"
            );
        }
        // Each `vI.M`, the site of `v1.M` in both tables once, and `v1.x.y`.
        assert_eq!(
            store.stored_refs_through_names("a.go", &all).unwrap().len(),
            41
        );
        THROUGH_NAMES_READS.with(|reads| reads.set(0));
        store.stored_refs_through_names("a.go", &all).unwrap();
        let reads = THROUGH_NAMES_READS.with(|reads| reads.replace(0));
        assert_eq!(
            reads, 1,
            "{reads} reads of one file's references for 40 names"
        );
    }

    #[test]
    fn a_files_unresolved_refs_are_read_through_the_file_index_in_id_order() {
        let store = store("in-file-plan");
        let plan: Vec<String> = store
            .conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                unresolved_refs_of_language_in_file_sql()
            ))
            .unwrap()
            .query_map(["a.go", "go"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            plan,
            ["SEARCH unresolved_refs USING INDEX idx_unresolved_file_path (file_path=?)"]
        );
    }

    #[test]
    fn function_ref_flag_round_trips_through_unresolved_refs() {
        let mut store = store("fn-ref");
        store
            .upsert_nodes(&[node("function:src", "src", "a.rs")])
            .unwrap();
        let unresolved = UnresolvedRef {
            id: None,
            from_node_id: "function:src".to_string(),
            reference_name: "callback".to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: true,
            reference_subkind: Some(ReferenceSubkind::Autoload),
        };
        store
            .insert_unresolved_refs(std::slice::from_ref(&unresolved))
            .unwrap();
        let read = store.all_unresolved_refs().unwrap();
        assert_eq!(read.len(), 1);
        assert!(read[0].is_function_ref);
        assert_eq!(read[0].reference_kind, EdgeKind::References);
        assert_eq!(read[0].reference_subkind, Some(ReferenceSubkind::Autoload));
    }

    #[test]
    fn insert_unresolved_refs_empty_is_noop() {
        let mut store = store("unresolved-empty");
        store.insert_unresolved_refs(&[]).unwrap();
        assert_eq!(store.unresolved_refs_count().unwrap(), 0);
    }

    /// The rows made from the listed nodes, every one of them, past a chunk
    /// boundary and with an id listed twice, and none made from another node.
    /// The ids sort in the order they are made, so the last one falls in the
    /// second chunk.
    #[test]
    fn unresolved_refs_from_nodes_reads_only_the_listed_nodes_rows() {
        let mut store = store("unresolved-from-nodes");
        let ids: Vec<String> = (0..SQLITE_PARAM_CHUNK_SIZE + 2)
            .map(|i| format!("function:f{i:04}"))
            .collect();
        let mut nodes: Vec<Node> = ids.iter().map(|id| node(id, id, "a.rs")).collect();
        nodes.push(node("function:other", "other", "a.rs"));
        store.upsert_nodes(&nodes).unwrap();
        let mk = |from: &str, name: &str| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        let last = &ids[SQLITE_PARAM_CHUNK_SIZE + 1];
        store
            .insert_unresolved_refs(&[
                mk(&ids[0], "first"),
                mk(&ids[0], "second"),
                mk(last, "past_the_chunk"),
                mk("function:other", "not_listed"),
            ])
            .unwrap();

        assert!(store.unresolved_refs_from_nodes(&[]).unwrap().is_empty());
        let mut listed = ids.clone();
        listed.push(ids[0].clone());
        let mut read: Vec<(String, String)> = store
            .unresolved_refs_from_nodes(&listed)
            .unwrap()
            .into_iter()
            .map(|r| (r.from_node_id, r.reference_name))
            .collect();
        read.sort();
        assert_eq!(
            read,
            [
                (ids[0].clone(), "first".to_string()),
                (ids[0].clone(), "second".to_string()),
                (last.clone(), "past_the_chunk".to_string()),
            ]
        );
    }

    /// Two sibling call sites — SAME `from_node_id`, SAME `reference_name`, SAME
    /// `reference_kind`, differing only in `line` — must be independently
    /// deletable. The old `(from,name,kind)` key could not tell them apart and,
    /// carrying no `LIMIT`, removed both when one resolved (#1269/#1270).
    #[test]
    fn delete_resolved_refs_by_row_id_removes_only_the_named_row() {
        let mut store = store("delete-resolved-siblings");
        store
            .upsert_nodes(&[node("function:src", "src", "a.rs")])
            .unwrap();
        let mk = |name: &str, line: i64| UnresolvedRef {
            id: None,
            from_node_id: "function:src".to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 0,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[mk("helper", 2), mk("helper", 3), mk("Other", 4)])
            .unwrap();
        assert_eq!(store.unresolved_refs_count().unwrap(), 3);

        store.delete_resolved_unresolved_refs(&[]).unwrap();
        assert_eq!(store.unresolved_refs_count().unwrap(), 3);

        let siblings: Vec<UnresolvedRef> = store
            .all_unresolved_refs()
            .unwrap()
            .into_iter()
            .filter(|r| r.reference_name == "helper")
            .collect();
        assert_eq!(siblings.len(), 2);
        let first = siblings[0].id.unwrap();
        let second = siblings[1].id.unwrap();
        assert_ne!(first, second);

        store.delete_resolved_unresolved_refs(&[first]).unwrap();

        let remaining = store.all_unresolved_refs().unwrap();
        assert_eq!(remaining.len(), 2);
        let survivor = remaining
            .iter()
            .find(|r| r.reference_name == "helper")
            .expect("the sibling `helper` row must survive its twin's deletion");
        assert_eq!(survivor.id, Some(second));
        assert_eq!(survivor.line, siblings[1].line);

        store.delete_resolved_unresolved_refs(&[second]).unwrap();
        assert_eq!(store.unresolved_refs_count().unwrap(), 1);

        store.delete_resolved_unresolved_refs(&[second]).unwrap();
        assert_eq!(store.unresolved_refs_count().unwrap(), 1);
    }

    #[test]
    fn dependency_and_dependent_file_paths_cross_file_only() {
        let mut store = store("file-deps");
        store
            .upsert_nodes(&[
                node("function:caller", "caller", "a.rs"),
                node("function:callee", "callee", "b.rs"),
                node("function:local", "local", "a.rs"),
            ])
            .unwrap();
        store
            .insert_edges(&[
                edge("function:caller", "function:callee", EdgeKind::Calls),
                edge("function:caller", "function:local", EdgeKind::Contains),
            ])
            .unwrap();

        assert_eq!(
            store.dependent_file_paths("b.rs").unwrap(),
            vec!["a.rs".to_string()]
        );
        assert_eq!(
            store.dependency_file_paths("a.rs").unwrap(),
            vec!["b.rs".to_string()]
        );
        assert!(store.dependent_file_paths("a.rs").unwrap().is_empty());
    }

    #[test]
    fn dependent_file_paths_within_process_skips_only_edges_with_a_tier() {
        let mut store = store("file-deps-within-process");
        store
            .upsert_nodes(&[
                node("route:items", "GET /api/items", "server/routes.js"),
                node("function:fetch", "loadItems", "client/api.js"),
                node("function:socket", "onChat", "client/chat.js"),
                node("function:job", "enqueue", "jobs/producer.js"),
                node("function:emit", "emitSaved", "server/events.js"),
                node("function:test", "listsItems", "server/routes.test.js"),
                node("function:local", "listItems", "server/routes.js"),
            ])
            .unwrap();
        let with = |source: &str, metadata: serde_json::Value| Edge {
            metadata: Some(metadata),
            ..edge(source, "route:items", EdgeKind::Calls)
        };
        store
            .insert_edges(&[
                with(
                    "function:fetch",
                    serde_json::json!({"synthesizedBy": "http-client", "channel": "http", "tier": "client→server"}),
                ),
                with(
                    "function:socket",
                    serde_json::json!({"synthesizedBy": "event-bus", "channel": "socket", "tier": "server→client"}),
                ),
                with(
                    "function:job",
                    serde_json::json!({"synthesizedBy": "queue-job", "channel": "queue"}),
                ),
                with(
                    "function:emit",
                    serde_json::json!({"synthesizedBy": "event-bus", "channel": "event"}),
                ),
                edge("function:test", "route:items", EdgeKind::Calls),
                edge("function:local", "route:items", EdgeKind::Calls),
            ])
            .unwrap();

        let mut every = store.dependent_file_paths("server/routes.js").unwrap();
        every.sort();
        assert_eq!(
            every,
            [
                "client/api.js",
                "client/chat.js",
                "jobs/producer.js",
                "server/events.js",
                "server/routes.test.js",
            ]
        );
        let mut within = store
            .dependent_file_paths_within_process("server/routes.js")
            .unwrap();
        within.sort();
        assert_eq!(
            within,
            [
                "jobs/producer.js",
                "server/events.js",
                "server/routes.test.js",
            ],
            "only the edges whose metadata carries a `tier` are skipped"
        );
    }

    #[test]
    fn file_import_pairs_lists_each_cross_file_import_once_in_order() {
        let mut store = store("file-import-pairs");
        store
            .upsert_nodes(&[
                node("file:src/a.ts", "a.ts", "src/a.ts"),
                node("function:a", "a", "src/a.ts"),
                node("function:a2", "a2", "src/a.ts"),
                node("file:src/b.ts", "b.ts", "src/b.ts"),
                node("function:b", "b", "src/b.ts"),
                node("function:c", "c", "src/c.ts"),
                node("function:d", "d", "src/d.ts"),
            ])
            .unwrap();
        let at = |source: &str, target: &str, kind: EdgeKind, line: i64| Edge {
            line: Some(line),
            ..edge(source, target, kind)
        };
        store
            .insert_edges(&[
                // b imports a, twice over and from two of its nodes: one pair.
                at("file:src/b.ts", "file:src/a.ts", EdgeKind::Imports, 1),
                at("file:src/b.ts", "function:a", EdgeKind::Imports, 1),
                at("function:b", "function:a2", EdgeKind::Imports, 2),
                at("file:src/a.ts", "function:b", EdgeKind::Imports, 1),
                // A same-file import is no pair.
                at("function:a", "function:a2", EdgeKind::Imports, 3),
                // Other kinds are not imports.
                at("function:a", "function:c", EdgeKind::Calls, 4),
                at("function:c", "function:a", EdgeKind::References, 1),
                at("function:d", "function:a", EdgeKind::Implements, 1),
                // Nor is an `imports` edge the synthesis stage made.
                Edge {
                    metadata: Some(serde_json::json!({"synthesizedBy": "callback"})),
                    ..at("function:c", "function:b", EdgeKind::Imports, 2)
                },
            ])
            .unwrap();
        assert_eq!(
            store.file_import_pairs().unwrap(),
            [
                ("src/a.ts".to_string(), "src/b.ts".to_string()),
                ("src/b.ts".to_string(), "src/a.ts".to_string()),
            ]
        );
    }

    #[test]
    fn dependent_file_paths_unresolved_matches_godot_subkinds_only() {
        let mut store = store("unresolved-deps");
        store
            .upsert_nodes(&[
                node("godot:scene", "CharacterBase", "scenes/character_base.tscn"),
                node("godot:scene2", "EyeDragon", "scenes/EyeDragon.tscn"),
                node("godot:project", "project", "project.godot"),
                node("function:rust", "user", "src/main.rs"),
            ])
            .unwrap();
        let mk = |from: &str,
                  name: &str,
                  file: &str,
                  lang: Language,
                  subkind: Option<ReferenceSubkind>| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: subkind,
        };
        store
            .insert_unresolved_refs(&[
                mk(
                    "godot:scene",
                    "Scripts/Component/health_component.gd",
                    "scenes/character_base.tscn",
                    Language::GodotScene,
                    Some(ReferenceSubkind::ScriptAttach),
                ),
                mk(
                    "godot:scene2",
                    "res://Scripts/Component/health_component.gd",
                    "scenes/EyeDragon.tscn",
                    Language::GodotScene,
                    Some(ReferenceSubkind::ScriptAttach),
                ),
                mk(
                    "godot:project",
                    "Scripts/Component/health_component.gd",
                    "project.godot",
                    Language::GodotProject,
                    Some(ReferenceSubkind::Autoload),
                ),
                mk(
                    "function:rust",
                    "Scripts/Component/health_component.gd",
                    "src/main.rs",
                    Language::Rust,
                    None,
                ),
            ])
            .unwrap();

        let mut referrers = store
            .dependent_file_paths_unresolved("Scripts/Component/health_component.gd")
            .unwrap();
        referrers.sort();
        referrers.dedup();
        assert_eq!(
            referrers,
            vec![
                "project.godot".to_string(),
                "scenes/EyeDragon.tscn".to_string(),
                "scenes/character_base.tscn".to_string(),
            ],
            "res:// scheme normalized and all Godot subkinds matched; the Rust ref (NULL subkind) excluded"
        );

        assert!(
            store
                .dependent_file_paths_unresolved("Scripts/Component/other.gd")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn dependent_file_paths_unresolved_excludes_gdscript_load_path_and_non_godot() {
        let mut store = store("unresolved-deps-exclude");
        store
            .upsert_nodes(&[
                node("function:gd", "loader", "scripts/loader.gd"),
                node("function:py", "importer", "app/importer.py"),
            ])
            .unwrap();
        let mk = |from: &str, file: &str, lang: Language, subkind: Option<ReferenceSubkind>| {
            UnresolvedRef {
                id: None,
                from_node_id: from.to_string(),
                reference_name: "scripts/target.gd".to_string(),
                reference_kind: EdgeKind::References,
                line: 1,
                col: 0,
                candidates: None,
                file_path: file.to_string(),
                language: lang,
                is_function_ref: false,
                reference_subkind: subkind,
            }
        };
        store
            .insert_unresolved_refs(&[
                mk(
                    "function:gd",
                    "scripts/loader.gd",
                    Language::Gdscript,
                    Some(ReferenceSubkind::GdscriptLoadPath),
                ),
                mk("function:py", "app/importer.py", Language::Python, None),
            ])
            .unwrap();

        assert!(
            store
                .dependent_file_paths_unresolved("scripts/target.gd")
                .unwrap()
                .is_empty(),
            "gdscript_load_path (already an edge) and non-Godot refs must not be returned"
        );
    }

    #[test]
    fn dependent_file_paths_via_import_name_surfaces_res_loaders_only() {
        let mut store = store("import-name-loaders");
        let mut scene_loader = node("import:scene", "res://Scenes/BaseStage.tscn", "loader.gd");
        scene_loader.kind = NodeKind::Import;
        let mut other_loader = node("import:other", "res://Scenes/Other.tscn", "other.gd");
        other_loader.kind = NodeKind::Import;
        let mut bare_import = node("import:bare", "Scenes/BaseStage.tscn", "bare.gd");
        bare_import.kind = NodeKind::Import;
        store
            .upsert_nodes(&[scene_loader, other_loader, bare_import])
            .unwrap();

        let mut referrers = store
            .dependent_file_paths_via_import_name("Scenes/BaseStage.tscn")
            .unwrap();
        referrers.sort();
        assert_eq!(
            referrers,
            vec!["loader.gd".to_string()],
            "only the res://-scheme import node whose name equals the target surfaces its loader"
        );
        assert!(
            store
                .dependent_file_paths_via_import_name("Scenes/Missing.tscn")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn dependent_file_paths_main_scene_surfaces_untagged_project_godot_only() {
        let mut store = store("main-scene-lane");
        store
            .upsert_nodes(&[
                node("godot:project", "project", "project.godot"),
                node("function:rust", "user", "src/main.rs"),
            ])
            .unwrap();
        let mk = |from: &str,
                  name: &str,
                  file: &str,
                  lang: Language,
                  subkind: Option<ReferenceSubkind>| UnresolvedRef {
            id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: subkind,
        };
        store
            .insert_unresolved_refs(&[
                mk(
                    "godot:project",
                    "res://scenes/main_menu.tscn",
                    "project.godot",
                    Language::GodotProject,
                    None,
                ),
                mk(
                    "function:rust",
                    "scenes/main_menu.tscn",
                    "src/main.rs",
                    Language::Rust,
                    None,
                ),
            ])
            .unwrap();

        let referrers = store
            .dependent_file_paths_main_scene("scenes/main_menu.tscn")
            .unwrap();
        assert_eq!(
            referrers,
            vec!["project.godot".to_string()],
            "the untagged main_scene ref surfaces its project.godot origin; the non-Godot None ref is excluded by the origin gate"
        );

        let mut unresolved = store
            .dependent_file_paths_unresolved("scenes/main_menu.tscn")
            .unwrap();
        unresolved.sort();
        assert!(
            unresolved.is_empty(),
            "the 6-subkind allow-list still excludes the untagged main_scene ref (byte-unchanged)"
        );
    }

    #[test]
    fn delete_resolved_edges_and_named_target_sources() {
        let mut store = store("resolved-edges");
        store
            .upsert_nodes(&[
                node("function:caller", "caller", "a.rs"),
                node("function:callee", "callee", "b.rs"),
            ])
            .unwrap();
        store
            .insert_edges(&[
                edge("function:caller", "function:callee", EdgeKind::Calls),
                edge("function:caller", "function:callee", EdgeKind::Contains),
            ])
            .unwrap();

        assert!(
            store
                .source_files_of_edges_to_named_targets(&[])
                .unwrap()
                .is_empty()
        );
        let sources = store
            .source_files_of_edges_to_named_targets(&["callee".to_string()])
            .unwrap();
        assert_eq!(sources, vec!["a.rs".to_string()]);

        let removed = store.delete_resolved_edges_from_file("a.rs").unwrap();
        assert_eq!(removed, 1);
        assert_eq!(store.all_edges().unwrap().len(), 1);
        assert_eq!(store.all_edges().unwrap()[0].kind, EdgeKind::Contains);
    }

    #[test]
    fn whole_file_fallbacks_keep_same_file_value_references() {
        let mut store = store("value-refs-survive");
        store
            .upsert_nodes(&[
                node("function:run", "run", "a.ts"),
                node("constant:limit", "LIMIT_MAX", "a.ts"),
                node("function:callee", "callee", "b.ts"),
            ])
            .unwrap();
        let mut value_ref = edge("function:run", "constant:limit", EdgeKind::References);
        value_ref.metadata = Some(serde_json::json!({ "valueRef": true }));
        value_ref.line = None;
        value_ref.col = None;
        // A resolved `references` edge without the marker still goes.
        let mut resolved_ref = edge("function:run", "function:callee", EdgeKind::References);
        resolved_ref.line = Some(3);
        resolved_ref.col = Some(4);
        store
            .insert_edges(&[
                value_ref.clone(),
                resolved_ref,
                edge("function:run", "function:callee", EdgeKind::Calls),
            ])
            .unwrap();
        assert_eq!(store.delete_resolved_edges_from_file("a.ts").unwrap(), 2);
        let left = store.all_edges().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].target, "constant:limit");

        store
            .insert_edges(&[edge("function:run", "function:callee", EdgeKind::Calls)])
            .unwrap();
        assert_eq!(
            store
                .replace_resolution_state_from_file("a.ts", &[])
                .unwrap(),
            1
        );
        let left = store.all_edges().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].kind, EdgeKind::References);
    }

    #[test]
    fn dependent_ref_narrowing_site_groups_are_read_and_deleted_atomically() {
        let mut store = store("dependent-ref-narrowing-sites");
        store
            .upsert_nodes(&[
                node("function:caller", "caller", "a.rs"),
                node("function:other", "other", "other.rs"),
                node("function:fallback", "fallback", "fallback.rs"),
                node("function:self", "self_call", "b.rs"),
                node("function:callee", "callee", "b.rs"),
                node("function:sibling", "sibling", "b.rs"),
            ])
            .unwrap();

        let at =
            |source: &str, target: &str, kind: EdgeKind, line: Option<i64>, col: Option<i64>| {
                let mut edge = edge(source, target, kind);
                edge.line = line;
                edge.col = col;
                edge
            };
        store
            .insert_edges(&[
                at(
                    "function:caller",
                    "function:callee",
                    EdgeKind::Calls,
                    Some(10),
                    Some(2),
                ),
                at(
                    "function:caller",
                    "function:sibling",
                    EdgeKind::References,
                    Some(10),
                    Some(2),
                ),
                at(
                    "function:caller",
                    "function:callee",
                    EdgeKind::Calls,
                    Some(11),
                    Some(2),
                ),
                at(
                    "function:other",
                    "function:callee",
                    EdgeKind::Calls,
                    Some(10),
                    Some(2),
                ),
                at(
                    "function:caller",
                    "function:callee",
                    EdgeKind::Contains,
                    Some(10),
                    Some(2),
                ),
                at(
                    "function:fallback",
                    "function:callee",
                    EdgeKind::Calls,
                    None,
                    None,
                ),
                at(
                    "function:self",
                    "function:callee",
                    EdgeKind::Calls,
                    Some(10),
                    Some(2),
                ),
            ])
            .unwrap();

        let caller_site = ReferenceSite {
            from_node_id: "function:caller".to_string(),
            line: 10,
            col: 2,
        };
        let incoming = store.reference_sites_dependent_on_file("b.rs").unwrap();
        assert!(incoming.contains(&FileReferenceSite {
            file_path: "a.rs".to_string(),
            site: Some(caller_site.clone()),
        }));
        assert!(incoming.contains(&FileReferenceSite {
            file_path: "fallback.rs".to_string(),
            site: None,
        }));
        assert!(
            incoming.iter().all(|entry| entry.file_path != "b.rs"),
            "same-file edges are not dependent refresh sites"
        );
        assert_eq!(
            incoming
                .iter()
                .filter(
                    |entry| entry.file_path == "a.rs" && entry.site.as_ref() == Some(&caller_site)
                )
                .count(),
            1,
            "two sibling edges at one source site must deduplicate to one group"
        );

        let named = store
            .reference_sites_of_edges_to_named_targets(&[
                "callee".to_string(),
                "sibling".to_string(),
                "callee".to_string(),
            ])
            .unwrap();
        assert!(named.contains(&FileReferenceSite {
            file_path: "a.rs".to_string(),
            site: Some(caller_site.clone()),
        }));
        assert!(named.contains(&FileReferenceSite {
            file_path: "fallback.rs".to_string(),
            site: None,
        }));
        assert!(
            named.iter().all(|entry| entry.file_path != "b.rs"),
            "the cross-file query leaves same-file edges out"
        );
        let same_file = store
            .reference_sites_of_same_file_edges_to_named_targets(&[
                "callee".to_string(),
                "sibling".to_string(),
            ])
            .unwrap();
        assert_eq!(
            same_file,
            vec![FileReferenceSite {
                file_path: "b.rs".to_string(),
                site: Some(ReferenceSite {
                    from_node_id: "function:self".to_string(),
                    line: 10,
                    col: 2,
                }),
            }],
            "the same-file query returns exactly the edge whose source shares its target's file"
        );

        let unresolved = |name: &str, line: i64| UnresolvedRef {
            id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 2,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                unresolved("resolved-sibling", 10),
                unresolved("no-edge-sibling", 10),
                unresolved("unrelated", 12),
            ])
            .unwrap();
        let unrelated_before = store
            .unresolved_refs_by_names(&["unrelated".to_string()])
            .unwrap()[0]
            .id;
        let selected = store
            .unresolved_refs_by_sites(&[caller_site.clone(), caller_site.clone()])
            .unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|reference| reference.reference_name.as_str())
                .collect::<Vec<_>>(),
            vec!["resolved-sibling", "no-edge-sibling"],
            "resolved and no-edge sibling refs at one site must be selected together"
        );

        assert_eq!(
            store
                .delete_resolved_edges_at_sites(&[caller_site.clone(), caller_site.clone()])
                .unwrap(),
            2,
            "both non-contains sibling edges at the site must be deleted"
        );
        let remaining_edges = store.all_edges().unwrap();
        assert!(remaining_edges.iter().any(|edge| {
            edge.source == "function:caller"
                && edge.line == Some(10)
                && edge.kind == EdgeKind::Contains
        }));
        assert!(remaining_edges.iter().any(|edge| {
            edge.source == "function:caller"
                && edge.line == Some(11)
                && edge.kind == EdgeKind::Calls
        }));
        assert!(remaining_edges.iter().any(|edge| {
            edge.source == "function:other" && edge.line == Some(10) && edge.kind == EdgeKind::Calls
        }));

        assert_eq!(
            store
                .delete_unresolved_refs_at_sites(&[caller_site.clone(), caller_site])
                .unwrap(),
            2,
            "both persisted sibling refs at the site must be deleted"
        );
        let unrelated_after = store
            .unresolved_refs_by_names(&["unrelated".to_string()])
            .unwrap();
        assert_eq!(unrelated_after.len(), 1);
        assert_eq!(
            unrelated_after[0].id, unrelated_before,
            "an unrelated unresolved row must retain physical identity"
        );
    }

    /// The aliases read through the full-text index are those of every
    /// stored Python import whose signature holds ` as ` in any case,
    /// whatever else its signature or other nodes' columns hold.
    #[test]
    fn python_import_aliases_are_those_of_the_imports_that_write_as() {
        let mut store = store("python-import-aliases-full-text");
        let import = |id: &str, language: Language, signature: &str| {
            let mut node = node(id, id, "a.py");
            node.kind = NodeKind::Import;
            node.language = language;
            node.signature = Some(signature.to_string());
            node
        };
        let mut docstring = node("function:f", "f", "a.py");
        docstring.docstring = Some("from x import A as B".to_string());
        docstring.language = Language::Python;
        let mut variable = node("variable:v", "v", "a.py");
        variable.kind = NodeKind::Variable;
        variable.language = Language::Python;
        variable.signature = Some("from x import C as D".to_string());
        store
            .upsert_nodes(&[
                import(
                    "import:1",
                    Language::Python,
                    "from scene import SceneService as Svc",
                ),
                import(
                    "import:2",
                    Language::Python,
                    "from pkg import (\n    Base as B,\n    Other,\n)",
                ),
                import("import:3", Language::Python, "from up import Loud AS L"),
                import("import:4", Language::Python, "from tab import T\tas\tU"),
                import(
                    "import:5",
                    Language::Python,
                    "from under import has_as_name as N",
                ),
                import("import:6", Language::Python, "import os.path as p"),
                import("import:7", Language::TypeScript, "from ts import E as F"),
                docstring,
                variable,
            ])
            .unwrap();
        let closure = |name: &str| {
            store
                .python_import_alias_map()
                .unwrap()
                .closure(&BTreeSet::from([name.to_string()]))
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert_eq!(closure("SceneService"), ["SceneService", "Svc"]);
        assert_eq!(closure("Base"), ["B", "Base"]);
        assert_eq!(closure("has_as_name"), ["N", "has_as_name"]);
        for unbound in ["Loud", "T", "E", "A", "C"] {
            assert_eq!(closure(unbound), [unbound], "{unbound}");
        }
    }

    /// Several sites of one source are read and replaced as each one alone
    /// is: rows in site order (by id within a site) for the unresolved read,
    /// by id for the stored read, and only the site rows and non-`contains`
    /// edges there replaced, the source's other rows and edges kept.
    #[test]
    fn sites_sharing_a_source_are_read_and_replaced_as_each_alone() {
        let mut store = store("sites-sharing-a-source");
        store
            .upsert_nodes(&[
                node("function:caller", "caller", "a.rs"),
                node("function:callee", "callee", "b.rs"),
            ])
            .unwrap();
        let at = |kind: EdgeKind, line: Option<i64>| {
            let mut edge = edge("function:caller", "function:callee", kind);
            edge.line = line;
            edge.col = line.map(|_| 2);
            edge
        };
        store
            .insert_edges(&[
                at(EdgeKind::Calls, Some(10)),
                at(EdgeKind::References, Some(11)),
                at(EdgeKind::Calls, Some(12)),
                at(EdgeKind::Contains, Some(11)),
                at(EdgeKind::Calls, None),
            ])
            .unwrap();
        let unresolved = |name: &str, line: i64| UnresolvedRef {
            id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::Calls,
            line,
            col: 2,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                unresolved("late", 11),
                unresolved("early", 10),
                unresolved("kept", 12),
                unresolved("late-sibling", 11),
            ])
            .unwrap();
        let site = |line: i64| ReferenceSite {
            from_node_id: "function:caller".to_string(),
            line,
            col: 2,
        };
        let names = |refs: &[UnresolvedRef]| {
            refs.iter()
                .map(|reference| reference.reference_name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(
                &store
                    .unresolved_refs_by_sites(&[site(11), site(10)])
                    .unwrap()
            ),
            ["early", "late", "late-sibling"]
        );
        assert_eq!(
            names(
                &store
                    .stored_refs_at_sites(&BTreeSet::from([site(11), site(10)]))
                    .unwrap()
            ),
            ["late", "early", "late-sibling"]
        );
        assert_eq!(
            store
                .replace_resolution_state_at_sites(
                    &[site(10), site(11)],
                    &[unresolved("fresh", 10)]
                )
                .unwrap(),
            2,
            "the calls edge at 10 and the references edge at 11"
        );
        let mut left = store
            .all_edges()
            .unwrap()
            .into_iter()
            .map(|edge| (edge.kind, edge.line))
            .collect::<Vec<_>>();
        left.sort_by_key(|(kind, line)| (kind.as_str(), *line));
        assert_eq!(
            left,
            [
                (EdgeKind::Calls, None),
                (EdgeKind::Calls, Some(12)),
                (EdgeKind::Contains, Some(11)),
            ]
        );
        let mut refs = names(&store.stored_refs_of_file("a.rs").unwrap());
        refs.sort();
        assert_eq!(refs, ["fresh", "kept"]);
    }

    fn requeue_fixture(test_name: &str) -> (TempStore, ReferenceSite, UnresolvedRef) {
        let mut store = store(test_name);
        store
            .upsert_nodes(&[
                node("function:caller", "caller", "a.rs"),
                node("function:callee", "callee", "b.rs"),
            ])
            .unwrap();
        let mut old_edge = edge("function:caller", "function:callee", EdgeKind::Calls);
        old_edge.line = Some(10);
        old_edge.col = Some(2);
        store.insert_edges(&[old_edge]).unwrap();
        let old_ref = UnresolvedRef {
            id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: "old".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 10,
            col: 2,
            candidates: None,
            file_path: "a.rs".to_string(),
            language: Language::Rust,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(std::slice::from_ref(&old_ref))
            .unwrap();
        store
            .connection()
            .execute_batch(
                r#"CREATE TRIGGER interrupt_fresh_requeue
                BEFORE INSERT ON unresolved_refs
                WHEN NEW.reference_name = 'fresh'
                BEGIN
                  SELECT RAISE(ABORT, 'forced requeue interruption');
                END;"#,
            )
            .unwrap();
        (
            store,
            ReferenceSite {
                from_node_id: "function:caller".to_string(),
                line: 10,
                col: 2,
            },
            UnresolvedRef {
                reference_name: "fresh".to_string(),
                ..old_ref
            },
        )
    }

    fn assert_requeue_rollback(store: &Store) {
        let edges = store.all_edges().unwrap();
        assert_eq!(edges.len(), 1, "the last committed edge must survive");
        assert_eq!(edges[0].source, "function:caller");
        assert_eq!(edges[0].target, "function:callee");
        assert_eq!(edges[0].line, Some(10));
        let refs = store.unresolved_refs_by_file_path("a.rs").unwrap();
        assert_eq!(refs.len(), 1, "the old unresolved sibling must survive");
        assert_eq!(refs[0].reference_name, "old");
    }

    #[test]
    fn file_requeue_rolls_back_edge_and_ref_deletion_when_insert_fails() {
        let (mut store, _site, fresh) = requeue_fixture("file-requeue-rollback");
        let error = store
            .replace_resolution_state_from_file("a.rs", &[fresh])
            .expect_err("the trigger must interrupt the requeue");
        assert!(error.to_string().contains("forced requeue interruption"));
        assert_requeue_rollback(&store);
    }

    #[test]
    fn site_requeue_rolls_back_edge_and_ref_deletion_when_insert_fails() {
        let (mut store, site, fresh) = requeue_fixture("site-requeue-rollback");
        let error = store
            .replace_resolution_state_at_sites(&[site], &[fresh])
            .expect_err("the trigger must interrupt the requeue");
        assert!(error.to_string().contains("forced requeue interruption"));
        assert_requeue_rollback(&store);
    }

    #[test]
    fn counts_reflects_nodes_edges_files() {
        let mut store = store("counts");
        store.upsert_file(&file("a.rs")).unwrap();
        store
            .upsert_nodes(&[
                node("function:a", "a", "a.rs"),
                node("function:b", "b", "a.rs"),
            ])
            .unwrap();
        store
            .insert_edges(&[edge("function:a", "function:b", EdgeKind::Calls)])
            .unwrap();
        let counts = store.counts().unwrap();
        assert_eq!(counts.node_count, 2);
        assert_eq!(counts.edge_count, 1);
        assert_eq!(counts.file_count, 1);
    }

    #[test]
    fn compact_and_bulk_pragmas_preserve_content() {
        let mut store = store("compact");
        store
            .upsert_nodes(&[node("function:a", "a", "a.rs")])
            .unwrap();
        store.set_bulk_index_pragmas().unwrap();
        store.restore_default_pragmas().unwrap();
        store.compact().unwrap();
        assert_eq!(store.counts().unwrap().node_count, 1);
    }

    #[test]
    fn upsert_node_updates_existing_row_in_place() {
        let mut store = store("upsert-update");
        let mut n = node("function:u", "before", "u.rs");
        store.upsert_nodes(std::slice::from_ref(&n)).unwrap();
        n.name = "after".to_string();
        n.qualified_name = "u.rs::after".to_string();
        n.return_type = Some("i32".to_string());
        store.upsert_nodes(std::slice::from_ref(&n)).unwrap();
        assert_eq!(store.counts().unwrap().node_count, 1);
        let read = store.node_by_id("function:u").unwrap().unwrap();
        assert_eq!(read.name, "after");
        assert_eq!(read.return_type, Some("i32".to_string()));
    }

    #[test]
    fn delete_nodes_by_file_path_removes_all_file_nodes() {
        let mut store = store("delete-by-file");
        store
            .upsert_nodes(&[
                node("function:a", "a", "x.rs"),
                node("function:b", "b", "x.rs"),
                node("function:c", "c", "y.rs"),
            ])
            .unwrap();
        let removed = store.delete_nodes_by_file_path("x.rs").unwrap();
        assert_eq!(removed, 2);
        assert_eq!(store.node_count_by_file_path("x.rs").unwrap(), 0);
        assert_eq!(store.node_count_by_file_path("y.rs").unwrap(), 1);
    }

    #[test]
    fn node_by_id_missing_returns_none() {
        let store = store("missing-node");
        assert_eq!(store.node_by_id("nope").unwrap(), None);
    }

    /// A method of `language` named `name`, in `file` at `line`.
    fn method(id: &str, name: &str, language: Language, file: &str, line: i64) -> Node {
        Node {
            kind: NodeKind::Method,
            language,
            start_line: line,
            end_line: line,
            ..node(id, name, file)
        }
    }

    /// W7-21's cost revision: the methods of a language read by their
    /// names, or by an Objective-C selector's first keyword: the keyword
    /// itself and every `keyword:` selector, compared byte for byte, and no
    /// other name starting with the keyword (`kwx:`). Another kind, another
    /// language, a keyword holding a `:` and an empty list read none.
    #[test]
    fn methods_are_read_by_name_and_by_first_keyword() {
        let mut store = store("methods-keyed");
        let objc = |id: &str, name: &str, line: i64| method(id, name, Language::ObjC, "A.m", line);
        store
            .upsert_nodes(&[
                objc("method:kw", "kw", 1),
                objc("method:kw:", "kw:", 2),
                objc("method:kw:with:", "kw:with:", 3),
                objc("method:kwx:", "kwx:", 4),
                objc("method:Kw:", "Kw:", 5),
                objc("method:KW", "KW", 6),
                objc("method:other:", "other:", 7),
                Node {
                    kind: NodeKind::Function,
                    ..objc("function:kw:", "kw:", 8)
                },
                method("method:java-kw", "kw", Language::Java, "A.java", 1),
                method("method:java-kw:", "kw:", Language::Java, "A.java", 2),
            ])
            .unwrap();
        let ids = |nodes: Vec<Node>| -> Vec<String> {
            let mut ids: Vec<String> = nodes.into_iter().map(|node| node.id).collect();
            ids.sort();
            ids
        };
        let names = |names: &[&str]| -> Vec<String> {
            names.iter().map(|name| (*name).to_string()).collect()
        };
        let by_keyword = |language: Language, keywords: &[&str]| {
            ids(store
                .methods_by_first_keyword(language, &names(keywords))
                .unwrap())
        };
        let named = |language: Language, wanted: &[&str]| {
            ids(store.methods_named(language, &names(wanted)).unwrap())
        };
        assert_eq!(
            by_keyword(Language::ObjC, &["kw"]),
            ["method:kw", "method:kw:", "method:kw:with:"]
        );
        assert_eq!(
            by_keyword(Language::ObjC, &["Kw", "other"]),
            ["method:Kw:", "method:other:"]
        );
        assert!(by_keyword(Language::ObjC, &["kw:with"]).is_empty());
        assert!(by_keyword(Language::ObjC, &[]).is_empty());
        assert_eq!(
            by_keyword(Language::Java, &["kw"]),
            ["method:java-kw", "method:java-kw:"]
        );
        assert_eq!(
            named(Language::ObjC, &["kw", "other:", "KW:"]),
            ["method:kw", "method:other:"]
        );
        assert_eq!(named(Language::Java, &["kw"]), ["method:java-kw"]);
        assert!(named(Language::ObjC, &[]).is_empty());
    }

    /// W7-21's cost revision: both method lookups walk `idx_nodes_name`
    /// from each listed name and test the kind and language on its rows.
    /// Left to itself the planner, which has no row statistics for these
    /// tables, may take the kind or language index instead and walk every
    /// method of the language for each name.
    #[test]
    fn method_lookups_walk_the_name_index() {
        let store = store("methods-keyed-plan");
        for (sql, searches) in [(METHODS_NAMED_SQL, 1), (METHODS_BY_FIRST_KEYWORD_SQL, 2)] {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let steps = stmt
                .query_map(params!["[\"kw\"]", "objc"], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let on_nodes: Vec<&str> = steps
                .iter()
                .map(String::as_str)
                .filter(|step| step.starts_with("SEARCH n ") || step.starts_with("SCAN n"))
                .collect();
            assert_eq!(on_nodes.len(), searches, "{sql}: {steps:?}");
            assert!(
                on_nodes
                    .iter()
                    .all(|step| step.starts_with("SEARCH n USING INDEX idx_nodes_name (")),
                "{sql}: {steps:?}"
            );
            assert!(
                !steps
                    .iter()
                    .any(|step| step.contains("idx_nodes_kind")
                        || step.contains("idx_nodes_language")),
                "{sql}: {steps:?}"
            );
        }
    }

    /// The names of several nodes: a name two counted nodes carry, of any
    /// kinds; not a name one counted node carries beside uncounted ones,
    /// nor another case of it, nor a name no node carries; uncounted nodes
    /// count when no kind is left out. Each chunk of names under the
    /// parameter limit is one statement, and no names is none.
    #[test]
    fn names_of_several_nodes_count_each_name_in_one_statement_per_chunk() {
        let mut store = store("several-nodes");
        let of = |id: &str, name: &str, kind: NodeKind| Node {
            kind,
            ..node(id, name, "src/a.rs")
        };
        let mut nodes = vec![
            of("function:run-a", "run", NodeKind::Function),
            of("method:run-b", "run", NodeKind::Method),
            of("function:main", "main", NodeKind::Function),
            of("import:main", "main", NodeKind::Import),
            of("parameter:main", "main", NodeKind::Parameter),
            of("file:main", "main", NodeKind::File),
            of("function:Main", "Main", NodeKind::Function),
            of("import:only-a", "only_imported", NodeKind::Import),
            of("import:only-b", "only_imported", NodeKind::Import),
        ];
        // 1,200 more names, every other one carried twice.
        for i in 0..1_200 {
            nodes.push(of(
                &format!("function:n{i}"),
                &format!("n{i}"),
                NodeKind::Function,
            ));
            if i % 2 == 0 {
                nodes.push(of(
                    &format!("function:m{i}"),
                    &format!("n{i}"),
                    NodeKind::Function,
                ));
            }
        }
        store.upsert_nodes(&nodes).unwrap();
        let uncounted = [NodeKind::File, NodeKind::Import, NodeKind::Parameter];
        let several = |names: &[&str], uncounted: &[NodeKind]| {
            let mut names = store
                .names_of_several_nodes(names, uncounted)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>();
            names.sort_unstable();
            names
        };
        let statements = || store.node_scan_counts().several_nodes_statements;

        let asked = ["run", "main", "Main", "only_imported", "absent", "run"];
        assert_eq!(several(&asked, &uncounted), ["run"]);
        assert_eq!(statements(), 1);
        assert_eq!(
            several(&asked, &[]),
            ["main", "only_imported", "run"],
            "with no kind left out, every node counts"
        );
        assert_eq!(statements(), 2);
        assert!(several(&[], &uncounted).is_empty());
        assert_eq!(statements(), 2, "no names, no statement");

        let names = (0..1_200).map(|i| format!("n{i}")).collect::<Vec<_>>();
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        let mut twice = (0..1_200)
            .step_by(2)
            .map(|i| format!("n{i}"))
            .collect::<Vec<_>>();
        twice.sort_unstable();
        assert_eq!(several(&names, &uncounted), twice);
        assert_eq!(
            statements(),
            2 + 1_200_usize.div_ceil(SQLITE_PARAM_CHUNK_SIZE - uncounted.len()),
            "one statement per chunk"
        );
    }

    /// The names-of-several-nodes statement seeks `idx_nodes_name` for each
    /// name and tests the kind on its rows. Left to itself the planner, which
    /// has no row statistics, may walk the kind index instead, every node of
    /// a counted kind for each chunk.
    #[test]
    fn names_of_several_nodes_seek_the_name_index() {
        let store = store("several-nodes-plan");
        let sql = names_of_several_nodes_sql(2, 3);
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let steps = stmt
            .query_map(
                params!["run", "main", "file", "import", "parameter"],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        let on_nodes: Vec<&str> = steps
            .iter()
            .map(String::as_str)
            .filter(|step| step.starts_with("SEARCH nodes") || step.starts_with("SCAN nodes"))
            .collect();
        assert_eq!(
            on_nodes,
            ["SEARCH nodes USING INDEX idx_nodes_name (name=?)"],
            "{steps:?}"
        );
        assert!(
            !steps.iter().any(|step| step.contains("idx_nodes_kind")),
            "{steps:?}"
        );
    }

    /// W7-24 cost (OD-B73): the span rows of the nodes of some kinds in some
    /// languages are the whole rows' ids, names, files and lines, for the
    /// same nodes; another kind's and another language's have none.
    #[test]
    fn node_spans_are_the_whole_rows_spans() {
        let mut store = store("node-spans");
        let at = |id: &str,
                  kind: NodeKind,
                  language: Language,
                  name: &str,
                  file: &str,
                  lines: (i64, i64)| Node {
            kind,
            language,
            start_line: lines.0,
            end_line: lines.1,
            ..node(id, name, file)
        };
        store
            .upsert_nodes(&[
                at(
                    "variable:ab",
                    NodeKind::Variable,
                    Language::Nix,
                    "a.b",
                    "x.nix",
                    (3, 9),
                ),
                at(
                    "variable:z",
                    NodeKind::Variable,
                    Language::Nix,
                    "z",
                    "a.nix",
                    (5, 5),
                ),
                at(
                    "function:f",
                    NodeKind::Function,
                    Language::Nix,
                    "f",
                    "x.nix",
                    (1, 2),
                ),
                at(
                    "constant:c",
                    NodeKind::Constant,
                    Language::Nix,
                    "c",
                    "x.nix",
                    (4, 4),
                ),
                at(
                    "variable:py",
                    NodeKind::Variable,
                    Language::Python,
                    "a.b",
                    "x.py",
                    (3, 9),
                ),
            ])
            .unwrap();
        let spans_of = |node: Node| NodeSpan {
            id: node.id,
            name: node.name,
            file_path: node.file_path,
            start_line: node.start_line,
            end_line: node.end_line,
        };
        let order = |a: &NodeSpan, b: &NodeSpan| {
            (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
        };
        for kinds in [
            &[NodeKind::Variable][..],
            &[NodeKind::Function],
            &[NodeKind::Variable, NodeKind::Function],
        ] {
            let mut spans = store
                .node_spans_of_kinds_in_languages(kinds, &[Language::Nix])
                .unwrap();
            let mut whole: Vec<NodeSpan> = store
                .nodes_of_kinds_in_languages(kinds, &[Language::Nix])
                .unwrap()
                .into_iter()
                .map(spans_of)
                .collect();
            spans.sort_by(order);
            whole.sort_by(order);
            assert!(!spans.is_empty(), "{kinds:?}");
            assert_eq!(spans, whole, "{kinds:?}");
        }
        assert!(
            store
                .node_spans_of_kinds_in_languages(&[NodeKind::Variable], &[Language::Python])
                .unwrap()
                .iter()
                .all(|span| span.id == "variable:py")
        );
        assert!(
            store
                .node_spans_of_kinds_in_languages(&[], &[Language::Nix])
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .node_spans_of_kinds_in_languages(&[NodeKind::Variable], &[])
                .unwrap()
                .is_empty()
        );
    }

    fn file_node(id: &str, kind: NodeKind, name: &str, file: &str, lines: (i64, i64)) -> Node {
        Node {
            kind,
            start_line: lines.0,
            end_line: lines.1,
            ..node(id, name, file)
        }
    }

    /// W7-25 cost (OD-B75): a file's kinds and spans are its whole rows'
    /// kinds, ids, names and lines, in the same order; another file's nodes
    /// are not among them, and a file without nodes has none.
    #[test]
    fn node_kinds_and_spans_are_the_file_rows_own() {
        let mut store = store("node-kinds-spans");
        store
            .upsert_nodes(&[
                file_node(
                    "interface:shape",
                    NodeKind::Interface,
                    "Shape",
                    "x.ts",
                    (1, 4),
                ),
                file_node("method:area", NodeKind::Method, "area", "x.ts", (2, 2)),
                file_node("function:draw", NodeKind::Function, "draw", "x.ts", (6, 9)),
                file_node(
                    "function:other",
                    NodeKind::Function,
                    "other",
                    "y.ts",
                    (1, 3),
                ),
            ])
            .unwrap();
        let whole: Vec<(NodeKind, NodeSpan)> = store
            .nodes_by_file_path("x.ts")
            .unwrap()
            .into_iter()
            .map(|node| {
                (
                    node.kind,
                    NodeSpan {
                        id: node.id,
                        name: node.name,
                        file_path: node.file_path,
                        start_line: node.start_line,
                        end_line: node.end_line,
                    },
                )
            })
            .collect();
        let spans = store.node_kinds_and_spans_in_file("x.ts").unwrap();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans, whole);
        assert!(
            store
                .node_kinds_and_spans_in_file("z.ts")
                .unwrap()
                .is_empty()
        );
    }

    /// W7-25 cost (OD-B75): the probe says whether a file holds a node of a
    /// kind outside the list, from that file's rows only.
    #[test]
    fn a_file_holds_a_node_outside_kinds_only_when_it_has_one() {
        let mut store = store("node-outside-kinds");
        store
            .upsert_nodes(&[
                file_node(
                    "interface:shape",
                    NodeKind::Interface,
                    "Shape",
                    "types.ts",
                    (1, 4),
                ),
                file_node("method:area", NodeKind::Method, "area", "types.ts", (2, 2)),
                file_node(
                    "function:draw",
                    NodeKind::Function,
                    "draw",
                    "draw.ts",
                    (1, 3),
                ),
                file_node("method:paint", NodeKind::Method, "paint", "draw.ts", (5, 7)),
            ])
            .unwrap();
        let kinds = [NodeKind::Interface, NodeKind::Method];
        assert!(
            !store
                .file_has_node_outside_kinds("types.ts", &kinds)
                .unwrap()
        );
        assert!(
            store
                .file_has_node_outside_kinds("draw.ts", &kinds)
                .unwrap()
        );
        assert!(
            !store
                .file_has_node_outside_kinds("draw.ts", &[NodeKind::Function, NodeKind::Method])
                .unwrap()
        );
        assert!(
            !store
                .file_has_node_outside_kinds("none.ts", &kinds)
                .unwrap()
        );
    }

    /// W7-25 cost (OD-B75): the edge and node lookups prepare their
    /// statements once per connection, and a lookup after a write on that
    /// connection still sees the write: a new edge, a new node, a node and its
    /// edges deleted.
    #[test]
    fn cached_edge_and_node_lookups_see_later_writes() {
        let mut store = store("cached-lookups");
        store
            .upsert_nodes(&[
                node("function:a", "a", "x.ts"),
                node("function:b", "b", "x.ts"),
            ])
            .unwrap();
        store
            .insert_edges(&[edge("function:a", "function:b", EdgeKind::Calls)])
            .unwrap();
        let out_of_a = |store: &Store| store.edges_by_source_kind("function:a", None).unwrap();
        let into_b = |store: &Store| {
            store
                .edges_by_target_kind("function:b", Some(EdgeKind::Calls))
                .unwrap()
        };
        assert_eq!(out_of_a(&store).len(), 1);
        assert_eq!(into_b(&store).len(), 1);
        assert!(store.node_by_id("function:c").unwrap().is_none());

        store
            .upsert_nodes(&[node("function:c", "c", "y.ts")])
            .unwrap();
        store
            .insert_edges(&[edge("function:a", "function:c", EdgeKind::Calls)])
            .unwrap();
        assert_eq!(out_of_a(&store).len(), 2);
        assert_eq!(
            store.node_by_id("function:c").unwrap().map(|n| n.name),
            Some("c".to_string())
        );

        store.delete_node("function:b").unwrap();
        assert!(store.node_by_id("function:b").unwrap().is_none());
        assert!(into_b(&store).is_empty());
        assert_eq!(out_of_a(&store).len(), 1);
    }

    /// W7-21's cost revision: a method's light row is its id, name,
    /// language, file and first line; another language's methods and
    /// another kind's nodes have none.
    #[test]
    fn method_headers_are_the_languages_methods() {
        let mut store = store("method-headers");
        store
            .upsert_nodes(&[
                method("method:objc", "run:", Language::ObjC, "ios/A.m", 4),
                method("method:java", "run", Language::Java, "android/A.java", 9),
                method("method:swift", "run", Language::Swift, "ios/A.swift", 2),
                Node {
                    kind: NodeKind::Function,
                    ..method("function:java", "run", Language::Java, "android/B.java", 1)
                },
            ])
            .unwrap();
        let mut headers = store
            .method_headers_in_languages(&[Language::ObjC, Language::Java])
            .unwrap();
        headers.sort_by(|a, b| a.id.cmp(&b.id));
        let header =
            |id: &str, name: &str, language: Language, file: &str, line: i64| MethodHeader {
                id: id.to_string(),
                name: name.to_string(),
                language,
                file_path: file.to_string(),
                start_line: line,
            };
        assert_eq!(
            headers,
            [
                header("method:java", "run", Language::Java, "android/A.java", 9),
                header("method:objc", "run:", Language::ObjC, "ios/A.m", 4),
            ]
        );
        assert!(store.method_headers_in_languages(&[]).unwrap().is_empty());
    }

    /// W7-21's cost revision: the `calls` edges into the targets whose
    /// source is written in one of the languages, stored synthesized ones
    /// among them, each once however often its target is listed; another
    /// kind, another target and a source in another language read none.
    #[test]
    fn calls_into_targets_are_read_by_their_sources_language() {
        let mut store = store("calls-from-languages");
        let caller = |id: &str, language: Language| Node {
            language,
            ..node(id, id, "src/a.ts")
        };
        store
            .upsert_nodes(&[
                caller("function:ts", Language::TypeScript),
                caller("function:tsx", Language::Tsx),
                caller("function:java", Language::Java),
                method("method:m1", "m1", Language::Java, "A.java", 1),
                method("method:m2", "m2", Language::Java, "A.java", 2),
                method("method:m3", "m3", Language::Java, "A.java", 3),
            ])
            .unwrap();
        store
            .insert_edges(&[
                edge("function:ts", "method:m1", EdgeKind::Calls),
                Edge {
                    metadata: Some(serde_json::json!({ "synthesizedBy": "rn-cross-platform" })),
                    ..edge("function:tsx", "method:m2", EdgeKind::Calls)
                },
                edge("function:java", "method:m2", EdgeKind::Calls),
                edge("function:ts", "method:m2", EdgeKind::References),
                edge("function:ts", "method:m3", EdgeKind::Calls),
            ])
            .unwrap();
        let targets = ["method:m1", "method:m2", "method:m1"].map(String::from);
        let scripts = [Language::TypeScript, Language::Tsx];
        let mut found: Vec<(String, String, bool)> = store
            .calls_into_from_languages(&targets, &scripts)
            .unwrap()
            .into_iter()
            .map(|edge| (edge.source, edge.target, edge.metadata.is_some()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                ("function:ts".to_string(), "method:m1".to_string(), false),
                ("function:tsx".to_string(), "method:m2".to_string(), true),
            ]
        );
        assert!(
            store
                .calls_into_from_languages(&[], &scripts)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .calls_into_from_languages(&targets, &[])
                .unwrap()
                .is_empty()
        );
    }

    /// W7-25a: the edges among an explore subgraph's nodes (upstream
    /// `findEdgesBetweenNodes`, `context/index.ts` e8ddc4e2 1295-1306): only
    /// the asked kinds, only edges whose two ends are both in the set, in a
    /// total order, read from each source's rows of `idx_edges_source_kind`.
    #[test]
    fn edges_among_reads_each_sources_edges_of_the_asked_kinds() {
        let mut store = store("edges-among");
        store
            .upsert_nodes(&[
                node("function:a", "a", "src/a.rs"),
                node("function:b", "b", "src/b.rs"),
                node("function:c", "c", "src/c.rs"),
                node("function:out", "out", "src/out.rs"),
            ])
            .unwrap();
        let mut late = edge("function:a", "function:b", EdgeKind::Calls);
        late.line = Some(9);
        let mut early = edge("function:a", "function:b", EdgeKind::Calls);
        early.line = Some(2);
        store
            .insert_edges(&[
                late,
                edge("function:b", "function:a", EdgeKind::References),
                edge("function:c", "function:a", EdgeKind::Contains),
                edge("function:a", "function:out", EdgeKind::Calls),
                early,
                edge("function:c", "function:b", EdgeKind::Extends),
            ])
            .unwrap();
        let ids = ["function:c", "function:a", "function:b"].map(String::from);
        let found: Vec<(String, String, EdgeKind, Option<i64>)> = store
            .edges_among(
                &ids,
                &[EdgeKind::Calls, EdgeKind::References, EdgeKind::Extends],
            )
            .unwrap()
            .into_iter()
            .map(|e| (e.source, e.target, e.kind, e.line))
            .collect();
        let s = |v: &str| v.to_string();
        assert_eq!(
            found,
            [
                (s("function:a"), s("function:b"), EdgeKind::Calls, Some(2)),
                (s("function:a"), s("function:b"), EdgeKind::Calls, Some(9)),
                (s("function:b"), s("function:a"), EdgeKind::References, None),
                (s("function:c"), s("function:b"), EdgeKind::Extends, None),
            ],
            "only edges inside the set, of the asked kinds, in (source, target, kind, line, col) order"
        );
        assert!(
            store
                .edges_among(&[], &[EdgeKind::Calls])
                .unwrap()
                .is_empty()
        );
        assert!(store.edges_among(&ids, &[]).unwrap().is_empty());

        let ids_json = serde_json::to_string(&ids).unwrap();
        let mut stmt = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", edges_among_sql(3)))
            .unwrap();
        let steps = stmt
            .query_map(params![ids_json, "calls", "references", "extends"], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            steps
                .iter()
                .any(|step| step.starts_with("SEARCH e USING INDEX idx_edges_source_kind")),
            "the sources' rows of idx_edges_source_kind are not what drives it: {steps:?}"
        );
        assert!(
            !steps.iter().any(|step| step.contains("SCAN e")),
            "the edges table is scanned: {steps:?}"
        );
    }
}
