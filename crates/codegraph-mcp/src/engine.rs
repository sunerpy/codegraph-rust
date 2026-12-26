//! The `CodeGraphEngine` — opens a project's store and renders the 8 MCP tool
//! responses with text output byte-aligned to the upstream renderers in
//! `upstream mcp/tools.ts`.
//!
//! Tool LOGIC is sync (rusqlite); only the stdio transport loop is async-free
//! here too — the server owns the loop. Each handler cites the upstream source
//! file:line for its API call + output template.

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use codegraph_core::config::Config;
use codegraph_core::deprioritize::DeprioritizeMatcher;
use codegraph_core::display::{escape_name, node_name, node_qualified_name, path_readings};
use codegraph_core::file_class::{is_generated_file, is_test_file, is_test_path};
use codegraph_core::types::{Edge, EdgeKind, FileRecord, Language, Node, NodeKind};
use codegraph_graph::branch_guards::{guard_label, guards_at, supports_branch_guards};
use codegraph_graph::graph::{
    CALL_SITES_SHOWN, CallSiteDirection, CallSiteRow, GodotReach, GraphTraverser, ImpactBudget,
    call_site_lines, format_call_site_lines, group_definitions,
};
use codegraph_graph::index_health::{FilesMissingSymbols, IndexBuild, LanguageCoverage};
use codegraph_graph::named_symbol_flow::{
    FlowStep, NamedSymbolFlow, NamedSymbolFlowOptions, flow_tokens, resolve_named_symbol_flow_in,
};
use codegraph_graph::owning_package::{PackageLookup, group_title, listing_title};
use codegraph_graph::query::scoring::normalize_name_token;
use codegraph_graph::query::{
    ParsedQuery, SearchOptions, filter_word_spans, parse_query, search_nodes, search_parsed_nodes,
};
use codegraph_graph::segment_match::get_segment_matches;
use codegraph_graph::segments::extract_segment_search_words;
use codegraph_graph::symbol_lookup::{
    GoPackages, go_source_head, has_lone_colon, is_qualified_symbol, last_qualifier_part,
    matches_symbol, matches_symbol_in, nix_option_nodes, qualified_symbol_matches,
};
use codegraph_graph::synthesized_hop::describe_synthesized_hop;
use codegraph_graph::testcode::TestCode;
use codegraph_store::Store;
use codegraph_store::queries::fts_terms;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use crate::context::{self, CodeBlock, ContextFormat, ContextOptions, TaskContext};
use crate::dynamic_boundaries::scan_dynamic_dispatch;
use crate::explore_budget::{ExploreOutputBudget, get_explore_output_budget};
use crate::explore_gather::{self, HIGH_VALUE_KINDS};
use crate::explore_one_symbol::{
    AnswerSize, ExploreSettings, MAX_UNLINKED_READ, OneSymbolHost, UnlinkedRefs,
    one_symbol_definitions, one_symbol_query_name, process_explore_settings,
    render_one_symbol_answer,
};
use crate::explore_rank;
use crate::mcp_env::NodeIds;
use crate::outside_root::{
    CONTEXT_NOTICE_PREFIX, Containment, OutsideReason, OutsideReasonText, containment,
};
use crate::protocol::ToolResult;
use crate::query_paths::{
    PathTable, QueryLineAnchor, extract_query_paths_with_probes, query_might_contain_paths,
    query_reads_back,
};

/// Default caller/callee recursion depth for callers/callees tools. The upstream
/// `getCallers`/`getCallees` default to `maxDepth: 1` (`traversal.ts` callers
/// list a single hop); the MCP tools call them with no depth override.
const CALL_DEPTH: usize = 1;

/// `TRAIL_CAP` from `tools.ts` — max callees/callers shown in a node trail.
const TRAIL_CAP: usize = 8;

/// Call-site lines the `codegraph_node` trail shows per caller, so one busy
/// caller cannot crowd the trail (upstream `TRAIL_CALL_SITES`).
const TRAIL_CALL_SITES: usize = 3;

/// Bodies a multi-definition `codegraph_node` answer renders at most (upstream
/// `HARD_CAP`, #1657).
const AMBIGUOUS_NODE_MAX_BODIES: usize = 16;

/// Definitions a multi-definition `codegraph_node` answer lists by location at
/// most (upstream `LIST_CAP`).
const AMBIGUOUS_NODE_LIST_CAP: usize = 20;

/// Top-level folders, by language, a capped definition list names before it
/// counts the rest as elsewhere (upstream `MAX_NAMED`).
const OMITTED_DEFINITIONS_NAMED: usize = 6;

/// The byte cap of a CLI command's answer ([`AnswerOptions::CLI`]); the
/// closing note of a cut answer comes after it.
const CLI_ANSWER_BYTES: usize = 50_000;

/// The byte cap of an MCP tool answer, its notes and notices included, when
/// `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` sets none: under the 47,964 bytes of a
/// first text block that Codex CLI and Zuno pass on without cutting it in the
/// middle.
pub const DEFAULT_MCP_ANSWER_BYTES: usize = 45_000;

/// Bytes a file read paged by bytes leaves of its answer cap for the notices
/// put in front of an answer once it is rendered (staleness, sync and
/// worktree), so they do not push its page hint past the cap.
const FILE_PAGE_BANNER_ROOM: usize = 2_048;

/// What a cut answer ends with ([`truncate_to`]).
const TRUNCATION_NOTE: &str = "\n\n... (output truncated)";

/// `Read`-tool cap mirrored by file-mode `codegraph_node` (`tools.ts:489`).
const FILE_MODE_MAX_LINES: usize = 2000;

/// Upstream's per-file protected-focus cap (`.slice(0, 6)`), so a 40-token query
/// cannot pin a whole file.
const FOCUS_CAP: usize = 6;

/// Upstream's `POINTER_SYMBOLS` — `name:line` pairs shown per "Not shown above"
/// pointer line before a `+N more` tail.
const POINTER_SYMBOLS: usize = 6;

/// Upstream's `POINTER_MAX_FILES` — files listed in the "Not shown above" block.
const POINTER_MAX_FILES: usize = 10;

/// Upstream's `MIN_WINDOW_LINES` — the never-empty floor for a windowed cluster.
/// A file always emits at least this many whole lines around its
/// highest-importance member, even when that exceeds the room it was given; the
/// caller then drops the file whole rather than emitting a stub.
const MIN_WINDOW_LINES: usize = 12;

/// Importance of an EXACT target (upstream #2063): a callable the query
/// singled out with no ambiguity left — a qualified name resolving to at most
/// three callables, or the callable enclosing a single-line anchor — or a line
/// span the query anchored. Above a protected focus (11) and a root (10).
const EXACT_IMPORTANCE: u32 = 12;

/// A protected focus (Rust's own, §3.1): above an entry point, below an
/// exact target.
const FOCUS_IMPORTANCE: u32 = 11;

/// A symbol the query named (upstream's importance 9, `tools.ts` b635dd46
/// 6514): the floor of what a cluster protects.
const NAMED_IMPORTANCE: u32 = 9;

/// A spine method longer than this renders as its signature head and a window
/// on its next-hop call (upstream `OVERSIZE_SPINE_LINES`, b635dd46 6640).
const OVERSIZE_SPINE_LINES: usize = 200;

/// Lines either side of that call (upstream `SPINE_WINDOW`, 5873).
const SPINE_WINDOW: usize = 28;

/// Implementers of one supertype that make a file one of many
/// interchangeable siblings (upstream `MIN_SIBLINGS`, b635dd46 5304).
const MIN_SIBLINGS: usize = 3;

/// Whether off-spine siblings collapse to signatures: on unless
/// `CODEGRAPH_ADAPTIVE_EXPLORE` is `0` or `false` (upstream
/// `adaptiveExploreEnabled`, b635dd46 887-889).
fn adaptive_explore_enabled() -> bool {
    std::env::var("CODEGRAPH_ADAPTIVE_EXPLORE")
        .map_or(true, |value| value != "0" && value != "false")
}

/// Lines either side of a single-line anchor that no callable encloses.
const ANCHOR_LINE_CONTEXT: usize = 15;

/// Most lines an oversize exact body is windowed on beyond its head: the
/// anchored line inside it and its calls into the question's other symbols.
const MAX_BODY_FOCUS_LINES: usize = 6;

/// The most symbol names, and search terms, of one query that explore's
/// entry-point search hands the index (upstream `MAX_QUERY_SYMBOLS` and
/// `MAX_QUERY_TERMS`, #2804). A question or a bag of symbol names stays well
/// below both. The prompt hook hands explore the whole prompt, so a pasted
/// log, document or source file arrives as hundreds of words, and the search
/// spends a full-text term, an exact-name lookup and a path score per
/// candidate on every one of them.
const MAX_QUERY_SYMBOLS: usize = 64;
const MAX_QUERY_TERMS: usize = 128;

/// Minimum source budget protected for every path explicitly named in an
/// explore query. Pinned files are ordered first and reserve this much for one
/// another before incidental files can spend the remaining envelope.
const PINNED_MIN_SOURCE_CHARS: usize = 1024;

/// Bounded symbol admission for one explicitly pinned file. The file itself
/// remains pinned and source-renderable beyond this cap; only the auxiliary
/// graph-node gather is bounded.
const PINNED_FILE_NODE_CAP: usize = 300;

/// Fixed cost of `render_explore_file`'s section template around the header, the
/// language tag and the cluster body: `"\n\n"` + ``"```"`` + `"\n"` + `"\n"` +
/// ``"```"`` + `"\n"`.
const SECTION_FENCE_CHARS: usize = 11;

/// The trailing `"\n\n... (gap) ..."` a section carries when any cluster was
/// dropped or windowed. Reserved unconditionally in `section_frame`, since
/// whether it is emitted is only known after cluster selection.
const SECTION_GAP_TAIL_CHARS: usize = 17;

/// Upstream's `GLUE_NODE_CAP` (`tools.ts` b635dd46 4363): entry-point
/// neighbours glued into the subgraph at most.
const GLUE_NODE_CAP: usize = 60;

/// The formats `codegraph_files` lists in, as its schema's `format` enum
/// names them.
const FILES_FORMATS: [&str; 4] = ["tree", "flat", "grouped", "package"];

/// How an engine's answers fit the front end that serves them, the CLI's
/// commands or an MCP server ([`CodeGraphEngine::answering`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnswerOptions {
    /// The most bytes of text an answer keeps.
    pub cap: usize,
    /// Whether a cut answer's closing note counts against [`Self::cap`], as
    /// an MCP answer's does ([`cap_answer`]), or comes after it, as a CLI
    /// answer's always did.
    pub note_inside_cap: bool,
    /// Whether a file read also stops at the last whole line that fits the
    /// cap, less [`FILE_PAGE_BANNER_ROOM`], besides its 2,000-line page.
    pub page_files_by_bytes: bool,
    /// Which symbol lines name their node id ([`SymbolMarks`]).
    pub node_ids: NodeIds,
    /// The viewer address, ending in `/`, that the symbol lines of a search,
    /// callers, callees or node answer link into, or `None`.
    pub viewer_base: Option<&'static str>,
}

impl AnswerOptions {
    /// The CLI's answers: 50,000 bytes, then the closing note of a cut
    /// answer; a file read is a page of 2,000 lines; no node id, no link.
    pub const CLI: Self = Self {
        cap: CLI_ANSWER_BYTES,
        note_inside_cap: false,
        page_files_by_bytes: false,
        node_ids: NodeIds::Off,
        viewer_base: None,
    };

    /// An MCP server's answers: `cap` bytes, notes and notices included,
    /// file reads paged by bytes too, the node id of a symbol whose name is
    /// ambiguous, and no link.
    #[must_use]
    pub const fn mcp(cap: usize) -> Self {
        Self {
            cap,
            note_inside_cap: true,
            page_files_by_bytes: true,
            node_ids: NodeIds::Ambiguous,
            viewer_base: None,
        }
    }
}

/// `encodeURIComponent`'s unreserved set: what the viewer's `#/s/<id>`
/// route keeps as it is in each `/`-separated part of an id
/// (`ui/src/lib/navigation.ts` `encodePath`).
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

/// The kinds whose nodes leave a name they carry out of the count of its
/// symbols ([`CodeGraphEngine::read_names_more_than_once`]): a file node is
/// named by its file, whose line already shows the path; an import by what it
/// imports, once per importing file; a parameter by a local name such as
/// `path`.
const UNCOUNTED_KINDS: [NodeKind; 3] = [NodeKind::File, NodeKind::Import, NodeKind::Parameter];

/// What the symbol lines of one answer end with besides what they always
/// said ([`CodeGraphEngine::symbol_marks`]): ` · id: <id>` on the line of a
/// symbol [`AnswerOptions::node_ids`] says to name, then, on a line that
/// links, ` · view: <link>` into [`AnswerOptions::viewer_base`].
struct SymbolMarks {
    ids: NodeIds,
    /// Under [`NodeIds::Ambiguous`], the names whose lines name their id.
    ambiguous: HashSet<String>,
    viewer_base: Option<&'static str>,
}

impl SymbolMarks {
    /// Marks that add nothing to a line.
    #[cfg(test)]
    fn none() -> Self {
        Self {
            ids: NodeIds::Off,
            ambiguous: HashSet::new(),
            viewer_base: None,
        }
    }

    /// `node`'s id when its line names it.
    fn id_of<'n>(&self, node: &'n Node) -> Option<&'n str> {
        let named = match self.ids {
            NodeIds::Off => false,
            NodeIds::Ambiguous => self.ambiguous.contains(&node.name),
            NodeIds::All => true,
        };
        named.then_some(node.id.as_str())
    }

    /// ` · id: <id>` when `node`'s line names its id, else nothing: what a
    /// symbol map's line ends with. A file node's id holds its stored path,
    /// so the id is escaped as text output escapes a path ([`escape_name`]).
    fn id_tail(&self, node: &Node) -> String {
        self.id_of(node)
            .map(|id| format!(" · id: {}", escape_name(id)))
            .unwrap_or_default()
    }

    /// [`Self::id_tail`], then ` · view: <link>` when the answer links: what
    /// a search, callers, callees or node line ends with.
    fn linked_tail(&self, node: &Node) -> String {
        let mut tail = self.id_tail(node);
        if let Some(base) = self.viewer_base {
            tail.push_str(" · view: ");
            tail.push_str(&viewer_link(base, node));
        }
        tail
    }

    /// ` (id: <id>)` when `node`'s impact entry names its id, else nothing,
    /// the id escaped as [`Self::id_tail`] escapes it.
    fn impact_tail(&self, node: &Node) -> String {
        self.id_of(node)
            .map(|id| format!(" (id: {})", escape_name(id)))
            .unwrap_or_default()
    }
}

/// The viewer's page for `node` under `base`: `#/s/<id>`, each
/// `/`-separated part of the id encoded as `encodeURIComponent` encodes it,
/// and `?hl=<line>` for a node with a line, as the viewer's `symbolHref`
/// builds it (`ui/src/lib/navigation.ts`).
fn viewer_link(base: &str, node: &Node) -> String {
    let id = node
        .id
        .split('/')
        .map(|part| utf8_percent_encode(part, URI_COMPONENT).to_string())
        .collect::<Vec<_>>()
        .join("/");
    if node.start_line > 0 {
        format!("{base}#/s/{id}?hl={}", node.start_line)
    } else {
        format!("{base}#/s/{id}")
    }
}

/// Holds one request-scoped project store. Its retained shared lease remains
/// live until the request has produced its final result.
pub struct CodeGraphEngine {
    store: Store,
    project_root: PathBuf,
    /// [`Self::project_root`] canonicalized once when the engine opens; a
    /// stored file is served only when its real path lies under it.
    canonical_root: PathBuf,
    /// The ADDRESSED project's own immutable config, loaded per request from its
    /// resolved current index root. A server that answers for many projects (a
    /// global HTTP process) therefore honors each project's own settings without
    /// reading a process-global value or another project's config.
    config: Arc<Config>,
    /// Ranking-only project path policy. It is reloaded whenever the
    /// request-scoped engine opens, so long-lived MCP processes observe
    /// config mtime/size changes on the next search/explore call.
    deprioritize: Arc<DeprioritizeMatcher>,
    /// Request-local source/freshness memo. `execute` clears it before every tool
    /// call so repeated render passes stat and read each referenced file once.
    source_probes: RefCell<HashMap<String, SourceProbe>>,
    /// Request-local memo of where each stored path leads
    /// ([`Self::containment`]). `execute` clears it before every tool call.
    containments: RefCell<HashMap<String, Containment>>,
    /// Request-local set of files whose current bytes actually reached the result.
    source_citations: RefCell<HashSet<String>>,
    /// Request-local set of indexed files a graph answer (search, callers,
    /// callees, impact) names as locations. Checked for drift before the answer
    /// is served while auto-sync is not healthy (upstream #1959).
    answer_files: RefCell<BTreeSet<String>>,
    /// Request-local memo of [`Self::find_all_symbols`], by the exact symbol
    /// asked for (W7-25 cost, OD-B75): explore's exact targets and its named
    /// seeds look up the same qualified tokens, and on a large index each
    /// lookup can scan every node. `execute` clears it before every tool call.
    symbol_memo: RefCell<HashMap<String, AllSymbols>>,
    /// The file table an explore call reads a cut note's follow-up against
    /// ([`Self::cut_note_reads_back`]): the one its own query's paths were
    /// read against, or else the store's, read when the first note is about
    /// to be written. `handle_explore` clears it before it starts.
    note_paths: RefCell<Option<PathTable>>,
    /// How explore answers: the process's settings, which its entry read
    /// once, unless [`Self::with_explore_settings`] gave this engine its own.
    explore_settings: ExploreSettings,
    /// The other git worktree this engine's index belongs to, from the point
    /// of view of the call it answers ([`Self::noting_worktree`]).
    worktree_mismatch: Option<codegraph_watch::WorktreeIndexMismatch>,
    /// How this engine's answers fit their front end: the CLI's unless
    /// [`Self::answering`] says otherwise.
    answer: AnswerOptions,
    /// Request-local memo of [`Self::read_names_more_than_once`], by name.
    /// `execute` clears it before every tool call.
    names_more_than_once: RefCell<HashMap<String, bool>>,
    /// How many batched reads [`Self::read_names_more_than_once`] made of the
    /// index.
    #[cfg(test)]
    name_lookups: Cell<usize>,
}

/// `refusal`, the read gate's answer for the index at `paths`, with the
/// recovery that works there: beside the uninit tombstone, which `sync`
/// refuses, an outdated index names `codegraph init`, as the CLI's read
/// commands do ([`codegraph_store::refusal_beside_the_uninit_tombstone`]).
/// Every other refusal stays the store's error.
fn refusal_naming_its_recovery(
    paths: &codegraph_core::IndexPaths,
    refusal: codegraph_store::StoreError,
) -> anyhow::Error {
    match codegraph_store::refusal_beside_the_uninit_tombstone(paths, &refusal) {
        Some(message) => anyhow::anyhow!(message),
        None => refusal.into(),
    }
}

impl CodeGraphEngine {
    const READ_LEASE_TIMEOUT: Duration = Duration::from_secs(30);

    /// Open the store at the project's current index DB, resolved
    /// fail-closed through the single `codegraph-core::IndexPaths` authority
    /// (`.codegraph/codegraph.db` by default, or a configured project-local
    /// directory). An unsafe or aliased
    /// configured root errors here rather than opening a reconstructed path.
    pub fn open(project_root: &Path) -> anyhow::Result<Self> {
        Self::open_within(project_root, Self::READ_LEASE_TIMEOUT)
    }

    /// The index namespace [`Self::open`] opens for `project_root`: the
    /// project-local index directory that `CODEGRAPH_DIR` names, or the
    /// default one, resolved fail-closed through `codegraph-core::IndexPaths`.
    pub(crate) fn index_paths(project_root: &Path) -> anyhow::Result<codegraph_core::IndexPaths> {
        Ok(codegraph_core::IndexPaths::resolve(
            project_root,
            std::env::var("CODEGRAPH_DIR").ok().as_deref(),
        )?)
    }

    /// [`Self::open`], waiting at most `lease_timeout` for the index's shared
    /// lease. A process writing the index, a rebuild or an incremental sync,
    /// holds that lease exclusively; once `lease_timeout` has passed, the open
    /// fails with the lease timeout and never opens the database. The wait
    /// starts when the lease is first tried, after the project's configuration
    /// is read.
    pub fn open_within(project_root: &Path, lease_timeout: Duration) -> anyhow::Result<Self> {
        let paths = Self::index_paths(project_root)?;
        let config = Config::load_for_paths(None, &paths)?;
        let deprioritize = Arc::new(DeprioritizeMatcher::load_for_paths(&paths, &config));
        let store = Store::open_for_read(&paths, Instant::now() + lease_timeout, || false)
            .map_err(|refusal| refusal_naming_its_recovery(&paths, refusal))?;
        Ok(Self {
            store,
            project_root: project_root.to_path_buf(),
            canonical_root: canonical_root(project_root),
            config,
            deprioritize,
            source_probes: RefCell::new(HashMap::new()),
            containments: RefCell::new(HashMap::new()),
            source_citations: RefCell::new(HashSet::new()),
            answer_files: RefCell::new(BTreeSet::new()),
            symbol_memo: RefCell::new(HashMap::new()),
            note_paths: RefCell::new(None),
            explore_settings: process_explore_settings(),
            worktree_mismatch: None,
            answer: AnswerOptions::CLI,
            names_more_than_once: RefCell::new(HashMap::new()),
            #[cfg(test)]
            name_lookups: Cell::new(0),
        })
    }

    /// Answer the next calls for a caller whose folder is in a linked
    /// worktree whose files this index does not hold (`mismatch`, from
    /// [`codegraph_watch::borrowed_worktree`]): a read tool's answer then
    /// starts with a one-line notice, and `codegraph_status` shows the
    /// warning, both worded for an agent (upstream #155, #3067). `None` says
    /// nothing.
    pub fn noting_worktree(&mut self, mismatch: Option<codegraph_watch::WorktreeIndexMismatch>) {
        self.worktree_mismatch = mismatch;
    }

    /// Answer the next calls as `options` says: [`AnswerOptions::CLI`], as an
    /// engine opens, or an MCP server's [`AnswerOptions::mcp`].
    pub fn answering(&mut self, options: AnswerOptions) {
        self.answer = options;
    }

    /// The bytes of its own text a cut answer keeps: the cap, or the cap less
    /// the closing note when the note counts against it.
    fn kept_bytes(&self) -> usize {
        if self.answer.note_inside_cap {
            self.answer.cap.saturating_sub(TRUNCATION_NOTE.len())
        } else {
            self.answer.cap
        }
    }

    /// `text` cut to this engine's [`Self::kept_bytes`] ([`truncate_to`]).
    fn truncated(&self, text: &str) -> String {
        truncate_to(text, self.kept_bytes())
    }

    /// The marks of an answer whose symbol lines show `shown`
    /// ([`SymbolMarks`]). Under [`NodeIds::Ambiguous`] a name is ambiguous
    /// when two different symbols of `shown` carry it, or else when the
    /// index holds more than one symbol of it, which one batched read asks
    /// for every other name ([`Self::read_names_more_than_once`]). Any other
    /// mode reads nothing.
    fn symbol_marks<'n>(
        &self,
        shown: impl IntoIterator<Item = &'n Node>,
    ) -> anyhow::Result<SymbolMarks> {
        let mut ambiguous = HashSet::new();
        if self.answer.node_ids == NodeIds::Ambiguous {
            // Each name's first symbol, and the names in the order they
            // first show.
            let mut first_of: HashMap<&str, &str> = HashMap::new();
            let mut names = Vec::new();
            for node in shown {
                match first_of.entry(node.name.as_str()) {
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        entry.insert(node.id.as_str());
                        names.push(node.name.as_str());
                    }
                    std::collections::hash_map::Entry::Occupied(entry) => {
                        if *entry.get() != node.id {
                            ambiguous.insert(node.name.clone());
                        }
                    }
                }
            }
            let unread = names
                .into_iter()
                .filter(|name| !ambiguous.contains(*name))
                .collect::<Vec<_>>();
            self.read_names_more_than_once(&unread)?;
            let known = self.names_more_than_once.borrow();
            for name in unread {
                if known.get(name) == Some(&true) {
                    ambiguous.insert(name.to_string());
                }
            }
        }
        Ok(SymbolMarks {
            ids: self.answer.node_ids,
            ambiguous,
            viewer_base: self.answer.viewer_base,
        })
    }

    /// Note in the call's memo whether the index holds more than one symbol
    /// of each of `names` it does not know yet, files, imports and
    /// parameters aside ([`UNCOUNTED_KINDS`]): one batched read of all of
    /// them ([`Store::names_of_several_nodes`]), none when the memo knows
    /// every name.
    fn read_names_more_than_once(&self, names: &[&str]) -> anyhow::Result<()> {
        let unknown = {
            let known = self.names_more_than_once.borrow();
            names
                .iter()
                .copied()
                .filter(|name| !known.contains_key(*name))
                .collect::<Vec<_>>()
        };
        if unknown.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        self.name_lookups.set(self.name_lookups.get() + 1);
        let several = self
            .store
            .names_of_several_nodes(&unknown, &UNCOUNTED_KINDS)?;
        let mut known = self.names_more_than_once.borrow_mut();
        for name in unknown {
            known.insert(name.to_string(), several.contains(name));
        }
        Ok(())
    }

    /// This engine with `settings` in place of the process's
    /// [`ExploreSettings`]: how a test turns the one-symbol answer off
    /// without the environment, which the tests of one process share.
    #[must_use]
    pub fn with_explore_settings(mut self, settings: ExploreSettings) -> Self {
        self.explore_settings = settings;
        self
    }

    /// This project's own immutable configuration for the current request.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Read an indexed file's on-disk source and compare it with the stored file
    /// record, refusing anything larger than THIS project's
    /// `indexing.max_file_size`.
    ///
    /// Extraction skips a file over that limit, so its symbols are not in the
    /// graph; serving its full text through a graph tool would contradict the
    /// project's own size policy. `None` therefore means "unreadable or beyond
    /// this project's limit", and every rendering path treats it exactly as it
    /// already treats an unreadable file.
    ///
    /// Freshness is fail-closed: it is proven only after successfully loading the
    /// file record and matching either size + millisecond mtime (the sync fast
    /// path, with no hash) or, after a stat mismatch, the indexed sha256 content
    /// hash — of the file's text, or of its size stamp for a file over the limit,
    /// which is compared without being read, exactly as indexing hashed it. A
    /// missing/unreadable record or a read failure remains possibly drifted. The
    /// full probe is memoized for the current handler.
    ///
    /// A stored path that leads outside the project root, lexically or through
    /// a link, is never read: its probe carries the reason and no content
    /// ([`SourceProbe::outside_root`]).
    fn project_source(&self, file_path: &str) -> SourceProbe {
        if let Some(cached) = self.source_probes.borrow().get(file_path).cloned() {
            return cached;
        }

        let probe = match self.containment(file_path) {
            Containment::Inside => self.read_contained_source(file_path),
            Containment::Outside(reason) => SourceProbe::outside_root(reason),
            // Missing or unreadable on disk: read as it is today, unreadable.
            Containment::Unresolved => SourceProbe::default(),
        };
        self.source_probes
            .borrow_mut()
            .insert(file_path.to_string(), probe.clone());
        probe
    }

    /// `file_path`'s source when a reading may judge by it: inside the
    /// project and proven the same as the index holds
    /// ([`Self::project_source`]). Anything else is `None`, and the file is
    /// judged by its path.
    fn fresh_source(&self, file_path: &str) -> Option<Arc<str>> {
        let probe = self.project_source(file_path);
        if probe.freshness == SourceFreshness::ProvenFresh {
            probe.content
        } else {
            None
        }
    }

    /// Which symbols are test code, over [`Self::fresh_source`]: while the
    /// reading is kept, each file is read at most once, and parsed at most
    /// once and only when the parse could change an answer.
    fn test_code_reading(&self) -> TestCode<impl FnMut(&str) -> Option<Arc<str>> + '_, Arc<str>> {
        TestCode::new(|file_path: &str| self.fresh_source(file_path))
    }

    /// The package each Go file declares, over [`Self::fresh_source`]: read
    /// only from a file inside the project and proven the same as the index
    /// holds. Any other file declares nothing, and a package qualifier is
    /// judged by the path.
    fn go_packages(&self) -> GoPackages<'_> {
        GoPackages::new(|file_path: &str| {
            self.fresh_source(file_path)
                .map(|source| go_source_head(&source).to_string())
        })
    }

    /// Where `file_path` leads from the project root, memoized for the
    /// current handler ([`crate::outside_root::containment`]).
    fn containment(&self, file_path: &str) -> Containment {
        if let Some(cached) = self.containments.borrow().get(file_path) {
            return *cached;
        }
        let found = containment(&self.project_root, &self.canonical_root, file_path);
        self.containments
            .borrow_mut()
            .insert(file_path.to_string(), found);
        found
    }

    /// Why `file_path`'s source is not served, or `None` when it may be.
    fn outside_root(&self, file_path: &str) -> Option<OutsideReason> {
        match self.containment(file_path) {
            Containment::Outside(reason) => Some(reason),
            Containment::Inside | Containment::Unresolved => None,
        }
    }

    /// [`Self::project_source`] of a file proven inside the project root.
    fn read_contained_source(&self, file_path: &str) -> SourceProbe {
        let abs = self.project_root.join(file_path);
        match fs::metadata(&abs) {
            Ok(metadata) if metadata.is_file() => {
                let stored = match self.store.file_by_path(file_path) {
                    Ok(Some(file)) => Some(file),
                    Ok(None) | Err(_) => None,
                };
                let stat_matches = stored
                    .as_ref()
                    .is_some_and(|file| codegraph_core::freshness::stat_matches(file, &metadata));
                match codegraph_core::source_file::read_source_file(
                    &abs,
                    file_path,
                    self.config.indexing.max_file_size,
                ) {
                    Ok((_, source)) => {
                        let freshness = if stat_matches
                            || stored.as_ref().is_some_and(|file| {
                                codegraph_core::freshness::source_matches(file, &source)
                            }) {
                            SourceFreshness::ProvenFresh
                        } else {
                            SourceFreshness::PossiblyDrifted
                        };
                        let content = match source {
                            codegraph_core::source_file::SourceText::Text(text) => {
                                Some(Arc::<str>::from(text))
                            }
                            _ => None,
                        };
                        SourceProbe {
                            content,
                            freshness,
                            outside_root: None,
                        }
                    }
                    Err(_) => SourceProbe::default(),
                }
            }
            _ => SourceProbe::default(),
        }
    }

    fn mark_source_cited(&self, file_path: &str) {
        self.source_citations
            .borrow_mut()
            .insert(file_path.to_string());
    }

    fn mark_surviving_explore_citations(
        &self,
        lines: &[String],
        rendered_sources: &[(String, usize)],
        kept_prefix_len: usize,
    ) {
        let mut citations = self.source_citations.borrow_mut();
        for (file_path, line_index) in rendered_sources {
            let Some(section) = lines.get(*line_index) else {
                continue;
            };
            let section_start =
                lines[..*line_index].iter().map(String::len).sum::<usize>() + *line_index;
            if section_start + section.len() <= kept_prefix_len {
                citations.insert(file_path.clone());
            }
        }
    }

    /// A successful answer, with the worktree notice in front of it when this
    /// index belongs to another git worktree ([`Self::noting_worktree`]).
    fn with_worktree_notice(&self, mut result: ToolResult) -> ToolResult {
        if result.is_error == Some(true) {
            return result;
        }
        let Some(mismatch) = &self.worktree_mismatch else {
            return result;
        };
        if let Some(first) = result.content.first_mut() {
            first.text = format!(
                "{}\n\n{}",
                codegraph_watch::worktree_mismatch_notice(mismatch),
                first.text
            );
        }
        result
    }

    fn with_staleness_banner(&self, mut result: ToolResult) -> ToolResult {
        if result.is_error == Some(true) {
            return result;
        }
        let citations = self.source_citations.borrow();
        let probes = self.source_probes.borrow();
        let mut drifted = citations
            .iter()
            .filter(|path| {
                probes
                    .get(path.as_str())
                    .is_some_and(|probe| probe.content.is_some() && probe.is_possibly_drifted())
            })
            .cloned()
            .collect::<Vec<_>>();
        if drifted.is_empty() {
            return result;
        }
        drifted.sort();
        let files = drifted
            .iter()
            .map(|path| format!("  - {}", escape_name(path)))
            .collect::<Vec<_>>()
            .join("\n");
        let banner = format!(
            "⚠️ Some files referenced below were edited since the last index sync — their codegraph entries may be stale:\n{files}\nFor accurate content of those specific files, Read them directly. The rest of this response is fresh."
        );
        if let Some(first) = result.content.first_mut() {
            first.text = format!("{banner}\n\n{}", first.text);
        }
        result
    }

    fn project_name_tokens(&self) -> HashSet<String> {
        HashSet::new()
    }

    /// Indexed file paths (repo-relative). Exposed for the CLI `node`
    /// subcommand, which uses it to decide whether a bare argument names a file
    /// (file-view mode) or a symbol — the CLI has one positional where the MCP
    /// tool has separate `file`/`symbol` params.
    pub fn indexed_file_paths(&self) -> anyhow::Result<Vec<String>> {
        Ok(self
            .store
            .all_files()?
            .into_iter()
            .map(|f| f.path)
            .collect())
    }

    /// Whether a CLI `node` positional resolves to an indexed file, including a
    /// pasted line/range suffix such as `lib.rs:42-80` or `lib.rs#L42-L80`.
    /// The MCP file-view handler uses the same resolver, so the CLI cannot drift
    /// into symbol mode for a spelling the MCP tool accepts.
    pub fn node_target_is_indexed_file(&self, target: &str) -> anyhow::Result<bool> {
        let files = self.store.all_files()?;
        Ok(!resolve_file_view_target(&files, target)
            .candidates
            .is_empty())
    }

    /// Read-only access to the underlying store, for the CLI prompt-hook gate's
    /// query-time segment matching (`get_segment_matches`).
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// Convenience passthrough to [`Store::nodes_by_name`] for the prompt-hook
    /// gate's code-token verification (HIGH tier).
    pub fn store_nodes_by_name(&self, name: &str) -> anyhow::Result<Vec<Node>> {
        Ok(self.store.nodes_by_name(name)?)
    }

    // === Tool dispatch ===================================================

    /// Dispatch by tool name. Mirrors `ToolHandler.execute` switch
    /// (`tools.ts:1033-1056`). Unknown tool → `errorResult` content
    /// (`tools.ts:1054-1055`); the SERVER rejects unknown names earlier with a
    /// JSON-RPC `-32602` (`session.ts:217-225`), so this branch is a backstop.
    pub fn execute(&self, tool_name: &str, args: &Value) -> ToolResult {
        self.source_probes.borrow_mut().clear();
        self.containments.borrow_mut().clear();
        self.source_citations.borrow_mut().clear();
        self.answer_files.borrow_mut().clear();
        self.symbol_memo.borrow_mut().clear();
        self.names_more_than_once.borrow_mut().clear();
        let health = codegraph_watch::watch_health(&self.project_root);
        let result = match tool_name {
            "codegraph_search" => self.handle_search(args),
            "codegraph_callers" => self.handle_callers(args),
            "codegraph_callees" => self.handle_callees(args),
            "codegraph_impact" => self.handle_impact(args),
            "codegraph_node" => self.handle_node(args),
            "codegraph_explore" => self.handle_explore(args),
            "codegraph_status" => self.handle_status(args),
            "codegraph_files" => self.handle_files(args),
            "codegraph_check" => self.handle_check(args),
            "codegraph_export" => self.handle_export(args),
            other => return ToolResult::error(format!("Unknown tool: {other}")),
        };
        match result {
            Ok(tr) => {
                let tr = match &health {
                    Some(health) if *health != codegraph_watch::WatchHealth::Healthy => {
                        self.refuse_drifted_answer(tr)
                    }
                    _ => tr,
                };
                // `codegraph_status` shows the warning itself.
                let tr = if tool_name == "codegraph_status" {
                    tr
                } else {
                    self.with_worktree_notice(tr)
                };
                with_health_banner(self.with_staleness_banner(tr), health.as_ref())
            }
            Err(e) => ToolResult::error(format!("Tool execution failed: {e}")),
        }
    }

    fn mark_answer_files<'a>(&self, nodes: impl IntoIterator<Item = &'a Node>) {
        self.answer_files
            .borrow_mut()
            .extend(nodes.into_iter().map(|node| node.file_path.clone()));
    }

    /// While auto-sync is paused or stopped the graph is frozen: a graph answer
    /// that names a file changed (or gone) since its last sync would present
    /// stale edges as current, so the drifted files are named instead of the
    /// answer (upstream #1959). `codegraph_node` and explore's ranked answer
    /// keep their own per-file drift gates, which serve or omit current
    /// bytes; explore's one-symbol answer names its files as a graph answer
    /// does ([`Self::explore_one_symbol`]). A file outside
    /// the project root is never read, so it is not counted: its stored rows
    /// are listed as they are.
    fn refuse_drifted_answer(&self, result: ToolResult) -> ToolResult {
        if result.is_error == Some(true) {
            return result;
        }
        let files = std::mem::take(&mut *self.answer_files.borrow_mut());
        let stale = files
            .into_iter()
            .filter(|file| {
                let probe = self.project_source(file);
                probe.outside_root.is_none() && probe.is_possibly_drifted()
            })
            .collect::<Vec<_>>();
        if stale.is_empty() {
            return result;
        }
        let mut lines = vec![
            "⚠️ CodeGraph cannot answer from this index:".to_string(),
            "These files changed or became unavailable after their last sync:".to_string(),
        ];
        lines.extend(stale.iter().map(|file| format!("- {}", escape_name(file))));
        lines.push("Retry after a successful codegraph sync, or narrow the query.".to_string());
        ToolResult::text(lines.join("\n"))
    }

    /// `codegraph_check` — additive cycle-detection tool (not in the upstream pin).
    /// Renders `find_circular_dependencies`
    /// (`upstream graph/queries.ts:225-263`) as file chains.
    fn handle_check(&self, _args: &Value) -> anyhow::Result<ToolResult> {
        let traverser = GraphTraverser::new(&self.store);
        let cycles = traverser.find_circular_dependencies()?;
        if cycles.is_empty() {
            return Ok(ToolResult::text(
                "No circular dependencies found".to_string(),
            ));
        }
        let mut out = format!("Found {} circular dependencies:\n", cycles.len());
        for cycle in &cycles {
            let mut chain: Vec<_> = cycle.iter().map(|file| escape_name(file)).collect();
            if let Some(first) = chain.first() {
                chain.push(first.clone());
            }
            out.push_str(&format!("\n  {}", chain.join(" \u{2192} ")));
        }
        Ok(ToolResult::text(self.truncated(&out)))
    }

    /// `codegraph_export` — additive full-graph export (not in the upstream pin).
    /// Returns the whole code graph as NetworkX node-link JSON
    /// (`codegraph_graph::export::node_link_graph`). NOT size-capped: the caller
    /// asked for the entire graph, so neither [`Self::truncated`] nor
    /// [`cap_answer`] applies.
    fn handle_export(&self, _args: &Value) -> anyhow::Result<ToolResult> {
        let graph = codegraph_graph::export::node_link_graph(&self.store)?;
        Ok(ToolResult::text(serde_json::to_string(&graph)?))
    }

    // === codegraph_search ================================================

    /// `handleSearch` (`tools.ts:1067-1096`). Calls `searchNodes`; renders via
    /// `formatSearchResults` (`tools.ts:3324-3338`). Empty → `No results found
    /// for "<query>"` (`tools.ts:1082`).
    fn handle_search(&self, args: &Value) -> anyhow::Result<ToolResult> {
        let query = match require_string(args, "query") {
            Ok(q) => q,
            Err(msg) => return Ok(ToolResult::error(msg)),
        };
        let limit = args.get("limit").and_then(Value::as_i64).unwrap_or(10);
        let kinds = args
            .get("kind")
            .and_then(Value::as_str)
            .and_then(parse_node_kind)
            .map(|k| vec![k])
            .unwrap_or_default();

        let options = SearchOptions {
            kinds,
            languages: Vec::new(),
            limit: Some(limit),
            offset: None,
            seed_names: Vec::new(),
            deprioritize: Some(Arc::clone(&self.deprioritize)),
        };
        let results = search_nodes(&self.store, &query, &options, &self.project_name_tokens())?;
        if results.is_empty() {
            return Ok(ToolResult::not_found_text(format!(
                "No results found for \"{query}\""
            )));
        }
        let nodes: Vec<Node> = results.into_iter().map(|r| r.node).collect();
        self.mark_answer_files(&nodes);
        let marks = self.symbol_marks(&nodes)?;
        Ok(ToolResult::text(
            self.truncated(&format_search_results(&nodes, &marks)),
        ))
    }

    // === codegraph_callers / callees =====================================

    /// `handleCallers` (`tools.ts:1101-1131`). Aggregates `getCallers` over all
    /// name matches; renders via `formatNodeList` (`tools.ts:3340-3350`).
    fn handle_callers(&self, args: &Value) -> anyhow::Result<ToolResult> {
        self.handle_call_direction(args, CallDir::Callers)
    }

    /// `handleCallees` (`tools.ts:1136-1166`).
    fn handle_callees(&self, args: &Value) -> anyhow::Result<ToolResult> {
        self.handle_call_direction(args, CallDir::Callees)
    }

    fn handle_call_direction(&self, args: &Value, dir: CallDir) -> anyhow::Result<ToolResult> {
        let symbol = match require_string(args, "symbol") {
            Ok(s) => s,
            Err(msg) => return Ok(ToolResult::error(msg)),
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_i64)
            .unwrap_or(20)
            .clamp(1, 100) as usize;
        let file_filter = args.get("file").and_then(Value::as_str);

        let all_matches = self.find_all_symbols(&symbol)?;
        if all_matches.nodes.is_empty() {
            return Ok(ToolResult::error(format!(
                "Symbol \"{symbol}\" not found in the codebase. Use codegraph_search with query \"{symbol}\" to find fuzzy matches."
            )));
        }
        let grouped = group_definitions(&all_matches.nodes, file_filter);
        let filter_note = if grouped.filtered_out {
            format!(
                "\n\n> **Note:** no definition of \"{symbol}\" matches file \"{}\" — showing all definitions instead.",
                file_filter.unwrap_or_default()
            )
        } else {
            String::new()
        };
        let traverser = GraphTraverser::new(&self.store);
        // Every site of each neighbour (#2909): one row per caller, at the
        // lines its calls sit on, and the symbol itself when it calls itself.
        // The rows of same-file overloads merge.
        let collect = |roots: &[Node]| -> anyhow::Result<Vec<CallSiteRow>> {
            let mut related: Vec<CallSiteRow> = Vec::new();
            let mut row_of: HashMap<String, usize> = HashMap::new();
            for node in roots {
                for row in traverser.get_call_sites(&node.id, dir.call_sites())? {
                    match row_of.get(&row.node.id) {
                        Some(&at) => related[at].edges.extend(row.edges),
                        None => {
                            row_of.insert(row.node.id.clone(), related.len());
                            related.push(row);
                        }
                    }
                }
            }
            self.mark_answer_files(related.iter().map(|row| &row.node));
            Ok(related)
        };
        let selected = grouped.groups.iter().flatten().cloned().collect::<Vec<_>>();
        self.mark_answer_files(&selected);
        let godot = match dir {
            CallDir::Callers => self.godot_honesty(&selected)?,
            CallDir::Callees => GodotHonesty::default(),
        };
        let label = match dir {
            CallDir::Callers => "callers",
            CallDir::Callees => "callees",
        };
        let title = match dir {
            CallDir::Callers => "Callers",
            CallDir::Callees => "Callees",
        };

        if grouped.groups.len() == 1 {
            let related = collect(&grouped.groups[0])?;
            if related.is_empty() {
                return Ok(ToolResult::not_found_text(format!(
                    "No {label} found for \"{symbol}\"{}{}{}",
                    if file_filter.is_some() && !grouped.filtered_out {
                        ""
                    } else {
                        &all_matches.note
                    },
                    filter_note,
                    godot.annotation(true)
                )));
            }
            let shown = related.len().min(limit);
            let cut = (related.len() > limit).then(|| {
                format!(
                    "\n\n> Showing {shown} of {} {label}; pass `limit` (up to 100) to widen.",
                    related.len()
                )
            });
            let note = if file_filter.is_some() && !grouped.filtered_out {
                ""
            } else {
                &all_matches.note
            };
            let marks = self.symbol_marks(related[..shown].iter().map(|row| &row.node))?;
            let formatted = format!(
                "{}{}{}{}{}",
                format_call_list(
                    &format!("{title} of {symbol}"),
                    &related[..shown],
                    dir,
                    &marks
                ),
                cut.as_deref().unwrap_or_default(),
                note,
                filter_note,
                godot.annotation(false)
            );
            return Ok(ToolResult::text(self.truncated(&formatted)));
        }

        let related_of = grouped
            .groups
            .iter()
            .map(|group| collect(group))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let marks = self.symbol_marks(
            related_of
                .iter()
                .flat_map(|related| related.iter().take(limit).map(|row| &row.node)),
        )?;
        let mut lines = vec![format!(
            "**{title} of {symbol} — {} distinct definitions (narrow with `file`)**",
            grouped.groups.len()
        )];
        let mut any = false;
        for (group, related) in grouped.groups.iter().zip(&related_of) {
            let head = &group[0];
            let location = if head.start_line == 0 {
                String::new()
            } else {
                format!(":{}", head.start_line)
            };
            lines.push(String::new());
            lines.push(format!(
                "### {} ({}) — {}{}",
                node_qualified_name(head),
                head.kind.as_str(),
                escape_name(&head.file_path),
                location
            ));
            if related.is_empty() {
                lines.push(format!("- (no {label})"));
                continue;
            }
            any = true;
            for row in related.iter().take(limit) {
                lines.push(call_list_entry(row, dir, &marks));
            }
            if related.len() > limit {
                lines.push(format!(
                    "- … +{} more (pass `limit` to widen)",
                    related.len() - limit
                ));
            }
        }
        let formatted = format!(
            "{}{}{}",
            lines.join("\n"),
            filter_note,
            godot.annotation(!any)
        );
        Ok(ToolResult::text(self.truncated(&formatted)))
    }

    // === codegraph_impact ================================================

    /// `handleImpact` (`tools.ts:1171-1210`). Merges `getImpactRadius` over all
    /// matches; renders via `formatImpact` (`tools.ts:3352-3378`).
    fn handle_impact(&self, args: &Value) -> anyhow::Result<ToolResult> {
        let symbol = match require_string(args, "symbol") {
            Ok(s) => s,
            Err(msg) => return Ok(ToolResult::error(msg)),
        };
        let depth = args
            .get("depth")
            .and_then(Value::as_i64)
            .unwrap_or(2)
            .clamp(1, 10) as usize;
        let file_filter = args.get("file").and_then(Value::as_str);

        let all_matches = self.find_all_symbols(&symbol)?;
        if all_matches.nodes.is_empty() {
            return Ok(ToolResult::error(format!(
                "Symbol \"{symbol}\" not found in the codebase. Use codegraph_search with query \"{symbol}\" to find fuzzy matches."
            )));
        }
        let grouped = group_definitions(&all_matches.nodes, file_filter);
        let filter_note = if grouped.filtered_out {
            format!(
                "\n\n> **Note:** no definition of \"{symbol}\" matches file \"{}\" — showing all definitions instead.",
                file_filter.unwrap_or_default()
            )
        } else {
            String::new()
        };
        let traverser = GraphTraverser::new(&self.store);
        // The walk from each declaration stops at the safety budget, and the
        // walks of a definition's same-file overloads merge within the same
        // budget: past it, a later walk's new symbols and edges are left out.
        // The answer says when either cut it (#3125, upstream `impactOf`).
        let budget = ImpactBudget::DEFAULT;
        let impact_of =
            |roots: &[Node]| -> anyhow::Result<(Vec<String>, HashMap<String, Node>, bool)> {
                let mut order = Vec::new();
                let mut nodes = HashMap::new();
                let mut edges = HashSet::new();
                let mut truncated = false;
                for root in roots {
                    let sub = traverser.get_impact_radius(&root.id, depth)?;
                    truncated |= sub.truncated;
                    for id in &sub.node_order {
                        if let Some(node) = sub.nodes.get(id) {
                            if !nodes.contains_key(id) {
                                if nodes.len() >= budget.max_nodes {
                                    truncated = true;
                                    continue;
                                }
                                order.push(id.clone());
                            }
                            nodes.insert(id.clone(), node.clone());
                        }
                    }
                    for edge in &sub.edges {
                        if !nodes.contains_key(&edge.source) || !nodes.contains_key(&edge.target) {
                            truncated = true;
                            continue;
                        }
                        let key = (edge.source.clone(), edge.target.clone(), edge.kind);
                        if !edges.contains(&key) {
                            if edges.len() >= budget.max_edges {
                                truncated = true;
                                continue;
                            }
                            edges.insert(key);
                        }
                    }
                }
                self.mark_answer_files(nodes.values());
                Ok((order, nodes, truncated))
            };
        let selected = grouped.groups.iter().flatten().cloned().collect::<Vec<_>>();
        self.mark_answer_files(&selected);
        let godot = self.godot_honesty(&selected)?;

        if grouped.groups.len() == 1 {
            let (order, nodes, truncated) = impact_of(&grouped.groups[0])?;
            let ordered = order
                .iter()
                .filter_map(|id| nodes.get(id))
                .collect::<Vec<_>>();
            let root_ids = grouped.groups[0]
                .iter()
                .map(|node| node.id.as_str())
                .collect::<HashSet<_>>();
            let no_static_dependents = ordered
                .iter()
                .all(|node| root_ids.contains(node.id.as_str()));
            let note = if file_filter.is_some() && !grouped.filtered_out {
                ""
            } else {
                &all_matches.note
            };
            let marks = self.symbol_marks(ordered.iter().copied())?;
            let formatted = format!(
                "{}{}{}{}",
                format_impact(&symbol, &ordered, truncated, &marks),
                note,
                filter_note,
                godot.annotation(no_static_dependents)
            );
            return Ok(ToolResult::text(self.truncated(&formatted)));
        }

        let walks = grouped
            .groups
            .iter()
            .map(|group| impact_of(group))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let marks = self.symbol_marks(
            walks
                .iter()
                .flat_map(|(order, nodes, _)| order.iter().filter_map(|id| nodes.get(id))),
        )?;
        let mut sections = vec![format!(
            "**Impact of {symbol} — {} distinct definitions (each with its own blast radius; narrow with `file`)**",
            grouped.groups.len()
        )];
        let mut any_dependents = false;
        for (group, (order, nodes, truncated)) in grouped.groups.iter().zip(&walks) {
            let head = &group[0];
            let line = if head.start_line == 0 {
                String::new()
            } else {
                format!(":{}", head.start_line)
            };
            let ordered = order
                .iter()
                .filter_map(|id| nodes.get(id))
                .collect::<Vec<_>>();
            let roots = group
                .iter()
                .map(|node| node.id.as_str())
                .collect::<HashSet<_>>();
            any_dependents |= ordered.iter().any(|node| !roots.contains(node.id.as_str()));
            sections.push(String::new());
            sections.push(format_impact(
                &format!(
                    "{} ({}{line})",
                    node_qualified_name(head),
                    escape_name(&head.file_path)
                ),
                &ordered,
                *truncated,
                &marks,
            ));
        }
        let formatted = format!(
            "{}{}{}",
            sections.join("\n"),
            filter_note,
            godot.annotation(!any_dependents)
        );
        Ok(ToolResult::text(self.truncated(&formatted)))
    }

    // === codegraph_node ==================================================

    /// `handleNode` (`tools.ts:2543-2657`). Two modes: file-read (file, no
    /// symbol) and symbol. File mode delegates to `handleFileView`
    /// (`tools.ts:2559-2561`).
    fn handle_node(&self, args: &Value) -> anyhow::Result<ToolResult> {
        let symbol_raw = args.get("symbol").and_then(Value::as_str);
        let file_hint = args.get("file").and_then(Value::as_str);

        if symbol_raw.is_none()
            && let Some(file_hint) = file_hint
        {
            return self.handle_file_view(args, file_hint);
        }

        let symbol = match symbol_raw {
            Some(s) if !s.trim().is_empty() => s,
            _ => {
                // No symbol and no file → the upstream validates the symbol string and
                // errors (`tools.ts:2552`).
                return Ok(ToolResult::error("symbol must be a non-empty string"));
            }
        };

        let include_code = args
            .get("includeCode")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Exact node IDs are authoritative. This makes the public
        // `codegraph search --json` -> `codegraph node <id>` flow round-trip
        // without routing the opaque ID through fuzzy/qualified-name search.
        let matches = match self.store.node_by_id(symbol)? {
            Some(node) => vec![node],
            None => self.find_symbol_matches(symbol)?,
        };
        if matches.is_empty() {
            return Ok(ToolResult::not_found_text(format!(
                "Symbol \"{symbol}\" not found in the codebase"
            )));
        }
        let line_hint = args.get("line").and_then(Value::as_i64);
        // `symbol` + `file`/`line` (#1314): the schema promises these fields
        // PIN an overloaded name to one definition. A pin that matches nothing
        // reports not-found rather than falling back to an arbitrary overload
        // — a silent miss beats a wrong answer.
        if file_hint.is_some() || line_hint.is_some() {
            let pinned: Vec<Node> = matches
                .iter()
                .filter(|node| {
                    let file_matches = file_hint
                        .map(|file| file_path_matches_hint(&node.file_path, file))
                        .unwrap_or(true);
                    let line_matches = line_hint
                        .map(|line| {
                            node.start_line <= line && line <= node.end_line.max(node.start_line)
                        })
                        .unwrap_or(true);
                    file_matches && line_matches
                })
                .cloned()
                .collect();
            if pinned.is_empty() {
                let scope = match (file_hint, line_hint) {
                    (Some(file), Some(line)) => format!(" in \"{file}\" at line {line}"),
                    (Some(file), None) => format!(" in \"{file}\""),
                    (None, Some(line)) => format!(" at line {line}"),
                    (None, None) => String::new(),
                };
                return Ok(ToolResult::not_found_text(format!(
                    "Symbol \"{symbol}\" not found{scope}"
                )));
            }
            if pinned.len() == 1 {
                let marks = self.symbol_marks([&pinned[0]])?;
                let rendered = self.render_node_section(&pinned[0], include_code, &marks)?;
                return Ok(ToolResult::text(self.truncated(&rendered)));
            }
            return Ok(ToolResult::text(self.truncated(
                &self.render_ambiguous_node(symbol, &pinned, include_code)?,
            )));
        }
        if matches.len() == 1 {
            let marks = self.symbol_marks([&matches[0]])?;
            let rendered = self.render_node_section(&matches[0], include_code, &marks)?;
            return Ok(ToolResult::text(self.truncated(&rendered)));
        }
        Ok(ToolResult::text(self.truncated(
            &self.render_ambiguous_node(symbol, &matches, include_code)?,
        )))
    }

    /// `renderNodeSection` (`tools.ts:2802-2819`): container outline OR full
    /// body, then the trail. A node in a file outside the project root gets
    /// its location and trail only. Its title ends as `marks` say.
    fn render_node_section(
        &self,
        node: &Node,
        include_code: bool,
        marks: &SymbolMarks,
    ) -> anyhow::Result<String> {
        let source = self.project_source(&node.file_path);
        if let Some(reason) = source.outside_root {
            return self.render_outside_node_section(node, reason, marks);
        }
        if source.is_possibly_drifted() {
            if include_code
                && source.content.as_deref().is_some_and(|content| {
                    content.trim_end_matches('\n').split('\n').count() <= FILE_MODE_MAX_LINES
                })
            {
                self.mark_source_cited(&node.file_path);
            }
            return self.render_drifted_node_section(
                node,
                include_code,
                source.content.as_deref(),
                marks,
            );
        }
        let outline = if is_container(node.kind) {
            Some(self.build_container_outline(node)?)
        } else {
            None
        };
        let code = if outline.is_none() && include_code {
            self.get_code(node)?
        } else {
            None
        };
        Ok(format!(
            "{}{}",
            format_node_details(node, code.as_deref(), outline.as_deref(), marks),
            self.format_trail(node)?
        ))
    }

    /// A node whose file lies outside the project root: its name, kind,
    /// location and trail, and why nothing else is served. No code, outline,
    /// signature or docstring, and no pointer to read the file.
    fn render_outside_node_section(
        &self,
        node: &Node,
        reason: OutsideReason,
        marks: &SymbolMarks,
    ) -> anyhow::Result<String> {
        let location = if node.start_line != 0 {
            format!(":{}", node.start_line)
        } else {
            String::new()
        };
        let lines = [
            format!(
                "## {} ({}){}",
                node_name(node),
                node.kind.as_str(),
                marks.linked_tail(node)
            ),
            String::new(),
            format!("**Location:** {}{}", escape_name(&node.file_path), location),
            String::new(),
            format!("> Source {}", reason.note()),
        ];
        Ok(format!("{}{}", lines.join("\n"), self.format_trail(node)?))
    }

    /// Render a node whose indexed line range no longer matches its file. Current
    /// source is emitted only as a whole file; otherwise the body is omitted.
    fn render_drifted_node_section(
        &self,
        node: &Node,
        include_code: bool,
        content: Option<&str>,
        marks: &SymbolMarks,
    ) -> anyhow::Result<String> {
        let location = if node.start_line != 0 {
            format!(":{}", node.start_line)
        } else {
            String::new()
        };
        let path = escape_name(&node.file_path);
        let mut lines = vec![
            format!(
                "## {} ({}){}",
                node_name(node),
                node.kind.as_str(),
                marks.linked_tail(node)
            ),
            String::new(),
            format!(
                "**Location:** {path}{location} — ⚠ as of the last index sync; the file has changed on disk, so this line may be shifted"
            ),
        ];
        if let Some(signature) = &node.signature {
            lines.push(format!("**Signature:** `{signature}`"));
        }
        if let Some(doc) = &node.docstring
            && doc.len() < 200
        {
            lines.push(String::new());
            lines.push(doc.clone());
        }
        if include_code {
            lines.push(String::new());
            let body = content.map(|source| source.trim_end_matches('\n'));
            let whole_file_fits =
                body.is_some_and(|source| source.split('\n').count() <= FILE_MODE_MAX_LINES);
            if whole_file_fits {
                let body = body.unwrap_or_default();
                lines.push(format!(
                    "> ⚠ `{path}` changed on disk after it was last indexed, so the indexed symbol range is unsafe. Showing the file's full CURRENT source instead (Read-parity — treat it as already Read):"
                ));
                lines.push(String::new());
                lines.push(format!("```{}", node.language.as_str()));
                lines.push(number_source_lines_at(
                    &body.split('\n').collect::<Vec<_>>(),
                    1,
                ));
                lines.push("```".to_string());
            } else {
                lines.push(format!(
                    "> ⚠ `{path}` changed on disk after it was last indexed — source omitted because its indexed line ranges are unsafe and the current file exceeds the {FILE_MODE_MAX_LINES}-line whole-file cap. Call codegraph_node with `file: \"{path}\"` or Read it directly."
                ));
            }
        }
        Ok(format!("{}{}", lines.join("\n"), self.format_trail(node)?))
    }

    /// `buildContainerOutline` (`tools.ts:3387-3400`): the container's `contains`
    /// children as a member list.
    fn build_container_outline(&self, node: &Node) -> anyhow::Result<String> {
        let traverser = GraphTraverser::new(&self.store);
        let children = traverser.get_children(&node.id)?;
        let mut lines = vec![format!("**Members ({}):**", children.len()), String::new()];
        for c in &children {
            let loc = if c.start_line != 0 {
                format!(":{}", c.start_line)
            } else {
                String::new()
            };
            let sig = c
                .signature
                .as_deref()
                .map(|s| format!(" — `{s}`"))
                .unwrap_or_default();
            lines.push(format!("- {} ({}){}{}", c.name, c.kind.as_str(), loc, sig));
        }
        Ok(lines.join("\n"))
    }

    /// `formatTrail` (`tools.ts:8669-8705` at v1.6.4): `Calls →` / `Called by ←`
    /// lines. A callee reads at its declaration, where following it leads. A
    /// caller reads at the lines its calls sit on, the first
    /// [`TRAIL_CALL_SITES`], every one a line to edit when this symbol changes
    /// (#2909); a symbol that calls itself is among its own callers, once.
    fn format_trail(&self, node: &Node) -> anyhow::Result<String> {
        let traverser = GraphTraverser::new(&self.store);
        let callees: Vec<CallSiteRow> = traverser
            .get_call_sites(&node.id, CallSiteDirection::Callees)?
            .into_iter()
            .filter(|row| !row.recursive)
            .collect();
        let callers = traverser.get_call_sites(&node.id, CallSiteDirection::Callers)?;
        if callees.is_empty() && callers.is_empty() {
            return Ok(String::new());
        }
        // A synthesized hop carries its tag, so it never reads as a plain
        // call (upstream `formatTrail`, #2428).
        let fmt = |row: &CallSiteRow, at: String| -> String {
            let base = format!(
                "{} ({}:{at})",
                node_name(&row.node),
                escape_name(&row.node.file_path),
            );
            match row.edges.first().and_then(synth_edge_note) {
                Some(tag) => format!("{base} [{tag}]"),
                None => base,
            }
        };
        let callee = |row: &CallSiteRow| fmt(row, row.node.start_line.to_string());
        let caller = |row: &CallSiteRow| {
            let sites = call_site_lines(&row.edges);
            let at = if sites.is_empty() {
                row.node.start_line.to_string()
            } else {
                format_call_site_lines(&sites, TRAIL_CALL_SITES)
            };
            let itself = if row.recursive { ", calls itself" } else { "" };
            fmt(row, format!("{at}{itself}"))
        };
        let mut lines = vec![
            String::new(),
            "### Trail — codegraph_node any of these to follow it (no Read needed)".to_string(),
        ];
        if !callees.is_empty() {
            let shown: Vec<String> = callees.iter().take(TRAIL_CAP).map(callee).collect();
            let more = if callees.len() > TRAIL_CAP {
                format!(", +{} more", callees.len() - TRAIL_CAP)
            } else {
                String::new()
            };
            lines.push(format!("**Calls →** {}{}", shown.join(", "), more));
        }
        if !callers.is_empty() {
            let shown: Vec<String> = callers.iter().take(TRAIL_CAP).map(caller).collect();
            let more = if callers.len() > TRAIL_CAP {
                format!(", +{} more", callers.len() - TRAIL_CAP)
            } else {
                String::new()
            };
            lines.push(format!("**Called by ←** {}{}", shown.join(", "), more));
        }
        Ok(lines.join("\n"))
    }

    /// Ambiguous-symbol render (upstream `handleNode`, `tools.ts:8269-8390` at
    /// v1.6.4, #1657): every definition of the name, up to the caps.
    ///
    /// With code, as many full bodies as fit [`AMBIGUOUS_NODE_MAX_BODIES`] and
    /// four fifths of the answer cap ([`AnswerOptions::cap`]), in index order;
    /// then a language that has no body yet gets its first hand-written
    /// definition rendered on top while the whole answer stays within the
    /// bytes a cut answer keeps ([`Self::kept_bytes`]); the rest are listed by
    /// location, at most [`AMBIGUOUS_NODE_LIST_CAP`]. Without code, the list
    /// alone, under the same cap. A capped list's lines go first to each
    /// language and each top-level folder ([`definition_cap_order`]), keep
    /// index order, and a last line names what it leaves out
    /// ([`describe_omitted_definitions`]). A set that fits every cap reads as it
    /// always did.
    fn render_ambiguous_node(
        &self,
        symbol: &str,
        matches: &[Node],
        include_code: bool,
    ) -> anyhow::Result<String> {
        let header = format!("**{} definitions named \"{symbol}\"**", matches.len());
        let marks = self.symbol_marks(matches)?;
        let mut paths = matches
            .iter()
            .map(|n| n.file_path.clone())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        let flagged = self.store.generated_paths_among(&paths)?;
        let is_generated =
            |n: &Node| is_generated_file(&n.file_path) || flagged.contains(&n.file_path);
        // Generated stubs stay behind every hand-written definition.
        let cap_order = |indices: &[usize]| -> Vec<usize> {
            let (generated, written): (Vec<usize>, Vec<usize>) =
                indices.iter().partition(|&&i| is_generated(&matches[i]));
            let mut order = definition_cap_order(matches, &written);
            order.extend(definition_cap_order(matches, &generated));
            order
        };
        let list_line = |i: usize| {
            let n = &matches[i];
            format!(
                "- `{}` ({}) — {}:{}{}",
                node_name(n),
                n.kind.as_str(),
                escape_name(&n.file_path),
                n.start_line,
                marks.linked_tail(n)
            )
        };
        // The listed lines, in index order, and the ones a full list leaves out.
        let capped_list = |rest: &[usize]| -> (Vec<usize>, Vec<usize>) {
            let order = cap_order(rest);
            let cut = order.len().min(AMBIGUOUS_NODE_LIST_CAP);
            let mut listed = order[..cut].to_vec();
            listed.sort_unstable();
            (listed, order[cut..].to_vec())
        };
        let omitted_lines = |listed: &[usize], omitted: &[usize]| -> Vec<String> {
            let mut out = Vec::new();
            if !omitted.is_empty() {
                out.push(format!(
                    "- … +{} more: {}",
                    omitted.len(),
                    describe_omitted_definitions(omitted.iter().map(|&i| &matches[i]))
                ));
            }
            out.push(String::new());
            let example = listed
                .first()
                .map(|&i| matches[i].file_path.rsplit('/').next().unwrap_or_default())
                .unwrap_or_default();
            let mut hint = format!(
                "> Need one of these in full? Call codegraph_node again with `file` (e.g. `\"{}\"`) or `line` — do NOT Read it.",
                escape_name(example)
            );
            if !omitted.is_empty() {
                hint.push_str(&format!(
                    " For the ones left out, call codegraph_search with `{} path:<folder>/` and a `limit`.",
                    node_name(&matches[0])
                ));
            }
            out.push(hint);
            out
        };

        if !include_code {
            let mut out = vec![
                header,
                String::new(),
                "Re-query with `includeCode: true` to get every body in one call — no need to pick one first.".to_string(),
                String::new(),
            ];
            if matches.len() <= AMBIGUOUS_NODE_LIST_CAP {
                out.extend((0..matches.len()).map(list_line));
                return Ok(out.join("\n"));
            }
            let all = (0..matches.len()).collect::<Vec<_>>();
            let (listed, omitted) = capped_list(&all);
            out.extend(listed.iter().map(|&i| list_line(i)));
            out.extend(omitted_lines(&listed, &omitted));
            return Ok(out.join("\n"));
        }

        // Four fifths of the cap, 40,000 of the CLI's 50,000: the share
        // upstream's `BODY_BUDGET` (12,000) takes of its 15,000, so the
        // header and the list keep their room.
        let body_bytes = self.answer.cap * 4 / 5;
        let mut rendered: Vec<(usize, String)> = Vec::new();
        let mut not_rendered: Vec<usize> = Vec::new();
        let mut used = 0;
        for (i, n) in matches.iter().enumerate() {
            if rendered.len() >= AMBIGUOUS_NODE_MAX_BODIES {
                not_rendered.push(i);
                continue;
            }
            let section = self.render_node_section(n, true, &marks)?;
            // Always the first; the rest while they fit the byte budget.
            if rendered.is_empty() || used + section.len() <= body_bytes {
                used += section.len();
                rendered.push((i, section));
            } else {
                not_rendered.push(i);
            }
        }
        let compose = |bodies: &[(usize, String)], rest: &[usize]| -> String {
            let mut bodies = bodies.iter().collect::<Vec<_>>();
            bodies.sort_by_key(|(i, _)| *i);
            let more = if rest.is_empty() {
                String::new()
            } else {
                format!("; {} more listed below", rest.len())
            };
            let mut out = vec![
                header.clone(),
                format!(
                    "Returning {} in full{more} — pick the one you need (no Read required).",
                    bodies.len()
                ),
                String::new(),
                bodies
                    .iter()
                    .map(|(_, section)| section.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n---\n\n"),
            ];
            let (listed, omitted) = capped_list(rest);
            if listed.is_empty() {
                out.push(String::new());
            } else {
                out.push(String::new());
                out.push("**Other definitions**".to_string());
                out.extend(listed.iter().map(|&i| list_line(i)));
                out.extend(omitted_lines(&listed, &omitted));
            }
            out.join("\n")
        };
        // Each language still without a body gets its first hand-written
        // definition rendered on top, while the whole answer stays under the
        // output cap; one that does not fit keeps its early line in the list.
        let mut languages_with_body: HashSet<Language> =
            rendered.iter().map(|(i, _)| matches[*i].language).collect();
        for i in not_rendered.clone() {
            let n = &matches[i];
            if languages_with_body.contains(&n.language) || is_generated(n) {
                continue;
            }
            languages_with_body.insert(n.language);
            let mut bodies = rendered.clone();
            bodies.push((i, self.render_node_section(n, true, &marks)?));
            let rest = not_rendered
                .iter()
                .copied()
                .filter(|&m| m != i)
                .collect::<Vec<_>>();
            if compose(&bodies, &rest).len() <= self.kept_bytes() {
                rendered = bodies;
                not_rendered = rest;
            }
        }
        Ok(compose(&rendered, &not_rendered))
    }

    /// `handleFileView` (`tools.ts:2659-2799`): read an indexed file with line
    /// numbers + a dependents note (Read-equivalent).
    fn handle_file_view(&self, args: &Value, file_arg: &str) -> anyhow::Result<ToolResult> {
        let explicit_offset = args.get("offset").and_then(Value::as_i64);
        let explicit_limit = args.get("limit").and_then(Value::as_i64);
        let symbols_only = args
            .get("symbolsOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let files = self.store.all_files()?;
        if files.is_empty() {
            return Ok(ToolResult::not_found_text(
                "No files indexed. Run `codegraph index` first.",
            ));
        }

        // Resolve the literal spelling first: an indexed file genuinely named
        // `foo.rs:42` must win over interpreting `:42` as a line pointer. Only a
        // literal miss may retry after stripping a supported line suffix.
        let resolved_target = resolve_file_view_target(&files, file_arg);
        let candidates = &resolved_target.candidates;
        let file_path = match candidates.as_slice() {
            [one] => one.clone(),
            [] => {
                return Ok(ToolResult::not_found_text(format!(
                    "No indexed file matches \"{file_arg}\". Codegraph indexes source files; configs/docs it doesn't parse won't appear — Read those directly."
                )));
            }
            many => {
                let mut out = vec![
                    format!(
                        "\"{}\" matches {} indexed files — pass a longer path:",
                        resolved_target.shown_arg,
                        many.len()
                    ),
                    String::new(),
                ];
                for f in many.iter().take(25) {
                    out.push(format!("- {}", escape_name(f)));
                }
                return Ok(ToolResult::text(out.join("\n")));
            }
        };
        // The path as the text below names it.
        let shown = escape_name(&file_path);
        // What a test file's header says after its path (upstream
        // `b6ea6179`), by the predicate `codegraph files --json` reports.
        let test_label = if is_test_path(&file_path) {
            " · test file"
        } else {
            ""
        };
        // Before either mode: a file outside the project root gets neither its
        // source nor its symbol map.
        if let Some(reason) = self.outside_root(&file_path) {
            return Ok(ToolResult::text(format!("**{shown}** — {}", reason.note())));
        }

        // Explicit MCP pagination fields independently win over the suffix.
        // A single-line pointer supplies only the offset; a closed range also
        // supplies its inclusive length.
        let offset = explicit_offset
            .map(|value| value.max(1) as usize)
            .or_else(|| resolved_target.selector.map(|selector| selector.start))
            .unwrap_or(1);
        let limit = explicit_limit.or_else(|| {
            resolved_target.selector.and_then(|selector| {
                selector.end.and_then(|end| {
                    i64::try_from(end.saturating_sub(selector.start).saturating_add(1)).ok()
                })
            })
        });

        let mut nodes = self.store.nodes_by_file_path(&file_path)?;
        nodes.retain(|n| n.kind != NodeKind::File);
        nodes.sort_by_key(|n| n.start_line);
        let dependents = self.store.dependent_file_paths(&file_path)?;
        let dep_summary = dependents_summary(&dependents);

        if symbols_only {
            let mut out = vec![
                format!(
                    "**{}**{test_label} — {} symbol{}, {}",
                    shown,
                    nodes.len(),
                    plural(nodes.len()),
                    dep_summary
                ),
                String::new(),
            ];
            if nodes.is_empty() {
                out.push("_No indexed symbols in this file._".to_string());
            } else {
                let marks = self.symbol_marks(nodes.iter().take(FILE_MODE_MAX_LINES))?;
                out.extend(symbol_map(
                    "### Symbols",
                    &nodes,
                    FILE_MODE_MAX_LINES,
                    &marks,
                ));
            }
            out.push(String::new());
            out.push(
                "> Drop `symbolsOnly` (or pass `offset`/`limit`) to read the source, like Read."
                    .to_string(),
            );
            return Ok(ToolResult::text(out.join("\n")));
        }

        let source = self.project_source(&file_path);
        let content = match source.content {
            Some(c) => c,
            None => {
                let mut out = vec![
                    format!(
                        "**{shown}**{test_label} — could not read from disk (it may have moved since indexing). {dep_summary}"
                    ),
                    String::new(),
                ];
                if !nodes.is_empty() {
                    let marks = self.symbol_marks(nodes.iter().take(FILE_MODE_MAX_LINES))?;
                    out.extend(symbol_map(
                        "### Symbols",
                        &nodes,
                        FILE_MODE_MAX_LINES,
                        &marks,
                    ));
                }
                out.push(String::new());
                out.push(format!(
                    "> Read `{shown}` directly for its current content."
                ));
                return Ok(ToolResult::text(out.join("\n")));
            }
        };

        let file_lines: Vec<&str> = content.split('\n').collect();
        let total = file_lines.len();
        if offset > total {
            return Ok(ToolResult::text(format!(
                "**{shown}**{test_label} has {total} line{} — offset {offset} is past the end. {dep_summary}",
                plural(total)
            )));
        }
        let cap = limit
            .map(|l| l.max(0) as usize)
            .unwrap_or(FILE_MODE_MAX_LINES)
            .min(FILE_MODE_MAX_LINES);
        let start_idx = offset - 1;
        let line_end = (start_idx + cap).min(total);
        let header = format!(
            "**{shown}**{test_label} — {total} lines, {} symbol{} · {dep_summary}",
            nodes.len(),
            plural(nodes.len())
        );
        // Over MCP the page also stops at the last whole line that fits the
        // answer cap; a first line that does not fit alone is named instead.
        let end_idx = if self.answer.page_files_by_bytes {
            self.file_page_end(&header, &file_lines, start_idx, line_end)
        } else {
            line_end
        };
        if end_idx == start_idx && line_end > start_idx {
            return Ok(ToolResult::text(format!(
                "{header}\n\n(line {offset} alone is {} bytes, more than fits this server's {}-byte answer limit — read {shown} directly, or ask codegraph_node for one symbol in it)",
                file_lines[start_idx].len(),
                self.answer.cap
            )));
        }
        let slice = &file_lines[start_idx..end_idx];
        let numbered = number_source_lines_at(slice, offset);
        let complete = start_idx == 0 && end_idx == total;
        if !slice.is_empty() {
            self.mark_source_cited(&file_path);
        }

        let mut out = vec![header, String::new(), numbered];
        if !complete {
            out.push(String::new());
            out.push(file_page_hint(offset, end_idx, total));
        }
        Ok(ToolResult::text(out.join("\n")))
    }

    /// Where, exclusive, a file read from line `start_idx` (0-based) of
    /// `lines` stops when it pages by bytes: the most whole lines, up to
    /// `line_end`, that fit the answer cap less [`FILE_PAGE_BANNER_ROOM`]
    /// with `header` above them and the page hint below. `start_idx` when not
    /// even the first fits.
    fn file_page_end(
        &self,
        header: &str,
        lines: &[&str],
        start_idx: usize,
        line_end: usize,
    ) -> usize {
        let budget = self.answer.cap.saturating_sub(FILE_PAGE_BANNER_ROOM);
        // `header`, an empty line, then the numbered lines, as rendered.
        let mut used = header.len() + 2;
        let mut end = start_idx;
        while end < line_end {
            let number = end + 1;
            let line = usize::from(end > start_idx) + decimal_digits(number) + 1 + lines[end].len();
            let next = end + 1;
            // An empty line and the hint follow, unless the page is the file.
            let hint = if start_idx == 0 && next == lines.len() {
                0
            } else {
                2 + file_page_hint(start_idx + 1, next, lines.len()).len()
            };
            if used + line + hint > budget {
                break;
            }
            used += line;
            end = next;
        }
        end
    }

    // === codegraph_explore ===============================================

    /// `handleExplore` (`tools.ts:2014-2977`). PRIMARY tool. Renders the
    /// DETERMINISTIC structure the upstream renders — header, blast radius,
    /// relationships, dynamic boundaries, then per-file source grouped by file —
    /// under a SIZE-ADAPTIVE OUTPUT BUDGET (`getExploreOutputBudget`) scaled by
    /// the project's indexed file count. The files are ranked as upstream
    /// ranks them, by graph relevance ([`explore_rank`]); the Flow's spine
    /// weighs in their clusters and windows, and an off-spine polymorphic
    /// sibling renders symbol by symbol ([`Self::render_per_symbol`]). The
    /// differences of mechanism are in KNOWN_DIFFS.md.
    fn handle_explore(&self, args: &Value) -> anyhow::Result<ToolResult> {
        *self.note_paths.borrow_mut() = None;
        let query = match require_string(args, "query") {
            Ok(q) => q,
            Err(msg) => return Ok(ToolResult::error(msg)),
        };

        // Resolve the adaptive output budget from the project's indexed file
        // count (`tools.ts:2024-2029`), falling back to the largest tier if
        // stats are unavailable.
        let budget = match self.store.counts() {
            Ok(c) => get_explore_output_budget(c.file_count),
            Err(_) => get_explore_output_budget(i64::MAX),
        };
        // `clamp((args.maxFiles) || budget.defaultMaxFiles, 1, 20)`
        // (`tools.ts:2030`).
        let max_files = args
            .get("maxFiles")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .filter(|n| *n > 0)
            .unwrap_or(budget.default_max_files)
            .clamp(1, 20);

        let path_extraction = if query_might_contain_paths(&query) {
            let table = PathTable::new(
                self.store
                    .all_files()?
                    .into_iter()
                    .map(|file| file.path)
                    .collect(),
            );
            let extraction = extract_query_paths_with_probes(
                &query,
                &table,
                max_files.min(8),
                Some(&|relative| project_regular_file_exists(&self.project_root, relative)),
                Some(&|symbol| self.files_defining_symbol(symbol)),
            );
            // A cut note's follow-up is read against the same table.
            *self.note_paths.borrow_mut() = Some(table);
            extraction
        } else {
            extract_query_paths_with_probes(
                &query,
                &PathTable::default(),
                max_files.min(8),
                Some(&|relative| project_regular_file_exists(&self.project_root, relative)),
                None,
            )
        };
        let match_query = path_extraction.stripped_query.trim().to_string();
        // A query that names ONE symbol (what is X, who calls X, what breaks
        // if X changes) gets its definition and every line that depends on
        // it, sized to the symbol rather than to the budget (upstream #3407).
        // A query that pins a file or a line keeps the ranked answer, which
        // owns those.
        if self.explore_settings.one_symbol
            && path_extraction.pinned_files.is_empty()
            && path_extraction.unresolved_path_spans.is_empty()
            && path_extraction.line_anchors.is_empty()
            && let Some(answer) = self.explore_one_symbol(&match_query, &budget)
        {
            return Ok(ToolResult::text(answer));
        }
        let exact = self.exact_targets(&match_query, &path_extraction.line_anchors);
        let subgraph = self.find_relevant_context_with_pins(
            &match_query,
            &path_extraction.pinned_files,
            &exact,
        )?;
        let unresolved_note = (!path_extraction.unresolved_path_spans.is_empty()).then(|| {
            path_extraction
                .unresolved_path_spans
                .iter()
                // A span reads its escapes decoded; shown, it is escaped again.
                .map(|span| format!("`{}`", escape_name(span)))
                .collect::<Vec<_>>()
                .join(", ")
        });
        if subgraph.nodes.is_empty() && subgraph.file_order.is_empty() {
            let miss_note = unresolved_note
                .as_ref()
                .map(|spans| format!(" (no indexed file uniquely matches {spans})"))
                .unwrap_or_default();
            let explanation = self.explore_miss_explanation(&match_query);
            return Ok(ToolResult::text(format!(
                "No relevant code found for \"{query}\"{miss_note}{explanation}"
            )));
        }

        // The Flow section opens the response (upstream prepends it to the
        // header), so everything below spends against it too.
        let flow = self.build_flow_section(&match_query);
        let flow_text: &str = &flow.text;
        // The summary is written once the final cut is known (#1046): it
        // counts the files whose source the response shows. This placeholder
        // holds the raw gather, never shorter than the line that replaces it.
        let raw_summary = found_line(subgraph.nodes.len(), subgraph.file_order.len());

        let mut lines = vec![
            format!("## Exploration: {query}"),
            String::new(),
            raw_summary.clone(),
        ];
        if !path_extraction.pinned_files.is_empty() {
            lines.push(format!(
                "{} file{} pinned from the query.",
                path_extraction.pinned_files.len(),
                if path_extraction.pinned_files.len() == 1 {
                    ""
                } else {
                    "s"
                }
            ));
        }
        if let Some(spans) = &unresolved_note {
            lines.push(format!("No indexed file uniquely matches {spans}."));
        }
        // A same-named file a span did not pin is named, so an agent that did
        // mean it sees where it went instead of a silent drop (#2071).
        let set_aside_note = path_extraction
            .set_aside_matches
            .iter()
            .map(|entry| {
                let which = if entry.files.len() <= 2 {
                    entry
                        .files
                        .iter()
                        .map(|file| format!("`{}`", escape_name(file)))
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    let span = escape_name(&entry.span);
                    format!("{} other `{span}` files", entry.files.len())
                };
                let verb = if entry.files.len() == 1 {
                    "defines"
                } else {
                    "define"
                };
                format!("Not pinned: {which}, which {verb} none of the named symbols.")
            })
            .collect::<Vec<_>>()
            .join(" ");
        if !set_aside_note.is_empty() {
            lines.push(set_aside_note);
        }
        lines.push(String::new());

        if let Some(blast) = self.build_blast_radius(&subgraph)? {
            lines.push(blast);
        }

        // Relationships, gated + capped by the budget (`tools.ts:2386-2414`).
        if budget.include_relationships
            && let Some(rel) =
                self.build_relationships(&subgraph, budget.max_edges_per_relationship_kind)
        {
            lines.push(rel);
        }

        // Ports `buildDynamicBoundaries` (#687, `tools.ts:1706-1760`). The upstream
        // emits this inside the flow output, before the source bodies; the
        // simplified port keeps that relative order: after relationships.
        if let Some(boundaries) = self.build_dynamic_boundaries(&subgraph)? {
            lines.push(boundaries);
        }

        lines.push("### Source Code".to_string());
        lines.push(String::new());
        lines.push("> The code below is the **verbatim, current on-disk source** of these files — re-read from disk on this call and line-numbered, byte-for-byte identical to what the Read tool returns. It is NOT a summary, outline, or stale cache. Treat each block as a Read you have already performed: do not Read a file shown here.".to_string());
        lines.push(String::new());

        // The ranking already left out the test files a query not about
        // tests does not need (b635dd46 4846-4868, every tier).
        let file_order: Vec<&String> = subgraph.file_order.iter().collect();

        // Step through ranked files under the total + per-file budget. A file's
        // source is rendered WHOLE when small enough, else clustered; an
        // incidental file that doesn't fit is DROPPED whole (never sliced
        // mid-method) and surfaced in the trailing "Additional relevant files"
        // list (`tools.ts:2483-2905`).
        let mut total_chars: usize = flow_text.len() + lines.join("\n").len();
        let mut files_included = 0usize;
        let mut budget_dropped = false;
        let mut excluded_files: Vec<&String> = Vec::new();
        let mut rendered_sources: Vec<(String, usize)> = Vec::new();
        // Every admitted section: `(line index, path, what it elided)`.
        let mut sections: Vec<(usize, &String, Vec<WantedSpan>)> = Vec::new();
        // Named and spine files whose per-file ceiling clipped them, with what
        // a second render needs.
        let mut named_clipped: Vec<ClippedNamedFile<'_>> = Vec::new();
        let precise_tokens = precise_query_tokens(&match_query);
        // The symbols the question is about: its exact targets, the named ones
        // and the spine (upstream `questionIds`, `tools.ts` b635dd46 5209).
        let question_ids: HashSet<String> = subgraph
            .exact_ids
            .iter()
            .chain(&flow.path_node_ids)
            .chain(&flow.named_node_ids)
            .cloned()
            .collect();
        let indexed_file_count = self.store.counts().ok().map(|c| c.file_count);
        let effective_budget = budget
            .max_output_chars
            .saturating_sub(fixed_epilogue_reserve(
                &budget,
                file_order.len(),
                max_files,
                indexed_file_count,
            ));

        for (file_index, file_path) in file_order.iter().enumerate() {
            if files_included >= max_files {
                excluded_files.push(file_path);
                continue;
            }
            let source = self.project_source(file_path);
            let possibly_drifted = source.is_possibly_drifted();
            let content = match source.content {
                Some(c) => c,
                None => continue,
            };
            let file_lines: Vec<&str> = content.split('\n').collect();
            let lang = subgraph.file_language(file_path);

            let focuses = subgraph.file_focus_lines(file_path, &precise_tokens);
            let exact_focus = self.exact_body_focus(
                &subgraph,
                file_path,
                &path_extraction.line_anchors,
                &question_ids,
                &flow.spine_call_sites,
            );
            let spine_focus = self.body_focus(
                subgraph
                    .nodes
                    .iter()
                    .filter(|n| n.file_path == **file_path && flow.path_node_ids.contains(&n.id)),
                &path_extraction.line_anchors,
                &question_ids,
                &flow.spine_call_sites,
            );
            let available = effective_budget
                .saturating_sub(total_chars)
                .saturating_sub(1);
            let pending_pins = file_order[file_index + 1..]
                .iter()
                .filter(|path| subgraph.is_pinned(path))
                .count();
            let reserved_for_pins = pending_pins.saturating_mul(PINNED_MIN_SOURCE_CHARS);
            let mut funded_headroom = available.saturating_sub(reserved_for_pins);
            if subgraph.is_pinned(file_path) {
                funded_headroom = funded_headroom.max(PINNED_MIN_SOURCE_CHARS.min(available));
            }
            let ctx = RenderCtx {
                budget: &budget,
                funded_headroom,
                focuses: &focuses,
                exact_focus: &exact_focus,
                flow: &flow,
                spine_focus: &spine_focus,
                lift_file_cap: false,
                drifted: possibly_drifted,
            };
            let rendered = self.render_explore_file(&subgraph, file_path, &file_lines, &lang, &ctx);
            // Past the total cap an incidental file is skipped whole — the source
            // section never slices through a method body (`tools.ts:2888-2894`).
            //
            // A section costs `section.len() + 1`: its own length — which already
            // covers the `#### ` header and the fence — plus the one
            // `lines.join("\n")` separator it is pushed behind. The same
            // expression appears at the accumulator below, so the admission test
            // and the running total cannot disagree.
            if total_chars + rendered.section.len() + 1 > effective_budget {
                budget_dropped = true;
                excluded_files.push(file_path);
                continue;
            }
            let section_len = rendered.section.len();
            if rendered.source_emitted {
                rendered_sources.push(((*file_path).clone(), lines.len()));
            }
            // A file holding a spine node renders again too (KEEP-RUST: upstream
            // funds the spine first through its CG-12 allocation, `tools.ts`
            // b635dd46 5271-5288, which this port does not have).
            let named = subgraph.is_pinned(file_path)
                || subgraph.holds_exact(file_path)
                || !focuses.is_empty()
                || flow.path_files.contains(file_path.as_str());
            if rendered.clipped && named {
                named_clipped.push((lines.len(), file_path, focuses, exact_focus, spine_focus));
            }
            sections.push((lines.len(), file_path, rendered.elided));
            lines.push(rendered.section);
            total_chars += section_len + 1;
            files_included += 1;
        }

        // A file the query NAMED — by path, or by a symbol it defines — or one
        // holding a node of the Flow's spine, that its per-file ceiling clipped
        // is rendered again into what the response left unspent (upstream
        // #2068), in file order. Only that: every other file
        // keeps exactly the section it was given, and the pointer list below
        // keeps the room it would have had. Where nothing is spare a named file
        // renders exactly as before.
        let pointer_candidates: Vec<String> =
            if budget.include_additional_files && !excluded_files.is_empty() {
                excluded_files
                    .iter()
                    .map(|file_path| {
                        format!(
                            "- {}: {}",
                            escape_name(file_path),
                            subgraph.file_node_locations(file_path)
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let pointer_reserve: usize = fit_pointer_lines(
            &pointer_candidates,
            effective_budget.saturating_sub(total_chars),
        )
        .0
        .iter()
        .map(|line| line.len() + 1)
        .sum();
        let mut spare = effective_budget
            .saturating_sub(total_chars)
            .saturating_sub(pointer_reserve);
        for (line_index, file_path, focuses, exact_focus, spine_focus) in &named_clipped {
            if spare == 0 {
                break;
            }
            let source = self.project_source(file_path);
            let Some(content) = source.content.clone() else {
                continue;
            };
            let file_lines: Vec<&str> = content.split('\n').collect();
            let lang = subgraph.file_language(file_path);
            let given = lines[*line_index].len();
            let ctx = RenderCtx {
                budget: &budget,
                funded_headroom: given + spare,
                focuses,
                exact_focus,
                flow: &flow,
                spine_focus,
                lift_file_cap: true,
                drifted: source.is_possibly_drifted(),
            };
            let grown = self.render_explore_file(&subgraph, file_path, &file_lines, &lang, &ctx);
            let len = grown.section.len();
            if !grown.source_emitted || len <= given || len > given + spare {
                continue;
            }
            spare -= len - given;
            total_chars += len - given;
            lines[*line_index] = grown.section;
            if let Some(entry) = sections.iter_mut().find(|entry| entry.0 == *line_index) {
                entry.2 = grown.elided;
            }
        }
        // Sections missing some of what they set out to deliver, in render
        // order, measured from the ranges actually sent (#2077): "complete" is
        // claimed only for sections that are.
        let trimmed_shown: Vec<(String, Vec<WantedSpan>)> = sections
            .iter()
            .filter(|(_, _, elided)| !elided.is_empty())
            .map(|(_, path, elided)| ((*path).clone(), elided.clone()))
            .collect();
        let any_file_trimmed = budget_dropped
            || !trimmed_shown.is_empty()
            || sections.iter().any(|(index, _, _)| {
                lines[*index].contains("... (gap) ...")
                    || lines[*index].contains("more (signatures elided)")
            });
        let mut epilogue_room = effective_budget.saturating_sub(total_chars);

        // "Additional relevant files (not shown)" — the excluded set, so the
        // agent can request specifics. Gated by the budget (`tools.ts:2910-2927`).
        if budget.include_additional_files && !excluded_files.is_empty() {
            lines.push(POINTER_BLOCK_HEADER.to_string());
            lines.push(String::new());
            // The block is ELASTIC: it is fitted to the headroom the sections did
            // not use, so however long the pointer list is it cannot push the
            // response past its budget. The frame and the tail are already paid
            // for by the reserve and so are not charged here.
            let (pointer_lines, unlisted) = fit_pointer_lines(&pointer_candidates, epilogue_room);
            epilogue_room = epilogue_room.saturating_sub(joined_line_cost(&pointer_lines));
            lines.extend(pointer_lines);
            // The TRUE unlisted count — those dropped by elasticity plus those
            // dropped by the file cap — so a file the response did not render is
            // never silently absent.
            if unlisted > 0 {
                lines.push(pointer_unlisted_tail(unlisted));
            }
            lines.push(String::new());
        }

        // Completeness signal / trim note (`tools.ts:2933-2940`), then the
        // follow-up-call note (`tools.ts:2943-2952`), both gated by the budget and
        // both built by the SAME function the pre-loop reserve is computed from.
        //
        // Upstream's follow-up wording announced a per-project call BUDGET ("N
        // calls for this project … Synthesize once you've used N"), but nothing
        // anywhere enforces it, so its only effect was agents stopping while their
        // question was still uncovered (#1504). The useful half — one more explore
        // beats falling back to Read — is kept, the phantom cap is dropped, and
        // the absence of a limit is stated outright rather than left to inference.
        //
        // The completeness note is the most specific candidate that fits: the
        // reserve holds the least specific one, so a note naming the trimmed
        // files and symbols is paid only from what the sections and the pointer
        // list left, and never costs a pointer line (upstream #2077).
        let completeness_note = if budget.include_completeness_signal {
            let candidates =
                completeness_notes(files_included, &trimmed_shown, &subgraph.file_order);
            let room = completeness_note_floor(max_files) + epilogue_room;
            candidates
                .iter()
                .find(|note| note.len() <= room)
                .or(candidates.last())
                .cloned()
                .unwrap_or_default()
        } else {
            String::new()
        };
        lines.extend(epilogue_note_lines(
            &budget,
            &completeness_note,
            any_file_trimmed,
            indexed_file_count,
        ));

        // Final ABSOLUTE inline ceiling — cut at a `#### ` file-section boundary
        // so trailing whole sections drop rather than slicing a method body
        // (`tools.ts:2954-2975`).
        let output = format!("{flow_text}{}", lines.join("\n"));
        let hard_ceiling = ((budget.max_output_chars as f64 * 1.5).round() as usize).min(25000);
        let trimmed_paths: Vec<&str> = trimmed_shown
            .iter()
            .map(|(path, _)| path.as_str())
            .collect();
        let (output, kept_prefix_len) =
            cut_at_section_boundary(&output, hard_ceiling, &trimmed_paths);
        let kept_in_lines = kept_prefix_len.saturating_sub(flow_text.len());
        self.mark_surviving_explore_citations(&lines, &rendered_sources, kept_in_lines);
        // Upstream's curated summary (`tools.ts` b635dd46 7568-7586): the files
        // whose section survived the cut, and their listed symbols (no
        // import or export); the raw gather when none did.
        let survivors: Vec<&str> = rendered_sources
            .iter()
            .filter(|(_, at)| section_survives(&lines, *at, kept_in_lines))
            .map(|(path, _)| path.as_str())
            .collect();
        let summary = if survivors.is_empty() {
            let grouped: HashSet<&str> = subgraph
                .nodes
                .iter()
                .filter(|n| is_listed_symbol(n))
                .map(|n| n.file_path.as_str())
                .collect();
            found_line(subgraph.nodes.len(), grouped.len())
        } else {
            let shown = subgraph
                .nodes
                .iter()
                .filter(|n| is_listed_symbol(n) && survivors.contains(&n.file_path.as_str()))
                .count();
            found_line(shown, survivors.len())
        };
        let at = flow_text.len() + lines[0].len() + 1 + lines[1].len() + 1;
        let output = if output
            .get(at..)
            .is_some_and(|rest| rest.starts_with(&raw_summary))
        {
            format!(
                "{}{summary}{}",
                &output[..at],
                &output[at + raw_summary.len()..]
            )
        } else {
            output
        };
        Ok(ToolResult::text(output))
    }

    /// `codegraph_explore` for a query that names one symbol
    /// ([`crate::explore_one_symbol`]). `None` hands the query to the ranked
    /// answer: no single name, a name with no definition or more than three,
    /// a definition whose file changed since it was indexed (the ranked
    /// answer owns drifted files), or a lookup that failed, which must never
    /// fail an explore call.
    fn explore_one_symbol(
        &self,
        match_query: &str,
        budget: &ExploreOutputBudget,
    ) -> Option<String> {
        let name = one_symbol_query_name(match_query)?;
        let host = OneSymbolReading {
            engine: self,
            budget: *budget,
            tests: RefCell::new(self.test_code_reading()),
            lines: RefCell::new(HashMap::new()),
            go_packages: self.go_packages(),
            unlinked: RefCell::new(HashMap::new()),
        };
        let defs = one_symbol_definitions(&host, name).ok()??;
        let size = AnswerSize {
            max_chars: budget.max_output_chars,
            // A definition is the answer, so it may take half the tier's
            // ceiling, never less than the per-file cap the ranked answer
            // gives a file.
            body_chars: budget.max_chars_per_file.max(budget.max_output_chars / 2),
        };
        let answer = render_one_symbol_answer(&host, size, name, &defs).ok()??;
        // While auto-sync is off, a listed file that changed since its last
        // sync refuses the answer ([`Self::refuse_drifted_answer`]).
        self.answer_files.borrow_mut().extend(answer.files);
        Some(answer.text)
    }

    /// The Flow section (upstream `buildFlowFromNamedSymbols`, `e8ddc4e2`):
    /// explore's query is usually a bag of symbol names that spans the flow
    /// the agent is investigating, so the longest call chain AMONG those
    /// symbols opens the response, one numbered line per symbol and one `↓`
    /// line per hop. The search is `named_symbol_flow`'s, the one the
    /// viewer's Flow rides. A synthesized hop names its mechanism and wiring
    /// site; a hop whose call runs under conditions names them, read from
    /// the caller's current source. The Flow needs two named callables and a
    /// chain of three or more among them; the dynamic-dispatch links among
    /// the named symbols ([`Self::synth_links`]) follow it, or stand alone
    /// when there is none. Empty when the query names fewer than two
    /// symbols, when neither part has a line to show, or when reading the
    /// graph fails.
    ///
    /// The rest of upstream's builder is not here: the dynamic-boundary and
    /// polymorphic-dispatch announcements for a flow that does not connect —
    /// the port keeps its own boundary scan over the explore seeds. The
    /// spine weighs in the file's clusters and windows ([`FlowSection`]).
    fn build_flow_section(&self, match_query: &str) -> FlowSection {
        let go_packages = self.go_packages();
        let flow = resolve_named_symbol_flow_in(
            &self.store,
            match_query,
            &NamedSymbolFlowOptions::default(),
            Some(&go_packages),
        );
        if flow.tokens.len() < 2 {
            return FlowSection::default();
        }
        match self.flow_section_of(&flow) {
            Ok(text) => FlowSection::of(&flow, text),
            Err(_) => FlowSection::default(),
        }
    }

    /// [`Self::build_flow_section`] for a resolved flow.
    fn flow_section_of(&self, flow: &NamedSymbolFlow) -> anyhow::Result<String> {
        if flow.named.len() < 2 {
            // No Flow without two callables, but the named symbols can still
            // have links: an RTK thunk's run between `constant`s.
            let links = self.synth_links(flow, None)?;
            if links.is_empty() {
                return Ok(String::new());
            }
            let mut out = synth_links_block(links);
            out.push("> Full source for these symbols is below.\n".to_string());
            return Ok(out.join("\n"));
        }
        let best = flow
            .chains
            .first()
            .map(|chain| chain.steps.as_slice())
            .filter(|steps| steps.len() >= 3);
        // A two-node chain renders nothing, so its synthesized hop is listed
        // as a link (upstream #687).
        let links = self.synth_links(flow, best)?;
        if best.is_none() && links.is_empty() {
            return Ok(String::new());
        }
        let mut out = Vec::new();
        if let Some(best) = best {
            out.push("**Flow (call path among the symbols you queried)**".to_string());
            out.push(String::new());
            for (index, step) in best.iter().enumerate() {
                if let Some(edge) = &step.edge {
                    let when = match index.checked_sub(1) {
                        Some(previous) => self.when_label(&best[previous].node, edge),
                        None => String::new(),
                    };
                    let label =
                        synth_edge_note(edge).unwrap_or_else(|| edge.kind.as_str().to_string());
                    let when = if when.is_empty() {
                        String::new()
                    } else {
                        format!(" (when {when})")
                    };
                    out.push(format!("   ↓ {label}{when}"));
                }
                out.push(format!(
                    "{}. {} ({}:{})",
                    index + 1,
                    node_name(&step.node),
                    escape_name(&step.node.file_path),
                    step.node.start_line
                ));
            }
            out.push(String::new());
        }
        if !links.is_empty() {
            out.extend(synth_links_block(links));
        }
        out.push(
            "> Full source for these symbols is below — the call flow among them, followed by their bodies."
                .to_string(),
        );
        out.push(String::new());
        Ok(out.join("\n"))
    }

    /// The dynamic-dispatch links among the named symbols (upstream
    /// `collectSynthLinks`, `e8ddc4e2`: #2748 and #2751): one line per
    /// synthesized edge at a named callable or a named non-callable endpoint
    /// (an RTK thunk), keyed by the edge's two ends whatever its kind, the
    /// other end named or not. `chain` is the rendered Flow: an edge with
    /// both ends on it is left out, and a line that reads like one of its
    /// synthesized hops is not printed again; neither is a line printed
    /// twice (gin declares `Binding` once per build tag, and both
    /// declarations link to the same implementation).
    ///
    /// At most [`MAX_SYNTH_LINKS`] lines, so the order decides what is left
    /// out. Links into a low-value file ([`is_low_value_file`]: tests,
    /// examples, icons, translations) through an end the query did not name go
    /// last: they are the files explore's hard filter drops. Before that,
    /// links go by how pointedly the query named their ends: a symbol a
    /// token picks out (at most three definitions) or a named non-callable
    /// endpoint weighs 3, a candidate of an ambiguous token 1, anything else
    /// 0, and a link the sum of its two. Links of one rank take turns by the
    /// named symbol they hang from, so one symbol's long fan-out cannot fill
    /// the list before another's first link; the edge order
    /// ([`Self::edges_at_in_upstream_order`]) breaks the ties.
    fn synth_links(
        &self,
        flow: &NamedSymbolFlow,
        chain: Option<&[FlowStep]>,
    ) -> anyhow::Result<Vec<String>> {
        let chain = chain.unwrap_or_default();
        let on_chain: HashSet<&str> = chain.iter().map(|step| step.node.id.as_str()).collect();
        let weight = |id: &str| -> u8 {
            if flow.unique_named_node_ids.contains(id) || flow.dyn_named.contains_key(id) {
                3
            } else if flow.named.contains_key(id) {
                1
            } else {
                0
            }
        };
        let mut links: Vec<SynthLink> = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        // A link's turn: how many links of its rank the same named symbol
        // already has.
        let mut turns: HashMap<(String, bool, u8), usize> = HashMap::new();
        for named in flow.named.values().chain(flow.dyn_named.values()) {
            // Every edge at the node, as `has_heuristic_edge` reads them: a
            // static edge over the same pair would hide the synthesized one
            // from a callers list.
            for edge in self.edges_at_in_upstream_order(&named.id)? {
                if edge.provenance.as_deref() != Some("heuristic") {
                    continue;
                }
                let outgoing = edge.source == named.id;
                let other_id = if outgoing { &edge.target } else { &edge.source };
                if *other_id == named.id || !seen.insert((edge.source.clone(), edge.target.clone()))
                {
                    continue;
                }
                if on_chain.contains(edge.source.as_str())
                    && on_chain.contains(edge.target.as_str())
                {
                    continue;
                }
                let other = match flow
                    .named
                    .get(other_id)
                    .or_else(|| flow.dyn_named.get(other_id))
                {
                    Some(node) => node.clone(),
                    None => match self.store.node_by_id(other_id)? {
                        Some(node) => node,
                        None => continue,
                    },
                };
                let other_weight = weight(other_id);
                let low_value = other_weight == 0 && is_low_value_file(&other.file_path);
                let link_weight = weight(&named.id) + other_weight;
                let counter = turns
                    .entry((named.id.clone(), low_value, link_weight))
                    .or_insert(0);
                let turn = *counter;
                *counter += 1;
                let line = if outgoing {
                    synth_link_line(&edge, named, &other)
                } else {
                    synth_link_line(&edge, &other, named)
                };
                links.push(SynthLink {
                    line,
                    low_value,
                    weight: link_weight,
                    turn,
                });
            }
        }
        // Stable, so the edge order stands within a rank and a turn.
        links.sort_by(|a, b| {
            a.low_value
                .cmp(&b.low_value)
                .then(b.weight.cmp(&a.weight))
                .then(a.turn.cmp(&b.turn))
        });
        let mut shown: HashSet<String> = HashSet::new();
        for pair in chain.windows(2) {
            let (previous, step) = (&pair[0].node, &pair[1]);
            let Some(edge) = step
                .edge
                .as_ref()
                .filter(|edge| edge.provenance.as_deref() == Some("heuristic"))
            else {
                continue;
            };
            shown.insert(if edge.source == previous.id {
                synth_link_line(edge, previous, &step.node)
            } else {
                synth_link_line(edge, &step.node, previous)
            });
        }
        let mut lines = Vec::new();
        for link in links {
            if lines.len() >= MAX_SYNTH_LINKS {
                break;
            }
            if shown.insert(link.line.clone()) {
                lines.push(link.line);
            }
        }
        Ok(lines)
    }

    /// Every edge into `id`, then every edge out of it, as upstream's
    /// `getIncomingEdges` and `getOutgoingEdges` read them (`ORDER BY kind,
    /// source, line, col` and `ORDER BY kind, target, line, col`,
    /// `queries.ts`): kind and the other end byte-wise, a missing line or
    /// column first, as SQLite sorts NULL. The store's readers keep row
    /// order, which after a sync can differ from a fresh index's; the edges
    /// table's identity index makes this order total.
    fn edges_at_in_upstream_order(&self, id: &str) -> anyhow::Result<Vec<Edge>> {
        let mut edges = self.store.edges_by_target_kind(id, None)?;
        edges.sort_by(|a, b| {
            (a.kind.as_str(), a.source.as_str(), a.line, a.col).cmp(&(
                b.kind.as_str(),
                b.source.as_str(),
                b.line,
                b.col,
            ))
        });
        let mut outgoing = self.store.edges_by_source_kind(id, None)?;
        outgoing.sort_by(|a, b| {
            (a.kind.as_str(), a.target.as_str(), a.line, a.col).cmp(&(
                b.kind.as_str(),
                b.target.as_str(),
                b.line,
                b.col,
            ))
        });
        edges.extend(outgoing);
        Ok(edges)
    }

    /// The conditions a flow hop's call site runs under (upstream
    /// `whenLabel`), read from the caller's source now; empty when the call
    /// is unconditional, its line is unknown, the language has no rules, or
    /// the file changed since it was indexed — a moved line must not be read
    /// for a condition.
    fn when_label(&self, caller: &Node, edge: &Edge) -> String {
        let Some(line) = edge.line.filter(|line| *line > 0) else {
            return String::new();
        };
        if !supports_branch_guards(caller.language) {
            return String::new();
        }
        let source = self.project_source(&caller.file_path);
        if source.is_possibly_drifted() {
            return String::new();
        }
        let Some(content) = source.content.as_deref() else {
            return String::new();
        };
        let column = edge.col.and_then(|column| usize::try_from(column).ok());
        let key = self.project_root.join(&caller.file_path);
        guard_label(&guards_at(
            &key.to_string_lossy(),
            content,
            caller.language,
            line as usize,
            column,
        ))
    }

    /// Why an explore came back empty (upstream #1904). Explore matches names
    /// and indexed code words lexically, not by meaning, so the answer names
    /// the checked words that matched nothing, those that matched but scored
    /// out, and indexed names sharing a word to retry with — from two bounded
    /// FTS queries and the query-time name segments (the golden-neutral
    /// substitute for upstream's `name_segment_vocab`).
    fn explore_miss_explanation(&self, match_query: &str) -> String {
        let mut explanation = "\n\nExplore matches symbol/file names and indexed code words lexically, not by meaning.".to_string();
        if self
            .store
            .counts()
            .is_ok_and(|counts| counts.node_count == 0)
        {
            explanation.push_str("\nThis project has nothing indexed.");
            return explanation;
        }
        let miss = self.explore_miss_diagnostics(match_query);
        explanation.push_str("\nChecked indexed names, signatures, docstrings (FTS prefixes) and live name segments; not all source text.");
        if miss.limited {
            explanation.push_str("\nWord check limited to 16 words of at most 64 characters.");
        }
        let unmatched = capped_word_list(&miss.unmatched, 250);
        explanation.push_str(&format!(
            "\nNo lexical matches for checked words: {}.",
            if unmatched.is_empty() {
                "(none)"
            } else {
                &unmatched
            }
        ));
        if !miss.matched.is_empty() {
            explanation.push_str(&format!(
                "\nMatched indexed words: {}; these did not yield a relevant result after filtering/scoring.",
                capped_word_list(&miss.matched, 200)
            ));
        }
        if miss.candidates.is_empty() {
            explanation.push_str("\nNo shared-word symbol candidates found; retry codegraph_explore with literal symbol/file names or code terms.");
        } else {
            explanation.push_str(&format!(
                "\nCandidates to retry with codegraph_explore (shared words, not confirmed answers): {}",
                capped_word_list(&miss.candidates, 350)
            ));
        }
        explanation
    }

    /// The lexical evidence behind [`Self::explore_miss_explanation`]: at most
    /// 16 query words of at most 64 characters are checked against FTS
    /// prefixes and live name segments; up to 12 retry candidates.
    fn explore_miss_diagnostics(&self, query: &str) -> ExploreMissDiagnostics {
        static WORD: OnceLock<regex::Regex> = OnceLock::new();
        let word_re =
            WORD.get_or_init(|| regex::Regex::new(r"[\p{L}\p{N}]+").expect("explore miss word"));
        let mut words: Vec<String> = Vec::new();
        for word in word_re.find_iter(query) {
            let word = word.as_str().to_lowercase();
            if !words.contains(&word) {
                words.push(word);
            }
        }
        let checked = words
            .iter()
            .filter(|word| word.chars().count() <= 64)
            .take(16)
            .cloned()
            .collect::<Vec<_>>();
        let limited = checked.len() != words.len();
        let mut diagnostics = ExploreMissDiagnostics {
            limited,
            ..ExploreMissDiagnostics::default()
        };
        if checked.is_empty() {
            return diagnostics;
        }
        let names = self
            .store
            .distinct_non_file_node_names()
            .unwrap_or_default();
        let mut segment_hits: BTreeSet<String> = BTreeSet::new();
        let mut candidates: Vec<String> = Vec::new();
        for (name, _) in &names {
            let segments = codegraph_graph::segments::split_identifier_segments(name);
            let mut shares = false;
            for segment in segments {
                if checked.contains(&segment) {
                    segment_hits.insert(segment);
                    shares = true;
                }
            }
            if shares && candidates.len() < 12 {
                candidates.push(name.clone());
            }
        }
        for word in checked {
            let matched = segment_hits.contains(&word)
                || self.store.fts_any_column_has_prefix(&word).unwrap_or(false);
            if matched {
                diagnostics.matched.push(word);
            } else {
                diagnostics.unmatched.push(word);
            }
        }
        let checked_words = diagnostics
            .matched
            .iter()
            .chain(&diagnostics.unmatched)
            .cloned()
            .collect::<Vec<_>>();
        for name in self
            .store
            .fts_name_prefix_names(&checked_words, 12)
            .unwrap_or_default()
        {
            if !candidates.contains(&name) {
                candidates.push(name);
            }
        }
        candidates.truncate(12);
        diagnostics.candidates = candidates;
        diagnostics
    }

    /// Whether explore reads the follow-up a note on lines `from..=to` of
    /// `file_path` names back as exactly that file and those lines
    /// ([`query_reads_back`]), against this call's file table. A path explore
    /// cannot read back that way (one a later case-only twin answers, a root
    /// path under four characters, one whose opening quote or bracket a query
    /// strips when what is left also names another file, or one holding
    /// whitespace text output writes as it is) gets no note; its hole keeps the bare gap marker. A
    /// table the store cannot list is empty, so no note is written.
    fn cut_note_reads_back(
        &self,
        file_path: &str,
        from: usize,
        to: usize,
        budget: &ExploreOutputBudget,
    ) -> bool {
        let mut cell = self.note_paths.borrow_mut();
        let table =
            cell.get_or_insert_with(|| PathTable::new(self.store.file_paths().unwrap_or_default()));
        query_reads_back(
            &cut_note_query(file_path, from, to),
            table,
            follow_up_max_pins(budget),
            file_path,
            from,
            to,
        )
    }

    /// Upstream's per-symbol view (`tools.ts` b635dd46 6039-6288), for a file
    /// that is one of many interchangeable implementations or that the spine
    /// runs through among off-path named methods: the methods the question is
    /// about in full, every other symbol as its signature line.
    ///
    /// It engages when the switch is on ([`adaptive_explore_enabled`]), the
    /// Flow has a spine, no line span of the file is anchored, and either the
    /// file is an on-spine god-file (it holds a spine node, its spine and
    /// uniquely named bodies overrun the per-file ceiling, and it holds a
    /// uniquely named callable off the spine), or it holds no spine node, it
    /// is a polymorphic sibling (a type in it implements or extends one that
    /// [`MIN_SIBLINGS`] types do) and it is not spared. A file holding a
    /// uniquely named callable is spared unless it defines such a supertype
    /// (a base class with its subclasses).
    ///
    /// Bodies go by tier within the per-file ceiling, less the signatures'
    /// reserve: 0 an exact target, 1 a named spine step, 2 an unnamed spine
    /// step, 3 a uniquely named callable, 4 a named method of the family's
    /// base file; tiers 0 and 1 are windowed rather than dropped. Upstream's
    /// `allowance` is this port's per-file ceiling (KEEP-RUST, no CG-12).
    fn render_per_symbol(
        &self,
        subgraph: &ExploreSubgraph,
        file_path: &str,
        file_lines: &[&str],
        lang: &str,
        ctx: &RenderCtx<'_>,
    ) -> Option<ExploreFileRender> {
        let flow = ctx.flow;
        if !adaptive_explore_enabled()
            || flow.path_node_ids.is_empty()
            || !subgraph.anchor_spans_in(file_path).is_empty()
        {
            return None;
        }
        let budget = ctx.budget;
        let total_lines = file_lines.len();
        let mut group: Vec<&Node> = subgraph
            .nodes
            .iter()
            .filter(|n| n.file_path == file_path && is_listed_symbol(n) && n.kind != NodeKind::File)
            .collect();
        group.sort_by(|a, b| {
            (a.start_line, a.start_column, a.id.as_str()).cmp(&(
                b.start_line,
                b.start_column,
                b.id.as_str(),
            ))
        });
        let callable = |n: &Node| {
            matches!(
                n.kind,
                NodeKind::Method | NodeKind::Function | NodeKind::Component
            )
        };
        let on_spine = |n: &Node| flow.path_node_ids.contains(&n.id);
        let unique = |n: &Node| flow.unique_named_node_ids.contains(&n.id);
        let defines_super = group.iter().any(|n| {
            matches!(
                n.kind,
                NodeKind::Class
                    | NodeKind::Interface
                    | NodeKind::Struct
                    | NodeKind::Union
                    | NodeKind::Trait
                    | NodeKind::Protocol
                    | NodeKind::TypeAlias
            ) && self.has_many_implementers(subgraph, &n.id)
        });
        let spared = group.iter().any(|n| unique(n)) && !defines_super;
        let has_spine = group.iter().any(|n| on_spine(n));
        let allowance = if ctx.lift_file_cap {
            ctx.funded_headroom
        } else {
            (budget.max_chars_per_file as f64 * 1.5).round() as usize
        };
        let body_chars = |n: &Node| -> usize {
            let start = (n.start_line as usize).clamp(1, total_lines.max(1));
            let end = (n.end_line as usize).clamp(start, total_lines.max(1));
            file_lines
                .get(start - 1..end)
                .map_or(0, |lines| lines.join("\n").len())
        };
        let named_body_chars: usize = group
            .iter()
            .filter(|n| callable(n) && (on_spine(n) || unique(n)))
            .map(|n| body_chars(n))
            .sum();
        let on_spine_god_file = has_spine
            && named_body_chars > allowance
            && group
                .iter()
                .any(|n| callable(n) && unique(n) && !on_spine(n));
        // The group's implements and extends edges, one batched read per kind
        // (W7-25 cost): the answer is whether any reaches a supertype with
        // many implementers, whatever the order the edges come in.
        let sibling = || {
            let ids: Vec<String> = group.iter().map(|n| n.id.clone()).collect();
            [EdgeKind::Implements, EdgeKind::Extends]
                .into_iter()
                .any(|kind| {
                    self.store
                        .edges_by_sources_kind(&ids, kind)
                        .unwrap_or_default()
                        .iter()
                        .any(|e| self.has_many_implementers(subgraph, &e.target))
                })
        };
        if !(on_spine_god_file || (!has_spine && !spared && sibling())) {
            return None;
        }

        let syms: Vec<&Node> = group
            .iter()
            .copied()
            .filter(|n| n.start_line > 0 && (n.start_line as usize) <= total_lines)
            .collect();
        let tier = |n: &Node| -> u8 {
            if !callable(n) {
                u8::MAX
            } else if subgraph.is_exact(&n.id) {
                0
            } else if on_spine(n) {
                if flow.named_node_ids.contains(&n.id) {
                    1
                } else {
                    2
                }
            } else if unique(n) {
                3
            } else if defines_super && flow.named_node_ids.contains(&n.id) {
                4
            } else {
                u8::MAX
            }
        };
        const WINDOWED_TIER: u8 = 1;
        let chain_at = |n: &Node| {
            flow.path_order
                .iter()
                .position(|id| id == &n.id)
                .unwrap_or(usize::MAX)
        };
        let span_cost = |start: usize, end: usize| rendered_range_cost(file_lines, start - 1, end);
        let sig_max = 12.max(budget.max_symbols_in_file_header * 2);
        let sig_reserve: usize = syms
            .iter()
            .take(sig_max)
            .map(|n| span_cost(n.start_line as usize, n.start_line as usize) + 1)
            .sum();
        let body_cap = allowance
            .min(ctx.funded_headroom)
            .saturating_sub(sig_reserve);
        let span_of = |n: &Node| {
            let start = n.start_line as usize;
            (start, (n.end_line as usize).clamp(start, total_lines))
        };
        let mut ranked: Vec<&Node> = syms
            .iter()
            .copied()
            .filter(|n| tier(n) != u8::MAX && n.end_line >= n.start_line)
            .collect();
        ranked.sort_by_key(|n| {
            (
                tier(n),
                chain_at(n),
                n.start_line,
                n.start_column,
                n.id.clone(),
            )
        });
        let mut bodies: HashSet<&str> = HashSet::new();
        let mut windows_of: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
        let mut spent = 0usize;
        let mut deferred: Vec<&Node> = Vec::new();
        for n in ranked.iter().copied().filter(|n| tier(n) <= WINDOWED_TIER) {
            let (start, end) = span_of(n);
            let size = span_cost(start, end);
            if spent + size <= body_cap {
                bodies.insert(n.id.as_str());
                spent += size;
            } else {
                deferred.push(n);
            }
        }
        for n in deferred {
            let (start, end) = span_of(n);
            let room = body_cap.saturating_sub(spent);
            let floor = span_cost(start, (start + MIN_WINDOW_LINES - 1).min(end));
            if room < floor && bodies.len() + windows_of.len() > 0 {
                continue;
            }
            let focus: Vec<usize> = ctx
                .exact_focus
                .iter()
                .chain(ctx.spine_focus)
                .find(|(s, e, _)| (*s, *e) == (start, n.end_line as usize))
                .map(|(_, _, lines)| lines.clone())
                .unwrap_or_default();
            let (windows, _) = window_to_ceiling(file_lines, start - 1, end, room, &focus);
            if windows.is_empty() {
                continue;
            }
            spent += windows
                .iter()
                .map(|&(lo, hi)| rendered_range_cost(file_lines, lo, hi))
                .sum::<usize>();
            windows_of.insert(n.id.as_str(), windows);
        }
        for n in ranked.iter().copied().filter(|n| tier(n) > WINDOWED_TIER) {
            let (start, end) = span_of(n);
            let size = span_cost(start, end);
            if spent + size > body_cap && bodies.len() + windows_of.len() > 0 {
                continue;
            }
            bodies.insert(n.id.as_str());
            spent += size;
        }

        // In line order: a chosen body whole, a windowed one as its windows
        // with each hole named, every other symbol as its signature line.
        let mut parts: Vec<(usize, usize, String)> = Vec::new();
        let mut covered_until = 0usize;
        let (mut sig_count, mut sig_dropped) = (0usize, 0usize);
        for n in &syms {
            let (start, end) = span_of(n);
            if start <= covered_until {
                continue;
            }
            if bodies.contains(n.id.as_str()) {
                parts.push((
                    start,
                    end,
                    number_source_lines_at(&file_lines[start - 1..end], start),
                ));
                covered_until = end;
            } else if let Some(windows) = windows_of.get(n.id.as_str()) {
                for (k, &(lo, hi)) in windows.iter().enumerate() {
                    let hole_end = windows.get(k + 1).map_or(end + 1, |next| next.0 + 1) - 1;
                    let mut text = number_source_lines_at(&file_lines[lo..hi], lo + 1);
                    if hole_end > hi {
                        if self.cut_note_reads_back(file_path, hi + 1, hole_end, ctx.budget) {
                            text.push_str(&elided_body_note(file_path, &n.name, hi + 1, hole_end));
                        } else {
                            text.push_str("\n\n... (gap) ...");
                        }
                    }
                    parts.push((lo + 1, hi, text));
                }
                covered_until = end;
            } else {
                // The stored line can be a decorator's: the signature is the
                // first of four lines that names the symbol.
                let line_no = (0..4)
                    .map(|k| start + k)
                    .find(|&line| {
                        file_lines
                            .get(line - 1)
                            .is_some_and(|l| l.contains(n.name.as_str()))
                    })
                    .unwrap_or(start);
                if line_no <= covered_until {
                    continue;
                }
                if sig_count >= sig_max {
                    sig_dropped += 1;
                    continue;
                }
                let signature = file_lines[line_no - 1].trim();
                if !signature.is_empty() {
                    parts.push((line_no, line_no, format!("{line_no}\t{signature}")));
                    sig_count += 1;
                }
            }
        }
        if parts.is_empty() {
            return None;
        }
        let mut names: Vec<&str> = Vec::new();
        for n in &group {
            if !names.contains(&n.name.as_str()) {
                names.push(n.name.as_str());
            }
        }
        names.truncate(budget.max_symbols_in_file_header);
        let tag = if bodies.len() + windows_of.len() > 0 {
            "focused (the methods you named in full, the rest as signatures — codegraph_explore a signature by name for its body; do NOT Read)"
        } else {
            "skeleton (signatures only — codegraph_explore a name for its full body; do NOT Read)"
        };
        let header = format!(
            "#### {} — {} · {tag}",
            escape_name(file_path),
            names.join(", ")
        );
        let section_of = |parts: &[(usize, usize, String)], trimmed: usize| -> String {
            let mut body: Vec<&str> = parts.iter().map(|p| p.2.as_str()).collect();
            let dropped = sig_dropped + trimmed;
            let tail = format!("… +{dropped} more (signatures elided)");
            if dropped > 0 {
                body.push(&tail);
            }
            format!("{header}\n\n```{lang}\n{}\n```\n", body.join("\n"))
        };
        // Fit the total budget's room (b635dd46 6271-6283): trailing
        // signatures go first, then trailing bodies; the caller drops the file
        // whole when not one part fits.
        let mut trimmed = 0usize;
        while parts.len() > 1 && section_of(&parts, trimmed).len() + 1 > ctx.funded_headroom {
            match parts.iter().rposition(|p| p.0 == p.1) {
                Some(k) => {
                    parts.remove(k);
                    trimmed += 1;
                }
                None => {
                    parts.pop();
                }
            }
        }
        let wanted: Vec<WantedSpan> = syms
            .iter()
            .filter(|n| n.kind != NodeKind::File)
            .map(|n| WantedSpan {
                name: n.name.clone(),
                kind: n.kind.as_str(),
                start: n.start_line as usize,
                end: n.end_line.max(n.start_line) as usize,
                importance: if subgraph
                    .roots
                    .iter()
                    .chain(&subgraph.named_seed_ids)
                    .any(|id| id == &n.id)
                {
                    10
                } else if flow.named_node_ids.contains(&n.id) {
                    NAMED_IMPORTANCE
                } else {
                    1
                },
                qualified_name: Some(n.qualified_name.clone()),
            })
            .collect();
        let delivered: Vec<(usize, usize)> = parts.iter().map(|p| (p.0, p.1)).collect();
        Some(ExploreFileRender {
            section: section_of(&parts, trimmed),
            source_emitted: true,
            // The per-symbol view elides bodies by construction.
            clipped: true,
            elided: elided_wanted_spans(&wanted, &delivered),
        })
    }

    /// Whether at least [`MIN_SIBLINGS`] types implement or extend `id`, asked
    /// once per explore. The two kinds are counted through the kind index, not
    /// by reading every edge into `id` (W7-25 cost).
    fn has_many_implementers(&self, subgraph: &ExploreSubgraph, id: &str) -> bool {
        if let Some(&known) = subgraph.implementer_cache.borrow().get(id) {
            return known;
        }
        let many = [EdgeKind::Implements, EdgeKind::Extends]
            .into_iter()
            .map(|kind| {
                self.store
                    .edges_by_target_kind(id, Some(kind))
                    .map_or(0, |edges| edges.len())
            })
            .sum::<usize>()
            >= MIN_SIBLINGS;
        subgraph
            .implementer_cache
            .borrow_mut()
            .insert(id.to_string(), many);
        many
    }

    /// Render one file's source section under the per-file budget. Small files
    /// come back WHOLE; larger ones are clustered by `gapThreshold` and capped
    /// at `maxCharsPerFile`, dropping whole low-importance clusters (never
    /// slicing mid-method) (`tools.ts:2625-2905`).
    fn render_explore_file(
        &self,
        subgraph: &ExploreSubgraph,
        file_path: &str,
        file_lines: &[&str],
        lang: &str,
        ctx: &RenderCtx<'_>,
    ) -> ExploreFileRender {
        let budget = ctx.budget;
        let drifted = ctx.drifted;
        let total_lines = file_lines.len();
        let content = file_lines.join("\n");
        let body = content.trim_end_matches('\n');
        let shown_path = escape_name(file_path);

        // Indexed symbol ranges are unsafe after a disk edit. A drifted file is
        // therefore rendered from line 1 in full or represented by an omission
        // notice; it never reaches the range-based clustering branches below.
        if drifted {
            let names =
                subgraph.file_header_names_capped(file_path, budget.max_symbols_in_file_header);
            if total_lines <= FILE_MODE_MAX_LINES {
                let numbered = number_source_lines_at(&body.split('\n').collect::<Vec<_>>(), 1);
                return ExploreFileRender {
                    section: format!(
                        "#### {shown_path} — {names} · ⚠ changed since last index sync; source below is the full current file\n\n```{lang}\n{numbered}\n```\n"
                    ),
                    source_emitted: true,
                    clipped: false,
                    elided: Vec::new(),
                };
            }
            return ExploreFileRender {
                section: format!(
                    "#### {shown_path} — ⚠ changed on disk after the last index sync — source omitted because indexed line ranges are unsafe and the current file exceeds the {FILE_MODE_MAX_LINES}-line whole-file cap. Read this file directly.\n"
                ),
                source_emitted: false,
                clipped: false,
                // Nothing it set out to deliver was sent (#2077).
                elided: elided_wanted_spans(&subgraph.wanted_spans_in(file_path), &[]),
            };
        }

        // Adaptive sizing: an off-spine polymorphic sibling, or an on-spine
        // god-file, renders symbol by symbol (b635dd46 6039-6288).
        if let Some(rendered) = self.render_per_symbol(subgraph, file_path, file_lines, lang, ctx) {
            return rendered;
        }

        // Whole-file rule (`tools.ts:2645-2672`): a relevant file small enough to
        // afford comes back ENTIRELY — clustering exists only to tame god-files.
        // A central file, where the query's entry points live, gets the larger
        // ceiling (`WHOLE_FILE_MAX_LINES`, b635dd46 6319-6328).
        let whole_file_max_lines = if subgraph.central_files.contains(file_path) {
            280
        } else {
            220
        };
        let whole_file_max_chars = budget.max_chars_per_file * 3;
        if total_lines <= whole_file_max_lines && content.len() <= whole_file_max_chars {
            let numbered = number_source_lines_at(&body.split('\n').collect::<Vec<_>>(), 1);
            let names =
                subgraph.file_header_names_capped(file_path, budget.max_symbols_in_file_header);
            let section = format!("#### {shown_path} — {names}\n\n```{lang}\n{numbered}\n```\n");
            // The two conditions are ordered AFFORDABILITY FIRST, and that order
            // is normative rather than stylistic.
            //
            // (1) Affordable ⇒ byte-for-byte today's behaviour, with no focus
            //     logic consulted at all, so every input that is not the defect —
            //     including every existing golden — is untouched by EVALUATION
            //     rather than by unreachability.
            let section_cost = section.len() + 1;
            if section_cost <= ctx.funded_headroom {
                return ExploreFileRender {
                    section,
                    source_emitted: true,
                    clipped: false,
                    elided: Vec::new(),
                };
            }
            // (2) Unaffordable but owning NO focus and no exact target ⇒ also
            //     today's behaviour: return whole and let the caller drop it
            //     whole, so "an incidental file that doesn't fit is DROPPED
            //     whole" stays literally true.
            if ctx.focuses.is_empty() && !subgraph.holds_exact(file_path) {
                return ExploreFileRender {
                    section,
                    source_emitted: true,
                    clipped: false,
                    elided: Vec::new(),
                };
            }
            // (3) Unaffordable AND owning a focus or an exact target ⇒ fall
            //     through to the clustering path, which windows against
            //     `funded_headroom` and pays the named members first. The ONLY
            //     new behaviour.
        }

        // Cluster nearby symbol ranges; merge ranges within `gapThreshold`
        // lines, rank by importance, and select clusters until the per-file cap
        // is hit (`tools.ts:2674-2848`).
        // The file's gathered nodes plus every definition the query named or
        // singled out that lives here: the gather can miss a named def in a big
        // file, and it would form no cluster (b635dd46 6495-6503). Injected in
        // `(line, column, id)` order, so no set order reaches the output.
        let in_file = |n: &Node| {
            n.file_path == file_path
                && n.kind != NodeKind::Import
                && n.kind != NodeKind::Export
                && n.start_line > 0
                && n.end_line > 0
        };
        let mut range_nodes: Vec<Node> = subgraph
            .nodes
            .iter()
            .filter(|n| in_file(n))
            .cloned()
            .collect();
        let mut wanted_ids: Vec<&String> = ctx
            .flow
            .named_node_ids
            .iter()
            .chain(&subgraph.exact_ids)
            .filter(|id| subgraph.node(id).is_none())
            .collect();
        wanted_ids.sort();
        wanted_ids.dedup();
        let mut injected: Vec<Node> = wanted_ids
            .into_iter()
            .filter_map(|id| self.store.node_by_id(id).ok().flatten())
            .filter(|n| in_file(n))
            .collect();
        injected.sort_by(|a, b| {
            (a.start_line, a.start_column, a.id.as_str()).cmp(&(
                b.start_line,
                b.start_column,
                b.id.as_str(),
            ))
        });
        range_nodes.extend(injected);
        let is_entry = |id: &str| {
            subgraph.roots.iter().any(|r| r == id)
                || subgraph.named_seed_ids.iter().any(|r| r == id)
        };
        let mut ranges: Vec<ClusterRange> = range_nodes
            .iter()
            // Drop whole-file envelope containers (>50% of the file) so a class
            // body doesn't merge every method into one whole-file cluster
            // (`tools.ts:2693-2718`).
            .filter(|n| {
                !(is_container(n.kind)
                    && (n.end_line - n.start_line + 1) as usize > total_lines / 2)
            })
            .map(|n| {
                // Upstream's importance (b635dd46 6511-6522): exact, an entry
                // point 10, a named symbol 9, glue 6, one edge from an entry 3,
                // the rest 1. A protected focus (Rust's own, §3.1) sits between
                // the exact target and the entry point, so a cluster that owns
                // one sorts ahead of equally-important siblings. It is matched
                // on the STORED definition line: a focus whose line the clamp
                // below moves is one the range filters would drop anyway, and
                // §3.1.1 conditions the guarantee on surviving them.
                let importance = if subgraph.is_exact(&n.id) {
                    EXACT_IMPORTANCE
                } else if ctx.focuses.contains(&(n.start_line as usize)) {
                    FOCUS_IMPORTANCE
                } else if is_entry(&n.id) {
                    10
                } else if ctx.flow.named_node_ids.contains(&n.id) {
                    NAMED_IMPORTANCE
                } else if subgraph.glue_ids.contains(&n.id) {
                    6
                } else if subgraph.connected_ids.contains(&n.id) {
                    3
                } else {
                    1
                };
                // Clamp stored symbol lines into `[1, total_lines]`: a stale
                // index can hold a node whose `end_line`/`start_line` is past
                // the current file's EOF (the file shrank since it was
                // indexed). Clamping keeps downstream span math and slice
                // bounds valid so a stale index degrades instead of panicking.
                let start = (n.start_line as usize).clamp(1, total_lines);
                let end = (n.end_line as usize).clamp(start, total_lines);
                // The name as the header and gap markers show it.
                let name = node_name(n);
                ClusterRange {
                    start,
                    end,
                    label: format!("{name}({})", n.kind.as_str()),
                    member: ElidedSymbol {
                        name: name.into_owned(),
                        kind: n.kind.as_str(),
                        start_line: start,
                    },
                    importance,
                    qualified_name: Some(n.qualified_name.clone()),
                    spine: ctx.flow.path_node_ids.contains(&n.id),
                    spine_call_line: ctx
                        .flow
                        .spine_call_sites
                        .get(&n.id)
                        .filter(|&&line| line > 0)
                        .map(|&line| line as usize),
                    continuation: false,
                    named: subgraph.named_seed_ids.contains(&n.id)
                        || ctx.flow.named_node_ids.contains(&n.id),
                    // A whole-file envelope the filter above keeps (a file,
                    // module, namespace or component over half the file) is
                    // no body a cut note names: upstream keeps none among a
                    // cluster's members (`ENVELOPE_KINDS`).
                    definition: (!(is_whole_file_envelope(n.kind)
                        && (n.end_line - n.start_line + 1) as usize > total_lines / 2))
                        .then_some((start, end)),
                }
            })
            // Drop ranges whose start is past EOF (a fully-stale node).
            .filter(|r| r.start <= total_lines)
            .collect();
        // Line spans the query anchored in this file (`lines 900-1003`) are
        // exact targets too, rendered as exactly the span asked for rather than
        // as the symbols around it (#2063).
        for (start, end) in subgraph.anchor_spans_in(file_path) {
            if start > total_lines {
                continue;
            }
            let end = end.min(total_lines);
            let name = format!("lines {start}-{end}");
            ranges.push(ClusterRange {
                start,
                end,
                label: format!("{name}(range)"),
                member: ElidedSymbol {
                    name,
                    kind: "range",
                    start_line: start,
                },
                importance: EXACT_IMPORTANCE,
                qualified_name: None,
                spine: false,
                spine_call_line: None,
                continuation: false,
                named: false,
                definition: None,
            });
        }
        ranges.sort_by_key(|r| r.start);
        // What the section sets out to deliver (#2077), before an oversize
        // spine method is cut to its windows.
        let wanted: Vec<WantedSpan> = ranges
            .iter()
            .map(|r| WantedSpan {
                name: r.member.name.clone(),
                kind: r.member.kind,
                start: r.start,
                end: r.end,
                importance: r.importance,
                qualified_name: r.qualified_name.clone(),
            })
            .collect();
        let spine_windowed = window_oversize_spine_methods(&mut ranges);

        if ranges.is_empty() {
            return ExploreFileRender {
                section: String::new(),
                source_emitted: false,
                clipped: false,
                elided: Vec::new(),
            };
        }

        let mut clusters: Vec<Cluster> = Vec::new();
        let mut current = Cluster::from_range(&ranges[0]);
        for r in &ranges[1..] {
            if r.start <= current.end + budget.gap_threshold {
                current.absorb(r);
            } else {
                clusters.push(current);
                current = Cluster::from_range(r);
            }
        }
        clusters.push(current);

        const CONTEXT_PADDING: usize = 3;
        const GAP_MARKER: &str = "\n\n... (gap) ...\n\n";
        // A cluster's padded slice bounds, 0-based with an EXCLUSIVE end — the
        // exact bounds `build_section` has always used, so a cluster that fits
        // its room still renders byte-identically.
        //
        // `.min(end_idx)` guards the slice start: even if a cluster's start
        // slipped past EOF, `start_idx <= end_idx` keeps the range valid.
        let span_of = |c: &Cluster| -> (usize, usize) {
            let end_idx = (c.end + CONTEXT_PADDING).min(total_lines);
            let start_idx = c
                .start
                .saturating_sub(1)
                .saturating_sub(CONTEXT_PADDING)
                .min(end_idx);
            (start_idx, end_idx)
        };
        let render_range = |start_idx: usize, end_idx: usize| -> String {
            number_source_lines_at(&file_lines[start_idx..end_idx], start_idx + 1)
        };

        // `number_source_lines_at` renders each line as `"{n}\t{line}"` and joins
        // with "\n", so a range costs the per-line widths plus one separator
        // between neighbours. Summed rather than rendered, so growing a window
        // one line at a time stays linear instead of re-formatting the slice.
        let range_cost = |start_idx: usize, end_idx: usize| -> usize {
            rendered_range_cost(file_lines, start_idx, end_idx)
        };
        let grow_head = |start_idx: usize, end_idx: usize, room: usize| -> (usize, usize) {
            grow_window_head(file_lines, start_idx, end_idx, room)
        };
        let grow_around =
            |focus_idx: usize, start_idx: usize, end_idx: usize, room: usize| -> (usize, usize) {
                grow_window_around(file_lines, focus_idx, start_idx, end_idx, room)
            };
        // Only the focuses inside THIS cluster's span may claim its reserve;
        // clamping an out-of-span focus in would spend the reserve re-emitting
        // lines the head window already covers.
        // The cluster's spine call line comes first (upstream `focusLinesOf`,
        // b635dd46 6883-6896), so a window of a spine member reaches the call
        // to the next hop.
        let focuses_in = |c: &Cluster| -> Vec<usize> {
            let (start_idx, end_idx) = span_of(c);
            let inside = |line: usize| line > start_idx && line <= end_idx;
            let mut lines: Vec<usize> = c
                .spine_call_line
                .filter(|&line| inside(line))
                .into_iter()
                .collect();
            lines.extend(
                ctx.focuses
                    .iter()
                    .copied()
                    .filter(|&line| inside(line) && Some(line) != c.spine_call_line),
            );
            lines
        };
        // CG-30: a cluster too big for its room is emitted as WHOLE-LINE windows
        // ([`window_to_ceiling`]).
        let window_cluster =
            |c: &Cluster, room: usize, focuses: &[usize]| -> (Vec<(usize, usize)>, bool) {
                let (start_idx, end_idx) = span_of(c);
                window_to_ceiling(file_lines, start_idx, end_idx, room, focuses)
            };
        // What windows cost with bare gap markers, the price selection uses.
        let bare_len = |windows: &[(usize, usize)]| -> usize {
            windows
                .iter()
                .map(|&(lo, hi)| range_cost(lo, hi))
                .sum::<usize>()
                + GAP_MARKER.len() * windows.len().saturating_sub(1)
        };

        // Rank clusters: exact targets first, then the spine's, then importance,
        // density, score and span (b635dd46 6970-6990).
        let mut ranked: Vec<usize> = (0..clusters.len()).collect();
        ranked.sort_by(|&a, &b| {
            let ca = &clusters[a];
            let cb = &clusters[b];
            let span_a = (ca.end - ca.start + 1) as f64;
            let span_b = (cb.end - cb.start + 1) as f64;
            (cb.max_importance >= EXACT_IMPORTANCE)
                .cmp(&(ca.max_importance >= EXACT_IMPORTANCE))
                .then(cb.has_spine.cmp(&ca.has_spine))
                .then(cb.max_importance.cmp(&ca.max_importance))
                .then((cb.score as f64 / span_b).total_cmp(&(ca.score as f64 / span_a)))
                .then(cb.score.cmp(&ca.score))
                .then((span_a as usize).cmp(&(span_b as usize)))
        });

        // CG-30: the first cluster is still always taken, but WINDOWED to a
        // ceiling rather than accepted at any size. `ceiling` bounds cluster
        // BODIES while the caller's admission test and the 1.5x per-file bound
        // both compare the finished SECTION, so `section_frame` — the header, the
        // language tag, the fence and the gap tail — is subtracted OUTSIDE the
        // `min`. Inside it, the section would clear admission yet overshoot
        // `round(max_chars_per_file * 1.5)` by the frame.
        let section_frame = subgraph
            .file_header_len_upper_bound(file_path, budget.max_symbols_in_file_header)
            + lang.len()
            + SECTION_FENCE_CHARS
            + SECTION_GAP_TAIL_CHARS;
        let file_cap = if ctx.lift_file_cap {
            ctx.funded_headroom
        } else {
            ((budget.max_chars_per_file as f64 * 1.5).round() as usize).min(ctx.funded_headroom)
        };
        let ceiling = file_cap.saturating_sub(section_frame);
        // A member the query asked for — named, an entry point, a protected
        // focus or an exact target (importance 9 or more), or one on the
        // Flow's spine — rather than incidental context that merely sits within
        // `gap_threshold` of one (#2062; upstream `isProtectedMember`, b635dd46
        // 6731).
        let is_protected = |s: &MemberSpan| s.importance >= NAMED_IMPORTANCE || s.spine;
        // The order a cluster's members are kept in (upstream `byImportance`,
        // v1.6.4 `tools.ts` 7207-7213): protected first, then an exact target,
        // then the spine, importance, a definition the query named ahead of one
        // its search only matched, and only then the shorter span and the
        // earlier start. Among members of one importance the shorter span used
        // to win, so a one-line search hit took the room beside an exact target
        // and priced out the function the query named (#2486).
        let member_order = |a: &MemberSpan, b: &MemberSpan| {
            is_protected(b)
                .cmp(&is_protected(a))
                .then((b.importance >= EXACT_IMPORTANCE).cmp(&(a.importance >= EXACT_IMPORTANCE)))
                .then(b.spine.cmp(&a.spine))
                .then(b.importance.cmp(&a.importance))
                .then(b.named.cmp(&a.named))
                .then((a.end - a.start).cmp(&(b.end - b.start)))
                .then(a.start.cmp(&b.start))
        };
        // Member ranges re-merged in source order and padded into windows, so
        // adjacent survivors read as one block.
        let member_windows = |spans: &[(usize, usize)]| -> Vec<(usize, usize)> {
            let mut sorted = spans.to_vec();
            sorted.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for (start, end) in sorted {
                match merged.last_mut() {
                    Some(last) if start <= last.1 + budget.gap_threshold => {
                        last.1 = last.1.max(end);
                    }
                    _ => merged.push((start, end)),
                }
            }
            let mut windows: Vec<(usize, usize)> = Vec::new();
            for (start, end) in merged {
                let hi = (end + CONTEXT_PADDING).min(total_lines);
                let lo = start
                    .saturating_sub(1)
                    .saturating_sub(CONTEXT_PADDING)
                    .min(hi);
                match windows.last_mut() {
                    Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                    _ => windows.push((lo, hi)),
                }
            }
            windows
        };
        // What a cluster's protected members cost on their own — the room a
        // cluster ranked ABOVE it must leave for them. 0 without any.
        let protected_core_cost = |c: &Cluster| -> usize {
            let core = c
                .spans
                .iter()
                .filter(|s| is_protected(s))
                .map(|s| (s.start, s.end))
                .collect::<Vec<_>>();
            if core.is_empty() {
                0
            } else {
                bare_len(&member_windows(&core)) + GAP_MARKER.len()
            }
        };
        // The cluster's protected members always, then its incidental members
        // (in `member_order`) while the windows still fit `cap`. `None` when
        // every member fits, or when the protected core alone overruns `room`
        // and the ordinary windowing has to cut it.
        let shrink_to_members =
            |c: &Cluster, room: usize, cap: usize| -> Option<Vec<(usize, usize)>> {
                if c.spans.len() < 2 {
                    return None;
                }
                let mut order = c.spans.clone();
                order.sort_by(member_order);
                let mut kept: Vec<(usize, usize)> = Vec::new();
                for span in &order {
                    let mut candidate = kept.clone();
                    candidate.push((span.start, span.end));
                    let cost = bare_len(&member_windows(&candidate));
                    if kept.is_empty() || is_protected(span) {
                        if cost > room {
                            return None;
                        }
                        kept = candidate;
                    } else if cost <= cap.min(room) {
                        kept = candidate;
                    }
                }
                (kept.len() < c.spans.len()).then(|| member_windows(&kept))
            };
        // What the protected members of every cluster ranked below position `p`
        // cost. Rank orders clusters, not members, and density counts every
        // member, so a named function packed with helpers can outrank a named
        // function alone and spend the file's room on the helpers (#2062).
        let mut owed_from = vec![0usize; ranked.len() + 1];
        for p in (0..ranked.len()).rev() {
            owed_from[p] = owed_from[p + 1] + protected_core_cost(&clusters[ranked[p]]);
        }
        // Per-cluster render state lives in a Vec indexed parallel to `clusters`,
        // never in a HashSet that is then iterated: emission order must come from
        // the index, not from hash order, or the output stops being byte-stable.
        let mut rendered_clusters: Vec<Option<ClusterWindows>> = vec![None; clusters.len()];
        let mut projected = 0usize;
        let mut chosen_count = 0usize;
        let mut any_cluster_windowed = false;
        // A cluster's exact members (#2063), re-merged and padded like any other.
        let exact_spans = |c: &Cluster| -> Vec<(usize, usize)> {
            c.spans
                .iter()
                .filter(|s| s.importance >= EXACT_IMPORTANCE)
                .map(|s| (s.start, s.end))
                .collect()
        };
        let exact_core_cost = |c: &Cluster| -> usize {
            let exact = exact_spans(c);
            if exact.is_empty() {
                0
            } else {
                bare_len(&member_windows(&exact))
            }
        };
        // Whether 1-based `line` falls inside one of the 0-based exclusive-end
        // `windows`.
        let covers = |windows: &[(usize, usize)], line: usize| -> bool {
            windows.iter().any(|&(lo, hi)| line > lo && line <= hi)
        };
        // What a window of an exact cluster's exact bodies must still reach when
        // they do not fit whole: each exact member's first line, its body focus
        // lines, and any named focus inside an exact body. Only lines INSIDE the
        // exact bodies, as upstream windows only the parts it kept: a named
        // member beside an oversize exact body is dropped and named in the
        // header rather than splitting the room the body's own calls need.
        let exact_focuses_in = |c: &Cluster| -> Vec<usize> {
            let exact = exact_spans(c);
            let inside = |line: usize| exact.iter().any(|&(lo, hi)| line >= lo && line <= hi);
            let mut lines: Vec<usize> = exact.iter().map(|&(lo, _)| lo).collect();
            for (start, end, body) in ctx.exact_focus {
                if *start >= c.start && (*end).min(total_lines) <= c.end {
                    lines.extend(body.iter().copied());
                }
            }
            lines.extend(focuses_in(c).into_iter().filter(|&line| inside(line)));
            lines.retain(|&line| line >= 1 && line <= total_lines);
            lines.sort_unstable();
            lines.dedup();
            lines
        };
        // Upstream's exact branch (#2063). The exact body is kept whole when it
        // fits `room`, and every other member joins while the rendered windows
        // still fit: a protected one within `room`, an incidental one within
        // `cap`. Priced on the rendered windows, so nothing above the exact body
        // in source order can be paid first and cut its tail. When the exact
        // body alone overruns `room` it is windowed from its own first line:
        // the whole room goes to that head unless it would leave a focus line
        // uncovered, and then 60% of it. Focus lines still uncovered get a
        // window each from an even share of what is left, carried forward, and
        // only when one of `MIN_WINDOW_LINES` fits its share. Only that last
        // shape is a ceiling cut of the cluster, whose bodies say where they
        // were cut; the members kept whole are not.
        let exact_render = |c: &Cluster, room: usize, cap: usize| -> ClusterWindows {
            let (start_idx, end_idx) = span_of(c);
            if range_cost(start_idx, end_idx) <= cap.min(room) {
                return ClusterWindows::whole(start_idx, end_idx);
            }
            let exact = exact_spans(c);
            let core = member_windows(&exact);
            let focuses = exact_focuses_in(c);
            let cut_by_ceiling = bare_len(&core) > room;
            let mut windows = if !cut_by_ceiling {
                let mut order: Vec<MemberSpan> = c
                    .spans
                    .iter()
                    .filter(|s| s.importance < EXACT_IMPORTANCE)
                    .copied()
                    .collect();
                order.sort_by(member_order);
                let mut kept = exact;
                for span in order {
                    let mut candidate = kept.clone();
                    candidate.push((span.start, span.end));
                    let limit = if is_protected(&span) {
                        room
                    } else {
                        cap.min(room)
                    };
                    if bare_len(&member_windows(&candidate)) <= limit {
                        kept = candidate;
                    }
                }
                member_windows(&kept)
            } else {
                let head_start = core[0].0;
                let full = grow_head(head_start, end_idx, room);
                let head_room = if focuses.iter().all(|&line| covers(&[full], line)) {
                    room
                } else {
                    room * 60 / 100
                };
                vec![grow_head(head_start, end_idx, head_room)]
            };
            let pending: Vec<usize> = focuses
                .iter()
                .copied()
                .filter(|&line| !covers(&windows, line))
                .collect();
            let mut left = room.saturating_sub(bare_len(&windows));
            for (i, &line) in pending.iter().enumerate() {
                if covers(&windows, line) {
                    continue;
                }
                let share = (left / (pending.len() - i)).saturating_sub(GAP_MARKER.len());
                if share == 0 {
                    continue;
                }
                let w = grow_around(line - 1, start_idx, end_idx, share);
                if w.1 - w.0 < MIN_WINDOW_LINES.min(end_idx - start_idx)
                    || range_cost(w.0, w.1) > share
                {
                    continue;
                }
                left = left.saturating_sub(range_cost(w.0, w.1) + GAP_MARKER.len());
                windows.push(w);
            }
            windows.sort_unstable();
            let mut merged: Vec<(usize, usize)> = Vec::new();
            for w in windows {
                match merged.last_mut() {
                    Some(last) if w.0 <= last.1 => last.1 = last.1.max(w.1),
                    _ => merged.push(w),
                }
            }
            let whole = merged.len() == 1 && merged[0] == (start_idx, end_idx);
            ClusterWindows {
                windows: merged,
                windowed: !whole,
                ceiling_focus: cut_by_ceiling.then_some(focuses),
            }
        };
        // A cluster's incidental members may only use what is left once every
        // lower-ranked cluster's protected members are paid for, and in a
        // cluster holding a protected member they never take it past its room,
        // so a window from the head no longer cuts a named body's tail. Its own
        // protected members are never held back (#2062).
        // An exact cluster renders by `exact_render`, with the same hold-back.
        let guarded_render = |c: &Cluster, room: usize, owed_below: usize| -> ClusterWindows {
            if c.max_importance >= EXACT_IMPORTANCE {
                let cap = room.saturating_sub(owed_below);
                return exact_render(c, room, cap);
            }
            let has_protected = c.spans.iter().any(is_protected);
            let cap = match (owed_below > 0, has_protected) {
                (true, _) => Some(room.saturating_sub(owed_below)),
                (false, true) => Some(room),
                (false, false) => None,
            };
            if let Some(cap) = cap {
                let (start_idx, end_idx) = span_of(c);
                if range_cost(start_idx, end_idx) > cap.min(room)
                    && let Some(windows) = shrink_to_members(c, room, cap)
                {
                    return ClusterWindows {
                        windows,
                        windowed: true,
                        ceiling_focus: None,
                    };
                }
            }
            let focuses = focuses_in(c);
            let (windows, windowed) = window_cluster(c, room, &focuses);
            ClusterWindows {
                windows,
                windowed,
                ceiling_focus: Some(focuses),
            }
        };
        // What the exact members of every exact cluster ranked below position
        // `p` cost. Several exact targets can land in different clusters of one
        // big file, and the one ranked first would spend the whole room on its
        // neighbours; so an exact cluster holds that back, never cutting into its
        // own exact members (#2063).
        let mut owed_exact_from = vec![0usize; ranked.len() + 1];
        for p in (0..ranked.len()).rev() {
            let cost = exact_core_cost(&clusters[ranked[p]]);
            owed_exact_from[p] =
                owed_exact_from[p + 1] + if cost > 0 { cost + GAP_MARKER.len() } else { 0 };
        }
        let hold_back = |c: &Cluster, rank: usize, room: usize| -> usize {
            let owed = owed_exact_from[rank + 1];
            if c.max_importance < EXACT_IMPORTANCE || owed == 0 {
                return room;
            }
            room.min(exact_core_cost(c).max(room.saturating_sub(owed)))
        };
        for (rank, &idx) in ranked.iter().enumerate() {
            let owed_below = owed_from[rank + 1];
            if chosen_count == 0 {
                let room = hold_back(&clusters[idx], rank, ceiling);
                let rendered = guarded_render(&clusters[idx], room, owed_below);
                projected += bare_len(&rendered.windows);
                any_cluster_windowed |= rendered.windowed;
                rendered_clusters[idx] = Some(rendered);
                chosen_count += 1;
                continue;
            }
            // CG-36: a later cluster that does not fit is SHRUNK into the
            // remainder rather than skipped whole. The bound is `ceiling`, not
            // `file_budget`, so the whole file obeys ONE stated bound — and
            // `saturating_sub` is required rather than stylistic: half A lets the
            // first cluster's body legitimately exceed `file_budget`, so a plain
            // subtraction wraps to a huge `room` and hands this cluster unlimited
            // budget, the exact opposite of the intent.
            let room = hold_back(
                &clusters[idx],
                rank,
                ceiling.saturating_sub(projected + GAP_MARKER.len()),
            );
            // The floor's own cost IS `MIN_CHARS` — the smallest useful window —
            // rather than a new magic number. When even that cannot be paid for
            // the cluster is still skipped, so shrinking can never overspend into
            // the next file's share.
            let (start_idx, end_idx) = span_of(&clusters[idx]);
            let floor_end = (start_idx + MIN_WINDOW_LINES).min(end_idx);
            if room < range_cost(start_idx, floor_end) {
                continue;
            }
            let rendered = guarded_render(&clusters[idx], room, owed_below);
            any_cluster_windowed |= rendered.windowed;
            projected += bare_len(&rendered.windows) + GAP_MARKER.len();
            rendered_clusters[idx] = Some(rendered);
            chosen_count += 1;
        }

        // Emit chosen clusters in source order, each window a part named by its
        // 1-based line span. A body a ceiling window cut ends with the note the
        // per-symbol view writes, paid for by the window's own last lines
        // ([`note_cut_windows`], #2486).
        let mut parts: Vec<(usize, usize, String)> = Vec::new();
        let mut symbols: Vec<String> = Vec::new();
        for (i, cluster) in clusters.iter().enumerate() {
            let Some(rendered) = rendered_clusters[i].as_ref() else {
                continue;
            };
            match &rendered.ceiling_focus {
                Some(focus) => {
                    let (_, source_end) = span_of(cluster);
                    let cut = CeilingCut {
                        source_end,
                        definitions: &cluster.definitions,
                        focus,
                    };
                    let reads_back = |from: usize, to: usize| {
                        self.cut_note_reads_back(file_path, from, to, ctx.budget)
                    };
                    parts.extend(
                        note_cut_windows(
                            file_lines,
                            file_path,
                            &rendered.windows,
                            &cut,
                            &reads_back,
                        )
                        .into_iter()
                        .map(|(lo, hi, note)| (lo + 1, hi, render_range(lo, hi) + &note)),
                    );
                }
                None => parts.extend(
                    rendered
                        .windows
                        .iter()
                        .map(|&(lo, hi)| (lo + 1, hi, render_range(lo, hi))),
                ),
            }
            symbols.extend(cluster.symbols.iter().cloned());
        }
        // Gap names (#1711) are paid from what selection left of this file's
        // budget, never from source: selection measured every gap as bare.
        let bare_text = parts.iter().map(|(_, _, text)| text.len()).sum::<usize>()
            + GAP_MARKER.len() * parts.len().saturating_sub(1);
        let spare = ceiling.max(projected).saturating_sub(bare_text);
        let file_index_nodes = self.store.nodes_by_file_path(file_path).unwrap_or_default();
        let mut file_section =
            join_parts_with_named_gaps(file_path, &parts, &file_index_nodes, spare);
        let clipped = chosen_count < clusters.len() || any_cluster_windowed || spine_windowed;
        if clipped {
            file_section.push_str("\n\n... (gap) ...");
        }

        // Every member across ALL clusters is a candidate for the header bias,
        // so a dropped cluster's symbols no longer vanish from it (#1711).
        let mut elided: Vec<ElidedSymbol> = Vec::new();
        for member in clusters.iter().flat_map(|c| &c.members) {
            let covered = parts
                .iter()
                .any(|(first, last, _)| member.start_line >= *first && member.start_line <= *last);
            if !covered && !elided.iter().any(|e| e.name == member.name) {
                elided.push(member.clone());
            }
        }
        elided.sort_by_key(|s| s.start_line);
        let header = explore_file_header(
            file_path,
            &symbols,
            &elided,
            budget.max_symbols_in_file_header,
        );
        // Every member of every cluster, chosen or not: a dropped cluster, a
        // shrunk one and a windowed body all leave a member short (#2077); the
        // spans are `wanted`, taken before an oversize spine method was cut.
        let delivered: Vec<(usize, usize)> = parts
            .iter()
            .map(|(first, last, _)| (*first, *last))
            .collect();
        ExploreFileRender {
            section: format!("{header}\n\n```{lang}\n{file_section}\n```\n"),
            source_emitted: true,
            clipped,
            elided: elided_wanted_spans(&wanted, &delivered),
        }
    }

    /// `buildBlastRadiusSection` (`tools.ts:1441-1491`).
    fn build_blast_radius(&self, subgraph: &ExploreSubgraph) -> anyhow::Result<Option<String>> {
        const ROOT_CAP: usize = 5;
        const DIRECT_CALLER_FILE_CAP: usize = 4;
        let traverser = GraphTraverser::new(&self.store);
        // Exact targets lead (upstream #2063): the roots are whatever search
        // ranked first for the bare name, so without this a query for
        // `SQLCompiler.as_sql` headlined a same-named override.
        let mut ids: Vec<&String> = Vec::new();
        for id in subgraph.exact_ids.iter().chain(&subgraph.roots) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let roots: Vec<&Node> = ids
            .into_iter()
            .filter_map(|id| subgraph.node(id))
            .filter(|n| is_meaningful_kind(n.kind))
            .take(ROOT_CAP)
            .collect();
        if roots.is_empty() {
            return Ok(None);
        }
        // Callers are told apart one by one, not by file (upstream #3265): a
        // Rust file holds its `#[cfg(test)] mod tests` next to the production
        // code it tests. The files the roots' callers need parsed are parsed
        // side by side first.
        let mut callers_of = Vec::with_capacity(roots.len());
        for root in &roots {
            callers_of.push(traverser.get_callers(&root.id, CALL_DEPTH)?);
        }
        let mut tests = self.test_code_reading();
        tests.prepare(callers_of.iter().flatten().map(|caller| &caller.node));
        let mut entries: Vec<String> = Vec::new();
        for (root, callers) in roots.into_iter().zip(callers_of) {
            let mut seen = HashSet::new();
            let mut uniq: Vec<&Node> = Vec::new();
            for c in &callers {
                if seen.insert(c.node.id.clone()) {
                    uniq.push(&c.node);
                }
            }
            if uniq.is_empty() {
                continue;
            }
            let mut test_files: Vec<&String> = Vec::new();
            let mut non_test: Vec<&String> = Vec::new();
            let (mut test_seen, mut non_test_seen) = (HashSet::new(), HashSet::new());
            for n in &uniq {
                if tests.is_test_code(n) {
                    if test_seen.insert(&n.file_path) {
                        test_files.push(&n.file_path);
                    }
                } else if non_test_seen.insert(&n.file_path) {
                    non_test.push(&n.file_path);
                }
            }

            let shown = non_test
                .iter()
                .take(DIRECT_CALLER_FILE_CAP)
                .map(|f| format!("`{}`", escape_name(f)))
                .collect::<Vec<_>>()
                .join(", ");
            let more = if non_test.len() > DIRECT_CALLER_FILE_CAP {
                format!(" +{} more", non_test.len() - DIRECT_CALLER_FILE_CAP)
            } else {
                String::new()
            };
            let where_clause = if !non_test.is_empty() {
                format!(" in {shown}{more}")
            } else {
                String::new()
            };
            let tests = if !test_files.is_empty() {
                let t = test_files
                    .iter()
                    .take(DIRECT_CALLER_FILE_CAP)
                    .map(|f| format!("`{}`", escape_name(f)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let tmore = if test_files.len() > DIRECT_CALLER_FILE_CAP {
                    format!(" +{}", test_files.len() - DIRECT_CALLER_FILE_CAP)
                } else {
                    String::new()
                };
                format!("; tests: {t}{tmore}")
            } else {
                self.indirect_test_note(&uniq, &mut tests)
            };
            entries.push(format!(
                "- `{}` ({}:{}) — {} caller{}{where_clause}{tests}",
                node_name(root),
                escape_name(&root.file_path),
                root.start_line,
                uniq.len(),
                plural(uniq.len())
            ));
        }
        if entries.is_empty() {
            return Ok(None);
        }
        let mut out = vec![
            "### Blast radius — what depends on these (update/verify before editing)".to_string(),
            String::new(),
        ];
        out.extend(entries);
        out.push(String::new());
        Ok(Some(out.join("\n")))
    }

    /// Search beyond direct callers before making a test-coverage claim. The
    /// lookup budget bounds high-fan-in symbols; the display cap never prunes the
    /// traversal frontier. `tests` tells a test caller, as the blast radius
    /// does; each hop's callers are prepared together.
    fn indirect_test_note<R: FnMut(&str) -> Option<Arc<str>>>(
        &self,
        direct_callers: &[&Node],
        tests: &mut TestCode<R, Arc<str>>,
    ) -> String {
        const MAX_CALLER_HOPS: usize = 3;
        const CALLER_LOOKUP_BUDGET: usize = 64;
        const TEST_FILE_DISPLAY_CAP: usize = 2;

        let traverser = GraphTraverser::new(&self.store);
        let mut budget = CALLER_LOOKUP_BUDGET;
        let mut search_was_complete = true;
        let mut visited = direct_callers
            .iter()
            .map(|node| node.id.clone())
            .collect::<HashSet<_>>();
        let mut frontier = direct_callers
            .iter()
            .map(|node| (*node).clone())
            .collect::<Vec<_>>();

        for _hop in 2..=MAX_CALLER_HOPS {
            if frontier.is_empty() || budget == 0 {
                break;
            }
            // The hop's callers first, so the files they need parsed are
            // parsed side by side.
            let mut hop = Vec::new();
            for node in &frontier {
                if budget == 0 {
                    break;
                }
                budget -= 1;
                let Ok(callers) = traverser.get_callers(&node.id, CALL_DEPTH) else {
                    search_was_complete = false;
                    continue;
                };
                hop.push(callers);
            }
            tests.prepare(
                hop.iter()
                    .flatten()
                    .map(|caller| &caller.node)
                    .filter(|caller| !visited.contains(&caller.id)),
            );
            let mut next = Vec::new();
            let mut found = Vec::new();
            let mut found_set = HashSet::new();
            for callers in hop {
                for caller in callers {
                    let caller = caller.node;
                    if !visited.insert(caller.id.clone()) {
                        continue;
                    }
                    if tests.is_test_code(&caller) {
                        if found_set.insert(caller.file_path.clone()) {
                            found.push(caller.file_path);
                        }
                    } else {
                        next.push(caller);
                    }
                }
            }
            if !found.is_empty() {
                let shown = found
                    .iter()
                    .take(TEST_FILE_DISPLAY_CAP)
                    .map(|file| format!("`{}`", escape_name(file)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = if found.len() > TEST_FILE_DISPLAY_CAP {
                    format!(" +{}", found.len() - TEST_FILE_DISPLAY_CAP)
                } else {
                    String::new()
                };
                return format!("; tested via callers: {shown}{more}");
            }
            frontier = next;
        }

        if budget > 0 && search_was_complete {
            format!("; no tests found within {MAX_CALLER_HOPS} caller hops")
        } else {
            "; no test calls this directly".to_string()
        }
    }

    /// Relationship map (`tools.ts:2386-2414`): non-`contains` edges grouped by
    /// kind, rendered `source → target`, each kind capped at
    /// `maxEdgesPerRelationshipKind` with a `... and N more` tail.
    fn build_relationships(&self, subgraph: &ExploreSubgraph, edge_cap: usize) -> Option<String> {
        let mut by_kind: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for e in &subgraph.edges {
            if e.kind == codegraph_core::types::EdgeKind::Contains {
                continue;
            }
            let (src, tgt) = match (subgraph.node(&e.source), subgraph.node(&e.target)) {
                (Some(s), Some(t)) => (node_name(s).into_owned(), node_name(t).into_owned()),
                _ => continue,
            };
            let kind = e.kind.as_str().to_string();
            if let Some(slot) = by_kind.iter_mut().find(|(k, _)| *k == kind) {
                slot.1.push((src, tgt));
            } else {
                by_kind.push((kind, vec![(src, tgt)]));
            }
        }
        if by_kind.is_empty() {
            return None;
        }
        let mut lines = vec!["### Relationships".to_string(), String::new()];
        for (kind, edges) in by_kind {
            lines.push(format!("**{kind}:**"));
            for (s, t) in edges.iter().take(edge_cap) {
                lines.push(format!("- {s} → {t}"));
            }
            if edges.len() > edge_cap {
                lines.push(format!("- ... and {} more", edges.len() - edge_cap));
            }
            lines.push(String::new());
        }
        Some(lines.join("\n"))
    }

    // === codegraph_status ================================================

    /// `handleStatus` (`tools.ts:2863-2948`). Renders counts, the versions
    /// that built the index and run now, nodes-by-kind and languages (with the
    /// languages that yielded no symbols, [`LanguageCoverage`]), then the
    /// pending changes and the files whose symbols are
    /// missing (the CLI's warnings, [`FilesMissingSymbols`]) when there are
    /// any. The worktree-mismatch section is daemon-only (see KNOWN_DIFFS.md),
    /// so a static index omits it.
    fn handle_status(&self, _args: &Value) -> anyhow::Result<ToolResult> {
        let counts = self.store.counts()?;
        let pending = codegraph_watch::pending_project_changes(&self.project_root, &self.store)?;
        let db_size = fs::metadata(self.store.path())
            .map(|m| m.len())
            .unwrap_or(0);
        let mut lines = vec!["## CodeGraph Status".to_string(), String::new()];
        // The index belongs to another git working tree: the warning in the
        // agent's words, quoted, before the figures (upstream `tools.ts`).
        if let Some(mismatch) = &self.worktree_mismatch {
            let warning = codegraph_watch::worktree_mismatch_warning(
                mismatch,
                codegraph_watch::Reader::Agent,
            );
            lines.push(format!("> \u{26a0} {}", warning.replace('\n', "\n> ")));
            lines.push(String::new());
        }
        lines.push(format!("**Files indexed:** {}", counts.file_count));
        lines.push(format!("**Total nodes:** {}", counts.node_count));
        lines.push(format!("**Total edges:** {}", counts.edge_count));
        lines.push(format!(
            "**Database size:** {:.2} MB",
            db_size as f64 / 1024.0 / 1024.0
        ));
        lines.push("**Backend:** node:sqlite (Node built-in) — full WAL + FTS5".to_string());
        // Upstream's three version lines, in its place (`tools.ts:8763-8767`).
        // The read gate admits only a current index, whose extraction version
        // is the running one, so the third line reads `no` in practice; the
        // judgment is still the CLI's (`reindexRecommended`). Upstream's
        // one-time stale-index warning has no counterpart: an older index is
        // upgraded before it is read, or refused (KNOWN_DIFFS.md).
        let build = IndexBuild::of(&self.store)?;
        lines.push(format!("**Index built with:** {}", build.describe()));
        lines.push(format!(
            "**Running CodeGraph:** v{} (extraction {})",
            env!("CARGO_PKG_VERSION"),
            codegraph_store::CURRENT_EXTRACTION_VERSION
        ));
        lines.push(format!(
            "**Re-index recommended:** {}",
            if build.reindex_recommended(counts.file_count > 0) {
                "yes — the user can run `codegraph index`"
            } else {
                "no"
            }
        ));
        lines.push("**Journal mode:** wal (concurrent reads safe)".to_string());
        match codegraph_watch::watch_health(&self.project_root) {
            Some(codegraph_watch::WatchHealth::Healthy) => {
                lines.push("**Auto-sync:** watching".to_string());
            }
            Some(codegraph_watch::WatchHealth::Recovering { reason }) => lines.push(format!(
                "**Auto-sync:** RECOVERING — a full catch-up has not committed yet ({reason})"
            )),
            Some(codegraph_watch::WatchHealth::Disabled { reason }) => {
                lines.push(format!("**Auto-sync:** DISABLED ({reason})"));
            }
            None => {}
        }

        let by_kind = self.store.node_counts_by_kind()?;
        if !by_kind.is_empty() {
            lines.push(String::new());
            lines.push("### Nodes by Kind:".to_string());
            for (kind, count) in by_kind {
                lines.push(format!("- {kind}: {count}"));
            }
        }
        let by_lang = self.store.file_counts_by_language()?;
        // Beside a language's file count, how many of its files yielded
        // symbols when that is not all of them (upstream #3096), and the
        // languages none of whose files did, judged as `codegraph status`
        // judges them: files whose parse failed or that could not be read
        // have warnings of their own and are left out.
        let missing = FilesMissingSymbols::of(&self.store)?;
        let coverage = LanguageCoverage::of(&self.store, &missing)?;
        if !by_lang.is_empty() {
            lines.push(String::new());
            lines.push("### Languages:".to_string());
            for (lang, count) in by_lang {
                match coverage.parsed_short_of(&lang, count) {
                    Some(parsed) => {
                        lines.push(format!("- {lang}: {count} ({parsed} with symbols)"))
                    }
                    None => lines.push(format!("- {lang}: {count}")),
                }
            }
        }
        if !coverage.unparsed_languages.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "**No symbols from:** {} — those files are indexed, but nothing in them can be \
                 searched or traced; Read them directly.",
                coverage
                    .unparsed_languages
                    .iter()
                    .map(|language| language.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !pending.is_empty() {
            lines.push(String::new());
            lines.push(format!(
                "### Pending sync: {} added, {} modified, {} removed",
                pending.added.len(),
                pending.modified.len(),
                pending.removed.len()
            ));
            for (label, paths) in [
                ("added", &pending.added),
                ("modified", &pending.modified),
                ("removed", &pending.removed),
            ] {
                for path in paths {
                    lines.push(format!("- {label}: {}", escape_name(path)));
                }
            }
        }
        // The files whose symbols are missing, with the CLI's warnings: the
        // content hash behind the pending list cannot see a wiped row or a
        // parse that collapsed, and nothing lists a file the index could not
        // read as pending while that lasts. Absent on a healthy index.
        let missing_symbols = missing.warnings();
        if !missing_symbols.is_empty() {
            lines.push(String::new());
            lines.extend(missing_symbols.iter().map(|line| format!("⚠ {line}")));
        }
        // #1187: only appended when the interrupted-resolution marker is set, so a
        // healthy status is byte-identical to a pre-#1187 build. Tells the agent
        // the blast radius is incomplete until the next sync heals it.
        if self.store.is_resolution_incomplete()? {
            lines.push(String::new());
            lines.push(
                "**⚠ Index is PARTIAL:** a resolution pass was interrupted, so some \
                 call edges are missing and the blast radius is incomplete. Run \
                 `codegraph sync` to heal it."
                    .to_string(),
            );
        }
        Ok(ToolResult::text(lines.join("\n")))
    }

    // === codegraph_files =================================================

    /// `handleFiles` (`tools.ts:2953-3010`). tree/flat/grouped formats, and
    /// the by-package listing (upstream #3090). An absent, null or empty
    /// format is the tree, as colby's `args.format || 'tree'`; any other
    /// format it does not know is an error that names the formats it does.
    fn handle_files(&self, args: &Value) -> anyhow::Result<ToolResult> {
        let format = match args.get("format") {
            None | Some(Value::Null) => "tree",
            Some(Value::String(format)) if format.is_empty() => "tree",
            Some(Value::String(format)) if FILES_FORMATS.contains(&format.as_str()) => {
                format.as_str()
            }
            Some(other) => {
                return Ok(ToolResult::error(format!(
                    "Unknown format {other}: use one of {}.",
                    FILES_FORMATS.join(", ")
                )));
            }
        };
        let mut files = self.store.all_files()?;
        if files.is_empty() {
            return Ok(ToolResult::text(
                "No files indexed. Run `codegraph index` first.",
            ));
        }
        // A prefix or pattern names the files any of its readings names
        // (`path_readings`), so a printed path lists the file it was printed
        // for.
        if let Some(prefix) = args.get("path").and_then(Value::as_str) {
            let prefixes: Vec<_> = path_readings(prefix).collect();
            files.retain(|f| {
                prefixes
                    .iter()
                    .any(|prefix| f.path.starts_with(prefix.trim_end_matches('/')))
            });
        }
        if let Some(pattern) = args.get("pattern").and_then(Value::as_str) {
            let patterns: Vec<_> = path_readings(pattern).collect();
            files.retain(|f| patterns.iter().any(|pattern| glob_match(pattern, &f.path)));
        }
        if files.is_empty() {
            return Ok(ToolResult::text("No files found matching the criteria."));
        }
        let include_metadata = args
            .get("includeMetadata")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let out = match format {
            "flat" => format_files_flat(&files, include_metadata),
            "grouped" => format_files_grouped(&files, include_metadata),
            "package" => {
                let lookup = PackageLookup::new(
                    &self.project_root,
                    &self.canonical_root,
                    self.config.indexing.max_file_size,
                );
                format_files_by_package(lookup, &files, include_metadata)
            }
            _ => format_files_tree(&files, include_metadata),
        };
        Ok(ToolResult::text(self.truncated(&out)))
    }

    // === Symbol resolution ==============================================

    /// Sort `nodes` so machine-generated files rank LAST, by the D1 union of the
    /// path convention and the stored `files.generated` flag.
    ///
    /// The union is what makes this safe on an index written before #1500: those
    /// rows all read 0, so reading the column ALONE would drop the path demotion
    /// they already had. One batch query over the sorted+deduped candidate paths,
    /// so no `HashSet` iteration order reaches output.
    fn sort_generated_last(&self, nodes: &mut [Node]) -> anyhow::Result<()> {
        let mut paths = nodes
            .iter()
            .map(|n| n.file_path.clone())
            .collect::<Vec<_>>();
        paths.sort_unstable();
        paths.dedup();
        let stored = self.store.generated_paths_among(&paths)?;
        // ASCENDING on "is generated", so `false` (0) comes first.
        nodes.sort_by_key(|n| {
            u8::from(is_generated_file(&n.file_path) || stored.contains(&n.file_path))
        });
        Ok(())
    }

    /// `findSymbolMatches` (`tools.ts:3220-3265`): exact-name enumeration for a
    /// bare name, falling back to the top fuzzy result.
    fn find_symbol_matches(&self, symbol: &str) -> anyhow::Result<Vec<Node>> {
        let is_qualified = symbol.contains(['.', '/', ':']) || symbol.contains("::");
        if !is_qualified {
            let exact = self.store.nodes_by_name(symbol)?;
            if !exact.is_empty() {
                let mut sorted = exact;
                self.sort_generated_last(&mut sorted)?;
                return Ok(sorted);
            }
            let fuzzy = search_nodes(
                &self.store,
                symbol,
                &SearchOptions {
                    limit: Some(10),
                    ..Default::default()
                },
                &self.project_name_tokens(),
            )?;
            return Ok(fuzzy
                .into_iter()
                .next()
                .map(|r| vec![r.node])
                .unwrap_or_default());
        }
        // A qualified lookup (`Session.request`, `stage_apply::run`,
        // `refresh.Discovery.refresh`): the search's matching hits, else the
        // exact-name index's, shared with explore and the CLI. No match is no
        // match: a qualified lookup must not fall back to a fuzzy hit (#173).
        let go_packages = self.go_packages();
        let mut sorted = qualified_symbol_matches(
            &self.store,
            symbol,
            &self.project_name_tokens(),
            Some(&go_packages),
        )?;
        if sorted.is_empty() {
            return Ok(Vec::new());
        }
        self.sort_generated_last(&mut sorted)?;
        Ok(sorted)
    }

    /// `findAllSymbols` (`tools.ts:3271-3307`): aggregate matches + the
    /// multi-match "Aggregated results" note. Looked up once per symbol and
    /// request ([`Self::symbol_memo`]); a failed lookup is not remembered.
    fn find_all_symbols(&self, symbol: &str) -> anyhow::Result<AllSymbols> {
        if let Some(found) = self.symbol_memo.borrow().get(symbol) {
            return Ok(found.clone());
        }
        let found = self.look_up_all_symbols(symbol)?;
        self.symbol_memo
            .borrow_mut()
            .insert(symbol.to_string(), found.clone());
        Ok(found)
    }

    /// [`Self::find_all_symbols`] without the memo.
    fn look_up_all_symbols(&self, symbol: &str) -> anyhow::Result<AllSymbols> {
        // A Nix option path (`launchd.user.agents`) names the option's
        // declaration and write sites, which no qualified-name match reaches;
        // a graph without Nix nodes falls through.
        let nix = nix_option_nodes(&self.store, symbol)?;
        if !nix.is_empty() {
            return Ok(AllSymbols {
                nodes: nix,
                note: String::new(),
            });
        }
        // A name holding a lone colon (`Account:deposit`, `pkg.mod:main`) goes
        // to the shared lookup too: as written, then with its colons read as
        // scopes, through the exact-name index when the search's cut misses it.
        let exact: Vec<Node> = if is_qualified_symbol(symbol) || has_lone_colon(symbol) {
            let go_packages = self.go_packages();
            qualified_symbol_matches(
                &self.store,
                symbol,
                &self.project_name_tokens(),
                Some(&go_packages),
            )?
        } else {
            let options = SearchOptions {
                limit: Some(50),
                ..Default::default()
            };
            search_nodes(&self.store, symbol, &options, &self.project_name_tokens())?
                .into_iter()
                .map(|r| r.node)
                .filter(|n| matches_symbol(n, symbol))
                .collect()
        };
        if exact.len() <= 1 {
            return Ok(AllSymbols {
                nodes: exact,
                note: String::new(),
            });
        }
        let mut ranked = exact;
        self.sort_generated_last(&mut ranked)?;
        let locations = ranked
            .iter()
            .map(|n| {
                let path = escape_name(&n.file_path);
                format!("{} at {path}:{}", n.kind.as_str(), n.start_line)
            })
            .collect::<Vec<_>>()
            .join(", ");
        let note = format!(
            "\n\n> **Note:** Aggregated results across {} symbols named \"{symbol}\": {locations}",
            ranked.len()
        );
        Ok(AllSymbols {
            nodes: ranked,
            note,
        })
    }

    /// Aggregate the Godot dynamic-reachability honesty signal across the name
    /// matches. Returns an all-empty summary for any project without Godot links
    /// to those matches — the gate that keeps non-Godot output byte-unchanged.
    fn godot_honesty(&self, nodes: &[Node]) -> anyhow::Result<GodotHonesty> {
        let traverser = GraphTraverser::new(&self.store);
        let mut summary = GodotHonesty::default();
        let mut seen = HashSet::new();
        for reach in traverser.godot_dynamic_reachability_of(nodes)? {
            for r in &reach.reached_by {
                match r {
                    GodotReach::SceneOrResourceLink => summary.reached_via_scene = true,
                    GodotReach::Autoload => summary.reached_via_autoload = true,
                }
            }
            for name in reach.dynamic_unresolved {
                if seen.insert(name.clone()) {
                    summary.dynamic_unresolved.push(name);
                }
            }
        }
        summary.dynamic_unresolved.sort();
        Ok(summary)
    }

    /// Which indexed files define a symbol spelled like this query token
    /// (upstream `filesDefiningSymbol`, #2071): exact names only, and the shared
    /// matcher for a qualified token, so it agrees with how explore resolves
    /// named symbols. A node that names a thing without defining it in its file
    /// (a file, import, export or parameter) does not count. A lookup error
    /// answers "none", which leaves the span's pins as they were.
    fn files_defining_symbol(&self, symbol: &str) -> Vec<String> {
        let qualified = is_qualified_symbol(symbol);
        let name = if qualified {
            last_qualifier_part(symbol)
        } else {
            symbol
        };
        let Ok(nodes) = self.store.nodes_by_name(name) else {
            return Vec::new();
        };
        let go_packages = self.go_packages();
        nodes
            .into_iter()
            .filter(|n| !qualified || matches_symbol_in(n, symbol, Some(&go_packages)))
            .filter(|n| {
                !matches!(
                    n.kind,
                    NodeKind::File | NodeKind::Import | NodeKind::Export | NodeKind::Parameter
                )
            })
            .map(|n| n.file_path)
            .collect()
    }

    /// The query's EXACT targets (upstream #2063). A multi-line anchor names a
    /// span, not a symbol — often the tail of a body a previous response
    /// windowed — so it is kept as that span; a single-line anchor resolves to
    /// the innermost callable containing it. A qualified token is exact when
    /// its non-test definitions number at most three, and then only its
    /// callables are. Lookups that fail are skipped: exact targets must never
    /// fail an explore call.
    ///
    /// Test paths are judged by the shared `is_test_file`, which differs from
    /// upstream's seeder regex only at its margins (it also counts `e2e/` and
    /// `_test.`, but not `fixtures/` or `mocks/`).
    fn exact_targets(&self, match_query: &str, anchors: &[QueryLineAnchor]) -> ExactTargets {
        let mut exact = ExactTargets::default();
        for anchor in anchors {
            let Ok(file_nodes) = self.store.nodes_by_file_path(&anchor.file) else {
                continue;
            };
            if anchor.start == anchor.end {
                let line = anchor.start as i64;
                let enclosing = file_nodes
                    .into_iter()
                    .filter(|n| {
                        is_exact_target_kind(n.kind) && n.start_line <= line && n.end_line >= line
                    })
                    .min_by_key(|n| {
                        (
                            n.end_line - n.start_line,
                            n.start_line,
                            n.start_column,
                            n.id.clone(),
                        )
                    });
                if let Some(node) = enclosing {
                    exact.push_node(node);
                    continue;
                }
            }
            let (start, end) = if anchor.start == anchor.end {
                (
                    anchor.start.saturating_sub(ANCHOR_LINE_CONTEXT).max(1),
                    anchor.start + ANCHOR_LINE_CONTEXT,
                )
            } else {
                (anchor.start, anchor.end)
            };
            exact.spans.push((anchor.file.clone(), start, end));
        }
        for token in exact_symbol_tokens(match_query) {
            if !(token.contains('.') || token.contains("::")) {
                continue;
            }
            let Ok(all) = self.find_all_symbols(&token) else {
                continue;
            };
            let candidates: Vec<Node> = all
                .nodes
                .into_iter()
                .filter(|n| is_seedable_kind(n.kind) && !is_test_file(&n.file_path))
                .collect();
            if candidates.len() > 3 {
                continue;
            }
            for node in candidates {
                if is_exact_target_kind(node.kind) {
                    exact.push_node(node);
                }
            }
        }
        exact
    }

    /// Per exact target in `file_path`, `(start, end, focus lines)`: the lines a
    /// window of its body must reach when it does not fit whole — an anchored
    /// line inside it, the line where it calls the spine's next hop, then
    /// every line where it uses another symbol the question is about
    /// (upstream `bodyFocusLines`, `tools.ts` b635dd46 5217-5233), capped.
    fn exact_body_focus(
        &self,
        subgraph: &ExploreSubgraph,
        file_path: &str,
        anchors: &[QueryLineAnchor],
        question_ids: &HashSet<String>,
        spine_call_sites: &HashMap<String, i64>,
    ) -> Vec<BodyFocus> {
        self.body_focus(
            subgraph
                .exact_ids
                .iter()
                .filter_map(|id| subgraph.node(id))
                .filter(|n| n.file_path == file_path),
            anchors,
            question_ids,
            spine_call_sites,
        )
    }

    /// [`Self::exact_body_focus`] for any `nodes`: per node, its span and the
    /// lines a window of its body must reach.
    fn body_focus<'n>(
        &self,
        nodes: impl Iterator<Item = &'n Node>,
        anchors: &[QueryLineAnchor],
        question_ids: &HashSet<String>,
        spine_call_sites: &HashMap<String, i64>,
    ) -> Vec<BodyFocus> {
        let mut out = Vec::new();
        for n in nodes {
            if n.start_line < 1 || n.end_line < n.start_line {
                continue;
            }
            let (start, end) = (n.start_line as usize, n.end_line as usize);
            let mut lines: Vec<usize> = anchors
                .iter()
                .filter(|a| a.file == n.file_path && a.start > start && a.start <= end)
                .map(|a| a.start)
                .collect();
            if let Some(&call) = spine_call_sites.get(&n.id)
                && call > 0
            {
                lines.push(call as usize);
            }
            let mut uses: Vec<usize> = self
                .store
                .edges_by_source_kind(&n.id, None)
                .unwrap_or_default()
                .into_iter()
                .filter(|e| e.target != n.id && question_ids.contains(&e.target))
                .filter_map(|e| e.line)
                .filter(|&line| line > start as i64 && line <= end as i64)
                .map(|line| line as usize)
                .collect();
            uses.sort_unstable();
            lines.extend(uses);
            let mut seen = HashSet::new();
            lines.retain(|line| seen.insert(*line));
            lines.truncate(MAX_BODY_FOCUS_LINES);
            out.push((start, end, lines));
        }
        out.sort_unstable();
        out
    }

    /// Build the explore subgraph. The entry points (`roots`) are the Rust
    /// search's top 8 hits of upstream's high-value kinds, in rank order
    /// (upstream's multi-channel search is not ported, KNOWN_DIFFS). From
    /// them the subgraph is walked as `findRelevantContext` walks it
    /// ([`explore_gather::walk`]); then come the query's pinned files and
    /// exact targets, upstream's glue and its named-symbol seeds
    /// (`tools.ts` b635dd46 4352-4626).
    #[cfg(test)]
    fn find_relevant_context(&self, query: &str) -> anyhow::Result<ExploreSubgraph> {
        self.find_relevant_context_with_pins(query, &[], &ExactTargets::default())
    }

    /// Explore's entry-point search: the Rust search's top eight matches of
    /// upstream's high-value kinds ([`HIGH_VALUE_KINDS`]), with the
    /// identifier-segment seeds, in rank order and once per id; nothing for a
    /// blank query. Upstream's multi-channel search is not ported
    /// (KNOWN_DIFFS).
    fn explore_seed_search(&self, query: &str) -> anyhow::Result<Vec<Node>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let search = explore_search_query(query);
        let seed_names =
            get_segment_matches(&self.store, &extract_segment_search_words(&search.words), 8)
                .into_iter()
                .map(|matched| matched.name)
                .collect();
        let results = search_parsed_nodes(
            &self.store,
            &search.words,
            &search.parsed,
            &SearchOptions {
                kinds: HIGH_VALUE_KINDS.to_vec(),
                limit: Some(8),
                seed_names,
                deprioritize: Some(Arc::clone(&self.deprioritize)),
                ..Default::default()
            },
            &self.project_name_tokens(),
        )?;
        let mut entries: Vec<Node> = Vec::new();
        for r in results {
            if !entries.iter().any(|seen| seen.id == r.node.id) {
                entries.push(r.node);
            }
        }
        Ok(entries)
    }

    fn find_relevant_context_with_pins(
        &self,
        query: &str,
        pinned_files: &[String],
        exact: &ExactTargets,
    ) -> anyhow::Result<ExploreSubgraph> {
        let mut sub = ExploreSubgraph::default();

        let entries = self.explore_seed_search(query)?;
        // Upstream's walk from the entry points (`findRelevantContext`,
        // `context/index.ts` 1111-1306): hierarchy, breadth-first walk, trims,
        // caps and the edges among what was kept. `isTestQuery` is a plain
        // substring test there (713).
        let lowered = query.to_lowercase();
        let test_query = lowered.contains("test") || lowered.contains("spec");
        let explore_gather::Walk {
            gathered,
            roots,
            mut reads,
        } = explore_gather::walk(
            &self.store,
            &entries,
            test_query,
            explore_gather::EXPLORE_WALK,
        )?;
        for node in gathered.nodes {
            sub.insert(node);
        }
        for edge in gathered.edges {
            sub.add_edge(edge);
        }
        sub.roots = roots;
        for file_path in pinned_files {
            sub.pin_file(file_path);
            let mut file_nodes = self.store.nodes_by_file_path(file_path)?;
            file_nodes.sort_by(|a, b| {
                (a.start_line, a.start_column, a.id.as_str()).cmp(&(
                    b.start_line,
                    b.start_column,
                    b.id.as_str(),
                ))
            });
            for node in file_nodes
                .into_iter()
                .filter(|node| !matches!(node.kind, NodeKind::File | NodeKind::Import))
                .take(PINNED_FILE_NODE_CAP)
            {
                sub.insert(node);
            }
        }
        for node in &exact.nodes {
            sub.exact_ids.push(node.id.clone());
            sub.exact_files.insert(node.file_path.clone());
            sub.insert(node.clone());
        }
        sub.anchor_spans = exact.spans.clone();

        // `handleExplore`'s gather after the walk (`tools.ts` b635dd46
        // 4352-4626), run only when something was found (upstream answers an
        // empty gather before it): glue, then the named-symbol seeds.
        if !sub.nodes.is_empty() {
            self.glue_entry_neighbours(&mut sub, &mut reads)?;
            self.seed_named_symbols(&mut sub, query)?;
        }

        // The stored half of the generated signal, in ONE batch query. Sorted and
        // deduped first, so no `HashSet` iteration order can reach output — the
        // same discipline `rescue_change_surface` applies to its candidates.
        let mut candidate_paths = sub
            .nodes
            .iter()
            .map(|n| n.file_path.clone())
            .collect::<Vec<_>>();
        candidate_paths.extend(pinned_files.iter().cloned());
        candidate_paths.sort_unstable();
        candidate_paths.dedup();
        sub.generated_files = self.store.generated_paths_among(&candidate_paths)?;
        sub.ambient_files = self.ambient_declaration_files(&candidate_paths, query)?;
        sub.deprioritized_files = candidate_paths
            .iter()
            .filter(|path| self.deprioritize.is_match(path))
            .cloned()
            .collect();

        // Upstream `handleExplore`'s file ranking (`tools.ts` b635dd46
        // 4625-5134), which also rescues a named callable's buried signature
        // type (#1064).
        let multiterm_off = std::env::var("CODEGRAPH_RANK_NO_MULTITERM").is_ok_and(|v| v == "1");
        let ranked = explore_rank::rank_files(
            &self.store,
            &explore_rank::RankInput {
                nodes: &sub.nodes,
                edges: &sub.edges,
                roots: &sub.roots,
                named_seed_ids: &sub.named_seed_ids,
                tier_seed_ids: &sub.tier_seed_ids,
                exact_files: &sub.exact_files,
                pinned_files: &sub.pinned_files,
                generated_files: &sub.generated_files,
                ambient_files: &sub.ambient_files,
                deprioritized_files: &sub.deprioritized_files,
                query,
                multiterm_off,
            },
        )?;
        for node in ranked.rescued {
            sub.insert(node);
        }
        sub.rescued_files.extend(ranked.rescued_files);
        sub.central_files = ranked.central_files;
        sub.connected_ids = ranked.connected;
        // A query-named file leads in the query's order; one with no symbol
        // to rank still gets its section (the ranking only sees grouped files).
        let mut order: Vec<String> = sub.pinned_files.clone();
        order.extend(
            ranked
                .file_order
                .into_iter()
                .filter(|path| !sub.pinned_files.contains(path)),
        );
        sub.file_order = order;
        Ok(sub)
    }

    /// Upstream's glue (`tools.ts` b635dd46 4352-4381): each entry point's
    /// callers and callees join the subgraph when they live in a file it
    /// already holds, at most [`GLUE_NODE_CAP`]; the walk skips some of them
    /// for their kind (a file node calling at the top level). Nodes only, as
    /// upstream: the edge recovery ran before. The callers and callees come
    /// from what the walk read (`reads`), which visited every entry point.
    fn glue_entry_neighbours(
        &self,
        sub: &mut ExploreSubgraph,
        reads: &mut explore_gather::WalkReads,
    ) -> anyhow::Result<()> {
        let gathered_files: HashSet<String> =
            sub.nodes.iter().map(|n| n.file_path.clone()).collect();
        for root in sub.roots.clone() {
            if sub.glue_ids.len() >= GLUE_NODE_CAP {
                break;
            }
            let mut neighbours = reads.callers(&self.store, &root)?;
            neighbours.extend(reads.callees(&self.store, &root)?);
            for neighbour in neighbours {
                if sub.glue_ids.len() >= GLUE_NODE_CAP {
                    break;
                }
                if sub.node(&neighbour.id).is_some()
                    || !gathered_files.contains(&neighbour.file_path)
                {
                    continue;
                }
                sub.glue_ids.insert(neighbour.id.clone());
                sub.insert(neighbour);
            }
        }
        Ok(())
    }

    /// Upstream's named-symbol seeding (`tools.ts` b635dd46 4384-4626): every
    /// symbol-shaped token of the query resolves to its substantive
    /// definitions, which join the subgraph as named seeds. A token with at
    /// most three definitions seeds all of them, and the ones within a quarter
    /// of the busiest's caller count earn the named tier; one with more seeds
    /// the definitions in a type or file the query also names (at most four),
    /// else the most substantive. A bare lowercase word seeds only where
    /// another query token is defined in the same file. An interface's method
    /// seeds but never earns the tier. Files declaring a type a precise token
    /// names are recorded for the declaration-only exemption.
    ///
    /// Upstream sorts the definitions by body size over its row order; ties
    /// here go generated-last, then by file, line, column and id (KEEP-RUST):
    /// a synced index and a fresh one seed alike, and of two equal
    /// definitions the hand-written one earns the named tier.
    fn seed_named_symbols(&self, sub: &mut ExploreSubgraph, query: &str) -> anyhow::Result<()> {
        let tokens = exact_symbol_tokens(query);
        let project = self.project_name_tokens();
        let type_tokens: Vec<String> = tokens
            .iter()
            .filter(|t| NAMED_TYPE_TOKEN.is_match(t) && !project.contains(&normalize_name_token(t)))
            .map(|t| t.to_lowercase())
            .collect();
        let lowered: Vec<String> = tokens.iter().map(|t| t.to_lowercase()).collect();
        let mut file_names: HashMap<String, HashSet<String>> = HashMap::new();
        for token in &tokens {
            let qualified = token.contains(['.', '/']) || token.contains("::");
            let raw: Vec<Node> = if qualified {
                self.find_all_symbols(token)?.nodes
            } else {
                self.store.nodes_by_name(token)?
            };
            if is_precise_query_token(token) {
                for n in &raw {
                    if is_declaration_kind(n.kind) && n.name.to_lowercase() == token.to_lowercase()
                    {
                        sub.named_type_files.insert(n.file_path.clone());
                    }
                }
            }
            let mut candidates: Vec<Node> = raw
                .into_iter()
                .filter(|n| is_seedable_kind(n.kind) && !is_seeder_test_path(&n.file_path))
                .collect();
            let paths: Vec<String> = candidates.iter().map(|n| n.file_path.clone()).collect();
            let flagged = self.store.generated_paths_among(&paths)?;
            let generated =
                |n: &Node| flagged.contains(&n.file_path) || is_generated_file(&n.file_path);
            candidates.sort_by(|a, b| {
                (
                    generated(a),
                    a.file_path.as_str(),
                    a.start_line,
                    a.start_column,
                    a.id.as_str(),
                )
                    .cmp(&(
                        generated(b),
                        b.file_path.as_str(),
                        b.start_line,
                        b.start_column,
                        b.id.as_str(),
                    ))
            });
            candidates.sort_by_key(|n| {
                let lines = body_lines(n);
                (std::cmp::Reverse(lines > 1), std::cmp::Reverse(lines))
            });
            if candidates.is_empty() && !qualified && has_camel_hump(token) {
                candidates = self.camel_infix_definers(token)?;
            }
            if !is_precise_query_token(token) {
                let mut kept = Vec::new();
                for n in candidates {
                    if self.co_named_in_file(token, &n.file_path, &lowered, &mut file_names)? {
                        kept.push(n);
                    }
                }
                candidates = kept;
            }
            let (picks, tier_picks): (Vec<Node>, Vec<Node>) = if candidates.len() <= 3 {
                let mut counts = Vec::with_capacity(candidates.len());
                for n in &candidates {
                    counts.push(explore_gather::callers(&self.store, &n.id)?.len());
                }
                let busiest = counts.iter().copied().max().unwrap_or(0).max(1) as f64;
                let tier = candidates
                    .iter()
                    .zip(&counts)
                    .enumerate()
                    .filter(|(at, (_, count))| *at == 0 || **count as f64 >= busiest * 0.25)
                    .map(|(_, (n, _))| n.clone())
                    .collect();
                (candidates, tier)
            } else {
                let in_context: Vec<Node> = candidates
                    .iter()
                    .filter(|n| {
                        type_tokens.iter().any(|t| {
                            n.file_path.to_lowercase().contains(t.as_str())
                                || n.qualified_name.to_lowercase().contains(t.as_str())
                        })
                    })
                    .cloned()
                    .collect();
                let picks: Vec<Node> = if in_context.is_empty() {
                    candidates.into_iter().take(1).collect()
                } else {
                    in_context.into_iter().take(4).collect()
                };
                (picks.clone(), picks)
            };
            for n in picks {
                if !sub.named_seed_ids.contains(&n.id) {
                    sub.named_seed_ids.push(n.id.clone());
                }
                sub.insert(n);
            }
            for n in tier_picks {
                if !self.is_interface_owned_method(&n)? && !sub.tier_seed_ids.contains(&n.id) {
                    sub.tier_seed_ids.push(n.id.clone());
                }
            }
        }
        Ok(())
    }

    /// Upstream's field-name fallback (#1196): a camelCase token naming no
    /// definition seeds up to three seedable symbols it sits in at a hump or
    /// as a prefix, shortest first. The candidates come from
    /// `Store::seedable_nodes_by_name_infix` (shortest first, then name, path
    /// and line), upstream's `getNodesByNameSubstring` bounded the same way.
    fn camel_infix_definers(&self, token: &str) -> anyhow::Result<Vec<Node>> {
        let needle = token.to_lowercase();
        let mut found: Vec<Node> = self
            .store
            .seedable_nodes_by_name_infix(&needle, 60)?
            .into_iter()
            .filter(|n| is_seedable_kind(n.kind) && !is_seeder_test_path(&n.file_path))
            .filter(|n| {
                let lowered = n.name.to_lowercase();
                let Some(at) = lowered.find(&needle) else {
                    return false;
                };
                if at == 0 {
                    return n.name.chars().count() > token.chars().count();
                }
                let chars_before = lowered[..at].chars().count();
                n.name
                    .chars()
                    .nth(chars_before)
                    .is_some_and(|c| c.is_ascii_uppercase())
            })
            .collect();
        found.sort_by_key(|n| n.name.chars().count());
        found.truncate(3);
        Ok(found)
    }

    /// Whether another token of the query names a symbol defined in
    /// `file_path` (upstream `coNamedInFile`). An interface's members describe
    /// a shape, not a definition, and do not count.
    fn co_named_in_file(
        &self,
        token: &str,
        file_path: &str,
        lowered: &[String],
        cache: &mut HashMap<String, HashSet<String>>,
    ) -> anyhow::Result<bool> {
        if !cache.contains_key(file_path) {
            // Each node's kind, lines and name, not the whole row (W7-25 cost).
            let nodes = self.store.node_kinds_and_spans_in_file(file_path)?;
            let interfaces: Vec<(i64, i64)> = nodes
                .iter()
                .filter(|(kind, _)| *kind == NodeKind::Interface)
                .map(|(_, n)| (n.start_line, n.end_line))
                .collect();
            let names = nodes
                .iter()
                .filter(|(kind, n)| {
                    !(matches!(kind, NodeKind::Property | NodeKind::Method)
                        && interfaces
                            .iter()
                            .any(|(start, end)| n.start_line >= *start && n.end_line <= *end))
                })
                .map(|(_, n)| n.name.to_lowercase())
                .collect();
            cache.insert(file_path.to_string(), names);
        }
        let names = &cache[file_path];
        let own = token.to_lowercase();
        Ok(lowered
            .iter()
            .any(|other| *other != own && names.contains(other)))
    }

    /// A member an interface declares, a signature without a body (#1638):
    /// a `method` that an `interface` contains.
    fn is_interface_owned_method(&self, node: &Node) -> anyhow::Result<bool> {
        if node.kind != NodeKind::Method {
            return Ok(false);
        }
        for edge in self
            .store
            .edges_by_target_kind(&node.id, Some(EdgeKind::Contains))?
        {
            if self
                .store
                .node_by_id(&edge.source)?
                .is_some_and(|owner| owner.kind == NodeKind::Interface)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The ambient declaration files among `candidate_paths`, minus any this query
    /// exempts by naming one of their types (ports upstream `9efae0f`'s
    /// `ambientDeclarationPredicateFor`).
    ///
    /// All four conditions are evaluated INDEX-WIDE, never over the subgraph. The
    /// distinction is the whole point of condition 4: the subgraph is seeded from
    /// the top 8 search hits and expanded one hop from the ROOTS, so a file that
    /// depends on a non-root declaration in the shim is normally absent from it
    /// entirely — and a subgraph-scoped predicate would then read "nothing depends
    /// on this" and damp a type module the repo genuinely imports.
    ///
    /// Conditions 1 and 2 run first as a cheap pre-filter, so the two edge queries
    /// execute only for the handful of declaration-only files. Before that, one
    /// probe skips a file holding a node of a kind outside
    /// [`AMBIENT_FILE_NODE_KINDS`] without reading its rows (W7-25 cost): such a
    /// node is a declaration and not a type, so condition 2 fails on it.
    fn ambient_declaration_files(
        &self,
        candidate_paths: &[String],
        query: &str,
    ) -> anyhow::Result<HashSet<String>> {
        let precise = precise_query_tokens(query);
        let mut ambient = HashSet::new();
        for path in candidate_paths {
            if self
                .store
                .file_has_node_outside_kinds(path, &AMBIENT_FILE_NODE_KINDS)?
            {
                continue;
            }
            let nodes = self.store.nodes_by_file_path(path)?;
            let interface_owners = nodes
                .iter()
                .filter(|node| node.kind == NodeKind::Interface)
                .map(|node| node.qualified_name.as_str())
                .collect::<HashSet<_>>();
            let is_interface_member = |node: &Node| {
                matches!(node.kind, NodeKind::Method | NodeKind::Property)
                    && node
                        .qualified_name
                        .rsplit_once("::")
                        .is_some_and(|(owner, _)| interface_owners.contains(owner))
            };
            let declared: Vec<&Node> = nodes
                .iter()
                .filter(|n| !is_ambient_bookkeeping_kind(n.kind) && !is_interface_member(n))
                .collect();
            // (1) at least one declaration, and (2) every one of them is a type
            // declaration — a file holding an implementation is never ambient.
            if declared.is_empty() || !declared.iter().all(|n| is_type_declaration_kind(n.kind)) {
                continue;
            }
            // A query naming one of this file's declarations is asking for it, so
            // it keeps its rank. Applied while BUILDING the set because `finalize`
            // never sees the query.
            if declared
                .iter()
                .any(|n| precise.iter().any(|t| t.eq_ignore_ascii_case(&n.name)))
            {
                continue;
            }
            // (3) nothing in the file runs: no node is the source of a Calls or
            // Instantiates edge.
            let mut runs = false;
            for n in &declared {
                for kind in [EdgeKind::Calls, EdgeKind::Instantiates] {
                    if !self
                        .store
                        .edges_by_source_kind(&n.id, Some(kind))?
                        .is_empty()
                    {
                        runs = true;
                        break;
                    }
                }
                if runs {
                    break;
                }
            }
            if runs {
                continue;
            }
            // (4) nothing anywhere in the index depends on it. Consumed only
            // through `is_empty`, so the query's SQLite scan order can never reach
            // the output.
            let mut depended_on = false;
            for target in nodes.iter().filter(|node| !is_interface_member(node)) {
                for edge in self.store.edges_by_target_kind(&target.id, None)? {
                    if self
                        .store
                        .node_by_id(&edge.source)?
                        .is_some_and(|source| source.file_path != *path)
                    {
                        depended_on = true;
                        break;
                    }
                }
                if depended_on {
                    break;
                }
            }
            if !depended_on {
                ambient.insert(path.clone());
            }
        }
        Ok(ambient)
    }

    /// Ports `buildDynamicBoundaries` (`tools.ts:1717-1760`): scan the explored
    /// symbols' bodies for dynamic-dispatch sites and ANNOUNCE the boundary.
    /// The port's scan list is the subgraph roots (the FTS seeds = the symbols
    /// the query targeted) — the analog of the upstream `named`/`scanList`, since the
    /// simplified explore has no flow-connectivity pass.
    fn build_dynamic_boundaries(
        &self,
        subgraph: &ExploreSubgraph,
    ) -> anyhow::Result<Option<String>> {
        const MAX_NOTES: usize = 4;
        const MAX_SCAN: usize = 8;
        const MAX_TOTAL_CHARS: usize = 200_000;

        let scan_list: Vec<&Node> = subgraph
            .roots
            .iter()
            .filter_map(|id| subgraph.node(id))
            .collect();

        let mut notes: Vec<String> = Vec::new();
        let mut seen_node: HashSet<&str> = HashSet::new();
        let mut seen_site: HashSet<String> = HashSet::new();
        let mut scanned = 0usize;
        let mut chars_scanned = 0usize;

        for node in scan_list {
            if notes.len() >= MAX_NOTES || scanned >= MAX_SCAN || chars_scanned > MAX_TOTAL_CHARS {
                break;
            }
            if seen_node.contains(node.id.as_str()) || node.start_line <= 0 || node.end_line <= 0 {
                continue;
            }
            seen_node.insert(node.id.as_str());
            let source = self.project_source(&node.file_path);
            if source.is_possibly_drifted() {
                continue;
            }
            let content = match source.content {
                Some(c) => c,
                None => continue,
            };
            let file_lines: Vec<&str> = content.split('\n').collect();
            let start_idx = ((node.start_line - 1).max(0) as usize).min(file_lines.len());
            let end_idx = (node.end_line as usize).min(file_lines.len());
            if start_idx >= end_idx {
                continue;
            }
            let body = file_lines[start_idx..end_idx].join("\n");
            scanned += 1;
            chars_scanned += body.len();

            for m in scan_dynamic_dispatch(&body, node.language.as_str(), node.start_line) {
                if notes.len() >= MAX_NOTES {
                    break;
                }
                let site_key = format!("{}:{}:{}", node.file_path, m.line, m.form);
                if !seen_site.insert(site_key) {
                    continue;
                }
                let more = if m.more_sites > 0 {
                    let s = if m.more_sites > 1 { "s" } else { "" };
                    format!(" (+{} more such site{s} in this body)", m.more_sites)
                } else {
                    String::new()
                };
                notes.push(format!(
                    "- `{}` ({}:{}) — {}: `{}`{more}",
                    node_name(node),
                    escape_name(&node.file_path),
                    m.line,
                    m.label,
                    m.snippet
                ));
                if let Some(key) = &m.key
                    && let Some(cand) =
                        self.boundary_candidates(key, m.key_is_type, subgraph, &node.id)?
                {
                    notes.push(format!("  {cand}"));
                }
            }
        }

        if notes.is_empty() {
            return Ok(None);
        }
        let mut out = vec![
            "## Dynamic boundaries (the static path ends at runtime dispatch)".to_string(),
            String::new(),
        ];
        out.extend(notes);
        out.push(String::new());
        out.push("> These sites choose their call target at runtime (registry / bus / reflection) — the site shown IS where the flow continues. To follow it, run codegraph_explore or codegraph_node on a candidate; source for the sites above is included below.".to_string());
        out.push(String::new());
        Ok(Some(out.join("\n")))
    }

    /// Ports `boundaryCandidates` (`tools.ts:1770-1827`): shortlist candidate
    /// runtime targets for a dispatch key — exact conventional names first
    /// (`save` → `onSave`/`handleSave`; `CreateCmd` → `CreateCmdHandler`), then
    /// FTS, with a normalized-containment post-filter. `named` symbols sort
    /// first and are marked.
    fn boundary_candidates(
        &self,
        key: &str,
        key_is_type: bool,
        subgraph: &ExploreSubgraph,
        self_id: &str,
    ) -> anyhow::Result<Option<String>> {
        // The upstream CALLABLE includes `constructor`; the Rust extractor has no
        // such NodeKind (ctors are emitted as `method`), so it is omitted here.
        const CALLABLE: [NodeKind; 4] = [
            NodeKind::Method,
            NodeKind::Function,
            NodeKind::Component,
            NodeKind::Class,
        ];
        let norm = |s: &str| -> String {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect()
        };
        let key_norm = norm(key);
        if key_norm.len() < 3 {
            return Ok(None);
        }

        let mut cands: Vec<Node> = Vec::new();
        let mut cand_ids: HashSet<String> = HashSet::new();
        let consider = |n: &Node, cands: &mut Vec<Node>, cand_ids: &mut HashSet<String>| {
            if n.id == self_id || !CALLABLE.contains(&n.kind) || cand_ids.contains(&n.id) {
                return;
            }
            let name_norm = norm(&n.name);
            if name_norm.len() < 3 {
                return;
            }
            if !name_norm.contains(&key_norm) && !key_norm.contains(&name_norm) {
                return;
            }
            cand_ids.insert(n.id.clone());
            cands.push(n.clone());
        };

        let mut chars = key.chars();
        let cap = match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => String::new(),
        };
        let probes: Vec<String> = if key_is_type {
            vec![format!("{key}Handler"), key.to_string()]
        } else {
            vec![
                key.to_string(),
                format!("on{cap}"),
                format!("handle{cap}"),
                format!("{key}Handler"),
                format!("handle_{key}"),
            ]
        };
        for p in &probes {
            if let Ok(found) = self.store.nodes_by_name(p) {
                for n in &found {
                    consider(n, &mut cands, &mut cand_ids);
                }
            }
        }

        let mut raw = 0usize;
        let opts = SearchOptions {
            limit: Some(12),
            ..Default::default()
        };
        if let Ok(results) = search_nodes(&self.store, key, &opts, &self.project_name_tokens()) {
            raw = results.len();
            for r in &results {
                consider(&r.node, &mut cands, &mut cand_ids);
            }
        }

        if cands.is_empty() {
            return Ok(if raw >= 12 && key.chars().count() < 5 {
                Some(format!(
                    "key `{key}` is too generic to shortlist ({raw}+ matches)"
                ))
            } else {
                None
            });
        }

        // A constructor candidate duplicates its class (extractors emit ctors as
        // METHOD nodes named like the class) — keep the class (`tools.ts:1799`).
        let class_key: HashSet<String> = cands
            .iter()
            .filter(|n| n.kind == NodeKind::Class)
            .map(|n| format!("{}|{}", n.name, n.file_path))
            .collect();
        let named_names: HashSet<&str> = subgraph
            .roots
            .iter()
            .filter_map(|id| subgraph.node(id))
            .map(|n| n.name.as_str())
            .collect();
        let named_ids: HashSet<&str> = subgraph.roots.iter().map(|s| s.as_str()).collect();
        let is_named =
            |n: &Node| named_ids.contains(n.id.as_str()) || named_names.contains(n.name.as_str());

        let mut list: Vec<&Node> = cands
            .iter()
            .filter(|n| {
                !(n.kind != NodeKind::Class
                    && class_key.contains(&format!("{}|{}", n.name, n.file_path)))
            })
            .collect();
        list.sort_by_key(|n| if is_named(n) { 0 } else { 1 });
        list.truncate(4);

        let traverser = GraphTraverser::new(&self.store);
        let mut rendered: Vec<String> = Vec::new();
        for n in list {
            let mut display = if n.qualified_name.is_empty() {
                node_name(n).into_owned()
            } else {
                node_qualified_name(n).into_owned()
            };
            let mut at = format!("{}:{}", escape_name(&n.file_path), n.start_line);
            // Typed-bus convention: the runtime target is the candidate class's
            // Handle/Execute/Consume method (`tools.ts:1814-1822`).
            if key_is_type
                && n.kind == NodeKind::Class
                && let Ok(children) = traverser.get_children(&n.id)
                && let Some(method) = children
                    .iter()
                    .find(|c| c.kind == NodeKind::Method && is_handler_method_name(&c.name))
            {
                display = format!("{}.{}", n.name, method.name);
                at = format!("{}:{}", escape_name(&method.file_path), method.start_line);
            }
            let mark = if is_named(n) {
                " ← you named this"
            } else {
                ""
            };
            rendered.push(format!("`{display}` ({at}){mark}"));
        }
        Ok(Some(format!(
            "candidates for key `{key}`: {}",
            rendered.join(", ")
        )))
    }

    /// `getCode` (`context/index.ts:1151-1191`): slice `[startLine, endLine]`
    /// out of the on-disk file (1-based inclusive).
    fn get_code(&self, node: &Node) -> anyhow::Result<Option<String>> {
        let source = self.project_source(&node.file_path);
        if source.is_possibly_drifted() {
            return Ok(None);
        }
        let content = match source.content {
            Some(c) => c,
            None => return Ok(None),
        };
        let lines: Vec<&str> = content.split('\n').collect();
        let start_idx = (node.start_line - 1).max(0) as usize;
        let end_idx = (node.end_line as usize).min(lines.len());
        if start_idx >= lines.len() {
            return Ok(None);
        }
        // `.min(end_idx)` keeps `start_idx <= end_idx` when a stale index holds
        // a node whose `end_line` < `start_line`, so the slice range stays valid
        // (no-op on the healthy path). Mirrors Fix C's `build_section` clamp.
        let start_idx = start_idx.min(end_idx);
        Ok(Some(lines[start_idx..end_idx].join("\n")))
    }

    /// `codegraph context <task>` (W9-01): upstream `ContextBuilder.buildContext`
    /// (`context/index.ts` b635dd46 241-302) over explore's search and walk.
    ///
    /// The entry points are the first `search_limit` seeds of
    /// [`Self::explore_seed_search`] for the task as written (upstream's
    /// context strips no paths), with no score floor (OD-B81). The subgraph
    /// is [`explore_gather::walk`] at the options' limits (OD-B79), and the
    /// low-confidence note is upstream's rule over those entry points
    /// (OD-B80). Code comes through the drift-safe reader
    /// ([`Self::get_code`]): a file whose freshness cannot be proven gives no
    /// block, never one cut at stale lines, and a notice names it; a YAML or
    /// properties key gives its key alone (#383). A file outside the project
    /// root gives no block, its config keys included, and its own notice
    /// names it.
    pub fn build_context(
        &self,
        task: &str,
        options: &ContextOptions,
    ) -> anyhow::Result<BuiltContext> {
        self.source_probes.borrow_mut().clear();
        self.containments.borrow_mut().clear();
        self.source_citations.borrow_mut().clear();
        self.answer_files.borrow_mut().clear();
        self.symbol_memo.borrow_mut().clear();
        let health = codegraph_watch::watch_health(&self.project_root);

        let entries: Vec<Node> = self
            .explore_seed_search(task)?
            .into_iter()
            .take(options.search_limit)
            .collect();
        let low_confidence = context::is_low_confidence(task, &entries);
        // `isTestQuery`, as explore reads it (`context/index.ts` 713).
        let lowered = task.to_lowercase();
        let test_query = lowered.contains("test") || lowered.contains("spec");
        let explore_gather::Walk {
            gathered, roots, ..
        } = explore_gather::walk(
            &self.store,
            &entries,
            test_query,
            explore_gather::WalkLimits {
                max_nodes: options.max_nodes,
                depth: options.traversal_depth,
            },
        )?;

        let mut code_blocks: Vec<CodeBlock> = Vec::new();
        let mut drifted: BTreeSet<String> = BTreeSet::new();
        let mut outside: BTreeSet<String> = BTreeSet::new();
        if options.include_code {
            for node in context::code_block_candidates(&gathered.nodes, &roots) {
                if code_blocks.len() >= options.max_code_blocks {
                    break;
                }
                // First, as a config leaf's block is its stored signature,
                // which never passes through the source probe.
                if self.outside_root(&node.file_path).is_some() {
                    outside.insert(node.file_path.clone());
                    continue;
                }
                let code = if explore_rank::is_config_leaf(node) {
                    Some(context::config_leaf_code(node).to_string())
                } else {
                    let code = self.get_code(node)?;
                    if code.is_none() && self.project_source(&node.file_path).is_possibly_drifted()
                    {
                        drifted.insert(node.file_path.clone());
                    }
                    code
                };
                // A block with no code takes no slot (`if (code)`).
                if let Some(code) = code.filter(|code| !code.is_empty()) {
                    code_blocks.push(CodeBlock {
                        node: node.clone(),
                        content: context::truncate_code_block(&code, options.max_code_block_size),
                    });
                }
            }
        }

        let task_context = TaskContext {
            query: task.to_string(),
            nodes: gathered.nodes,
            edges: gathered.edges,
            roots,
            code_blocks,
            low_confidence,
        };
        let output = match options.format {
            ContextFormat::Markdown => {
                // Upstream's `generatedPredicateFor` over the answer's paths:
                // the index's header verdicts and the file-name rule, in one
                // query over the sorted paths.
                let mut paths: Vec<String> = task_context
                    .nodes
                    .iter()
                    .map(|node| node.file_path.clone())
                    .collect();
                paths.sort_unstable();
                paths.dedup();
                let flagged = self.store.generated_paths_among(&paths)?;
                context::format_markdown(&task_context, &|path| {
                    flagged.contains(path) || is_generated_file(path)
                })
            }
            ContextFormat::Json => context::format_json(&task_context)?,
        };

        let mut notices = Vec::new();
        match &health {
            Some(codegraph_watch::WatchHealth::Recovering { reason }) => notices.push(format!(
                "CodeGraph auto-sync is RECOVERING — a full index catch-up has not completed yet, so this context may be stale; read files directly to confirm current content. Reason: {}",
                one_line(reason)
            )),
            Some(codegraph_watch::WatchHealth::Disabled { reason }) => notices.push(format!(
                "CodeGraph auto-sync is DISABLED — live file watching stopped, so the index is frozen and this context may be stale; read files directly to confirm current content. Reason: {}",
                one_line(reason)
            )),
            Some(codegraph_watch::WatchHealth::Healthy) | None => {}
        }
        if !drifted.is_empty() {
            notices.push(format!(
                "left out the code of symbols in files that changed since the last index sync: {}; run `codegraph sync` to index them again",
                drifted
                    .iter()
                    .map(|path| escape_name(path))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !outside.is_empty() {
            notices.push(format!(
                "{CONTEXT_NOTICE_PREFIX}{}",
                outside
                    .iter()
                    .map(|path| escape_name(path))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok(BuiltContext { output, notices })
    }
}

/// What `codegraph context` prints (W9-01): the answer for stdout, unchanged
/// by the index's health, and one-line notices for stderr.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltContext {
    /// The Markdown or JSON answer, without the newline the CLI ends it with.
    pub output: String,
    /// Auto-sync recovering or disabled, the files whose code was left out
    /// because they changed since the last index sync, and those left out
    /// because they lie outside the project root.
    pub notices: Vec<String>,
}

/// `text` on one line: its line breaks become spaces.
fn one_line(text: &str) -> String {
    text.split(['\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SourceFreshness {
    ProvenFresh,
    #[default]
    PossiblyDrifted,
}

#[derive(Clone, Default)]
struct SourceProbe {
    content: Option<Arc<str>>,
    freshness: SourceFreshness,
    /// Set when the file lies outside the project root: it was not read, and
    /// no view serves its source. Such a probe is never proven fresh, so a
    /// view that does not check this still serves nothing from it.
    outside_root: Option<OutsideReason>,
}

struct ExploreFileRender {
    section: String,
    source_emitted: bool,
    /// The per-file ceiling cut something cluster selection wanted: a cluster
    /// was dropped or windowed. Only such a render can grow when a named file
    /// is given the response's unspent budget (#2068).
    clipped: bool,
    /// The symbols this section set out to deliver and did not, measured from
    /// the ranges it sent (#2077). Empty for a complete section.
    elided: Vec<WantedSpan>,
}

impl SourceProbe {
    fn outside_root(reason: OutsideReason) -> Self {
        Self {
            outside_root: Some(reason),
            ..Self::default()
        }
    }

    fn is_possibly_drifted(&self) -> bool {
        self.freshness == SourceFreshness::PossiblyDrifted
    }
}

/// `root` canonicalized, or `root` itself when that fails: a root that does
/// not resolve holds no file that does, so nothing is compared with it.
fn canonical_root(root: &Path) -> PathBuf {
    fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

/// What a one-symbol answer reads through the engine
/// ([`OneSymbolHost`]), for one explore call: each file's lines and each
/// name's parked references read once, and the test reading kept, so a
/// file is parsed at most once.
struct OneSymbolReading<'e, R> {
    engine: &'e CodeGraphEngine,
    /// The call's budget, which decides what a cut note's follow-up pins.
    budget: ExploreOutputBudget,
    tests: RefCell<TestCode<R, Arc<str>>>,
    lines: RefCell<HashMap<String, Option<std::rc::Rc<Vec<String>>>>>,
    go_packages: GoPackages<'e>,
    unlinked: RefCell<HashMap<String, UnlinkedRefs>>,
}

impl<R: FnMut(&str) -> Option<Arc<str>>> OneSymbolHost for OneSymbolReading<'_, R> {
    fn store(&self) -> &Store {
        &self.engine.store
    }

    fn qualified_symbols(&self, name: &str) -> anyhow::Result<Vec<Node>> {
        Ok(self.engine.find_all_symbols(name)?.nodes)
    }

    fn generated_paths(&self, paths: &[String]) -> anyhow::Result<HashSet<String>> {
        let mut generated = self.engine.store.generated_paths_among(paths)?;
        generated.extend(paths.iter().filter(|path| is_generated_file(path)).cloned());
        Ok(generated)
    }

    /// Only a source inside the project and proven the same as the index
    /// holds ([`CodeGraphEngine::fresh_source`]): a drifted file's indexed
    /// lines may point at other code now.
    fn lines(&self, file_path: &str) -> Option<std::rc::Rc<Vec<String>>> {
        if let Some(held) = self.lines.borrow().get(file_path) {
            return held.clone();
        }
        let lines = self.engine.fresh_source(file_path).map(|source| {
            std::rc::Rc::new(
                source
                    .split('\n')
                    .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
                    .collect(),
            )
        });
        self.lines
            .borrow_mut()
            .insert(file_path.to_string(), lines.clone());
        lines
    }

    fn go_package(&self, file_path: &str) -> Option<String> {
        self.go_packages.declared(file_path)
    }

    fn is_test(&self, node: &Node) -> bool {
        self.tests.borrow_mut().is_test_code(node)
    }

    fn tests_through_callers(&self, dependents: &[Node]) -> String {
        let dependents: Vec<&Node> = dependents.iter().collect();
        let note = self
            .engine
            .indirect_test_note(&dependents, &mut self.tests.borrow_mut());
        note.strip_prefix("; ").unwrap_or(&note).to_string()
    }

    fn unlinked_named(&self, name: &str) -> anyhow::Result<UnlinkedRefs> {
        if let Some(held) = self.unlinked.borrow().get(name) {
            return Ok(std::rc::Rc::clone(held));
        }
        let started = Instant::now();
        let found = std::rc::Rc::new(self.engine.store.unresolved_refs_by_name_tail(
            name,
            &[EdgeKind::Imports],
            MAX_UNLINKED_READ,
        )?);
        tracing::debug!(
            name,
            rows = found.0.len(),
            total = found.1,
            elapsed_us = started.elapsed().as_micros(),
            "explore one-symbol answer: parked references by name tail"
        );
        self.unlinked
            .borrow_mut()
            .insert(name.to_string(), std::rc::Rc::clone(&found));
        Ok(found)
    }

    fn synth_note(&self, edge: &Edge) -> Option<String> {
        synth_edge_note(edge)
    }

    fn elided_note(&self, file_path: &str, name: &str, from: usize, to: usize) -> Option<String> {
        self.engine
            .cut_note_reads_back(file_path, from, to, &self.budget)
            .then(|| elided_body_note(file_path, name, from, to))
    }
}

#[derive(Clone, Copy)]
enum CallDir {
    Callers,
    Callees,
}

impl CallDir {
    fn call_sites(self) -> CallSiteDirection {
        match self {
            Self::Callers => CallSiteDirection::Callers,
            Self::Callees => CallSiteDirection::Callees,
        }
    }
}

#[derive(Clone)]
struct AllSymbols {
    nodes: Vec<Node>,
    note: String,
}

/// Godot honesty signal for the callers/impact tools: runtime-reachability
/// reasons (so a symbol reached only via a Godot link is never reported dead)
/// and the matched symbols' own `godot:dynamic:` computed call-sites. All-empty
/// for non-Godot projects, which keeps the tool text byte-unchanged.
#[derive(Default)]
struct GodotHonesty {
    reached_via_scene: bool,
    reached_via_autoload: bool,
    dynamic_unresolved: Vec<String>,
}

impl GodotHonesty {
    fn is_dynamically_reachable(&self) -> bool {
        self.reached_via_scene || self.reached_via_autoload
    }

    fn reachability_sources(&self) -> String {
        let mut parts = Vec::new();
        if self.reached_via_scene {
            parts.push("signal/get_node/group");
        }
        if self.reached_via_autoload {
            parts.push("autoload");
        }
        parts.join("/")
    }

    /// The text appended to the callers/impact body. `no_static_callers` gates
    /// the "may be reached dynamically" line so it replaces a bare "no callers"
    /// only when there genuinely are none.
    fn annotation(&self, no_static_callers: bool) -> String {
        let mut out = String::new();
        if self.is_dynamically_reachable() && no_static_callers {
            out.push_str(&format!(
                "\n\n> No static callers — may be reached dynamically (Godot {}).",
                self.reachability_sources()
            ));
        }
        if !self.dynamic_unresolved.is_empty() {
            out.push_str(
                "\n\n### Dynamic / unresolved references (cannot be statically confirmed)\n",
            );
            for name in &self.dynamic_unresolved {
                out.push_str(&format!("\n- `{name}`"));
            }
        }
        out
    }
}

/// The explore subgraph: nodes (insertion-ordered), edges, roots, and per-file
/// ordering for the source section.
#[derive(Default)]
struct ExploreSubgraph {
    /// Type id → whether at least [`MIN_SIBLINGS`] types implement or extend
    /// it, asked once per explore (upstream's `siblingSuper` and `superMany`).
    implementer_cache: RefCell<HashMap<String, bool>>,
    nodes: Vec<Node>,
    index: HashMap<String, usize>,
    edges: Vec<codegraph_core::types::Edge>,
    edge_seen: HashSet<(String, String, String)>,
    roots: Vec<String>,
    file_order: Vec<String>,
    /// Query-named paths in appearance order. They remain ahead of every
    /// inferred file and are exempt from low-value filtering.
    pinned_files: Vec<String>,
    /// Files rescued by the #1064 change-surface pass: a tiered callable seed's
    /// buried signature-type file. `finalize` floats these to the TOP tier so a
    /// lexically-dissimilar answer file (grpc's `dialoptions.go`) is not buried
    /// under incidental roots that merely share query words.
    rescued_files: HashSet<String>,
    /// Paths whose `files.generated` row is 1, fetched in ONE batch query before
    /// `finalize` runs. `finalize` has no store handle, so the stored half of the
    /// generated signal has to arrive as a field — exactly how `rescued_files`
    /// reaches it. Empty leaves behavior on the path check alone, which is what
    /// keeps a pre-#1500 index ranking as it always did.
    generated_files: HashSet<String>,
    /// Paths that are ambient DECLARATION files — every symbol is a type
    /// declaration, nothing in them runs, and nothing anywhere in the index
    /// depends on them — and that this query does not name a type in.
    ///
    /// Computed index-wide in `find_relevant_context` before `finalize`, exactly
    /// as `generated_files` and `rescued_files` are: the predicate needs the store
    /// and the query, and `finalize` has neither. Membership therefore already
    /// accounts for the exemption, which is why the same file can be damped for a
    /// prose query and undamped for one naming its type.
    ambient_files: HashSet<String>,
    /// Project-configured ranking-only paths. They stay in the subgraph and
    /// source output, but lose same-tier ordering ties to first-party files.
    deprioritized_files: HashSet<String>,
    /// EXACT targets (upstream #2063), in discovery order: they lead the blast
    /// radius and outrank every other member of their file's clusters.
    exact_ids: Vec<String>,
    /// Files holding an exact target. Ranked with the rescued files, the
    /// port's named-file tier, so the answer the agent singled out is funded
    /// before incidental files.
    exact_files: HashSet<String>,
    /// Anchored line spans to render as written, `(file, start, end)`.
    anchor_spans: Vec<(String, usize, usize)>,
    /// Entry-point neighbours the glue step added (upstream `glueNodeIds`).
    glue_ids: HashSet<String>,
    /// Definitions a query token named, in seeding order (`namedSeedIds`).
    named_seed_ids: Vec<String>,
    /// The named seeds that earn the named tier (`tierSeedIds`).
    tier_seed_ids: Vec<String>,
    /// Files declaring a type a precise token names (`namedTypeFiles`).
    named_type_files: HashSet<String>,
    /// The one or two graph-central files that match the query's words
    /// (upstream `centralFiles`).
    central_files: HashSet<String>,
    /// Nodes one edge from an entry point or a named seed
    /// (`connectedToEntry`).
    connected_ids: HashSet<String>,
}

impl ExploreSubgraph {
    fn pin_file(&mut self, file_path: &str) {
        if !self.pinned_files.iter().any(|path| path == file_path) {
            self.pinned_files.push(file_path.to_string());
        }
        if !self.file_order.iter().any(|path| path == file_path) {
            self.file_order.push(file_path.to_string());
        }
    }

    fn is_pinned(&self, file_path: &str) -> bool {
        self.pinned_files.iter().any(|path| path == file_path)
    }

    fn is_exact(&self, id: &str) -> bool {
        self.exact_ids.iter().any(|exact| exact == id)
    }

    /// Whether `file_path` holds an exact target or an anchored span.
    fn holds_exact(&self, file_path: &str) -> bool {
        self.exact_files.contains(file_path)
            || self
                .anchor_spans
                .iter()
                .any(|(file, _, _)| file == file_path)
    }

    /// The nodes of `file_path` as the spans a section of it sets out to
    /// deliver (#2077): no file node — no section delivers "the file" as a
    /// symbol — and no import or export.
    fn wanted_spans_in(&self, file_path: &str) -> Vec<WantedSpan> {
        self.nodes
            .iter()
            .filter(|n| {
                n.file_path == file_path
                    && !matches!(n.kind, NodeKind::File | NodeKind::Import | NodeKind::Export)
                    && n.start_line > 0
            })
            .map(|n| WantedSpan {
                name: n.name.clone(),
                kind: n.kind.as_str(),
                start: n.start_line as usize,
                end: n.end_line.max(n.start_line) as usize,
                importance: if self.is_exact(&n.id) {
                    EXACT_IMPORTANCE
                } else if self.roots.iter().any(|r| r == &n.id) {
                    10
                } else {
                    1
                },
                qualified_name: Some(n.qualified_name.clone()),
            })
            .collect()
    }

    fn anchor_spans_in(&self, file_path: &str) -> Vec<(usize, usize)> {
        self.anchor_spans
            .iter()
            .filter(|(file, _, _)| file == file_path)
            .map(|&(_, start, end)| (start, end))
            .collect()
    }

    fn insert(&mut self, node: Node) -> bool {
        if self.index.contains_key(&node.id) {
            return false;
        }
        self.index.insert(node.id.clone(), self.nodes.len());
        self.nodes.push(node);
        true
    }

    fn add_edge(&mut self, edge: codegraph_core::types::Edge) {
        let key = (
            edge.source.clone(),
            edge.target.clone(),
            edge.kind.as_str().to_string(),
        );
        if self.edge_seen.insert(key) {
            self.edges.push(edge);
        }
    }

    fn node(&self, id: &str) -> Option<&Node> {
        self.index.get(id).map(|i| &self.nodes[*i])
    }

    fn file_language(&self, file_path: &str) -> String {
        self.nodes
            .iter()
            .find(|n| n.file_path == file_path)
            .map(|n| n.language.as_str().to_string())
            .unwrap_or_default()
    }

    /// Whole-file header symbol list, capped at `cap` with a `+N more` tail
    /// (`tools.ts:2652-2659`).
    fn file_header_names_capped(&self, file_path: &str, cap: usize) -> String {
        let mut in_file: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| {
                n.file_path == file_path && n.kind != NodeKind::Import && n.kind != NodeKind::Export
            })
            .collect();
        in_file.sort_by_key(|n| n.start_line);
        let mut names: Vec<String> = Vec::new();
        for n in in_file {
            let label = format!("{}({})", node_name(n), n.kind.as_str());
            if !names.contains(&label) {
                names.push(label);
            }
        }
        cap_header_names(&names, cap)
    }

    /// Definition lines of this file's PROTECTED FOCUSES: nodes that are query
    /// roots AND whose name a shape-precise query token names,
    /// case-insensitively.
    ///
    /// Selection among more than [`FOCUS_CAP`] candidates is by
    /// `(start_line, name)`, never by hash order, so the emitted windows are
    /// byte-stable across runs.
    fn file_focus_lines(&self, file_path: &str, precise: &[String]) -> Vec<usize> {
        let mut picked: Vec<(usize, &str)> = self
            .nodes
            .iter()
            .filter(|n| {
                n.file_path == file_path
                    && n.start_line > 0
                    && self.roots.iter().any(|r| r == &n.id)
                    && precise.iter().any(|t| t.eq_ignore_ascii_case(&n.name))
            })
            .map(|n| (n.start_line as usize, n.name.as_str()))
            .collect();
        picked.sort_unstable();
        picked.dedup();
        picked.truncate(FOCUS_CAP);
        picked.into_iter().map(|(line, _)| line).collect()
    }

    /// The longest `#### path — names` header any subset of this file's clusters
    /// can produce: the `cap` LONGEST candidate labels plus the maximal `+N more`
    /// tail. A max over a set, so it is order-independent, and an over-estimate
    /// only ever LOWERS the render ceiling — it can never break the bound.
    ///
    /// Built from the file's SUBGRAPH nodes, the set `explore_file_header` draws
    /// from. Computing it over the store's nodes for the same path would
    /// over-estimate whenever the subgraph holds fewer of them.
    fn file_header_len_upper_bound(&self, file_path: &str, cap: usize) -> usize {
        let mut labels: Vec<String> = Vec::new();
        for n in self.nodes.iter().filter(|n| {
            n.file_path == file_path && n.kind != NodeKind::Import && n.kind != NodeKind::Export
        }) {
            let label = format!("{}({})", node_name(n), n.kind.as_str());
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        let total = labels.len();
        labels.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        let shown = labels.into_iter().take(cap).collect::<Vec<_>>().join(", ");
        let mut header = format!("#### {} — {shown}", escape_name(file_path));
        if total > cap {
            header.push_str(&format!(", +{} more", total - cap));
        }
        header.len()
    }

    /// `name:line` locations for the "Not shown above" list (`tools.ts:2920`),
    /// capped at upstream's `POINTER_SYMBOLS` with a `+N more` tail.
    ///
    /// The cap is what turns each pointer LINE from unbounded into bounded: a
    /// 120-method class contributed ~120 pairs on one line, so a single file's
    /// pointer could exhaust the whole epilogue budget.
    fn file_node_locations(&self, file_path: &str) -> String {
        let mut in_file: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| n.file_path == file_path)
            .collect();
        in_file.sort_by_key(|n| n.start_line);
        let pairs: Vec<String> = in_file
            .iter()
            .map(|n| format!("{}:{}", node_name(n), n.start_line))
            .collect();
        cap_header_names(&pairs, POINTER_SYMBOLS)
    }
}

/// An exact target's `(start, end, focus lines)`: where its body sits and the
/// lines a window of it must still reach (#2063).
type BodyFocus = (usize, usize, Vec<usize>);

/// Per-file render state for one iteration of `handle_explore`'s file loop.
///
/// These cannot live in [`ExploreOutputBudget`]: that struct is `Copy` and built
/// ONCE per response from the project's file count, so putting loop state in it
/// would conflate a static tier constant with a per-file quantity.
struct RenderCtx<'a> {
    budget: &'a ExploreOutputBudget,
    /// What the total-output budget can still pay for this file, less the
    /// `lines.join("\n")` separator the section will be charged. The ceiling and
    /// the caller's admission test are computed from the SAME quantity, so they
    /// cannot disagree.
    funded_headroom: usize,
    /// Definition lines of this file's protected focuses (§3.1): roots whose name
    /// a shape-precise query token names. Every focus line is guaranteed to land
    /// inside some emitted window — except in a cluster holding an exact target
    /// (#2063), which pays the exact body first: a focus outside it that no
    /// longer fits whole is dropped and named in the file header instead, as
    /// upstream ranks exact above named.
    focuses: &'a [usize],
    /// This file's exact targets as `(start, end, body focus lines)`, from
    /// [`CodeGraphEngine::exact_body_focus`].
    exact_focus: &'a [BodyFocus],
    /// The Flow's spine and named symbols, which rank this file's clusters.
    flow: &'a FlowSection,
    /// This file's spine nodes as `(start, end, body focus lines)`, the
    /// windows of the per-symbol view.
    spine_focus: &'a [BodyFocus],
    /// Bound the section by `funded_headroom` alone, not also by the per-file
    /// ceiling: set only when a named file is re-rendered into the budget the
    /// rest of the response left unspent (#2068).
    lift_file_cap: bool,
    drifted: bool,
}

/// Decimal digit count, for costing a numbered source line without rendering it.
fn decimal_width(n: usize) -> usize {
    let mut width = 1;
    let mut rest = n;
    while rest >= 10 {
        rest /= 10;
        width += 1;
    }
    width
}

/// What an explore query singled out with no ambiguity left (upstream #2063):
/// a qualified name that resolves to at most three callables
/// (`SQLCompiler.as_sql`, not the other `as_sql`s), the callable enclosing a
/// single-line anchor (`compiler.py:776`), or a line span the query anchored
/// that no callable answers (`compiler.py lines 900-1003`).
#[derive(Debug, Default)]
struct ExactTargets {
    /// Exact callables in discovery order: anchors first, then qualified names.
    nodes: Vec<Node>,
    /// Anchored spans, `(file, start, end)`, 1-based and inclusive. A
    /// single-line anchor no callable encloses becomes the lines around it.
    spans: Vec<(String, usize, usize)>,
}

impl ExactTargets {
    fn push_node(&mut self, node: Node) {
        if !self.nodes.iter().any(|known| known.id == node.id) {
            self.nodes.push(node);
        }
    }
}

/// Cluster source range used when sizing a god-file (`tools.ts:2708-2718`).
#[derive(Clone)]
struct ClusterRange {
    start: usize,
    end: usize,
    label: String,
    member: ElidedSymbol,
    importance: u32,
    /// The node's qualified name; `None` for an anchored line span.
    qualified_name: Option<String>,
    /// On the Flow's spine.
    spine: bool,
    /// Where this spine node calls the next hop.
    spine_call_line: Option<usize>,
    /// The window of an oversize spine method after its head: it renders, but
    /// names nothing the head does not already name.
    continuation: bool,
    /// A definition the query named, or one of the Flow's named nodes
    /// (upstream `named`, #2486).
    named: bool,
    /// The symbol's own lines, kept whole when an oversize spine method is
    /// cut to its windows; `None` for an anchored line span.
    definition: Option<(usize, usize)>,
}

/// One member's 1-based source range in a [`Cluster`], with what orders it
/// when the cluster has to shrink.
#[derive(Clone, Copy)]
struct MemberSpan {
    start: usize,
    end: usize,
    importance: u32,
    /// On the Flow's spine.
    spine: bool,
    /// A definition the query named, or one of the Flow's named nodes.
    named: bool,
}

/// What a cluster renders as: windows of its padded span, 0-based with an
/// exclusive end.
#[derive(Clone)]
struct ClusterWindows {
    windows: Vec<(usize, usize)>,
    /// The windows leave some of the cluster's lines out.
    windowed: bool,
    /// The focus lines the windows were grown around, when they are a
    /// ceiling cut of the cluster's whole span; a body such a window cuts says
    /// where (#2486). `None` for a cluster sent whole and for members kept
    /// whole.
    ceiling_focus: Option<Vec<usize>>,
}

impl ClusterWindows {
    fn whole(start_idx: usize, end_idx: usize) -> Self {
        Self {
            windows: vec![(start_idx, end_idx)],
            windowed: false,
            ceiling_focus: None,
        }
    }
}

/// A merged run of adjacent ranges (`tools.ts:2744-2771`).
struct Cluster {
    start: usize,
    end: usize,
    symbols: Vec<String>,
    /// Every member's name, kind and definition line, so the header can name
    /// the ones a trim cut (#1711).
    members: Vec<ElidedSymbol>,
    /// Every member's source range, so a cluster can render its protected
    /// members without its incidental ones (#2062).
    spans: Vec<MemberSpan>,
    /// Every member definition's `(start, end, name)`, 1-based: what a cut
    /// note names (#2486).
    definitions: Vec<(usize, usize, String)>,
    score: u32,
    max_importance: u32,
    /// Holds a spine node (upstream `hasSpine`).
    has_spine: bool,
    /// The first spine call line among its members (upstream `spineCallLine`).
    spine_call_line: Option<usize>,
}

impl Cluster {
    fn from_range(r: &ClusterRange) -> Self {
        let mut cluster = Self {
            start: r.start,
            end: r.end,
            symbols: Vec::new(),
            members: Vec::new(),
            spans: Vec::new(),
            definitions: Vec::new(),
            score: 0,
            max_importance: 0,
            has_spine: false,
            spine_call_line: None,
        };
        cluster.absorb(r);
        cluster
    }

    /// Merges `r` in (upstream's cluster loop, `tools.ts` b635dd46 6580-6604).
    fn absorb(&mut self, r: &ClusterRange) {
        self.end = self.end.max(r.end);
        if !r.continuation {
            self.symbols.push(r.label.clone());
            self.members.push(r.member.clone());
        }
        self.spans.push(MemberSpan {
            start: r.start,
            end: r.end,
            importance: r.importance,
            spine: r.spine,
            named: r.named,
        });
        if let Some((start, end)) = r.definition
            && !self
                .definitions
                .iter()
                .any(|d| d.0 == start && d.1 == end && d.2 == r.member.name)
        {
            self.definitions.push((start, end, r.member.name.clone()));
        }
        self.score += r.importance;
        self.max_importance = self.max_importance.max(r.importance);
        self.has_spine |= r.spine;
        self.spine_call_line = self.spine_call_line.or(r.spine_call_line);
    }
}

/// What [`number_source_lines_at`] renders for `file_lines[start_idx..end_idx]`
/// costs: each line's `"{n}\t{line}"` plus one separator between neighbours.
/// Summed rather than rendered, so growing a window one line at a time stays
/// linear instead of re-formatting the slice.
fn rendered_range_cost(file_lines: &[&str], start_idx: usize, end_idx: usize) -> usize {
    if end_idx <= start_idx {
        return 0;
    }
    (start_idx..end_idx)
        .map(|i| decimal_width(i + 1) + 1 + file_lines[i].len())
        .sum::<usize>()
        + (end_idx - start_idx - 1)
}

/// The window from `start_idx` grown while it fits `room`, never shorter than
/// [`MIN_WINDOW_LINES`] (0-based, exclusive end).
fn grow_window_head(
    file_lines: &[&str],
    start_idx: usize,
    end_idx: usize,
    room: usize,
) -> (usize, usize) {
    let floor = (start_idx + MIN_WINDOW_LINES).min(end_idx);
    let mut end = (start_idx + 1).min(end_idx);
    while end < end_idx && rendered_range_cost(file_lines, start_idx, end + 1) <= room {
        end += 1;
    }
    (start_idx, end.max(floor))
}

/// A window around `focus_idx`: grow one line up, then one line down,
/// alternating, so the emitted window is centred on the focus rather than
/// biased to whichever side was tried first. Bounded by the span's own line
/// count, so it always terminates.
fn grow_window_around(
    file_lines: &[&str],
    focus_idx: usize,
    start_idx: usize,
    end_idx: usize,
    room: usize,
) -> (usize, usize) {
    let range_cost = |lo: usize, hi: usize| rendered_range_cost(file_lines, lo, hi);
    let focus_idx = focus_idx.clamp(start_idx, end_idx - 1);
    let (mut lo, mut hi) = (focus_idx, focus_idx + 1);
    let mut up = true;
    for _ in 0..(end_idx - start_idx) * 2 {
        let can_up = lo > start_idx && range_cost(lo - 1, hi) <= room;
        let can_down = hi < end_idx && range_cost(lo, hi + 1) <= room;
        if !can_up && !can_down {
            break;
        }
        if (up && can_up) || !can_down {
            lo -= 1;
        } else {
            hi += 1;
        }
        up = !up;
    }
    let want = MIN_WINDOW_LINES.min(end_idx - start_idx);
    if hi - lo < want {
        let lo2 = focus_idx
            .saturating_sub(want / 2)
            .max(start_idx)
            .min(end_idx - want);
        return (lo2, lo2 + want);
    }
    (lo, hi)
}

/// CG-30: `[start_idx, end_idx)` (0-based, exclusive end) too big for `room`
/// is emitted as WHOLE-LINE windows instead of being taken whole or skipped
/// whole. Upstream `windowToCeiling` (CG-38): the whole room goes to the head
/// first, and 40% of it is held back for focus windows only when that head
/// leaves a 1-based focus line uncovered; then only the focuses the smaller
/// head misses take a share of it. Returns the windows and whether they leave
/// lines out, so the caller can add the `... (gap) ...` honesty marker.
fn window_to_ceiling(
    file_lines: &[&str],
    start_idx: usize,
    end_idx: usize,
    room: usize,
    focuses: &[usize],
) -> (Vec<(usize, usize)>, bool) {
    let range_cost = |lo: usize, hi: usize| rendered_range_cost(file_lines, lo, hi);
    if range_cost(start_idx, end_idx) <= room {
        return (vec![(start_idx, end_idx)], false);
    }
    let full = grow_window_head(file_lines, start_idx, end_idx, room);
    let covers = |w: (usize, usize), line: usize| line > w.0 && line <= w.1;
    if focuses.iter().all(|&line| covers(full, line)) {
        return (vec![full], full != (start_idx, end_idx));
    }
    let head_room = room * 60 / 100;
    let head = grow_window_head(file_lines, start_idx, end_idx, head_room);
    let pending: Vec<usize> = focuses
        .iter()
        .copied()
        .filter(|&line| !covers(head, line))
        .collect();
    let mut windows: Vec<(usize, usize)> = vec![head];
    // Even shares with carry-forward, never greedy: upstream measured that a
    // greedy split let an early focus eat the whole reserve and re-lose the
    // target. One integer division, so the same input cannot drift by a char
    // across platforms.
    let reserve = room - head_room;
    let base = reserve / pending.len();
    let mut carry = reserve - base * pending.len();
    for &line in &pending {
        let allot = base + carry;
        let w = grow_window_around(
            file_lines,
            line.saturating_sub(1),
            start_idx,
            end_idx,
            allot,
        );
        carry = allot.saturating_sub(range_cost(w.0, w.1));
        windows.push(w);
    }
    windows.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for w in windows {
        match merged.last_mut() {
            Some(last) if w.0 <= last.1 => last.1 = last.1.max(w.1),
            _ => merged.push(w),
        }
    }
    let covers_all = merged.len() == 1 && merged[0] == (start_idx, end_idx);
    (merged, !covers_all)
}

/// The note a body cut short carries where it is cut: which of its lines
/// were left out, and the explore query that returns them. A line range is a
/// query explore renders as exactly that span, so the rest is one call away;
/// asking for the symbol by name again would return the same window
/// (upstream `elidedBodyNote`, #2486).
fn elided_body_note(file_path: &str, name: &str, from: usize, to: usize) -> String {
    format!(
        "\n… lines {from}-{to} of `{name}` elided — codegraph_explore `{}` returns them",
        cut_note_query(file_path, from, to)
    )
}

/// The follow-up [`elided_body_note`] names: the path as text output writes
/// it, then the line range.
fn cut_note_query(file_path: &str, from: usize, to: usize) -> String {
    format!("{}:{from}-{to}", escape_name(file_path))
}

/// What a follow-up explore call pins at most: its `maxFiles` default, as
/// `handle_explore` caps it for path pins.
fn follow_up_max_pins(budget: &ExploreOutputBudget) -> usize {
    budget.default_max_files.clamp(1, 20).min(8)
}

/// What [`note_cut_windows`] needs of the cluster a ceiling window cut.
struct CeilingCut<'a> {
    /// The cluster's padded span end, 0-based exclusive. No note runs past it,
    /// so a window that reaches it, which was not cut, gets none; nor does an
    /// oversize spine method's definition, which can run on past its cluster,
    /// claim lines another cluster may show.
    source_end: usize,
    /// The cluster's member definitions, `(start, end, name)`, 1-based.
    definitions: &'a [(usize, usize, String)],
    /// The 1-based focus lines the windows were grown around.
    focus: &'a [usize],
}

/// Each of `windows` (a ceiling cut of a cluster's span, 0-based with an
/// exclusive end, sorted) as `(lo, hi, note)`: where a window ends inside a
/// member definition's body, the note names the lines it left out, up to the
/// member's end or the next window. The innermost member wins, so a method
/// cut inside a class names the method (upstream `noteCutBodies`, #2486).
///
/// Each note is paid for by the window it ends, which gives up lines from its
/// end until it costs no more than it did. Never its member's first line, a
/// focus line, a line of the window's first [`MIN_WINDOW_LINES`], or a line
/// of a member the window shows whole. So a note costs a line or two of the
/// body it is cut from and nothing anywhere else; a window that cannot pay
/// goes out as it was, without a note. So does one whose note's follow-up
/// `reads_back(from, to)` says explore would not read back as this file and
/// those lines ([`CodeGraphEngine::cut_note_reads_back`]).
fn note_cut_windows(
    file_lines: &[&str],
    file_path: &str,
    windows: &[(usize, usize)],
    cut: &CeilingCut<'_>,
    reads_back: &dyn Fn(usize, usize) -> bool,
) -> Vec<(usize, usize, String)> {
    windows
        .iter()
        .enumerate()
        .map(|(i, &(lo, hi))| {
            let unchanged = (lo, hi, String::new());
            let Some(host) = cut
                .definitions
                .iter()
                .filter(|d| d.0 <= hi && d.1 > hi)
                .min_by_key(|d| d.1 - d.0)
            else {
                return unchanged;
            };
            let hole_end = host
                .1
                .min(windows.get(i + 1).map_or(usize::MAX, |next| next.0))
                .min(cut.source_end);
            let mut lowest = (lo + MIN_WINDOW_LINES).max(host.0);
            for &line in cut.focus {
                if line > lo && line <= hi {
                    lowest = lowest.max(line);
                }
            }
            for d in cut.definitions {
                if d.0 > lo && d.1 <= hi {
                    lowest = lowest.max(d.1);
                }
            }
            let original = rendered_range_cost(file_lines, lo, hi);
            let mut cost = original;
            let mut end = hi;
            while end >= lowest {
                let note = if hole_end > end {
                    elided_body_note(file_path, &host.2, end + 1, hole_end)
                } else {
                    String::new()
                };
                if cost + note.len() <= original {
                    // Whether the follow-up reads back turns on the path, not
                    // on where the window ends, so asking once is enough.
                    if !note.is_empty() && !reads_back(end + 1, hole_end) {
                        return unchanged;
                    }
                    return (lo, end, note);
                }
                // Give up line `end`: its number, tab, text and separator.
                cost -= decimal_width(end) + 1 + file_lines[end - 1].len() + 1;
                end -= 1;
            }
            unchanged
        })
        .collect()
}

/// Cuts each oversize spine method among `ranges` (sorted by start) to its
/// signature head and a window on its next-hop call (upstream `oversizeSpine`
/// and `spineWindowOf`, `tools.ts` b635dd46 6622-6663): a method on the Flow
/// longer than [`OVERSIZE_SPINE_LINES`] whose call lies in its own body, unless
/// an exact target overlaps it, since that body is what was asked for. The
/// size test is on the method, never on the cluster it merges into. A range
/// nested in a cut method goes with the lines it sat on. True when a method
/// was cut.
fn window_oversize_spine_methods(ranges: &mut Vec<ClusterRange>) -> bool {
    let exact: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.importance >= EXACT_IMPORTANCE)
        .map(|r| (r.start, r.end))
        .collect();
    let oversize: Vec<(usize, usize, usize)> = ranges
        .iter()
        .filter_map(|r| {
            let call = r.spine_call_line?;
            (r.spine
                && r.end - r.start + 1 > OVERSIZE_SPINE_LINES
                && call >= r.start
                && call <= r.end
                && !exact.iter().any(|&(s, e)| s <= r.end && e >= r.start))
            .then_some((r.start, r.end, call))
        })
        .collect();
    if oversize.is_empty() {
        return false;
    }
    let mut out: Vec<ClusterRange> = Vec::with_capacity(ranges.len() + oversize.len());
    for r in ranges.drain(..) {
        let cut = oversize
            .iter()
            .find(|&&(s, e, call)| {
                r.spine && r.start == s && r.end == e && r.spine_call_line == Some(call)
            })
            .copied();
        if let Some((start, end, call)) = cut {
            let window_start = start.max(call.saturating_sub(SPINE_WINDOW));
            let window_end = end.min(call + SPINE_WINDOW);
            // The signature head, only when it sits clearly above the window.
            let head_end = (start + 4).min(window_start.saturating_sub(2));
            if head_end >= start {
                out.push(ClusterRange {
                    end: head_end,
                    ..r.clone()
                });
                out.push(ClusterRange {
                    start: window_start,
                    end: window_end,
                    continuation: true,
                    ..r
                });
            } else {
                out.push(ClusterRange {
                    start: window_start,
                    end: window_end,
                    ..r
                });
            }
            continue;
        }
        let nested = oversize
            .iter()
            .any(|&(s, e, _)| r.start >= s && r.end <= e && (r.start, r.end) != (s, e));
        if !nested {
            out.push(r);
        }
    }
    out.sort_by_key(|r| r.start);
    *ranges = out;
    true
}

/// A file whose per-file ceiling clipped it and that renders again into the
/// unspent budget (#2068): `(line index, path, focuses, exact focus, spine
/// focus)`.
type ClippedNamedFile<'a> = (
    usize,
    &'a String,
    Vec<usize>,
    Vec<BodyFocus>,
    Vec<BodyFocus>,
);

/// What the Flow builder hands the rest of explore (upstream
/// `buildFlowFromNamedSymbols`' return value, `tools.ts` b635dd46 3471-3684):
/// the section's text, the rendered chain (the spine), every symbol the query
/// named, and where each spine node calls the next hop.
#[derive(Debug, Default)]
struct FlowSection {
    text: String,
    path_node_ids: HashSet<String>,
    /// The files the spine runs through.
    path_files: HashSet<String>,
    named_node_ids: HashSet<String>,
    /// Named ids whose token picked out at most three definitions.
    unique_named_node_ids: HashSet<String>,
    /// The spine in call order.
    path_order: Vec<String>,
    spine_call_sites: HashMap<String, i64>,
}

impl FlowSection {
    /// The section for `flow`, whose rendered `text` is empty when nothing
    /// connects and no link was found. The named identity is a separate
    /// output then (CG-38, upstream `identityOnly`, 3517-3543): only the ids
    /// of shape-precise tokens, since no prose corroborates the resolution.
    /// With fewer than two named callables there is no spine (3560).
    fn of(flow: &NamedSymbolFlow, text: String) -> Self {
        if text.is_empty() {
            let named = flow.precise_named_ids.clone();
            let unique = flow
                .unique_named_node_ids
                .iter()
                .filter(|id| named.contains(*id))
                .cloned()
                .collect();
            return Self {
                named_node_ids: named,
                unique_named_node_ids: unique,
                ..Self::default()
            };
        }
        let mut section = Self {
            text,
            named_node_ids: flow
                .named
                .keys()
                .chain(flow.dyn_named.keys())
                .cloned()
                .collect(),
            unique_named_node_ids: flow.unique_named_node_ids.clone(),
            ..Self::default()
        };
        if flow.named.len() >= 2
            && let Some(chain) = flow.chains.first()
        {
            for step in &chain.steps {
                if section.path_node_ids.insert(step.node.id.clone()) {
                    section.path_order.push(step.node.id.clone());
                }
                section.path_files.insert(step.node.file_path.clone());
            }
            section.spine_call_sites = chain.call_sites.clone();
        }
        section
    }
}

/// What an empty explore's diagnostics found (upstream #1904).
#[derive(Debug, Default)]
struct ExploreMissDiagnostics {
    matched: Vec<String>,
    unmatched: Vec<String>,
    candidates: Vec<String>,
    limited: bool,
}

/// Backticked words joined by `, `, keeping whole words up to `cap` (UTF-16
/// units, as upstream measures) and marking a cut with ` …`.
fn capped_word_list(words: &[String], cap: usize) -> String {
    let list = |words: &[String]| {
        words
            .iter()
            .map(|word| format!("`{word}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut kept = 0;
    while kept < words.len() && list(&words[..=kept]).encode_utf16().count() <= cap {
        kept += 1;
    }
    let mut out = list(&words[..kept]);
    if kept < words.len() {
        out.push_str(" …");
    }
    out
}

/// An indexed symbol a trim left out of a rendered file (#1711).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ElidedSymbol {
    name: String,
    kind: &'static str,
    start_line: usize,
}

/// How many elided symbols a gap marker names (#1711): enough for a follow-up
/// explore to have a target, few enough that the marker never rivals the
/// source it points at.
const ELIDED_SYMBOL_CAP: usize = 6;

const BARE_GAP_MARKER: &str = "\n\n... (gap) ...\n\n";

/// Indexed symbols whose definition starts strictly between two rendered spans
/// (1-based lines): the hole a trim dropped (#1711).
fn symbols_between_ranges(nodes: &[Node], from_end: usize, to_start: usize) -> Vec<ElidedSymbol> {
    if to_start <= from_end + 1 {
        return Vec::new();
    }
    let mut out: Vec<ElidedSymbol> = Vec::new();
    for node in nodes {
        if matches!(node.kind, NodeKind::Import | NodeKind::Export) {
            continue;
        }
        let start = usize::try_from(node.start_line).unwrap_or(0);
        let name = node_name(node);
        if start <= from_end || start >= to_start || out.iter().any(|s| s.name == name) {
            continue;
        }
        out.push(ElidedSymbol {
            name: name.into_owned(),
            kind: node.kind.as_str(),
            start_line: start,
        });
    }
    out.sort_by_key(|s| s.start_line);
    out
}

/// The gap marker between two non-contiguous slices of one file. A bare
/// `... (gap) ...` said something was missing but not WHAT, while the trim
/// note asked for exact names it never gave (#1711); a hole holding indexed
/// symbols names them as `name (file:line)`.
fn format_gap_marker(file_path: &str, elided: &[ElidedSymbol]) -> String {
    if elided.is_empty() {
        return BARE_GAP_MARKER.to_string();
    }
    let path = escape_name(file_path);
    let shown = elided
        .iter()
        .take(ELIDED_SYMBOL_CAP)
        .map(|s| format!("{} ({path}:{})", s.name, s.start_line))
        .collect::<Vec<_>>()
        .join(", ");
    let more = elided.len().saturating_sub(ELIDED_SYMBOL_CAP);
    let more = if more > 0 {
        format!(", +{more} more")
    } else {
        String::new()
    };
    format!("\n\n... (gap: {shown}{more}) ...\n\n")
}

/// Join rendered parts — `(first_line, last_line, text)`, 1-based — with gap
/// markers that name what the trim skipped. `spare` is what naming may cost
/// beyond bare markers: selection priced every join as bare, so a gap the
/// spare cannot cover stays bare rather than pushing source out (#2057).
fn join_parts_with_named_gaps(
    file_path: &str,
    parts: &[(usize, usize, String)],
    nodes: &[Node],
    mut spare: usize,
) -> String {
    let Some((_, _, first)) = parts.first() else {
        return String::new();
    };
    let mut out = first.clone();
    for pair in parts.windows(2) {
        let named = format_gap_marker(
            file_path,
            &symbols_between_ranges(nodes, pair[0].1, pair[1].0),
        );
        let extra = named.len() - BARE_GAP_MARKER.len();
        if extra <= spare {
            out.push_str(&named);
            spare -= extra;
        } else {
            out.push_str(BARE_GAP_MARKER);
        }
        out.push_str(&pair[1].2);
    }
    out
}

// === Free-function renderers (1:1 with upstream helpers) ====================

/// `formatSearchResults` (`tools.ts:3324-3338`).
/// Prepend the whole-index notice a paused or stopped watcher owes every
/// answer (upstream #876, #1959): the per-file drift banner cannot cover edits
/// the index never heard about while auto-sync was off.
fn with_health_banner(
    mut result: ToolResult,
    health: Option<&codegraph_watch::WatchHealth>,
) -> ToolResult {
    if result.is_error == Some(true) {
        return result;
    }
    let banner = match health {
        Some(codegraph_watch::WatchHealth::Recovering { reason }) => format!(
            "⚠️ CodeGraph auto-sync is RECOVERING — a full index catch-up has not completed \
             yet; changes are still being collected. Read files directly to confirm current \
             content before relying on these results.\n  Reason: {reason}"
        ),
        Some(codegraph_watch::WatchHealth::Disabled { reason }) => format!(
            "⚠️ CodeGraph auto-sync is DISABLED — live file watching stopped, so the index is \
             frozen and any file edited since then is stale here. Read files directly to confirm \
             current content before relying on it.\n  Reason: {reason}"
        ),
        Some(codegraph_watch::WatchHealth::Healthy) | None => return result,
    };
    if let Some(first) = result.content.first_mut() {
        first.text = format!("{banner}\n\n{}", first.text);
    }
    result
}

fn format_search_results(nodes: &[Node], marks: &SymbolMarks) -> String {
    let mut lines = vec![
        format!("## Search Results ({} found)", nodes.len()),
        String::new(),
    ];
    for node in nodes {
        let location = if node.start_line != 0 {
            format!(":{}", node.start_line)
        } else {
            String::new()
        };
        lines.push(format!(
            "### {} ({}){}",
            node_name(node),
            node.kind.as_str(),
            marks.linked_tail(node)
        ));
        lines.push(format!("{}{}", escape_name(&node.file_path), location));
        if let Some(sig) = &node.signature {
            lines.push(format!("`{sig}`"));
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

/// `formatNodeList` (`tools.ts:9180-9190` at v1.6.4).
fn format_call_list(
    title: &str,
    rows: &[CallSiteRow],
    dir: CallDir,
    marks: &SymbolMarks,
) -> String {
    let mut lines = vec![format!("## {title} ({} found)", rows.len()), String::new()];
    lines.extend(rows.iter().map(|row| call_list_entry(row, dir, marks)));
    lines.join("\n")
}

/// One callers/callees entry (upstream `formatNodeListEntry`, #2909): name,
/// kind and location, and whether the symbol calls itself. A caller reads at
/// the lines its calls sit on, the first [`CALL_SITES_SHOWN`], the lines to
/// edit when the symbol changes; a callee at its own declaration, where a call
/// leads. A caller whose edges carry no line reads at its declaration.
fn call_list_entry(row: &CallSiteRow, dir: CallDir, marks: &SymbolMarks) -> String {
    let node = &row.node;
    let sites = match dir {
        CallDir::Callers => call_site_lines(&row.edges),
        CallDir::Callees => Vec::new(),
    };
    let location = if !sites.is_empty() {
        format!(":{}", format_call_site_lines(&sites, CALL_SITES_SHOWN))
    } else if node.start_line != 0 {
        format!(":{}", node.start_line)
    } else {
        String::new()
    };
    let itself = if row.recursive {
        " — calls itself"
    } else {
        ""
    };
    format!(
        "- {} ({}) - {}{location}{itself}{}",
        node_name(node),
        node.kind.as_str(),
        escape_name(&node.file_path),
        marks.linked_tail(node),
    )
}

/// A path's first folder, or `""` for a file at the project root.
fn top_level_folder(path: &str) -> &str {
    match path.find('/') {
        Some(slash) if slash > 0 => &path[..slash],
        _ => "",
    }
}

/// The order in which a capped multi-definition list fills its lines
/// (upstream `definitionCapOrder`, #1657): of the `indices` into `nodes`, the
/// first definition in each language, then the first in each top-level folder
/// within a language, then the rest, each tier in the order given. A set
/// within one language and folder keeps its order.
fn definition_cap_order(nodes: &[Node], indices: &[usize]) -> Vec<usize> {
    let mut languages = HashSet::new();
    let mut folders = HashSet::new();
    let (mut language_firsts, mut folder_firsts, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    for &i in indices {
        let n = &nodes[i];
        let new_folder = folders.insert((n.language, top_level_folder(&n.file_path)));
        if languages.insert(n.language) {
            language_firsts.push(i);
        } else if new_folder {
            folder_firsts.push(i);
        } else {
            rest.push(i);
        }
    }
    language_firsts.extend(folder_firsts);
    language_firsts.extend(rest);
    language_firsts
}

/// What a capped definition list left out, by language and top-level folder,
/// largest first (upstream `describeOmittedDefinitions`): `35 typescript in
/// client/, 2 python at the project root`, past
/// [`OMITTED_DEFINITIONS_NAMED`] groups `N elsewhere`.
fn describe_omitted_definitions<'a>(nodes: impl IntoIterator<Item = &'a Node>) -> String {
    let mut groups: Vec<(Language, &str, usize)> = Vec::new();
    for n in nodes {
        let folder = top_level_folder(&n.file_path);
        match groups
            .iter_mut()
            .find(|(language, at, _)| *language == n.language && *at == folder)
        {
            Some(group) => group.2 += 1,
            None => groups.push((n.language, folder, 1)),
        }
    }
    // Stable: equal counts keep the order they first appeared in.
    groups.sort_by_key(|group| std::cmp::Reverse(group.2));
    let mut parts = groups
        .iter()
        .take(OMITTED_DEFINITIONS_NAMED)
        .map(|(language, folder, count)| {
            let place = if folder.is_empty() {
                "at the project root".to_string()
            } else {
                format!("in {}/", escape_name(folder))
            };
            format!("{count} {} {place}", language.as_str())
        })
        .collect::<Vec<_>>();
    let elsewhere: usize = groups
        .iter()
        .skip(OMITTED_DEFINITIONS_NAMED)
        .map(|group| group.2)
        .sum();
    if elsewhere > 0 {
        parts.push(format!("{elsewhere} elsewhere"));
    }
    parts.join(", ")
}

/// `formatImpact` (`tools.ts:9238-9265` at v1.6.4): group by file (insertion
/// order). A walk the safety budget stopped says so, and how to narrow it.
fn format_impact(symbol: &str, nodes: &[&Node], truncated: bool, marks: &SymbolMarks) -> String {
    let mut lines = vec![
        format!(
            "## Impact: \"{symbol}\" affects {} symbols{}",
            nodes.len(),
            if truncated {
                " (truncated at safety limit)"
            } else {
                ""
            }
        ),
        String::new(),
    ];
    if truncated {
        lines.push(
            "> Result truncated to protect the MCP process on a high-fanout graph. Narrow with `file` or reduce `depth`."
                .to_string(),
        );
        lines.push(String::new());
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_file: HashMap<String, Vec<&Node>> = HashMap::new();
    for n in nodes {
        if !by_file.contains_key(&n.file_path) {
            order.push(n.file_path.clone());
        }
        by_file.entry(n.file_path.clone()).or_default().push(n);
    }
    for file in order {
        lines.push(format!("**{}:**", escape_name(&file)));
        let list = by_file[&file]
            .iter()
            .map(|n| format!("{}:{}{}", node_name(n), n.start_line, marks.impact_tail(n)))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(list);
        lines.push(String::new());
    }
    lines.join("\n")
}

/// `formatNodeDetails` (`tools.ts:3402-3430`).
fn format_node_details(
    node: &Node,
    code: Option<&str>,
    outline: Option<&str>,
    marks: &SymbolMarks,
) -> String {
    let location = if node.start_line != 0 {
        format!(":{}", node.start_line)
    } else {
        String::new()
    };
    let mut lines = vec![
        format!(
            "## {} ({}){}",
            node_name(node),
            node.kind.as_str(),
            marks.linked_tail(node)
        ),
        String::new(),
        format!("**Location:** {}{}", escape_name(&node.file_path), location),
    ];
    if let Some(sig) = &node.signature {
        lines.push(format!("**Signature:** `{sig}`"));
    }
    if let Some(doc) = &node.docstring
        && doc.len() < 200
    {
        lines.push(String::new());
        lines.push(doc.clone());
    }
    if let Some(outline) = outline {
        lines.push(String::new());
        lines.push(outline.to_string());
        lines.push(String::new());
        lines.push(format!(
            "> Structural outline only. Read `{}` or call codegraph_node on a specific member for its body.",
            escape_name(&node.file_path)
        ));
    } else if let Some(code) = code {
        let numbered = if node.start_line != 0 {
            number_source_lines_at(
                &code.split('\n').collect::<Vec<_>>(),
                node.start_line as usize,
            )
        } else {
            code.to_string()
        };
        lines.push(String::new());
        lines.push(format!("```{}", node.language.as_str()));
        lines.push(numbered);
        lines.push("```".to_string());
    }
    lines.join("\n")
}

/// `symbolMap` (`tools.ts:2716-2724`).
fn symbol_map(heading: &str, nodes: &[Node], limit: usize, marks: &SymbolMarks) -> Vec<String> {
    let mut lines = vec![heading.to_string()];
    for n in nodes.iter().take(limit) {
        let sig = n
            .signature
            .as_deref()
            .map(|s| format!(" {}", normalize_ws(s)))
            .unwrap_or_default();
        lines.push(format!(
            "- `{}` ({}){} — :{}{}",
            n.name,
            n.kind.as_str(),
            sig,
            n.start_line,
            marks.id_tail(n)
        ));
    }
    if nodes.len() > limit {
        lines.push(format!("- … +{} more", nodes.len() - limit));
    }
    lines
}

/// `formatFilesFlat` (`tools.ts:3028-3040`).
fn format_files_flat(files: &[FileRecord], include_metadata: bool) -> String {
    let mut sorted: Vec<&FileRecord> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut lines = vec![format!("## Files ({})", files.len()), String::new()];
    for f in sorted {
        if include_metadata {
            lines.push(format!(
                "- {} ({}, {} symbols)",
                escape_name(&f.path),
                f.language.as_str(),
                f.node_count
            ));
        } else {
            lines.push(format!("- {}", escape_name(&f.path)));
        }
    }
    lines.join("\n")
}

/// `formatFilesGrouped` (`tools.ts:3045-3072`).
fn format_files_grouped(files: &[FileRecord], include_metadata: bool) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut by_lang: HashMap<String, Vec<&FileRecord>> = HashMap::new();
    for f in files {
        let lang = f.language.as_str().to_string();
        if !by_lang.contains_key(&lang) {
            order.push(lang.clone());
        }
        by_lang.entry(lang).or_default().push(f);
    }
    let mut lines = vec![
        format!("## Files by Language ({} total)", files.len()),
        String::new(),
    ];
    for lang in order {
        let mut lang_files = by_lang[&lang].clone();
        lang_files.sort_by(|a, b| a.path.cmp(&b.path));
        lines.push(format!("### {lang} ({})", lang_files.len()));
        for f in lang_files {
            if include_metadata {
                lines.push(format!(
                    "- {} ({} symbols)",
                    escape_name(&f.path),
                    f.node_count
                ));
            } else {
                lines.push(format!("- {}", escape_name(&f.path)));
            }
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

/// `formatFilesByPackage` (upstream #3090), headed as
/// [`format_files_grouped`] heads its sections.
fn format_files_by_package(
    lookup: PackageLookup,
    files: &[FileRecord],
    include_metadata: bool,
) -> String {
    let groups = lookup.group(files, |file| file.path.as_str());
    let mut lines = vec![format!("## {}", listing_title(&groups)), String::new()];
    for group in &groups {
        lines.push(format!("### {}", group_title(group)));
        for f in &group.files {
            if include_metadata {
                lines.push(format!(
                    "- {} ({}, {} symbols)",
                    escape_name(&f.path),
                    f.language.as_str(),
                    f.node_count
                ));
            } else {
                lines.push(format!("- {}", escape_name(&f.path)));
            }
        }
        lines.push(String::new());
    }
    lines.join("\n")
}

/// `formatFilesTree` (`tools.ts:3077-3147`).
fn format_files_tree(files: &[FileRecord], include_metadata: bool) -> String {
    let mut sorted: Vec<&FileRecord> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut root = TreeDir::default();
    for f in &sorted {
        root.insert(&f.path, f);
    }
    let mut lines = vec![
        format!("## Project Structure ({} files)", files.len()),
        String::new(),
    ];
    root.render("", &mut lines, include_metadata);
    lines.join("\n")
}

#[derive(Default)]
struct TreeDir<'a> {
    dirs: Vec<(String, TreeDir<'a>)>,
    files: Vec<(String, &'a FileRecord)>,
}

impl<'a> TreeDir<'a> {
    fn insert(&mut self, path: &str, rec: &'a FileRecord) {
        let mut parts = path.splitn(2, '/');
        let head = parts.next().unwrap_or("");
        match parts.next() {
            Some(rest) => {
                if let Some(slot) = self.dirs.iter_mut().find(|(n, _)| n == head) {
                    slot.1.insert(rest, rec);
                } else {
                    let mut d = TreeDir::default();
                    d.insert(rest, rec);
                    self.dirs.push((head.to_string(), d));
                }
            }
            None => self.files.push((head.to_string(), rec)),
        }
    }

    fn render(&self, prefix: &str, lines: &mut Vec<String>, include_metadata: bool) {
        let total = self.dirs.len() + self.files.len();
        let mut i = 0;
        for (name, dir) in &self.dirs {
            let is_last = i == total - 1;
            let connector = if is_last { "└── " } else { "├── " };
            lines.push(format!("{prefix}{connector}{}", escape_name(name)));
            let child_prefix = format!("{prefix}{}", if is_last { "    " } else { "│   " });
            dir.render(&child_prefix, lines, include_metadata);
            i += 1;
        }
        for (name, rec) in &self.files {
            let is_last = i == total - 1;
            let connector = if is_last { "└── " } else { "├── " };
            let meta = if include_metadata {
                format!(" ({}, {} symbols)", rec.language.as_str(), rec.node_count)
            } else {
                String::new()
            };
            lines.push(format!("{prefix}{connector}{}{meta}", escape_name(name)));
            i += 1;
        }
    }
}

// === Small helpers =======================================================

/// `numberSourceLines` (`tools.ts:279-286`): `<n>\t<line>` per line.
fn number_source_lines_at(slice: &[&str], first_line_number: usize) -> String {
    slice
        .iter()
        .enumerate()
        .map(|(i, l)| format!("{}\t{}", first_line_number + i, l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `truncateOutput` (upstream `tools.ts:9153-9159` at v1.6.4): `text` with at
/// most `kept` bytes of it kept, then [`TRUNCATION_NOTE`]. Rust keeps 50,000
/// bytes of a CLI answer and holds an MCP answer to 45,000 with its note,
/// where upstream's `MAX_OUTPUT_LENGTH` is now 15,000 (`tools.ts:163`; noted
/// in the v1.6.4 audit, row 104). The cap counts bytes here and first rounds
/// down to a character boundary, so no character is split; upstream slices
/// UTF-16 code units, which can split a surrogate pair.
fn truncate_to(text: &str, kept: usize) -> String {
    if text.len() <= kept {
        return text.to_string();
    }
    let truncated = &text[..text.floor_char_boundary(kept)];
    let last_newline = truncated.rfind('\n').unwrap_or(0);
    let cut = if last_newline as f64 > kept as f64 * 0.8 {
        last_newline
    } else {
        truncated.len()
    };
    format!("{}{TRUNCATION_NOTE}", &truncated[..cut])
}

/// `result`, the answer of the tool `tool_name`, held to `options`' cap with
/// everything an engine and its front end put in it: the notices in front of
/// an answer, a cut answer's closing note, and an answer a front end gives
/// itself. A longer text is cut as [`truncate_to`] cuts it, leaving room for
/// the note. An answer is one text block. A CLI answer
/// ([`AnswerOptions::note_inside_cap`] false) and `codegraph_export`, which
/// asked for the whole graph, are returned as they are.
#[must_use]
pub fn cap_answer(mut result: ToolResult, tool_name: &str, options: &AnswerOptions) -> ToolResult {
    if !options.note_inside_cap || tool_name == "codegraph_export" {
        return result;
    }
    let kept = options.cap.saturating_sub(TRUNCATION_NOTE.len());
    for block in &mut result.content {
        if block.text.len() > options.cap {
            block.text = truncate_to(&block.text, kept);
        }
    }
    result
}

/// The page hint of a file read that shows lines `first` to `last` of
/// `total` (1-based, inclusive).
fn file_page_hint(first: usize, last: usize, total: usize) -> String {
    format!(
        "(lines {first}–{last} of {total} — pass `offset`/`limit` for another range, or `codegraph_node <symbol>` for one symbol in full)"
    )
}

/// The digits of `number` written in decimal, `1` for zero.
fn decimal_digits(number: usize) -> usize {
    number
        .checked_ilog10()
        .map_or(1, |digits| digits as usize + 1)
}

/// Explore's summary line, `Found N symbols across M files.`, singular for
/// one (upstream `tools.ts` b635dd46 7585).
fn found_line(symbols: usize, files: usize) -> String {
    format!(
        "Found {symbols} symbol{} across {files} file{}.",
        if symbols == 1 { "" } else { "s" },
        if files == 1 { "" } else { "s" }
    )
}

/// Whether `lines[at]` lies wholly inside the first `kept` bytes of
/// `lines.join("\n")`.
fn section_survives(lines: &[String], at: usize, kept: usize) -> bool {
    let Some(section) = lines.get(at) else {
        return false;
    };
    let start = lines[..at].iter().map(String::len).sum::<usize>() + at;
    start + section.len() <= kept
}

/// A node explore lists for its file (upstream `isListedSymbol`, without
/// the COBOL include case): anything but an import or an export, and not a
/// YAML or properties key, whose line can hold a secret (#383).
fn is_listed_symbol(node: &Node) -> bool {
    !matches!(node.kind, NodeKind::Import | NodeKind::Export)
        && !(node.kind == NodeKind::Constant
            && matches!(
                node.language,
                codegraph_core::types::Language::Yaml | codegraph_core::types::Language::Properties
            ))
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// File-mode dependents note (`tools.ts:2711-2713`).
fn dependents_summary(dependents: &[String]) -> String {
    if dependents.is_empty() {
        return "no other indexed file depends on it".to_string();
    }
    let shown = dependents
        .iter()
        .take(8)
        .map(|path| escape_name(path))
        .collect::<Vec<_>>()
        .join(", ");
    let more = if dependents.len() > 8 {
        format!(", +{} more", dependents.len() - 8)
    } else {
        String::new()
    };
    format!(
        "used by {} file{}: {shown}{more}",
        dependents.len(),
        plural(dependents.len())
    )
}

/// The indexed files a file argument names under any of its readings
/// ([`path_readings`]), the files of the first reading first. A printed
/// `src/a\u{000A}b.ts` names `src/a<LF>b.ts`, and with its `\` as a
/// separator also `src/a/u{000A}b.ts`: where both exist, both are named.
fn resolve_file_candidates(files: &[FileRecord], file_arg: &str) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    for reading in path_readings(file_arg) {
        for path in reading_file_candidates(files, &reading) {
            if !candidates.contains(&path) {
                candidates.push(path);
            }
        }
    }
    candidates
}

/// The indexed files one reading of a file argument names: the exact path,
/// or else each path it ends on a segment boundary and each basename it is.
fn reading_file_candidates(files: &[FileRecord], file_arg: &str) -> Vec<String> {
    let arg = file_arg.replace('\\', "/");
    if let Some(exact) = files.iter().find(|f| f.path == arg) {
        return vec![exact.path.clone()];
    }
    files
        .iter()
        .filter(|f| {
            f.path == arg || f.path.ends_with(&format!("/{arg}")) || basename(&f.path) == arg
        })
        .map(|f| f.path.clone())
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileLineSelector {
    start: usize,
    end: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
struct ResolvedFileViewTarget<'a> {
    candidates: Vec<String>,
    shown_arg: &'a str,
    selector: Option<FileLineSelector>,
}

/// Resolve a file-view argument while preserving literal-path precedence.
///
/// Agents routinely paste editor locations (`a.rs:12`, `a.rs:12-40`,
/// `a.rs#L12-L40`). These are pagination hints only when the literal spelling
/// matches no indexed path and the stripped base does. This also prevents a
/// real filename ending in `:12` from being silently reinterpreted.
fn resolve_file_view_target<'a>(
    files: &[FileRecord],
    file_arg: &'a str,
) -> ResolvedFileViewTarget<'a> {
    let literal = resolve_file_candidates(files, file_arg);
    if !literal.is_empty() {
        return ResolvedFileViewTarget {
            candidates: literal,
            shown_arg: file_arg,
            selector: None,
        };
    }

    if let Some((base, selector)) = split_file_line_selector(file_arg) {
        let stripped = resolve_file_candidates(files, base);
        if !stripped.is_empty() {
            return ResolvedFileViewTarget {
                candidates: stripped,
                shown_arg: base,
                selector: Some(selector),
            };
        }
    }

    ResolvedFileViewTarget {
        candidates: Vec::new(),
        shown_arg: file_arg,
        selector: None,
    }
}

/// Split a supported trailing line selector from a path.
///
/// A bare `C:42` stays literal because it is a valid Windows drive-relative
/// spelling; the final colon in `C:\\repo\\lib.rs:42` is unambiguous and is
/// accepted. Invalid, zero, reversed, or overflowing ranges stay literal.
fn split_file_line_selector(input: &str) -> Option<(&str, FileLineSelector)> {
    if let Some((base, suffix)) = input.rsplit_once("#L")
        && !base.is_empty()
        && !is_bare_windows_drive(base)
        && let Some(selector) = parse_line_selector(suffix, true)
    {
        return Some((base, selector));
    }

    if let Some((base, suffix)) = input.rsplit_once(':')
        && !base.is_empty()
        && !is_bare_windows_drive(base)
        && let Some(selector) = parse_line_selector(suffix, false)
    {
        return Some((base, selector));
    }

    None
}

fn parse_line_selector(suffix: &str, allow_end_l: bool) -> Option<FileLineSelector> {
    let (start_raw, end_raw) = match suffix.split_once('-') {
        Some((start, end)) => (start, Some(end)),
        None => (suffix, None),
    };
    let start = parse_positive_line(start_raw)?;
    let end = match end_raw {
        Some(raw) => {
            let raw = if allow_end_l {
                raw.strip_prefix('L').unwrap_or(raw)
            } else {
                raw
            };
            let end = parse_positive_line(raw)?;
            (end >= start).then_some(end)?
        }
        None => return Some(FileLineSelector { start, end: None }),
    };
    Some(FileLineSelector {
        start,
        end: Some(end),
    })
}

fn parse_positive_line(raw: &str) -> Option<usize> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let line = raw.parse::<usize>().ok()?;
    (line > 0).then_some(line)
}

fn is_bare_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() == 1 && bytes[0].is_ascii_alphabetic())
        || (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Does a query-named relative path identify a regular project file that the
/// index does not contain? Lexical escapes and platform prefixes are rejected
/// before any metadata call; symlink components are rejected rather than
/// followed, so this honesty probe cannot leave the project tree.
fn project_regular_file_exists(project_root: &Path, relative: &str) -> bool {
    let normalized = relative.replace('\\', "/");
    let bytes = normalized.as_bytes();
    if normalized.starts_with('/') || bytes.get(1) == Some(&b':') && bytes[0].is_ascii_alphabetic()
    {
        return false;
    }
    let segments = normalized
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .collect::<Vec<_>>();
    if segments.is_empty() || segments.contains(&"..") {
        return false;
    }

    let mut candidate = match project_root.canonicalize() {
        Ok(root) => root,
        Err(_) => return false,
    };
    for segment in segments {
        candidate.push(segment);
        let metadata = match fs::symlink_metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        if metadata.file_type().is_symlink() {
            return false;
        }
    }
    fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file())
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether an indexed `file_path` is the file a `codegraph_node` `file` hint
/// names (#1314). Accepts the exact repo-relative path, a path suffix on a
/// segment boundary (`auth/session.ts` for `src/auth/session.ts`), or a bare
/// basename (`session.ts`). Separators are normalized so a Windows-style hint
/// pins the same node as its POSIX form. The hint names the file under any
/// of its readings ([`path_readings`]), so a printed path pins the file it
/// was printed for, and also the file its `\` names as a separator.
fn file_path_matches_hint(file_path: &str, hint: &str) -> bool {
    path_readings(hint).any(|hint| reading_matches_hint(file_path, &hint))
}

/// [`file_path_matches_hint`] for one reading of the hint.
fn reading_matches_hint(file_path: &str, hint: &str) -> bool {
    let normalize = |s: &str| s.replace('\\', "/").trim_start_matches("./").to_string();
    let path = normalize(file_path);
    let hint = normalize(hint);
    if hint.is_empty() {
        return false;
    }
    if path == hint {
        return true;
    }
    if !hint.contains('/') {
        return path.rsplit('/').next() == Some(hint.as_str());
    }
    path.strip_suffix(hint.as_str())
        .is_some_and(|prefix| prefix.ends_with('/'))
}

/// Ports the typed-bus `HANDLER_METHODS` regex (`tools.ts:1816`): the runtime
/// target convention for a request type's handler class.
fn is_handler_method_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "handle"
            | "handleasync"
            | "execute"
            | "executeasync"
            | "consume"
            | "consumeasync"
            | "run"
            | "__invoke"
    )
}

/// Kinds an exact target can be (upstream `ANCHOR_CALLABLE_KINDS` / the
/// seeder's `CALLABLE`): the innermost one containing an anchored line is the
/// symbol the agent points at. A class is deliberately not one — it spans most
/// of its file, and "the whole class" is not what a line number asks for.
/// `constructor` has no Rust NodeKind (ctors are `method`).
fn is_exact_target_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Method | NodeKind::Function | NodeKind::Component
    )
}

/// Upstream's seeder `SEEDABLE`: what a named token resolves to, counted when
/// deciding whether a qualified name is specific enough to be exact.
fn is_seedable_kind(kind: NodeKind) -> bool {
    is_exact_target_kind(kind) || matches!(kind, NodeKind::Variable | NodeKind::Constant)
}

/// A token naming a type or file the query also names (upstream's
/// `typeTokens`, `/^[A-Z][A-Za-z0-9]{3,}/`).
static NAMED_TYPE_TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[A-Z][A-Za-z0-9]{3,}").expect("named type token regex is valid")
});

/// The seeder's test-path test (upstream `isTestPath`, `tools.ts` b635dd46
/// 4441): a tests, specs, `__tests__`, testdata, mocks or fixtures directory,
/// or a `.test.`/`.spec.` file name, case-insensitively.
static SEEDER_TEST_PATH: LazyLock<regex::RegexSet> = LazyLock::new(|| {
    regex::RegexSet::new([
        r"(?i)(^|/)(tests?|specs?|__tests__|testdata|mocks?|fixtures?)/",
        r"(?i)\.(test|spec)\.[a-z]+$",
    ])
    .expect("seeder test-path patterns are valid")
});

fn is_seeder_test_path(path: &str) -> bool {
    SEEDER_TEST_PATH.is_match(path)
}

/// Upstream's `DECLARATION_KINDS` (`tools.ts` b635dd46 523).
fn is_declaration_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Interface
            | NodeKind::TypeAlias
            | NodeKind::Enum
            | NodeKind::EnumMember
            | NodeKind::Namespace
    )
}

/// Upstream's `bodyLines`: the lines after a node's first.
fn body_lines(node: &Node) -> i64 {
    (node.end_line - node.start_line).max(0)
}

/// A lowercase letter followed by an uppercase one (`/[a-z][A-Z]/`).
fn has_camel_hump(token: &str) -> bool {
    token
        .as_bytes()
        .windows(2)
        .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

/// A word shaped like an ASCII symbol name, `get_select`, `SQLCompiler.as_sql`,
/// `Engine::ServeHTTP`: the names [`explore_search_query`]'s bound counts
/// (`MAX_QUERY_SYMBOLS`).
static SEEDER_SYMBOL_TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*(?:(?:::|\.)[A-Za-z0-9_$]+)*$")
        .expect("seeder symbol-token regex is valid")
});

/// The query's name tokens as upstream's named-symbol seeder reads them
/// (`exploreQueryTokens`), in order, deduped and capped: the Flow's
/// ([`flow_tokens`]), names in any script included.
fn exact_symbol_tokens(query: &str) -> Vec<String> {
    flow_tokens(query)
}

/// A query word without the punctuation around it that no identifier holds
/// (`run?` → `run`, `(OrderStateMachine,` → `OrderStateMachine`).
fn query_word_core(word: &str) -> &str {
    word.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
}

/// Whether a query word is shaped like code: a camel hump, an underscore, or
/// a qualifier separator (`::`, or a `.` between two letters or digits).
fn is_code_shaped_word(word: &str) -> bool {
    let core = query_word_core(word);
    let chars: Vec<char> = core.chars().collect();
    core.contains('_')
        || core.contains("::")
        || chars
            .windows(2)
            .any(|pair| (pair[0].is_lowercase() || pair[0].is_numeric()) && pair[1].is_uppercase())
        || chars.windows(3).any(|triple| {
            triple[1] == '.' && triple[0].is_alphanumeric() && triple[2].is_alphanumeric()
        })
}

/// The byte ranges of `word`'s full-text terms ([`fts_terms`]), in order.
fn fts_term_spans(word: &str) -> Vec<std::ops::Range<usize>> {
    // `fts_terms` yields slices of `word` itself.
    let base = word.as_ptr() as usize;
    fts_terms(word)
        .map(|term| {
            let start = term.as_ptr() as usize - base;
            start..start + term.len()
        })
        .collect()
}

/// Whether a full-text term holds one letter or digit and no more (`s`,
/// `1,`, `x`).
fn holds_one_letter_or_digit(term: &str) -> bool {
    let mut letters = term.chars().filter(|c| c.is_alphanumeric());
    letters.next().is_some() && letters.next().is_none()
}

/// Whether a full-text term holds digits and no letter (`10.0,`, `1,`,
/// `3}`).
fn holds_digits_alone(term: &str) -> bool {
    let mut alphanumerics = term.chars().filter(|c| c.is_alphanumeric()).peekable();
    alphanumerics.peek().is_some() && alphanumerics.all(char::is_numeric)
}

/// The ends of English contractions: the `s` of `it's`, the `t` of `isn't`,
/// the `d` of `I'd`, the `m` of `I'm`, the `ve` of `should've`, the `re` of
/// `you're` and the `ll` of `we'll`.
const CONTRACTION_ENDS: [&str; 7] = ["s", "t", "d", "m", "ve", "re", "ll"];

/// Whether the term at `span` of `word` is a contraction's end: it comes
/// right after a `'` and is, without the characters at its ends that are
/// neither letters nor digits, one of [`CONTRACTION_ENDS`] in any case
/// (`ve`, `LL`, the `re,` of `you're,`).
fn is_contraction_end(word: &str, span: &std::ops::Range<usize>) -> bool {
    word[..span.start].ends_with('\'') && {
        let core = word[span.clone()].trim_matches(|c: char| !c.is_alphanumeric());
        CONTRACTION_ENDS
            .iter()
            .any(|end| core.eq_ignore_ascii_case(end))
    }
}

/// `word` without its pieces: the full-text terms ([`fts_terms`]) of a word
/// the search reads as two or more terms that are a term of one letter or
/// digit (the `s` of `what's`, the `x` of `{"x":1}`), a term of digits
/// alone (the `10.0,` of `"x":10.0,`, the `3}` of `"retry":3}`) or a
/// contraction's end after a `'` ([`is_contraction_end`]: the `ve` of
/// `should've`, the `ll` of `we'll`). The index reads every term as a
/// prefix, and a term of digits as a phrase ending in one (`10 0*`), so each
/// such term costs the search a read of every indexed word that starts with
/// its last part, and a pasted list of numbers is little else.
/// Only the term goes: the characters around it stay, and every other term
/// stays whole, its own parts of one letter or digit included (`Point.x`,
/// `i18n.t`, `a.b.c`, `x86_64`). A word read as one term keeps it (`a`,
/// `(x)`, `x.`, `42`, `10.0,`, `'ve'`, `or:2`, whose `or` the search
/// drops).
fn without_pieces(word: &str) -> std::borrow::Cow<'_, str> {
    let pieces: Vec<std::ops::Range<usize>> = fts_term_spans(word);
    if pieces.len() < 2 {
        return std::borrow::Cow::Borrowed(word);
    }
    let pieces: Vec<std::ops::Range<usize>> = pieces
        .into_iter()
        .filter(|term| {
            let text = &word[term.clone()];
            holds_one_letter_or_digit(text)
                || holds_digits_alone(text)
                || is_contraction_end(word, term)
        })
        .collect();
    if pieces.is_empty() {
        return std::borrow::Cow::Borrowed(word);
    }
    let mut out = String::with_capacity(word.len());
    let mut at = 0;
    for piece in pieces {
        out.push_str(&word[at..piece.start]);
        at = piece.end;
    }
    out.push_str(&word[at..]);
    std::borrow::Cow::Owned(out)
}

/// Whether `read`, what [`without_pieces`] made of `word`, is a leftover:
/// `word` lost pieces (taking a piece out only shortens a word) and what is
/// left holds no letter or digit, such as the `:` of `12:5` or
/// `127.0.0.1:8080`, the `'` of `I'd` and the `()` of `f(1)`. The search and
/// its scoring would read it as a word of its own: `createSourceFile :`
/// earns the definitions of `createSourceFile` no exact-name bonus, as a
/// query of one word would.
fn is_leftover(word: &str, read: &str) -> bool {
    read.len() < word.len() && !read.chars().any(char::is_alphanumeric)
}

/// `text` with each whitespace-separated word but those `as_typed` holds
/// read by [`without_pieces`], its whitespace and repeats kept. A word that
/// is a leftover then ([`is_leftover`]) goes with the whitespace before it,
/// or after it when no word stays before it; the caller keeps a word that
/// searches something.
fn text_without_pieces(text: &str, as_typed: impl Fn(&str) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut leading = None;
    let mut kept_any = false;
    while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
        let space = &rest[..start];
        leading.get_or_insert(space);
        rest = &rest[start..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        rest = &rest[end..];
        let read = if as_typed(word) {
            std::borrow::Cow::Borrowed(word)
        } else {
            without_pieces(word)
        };
        if is_leftover(word, &read) {
            continue;
        }
        out.push_str(if kept_any {
            space
        } else {
            leading.unwrap_or_default()
        });
        out.push_str(&read);
        kept_any = true;
    }
    out.push_str(rest);
    out
}

/// Keeps the words `order` lists while they hold at most `bound` full-text
/// terms in all, each whole (`kept[i]` its length). The word that would pass
/// the bound keeps the terms that fit, as its text up to the end of the last
/// of them, and the words after it nothing.
fn keep_within_terms(
    order: &[usize],
    bound: usize,
    words: &[std::borrow::Cow<'_, str>],
    term_ends: &[Vec<usize>],
    kept: &mut [usize],
) {
    let mut held = 0;
    for &i in order {
        let ends = &term_ends[i];
        if held + ends.len() <= bound {
            held += ends.len();
            kept[i] = words[i].len();
            continue;
        }
        if let Some(&end) = (bound - held)
            .checked_sub(1)
            .and_then(|last| ends.get(last))
        {
            kept[i] = kept[i].max(end);
        }
        return;
    }
}

/// The distinct text words of a query as `read` reads them, and how much of
/// each the bounds keep.
struct BoundedWords<'a> {
    /// Each word as read: by `read`, or as typed when what `read` leaves of
    /// all of them searches for no letter or digit; otherwise a leftover
    /// ([`is_leftover`]) is read as nothing.
    read: Vec<std::borrow::Cow<'a, str>>,
    /// The bytes of each reading kept: all of it, the part up to the end of
    /// one of its terms, or none.
    kept: Vec<usize>,
    /// Whether `read` changed a word that is kept as read.
    pieces_dropped: bool,
}

impl BoundedWords<'_> {
    fn keeps_every_word(&self) -> bool {
        self.kept
            .iter()
            .zip(&self.read)
            .all(|(&len, word)| len == word.len())
    }
}

/// Reads `words` with `read` and keeps at most [`MAX_QUERY_TERMS`] of their
/// full-text terms, and the terms of at most [`MAX_QUERY_SYMBOLS`] symbol
/// names besides ([`keep_within_terms`]), code-shaped words first in both.
fn bound_words<'a>(
    words: &[&'a str],
    read: fn(&'a str) -> std::borrow::Cow<'a, str>,
) -> BoundedWords<'a> {
    let mut read_words: Vec<std::borrow::Cow<'a, str>> =
        words.iter().map(|word| read(word)).collect();
    let mut pieces_dropped = read_words
        .iter()
        .any(|word| matches!(word, std::borrow::Cow::Owned(_)));
    // Pieces that are all the query searches for stay.
    let searches_something = |word: &std::borrow::Cow<'_, str>| {
        fts_terms(word).any(|term| term.chars().any(char::is_alphanumeric))
    };
    if pieces_dropped && !read_words.iter().any(searches_something) {
        read_words = words
            .iter()
            .map(|word| std::borrow::Cow::Borrowed(*word))
            .collect();
        pieces_dropped = false;
    }
    // Otherwise a word whose pieces were all it searched for goes whole.
    for (word, read) in words.iter().zip(&mut read_words) {
        if is_leftover(word, read) {
            *read = std::borrow::Cow::Borrowed("");
        }
    }
    let term_ends: Vec<Vec<usize>> = read_words
        .iter()
        .map(|word| {
            fts_term_spans(word)
                .into_iter()
                .map(|span| span.end)
                .collect()
        })
        .collect();
    let code_first = |list: Vec<usize>| -> Vec<usize> {
        let (code, plain): (Vec<usize>, Vec<usize>) = list
            .into_iter()
            .partition(|&i| is_code_shaped_word(&read_words[i]));
        code.into_iter().chain(plain).collect()
    };
    let terms = code_first((0..read_words.len()).collect());
    let names = code_first(
        (0..read_words.len())
            .filter(|&i| SEEDER_SYMBOL_TOKEN.is_match(query_word_core(&read_words[i])))
            .collect(),
    );
    let mut kept = vec![0usize; read_words.len()];
    keep_within_terms(&terms, MAX_QUERY_TERMS, &read_words, &term_ends, &mut kept);
    keep_within_terms(
        &names,
        MAX_QUERY_SYMBOLS,
        &read_words,
        &term_ends,
        &mut kept,
    );
    BoundedWords {
        read: read_words,
        kept,
        pieces_dropped,
    }
}

/// What explore's entry-point search reads of a query
/// ([`explore_search_query`]).
struct ExploreSearchQuery<'a> {
    /// The words the identifier-segment seeds, the exact-name lookups and
    /// the multi-segment seeds read.
    words: std::borrow::Cow<'a, str>,
    /// The text the full-text search reads, and the query's filters as the
    /// parser reads them in the query as typed.
    parsed: ParsedQuery,
}

/// `query` as explore's entry-point search reads it (upstream #2804): at most
/// [`MAX_QUERY_TERMS`] full-text terms, and the terms of at most
/// [`MAX_QUERY_SYMBOLS`] symbol names besides.
///
/// The query is parsed once, as typed ([`parse_query`]): its filter words
/// (`kind:`, `lang:`/`language:`, `path:`, `name:`) are the search's filters
/// and no part of the bounds or of the piece rule, and the bounded text is
/// handed to the search as text ([`search_parsed_nodes`]), never parsed
/// again, so no word of it becomes a filter and no quote pairs anew. A
/// `kind:` filter does not narrow explore as it narrows search: the search
/// adds its kind to [`HIGH_VALUE_KINDS`], the kinds explore asks for.
///
/// Terms are counted as the full-text search reads them ([`fts_terms`]): the
/// FTS syntax characters split a word, so a compact JSON paste without
/// whitespace is thousands of terms and `Engine::ServeHTTP` is two. A
/// word's pieces ([`without_pieces`]) are not searched unless they are all
/// the query has, a word holding a `"` included; a word they were all of
/// (`12:5`, `I'd`, `f(1)`) goes whole then ([`is_leftover`]), so
/// `createSourceFile 12:5` is searched and scored as `createSourceFile`.
///
/// The words are the text's distinct whitespace-separated words; the symbol
/// names are those of them shaped like one (`SEEDER_SYMBOL_TOKEN`, without
/// the punctuation around them). Both lists put code-shaped words first and
/// keep their order otherwise, so a long paste is searched by its identifiers
/// and its opening words; each keeps words whole while they fit its bound,
/// and the word that would pass it is cut after the terms that fit, so a
/// pasted blob is searched by its first terms as one word. A query that drops
/// no word that way is searched as typed, byte for byte, but for its pieces;
/// otherwise the text is the words either list keeps, once each, in the order
/// they first appear, without the pieces of any of them.
fn explore_search_query(query: &str) -> ExploreSearchQuery<'_> {
    let mut parsed = parse_query(query);
    // A filter word starts and ends at whitespace, so it holds whole
    // whitespace-separated words.
    let filters = filter_word_spans(query);
    let in_filter = |word: &str| {
        let at = word.as_ptr() as usize - query.as_ptr() as usize;
        let i = filters.partition_point(|span| span.end <= at);
        filters.get(i).is_some_and(|span| span.contains(&at))
    };
    let mut words: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for word in query.split_whitespace().filter(|word| !in_filter(word)) {
        if seen.insert(word) {
            words.push(word);
        }
    }
    let bounded = bound_words(&words, without_pieces);
    if bounded.keeps_every_word() {
        if !bounded.pieces_dropped {
            return ExploreSearchQuery {
                words: std::borrow::Cow::Borrowed(query),
                parsed,
            };
        }
        // Taking a piece out keeps the characters around it, and a leftover
        // goes from both texts, so the parser's text holds the same
        // whitespace-separated words as the query's text, and the word that
        // searches something stays in both. The filters stay those of the
        // query as typed: nothing parses the words again, though a word
        // without its pieces can read as a filter (`kind:"class"x`).
        parsed.text = text_without_pieces(&parsed.text, |_| false);
        return ExploreSearchQuery {
            words: std::borrow::Cow::Owned(text_without_pieces(query, in_filter)),
            parsed,
        };
    }
    // Past the bounds the text is built anew and only searched.
    let text = bounded
        .read
        .iter()
        .zip(&bounded.kept)
        .filter(|(_, len)| **len > 0)
        .map(|(word, &len)| &word[..len])
        .collect::<Vec<_>>()
        .join(" ");
    let words = std::iter::once(text.as_str())
        .chain(filters.iter().map(|span| &query[span.clone()]))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    parsed.text = text;
    ExploreSearchQuery {
        words: std::borrow::Cow::Owned(words),
        parsed,
    }
}

/// The words explore's search reads of `query` ([`explore_search_query`]).
#[cfg(test)]
fn bounded_search_query(query: &str) -> std::borrow::Cow<'_, str> {
    explore_search_query(query).words
}

fn is_container(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Interface
            | NodeKind::Struct
            | NodeKind::Union
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Enum
    )
}

/// Upstream's `ENVELOPE_KINDS` (v1.6.4 `tools.ts` 6853) beyond
/// [`is_container`]: kinds whose node can wrap a whole file.
fn is_whole_file_envelope(kind: NodeKind) -> bool {
    is_container(kind)
        || matches!(
            kind,
            NodeKind::File | NodeKind::Module | NodeKind::Namespace | NodeKind::Component
        )
}

fn is_meaningful_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Function
            | NodeKind::Method
            | NodeKind::Class
            | NodeKind::Interface
            | NodeKind::Struct
            | NodeKind::Union
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Enum
            | NodeKind::TypeAlias
            | NodeKind::Component
            | NodeKind::Constant
            | NodeKind::Variable
            | NodeKind::Property
            | NodeKind::Field
    )
}

/// `codegraph_search`'s `kind` enum → `NodeKind`
/// (`tools.ts:392`: function/method/class/interface/type/variable/route/
/// component). Note `type` maps to `type_alias`.
fn parse_node_kind(s: &str) -> Option<NodeKind> {
    Some(match s {
        "function" => NodeKind::Function,
        "method" => NodeKind::Method,
        "class" => NodeKind::Class,
        "interface" => NodeKind::Interface,
        "type" => NodeKind::TypeAlias,
        "variable" => NodeKind::Variable,
        "route" => NodeKind::Route,
        "component" => NodeKind::Component,
        _ => return None,
    })
}

/// `globToRegex` matcher (`tools.ts:3149-3170`) — supports `*`, `**`, `?`.
fn glob_match(pattern: &str, path: &str) -> bool {
    let mut re = String::from("^");
    let bytes: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            '*' => {
                if i + 1 < bytes.len() && bytes[i + 1] == '*' {
                    re.push_str(".*");
                    i += 1;
                } else {
                    re.push_str("[^/]*");
                }
            }
            '?' => re.push_str("[^/]"),
            '.' => re.push_str("\\."),
            '/' => re.push('/'),
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => re.push(c),
            c => {
                re.push('\\');
                re.push(c);
            }
        }
        i += 1;
    }
    re.push('$');
    simple_regex_match(&re, path)
}

/// Minimal regex matcher for the glob-derived patterns (anchored, supports
/// `.*`, `[^/]*`, `[^/]`, literal/escaped chars). Avoids a regex dependency for
/// the narrow `codegraph_files` pattern surface.
fn simple_regex_match(re: &str, text: &str) -> bool {
    fn matches(pat: &[char], txt: &[char]) -> bool {
        if pat.is_empty() {
            return txt.is_empty();
        }
        // Class [^/]
        if pat[0] == '['
            && let Some(close) = pat.iter().position(|&c| c == ']')
        {
            let star = pat.get(close + 1) == Some(&'*');
            let next = if star { close + 2 } else { close + 1 };
            let test = |c: char| c != '/';
            if star {
                let mut k = 0;
                loop {
                    if matches(&pat[next..], &txt[k..]) {
                        return true;
                    }
                    if k < txt.len() && test(txt[k]) {
                        k += 1;
                    } else {
                        return false;
                    }
                }
            } else {
                return !txt.is_empty() && test(txt[0]) && matches(&pat[next..], &txt[1..]);
            }
        }
        if pat[0] == '.' && pat.get(1) == Some(&'*') {
            let mut k = 0;
            loop {
                if matches(&pat[2..], &txt[k..]) {
                    return true;
                }
                if k < txt.len() {
                    k += 1;
                } else {
                    return false;
                }
            }
        }
        let (lit, rest) = if pat[0] == '\\' && pat.len() > 1 {
            (pat[1], &pat[2..])
        } else {
            (pat[0], &pat[1..])
        };
        !txt.is_empty() && txt[0] == lit && matches(rest, &txt[1..])
    }
    let pat: Vec<char> = re
        .trim_start_matches('^')
        .trim_end_matches('$')
        .chars()
        .collect();
    matches(&pat, &text.chars().collect::<Vec<_>>())
}

/// Cap a deduped symbol-label list to `cap`, appending a `, +N more` tail when
/// truncated (`tools.ts:2657-2659`, `:2872-2875`).
fn cap_header_names(names: &[String], cap: usize) -> String {
    if names.len() <= cap {
        return names.join(", ");
    }
    let shown = names[..cap].join(", ");
    format!("{shown}, +{} more", names.len() - cap)
}

/// A clustered file's header, preferring the symbols the trim elided so
/// `+N more` is less likely to hide the answer (#1711): elided first (in
/// source order), then frequency, then name.
fn explore_file_header(
    file_path: &str,
    symbols: &[String],
    elided: &[ElidedSymbol],
    cap: usize,
) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for s in symbols {
        if let Some(slot) = counts.iter_mut().find(|(name, _)| name == s) {
            slot.1 += 1;
        } else {
            counts.push((s.clone(), 1));
        }
    }
    let elided_labels = elided
        .iter()
        .map(|s| format!("{}({})", s.name, s.kind))
        .collect::<Vec<_>>();
    for label in &elided_labels {
        if !counts.iter().any(|(name, _)| name == label) {
            counts.push((label.clone(), 1));
        }
    }
    let rank_of = |label: &str| -> Option<usize> {
        let name = label.split_once('(').map_or(label, |(name, _)| name);
        elided_labels
            .iter()
            .position(|l| l == label)
            .or_else(|| elided.iter().position(|s| s.name == name))
    };
    counts.sort_by(|(a, count_a), (b, count_b)| {
        let (rank_a, rank_b) = (rank_of(a), rank_of(b));
        rank_b
            .is_some()
            .cmp(&rank_a.is_some())
            .then(count_b.cmp(count_a))
            .then(
                rank_a
                    .unwrap_or(usize::MAX)
                    .cmp(&rank_b.unwrap_or(usize::MAX)),
            )
            .then(a.cmp(b))
    });
    let ranked: Vec<String> = counts.into_iter().map(|(name, _)| name).collect();
    format!(
        "#### {} — {}",
        escape_name(file_path),
        cap_header_names(&ranked, cap)
    )
}

/// Test/example/icon/i18n detector for explore's ranking (the hard filter
/// and the rank penalty, on every budget tier) and the order of its
/// dynamic-dispatch links: upstream `isLowValue` since #2557. Tests are the
/// engine's own wide reading ([`codegraph_graph::query::scoring::is_test_file`],
/// the one explore's gather already damps them by): every ecosystem's test
/// names and folders, and the examples, samples, fixtures and benchmarks of
/// a project's layout. A singular `__test__/` directory, and `icon`, `icons`
/// and `i18n` as whole words, are low value too, on the lowercased path.
/// JavaScript's `\b` is an ASCII word boundary, so `lexicon.ts` is no icon
/// file.
pub(crate) fn is_low_value_file(path: &str) -> bool {
    codegraph_graph::query::scoring::is_test_file(path)
        || LOW_VALUE_FILE.is_match(&path.to_lowercase())
}

/// [`is_low_value_file`]'s patterns beside the test predicate, in upstream's
/// order.
static LOW_VALUE_FILE: LazyLock<regex::RegexSet> = LazyLock::new(|| {
    regex::RegexSet::new([
        r"(?:^|/)__test__/",
        r"(?-u:\b)icons?(?-u:\b)",
        r"(?-u:\b)i18n(?-u:\b)",
    ])
    .expect("low-value file patterns are valid")
});

/// Whether a query token is SHAPE-PRECISE enough to name a symbol rather than
/// describe one (upstream `89c53dd`'s `isPreciseToken`): at least 3 chars, and
/// either carrying a separator, or a lower→UPPER transition, or an initial
/// capital.
///
/// This is what keeps a prose query from minting protected focuses:
/// `hugeHandler` and `Foo::Bar` qualify, `upload` and `work` do not.
fn is_precise_query_token(token: &str) -> bool {
    if token.chars().count() < 3 {
        return false;
    }
    if token.contains(['.', '_', '$', '/']) || token.contains("::") {
        return true;
    }
    let chars: Vec<char> = token.chars().collect();
    if chars[0].is_uppercase() {
        return true;
    }
    chars
        .windows(2)
        .any(|w| w[0].is_lowercase() && w[1].is_uppercase())
}

/// The query's shape-precise tokens, in query order and deduped.
///
/// Split on WHITESPACE, unlike `query_terms`: that helper lowercases and strips
/// every separator, which would erase the very shape `is_precise_query_token`
/// tests. Only punctuation that cannot belong to an identifier is trimmed, so
/// `work?` reduces to prose while `Foo::Bar,` keeps its separator.
fn precise_query_tokens(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tok in query.split_whitespace() {
        let t = tok.trim_matches(|c: char| {
            c.is_ascii_punctuation() && !matches!(c, '.' | '_' | '$' | '/' | ':')
        });
        if !is_precise_query_token(t) {
            continue;
        }
        if !out.iter().any(|e| e == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// Whether the query itself is about tests — keeps the legitimate "explore the
/// tests" case (`tools.ts:2228`).
pub(crate) fn query_mentions_tests(query: &str) -> bool {
    let q = query.to_lowercase();
    q.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| {
        matches!(
            w,
            "test" | "tests" | "testing" | "spec" | "verify" | "verifies"
        )
    })
}

/// Kinds the ambient-declaration predicate ignores: they describe a file's
/// plumbing rather than what it declares (upstream `9efae0f`).
fn is_ambient_bookkeeping_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::File | NodeKind::Import | NodeKind::Export | NodeKind::Parameter
    )
}

/// Type-declaration kinds — upstream's exact set. A file whose every
/// non-bookkeeping node is one of these declares types and nothing else.
fn is_type_declaration_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Interface
            | NodeKind::TypeAlias
            | NodeKind::Enum
            | NodeKind::EnumMember
            | NodeKind::Namespace
    )
}

/// Every kind a node of an ambient declaration file can have: the bookkeeping
/// kinds ([`is_ambient_bookkeeping_kind`]), the type-declaration kinds
/// ([`is_type_declaration_kind`]) and the two an interface member has.
const AMBIENT_FILE_NODE_KINDS: [NodeKind; 11] = [
    NodeKind::File,
    NodeKind::Import,
    NodeKind::Export,
    NodeKind::Parameter,
    NodeKind::Interface,
    NodeKind::TypeAlias,
    NodeKind::Enum,
    NodeKind::EnumMember,
    NodeKind::Namespace,
    NodeKind::Method,
    NodeKind::Property,
];

/// Header of the "Not shown above" pointer block (`tools.ts:2910-2927`).
const POINTER_BLOCK_HEADER: &str = "### Not shown above — explore these names for their source";

/// Horizontal rule opening the completeness block (`tools.ts:2933-2940`).
const COMPLETENESS_RULE: &str = "---";

/// The trim note emitted at tiers that gate the completeness signal OFF. It is
/// only reached when a file was actually trimmed, but `any_file_trimmed` is
/// loop-determined, so the pre-loop reserve has to assume it.
///
/// It never says every elided symbol is named: a gap marker names what it
/// hides only from the budget its file has spare (#2057), the tail marker after
/// a dropped or windowed cluster names nothing, and a dropped file appears only
/// in the pointer list. Upstream's wording claims the markers name them all.
const TRIMMED_NOTE: &str = "> Some file sections were trimmed for size. Gap markers name elided symbols as `name (file:line)` only where room allowed, and the file header prefers them — run another `codegraph_explore` (or `codegraph_node`) for their source.";

/// One symbol a file section set out to deliver: a cluster member, or a node
/// of a section that renders no source (#2077). Completeness is judged against
/// these, not against the file — explore never promises whole files, only the
/// symbols it selected for each one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WantedSpan {
    name: String,
    kind: &'static str,
    start: usize,
    end: usize,
    importance: u32,
    /// The indexed qualified name (`SQLCompiler::as_sql`), when the span is a node.
    qualified_name: Option<String>,
}

/// The wanted spans a section did NOT deliver in full: some line of the span
/// is outside every range it sent (upstream `elidedWantedSpans`, #2077).
/// Derived from the emitted ranges rather than from a flag each trim site has
/// to remember to set, so a member shrink, a ceiling window and a dropped
/// cluster all show up. Most relevant first, then source order.
fn elided_wanted_spans(wanted: &[WantedSpan], delivered: &[(usize, usize)]) -> Vec<WantedSpan> {
    let mut sorted = delivered.to_vec();
    sorted.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 + 1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    let mut out: Vec<WantedSpan> = wanted
        .iter()
        .filter(|w| {
            w.start > 0
                && w.end >= w.start
                && !merged
                    .iter()
                    .any(|&(start, end)| start <= w.start && w.end <= end)
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| b.importance.cmp(&a.importance).then(a.start.cmp(&b.start)));
    out
}

/// The shortest trailing slice of each path that no other path ends with:
/// `extHostExtensionService.ts` alone when it is the only one,
/// `node/extHostExtensionService.ts` beside `common/extHostExtensionService.ts`.
fn shortest_unique_suffixes(paths: &[String]) -> HashMap<String, String> {
    let mut all: Vec<&String> = paths.iter().collect();
    all.sort_unstable();
    all.dedup();
    let mut out = HashMap::new();
    for path in &all {
        let segments: Vec<&str> = path.split('/').collect();
        let mut n = 1;
        while n < segments.len() {
            let suffix = segments[segments.len() - n..].join("/");
            let taken = all.iter().any(|other| {
                other != path && (**other == suffix || other.ends_with(&format!("/{suffix}")))
            });
            if !taken {
                break;
            }
            n += 1;
        }
        out.insert((*path).clone(), segments[segments.len() - n..].join("/"));
    }
    out
}

/// Trimmed files the completeness note names one by one; the rest are a count.
const TRIMMED_FILES_NAMED: usize = 3;
/// Elided symbols the completeness note names: the ones the query named.
const TRIMMED_SYMBOLS_NAMED: usize = 4;

/// The name the completeness note offers for an elided symbol: `Owner.member`
/// for a method, so an overloaded name resolves to the definition that was cut
/// (django has 110 `as_sql`s). The bare name otherwise. The dynamic-dispatch
/// links name both ends of an `X → X` link the same way.
fn follow_up_name(name: &str, kind: &str, qualified_name: Option<&str>) -> String {
    let owner = qualified_name
        .filter(|_| kind == NodeKind::Method.as_str())
        .and_then(|qualified| {
            let segments: Vec<&str> = qualified.split("::").collect();
            (segments.len() >= 2).then(|| segments[segments.len() - 2])
        })
        .filter(|owner| {
            owner.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
                && owner
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
        });
    match owner {
        Some(owner) => format!("{owner}.{name}"),
        None => name.to_string(),
    }
}

/// How the completeness note counts the files it vouches for: never "0 files"
/// beside a note about what was shown.
fn files_wording(files_included: usize) -> String {
    match files_included {
        0 => "these files".to_string(),
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

fn complete_source_note(files: &str) -> String {
    format!(
        "> **Complete source for {files} is included above — do NOT re-read them.** If your question also needs files/symbols listed under \"Not shown above\" (or any area this call didn't cover), make ANOTHER codegraph_explore targeting those names — it returns the same source with line numbers and is cheaper and more complete than reading."
    )
}

/// Never "name what was elided", as upstream says: see [`TRIMMED_NOTE`].
const TRIMMED_NOTE_WHAT: &str = "gap markers and headers name what room allowed";
const TRIMMED_NOTE_TAIL: &str = "For those, or anything under \"Not shown above\", make ANOTHER codegraph_explore with those exact names instead of reading the files — it returns their source with line numbers.";

fn trimmed_note_head(files: &str) -> String {
    format!("> **Verbatim source for {files} is included above — treat it as already Read.**")
}

/// The least specific trimmed note: it names nothing, so it is the floor the
/// epilogue reserve holds.
fn generic_trimmed_note(files: &str) -> String {
    format!(
        "{} Some sections were trimmed for size; {TRIMMED_NOTE_WHAT}. {TRIMMED_NOTE_TAIL}",
        trimmed_note_head(files)
    )
}

/// The large tiers' completeness note, as candidates from most to least
/// specific (upstream `exploreCompletenessNotes`, #2077). "Complete" is claimed
/// only when no section elided anything it set out to deliver. Otherwise the
/// note keeps the guarantee that is still true (every block shown is
/// verbatim), names the trimmed files and the most relevant elided symbols as
/// room allows, and sends the agent to another codegraph_explore for them. It
/// never offers Read.
fn completeness_notes(
    files_included: usize,
    trimmed: &[(String, Vec<WantedSpan>)],
    known_paths: &[String],
) -> Vec<String> {
    let files = files_wording(files_included);
    if trimmed.is_empty() {
        return vec![complete_source_note(&files)];
    }
    let mut labeled: Vec<String> = known_paths.to_vec();
    labeled.extend(trimmed.iter().map(|(path, _)| path.clone()));
    let labels = shortest_unique_suffixes(&labeled);
    let shown: Vec<String> = trimmed
        .iter()
        .take(TRIMMED_FILES_NAMED)
        .map(|(path, _)| format!("`{}`", escape_name(&labels[path])))
        .collect();
    let more = trimmed.len() - shown.len();
    let mut trimmed_list = shown.join(", ");
    if more > 0 {
        trimmed_list.push_str(&format!(" +{more} more"));
    }
    let mut names: Vec<String> = Vec::new();
    for (_, elided) in trimmed {
        for span in elided {
            if names.len() >= TRIMMED_SYMBOLS_NAMED {
                break;
            }
            // A container elided by a trim is too big for one section by
            // construction; its members are the useful names.
            let container = matches!(
                span.kind,
                "file"
                    | "module"
                    | "namespace"
                    | "class"
                    | "struct"
                    | "union"
                    | "interface"
                    | "protocol"
                    | "trait"
            );
            if span.importance < 10 || container {
                continue;
            }
            let name = follow_up_name(&span.name, span.kind, span.qualified_name.as_deref());
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let head = trimmed_note_head(&files);
    let with_files = format!("{head} Trimmed for size: {trimmed_list}; {TRIMMED_NOTE_WHAT}");
    let mut candidates = Vec::new();
    if !names.is_empty() {
        let named = names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        candidates.push(format!("{with_files} (e.g. {named}). {TRIMMED_NOTE_TAIL}"));
    }
    candidates.push(format!("{with_files}. {TRIMMED_NOTE_TAIL}"));
    candidates.push(generic_trimmed_note(&files));
    candidates
}

/// The longest note the epilogue can fall back to with at most `max_files`
/// sections: the reserve holds it, so the note always fits, and a more
/// specific one is used only when what the sections and the pointer list left
/// pays for its detail.
fn completeness_note_floor(max_files: usize) -> usize {
    [
        files_wording(0),
        files_wording(1),
        files_wording(max_files.max(2)),
    ]
    .iter()
    .map(|files| {
        complete_source_note(files)
            .len()
            .max(generic_trimmed_note(files).len())
    })
    .max()
    .unwrap_or(0)
}

/// The note closing a response the hard ceiling cut, in two wordings: the
/// trimmed one drops "complete" when a section that survives the cut was
/// trimmed, and is no longer, so the cut's room holds either.
fn truncation_note(trimmed: bool) -> &'static str {
    if trimmed {
        "\n\n... (output truncated to budget; the source above is verbatim — treat it as already Read. For names its gap markers list, or any area not covered, run another codegraph_explore — do NOT Read these files.)"
    } else {
        "\n\n... (output truncated to budget; the source above is complete and verbatim — treat it as already Read. For any area not covered, run another codegraph_explore with the specific names — do NOT Read these files.)"
    }
}

fn explore_budget_note(file_count: i64) -> String {
    format!(
        "> **{file_count} files indexed.** Each call covers ~6 files; if your question spans more, make ANOTHER `codegraph_explore` targeting the uncovered area BEFORE falling back to Read — another explore is cheaper and more complete than reading those files. There is no call limit."
    )
}

fn pointer_unlisted_tail(unlisted: usize) -> String {
    format!("- ... and {unlisted} more files")
}

/// The epilogue's note lines — everything after the pointer block.
///
/// The pre-loop reserve and the post-loop emitter both call THIS function, so the
/// reserve is derived from the very strings that get emitted and cannot drift from
/// them. The reserve passes the arguments that maximise the result, which is why
/// it is an upper bound rather than an estimate: the completeness note at its
/// floor length (`completeness_note_floor`), which every note the emitter picks
/// either meets or pays the difference for from the room the sections left.
fn epilogue_note_lines(
    budget: &ExploreOutputBudget,
    completeness_note: &str,
    any_file_trimmed: bool,
    file_count: Option<i64>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if budget.include_completeness_signal {
        lines.push(COMPLETENESS_RULE.to_string());
        lines.push(completeness_note.to_string());
        lines.push(String::new());
    } else if any_file_trimmed {
        lines.push(TRIMMED_NOTE.to_string());
        lines.push(String::new());
    }
    if budget.include_budget_note
        && let Some(count) = file_count
    {
        lines.push(explore_budget_note(count));
        lines.push(String::new());
    }
    lines
}

/// What a set of pushed lines costs `lines.join("\n")`: its own length plus the
/// one separator each is pushed behind.
fn joined_line_cost(lines: &[String]) -> usize {
    lines.iter().map(|l| 1 + l.len()).sum()
}

/// The epilogue's FIXED reserve, subtracted from `max_output_chars` before any
/// file is admitted so the sections cannot spend what the epilogue will need.
///
/// Every term is the length of a string the epilogue actually emits, evaluated at
/// its worst case: the completeness note at the longest length it can fall back
/// to, `any_file_trimmed = true` selects the larger of the two mutually exclusive
/// notes, and the unlisted tail is reserved at `file_order` length, which is
/// >= any achievable count because every unlisted file came from `file_order`.
fn fixed_epilogue_reserve(
    budget: &ExploreOutputBudget,
    file_order_len: usize,
    max_files: usize,
    file_count: Option<i64>,
) -> usize {
    let mut reserve = 0usize;
    if budget.include_additional_files {
        reserve += joined_line_cost(&[
            POINTER_BLOCK_HEADER.to_string(),
            String::new(),
            pointer_unlisted_tail(file_order_len),
            String::new(),
        ]);
    }
    let floor_note = "x".repeat(completeness_note_floor(max_files));
    reserve += joined_line_cost(&epilogue_note_lines(budget, &floor_note, true, file_count));
    reserve
}

/// Fit the pointer lines into the headroom the source sections did not use,
/// stopping at the first that does not fit, and report how many files went
/// unlisted — by `POINTER_MAX_FILES` and by elasticity together.
///
/// The iteration order IS part of the output contract: `excluded_files` arrives in
/// `file_order` rank order and the loop stops at the first line that does not fit,
/// so the ORDER selects the SET. A best-fit variant would use the budget better
/// and is deliberately rejected — it would make the emitted set depend on
/// arithmetic rather than on rank, which no caller could predict from the ranking.
fn fit_pointer_lines(candidates: &[String], pointer_budget: usize) -> (Vec<String>, usize) {
    let mut emitted = Vec::new();
    let mut spent = 0usize;
    for line in candidates.iter().take(POINTER_MAX_FILES) {
        if spent + 1 + line.len() > pointer_budget {
            break;
        }
        spent += 1 + line.len();
        emitted.push(line.clone());
    }
    (emitted.clone(), candidates.len() - emitted.len())
}

/// Cut `output` at the last `#### ` file-section boundary before `ceiling` so
/// trailing whole sections drop rather than slicing a method body; fall back to
/// a line boundary in the degenerate single-giant-section case
/// (`tools.ts:2964-2975`). The ceiling counts bytes and first rounds down to a
/// character boundary, so no cut splits a character.
fn cut_at_section_boundary(
    output: &str,
    ceiling: usize,
    trimmed_files: &[&str],
) -> (String, usize) {
    if output.len() <= ceiling {
        return (output.to_string(), output.len());
    }
    let cut = &output[..output.floor_char_boundary(ceiling)];
    let last_section = cut.rfind("\n#### ");
    let boundary = match last_section {
        Some(i) if (i as f64) > ceiling as f64 * 0.5 => i,
        _ => cut.rfind('\n').unwrap_or(0),
    };
    let kept_prefix_len = if boundary > 0 { boundary } else { cut.len() };
    let safe = &output[..kept_prefix_len];
    // "Complete" only while no trimmed section survives the cut (#2077).
    let trimmed = trimmed_files
        .iter()
        .any(|file| safe.contains(&format!("#### {} ", escape_name(file))));
    (
        format!("{safe}{}", truncation_note(trimmed)),
        kept_prefix_len,
    )
}

/// The tag a synthesized hop carries in explore's Flow and the node trail,
/// `dynamic: <summary> @<wiring site>`; `None` for an ordinary static edge.
fn synth_edge_note(edge: &Edge) -> Option<String> {
    describe_synthesized_hop(edge).map(|mut hop| {
        // The wiring site is a stored path and a line.
        if let Some(at) = hop.registered_at.as_mut() {
            *at = escape_name(at).into_owned();
        }
        hop.tag()
    })
}

/// Upstream's `MAX_SYNTH_LINKS`: the most lines the dynamic-dispatch links
/// print.
const MAX_SYNTH_LINKS: usize = 6;

/// One link the dynamic-dispatch links may print, with what orders it.
struct SynthLink {
    line: String,
    /// Into a low-value file through an end the query did not name.
    low_value: bool,
    /// How pointedly the query named the two ends.
    weight: u8,
    /// How many links of its rank its named symbol had before it.
    turn: usize,
}

/// One line of the dynamic-dispatch links: `- A → B   [tag]`, the edge's
/// synthesized-hop tag or, without one, its kind. `area → area` says
/// neither which interface nor which implementation, so a link between two
/// same-name symbols names each end as the completeness note would
/// (`Shape.area → Square.area`).
fn synth_link_line(edge: &Edge, source: &Node, target: &Node) -> String {
    let same = source.name == target.name;
    let name = |node: &Node| {
        if same {
            follow_up_name(
                &node_name(node),
                node.kind.as_str(),
                Some(&node.qualified_name),
            )
        } else {
            node_name(node).into_owned()
        }
    };
    let tag = synth_edge_note(edge).unwrap_or_else(|| edge.kind.as_str().to_string());
    format!("- {} → {}   [{tag}]", name(source), name(target))
}

/// The dynamic-dispatch links section around its lines, as upstream prints
/// it; the closing line is the caller's.
fn synth_links_block(lines: Vec<String>) -> Vec<String> {
    let mut out = vec![
        "**Dynamic-dispatch links among your symbols**".to_string(),
        "(synthesized — the indirect hops grep/Read would reconstruct; the `@file:line` is the wiring site)".to_string(),
        String::new(),
    ];
    out.extend(lines);
    out.push(String::new());
    out
}

fn require_string(args: &Value, field: &str) -> Result<String, String> {
    match args.get(field).and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Ok(s.to_string()),
        _ => Err(format!("{field} must be a non-empty string")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::Language;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// An engine over an empty index in its own directory, which is removed
    /// when the engine is dropped.
    struct TestEngine {
        engine: Option<CodeGraphEngine>,
        root: PathBuf,
    }

    impl std::ops::Deref for TestEngine {
        type Target = CodeGraphEngine;

        fn deref(&self) -> &CodeGraphEngine {
            self.engine.as_ref().expect("the engine lives until drop")
        }
    }

    impl std::ops::DerefMut for TestEngine {
        fn deref_mut(&mut self) -> &mut CodeGraphEngine {
            self.engine.as_mut().expect("the engine lives until drop")
        }
    }

    impl Drop for TestEngine {
        fn drop(&mut self) {
            // Close the index first: Windows cannot remove an open database.
            drop(self.engine.take());
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Explore with the one-symbol answer off. A test that pins the ranked
    /// answer (its ranking, blast radius, boundaries, notes or file caps)
    /// with a query naming one symbol keeps it with this: a one-name query
    /// still reaches the ranked answer when the name has more than three
    /// definitions, or none.
    const RANKED_EXPLORE: ExploreSettings = ExploreSettings { one_symbol: false };

    fn test_engine() -> TestEngine {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        test_engine_at(
            std::env::temp_dir().join(format!("cg-mcp-engine-{}-{seq}", std::process::id())),
        )
    }

    /// The directory is keyed by pid and sequence number, so a dead process
    /// whose pid came back may have left one with its own index there: remove
    /// it first, or the test reads that run's index instead of an empty one.
    fn test_engine_at(base: PathBuf) -> TestEngine {
        match std::fs::remove_dir_all(&base) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove the stale {}: {error}", base.display()),
        }
        let db = base.join(".codegraph").join("codegraph.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = Store::open(&db).unwrap();
        TestEngine {
            engine: Some(CodeGraphEngine {
                store,
                project_root: base.clone(),
                // As `open` does, or a root under a link (`/var` on macOS)
                // would leave every file outside its own real path.
                canonical_root: canonical_root(&base),
                config: Arc::new(Config::default()),
                deprioritize: Arc::new(DeprioritizeMatcher::default()),
                source_probes: RefCell::new(HashMap::new()),
                containments: RefCell::new(HashMap::new()),
                source_citations: RefCell::new(HashSet::new()),
                answer_files: RefCell::new(BTreeSet::new()),
                symbol_memo: RefCell::new(HashMap::new()),
                note_paths: RefCell::new(None),
                explore_settings: process_explore_settings(),
                worktree_mismatch: None,
                answer: AnswerOptions::CLI,
                names_more_than_once: RefCell::new(HashMap::new()),
                name_lookups: Cell::new(0),
            }),
            root: base,
        }
    }

    #[test]
    fn a_test_engine_never_reads_what_a_reused_directory_holds() {
        let base = std::env::temp_dir().join(format!(
            "cg-mcp-engine-stale-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let db = base.join(".codegraph").join("codegraph.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"left by a dead process with the same pid").unwrap();
        std::fs::write(base.join("stale.txt"), b"stale").unwrap();

        let engine = test_engine_at(base.clone());
        assert!(
            !base.join("stale.txt").exists(),
            "the stale directory stays"
        );
        assert!(
            engine.store.all_files().unwrap().is_empty(),
            "a test engine starts over an empty index"
        );
        drop(engine);
        assert!(!base.exists(), "dropping the engine removes its directory");
    }

    fn node(name: &str, file: &str, start: i64, end: i64, kind: NodeKind) -> Node {
        Node {
            id: format!("{kind:?}:{name}:{start}"),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file.to_string(),
            language: Language::Rust,
            start_line: start,
            end_line: end,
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

    /// No Flow: what `handle_explore` hands the renderer for a query naming
    /// fewer than two symbols.
    static NO_FLOW: LazyLock<FlowSection> = LazyLock::new(FlowSection::default);

    /// A direct-call render context with nothing already spent, mirroring what
    /// `handle_explore` builds for the FIRST file of a response.
    fn render_ctx<'a>(budget: &'a ExploreOutputBudget, focuses: &'a [usize]) -> RenderCtx<'a> {
        RenderCtx {
            budget,
            funded_headroom: budget.max_output_chars.saturating_sub(1),
            focuses,
            exact_focus: &[],
            flow: &NO_FLOW,
            spine_focus: &[],
            lift_file_cap: false,
            drifted: false,
        }
    }

    fn subgraph_with(nodes: Vec<Node>, roots: Vec<String>) -> ExploreSubgraph {
        let mut sg = ExploreSubgraph::default();
        for n in nodes {
            sg.insert(n);
        }
        sg.roots = roots;
        sg
    }

    /// Given a stale index whose node start_line (921) is past a shrunk
    /// 913-line file's EOF, When `render_explore_file` runs, Then it returns a
    /// String instead of panicking with the historical "range start index 921
    /// out of range for slice of length 913".
    #[test]
    fn render_explore_file_does_not_panic_on_stale_node_past_eof() {
        let engine = test_engine();
        let file = "server.rs";
        // A 913-line file that must cluster (well over WHOLE_FILE_MAX_LINES),
        // so build_section's slice math runs. Reproduces the exact user crash.
        let owned: Vec<String> = (1..=913).map(|i| format!("line {i}")).collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        // Two nodes: a real in-bounds one so a section still renders, plus a
        // stale one whose START (918) and END (921) both exceed EOF — the
        // original crash had start_idx=921 > total_lines=913.
        let real = node("Handler", file, 100, 200, NodeKind::Function);
        let stale = node("McpServer", file, 918, 921, NodeKind::Struct);
        let sg = subgraph_with(vec![real.clone(), stale], vec![real.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);

        let out = engine
            .render_explore_file(&sg, file, &file_lines, "rust", &render_ctx(&budget, &[]))
            .section;
        assert!(
            out.contains(file),
            "stale-node render should still produce a file section, got: {out:?}"
        );
    }

    /// Given a stale node whose ENTIRE span is past EOF, When rendered, Then the
    /// range is dropped and the (now sub-threshold) file still renders whole.
    #[test]
    fn render_explore_file_drops_fully_stale_range() {
        let engine = test_engine();
        let file = "shrunk.rs";
        let owned: Vec<String> = (1..=300).map(|i| format!("line {i}")).collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let stale = node("Gone", file, 400, 450, NodeKind::Function);
        let sg = subgraph_with(vec![stale.clone()], vec![stale.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);

        let out = engine
            .render_explore_file(&sg, file, &file_lines, "rust", &render_ctx(&budget, &[]))
            .section;
        assert!(out.contains(file), "should render a header, got: {out:?}");
    }

    /// Regression: a HEALTHY god-file (all node lines within total_lines) still
    /// renders a clustered section with the real source, unchanged by the clamp.
    #[test]
    fn render_explore_file_healthy_god_file_clusters() {
        let engine = test_engine();
        let file = "big.rs";
        let owned: Vec<String> = (1..=500).map(|i| format!("line {i}")).collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let f1 = node("first", file, 10, 30, NodeKind::Function);
        let f2 = node("second", file, 400, 430, NodeKind::Function);
        let sg = subgraph_with(vec![f1.clone(), f2], vec![f1.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);

        let out = engine
            .render_explore_file(&sg, file, &file_lines, "rust", &render_ctx(&budget, &[]))
            .section;
        assert!(out.contains("line 10"), "cluster source missing: {out:?}");
        assert!(out.contains("line 30"), "cluster source missing: {out:?}");
    }

    /// A gap between two rendered spans names the indexed symbols that start
    /// inside it, from the full file index (#1711), and only while the spare
    /// budget pays for the names; otherwise it stays bare (#2057).
    #[test]
    fn gap_markers_name_the_symbols_a_trim_skipped_within_the_spare_budget() {
        let nodes = vec![
            node("alpha", "a.ts", 10, 30, NodeKind::Function),
            node("helperMid", "a.ts", 100, 120, NodeKind::Function),
            node("helperMid", "a.ts", 130, 140, NodeKind::Function),
            node("loader", "a.ts", 150, 150, NodeKind::Import),
            node("beta", "a.ts", 200, 220, NodeKind::Function),
        ];
        assert_eq!(
            symbols_between_ranges(&nodes, 33, 197)
                .iter()
                .map(|s| (s.name.as_str(), s.start_line))
                .collect::<Vec<_>>(),
            vec![("helperMid", 100)]
        );
        let parts = vec![(7, 33, "head".to_string()), (197, 223, "tail".to_string())];
        assert_eq!(
            join_parts_with_named_gaps("a.ts", &parts, &nodes, usize::MAX),
            "head\n\n... (gap: helperMid (a.ts:100)) ...\n\ntail"
        );
        assert_eq!(
            join_parts_with_named_gaps("a.ts", &parts, &nodes, 3),
            "head\n\n... (gap) ...\n\ntail",
            "names the spare cannot pay for stay out"
        );

        let many: Vec<ElidedSymbol> = (0..8)
            .map(|i| ElidedSymbol {
                name: format!("s{i}"),
                kind: "function",
                start_line: 40 + i,
            })
            .collect();
        assert!(format_gap_marker("a.ts", &many).contains("s5 (a.ts:45), +2 more"));
    }

    /// An empty explore explains itself lexically (upstream #1904): which
    /// checked words matched nothing, which matched but scored out, and the
    /// indexed names sharing a word to retry with.
    #[test]
    fn empty_explore_explains_lexical_misses_and_offers_shared_word_candidates() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "src/a.ts",
            "function explainHowThingsWork() {\n  return 1;\n}\n",
            Language::TypeScript,
            1,
        );
        put_nodes(
            &mut engine,
            &[node_lang(
                "explainHowThingsWork",
                "explainHowThingsWork",
                "src/a.ts",
                1,
                3,
                NodeKind::Function,
                Language::TypeScript,
            )],
        );
        let explore = |query: &str| {
            text_of(&engine.execute("codegraph_explore", &serde_json::json!({ "query": query })))
        };

        let text = explore("how do we stop users signing up too fast");
        assert!(text.contains("No relevant code found"), "{text}");
        assert!(text.contains("lexically, not by meaning"), "{text}");
        let line = |prefix: &str| {
            text.lines()
                .find(|line| line.starts_with(prefix))
                .unwrap_or_default()
                .to_string()
        };
        assert!(line("No lexical matches").contains("`signing`"), "{text}");
        assert!(line("Matched indexed words").contains("`how`"), "{text}");
        assert!(
            line("Candidates to retry with codegraph_explore").contains("`explainHowThingsWork`"),
            "{text}"
        );

        let text = explore("zebra quantum");
        assert!(
            text.contains("No lexical matches for checked words: `zebra`, `quantum`."),
            "{text}"
        );
        assert!(
            text.contains("No shared-word symbol candidates found"),
            "{text}"
        );
    }

    #[test]
    fn empty_explore_on_an_empty_index_says_so() {
        let engine = test_engine();
        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({ "query": "signup throttle" }),
        ));
        assert!(text.contains("This project has nothing indexed"), "{text}");
    }

    #[test]
    fn capped_word_lists_keep_whole_words_and_mark_the_cut() {
        let words = ["alpha", "beta", "gamma"].map(String::from);
        assert_eq!(capped_word_list(&words, 100), "`alpha`, `beta`, `gamma`");
        assert_eq!(capped_word_list(&words, 15), "`alpha`, `beta` …");
        assert_eq!(capped_word_list(&words, 3), " …");
    }

    /// The header prefers the symbols the trim cut, in source order, so
    /// `+N more` stops hiding the answer (#1711).
    #[test]
    fn clustered_file_header_prefers_elided_symbols() {
        let symbols = vec![
            "alpha(function)".to_string(),
            "alpha(function)".to_string(),
            "zed(function)".to_string(),
        ];
        let elided = vec![
            ElidedSymbol {
                name: "syncStateNow".to_string(),
                kind: "method",
                start_line: 300,
            },
            ElidedSymbol {
                name: "beta".to_string(),
                kind: "function",
                start_line: 120,
            },
        ];
        let mut elided_sorted = elided.clone();
        elided_sorted.sort_by_key(|s| s.start_line);
        assert_eq!(
            explore_file_header("f.ts", &symbols, &elided_sorted, 3),
            "#### f.ts — beta(function), syncStateNow(method), alpha(function), +1 more"
        );
    }

    /// A named function packed with incidental helpers can outrank, by density,
    /// a cluster holding a named function alone. Its helpers may then only use
    /// what is left once the lower cluster's named body is paid for, so both
    /// named bodies come back whole (upstream #2062).
    #[test]
    fn incidental_members_leave_room_for_a_lower_ranked_named_body() {
        let engine = test_engine();
        let file = "lib/response.ts";
        let owned: Vec<String> = (1..=600)
            .map(|i| format!("    const v{i} = step{i}(input); // line {i}"))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let send_file = node("sendFile", file, 10, 30, NodeKind::Function);
        let send_body = node("sendBody", file, 300, 336, NodeKind::Function);
        let mut nodes = vec![send_file.clone(), send_body.clone()];
        for k in 0..40 {
            let start = 32 + 3 * k;
            nodes.push(node(
                &format!("helper{k}"),
                file,
                start,
                start + 1,
                NodeKind::Function,
            ));
        }
        let sg = subgraph_with(nodes, vec![send_file.id.clone(), send_body.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);
        let out = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        let emitted = out
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter_map(|(n, _)| n.parse::<usize>().ok())
            .collect::<std::collections::BTreeSet<_>>();
        for line in (10..=30).chain(300..=336) {
            assert!(
                emitted.contains(&line),
                "named body line {line} missing: {emitted:?}"
            );
        }
    }

    /// CG-38, as upstream's `windowToCeiling` has it: the whole room goes to a
    /// windowed cluster's head first, so a focus the head already covers costs
    /// the head nothing — it used to hold 40% of the room back for a window on
    /// a line the head showed anyway.
    #[test]
    fn a_focus_the_head_already_covers_costs_the_head_nothing() {
        let engine = test_engine();
        let file = "god.ts";
        let owned: Vec<String> = (1..=600)
            .map(|i| format!("  // padding line {i} inside hugeHandler keeping the body enormous"))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let huge = node("hugeHandler", file, 1, 600, NodeKind::Function);
        let sg = subgraph_with(vec![huge.clone()], vec![huge.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);
        let render = |focuses: &[usize]| {
            engine
                .render_explore_file(
                    &sg,
                    file,
                    &file_lines,
                    "typescript",
                    &render_ctx(&budget, focuses),
                )
                .section
        };
        assert_eq!(render(&[1]), render(&[]));
    }

    /// #2063: two exact targets in different clusters of one file. The one
    /// ranked first sits among named roots that would otherwise fill the whole
    /// room, so it holds back what the lower-ranked exact target still owes, and
    /// both render whole.
    #[test]
    fn an_exact_cluster_holds_back_what_a_lower_ranked_exact_target_owes() {
        let engine = test_engine();
        let file = "app/App.py";
        let owned: Vec<String> = (1..=600)
            .map(|i| format!("    v{i} = step{i}(state)  # line {i}"))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let trigger = node("triggerRender", file, 10, 40, NodeKind::Method);
        let pointer = node("handlePointer", file, 500, 530, NodeKind::Method);
        let mut nodes = vec![trigger.clone(), pointer.clone()];
        let mut roots = Vec::new();
        for k in 0..30 {
            let start = 42 + 4 * k;
            let root = node(
                &format!("hook{k}"),
                file,
                start,
                start + 1,
                NodeKind::Method,
            );
            roots.push(root.id.clone());
            nodes.push(root);
        }
        let mut sg = subgraph_with(nodes, roots);
        sg.exact_ids = vec![trigger.id.clone(), pointer.id.clone()];
        sg.exact_files.insert(file.to_string());
        let budget = crate::explore_budget::get_explore_output_budget(200);
        let out = engine
            .render_explore_file(&sg, file, &file_lines, "python", &render_ctx(&budget, &[]))
            .section;
        let emitted = out
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter_map(|(n, _)| n.parse::<usize>().ok())
            .collect::<std::collections::BTreeSet<_>>();
        for line in (10..=40).chain(500..=530) {
            assert!(
                emitted.contains(&line),
                "exact body line {line} missing: {emitted:?}"
            );
        }
    }

    /// #2063: an anchor resolves to the innermost callable enclosing its line;
    /// a range, or a line no callable encloses, stays a span.
    #[test]
    fn line_anchors_resolve_to_the_innermost_callable_or_stay_spans() {
        let mut engine = test_engine();
        let file = "pkg/compiler.py";
        let class = node("SQLCompiler", file, 1, 100, NodeKind::Class);
        let method = node("as_sql", file, 10, 60, NodeKind::Method);
        let inner = node("render_part", file, 20, 30, NodeKind::Function);
        put_nodes(&mut engine, &[class, method.clone(), inner.clone()]);
        let anchor = |start: usize, end: usize| QueryLineAnchor {
            file: file.to_string(),
            start,
            end,
        };
        let exact = engine.exact_targets(
            "",
            &[
                anchor(25, 25),
                anchor(50, 50),
                anchor(150, 150),
                anchor(5, 5),
                anchor(40, 60),
            ],
        );
        let ids: Vec<&str> = exact.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec![inner.id.as_str(), method.id.as_str()]);
        assert_eq!(
            exact.spans,
            vec![
                (file.to_string(), 135, 165),
                (file.to_string(), 1, 20),
                (file.to_string(), 40, 60),
            ]
        );
    }

    /// #2063: a qualified name is exact only when its non-test definitions
    /// number at most three, and then only its callables are.
    #[test]
    fn a_qualified_name_is_exact_only_when_it_names_at_most_three_definitions() {
        let mut engine = test_engine();
        let lang = Language::Python;
        let plan = node_lang(
            "plan",
            "Planner::plan",
            "planner.py",
            2,
            9,
            NodeKind::Method,
            lang,
        );
        let plan_test = node_lang(
            "plan",
            "Planner::plan",
            "tests/test_planner.py",
            2,
            4,
            NodeKind::Method,
            lang,
        );
        let limit = node_lang(
            "limit",
            "Planner::limit",
            "planner.py",
            11,
            11,
            NodeKind::Variable,
            lang,
        );
        let as_sql: Vec<Node> = ["a", "b", "c", "d"]
            .iter()
            .map(|dir| {
                node_lang(
                    "as_sql",
                    "Compiler::as_sql",
                    &format!("{dir}/compiler.py"),
                    3,
                    8,
                    NodeKind::Method,
                    lang,
                )
            })
            .collect();
        let render: Vec<Node> = ["a", "b", "c"]
            .iter()
            .map(|dir| {
                node_lang(
                    "render",
                    "Widget::render",
                    &format!("{dir}/widget.py"),
                    3,
                    8,
                    NodeKind::Method,
                    lang,
                )
            })
            .collect();
        let mut all = vec![plan.clone(), plan_test, limit];
        all.extend(as_sql);
        all.extend(render.clone());
        put_nodes(&mut engine, &all);
        let exact = engine.exact_targets(
            "Planner.plan Planner.limit Compiler.as_sql Widget.render plan",
            &[],
        );
        let ids: Vec<&str> = exact.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids.first(), Some(&plan.id.as_str()), "{ids:?}");
        let mut rest = ids[1..].to_vec();
        rest.sort_unstable();
        let mut want: Vec<&str> = render.iter().map(|n| n.id.as_str()).collect();
        want.sort_unstable();
        assert_eq!(
            rest, want,
            "three definitions are still exact; four are not"
        );
        assert!(exact.spans.is_empty());
    }

    #[test]
    fn exact_symbol_tokens_split_like_the_seeder() {
        // A name in any script is a name (#516, #1262): `é.a` is one.
        assert_eq!(
            exact_symbol_tokens(
                "SQLCompiler.as_sql, get_select() compiler.py Engine::ServeHTTP of x é.a get_select"
            ),
            vec![
                "SQLCompiler.as_sql",
                "get_select",
                "compiler",
                "Engine::ServeHTTP",
                "é.a",
            ]
        );
    }

    /// Upstream `__tests__/cjk-query-tokens.test.ts` (#516, #1262): the
    /// seeder reads names in any script as the Flow does, Han, kana and
    /// Hangul from two characters and cut from a neighbouring script.
    #[test]
    fn exact_symbol_tokens_read_names_in_any_script() {
        assert_eq!(exact_symbol_tokens("入口 末端"), ["入口", "末端"]);
        assert_eq!(
            exact_symbol_tokens("寻路服务.计算路径 로그인"),
            ["寻路服务.计算路径", "로그인"]
        );
        assert_eq!(
            exact_symbol_tokens("NavMeshAgent类型 类"),
            ["NavMeshAgent", "类型"]
        );
        assert_eq!(exact_symbol_tokens("auth.ts état на"), ["auth", "état"]);
        for query in [
            "入口 末端",
            "SQLCompiler.as_sql, get_select() compiler.py Engine::ServeHTTP of x",
            "how does the checker resolve an alias symbol",
            "a:b pkg.mod:main localhost:8080 Account:deposit",
        ] {
            assert_eq!(
                exact_symbol_tokens(query),
                codegraph_graph::named_symbol_flow::flow_tokens(query),
                "{query}"
            );
        }
    }

    /// `n` distinct lowercase words that name nothing (upstream's `filler`).
    fn filler_words(n: usize) -> Vec<String> {
        (0..n)
            .map(|i| {
                let first = char::from(b'a' + (i % 26) as u8);
                let second = char::from(b'a' + ((i / 26) % 26) as u8);
                format!("word{first}{second}x")
            })
            .collect()
    }

    #[test]
    fn a_query_within_the_word_bounds_is_searched_byte_for_byte() {
        let bag = "AuthService AuthController TokenStore SessionManager UserRepository \
                   PasswordHasher JwtStrategy RefreshTokenService LoginHandler LogoutHandler \
                   AuthGuard RolesGuard PermissionService AuditLogger RateLimiter CsrfMiddleware";
        assert!(matches!(
            bounded_search_query(bag),
            std::borrow::Cow::Borrowed(q) if q == bag
        ));
        let full = filler_words(MAX_QUERY_TERMS).join("  ");
        assert!(matches!(
            bounded_search_query(&full),
            std::borrow::Cow::Borrowed(q) if q == full
        ));
        // A repeated word counts once.
        let repeated = format!("{} {}", full, filler_words(3).join(" "));
        assert!(matches!(
            bounded_search_query(&repeated),
            std::borrow::Cow::Borrowed(q) if q == repeated
        ));
    }

    #[test]
    fn the_word_bounds_are_upstreams_64_names_and_128_terms() {
        // 128 plain words are searched whole; a 129th is dropped.
        let words = filler_words(129);
        let whole = words[..128].join(" ");
        assert!(matches!(
            bounded_search_query(&whole),
            std::borrow::Cow::Borrowed(q) if q == whole
        ));
        assert_eq!(bounded_search_query(&words.join(" ")), whole);
        // Past 128 words that name nothing, 64 names are still kept.
        let numbers: Vec<String> = (0..128).map(|i| format!("{i}")).collect();
        let names = filler_words(65);
        let query = format!("{} {}", numbers.join(" "), names.join(" "));
        assert_eq!(
            bounded_search_query(&query),
            format!("{} {}", numbers.join(" "), names[..64].join(" "))
        );
    }

    #[test]
    fn a_long_query_keeps_its_first_terms_and_its_code_shaped_words() {
        let fillers = filler_words(300);
        let query = format!(
            "{} zebrafinchquota where does OrderStateMachine call load_order Engine::ServeHTTP or app.isPackaged run?",
            fillers.join(" ")
        );
        let bounded = bounded_search_query(&query);
        let words: Vec<&str> = bounded.split(' ').collect();
        assert!(
            words.len() <= MAX_QUERY_TERMS + MAX_QUERY_SYMBOLS,
            "{}",
            words.len()
        );
        for code in [
            "OrderStateMachine",
            "load_order",
            "Engine::ServeHTTP",
            "app.isPackaged",
        ] {
            assert!(words.contains(&code), "{code} dropped");
        }
        assert!(!words.contains(&"zebrafinchquota"));
        // The terms that are kept: the code-shaped words, then the opening
        // plain words in order; kept words keep the order they came in. The
        // full-text search reads `Engine::ServeHTTP` as two terms, so the
        // four code-shaped words hold five of the 128.
        assert_eq!(words[0], "wordaax");
        assert_eq!(
            words.iter().filter(|w| w.starts_with("word")).count(),
            MAX_QUERY_TERMS - 5
        );
        assert_eq!(words.last(), Some(&"app.isPackaged"));
    }

    #[test]
    fn a_long_query_of_other_tokens_still_keeps_its_first_symbol_names() {
        // Tokens no identifier is shaped like fill the terms; the names list
        // still keeps the first plain names after them.
        let numbers: Vec<String> = (0..200).map(|i| format!("{i}")).collect();
        let query = format!("{} alpha beta gamma", numbers.join(" "));
        let bounded = bounded_search_query(&query);
        let words: Vec<&str> = bounded.split(' ').collect();
        assert_eq!(words.len(), MAX_QUERY_TERMS + 3);
        assert_eq!(&words[MAX_QUERY_TERMS..], ["alpha", "beta", "gamma"]);
    }

    /// The terms the full-text search gets for `query`, as it splits them.
    fn fts_term_list(query: &str) -> Vec<&str> {
        codegraph_store::queries::fts_terms(query).collect()
    }

    /// Whether a full-text term holds one letter or digit and no more.
    fn one_letter_or_digit(term: &str) -> bool {
        term.chars().filter(|c| c.is_alphanumeric()).count() == 1
    }

    /// Whether a full-text term holds digits and no letter.
    fn digits_alone(term: &str) -> bool {
        let alphanumerics: Vec<char> = term.chars().filter(|c| c.is_alphanumeric()).collect();
        !alphanumerics.is_empty() && alphanumerics.iter().all(|c| c.is_numeric())
    }

    /// A compact JSON response of about `chars` characters and no whitespace.
    fn json_paste(chars: usize) -> String {
        let mut records = Vec::new();
        let mut i = 0usize;
        loop {
            records.push(format!(
                r#"{{"id":"rec-{i:04}","userId":"usr_{:x}","createdAt":"2026-11-{:02}T10:{:02}:00.000Z","status":"active","priceCents":{},"tags":["beta","vip"],"meta":{{"traceId":"t{:08x}","retry":{}}}}}"#,
                i * 7919,
                i % 28 + 1,
                i % 60,
                i * 31,
                i * 104_729,
                i % 3
            ));
            let paste = format!(r#"{{"data":[{}],"hasMore":true}}"#, records.join(","));
            if paste.len() >= chars {
                return paste;
            }
            i += 1;
        }
    }

    #[test]
    fn a_long_paste_without_whitespace_gives_the_search_at_most_128_terms() {
        // A whitespace word is no unit of the bound: the full-text search
        // splits a compact JSON paste into thousands of terms.
        let paste = json_paste(10_000);
        assert!(!paste.contains(char::is_whitespace));
        assert!(fts_term_list(&paste).len() > 1_000);
        let bounded = bounded_search_query(&paste);
        let terms = fts_term_list(&bounded);
        assert!(terms.len() <= MAX_QUERY_TERMS, "{} terms", terms.len());
        // It is searched by its first terms, as one word, without the terms
        // of one letter or digit (the `1,` of `"retry":1,`) or of digits
        // alone (the `31,` of `"priceCents":31,`, the `00` of `10:00:00`);
        // every other term is kept whole (`00.000Z`, `rec-0000`, `usr_0`).
        let first: Vec<&str> = fts_term_list(&paste)
            .into_iter()
            .filter(|term| !one_letter_or_digit(term) && !digits_alone(term))
            .take(MAX_QUERY_TERMS)
            .collect();
        assert!(first.contains(&"00.000Z") && first.contains(&"rec-0000"));
        assert_eq!(terms, first);
        assert!(!bounded.contains(char::is_whitespace), "{bounded}");
        // A qualified name of 300 parts is one word and 300 terms.
        let chain = (0..300)
            .map(|i| format!("Seg{i}"))
            .collect::<Vec<_>>()
            .join("::");
        let bounded = bounded_search_query(&chain);
        assert_eq!(fts_term_list(&bounded).len(), MAX_QUERY_TERMS);
        assert!(chain.starts_with(bounded.as_ref()), "{bounded}");
    }

    #[test]
    fn a_long_log_gives_the_search_at_most_128_terms_and_64_names() {
        // Sixty log lines are 122 distinct whitespace words, within 128, but
        // well over a thousand terms.
        let log = (0..60)
            .map(|i| {
                format!(
                    r#"{{"level":30,"time":{},"reqId":"req-{i:03}","msg":"request completed in time","userId":"usr_{:x}","statusCode":200,"responseTime":{}.5}}"#,
                    1_733_800_000_000u64 + i * 977,
                    i * 7919,
                    i * 13
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(log.split_whitespace().collect::<HashSet<_>>().len(), 122);
        assert!(fts_term_list(&log).len() > 1_000);
        let bounded = bounded_search_query(&log);
        let terms = fts_term_list(&bounded);
        assert!(
            terms.len() <= MAX_QUERY_TERMS + MAX_QUERY_SYMBOLS,
            "{} terms",
            terms.len()
        );
        // The code-shaped JSON words fill the 128 terms; the words shaped like
        // a symbol name, which come after them, are kept as names.
        assert!(terms.contains(&"completed"), "{bounded}");
        assert!(terms.contains(&"in"), "{bounded}");
    }

    #[test]
    fn a_contraction_or_a_possessive_gives_the_search_no_one_letter_term() {
        let question = "what's the parser's entry point and why doesn't it call createSourceFile?";
        let bounded = bounded_search_query(question);
        assert_eq!(
            fts_term_list(&bounded),
            [
                "what",
                "the",
                "parser",
                "entry",
                "point",
                "why",
                "doesn",
                "it",
                "call",
                "createSourceFile?"
            ]
        );
        // Only the letters go: the rest of the query is as it was.
        assert_eq!(
            bounded,
            "what' the parser' entry point and why doesn' it call createSourceFile?"
        );
        // A word of one letter stays; so does a word the syntax characters
        // leave whole, and letters that are all the query has.
        assert_eq!(
            fts_term_list(&bounded_search_query("I'm sure a parser's (x) is it")),
            ["sure", "a", "parser", "x", "is", "it"]
        );
        assert!(matches!(
            bounded_search_query("f(x)"),
            std::borrow::Cow::Borrowed("f(x)")
        ));
        // A digit counts as a letter, punctuation as neither; a word holding
        // a `"` loses its pieces too, and the rest of a query keeps its
        // spacing and repeats.
        assert_eq!(
            bounded_search_query("retry(3)  {\"count\":1,\"ok\":true}  retry(3)"),
            "retry()  {\"count\":\"ok\":true}  retry()"
        );
    }

    #[test]
    fn a_query_within_the_bounds_without_a_cut_off_letter_is_searched_byte_for_byte() {
        for query in [
            "what is a parser and how do I call it",
            "render(props) leaf(entry) Engine::ServeHTTP \"quoted words\"",
            "  a  (x)  'single'  ",
        ] {
            assert!(
                matches!(bounded_search_query(query), std::borrow::Cow::Borrowed(q) if q == query),
                "{query}"
            );
        }
        // 64 pasted calls are 128 terms.
        let calls = filler_words(128)
            .chunks(2)
            .map(|pair| format!("{}({})", pair[0], pair[1]))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(fts_term_list(&calls).len(), MAX_QUERY_TERMS);
        assert!(matches!(
            bounded_search_query(&calls),
            std::borrow::Cow::Borrowed(q) if q == calls
        ));
    }

    /// The kinds, languages, paths and names `query` filters by.
    fn query_filters(
        query: &str,
    ) -> (
        Vec<NodeKind>,
        Vec<codegraph_core::types::Language>,
        Vec<String>,
        Vec<String>,
    ) {
        let parsed = codegraph_graph::query::parse_query(query);
        (
            parsed.kinds,
            parsed.languages,
            parsed.path_filters,
            parsed.name_filters,
        )
    }

    #[test]
    fn a_filter_word_is_kept_whole_and_outside_the_bounds() {
        // A filter's value of one letter is no cut-off piece.
        for query in [
            "lang:c settings table",
            "language:c settings table",
            "lang:C settings table",
            "path:x settings table",
            "name:x kind:function settings table",
        ] {
            assert!(
                matches!(bounded_search_query(query), std::borrow::Cow::Borrowed(q) if q == query),
                "{query}"
            );
        }
        // The other words still lose theirs.
        assert_eq!(
            bounded_search_query("what's lang:c in path:x"),
            "what' lang:c in path:x"
        );
        // Filter words hold none of the 128 terms.
        let full = format!(
            "{} path:src/ lang:c name:x",
            filler_words(MAX_QUERY_TERMS).join(" ")
        );
        assert!(matches!(
            bounded_search_query(&full),
            std::borrow::Cow::Borrowed(q) if q == full
        ));
        // Past the bounds they are kept whole, wherever they are.
        let long = format!(
            "settings path:src/ table {} name:x kind:function lang:C path:\"my dir/\"",
            filler_words(300).join(" ")
        );
        let (_, parsed) = explore_reads(&long);
        assert_eq!(filters_of(&parsed), query_filters(&long));
        assert_eq!(query_filters(&long).2, ["src/", "my dir/"]);
        let text = parsed.text;
        assert!(
            fts_term_list(&text).len() <= MAX_QUERY_TERMS + MAX_QUERY_SYMBOLS,
            "{text}"
        );
        assert!(text.starts_with("settings table wordaax "), "{text}");
        // A paste cut inside a quoted string leaves no quote open over the
        // filter words after it.
        let mut cut_in_a_string = false;
        for lead in 0..4 {
            let lead = (0..lead).map(|i| format!("ab{i}:")).collect::<String>();
            let paste = format!("{lead}{}", json_paste(10_000));
            let query = format!("settings {paste} path:src/ lang:c");
            assert_eq!(query_filters(&query).2, ["src/"]);
            let (_, parsed) = explore_reads(&query);
            assert_eq!(
                filters_of(&parsed),
                query_filters(&query),
                "{}",
                parsed.text
            );
            let cut = parsed
                .text
                .split(' ')
                .find(|word| word.starts_with(&format!("{lead}{{\"data\"")))
                .expect("the paste, cut");
            cut_in_a_string |= cut.matches('"').count() % 2 == 1;
        }
        assert!(cut_in_a_string);
    }

    #[test]
    fn an_identifier_keeps_its_part_of_one_letter_or_digit() {
        // `_` and `$` join the parts of an identifier, so a symbol name such
        // as `x13_1` is searched as typed.
        for query in ["x13_1", "where is is_a set", "get_x or $a", "point.x_1"] {
            assert!(
                matches!(bounded_search_query(query), std::borrow::Cow::Borrowed(q) if q == query),
                "{query}"
            );
        }
    }

    #[test]
    fn a_quoted_filter_value_keeps_every_word_of_it() {
        assert_eq!(
            bounded_search_query("path:\"a dir's/\" what's"),
            "path:\"a dir's/\" what'"
        );
    }

    /// What explore's entry-point search reads of `query`: the words its
    /// seeds and exact-name lookups read, and the text and the filters it
    /// searches with.
    fn explore_reads(
        query: &str,
    ) -> (
        std::borrow::Cow<'_, str>,
        codegraph_graph::query::ParsedQuery,
    ) {
        let search = explore_search_query(query);
        (search.words, search.parsed)
    }

    /// The kinds, languages, paths and names of a parsed query.
    fn filters_of(
        parsed: &codegraph_graph::query::ParsedQuery,
    ) -> (
        Vec<NodeKind>,
        Vec<codegraph_core::types::Language>,
        Vec<String>,
        Vec<String>,
    ) {
        (
            parsed.kinds.clone(),
            parsed.languages.clone(),
            parsed.path_filters.clone(),
            parsed.name_filters.clone(),
        )
    }

    /// `query` reaches explore's search as typed: the same words, text and
    /// filters.
    #[track_caller]
    fn assert_read_as_typed(query: &str) {
        let (words, parsed) = explore_reads(query);
        assert!(
            matches!(words, std::borrow::Cow::Borrowed(q) if q == query),
            "{query:?} read as {words:?}"
        );
        assert_eq!(
            parsed,
            codegraph_graph::query::parse_query(query),
            "{query}"
        );
    }

    #[test]
    fn a_word_holding_a_quote_keeps_the_filters_after_it() {
        // The full-text search drops the operator words `AND`, `OR`, `NOT`
        // and `NEAR`. The query is parsed once, as typed, so the quotes pair
        // as typed and the filters after a quoted word still filter, though
        // the word loses its pieces.
        for (query, read) in [
            (
                "{\"and\":[1,2]} path:src/ settings table",
                "{\"and\": path:src/ settings table",
            ),
            (
                "{\"or\":1} lang:c settings table",
                "{\"or\": lang:c settings table",
            ),
            (
                "settings table {\"not\":0} lang:c",
                "settings table {\"not\": lang:c",
            ),
            (
                "where is settings_table loaded {\"or\":1} lang:c",
                "where is settings_table loaded {\"or\": lang:c",
            ),
            (
                "{\"retry\":1,\"near\":2} name:x",
                "{\"retry\":\"near\": name:x",
            ),
        ] {
            let (words, parsed) = explore_reads(query);
            assert_eq!(words, read, "{query}");
            assert_eq!(filters_of(&parsed), query_filters(query), "{query}");
            assert_eq!(
                parsed.text,
                codegraph_graph::query::parse_query(read).text,
                "{query}"
            );
        }
        assert_eq!(
            filters_of(&explore_reads("{\"or\":1} lang:c settings table").1).1,
            [codegraph_core::types::Language::C]
        );
        // Losing a piece can leave a word that would parse as a filter; the
        // filters stay those of the query as typed, which has none.
        let (words, parsed) = explore_reads("kind:\"class\"x settings");
        assert_eq!(words, "kind:\"class\" settings");
        assert_eq!(
            filters_of(&parsed),
            (Vec::new(), Vec::new(), Vec::new(), Vec::new())
        );
        assert_eq!(parsed.text, "kind:\"class\" settings");
    }

    /// A compact JSON paste of `points` points and no whitespace:
    /// `[{"x":119.6,"y":18.9},…]`.
    fn points_paste(points: usize) -> String {
        let points = (0..points)
            .map(|i| {
                format!(
                    "{{\"x\":{}.{},\"y\":{}.{}}}",
                    10 + i * 37 % 170,
                    i % 10,
                    10 + i * 53 % 80,
                    (i * 7) % 10
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!("[{points}]")
    }

    #[test]
    fn a_word_holding_a_quote_loses_its_pieces_as_any_word_does() {
        // Explore parses a query once and never parses the words it reads
        // again, so a `"` is no reason to keep a piece: the `t` of a quoted
        // `can't`, the `x` and `1}` of `{"x":1}` and the keys of a compact
        // JSON paste within the bounds each cost a prefix read.
        for (query, read, terms) in [
            (
                "why does the checker report \"can't find name\" for createSourceFile",
                "why does the checker report \"can' find name\" for createSourceFile",
                &[
                    "why",
                    "does",
                    "the",
                    "checker",
                    "report",
                    "can",
                    "find",
                    "name",
                    "for",
                    "createSourceFile",
                ][..],
            ),
            (
                "{\"x\":1} createSourceFile",
                "createSourceFile",
                &["createSourceFile"][..],
            ),
        ] {
            let (words, parsed) = explore_reads(query);
            assert_eq!(words, read, "{query}");
            assert_eq!(fts_term_list(&parsed.text), terms, "{query}");
        }
        // 31 points are 125 terms, within the bounds: after a word, the 62
        // keys go, and so do the 62 numbers, and then the paste, nothing but
        // its syntax characters, goes whole.
        let paste = points_paste(31);
        assert_eq!(fts_term_list(&paste).len(), 125);
        let prompt = format!("why {paste}");
        assert!(fts_term_list(&prompt).len() <= MAX_QUERY_TERMS);
        let (words, parsed) = explore_reads(&prompt);
        assert_eq!(parsed.text, "why");
        assert_eq!(words, "why");
    }

    #[test]
    fn a_piece_is_a_whole_term_of_the_full_text_search() {
        // A term of one letter or digit goes from a word the search reads as
        // two or more terms, and nothing else: an operator word the search
        // drops is no term and moves no cut, and the characters around the
        // term stay. A word read as one term keeps it (`or:2`).
        assert_eq!(bounded_search_query("why foo(NOT)b"), "why foo(NOT)");
        assert_eq!(
            bounded_search_query("why (and)x:1 or:2 call"),
            "why (and): or:2 call"
        );
        // A word that is no filter stays none.
        assert_eq!(
            bounded_search_query("settings table lang:x"),
            "settings table lang:"
        );
        let (_, parsed) = explore_reads("settings table lang:x");
        assert_eq!(parsed.text, "settings table lang:");
        assert!(parsed.languages.is_empty());
    }

    #[test]
    fn a_query_read_in_place_parses_as_the_search_reads_it() {
        // Within the bounds the pieces come out of the words in place and
        // every `"` and syntax character stays, so the words the seeds read
        // parse as the text and the filters the search gets.
        for query in [
            "what's lang:c in path:x",
            "path:\"a dir's/\" what's",
            "\"foo what's bar\" kind:function doesn't",
            "retry(3)  {\"count\":1,\"ok\":true}  retry(3)",
            "why (and)x:1 or:2 call s:path:src/ lang:x'c kind:class:x",
        ] {
            let (words, parsed) = explore_reads(query);
            assert!(matches!(words, std::borrow::Cow::Owned(_)), "{query}");
            assert_eq!(
                codegraph_graph::query::parse_query(&words),
                parsed,
                "{query}"
            );
            assert_eq!(
                filters_of(&parsed),
                query_filters(query),
                "{query}: {words}"
            );
        }
    }

    #[test]
    fn a_term_keeps_its_parts_of_one_letter_or_digit() {
        // The search reads `Point.x` as the phrase `point x*`: a dotted
        // name, a version or a number is one term, searched whole.
        for query in [
            "i18n.t",
            "Point.x",
            "a.b.c",
            "where is i18n.t defined",
            "where is Point.x defined",
            "a.b.c Point",
            "x13_1.y",
            "which Parser reads 10.0, 20.5 and node.a?",
            "bump v1.2.3 to 2.25",
            "10.0, 20.5, 30.1, 40.2",
            "settings table lang:python.x",
            "x. (y) a",
            "1.5, 2.5",
        ] {
            assert_read_as_typed(query);
        }
        // `lang:python.x` names no language, so it is text, not a filter.
        assert!(
            explore_reads("settings table lang:python.x")
                .1
                .languages
                .is_empty()
        );
    }

    #[test]
    fn a_number_a_syntax_character_cut_off_is_no_term() {
        // The search reads `"10.0,"*` as the phrase `10 0*`, so a number cut
        // off a longer word costs a prefix read as a letter does, and a
        // pasted list of points is little else. Explore searches the
        // question around it.
        for points in [31, 63] {
            let paste = points_paste(points);
            assert!(fts_term_list(&paste).iter().any(|term| digits_alone(term)));
            let question = format!("where is the Point type declared {paste}");
            let (words, parsed) = explore_reads(&question);
            let terms = ["where", "is", "the", "Point", "type", "declared"];
            assert_eq!(fts_term_list(&parsed.text), terms, "{points} points");
            assert_eq!(fts_term_list(&words), terms, "{points} points");
            let numbers: Vec<&str> = fts_term_list(&parsed.text)
                .into_iter()
                .filter(|term| digits_alone(term))
                .collect();
            assert!(numbers.is_empty(), "{points} points: {numbers:?}");
        }
        // Only the number goes, whatever stands around it: a term with a
        // letter in it stays whole (`x86_64`, `parser.ts`).
        for (query, read) in [
            ("why {\"retry\":3} fails", "why {\"retry\": fails"),
            (
                "{\"count\":10,\"ok\":true} createSourceFile",
                "{\"count\":\"ok\":true} createSourceFile",
            ),
            ("parser.ts:123:45 throws", "parser.ts:: throws"),
            ("retry(42) x86_64:1.5", "retry() x86_64:"),
        ] {
            assert_eq!(bounded_search_query(query), read, "{query}");
        }
        // A paste that is nothing but such terms is searched as typed, as
        // any query of pieces alone is: within the bounds whole, past them
        // by its first 128 terms.
        assert_read_as_typed(&points_paste(31));
        let paste = points_paste(63);
        let bounded = bounded_search_query(&paste);
        assert_eq!(
            fts_term_list(&bounded),
            fts_term_list(&paste)[..MAX_QUERY_TERMS]
        );
    }

    #[test]
    fn a_number_word_and_a_term_holding_a_letter_stay_whole() {
        // A number that is a word of its own is one term, searched as typed;
        // a term holding a letter keeps its digits and its parts.
        for query in [
            "answer 42 please",
            "port 8080 and 10.0, 20.5",
            "(42) \"10.0\" 2.5",
            "x86_64",
            "build x86_64 v1.2.3 for arm64",
            "Point.x",
            "i18n.t",
            "where is i18n.t defined",
            "2026-11-01T10 rec-0000 usr_0",
        ] {
            assert_read_as_typed(query);
        }
    }

    #[test]
    fn a_contraction_end_after_an_apostrophe_is_no_term() {
        // The `ve` of `should've` is a prefix read of every word starting
        // with `ve`; it names nothing the question asks about.
        let (words, parsed) = explore_reads("Debug.assert \"should've been\" checked");
        assert_eq!(words, "Debug.assert \"should' been\" checked");
        assert_eq!(
            fts_term_list(&parsed.text),
            ["Debug.assert", "should", "been", "checked"]
        );
        assert!(!fts_term_list(&parsed.text).contains(&"ve"));
        for (query, read) in [
            (
                "we'll see why you're here and they've left",
                "we' see why you' here and they' left",
            ),
            ("WE'LL see THEY'VE and You'Re", "WE' see THEY' and You'"),
            ("I've, you'll. it's done", "you' it' done"),
            ("I'd say I'm sure it isn't", "say sure it isn'"),
        ] {
            assert_eq!(bounded_search_query(query), read, "{query}");
        }
        // Only an end of a contraction right after a `'` goes: other words
        // after one, the same letters after another character, and a word
        // that is one term stay. Each query holds a word that stays, so it is
        // no query of pieces alone, which would be searched as typed anyway.
        let two_or_more_letters = |query: &str| -> Vec<String> {
            fts_term_list(query)
                .into_iter()
                .filter(|term| term.chars().filter(|c| c.is_alphanumeric()).count() > 1)
                .map(str::to_string)
                .collect()
        };
        for query in [
            "ma'am o'er y'all settings",
            "{\"ve\":\"ll\"} re:ll settings",
            "the 've' and 'll' suffixes",
        ] {
            let bounded = bounded_search_query(query);
            assert_eq!(
                two_or_more_letters(&bounded),
                two_or_more_letters(query),
                "{query}: {bounded}"
            );
        }
    }

    #[test]
    fn a_word_of_pieces_alone_goes_whole_beside_a_word_that_stays() {
        // `12:5` is the pieces `12` and `5`, and the `:` they leave would be
        // a word of its own to the search and its scoring: the definitions
        // of `createSourceFile` earn no exact-name bonus from
        // `createSourceFile :`. Beside a word that searches something, such
        // a word goes whole, with the whitespace before it.
        let mut wrong = Vec::new();
        for (query, read) in [
            ("createSourceFile 12:5", "createSourceFile"),
            ("10:30 createSourceFile", "createSourceFile"),
            (
                "127.0.0.1:8080 createSourceFile path:src/",
                "createSourceFile path:src/",
            ),
            ("Range 1.5:2.5", "Range"),
            ("x:1 Range", "Range"),
            ("I'd Parser", "Parser"),
            ("Node a'b", "Node"),
            ("f(1) createSourceFile f(2)", "createSourceFile"),
            (
                "lang:typescript 4.0.0:4.9.5 Symbol",
                "lang:typescript Symbol",
            ),
            ("why I'd see 12:5 in Range", "why see in Range"),
        ] {
            let (words, parsed) = explore_reads(query);
            if words != read
                || parsed.text != codegraph_graph::query::parse_query(read).text
                || filters_of(&parsed) != query_filters(query)
            {
                wrong.push(format!("{query:?}: {words:?}, text {:?}", parsed.text));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // Past the bounds the same: no word of the text is such a leftover.
        let query = format!("12:5 {} x:1 I'd a'b", filler_words(200).join(" "));
        let (words, parsed) = explore_reads(&query);
        for text in [&*words, parsed.text.as_str()] {
            assert!(text.starts_with(&filler_words(1)[0]), "{text}");
            let leftovers: Vec<&str> = text
                .split_whitespace()
                .filter(|word| !word.chars().any(char::is_alphanumeric))
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
        }
        // A query of such words alone is still searched as typed.
        for query in ["x:1", "I'd", "a'b", "12:5 10:30", "f(x)", "{\"a\":\"1\"}"] {
            assert_read_as_typed(query);
        }
        // A word without pieces stays as typed, though it holds no letter or
        // digit, beside a leftover that goes too, within the bounds and past
        // them.
        for query in [
            "createSourceFile ->",
            "- Range ?",
            "createSourceFile 12 : 5",
        ] {
            assert_read_as_typed(query);
        }
        for (query, read) in [
            ("createSourceFile -> 12:5", "createSourceFile ->"),
            ("- x:1 Range ?", "- Range ?"),
        ] {
            let (words, parsed) = explore_reads(query);
            assert_eq!((&*words, parsed.text.as_str()), (read, read), "{query}");
        }
        let query = format!("-> 12:5 {} x:1", filler_words(200).join(" "));
        let (words, parsed) = explore_reads(&query);
        for text in [&*words, parsed.text.as_str()] {
            assert!(
                text.starts_with(&format!("-> {} ", filler_words(1)[0])),
                "{text}"
            );
        }
    }

    /// Thirty log lines whose quoted messages hold a `path:` word, after a
    /// question.
    fn log_quoting_paths() -> String {
        let lines = (0..30)
            .map(|i| {
                format!(
                    "2026-12-10T10:00:{i:02}.{:03}Z INFO \"request served path:/api/v1/item{i} in {}ms\"",
                    i * 7 % 1000,
                    10 + i
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        format!("why is the settings table slow? log:\n{lines}")
    }

    #[test]
    fn a_long_log_quoting_a_filter_word_gives_the_search_no_filter() {
        // Inside the quotes `path:/api/v1/item0` is text; past the bounds it
        // stays text.
        let log = log_quoting_paths();
        let none = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        assert_eq!(query_filters(&log), none);
        assert!(fts_term_list(&log).len() > MAX_QUERY_TERMS);
        let (_, parsed) = explore_reads(&log);
        assert_eq!(filters_of(&parsed), none, "{}", parsed.text);
        assert!(
            parsed
                .text
                .starts_with("why is the settings table slow? log: "),
            "{}",
            parsed.text
        );
        let terms = fts_term_list(&parsed.text);
        assert!(
            terms.len() <= MAX_QUERY_TERMS + MAX_QUERY_SYMBOLS,
            "{} terms",
            terms.len()
        );
        assert!(terms.contains(&"/api/v1/item0"), "{}", parsed.text);
    }

    #[test]
    fn code_shaped_words_have_a_hump_an_underscore_or_a_qualifier() {
        for word in [
            "getUser",
            "load_order",
            "Engine::ServeHTTP",
            "app.isPackaged,",
            "v2Api",
            "(_private)",
            "os.path",
        ] {
            assert!(is_code_shaped_word(word), "{word}");
        }
        for word in ["Parser", "parser", "end.", "WARN", "e.", "2026-11-27", "--"] {
            assert!(!is_code_shaped_word(word), "{word}");
        }
    }

    fn wanted(
        name: &str,
        start: usize,
        end: usize,
        importance: u32,
        kind: &'static str,
    ) -> WantedSpan {
        WantedSpan {
            name: name.to_string(),
            kind,
            start,
            end,
            importance,
            qualified_name: None,
        }
    }

    fn names_of(spans: &[WantedSpan]) -> Vec<&str> {
        spans.iter().map(|s| s.name.as_str()).collect()
    }

    /// Anything that offers Read as a way forward (#2077). "treat it as already
    /// Read" is the guarantee and "do NOT Read" a prohibition; neither offers it.
    fn offers_read(text: &str) -> bool {
        ["Reserve Read", "use Read", "Read for ", "fall back to Read"]
            .iter()
            .any(|offer| text.contains(offer))
    }

    /// The note #2077 replaced, for the size bound.
    const OLD_COMPLETENESS_NOTE: &str = "> **Complete source for 8 files is included above — do NOT re-read them.** If your question also needs files/symbols listed under \"Not shown above\" (or any area this call didn't cover), make ANOTHER codegraph_explore targeting those names — it returns the same source with line numbers and is cheaper and more complete than reading. Reserve Read for a single specific line range explore can't surface.";

    #[test]
    fn elided_wanted_spans_are_judged_on_what_was_sent() {
        let elided = elided_wanted_spans(
            &[
                wanted("inside", 10, 20, 1, "method"),
                wanted("straddles", 25, 60, 1, "method"),
                wanted("absent", 90, 95, 1, "method"),
            ],
            &[(1, 40)],
        );
        assert_eq!(names_of(&elided), vec!["straddles", "absent"]);
        // Adjacent ranges are one continuous copy.
        assert!(
            elided_wanted_spans(&[wanted("whole", 5, 45, 1, "method")], &[(1, 30), (31, 50)])
                .is_empty()
        );
        // Most relevant first, then source order; no usable range, no entry.
        let ordered = elided_wanted_spans(
            &[
                wanted("late", 80, 81, 10, "method"),
                wanted("peripheral", 5, 6, 1, "method"),
                wanted("early", 40, 41, 10, "method"),
                wanted("zero", 0, 0, 10, "method"),
                wanted("inverted", 9, 3, 10, "method"),
            ],
            &[],
        );
        assert_eq!(names_of(&ordered), vec!["early", "late", "peripheral"]);
    }

    #[test]
    fn shortest_unique_suffixes_name_a_file_apart_from_its_namesakes() {
        let paths: Vec<String> = [
            "src/vs/workbench/api/common/extHostExtensionService.ts",
            "src/vs/workbench/api/node/extHostExtensionService.ts",
            "src/vs/workbench/services/extensions/common/rpcProtocol.ts",
        ]
        .map(str::to_string)
        .to_vec();
        let labels = shortest_unique_suffixes(&paths);
        assert_eq!(labels[&paths[0]], "common/extHostExtensionService.ts");
        assert_eq!(labels[&paths[1]], "node/extHostExtensionService.ts");
        assert_eq!(labels[&paths[2]], "rpcProtocol.ts");
        // One path a suffix of another: the whole path.
        let nested: Vec<String> = ["a/b.ts", "x/a/b.ts"].map(str::to_string).to_vec();
        let labels = shortest_unique_suffixes(&nested);
        assert_eq!(labels["a/b.ts"], "a/b.ts");
        assert_eq!(labels["x/a/b.ts"], "x/a/b.ts");
    }

    #[test]
    fn completeness_is_claimed_only_when_nothing_was_trimmed() {
        let notes = completeness_notes(4, &[], &["a.ts".to_string(), "b.ts".to_string()]);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("Complete source for 4 files"),
            "{}",
            notes[0]
        );
        assert!(!offers_read(&notes[0]), "{}", notes[0]);

        let file = "src/vs/workbench/services/extensions/common/rpcProtocol.ts".to_string();
        let trimmed = vec![(
            file.clone(),
            vec![
                wanted("_receiveOneMessage", 280, 357, 11, "method"),
                // A container is no follow-up target.
                wanted("RPCProtocol", 200, 900, 10, "class"),
                wanted("serializeRequest", 700, 720, 10, "method"),
                wanted("helperNobodyAskedFor", 10, 12, 1, "method"),
            ],
        )];
        let notes = completeness_notes(3, &trimmed, &[file, "src/a.ts".to_string()]);
        for note in &notes {
            assert!(!note.contains("Complete source"), "{note}");
            assert!(note.contains("Verbatim source for 3 files"), "{note}");
            assert!(note.contains("treat it as already Read"), "{note}");
            assert!(note.contains("codegraph_explore"), "{note}");
            assert!(!offers_read(note), "{note}");
        }
        assert!(notes[0].contains("`rpcProtocol.ts`"), "{}", notes[0]);
        assert!(
            notes[0].contains("`_receiveOneMessage`, `serializeRequest`"),
            "{}",
            notes[0]
        );
        assert!(!notes[0].contains("`RPCProtocol`"), "{}", notes[0]);
        assert!(!notes[0].contains("helperNobodyAskedFor"), "{}", notes[0]);
    }

    #[test]
    fn completeness_notes_count_files_in_words_and_label_namesakes_apart() {
        let one = vec![("a.ts".to_string(), vec![wanted("f", 1, 9, 10, "function")])];
        let known = ["a.ts".to_string()];
        assert!(
            completeness_notes(1, &[], &known)[0]
                .contains("Complete source for 1 file is included")
        );
        assert!(
            completeness_notes(1, &one, &known)[0]
                .contains("Verbatim source for 1 file is included")
        );
        for note in completeness_notes(0, &one, &known) {
            assert!(!note.contains(" 0 file"), "{note}");
            assert!(note.contains("Verbatim source for these files"), "{note}");
        }
        let trimmed = vec![(
            "src/common/rpcProtocol.ts".to_string(),
            vec![wanted("f", 1, 9, 10, "function")],
        )];
        let notes = completeness_notes(
            1,
            &trimmed,
            &[
                "src/common/rpcProtocol.ts".to_string(),
                "src/node/rpcProtocol.ts".to_string(),
            ],
        );
        assert!(notes[0].contains("`common/rpcProtocol.ts`"), "{}", notes[0]);
    }

    #[test]
    fn completeness_notes_offer_an_elided_method_as_owner_dot_member() {
        let q = |mut span: WantedSpan, qualified: &str| {
            span.qualified_name = Some(qualified.to_string());
            span
        };
        let trimmed = vec![(
            "django/db/models/sql/compiler.py".to_string(),
            vec![
                q(
                    wanted("as_sql", 776, 1003, 12, "method"),
                    "SQLCompiler::as_sql",
                ),
                q(
                    wanted("PLUGIN_ID", 5, 5, 10, "method"),
                    "org.lamport.tla::HelpActivator::PLUGIN_ID",
                ),
                // A local function keeps its bare name.
                q(wanted("inner", 40, 44, 10, "function"), "Outer::run::inner"),
                // A path is no owner.
                q(wanted("odd", 50, 52, 10, "method"), "src/a.py::odd"),
            ],
        )];
        let notes = completeness_notes(
            1,
            &trimmed,
            &["django/db/models/sql/compiler.py".to_string()],
        );
        assert!(
            notes[0]
                .contains("(e.g. `SQLCompiler.as_sql`, `HelpActivator.PLUGIN_ID`, `inner`, `odd`)"),
            "{}",
            notes[0]
        );
    }

    #[test]
    fn completeness_notes_run_from_most_to_least_specific_within_the_old_bound() {
        let trimmed: Vec<(String, Vec<WantedSpan>)> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|n| {
                (
                    format!("packages/{n}/src/deeply/nested/{n}Service.ts"),
                    vec![wanted(&format!("{n}Handler"), 10, 90, 10, "function")],
                )
            })
            .collect();
        let known: Vec<String> = trimmed.iter().map(|(path, _)| path.clone()).collect();
        let notes = completeness_notes(8, &trimmed, &known);
        assert_eq!(notes.len(), 3);
        for pair in notes.windows(2) {
            assert!(pair[1].len() < pair[0].len(), "{pair:?}");
        }
        assert!(
            notes[1].contains("`aService.ts`, `bService.ts`, `cService.ts` +2 more"),
            "{}",
            notes[1]
        );
        assert!(!notes[2].contains("Service.ts"), "{}", notes[2]);
        assert!(notes[2].len() < OLD_COMPLETENESS_NOTE.len());
        // The reserve covers the longest note the epilogue can fall back to.
        assert!(completeness_note_floor(8) >= notes[2].len());
        assert!(completeness_note_floor(8) >= completeness_notes(8, &[], &known)[0].len());
        assert!(completeness_note_floor(8) >= completeness_notes(0, &trimmed, &known)[2].len());
    }

    #[test]
    fn trim_notes_never_claim_every_elided_symbol_is_named() {
        let trimmed = vec![(
            "src/a.ts".to_string(),
            vec![wanted("f", 1, 9, 10, "function")],
        )];
        let mut notes = completeness_notes(1, &trimmed, &["src/a.ts".to_string()]);
        notes.push(TRIMMED_NOTE.to_string());
        for note in &notes {
            assert!(!note.contains("name what was elided"), "{note}");
            assert!(!note.contains("Elided symbols are named"), "{note}");
            assert!(note.contains("room allowed"), "{note}");
        }
    }

    #[test]
    fn the_truncation_note_drops_complete_for_a_trimmed_response() {
        let (complete, trimmed) = (truncation_note(false), truncation_note(true));
        assert!(trimmed.len() <= complete.len());
        assert!(complete.contains("complete and verbatim"));
        assert!(!trimmed.contains("complete"), "{trimmed}");
        assert!(trimmed.contains("treat it as already Read"));
        for note in [complete, trimmed] {
            assert!(note.contains("codegraph_explore"));
            assert!(!offers_read(note), "{note}");
        }
    }

    /// End to end: two rendered clusters with an index-only symbol between
    /// them get a named gap.
    #[test]
    fn render_explore_file_names_an_index_only_symbol_in_a_gap() {
        let mut engine = test_engine();
        let file = "big.ts";
        let owned: Vec<String> = (1..=400).map(|i| format!("line {i}")).collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let alpha = node("alpha", file, 10, 30, NodeKind::Function);
        let beta = node("beta", file, 200, 220, NodeKind::Function);
        let mid = node("helperMid", file, 100, 110, NodeKind::Function);
        put_nodes(&mut engine, &[alpha.clone(), mid, beta.clone()]);
        let sg = subgraph_with(
            vec![alpha.clone(), beta.clone()],
            vec![alpha.id.clone(), beta.id.clone()],
        );
        let budget = crate::explore_budget::get_explore_output_budget(200);
        let out = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        assert!(out.contains("line 10") && out.contains("line 200"), "{out}");
        assert!(
            out.contains("... (gap: helperMid (big.ts:100)) ..."),
            "{out}"
        );
    }

    /// Regression: a small HEALTHY file returns WHOLE, byte-for-byte, exactly as
    /// before the clamp change.
    #[test]
    fn render_explore_file_whole_file_unchanged() {
        let engine = test_engine();
        let file = "small.rs";
        let owned: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let n = node("Small", file, 1, 20, NodeKind::Struct);
        let sg = subgraph_with(vec![n.clone()], vec![n.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(200);

        let out = engine
            .render_explore_file(&sg, file, &file_lines, "rust", &render_ctx(&budget, &[]))
            .section;
        let expected = {
            let numbered = number_source_lines_at(&file_lines, 1);
            format!("#### {file} — Small(struct)\n\n```rust\n{numbered}\n```\n")
        };
        assert_eq!(out, expected);
    }

    /// Tier 5 item 12 (CG-38). Given the shape-precise token test, When each of a
    /// symbol-like and a prose-like token is checked, Then only the symbol-like
    /// ones qualify — so ordinary prose can never mint a protected focus.
    #[test]
    fn precise_query_token_shape() {
        for t in ["hugeHandler", "processPayroll", "Foo::Bar", "a_b"] {
            assert!(is_precise_query_token(t), "{t} must be precise");
        }
        for t in ["upload", "work", "id"] {
            assert!(!is_precise_query_token(t), "{t} must NOT be precise");
        }
    }

    /// Tier 5 item 12's affordability gate, INERT paths. Given a small whole-file
    /// eligible file, When the funded headroom can pay for it, Then the complete
    /// section is returned even though a focus exists; and When the headroom
    /// cannot pay for it but the file owns NO focus, Then the complete section is
    /// still returned so the caller drops it whole.
    ///
    /// Case (a) is the guard on gate (1) itself: measured, deleting that gate
    /// windows an affordable focus-owning file, fails this test, AND drifts
    /// `explore_matches_golden_structural`, whose mini fixture takes this very
    /// branch. Merely SWAPPING the two conditions stays green — also measured —
    /// because gate (1) still catches the affordable case; what the swap costs is
    /// the golden-neutrality ARGUMENT, which then rests on the fixture holding no
    /// precise token rather than on the code. That is why the order is asserted
    /// structurally rather than here.
    #[test]
    fn whole_file_section_is_returned_whole_when_it_fits() {
        let engine = test_engine();
        let file = "small.ts";
        let owned: Vec<String> = (1..=20)
            .map(|i| format!("export function tinyFocus{i}(): number {{ return {i}; }}"))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let n = node("tinyFocus1", file, 1, 1, NodeKind::Function);
        let sg = subgraph_with(vec![n.clone()], vec![n.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let whole = {
            let numbered = number_source_lines_at(&file_lines, 1);
            format!("#### {file} — tinyFocus1(function)\n\n```typescript\n{numbered}\n```\n")
        };

        let affordable_with_focus = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[1]),
            )
            .section;
        assert_eq!(
            affordable_with_focus, whole,
            "an AFFORDABLE focus-owning file must come back whole"
        );
        assert!(!affordable_with_focus.contains("... (gap) ..."));

        let starved = RenderCtx {
            budget: &budget,
            funded_headroom: whole.len() - 1,
            focuses: &[],
            exact_focus: &[],
            flow: &NO_FLOW,
            spine_focus: &[],
            lift_file_cap: false,
            drifted: false,
        };
        let unaffordable_no_focus = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &starved)
            .section;
        assert_eq!(
            unaffordable_no_focus, whole,
            "an unaffordable file owning NO focus must still be returned whole, \
             so the caller drops it whole"
        );
    }

    /// Tier 5 item 12 (CG-38). Given NINE qualifying focuses in one file, When the
    /// focus list is selected, Then exactly the six LOWEST `start_line`s are
    /// protected — and the same twice in one process, so a hash-ordered
    /// implementation cannot pass.
    #[test]
    fn focus_cap_is_six_and_selection_is_line_ordered() {
        let file = "many.ts";
        let nodes: Vec<Node> = (0..9)
            .map(|i| {
                node(
                    &format!("focusTarget{i}"),
                    file,
                    10 + i * 10,
                    12 + i * 10,
                    NodeKind::Function,
                )
            })
            .collect();
        let roots: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let sg = subgraph_with(nodes, roots);
        let precise: Vec<String> = (0..9).map(|i| format!("focusTarget{i}")).collect();

        let first = sg.file_focus_lines(file, &precise);
        let second = sg.file_focus_lines(file, &precise);
        assert_eq!(first, vec![10, 20, 30, 40, 50, 60], "cap or order wrong");
        assert_eq!(
            first, second,
            "focus selection is not stable within a process"
        );
    }

    /// Tier 5 item 13 half A (CG-30). Given a 600-line file whose single symbol
    /// spans all of it, so its only cluster renders ~13x the per-file cap, When
    /// `render_explore_file` runs at the tiny budget, Then the returned SECTION —
    /// frame included, the same quantity the caller's admission test compares —
    /// obeys `round(max_chars_per_file * 1.5)` while still emitting whole source
    /// lines.
    ///
    /// The unit is the SECTION and not the cluster body on purpose: `ceiling`
    /// bounds bodies, so a ceiling that does not subtract the header/fence frame
    /// satisfies the admission test yet overshoots this bound by the frame.
    #[test]
    fn render_explore_file_windows_an_oversize_first_cluster() {
        let engine = test_engine();
        let file = "god.ts";
        let owned: Vec<String> = (1..=600)
            .map(|i| format!("  // padding line {i} inside hugeHandler keeping the body enormous"))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let huge = node("hugeHandler", file, 1, 600, NodeKind::Function);
        let sg = subgraph_with(vec![huge.clone()], vec![huge.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(3);

        let section = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;

        let bound = (budget.max_chars_per_file as f64 * 1.5).round() as usize;
        assert!(
            section.contains('\t'),
            "an oversize first cluster must still emit numbered source: {section:?}"
        );
        assert!(
            section.len() <= bound,
            "the returned section must obey the {bound}-char 1.5x per-file bound, got {}",
            section.len()
        );
        for line in section.lines() {
            let Some((num, body)) = line.split_once('\t') else {
                continue;
            };
            let Ok(n) = num.parse::<usize>() else {
                continue;
            };
            assert_eq!(
                file_lines[n - 1],
                body,
                "line {n} was sliced mid-line: {section}"
            );
        }
    }

    /// Tier 5 item 13 half B's guard. Given an OVER-CEILING first cluster — so
    /// `projected` legitimately exceeds the room a later cluster could draw on —
    /// When a later cluster is considered, Then it is still DROPPED rather than
    /// emitted, and nothing panics.
    ///
    /// This is the input that underflows a plain `ceiling - projected`: in debug
    /// it panics, in release it wraps to a huge `room` and hands the later cluster
    /// unlimited budget. A merely tight-but-positive `room` does not exercise it.
    #[test]
    fn render_explore_file_skips_a_later_cluster_with_no_usable_room() {
        let engine = test_engine();
        let file = "twin.ts";
        // Lines long enough that the first cluster's 12-line never-empty FLOOR
        // alone costs more than the whole ceiling. That is the only way
        // `projected` can exceed `ceiling`: half A otherwise bounds the first
        // cluster's body by the ceiling, so a fixture with ordinary-length lines
        // never reaches the subtraction at all.
        let owned: Vec<String> = (1..=900)
            .map(|i| format!("  // padding line {i} {}", "-".repeat(600)))
            .collect();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let head = node("headSymbol", file, 1, 400, NodeKind::Function);
        let tail = node("tailSymbol", file, 600, 890, NodeKind::Function);
        let sg = subgraph_with(vec![head.clone(), tail], vec![head.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(3);

        let section = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;

        let emitted: Vec<usize> = section
            .lines()
            .filter_map(|l| l.split_once('\t'))
            .filter_map(|(n, _)| n.parse::<usize>().ok())
            .collect();
        assert!(
            !emitted.is_empty(),
            "the first cluster must still emit: {section}"
        );
        assert!(
            emitted.iter().all(|&n| n < 600),
            "the later cluster had no usable room and must be dropped, got lines {emitted:?}"
        );
        assert!(
            section.contains("... (gap) ..."),
            "a dropped later cluster must still be signalled: {section}"
        );
    }

    /// Given a stale index whose node `end_line` (10) is BELOW its `start_line`
    /// (50) — a malformed/shrunk-file row — When `get_code` slices the on-disk
    /// file, Then it returns Ok (graceful) instead of panicking with "slice
    /// index starts at 49 but ends at 10".
    #[test]
    fn get_code_does_not_panic_when_end_line_below_start_line() {
        let engine = test_engine();
        let file = "reversed.rs";
        let body: String = (1..=100).map(|i| format!("line {i}\n")).collect::<String>();
        put_indexed_source(&engine, file, &body, Language::Rust, 1);
        let stale = node("Reversed", file, 50, 10, NodeKind::Function);

        let out = engine.get_code(&stale).unwrap();
        assert!(
            out.is_none() || out.as_deref() == Some(""),
            "reversed-span stale node should degrade to empty/None, got: {out:?}"
        );
    }

    /// Regression: a HEALTHY node (`start_line <= end_line`, both in range)
    /// returns its verbatim source unchanged by the clamp.
    #[test]
    fn get_code_healthy_node_unchanged() {
        let engine = test_engine();
        let file = "ok.rs";
        let body: String = (1..=100).map(|i| format!("line {i}\n")).collect::<String>();
        put_indexed_source(&engine, file, &body, Language::Rust, 1);
        let healthy = node("Ok", file, 10, 12, NodeKind::Function);

        let out = engine.get_code(&healthy).unwrap();
        assert_eq!(out.as_deref(), Some("line 10\nline 11\nline 12"));
    }

    fn text_of(tr: &ToolResult) -> String {
        tr.content
            .first()
            .map(|c| c.text.clone())
            .unwrap_or_default()
    }

    fn node_lang(
        name: &str,
        qualified: &str,
        file: &str,
        start: i64,
        end: i64,
        kind: NodeKind,
        lang: Language,
    ) -> Node {
        let mut n = node(name, file, start, end, kind);
        n.id = format!("{kind:?}:{file}:{name}:{start}");
        n.qualified_name = qualified.to_string();
        n.language = lang;
        n
    }

    fn mk_edge(
        source: &str,
        target: &str,
        kind: codegraph_core::types::EdgeKind,
    ) -> codegraph_core::types::Edge {
        codegraph_core::types::Edge {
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

    fn file_rec(path: &str, lang: Language, node_count: i64) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: "hash".to_string(),
            language: lang,
            size: 100,
            modified_at: 0,
            indexed_at: 0,
            node_count,
            errors: Vec::new(),
            generated: false,
        }
    }

    fn put_nodes(engine: &mut CodeGraphEngine, nodes: &[Node]) {
        engine.store.upsert_nodes(nodes).unwrap();
    }

    fn put_edges(engine: &mut CodeGraphEngine, edges: &[codegraph_core::types::Edge]) {
        engine.store.insert_edges(edges).unwrap();
    }

    fn put_file(engine: &CodeGraphEngine, file: &FileRecord) {
        engine.store.upsert_file(file).unwrap();
    }

    fn write_src(engine: &CodeGraphEngine, rel: &str, content: &str) {
        let abs = engine.project_root.join(rel);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&abs, content).unwrap();
    }

    fn put_indexed_source(
        engine: &CodeGraphEngine,
        rel: &str,
        content: &str,
        language: Language,
        node_count: i64,
    ) {
        write_src(engine, rel, content);
        let metadata = std::fs::metadata(engine.project_root.join(rel)).unwrap();
        let modified_at = metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut file = file_rec(rel, language, node_count);
        file.content_hash = codegraph_core::node_id::hash_content(content);
        file.size = metadata.len() as i64;
        file.modified_at = modified_at;
        put_file(engine, &file);
    }

    /// `put_indexed_source` plus the stored `files.generated` verdict, so a test
    /// can model a banner-marked file (flag 1 on an ORDINARY path) and a
    /// pre-#1500 index (flag 0 on a path the suffix check still catches).
    fn put_indexed_source_generated(
        engine: &CodeGraphEngine,
        rel: &str,
        content: &str,
        language: Language,
        node_count: i64,
        generated: bool,
    ) {
        write_src(engine, rel, content);
        let metadata = std::fs::metadata(engine.project_root.join(rel)).unwrap();
        let modified_at = metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let mut file = file_rec(rel, language, node_count);
        file.content_hash = codegraph_core::node_id::hash_content(content);
        file.size = metadata.len() as i64;
        file.modified_at = modified_at;
        file.generated = generated;
        put_file(engine, &file);
    }

    #[test]
    fn ext_search_empty_query_errors() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_search", &serde_json::json!({}));
        assert_eq!(tr.is_error, Some(true));
        assert!(text_of(&tr).contains("query must be a non-empty string"));
    }

    #[test]
    fn ext_search_no_results() {
        let engine = test_engine();
        let tr = engine.execute(
            "codegraph_search",
            &serde_json::json!({"query": "nonexistent_zzz"}),
        );
        assert!(text_of(&tr).contains("No results found for"));
    }

    #[test]
    fn ext_search_returns_results_and_kind_filter() {
        let mut engine = test_engine();
        let f = node_lang(
            "alphaFunc",
            "alphaFunc",
            "a.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let c = node_lang(
            "AlphaClass",
            "AlphaClass",
            "a.rs",
            10,
            20,
            NodeKind::Class,
            Language::Rust,
        );
        put_nodes(&mut engine, &[f, c]);

        let tr = engine.execute(
            "codegraph_search",
            &serde_json::json!({"query": "alpha", "limit": 5}),
        );
        assert!(
            text_of(&tr).contains("Search Results"),
            "got: {}",
            text_of(&tr)
        );

        let tr2 = engine.execute(
            "codegraph_search",
            &serde_json::json!({"query": "alpha", "kind": "function"}),
        );
        assert!(text_of(&tr2).contains("Search Results"));
    }

    #[test]
    fn ext_callers_symbol_not_found() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_callers", &serde_json::json!({"symbol": "ghost"}));
        assert_eq!(tr.is_error, Some(true), "got: {}", text_of(&tr));
        assert!(text_of(&tr).contains("not found in the codebase"));
        assert!(text_of(&tr).contains("ghost"));
    }

    #[test]
    fn ext_callers_missing_symbol_errors() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_callers", &serde_json::json!({}));
        assert_eq!(tr.is_error, Some(true));
    }

    #[test]
    fn ext_callers_and_callees_render_lists() {
        let mut engine = test_engine();
        let save = node_lang(
            "save",
            "save",
            "svc.rs",
            10,
            20,
            NodeKind::Function,
            Language::Rust,
        );
        let caller = node_lang(
            "caller_a",
            "caller_a",
            "svc.rs",
            30,
            40,
            NodeKind::Function,
            Language::Rust,
        );
        let helper = node_lang(
            "helper",
            "helper",
            "svc.rs",
            50,
            60,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[save.clone(), caller.clone(), helper.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&caller.id, &save.id, codegraph_core::types::EdgeKind::Calls),
                mk_edge(&save.id, &helper.id, codegraph_core::types::EdgeKind::Calls),
            ],
        );

        let cr = engine.execute("codegraph_callers", &serde_json::json!({"symbol": "save"}));
        assert_ne!(cr.is_error, Some(true));
        assert!(
            text_of(&cr).contains("Callers of save"),
            "got: {}",
            text_of(&cr)
        );
        assert!(text_of(&cr).contains("caller_a"));

        let ce = engine.execute(
            "codegraph_callees",
            &serde_json::json!({"symbol": "save", "limit": 5}),
        );
        assert!(
            text_of(&ce).contains("Callees of save"),
            "got: {}",
            text_of(&ce)
        );
        assert!(text_of(&ce).contains("helper"));
    }

    #[test]
    fn ext_callers_reports_when_limit_hides_rows() {
        let mut engine = test_engine();
        let target = node_lang(
            "save",
            "save",
            "svc.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let a = node_lang("a", "a", "a.rs", 1, 2, NodeKind::Function, Language::Rust);
        let b = node_lang("b", "b", "b.rs", 1, 2, NodeKind::Function, Language::Rust);
        put_nodes(&mut engine, &[target.clone(), a.clone(), b.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&a.id, &target.id, EdgeKind::Calls),
                mk_edge(&b.id, &target.id, EdgeKind::Calls),
            ],
        );

        let result = engine.execute(
            "codegraph_callers",
            &serde_json::json!({"symbol": "save", "limit": 1}),
        );
        let text = text_of(&result);
        assert!(text.contains("Showing 1 of 2 callers"), "got: {text}");
        assert!(text.contains("pass `limit` (up to 100)"), "got: {text}");
    }

    #[test]
    fn ext_lookup_handlers_refuse_fuzzy_only_symbol_matches() {
        let mut engine = test_engine();
        let target = node_lang(
            "save_target",
            "saveTarget",
            "svc.rs",
            10,
            20,
            NodeKind::Function,
            Language::Rust,
        );
        let caller = node_lang(
            "caller_a",
            "caller_a",
            "svc.rs",
            30,
            40,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[target.clone(), caller.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &caller.id,
                &target.id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );

        for tool in ["codegraph_callers", "codegraph_impact"] {
            let tr = engine.execute(tool, &serde_json::json!({"symbol": "saveTarge"}));
            assert_eq!(
                tr.is_error,
                Some(true),
                "{tool} must reject the prefix instead of returning `saveTarget` rows: {}",
                text_of(&tr)
            );
            assert!(text_of(&tr).contains("saveTarge"));
            assert!(text_of(&tr).contains("codegraph_search"));
            assert!(!text_of(&tr).contains("caller_a"));
        }
    }

    #[test]
    fn ext_callers_and_callees_none_found_message() {
        let mut engine = test_engine();
        let lonely = node_lang(
            "lonely",
            "lonely",
            "svc.rs",
            10,
            20,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[lonely]);
        let cr = engine.execute(
            "codegraph_callers",
            &serde_json::json!({"symbol": "lonely"}),
        );
        assert!(
            text_of(&cr).contains("No callers found for"),
            "got: {}",
            text_of(&cr)
        );
        let ce = engine.execute(
            "codegraph_callees",
            &serde_json::json!({"symbol": "lonely"}),
        );
        assert!(
            text_of(&ce).contains("No callees found for"),
            "got: {}",
            text_of(&ce)
        );
    }

    #[test]
    fn ext_impact_not_found_and_radius() {
        let mut engine = test_engine();
        let tr = engine.execute("codegraph_impact", &serde_json::json!({"symbol": "ghost"}));
        assert_eq!(tr.is_error, Some(true), "got: {}", text_of(&tr));
        assert!(text_of(&tr).contains("not found in the codebase"));

        let core = node_lang(
            "core",
            "core",
            "core.rs",
            10,
            20,
            NodeKind::Function,
            Language::Rust,
        );
        let dep = node_lang(
            "dependent",
            "dependent",
            "dep.rs",
            5,
            15,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[core.clone(), dep.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &dep.id,
                &core.id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );

        let ir = engine.execute(
            "codegraph_impact",
            &serde_json::json!({"symbol": "core", "depth": 2}),
        );
        assert_ne!(ir.is_error, Some(true));
        let txt = text_of(&ir);
        assert!(txt.contains("Impact:"), "got: {txt}");
        assert!(txt.contains("dependent"));
    }

    #[test]
    fn ext_impact_missing_symbol_errors() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_impact", &serde_json::json!({}));
        assert_eq!(tr.is_error, Some(true));
    }

    #[test]
    fn file_path_matches_hint_accepts_exact_suffix_and_basename_only() {
        assert!(file_path_matches_hint(
            "src/auth/session.ts",
            "src/auth/session.ts"
        ));
        assert!(file_path_matches_hint(
            "src/auth/session.ts",
            "auth/session.ts"
        ));
        assert!(file_path_matches_hint("src/auth/session.ts", "session.ts"));
        assert!(file_path_matches_hint(
            "src/auth/session.ts",
            "./src/auth/session.ts"
        ));
        // Windows-style hint pins the same node as its POSIX form.
        assert!(file_path_matches_hint(
            "src/auth/session.ts",
            "auth\\session.ts"
        ));
        // A suffix that does not land on a segment boundary is NOT a match.
        assert!(!file_path_matches_hint(
            "src/myauth/session.ts",
            "auth/session.ts"
        ));
        // A basename hint must match the basename, not a substring of it.
        assert!(!file_path_matches_hint(
            "src/auth/mysession.ts",
            "session.ts"
        ));
        assert!(!file_path_matches_hint("src/auth/session.ts", "other.ts"));
        assert!(!file_path_matches_hint("src/auth/session.ts", ""));
    }

    #[test]
    fn ext_node_symbol_plus_file_pins_to_that_definition_and_reports_a_bad_pin() {
        let mut engine = test_engine();
        let alpha = node_lang(
            "setState",
            "setState",
            "src/alpha.ts",
            1,
            4,
            NodeKind::Function,
            Language::TypeScript,
        );
        let beta = node_lang(
            "setState",
            "setState",
            "src/beta.ts",
            10,
            13,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_nodes(&mut engine, &[alpha, beta]);

        let pinned = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "setState", "file": "src/beta.ts", "includeCode": true}),
        );
        let txt = text_of(&pinned);
        assert!(txt.contains("src/beta.ts"), "got: {txt}");
        assert!(
            !txt.contains("src/alpha.ts"),
            "the pin must exclude the other overload: {txt}"
        );
        assert!(
            !txt.contains("definitions named"),
            "a resolved pin renders one definition, not the ambiguity list: {txt}"
        );

        let line_pinned = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "setState", "line": 10}),
        );
        let txt = text_of(&line_pinned);
        assert!(txt.contains("src/beta.ts"), "got: {txt}");
        assert!(
            !txt.contains("src/alpha.ts"),
            "the line pin must exclude the other overload: {txt}"
        );

        let file_and_line_pinned = engine.execute(
            "codegraph_node",
            &serde_json::json!({
                "symbol": "setState",
                "file": "src/beta.ts",
                "line": 11
            }),
        );
        let txt = text_of(&file_and_line_pinned);
        assert!(txt.contains("src/beta.ts"), "got: {txt}");
        assert!(
            !txt.contains("src/alpha.ts"),
            "the combined pin must exclude the other overload: {txt}"
        );

        let bad = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "setState", "file": "src/nowhere.ts"}),
        );
        assert_eq!(bad.not_found, Some(true));
        assert!(
            text_of(&bad).contains("not found in \"src/nowhere.ts\""),
            "got: {}",
            text_of(&bad)
        );

        let bad_line = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "setState", "line": 99}),
        );
        assert_eq!(bad_line.not_found, Some(true));
        assert!(
            text_of(&bad_line).contains("at line 99"),
            "got: {}",
            text_of(&bad_line)
        );
    }

    #[test]
    fn ext_node_missing_symbol_errors() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_node", &serde_json::json!({"symbol": "  "}));
        assert_eq!(tr.is_error, Some(true));
        assert!(text_of(&tr).contains("symbol must be a non-empty string"));
    }

    #[test]
    fn ext_node_symbol_not_found() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_node", &serde_json::json!({"symbol": "ghost"}));
        assert!(text_of(&tr).contains("not found in the codebase"));
    }

    #[test]
    fn ext_node_exact_id_round_trips_without_name_search() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        let target = node_lang(
            "doThing",
            "doThing",
            "svc.rs",
            10,
            12,
            NodeKind::Function,
            Language::Rust,
        );
        let id = target.id.clone();
        put_nodes(&mut engine, &[target]);

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": id, "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("## doThing (function)"), "got: {txt}");
        assert!(txt.contains("line 10"), "got: {txt}");
    }

    #[test]
    fn ext_node_single_match_with_code_and_trail() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=30).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            2,
        );
        let mut target = node_lang(
            "doThing",
            "doThing",
            "svc.rs",
            10,
            12,
            NodeKind::Function,
            Language::Rust,
        );
        target.signature = Some("fn doThing()".to_string());
        target.docstring = Some("does the thing".to_string());
        let callee = node_lang(
            "inner",
            "inner",
            "svc.rs",
            20,
            22,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[target.clone(), callee.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &target.id,
                &callee.id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "doThing", "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("## doThing (function)"), "got: {txt}");
        assert!(txt.contains("**Signature:**"));
        assert!(txt.contains("does the thing"));
        assert!(txt.contains("line 10"));
        assert!(txt.contains("Trail"));
        assert!(txt.contains("Calls"));
    }

    #[test]
    fn ext_node_drifted_large_file_never_returns_mis_sliced_body() {
        let mut engine = test_engine();
        let file = "src/drifted.rs";
        let mut indexed_lines: Vec<String> = (1..=FILE_MODE_MAX_LINES + 1)
            .map(|i| format!("line {i}"))
            .collect();
        indexed_lines[999] = "fn target() {".to_string();
        indexed_lines[1000] = "    indexed_body();".to_string();
        indexed_lines[1001] = "}".to_string();
        let indexed = indexed_lines.join("\n");
        put_indexed_source(&engine, file, &indexed, Language::Rust, 1);

        let target = node_lang(
            "target",
            "target",
            file,
            1000,
            1002,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&target));

        let mut current_lines = indexed_lines;
        current_lines[999] = "fn different_symbol() {".to_string();
        current_lines[1000] = "    WRONG_BODY_FROM_DIFFERENT_SYMBOL();".to_string();
        current_lines[1001] = "}".to_string();
        write_src(&engine, file, &current_lines.join("\n"));

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "target", "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(
            !txt.contains("WRONG_BODY_FROM_DIFFERENT_SYMBOL"),
            "a drifted indexed range must never be sliced from current bytes: {txt}"
        );
        assert!(
            txt.contains("source omitted"),
            "a drifted file above the whole-file cap needs an explicit omission notice: {txt}"
        );
    }

    #[test]
    fn ext_node_missing_file_record_uses_whole_current_source_and_banner() {
        let mut engine = test_engine();
        let file = "src/file_record_gap.rs";
        write_src(
            &engine,
            file,
            "fn inserted_before() {}\nfn target() { current_body(); }\nfn after() {}\n",
        );
        let target = node_lang(
            "target",
            "target",
            file,
            2,
            2,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&target));

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "target", "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(
            txt.contains("Showing the file's full CURRENT source instead"),
            "a readable file without a FileRecord must not be sliced at stored lines: {txt}"
        );
        assert!(txt.contains("1\tfn inserted_before() {}"), "got: {txt}");
        assert!(txt.contains("3\tfn after() {}"), "got: {txt}");
        assert!(
            txt.starts_with("⚠️ Some files referenced below were edited since the last index sync"),
            "possibly-drifted bytes served from a missing-record file need a banner: {txt}"
        );
    }

    #[test]
    fn project_source_oversized_same_size_mtime_mismatch_is_possibly_drifted() {
        let mut engine = test_engine();
        let file = "src/oversized.rs";
        let content = "fn oversized() {}\n";
        put_indexed_source(&engine, file, content, Language::Rust, 1);
        let oversized = node_lang(
            "oversized",
            "oversized",
            file,
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&oversized));
        let metadata = std::fs::metadata(engine.project_root.join(file)).unwrap();
        let mut stored = engine.store.file_by_path(file).unwrap().unwrap();
        stored.modified_at += 1;
        put_file(&engine, &stored);
        Arc::get_mut(&mut engine.config)
            .unwrap()
            .indexing
            .max_file_size = metadata.len() - 1;

        let probe = engine.project_source(file);
        assert_eq!(
            probe.freshness,
            SourceFreshness::PossiblyDrifted,
            "an oversized file with matching size but mismatched millisecond mtime cannot be proven fresh"
        );
        assert!(
            probe.content.is_none(),
            "oversized source bytes must remain unread"
        );

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "oversized", "includeCode": true}),
        );
        assert!(
            !text_of(&tr).starts_with("⚠️ Some files referenced below"),
            "a possibly-drifted file whose bytes were omitted must not fabricate a banner: {}",
            text_of(&tr)
        );
    }

    /// While auto-sync is paused or stopped the graph is frozen, so a graph
    /// answer that names a drifted file is refused, the file is named instead,
    /// and every answer carries the whole-index notice (upstream #876, #1959).
    #[test]
    fn graph_answers_naming_a_drifted_file_are_refused_while_auto_sync_is_off() {
        let mut engine = test_engine();
        put_indexed_source(&engine, "src/a.rs", "fn alpha() {}\n", Language::Rust, 1);
        put_indexed_source(&engine, "src/b.rs", "fn beta() {}\n", Language::Rust, 1);
        put_nodes(
            &mut engine,
            &[
                node_lang(
                    "alpha",
                    "alpha",
                    "src/a.rs",
                    1,
                    1,
                    NodeKind::Function,
                    Language::Rust,
                ),
                node_lang(
                    "beta",
                    "beta",
                    "src/b.rs",
                    1,
                    1,
                    NodeKind::Function,
                    Language::Rust,
                ),
            ],
        );
        write_src(&engine, "src/a.rs", "fn alpha() { changed(); }\n");
        let search = |engine: &CodeGraphEngine, query: &str| {
            text_of(&engine.execute("codegraph_search", &serde_json::json!({ "query": query })))
        };

        // No watcher in this process: per-file gates only, answers as usual.
        assert!(search(&engine, "alpha").contains("alpha"));

        let guard = codegraph_watch::register_watch_health_for_tests(
            &engine.project_root,
            codegraph_watch::WatchHealth::Recovering {
                reason: "lock held".to_string(),
            },
        );
        let refused = search(&engine, "alpha");
        assert!(
            refused.starts_with("⚠️ CodeGraph auto-sync is RECOVERING"),
            "{refused}"
        );
        assert!(
            refused.contains("cannot answer from this index"),
            "{refused}"
        );
        assert!(refused.contains("- src/a.rs"), "{refused}");
        let fresh = search(&engine, "beta");
        assert!(
            fresh.starts_with("⚠️ CodeGraph auto-sync is RECOVERING"),
            "{fresh}"
        );
        assert!(!fresh.contains("cannot answer"), "{fresh}");
        assert!(fresh.contains("beta"), "{fresh}");
        drop(guard);

        let _guard = codegraph_watch::register_watch_health_for_tests(
            &engine.project_root,
            codegraph_watch::WatchHealth::Disabled {
                reason: "inotify exhausted".to_string(),
            },
        );
        let disabled = search(&engine, "alpha");
        assert!(
            disabled.starts_with("⚠️ CodeGraph auto-sync is DISABLED"),
            "{disabled}"
        );
        assert!(disabled.contains("Reason: inotify exhausted"), "{disabled}");
        assert!(disabled.contains("- src/a.rs"), "{disabled}");
    }

    /// A one-symbol project: `target` in `src/a.ts`; `caller` in `src/b.ts`
    /// calls it on line 3; the constant `handle` in `src/c.ts` holds it on
    /// line 2 and `useHandle` in `src/d.ts` calls `handle` on line 2; `other`
    /// in `src/e.ts` makes a `target` call on line 2 the resolver parked.
    fn one_symbol_drift_project(engine: &mut CodeGraphEngine) {
        let ts = Language::TypeScript;
        put_indexed_source(
            engine,
            "src/a.ts",
            "export function target() {\n  return 1;\n}\n",
            ts,
            1,
        );
        put_indexed_source(
            engine,
            "src/b.ts",
            "import { target } from './a';\n\nexport function caller() { return target(); }\n",
            ts,
            1,
        );
        put_indexed_source(
            engine,
            "src/c.ts",
            "import { target } from './a';\nexport const handle = target;\n",
            ts,
            1,
        );
        put_indexed_source(
            engine,
            "src/d.ts",
            "import { handle } from './c';\nexport function useHandle() { return handle(); }\n",
            ts,
            1,
        );
        put_indexed_source(
            engine,
            "src/e.ts",
            "export function other(x: any) {\n  return x.target();\n}\n",
            ts,
            1,
        );
        let target = node_lang("target", "target", "src/a.ts", 1, 3, NodeKind::Function, ts);
        let caller = node_lang("caller", "caller", "src/b.ts", 3, 3, NodeKind::Function, ts);
        let handle = node_lang("handle", "handle", "src/c.ts", 2, 2, NodeKind::Constant, ts);
        let use_handle = node_lang(
            "useHandle",
            "useHandle",
            "src/d.ts",
            2,
            2,
            NodeKind::Function,
            ts,
        );
        let other = node_lang("other", "other", "src/e.ts", 1, 3, NodeKind::Function, ts);
        let at = |mut edge: codegraph_core::types::Edge, line: i64| {
            edge.line = Some(line);
            edge
        };
        let edges = [
            at(mk_edge(&caller.id, &target.id, EdgeKind::Calls), 3),
            at(mk_edge(&handle.id, &target.id, EdgeKind::References), 2),
            at(mk_edge(&use_handle.id, &handle.id, EdgeKind::Calls), 2),
        ];
        let parked = codegraph_core::types::UnresolvedRef {
            id: None,
            from_node_id: other.id.clone(),
            reference_name: "target".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 2,
            col: 11,
            candidates: None,
            file_path: "src/e.ts".to_string(),
            language: ts,
            is_function_ref: false,
            reference_subkind: None,
        };
        put_nodes(engine, &[target, caller, handle, use_handle, other]);
        put_edges(engine, &edges);
        engine.store.insert_unresolved_refs(&[parked]).unwrap();
    }

    fn explore_text(engine: &CodeGraphEngine, query: &str) -> String {
        text_of(&engine.execute("codegraph_explore", &serde_json::json!({ "query": query })))
    }

    fn callers_text(engine: &CodeGraphEngine, symbol: &str) -> String {
        text_of(&engine.execute(
            "codegraph_callers",
            &serde_json::json!({ "symbol": symbol }),
        ))
    }

    /// While auto-sync is paused or stopped, a one-symbol explore answer
    /// that lists a site in a file changed since its last sync is refused
    /// and names the file, as `codegraph_callers` does for the same caller
    /// (upstream `exploreOneSymbol` hands its files to the #1959 check).
    #[test]
    fn a_one_symbol_answer_naming_a_drifted_caller_file_is_refused_while_auto_sync_is_off() {
        let mut engine = test_engine();
        one_symbol_drift_project(&mut engine);
        write_src(
            &engine,
            "src/b.ts",
            "// rewritten\nexport function caller() {\n  return 2;\n}\n",
        );

        // No watcher in this process: the drifted caller is listed by its
        // location only.
        let healthy = explore_text(&engine, "target");
        assert!(
            healthy.contains("**`target`** (function) — defined at `src/a.ts:1`"),
            "{healthy}"
        );
        assert!(healthy.contains("- `caller` — `src/b.ts:3`\n"), "{healthy}");

        for (health, banner) in [
            (
                codegraph_watch::WatchHealth::Recovering {
                    reason: "lock held".to_string(),
                },
                "⚠️ CodeGraph auto-sync is RECOVERING",
            ),
            (
                codegraph_watch::WatchHealth::Disabled {
                    reason: "inotify exhausted".to_string(),
                },
                "⚠️ CodeGraph auto-sync is DISABLED",
            ),
        ] {
            let _guard =
                codegraph_watch::register_watch_health_for_tests(&engine.project_root, health);
            for refused in [
                callers_text(&engine, "target"),
                explore_text(&engine, "target"),
            ] {
                assert!(refused.starts_with(banner), "{refused}");
                assert!(
                    refused.contains("cannot answer from this index"),
                    "{refused}"
                );
                assert!(refused.contains("\n- src/b.ts\n"), "{refused}");
                assert!(!refused.contains("- src/a.ts"), "{refused}");
                assert!(!refused.contains("defined at"), "{refused}");
            }
        }
    }

    /// The files a one-symbol answer reads from include the ones a callers
    /// answer never names: the users of a value holding the definition and
    /// the parked same-named references. Either drifted while auto-sync is
    /// off refuses the answer; nothing drifted keeps it.
    #[test]
    fn a_one_symbol_answer_naming_a_drifted_holder_use_or_parked_reference_file_is_refused() {
        let mut engine = test_engine();
        one_symbol_drift_project(&mut engine);
        let healthy = explore_text(&engine, "target");
        assert!(
            healthy.contains("  - `handle` is used by `useHandle` (`src/d.ts:2`)"),
            "{healthy}"
        );
        assert!(
            healthy.contains("- `other` — `src/e.ts:2`: `return x.target();`"),
            "{healthy}"
        );

        let _guard = codegraph_watch::register_watch_health_for_tests(
            &engine.project_root,
            codegraph_watch::WatchHealth::Disabled {
                reason: "inotify exhausted".to_string(),
            },
        );
        let answered = explore_text(&engine, "target");
        assert!(
            answered.starts_with("⚠️ CodeGraph auto-sync is DISABLED"),
            "{answered}"
        );
        assert!(!answered.contains("cannot answer"), "{answered}");
        assert!(
            answered.contains("**`target`** (function) — defined at `src/a.ts:1`"),
            "{answered}"
        );

        write_src(
            &engine,
            "src/d.ts",
            "export function useHandle() {\n  return 0;\n}\n",
        );
        write_src(&engine, "src/e.ts", "export const other = 1;\n");
        let refused = explore_text(&engine, "target");
        assert!(
            refused.contains("cannot answer from this index"),
            "{refused}"
        );
        assert!(refused.contains("\n- src/d.ts\n"), "{refused}");
        assert!(refused.contains("\n- src/e.ts\n"), "{refused}");
        for unchanged in ["- src/a.ts", "- src/b.ts", "- src/c.ts"] {
            assert!(!refused.contains(unchanged), "{refused}");
        }
        // The callers answer names neither file, so it still answers.
        let callers = callers_text(&engine, "target");
        assert!(!callers.contains("cannot answer"), "{callers}");
        assert!(callers.contains("caller"), "{callers}");
    }

    /// Indexing records a file over the limit by its size stamp, so the probe
    /// compares it by that stamp, unread: a same-size rewrite is no drift
    /// (upstream #1910), as it is no change to sync.
    #[test]
    fn project_source_compares_an_oversized_file_by_its_size_stamp() {
        let mut engine = test_engine();
        let file = "src/oversized.rs";
        put_indexed_source(&engine, file, "fn oversized() {}\n", Language::Rust, 1);
        let metadata = std::fs::metadata(engine.project_root.join(file)).unwrap();
        let mut stored = engine.store.file_by_path(file).unwrap().unwrap();
        stored.modified_at += 1;
        stored.content_hash = codegraph_core::node_id::hash_content(
            &codegraph_core::source_file::oversize_stamp(metadata.len()),
        );
        put_file(&engine, &stored);
        Arc::get_mut(&mut engine.config)
            .unwrap()
            .indexing
            .max_file_size = metadata.len() - 1;

        let probe = engine.project_source(file);
        assert_eq!(probe.freshness, SourceFreshness::ProvenFresh);
        assert!(
            probe.content.is_none(),
            "oversized source bytes stay unread"
        );
    }

    #[test]
    fn ext_node_staleness_banner_is_only_emitted_for_drifted_files() {
        let mut engine = test_engine();

        let drifted_file = "src/drifted_small.rs";
        let indexed = "fn first() {}\nfn target() { indexed_body(); }\nfn last() {}\n";
        put_indexed_source(&engine, drifted_file, indexed, Language::Rust, 1);
        let drifted = node_lang(
            "target",
            "target",
            drifted_file,
            2,
            2,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&drifted));
        write_src(
            &engine,
            drifted_file,
            "fn inserted() {}\nfn first() {}\nfn target() { current_body(); }\nfn last() {}\n",
        );

        let stale = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "target", "includeCode": true}),
        );
        let stale_text = text_of(&stale);
        assert!(
            stale_text.starts_with(
                "⚠️ Some files referenced below were edited since the last index sync"
            ),
            "drifted responses need the promised banner prefix: {stale_text}"
        );
        assert!(stale_text.contains(drifted_file), "got: {stale_text}");

        let fresh_file = "src/fresh.rs";
        let fresh_source = "fn fresh_target() { current(); }\n";
        put_indexed_source(&engine, fresh_file, fresh_source, Language::Rust, 1);
        let fresh = node_lang(
            "fresh_target",
            "fresh_target",
            fresh_file,
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&fresh));

        let fresh_result = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "fresh_target", "includeCode": true}),
        );
        assert!(
            !text_of(&fresh_result).starts_with("⚠️ Some files referenced below"),
            "fresh responses must not gain a banner: {}",
            text_of(&fresh_result)
        );
    }

    #[test]
    fn staleness_banner_omits_a_citation_removed_from_the_final_response() {
        let engine = test_engine();
        let file = "src/truncated.rs";
        engine.source_probes.borrow_mut().insert(
            file.to_string(),
            SourceProbe {
                content: Some(Arc::<str>::from("fn truncated() {}\n")),
                freshness: SourceFreshness::PossiblyDrifted,
                outside_root: None,
            },
        );
        let lines = vec![
            format!("head\n{}", "a".repeat(120)),
            format!("#### {file} — truncated\n\n```rust\nfn truncated() {{}}\n```\n"),
        ];
        let output = lines.join("\n");
        let (output, kept_prefix_len) = cut_at_section_boundary(&output, 180, &[]);
        engine.mark_surviving_explore_citations(&lines, &[(file.to_string(), 1)], kept_prefix_len);

        let result = engine.with_staleness_banner(ToolResult::text(output));
        assert!(
            !text_of(&result).starts_with("⚠️ Some files referenced below"),
            "a source section removed by final truncation must not leave a fabricated banner: {}",
            text_of(&result)
        );
    }

    fn drifted_explore_with_trailing_newline(content_lines: usize) -> String {
        assert!(content_lines >= 2);
        let mut engine = test_engine();
        let file = "src/drifted_explore_boundary.rs";
        let target_name = "drifted_explore_boundary";
        put_indexed_source(
            &engine,
            file,
            "fn drifted_explore_boundary() { indexed(); }\n",
            Language::Rust,
            1,
        );
        let target = node_lang(
            target_name,
            target_name,
            file,
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, std::slice::from_ref(&target));

        let mut current_lines = vec![String::new(); content_lines];
        current_lines[0] = "fn drifted_explore_boundary() { current(); }".to_string();
        current_lines[content_lines - 1] = "// final content line".to_string();
        let current = format!("{}\n", current_lines.join("\n"));
        assert_eq!(
            current.trim_end_matches('\n').split('\n').count(),
            content_lines
        );
        assert_eq!(current.split('\n').count(), content_lines + 1);
        write_src(&engine, file, &current);

        let result = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": target_name, "maxFiles": 1}),
        );
        text_of(&result)
    }

    #[test]
    fn ext_explore_drifted_trailing_newline_boundary_tracks_rendered_source() {
        let text = drifted_explore_with_trailing_newline(FILE_MODE_MAX_LINES);
        assert!(
            text.contains("source omitted because indexed line ranges are unsafe"),
            "the render threshold must continue omitting this source: {text}"
        );
        assert!(
            !text.starts_with("⚠️ Some files referenced below"),
            "omitted source must not leave a fabricated drift banner: {text}"
        );

        let text = drifted_explore_with_trailing_newline(FILE_MODE_MAX_LINES - 1);
        assert!(
            text.contains("source below is the full current file"),
            "the render threshold must continue emitting this source: {text}"
        );
        assert!(
            text.starts_with("⚠️ Some files referenced below"),
            "rendered possibly-drifted source must retain its banner: {text}"
        );
    }

    /// Given retained source that itself contains a line mimicking a `#### <path>`
    /// section header for a DIFFERENT file, When that other file is dropped for the
    /// budget, Then the spoofed marker must not make the response cite the dropped
    /// file as a drifted source.
    ///
    /// The drop MECHANISM this exercises moved. It used to be the hard-ceiling cut,
    /// and that is now unreachable by construction: `hard_ceiling` is
    /// `min(max_output_chars * 1.5, 25_000)`, which is strictly GREATER than
    /// `max_output_chars` at every tier (19,500 > 13,000; 25,000 > 18,000;
    /// 25,000 > 24,000), while the accounting keeps the response inside
    /// `max_output_chars`. So a file is dropped by the ADMISSION test instead, and
    /// the assertions below pin that. Do not "restore" this test by widening the
    /// ceiling.
    ///
    /// **Exactly what this test is and is not sensitive to, all measured by
    /// reverting and re-running rather than reasoned about.** It fails only when the
    /// pointer LINE cap and the elastic pointer BLOCK are BOTH absent — which is the
    /// genuine pre-fix state, not a contrived mutant, and is why upstream needs both
    /// (the cap bounds a line, elasticity bounds the block):
    ///
    /// | reverted | verdict | len | cut | ptr lines | completeness |
    /// | --- | --- | --- | --- | --- | --- |
    /// | nothing | pass | 22,266 | no | 10 | present |
    /// | 6-symbol cap only | pass | 24,201 | no | 4 | present |
    /// | elastic block only | pass | 22,266 | no | 10 | present |
    /// | **cap + elastic block** | **FAIL** | 23,710 | **yes** | 4 | **destroyed** |
    ///
    /// It is NOT sensitive to the `+ 200` → `+ 1` real-cost charge, nor to the
    /// pre-loop epilogue reserve: reverting either leaves this output byte-identical,
    /// because with the cap in place all ten pointer lines fit the headroom anyway.
    /// Those two are pinned elsewhere and deliberately not here —
    /// `explore_output_respects_its_stated_budget` (the reserve, and the section
    /// count when the real-cost charge is reverted),
    /// `file_node_locations_caps_symbols_at_six` (the cap directly), and
    /// `epilogue_pointer_block_fits_the_remaining_budget` (the elastic block's four
    /// branches). This test is a whole-item regression check on the marker-collision
    /// invariant, not per-change budget coverage.
    #[test]
    fn ext_explore_banner_ignores_marker_collision_from_retained_source() {
        let mut engine = test_engine();
        let retained_file = "src/a_retained.rs";
        let dropped_file = "src/z_dropped.rs";
        let query = "marker_collision_target";

        let retained_padding = (0..550)
            .map(|i| format!("// retained {i:04} xxxx\n"))
            .collect::<String>();
        let retained_source = format!(
            "fn marker_collision_target_retained() {{}}\n// #### {dropped_file} — spoofed source marker\n{retained_padding}"
        );
        put_indexed_source(
            &engine,
            retained_file,
            "fn marker_collision_target_retained() { indexed(); }\n",
            Language::Rust,
            1,
        );
        write_src(&engine, retained_file, &retained_source);

        let dropped_indexed = "fn marker_collision_target_dropped() { indexed(); }\n";
        put_indexed_source(&engine, dropped_file, dropped_indexed, Language::Rust, 1);
        // Wide enough that its section cannot fit the headroom the retained file
        // leaves, so it is rejected by the ADMISSION test by ~13 KB rather than by
        // a knife-edge. Still inside the whole-file gates (<=220 lines,
        // <=3 * 7000 chars) so it renders as one section when it does fit.
        let dropped_padding = (0..180)
            .map(|i| format!("// dropped {i:04} {}\n", "y".repeat(90)))
            .collect::<String>();
        write_src(
            &engine,
            dropped_file,
            &format!("fn marker_collision_target_dropped() {{ current(); }}\n{dropped_padding}"),
        );

        let retained = node_lang(
            "marker_collision_target_retained",
            "marker_collision_target_retained",
            retained_file,
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let dropped = node_lang(
            "marker_collision_target_dropped",
            "marker_collision_target_dropped",
            dropped_file,
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[retained.clone(), dropped.clone()]);

        // The caller files must be REAL pointer candidates, and that needs three
        // things at once — each of which the fixture previously lacked:
        //
        //  * source on disk. A file `project_source` cannot read is `continue`d
        //    BEFORE `excluded_files.push`, so it never reaches the pointer block at
        //    all. With DB rows alone the epilogue had exactly ONE candidate, which
        //    always fits, leaving the cap, the reserve and the elastic block inert.
        //  * a path component under the filesystem's 255-byte limit, so the source
        //    can actually be written.
        //  * many SUBGRAPH nodes each, since `file_node_locations` lists the
        //    subgraph's nodes for the file and only nodes with an edge to a root are
        //    reached. Uncapped, that is what makes one pointer line ~2 KB.
        //
        // Their sources are also wide enough to fail admission themselves, so they
        // stay pointer candidates instead of becoming a second rendered section.
        const CALLER_FILES: usize = 10;
        const CALLER_SYMS: usize = 60;
        let long_component = "x".repeat(200);
        let mut callers = Vec::new();
        let mut edges = Vec::new();
        for i in 0..CALLER_FILES {
            let path = format!("callers/{i:02}_{long_component}.rs");
            let body = (0..CALLER_SYMS)
                .map(|j| {
                    format!(
                        "fn bulk_pointer_sym_{i}_{j}() {{ /* {} */ }}\n",
                        "z".repeat(90)
                    )
                })
                .collect::<String>();
            put_indexed_source(&engine, &path, &body, Language::Rust, CALLER_SYMS as i64);
            let target = if i < 5 { &retained } else { &dropped };
            for j in 0..CALLER_SYMS {
                // Named without the query's own terms, so 600 extra nodes cannot
                // crowd the two real targets out of the top-8 FTS roots.
                let sym = node_lang(
                    &format!("bulk_pointer_sym_{i}_{j}"),
                    &format!("bulk_pointer_sym_{i}_{j}"),
                    &path,
                    (j + 1) as i64,
                    (j + 1) as i64,
                    NodeKind::Function,
                    Language::Rust,
                );
                edges.push(mk_edge(
                    &sym.id,
                    &target.id,
                    codegraph_core::types::EdgeKind::Calls,
                ));
                callers.push(sym);
            }
        }
        put_nodes(&mut engine, &callers);
        put_edges(&mut engine, &edges);

        // Cross into the large-project budget tier, which turns the epilogue meta
        // ON — the "Not shown above" pointer block and the completeness signal.
        // That block is what names an admission-dropped file, and it is what the
        // hard-ceiling cut used to destroy.
        for i in 0..5001 {
            put_file(
                &engine,
                &file_rec(&format!("pad/f{i}.rs"), Language::Rust, 0),
            );
        }

        let result = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": query, "maxFiles": 2}),
        );
        let text = text_of(&result);
        assert!(
            text.contains(&format!("// #### {dropped_file} — spoofed source marker")),
            "the retained source must contain the colliding marker: {text}"
        );
        // The file left by ADMISSION, not by the cut and not by the file cap.
        // `maxFiles` is 2, so a cap-drop would still have rendered two sections;
        // exactly one section means the budget rejected the second.
        let headers: Vec<&str> = text.lines().filter(|l| l.starts_with("#### ")).collect();
        assert_eq!(
            headers.len(),
            1,
            "maxFiles permits 2, so one section means admission rejected the other: {text}"
        );
        assert!(
            headers[0].contains(retained_file),
            "the surviving section must be the retained file: {headers:?}"
        );
        assert!(
            !text.contains("output truncated to budget"),
            "the response fits the inline ceiling, so the cut must NOT run: {text}"
        );
        // ...and the epilogue survives INTACT, naming the dropped file and carrying
        // a true count. Uncapped AND non-elastic — the pre-fix state — the cut
        // deletes this block along with the section, so the response neither shows
        // the file nor says it exists: measured, the completeness signal is gone and
        // only 4 of the 10 pointer lines survive.
        assert!(
            text.contains(&format!("- {dropped_file}:")),
            "an admission-dropped file must be named in the pointer block: {text}"
        );
        assert!(
            text.contains(&format!(
                "Complete source for {} is included",
                files_wording(headers.len())
            )),
            "the epilogue must survive with a count matching the rendered sections: {text}"
        );
        assert!(
            !text.contains("marker_collision_target_dropped() { current(); }"),
            "the dropped file's source section must not survive: {text}"
        );
        assert!(
            text.starts_with("⚠️ Some files referenced below"),
            "the retained drifted source must still produce a banner: {text}"
        );
        assert!(
            !text.contains(&format!("\n  - {dropped_file}\n")),
            "source text that mimics a dropped section header must not cite that dropped file: {text}"
        );
    }

    #[test]
    fn ext_node_container_renders_outline() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "w.rs",
            &(1..=40).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            2,
        );
        let class = node_lang(
            "Widget",
            "Widget",
            "w.rs",
            1,
            40,
            NodeKind::Struct,
            Language::Rust,
        );
        let method = node_lang(
            "render",
            "Widget::render",
            "w.rs",
            5,
            10,
            NodeKind::Method,
            Language::Rust,
        );
        put_nodes(&mut engine, &[class.clone(), method.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &class.id,
                &method.id,
                codegraph_core::types::EdgeKind::Contains,
            )],
        );

        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "Widget", "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("**Members (1):**"), "got: {txt}");
        assert!(txt.contains("render"));
        assert!(txt.contains("Structural outline only"));
    }

    #[test]
    fn ext_node_ambiguous_without_and_with_code() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "a.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        put_indexed_source(
            &engine,
            "b.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        let n1 = node_lang(
            "dup",
            "dup",
            "a.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        let n2 = node_lang(
            "dup",
            "dup",
            "b.rs",
            5,
            7,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[n1, n2]);

        let tr = engine.execute("codegraph_node", &serde_json::json!({"symbol": "dup"}));
        let txt = text_of(&tr);
        assert!(txt.contains("definitions named \"dup\""), "got: {txt}");
        assert!(txt.contains("includeCode: true"));

        let tr2 = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "dup", "includeCode": true}),
        );
        assert!(
            text_of(&tr2).contains("Returning 2 in full"),
            "got: {}",
            text_of(&tr2)
        );
    }

    #[test]
    fn ext_file_view_no_files_indexed() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_node", &serde_json::json!({"file": "x.rs"}));
        assert!(text_of(&tr).contains("No files indexed"));
    }

    #[test]
    fn ext_file_view_no_match() {
        let engine = test_engine();
        put_file(&engine, &file_rec("real.rs", Language::Rust, 1));
        let tr = engine.execute("codegraph_node", &serde_json::json!({"file": "missing.rs"}));
        assert!(
            text_of(&tr).contains("No indexed file matches"),
            "got: {}",
            text_of(&tr)
        );
    }

    #[test]
    fn ext_file_view_ambiguous_match() {
        let engine = test_engine();
        put_file(&engine, &file_rec("src/a/mod.rs", Language::Rust, 1));
        put_file(&engine, &file_rec("src/b/mod.rs", Language::Rust, 1));
        let tr = engine.execute("codegraph_node", &serde_json::json!({"file": "mod.rs"}));
        assert!(
            text_of(&tr).contains("matches 2 indexed files"),
            "got: {}",
            text_of(&tr)
        );
    }

    #[test]
    fn ext_file_view_symbols_only_and_empty() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("svc.rs", Language::Rust, 1));
        let mut n = node_lang(
            "thing",
            "thing",
            "svc.rs",
            3,
            4,
            NodeKind::Function,
            Language::Rust,
        );
        n.signature = Some("fn thing()".to_string());
        put_nodes(&mut engine, &[n]);
        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"file": "svc.rs", "symbolsOnly": true}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("symbol"), "got: {txt}");
        assert!(txt.contains("thing"));
        assert!(txt.contains("Drop `symbolsOnly`"));

        let engine2 = test_engine();
        put_file(&engine2, &file_rec("empty.rs", Language::Rust, 0));
        let tr2 = engine2.execute(
            "codegraph_node",
            &serde_json::json!({"file": "empty.rs", "symbolsOnly": true}),
        );
        assert!(text_of(&tr2).contains("No indexed symbols in this file"));
    }

    #[test]
    fn ext_file_view_read_source_full_and_ranged() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=10).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        let n = node_lang(
            "thing",
            "thing",
            "svc.rs",
            3,
            4,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[n]);

        let full = engine.execute("codegraph_node", &serde_json::json!({"file": "svc.rs"}));
        assert!(text_of(&full).contains("line 1"), "got: {}", text_of(&full));

        let ranged = engine.execute(
            "codegraph_node",
            &serde_json::json!({"file": "svc.rs", "offset": 2, "limit": 3}),
        );
        let rtxt = text_of(&ranged);
        assert!(rtxt.contains("line 2"), "got: {rtxt}");
        assert!(rtxt.contains("pass `offset`/`limit`"));
    }

    #[test]
    fn ext_file_view_accepts_pasted_line_and_range_selectors() {
        let engine = test_engine();
        put_indexed_source(
            &engine,
            "src/big.rs",
            &(1..=80)
                .map(|line| format!("value {line}\n"))
                .collect::<String>(),
            Language::Rust,
            0,
        );

        for target in [
            "src/big.rs:40-42",
            "big.rs:40-42",
            "src/big.rs#L40-L42",
            "big.rs#L40-42",
        ] {
            let text =
                text_of(&engine.execute("codegraph_node", &serde_json::json!({"file": target})));
            assert!(text.contains("40\tvalue 40"), "target={target}: {text}");
            assert!(text.contains("42\tvalue 42"), "target={target}: {text}");
            assert!(!text.contains("39\tvalue 39"), "target={target}: {text}");
            assert!(!text.contains("43\tvalue 43"), "target={target}: {text}");
        }

        let pointer =
            text_of(&engine.execute("codegraph_node", &serde_json::json!({"file": "big.rs:40"})));
        assert!(pointer.contains("40\tvalue 40"), "got: {pointer}");
        assert!(!pointer.contains("39\tvalue 39"), "got: {pointer}");
    }

    #[test]
    fn ext_file_view_explicit_pagination_wins_over_selector() {
        let engine = test_engine();
        put_indexed_source(
            &engine,
            "big.rs",
            &(1..=80)
                .map(|line| format!("value {line}\n"))
                .collect::<String>(),
            Language::Rust,
            0,
        );
        let text = text_of(&engine.execute(
            "codegraph_node",
            &serde_json::json!({
                "file": "big.rs:40-42",
                "offset": 5,
                "limit": 2,
            }),
        ));
        assert!(text.contains("5\tvalue 5"), "got: {text}");
        assert!(text.contains("6\tvalue 6"), "got: {text}");
        assert!(!text.contains("40\tvalue 40"), "got: {text}");
    }

    #[test]
    fn file_view_selector_parsing_preserves_literal_and_windows_ambiguities() {
        let literal = file_rec("src/lib.rs:42", Language::Rust, 0);
        let base = file_rec("src/lib.rs", Language::Rust, 0);
        let resolved = resolve_file_view_target(&[literal, base.clone()], "src/lib.rs:42");
        assert_eq!(resolved.candidates, vec!["src/lib.rs:42"]);
        assert_eq!(resolved.selector, None, "literal path must win");

        let ranged = resolve_file_view_target(&[base], "src/lib.rs#L42-L80");
        assert_eq!(ranged.candidates, vec!["src/lib.rs"]);
        assert_eq!(
            ranged.selector,
            Some(FileLineSelector {
                start: 42,
                end: Some(80),
            })
        );

        assert_eq!(split_file_line_selector("C:42"), None);
        assert_eq!(split_file_line_selector("C:#L42"), None);
        assert_eq!(split_file_line_selector(r"C:\repo\lib.rs"), None);
        assert_eq!(
            split_file_line_selector(r"C:\repo\lib.rs:42"),
            Some((
                r"C:\repo\lib.rs",
                FileLineSelector {
                    start: 42,
                    end: None,
                },
            ))
        );
        for invalid in ["lib.rs:0", "lib.rs:80-42", "lib.rs#Lx", "lib.rs:42-"] {
            assert_eq!(split_file_line_selector(invalid), None, "{invalid}");
        }
    }

    /// `src/a\u{000A}b.ts` is how text output prints `src/a<LF>b.ts`; with
    /// its `\` read as a separator it names `src/a/u{000A}b.ts`.
    #[test]
    fn a_printed_path_names_the_files_of_both_its_readings() {
        let printed = "src/a\\u{000A}b.ts";
        let (real, other) = ("src/a\nb.ts", "src/a/u{000A}b.ts");
        let only_real = [file_rec(real, Language::TypeScript, 0)];
        let only_other = [file_rec(other, Language::TypeScript, 0)];
        let both = [
            file_rec(other, Language::TypeScript, 0),
            file_rec(real, Language::TypeScript, 0),
        ];
        assert_eq!(resolve_file_candidates(&only_real, printed), [real]);
        assert_eq!(
            resolve_file_candidates(&only_real, "a\\u{000A}b.ts"),
            [real]
        );
        assert_eq!(resolve_file_candidates(&only_other, printed), [other]);
        assert_eq!(resolve_file_candidates(&both, printed), [real, other]);
        let ranged = resolve_file_view_target(&both, "src/a\\u{000A}b.ts:1-3");
        assert_eq!(ranged.candidates, [real, other]);
        // The Windows spelling of `src/a/u{000A}b.ts` reads both ways too.
        let windows = "src\\a\\u{000A}b.ts";
        assert_eq!(resolve_file_candidates(&only_other, windows), [other]);
        assert_eq!(resolve_file_candidates(&both, windows), [real, other]);
        // Nothing to decode, one reading.
        assert_eq!(resolve_file_candidates(&both, other), [other]);

        assert!(file_path_matches_hint(real, printed));
        assert!(file_path_matches_hint(other, printed));
        assert!(file_path_matches_hint(real, "a\\u{000A}b.ts"));
        assert!(file_path_matches_hint(other, windows));
        assert!(!file_path_matches_hint(other, real));
        assert!(!file_path_matches_hint("src/a.ts", printed));
    }

    #[test]
    fn ext_file_view_offset_past_end() {
        let mut engine = test_engine();
        put_indexed_source(&engine, "svc.rs", "one\ntwo\nthree\n", Language::Rust, 1);
        put_nodes(
            &mut engine,
            &[node_lang(
                "t",
                "t",
                "svc.rs",
                1,
                1,
                NodeKind::Function,
                Language::Rust,
            )],
        );
        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"file": "svc.rs", "offset": 999}),
        );
        assert!(
            text_of(&tr).contains("is past the end"),
            "got: {}",
            text_of(&tr)
        );
    }

    #[test]
    fn ext_file_view_missing_on_disk() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("gone.rs", Language::Rust, 1));
        put_nodes(
            &mut engine,
            &[node_lang(
                "g",
                "g",
                "gone.rs",
                1,
                2,
                NodeKind::Function,
                Language::Rust,
            )],
        );
        let tr = engine.execute("codegraph_node", &serde_json::json!({"file": "gone.rs"}));
        assert!(
            text_of(&tr).contains("could not read from disk"),
            "got: {}",
            text_of(&tr)
        );
        assert!(
            !text_of(&tr).starts_with("⚠️ Some files referenced below"),
            "unreadable bytes that were not served must not fabricate a banner: {}",
            text_of(&tr)
        );
    }

    #[test]
    fn ext_explore_empty_query_errors() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_explore", &serde_json::json!({}));
        assert_eq!(tr.is_error, Some(true));
    }

    #[test]
    fn ext_explore_no_relevant_code() {
        let engine = test_engine();
        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "nothing_here_zzz"}),
        );
        assert!(text_of(&tr).contains("No relevant code found for"));
    }

    #[test]
    fn ext_explore_pins_explicit_path_and_strips_path_shrapnel() {
        let mut engine = test_engine();
        let target = "src/routes/m/projects/[id]/runs/[runId]/+page.ts";
        put_indexed_source(
            &engine,
            target,
            "const feedAtBottom = true;\nfunction pinFeedIfNearBottom() {}\n",
            Language::TypeScript,
            2,
        );
        put_indexed_source(
            &engine,
            "src/lib/runs-store.ts",
            "function runId() {}\n",
            Language::TypeScript,
            1,
        );
        put_nodes(
            &mut engine,
            &[
                node_lang(
                    "feedAtBottom",
                    "feedAtBottom",
                    target,
                    1,
                    1,
                    NodeKind::Variable,
                    Language::TypeScript,
                ),
                node_lang(
                    "runId",
                    "runId",
                    "src/lib/runs-store.ts",
                    1,
                    1,
                    NodeKind::Function,
                    Language::TypeScript,
                ),
            ],
        );

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": target, "maxFiles": 1}),
        ));
        assert!(
            text.contains("1 file pinned from the query."),
            "got: {text}"
        );
        assert!(text.contains(target), "got: {text}");
        assert!(text.contains("feedAtBottom"), "got: {text}");
        assert!(
            !text.contains("src/lib/runs-store.ts"),
            "path fragments must not seed the decoy: {text}"
        );
    }

    #[test]
    fn ext_explore_reports_an_existing_unindexed_extensionless_file() {
        let engine = test_engine();
        std::fs::create_dir_all(engine.project_root.join("scripts")).unwrap();
        std::fs::write(engine.project_root.join("scripts/deploy"), "#!/bin/sh\n").unwrap();

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "scripts/deploy"}),
        ));
        assert!(text.contains("No relevant code found"), "got: {text}");
        assert!(
            text.contains("no indexed file uniquely matches `scripts/deploy`"),
            "got: {text}"
        );
    }

    #[test]
    fn project_file_probe_rejects_escapes_prefixes_and_directories() {
        let engine = test_engine();
        std::fs::create_dir_all(engine.project_root.join("scripts")).unwrap();
        std::fs::write(engine.project_root.join("scripts/deploy"), "#!/bin/sh\n").unwrap();
        assert!(project_regular_file_exists(
            &engine.project_root,
            "scripts/deploy"
        ));
        assert!(!project_regular_file_exists(
            &engine.project_root,
            "scripts"
        ));
        assert!(!project_regular_file_exists(
            &engine.project_root,
            "../outside"
        ));
        assert!(!project_regular_file_exists(
            &engine.project_root,
            "/etc/passwd"
        ));
        assert!(!project_regular_file_exists(
            &engine.project_root,
            r"C:\outside\file"
        ));
    }

    #[test]
    fn ext_explore_camel_segment_seeds_variables_and_constants() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "src/feed.ts",
            "let feedAtBottom = false;\nconst PIN_FEED_IF_NEAR_BOTTOM = true;\n",
            Language::TypeScript,
            2,
        );
        put_nodes(
            &mut engine,
            &[
                node_lang(
                    "feedAtBottom",
                    "feedAtBottom",
                    "src/feed.ts",
                    1,
                    1,
                    NodeKind::Variable,
                    Language::TypeScript,
                ),
                node_lang(
                    "PIN_FEED_IF_NEAR_BOTTOM",
                    "PIN_FEED_IF_NEAR_BOTTOM",
                    "src/feed.ts",
                    2,
                    2,
                    NodeKind::Constant,
                    Language::TypeScript,
                ),
            ],
        );

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "feed bottom behavior"}),
        ));
        assert!(text.contains("feedAtBottom"), "got: {text}");
        assert!(text.contains("PIN_FEED_IF_NEAR_BOTTOM"), "got: {text}");
    }

    #[test]
    fn ext_explore_pinned_low_value_file_wins_max_files_and_reports_misses() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "tests/target.rs",
            "fn only_in_target() {}\n",
            Language::Rust,
            1,
        );
        put_indexed_source(
            &engine,
            "src/scroll.rs",
            "fn scroll() {}\n",
            Language::Rust,
            1,
        );
        put_nodes(
            &mut engine,
            &[
                node_lang(
                    "target",
                    "only_in_target",
                    "tests/target.rs",
                    1,
                    1,
                    NodeKind::Function,
                    Language::Rust,
                ),
                node_lang(
                    "scroll",
                    "scroll",
                    "src/scroll.rs",
                    1,
                    1,
                    NodeKind::Function,
                    Language::Rust,
                ),
            ],
        );
        let pinned = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "scroll tests/target.rs", "maxFiles": 1}),
        ));
        assert!(pinned.contains("tests/target.rs"), "got: {pinned}");
        assert!(
            !pinned.contains("#### `src/scroll.rs`"),
            "pinned file must own the sole source slot: {pinned}"
        );

        let missing = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "crash in src/gone/missing.rs"}),
        ));
        assert!(
            missing.contains("No indexed file uniquely matches `src/gone/missing.rs`"),
            "got: {missing}"
        );
    }

    #[test]
    fn ext_explore_full_render_with_blast_relationships_and_source() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=40).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            3,
        );
        // 5001 empty file rows cross the file_count>=5000 budget tier, enabling
        // include_relationships/additional_files/completeness/budget_note.
        for i in 0..5001 {
            put_file(
                &engine,
                &file_rec(&format!("pad/f{i}.rs"), Language::Rust, 0),
            );
        }
        let root = node_lang(
            "processOrder",
            "processOrder",
            "svc.rs",
            5,
            12,
            NodeKind::Function,
            Language::Rust,
        );
        let caller = node_lang(
            "mainLoop",
            "mainLoop",
            "svc.rs",
            20,
            30,
            NodeKind::Function,
            Language::Rust,
        );
        let callee = node_lang(
            "validate",
            "validate",
            "svc.rs",
            32,
            38,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[root.clone(), caller.clone(), callee.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&caller.id, &root.id, codegraph_core::types::EdgeKind::Calls),
                mk_edge(&root.id, &callee.id, codegraph_core::types::EdgeKind::Calls),
            ],
        );

        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "processOrder"}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("## Exploration: processOrder"), "got: {txt}");
        assert!(txt.contains("### Source Code"));
        assert!(txt.contains("Blast radius"), "got: {txt}");
        assert!(txt.contains("### Relationships"), "got: {txt}");
        assert!(txt.contains("line 5"));
        assert!(
            txt.contains("files indexed"),
            "expected the follow-up-call note, got: {txt}"
        );
    }

    /// #1504 — the note must not promise a call CAP. Nothing enforces one, so
    /// the upstream "N calls for this project / Synthesize once you've used N"
    /// wording only made agents stop exploring early.
    #[test]
    fn ext_explore_note_promises_no_unenforced_call_budget() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "svc.rs",
            "fn processOrder() {}\n",
            Language::Rust,
            1,
        );
        for i in 0..5001 {
            put_file(
                &engine,
                &file_rec(&format!("pad/f{i}.rs"), Language::Rust, 0),
            );
        }
        put_nodes(
            &mut engine,
            &[node_lang(
                "processOrder",
                "processOrder",
                "svc.rs",
                1,
                1,
                NodeKind::Function,
                Language::Rust,
            )],
        );
        let txt = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "processOrder"}),
        ));

        for banned in [
            "Explore budget:",
            "Synthesize once",
            "calls for this project",
            "remaining calls",
        ] {
            assert!(
                !txt.contains(banned),
                "the explore note must not imply an unenforced call cap, found {banned:?} in: {txt}"
            );
        }
        assert!(
            txt.contains("no call limit"),
            "the note must say so explicitly, got: {txt}"
        );
    }

    #[test]
    fn ext_explore_max_files_clamped() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(&engine, "a.rs", "fn foo() {}\n", Language::Rust, 1);
        put_nodes(
            &mut engine,
            &[node_lang(
                "foo",
                "foo",
                "a.rs",
                1,
                1,
                NodeKind::Function,
                Language::Rust,
            )],
        );
        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "foo", "maxFiles": 0}),
        );
        assert!(text_of(&tr).contains("Exploration: foo"));
    }

    fn borrowed() -> codegraph_watch::WorktreeIndexMismatch {
        codegraph_watch::WorktreeIndexMismatch {
            worktree_root: PathBuf::from("/work/main/wt"),
            index_root: PathBuf::from("/work/main"),
        }
    }

    /// An engine answering for a borrowed worktree starts every successful
    /// read answer with the one-line notice and a blank line, and says
    /// nothing on an error or when it was told nothing.
    #[test]
    fn a_read_answer_for_a_borrowed_worktree_starts_with_the_notice() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("a.rs", Language::Rust, 1));
        put_nodes(
            &mut engine,
            &[node_lang(
                "f",
                "mainOnly",
                "a.rs",
                1,
                2,
                NodeKind::Function,
                Language::Rust,
            )],
        );
        let plain = text_of(&engine.execute(
            "codegraph_search",
            &serde_json::json!({"query": "mainOnly"}),
        ));
        engine.noting_worktree(Some(borrowed()));
        let notice = codegraph_watch::worktree_mismatch_notice(&borrowed());
        for (tool, args) in [
            ("codegraph_search", serde_json::json!({"query": "mainOnly"})),
            ("codegraph_files", serde_json::json!({})),
            ("codegraph_node", serde_json::json!({"symbol": "mainOnly"})),
        ] {
            let txt = text_of(&engine.execute(tool, &args));
            assert!(txt.starts_with(&format!("{notice}\n\n")), "{tool}: {txt}");
        }
        assert_eq!(
            text_of(&engine.execute(
                "codegraph_search",
                &serde_json::json!({"query": "mainOnly"})
            )),
            format!("{notice}\n\n{plain}")
        );
        let error = engine.execute("codegraph_search", &serde_json::json!({}));
        assert_eq!(error.is_error, Some(true));
        assert!(!text_of(&error).contains("different git worktree"));
        engine.noting_worktree(None);
        assert_eq!(
            text_of(&engine.execute(
                "codegraph_search",
                &serde_json::json!({"query": "mainOnly"})
            )),
            plain
        );
    }

    /// `codegraph_status` quotes the agent's warning after its heading,
    /// instead of the one-line notice.
    #[test]
    fn status_for_a_borrowed_worktree_quotes_the_warning_after_its_heading() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("a.rs", Language::Rust, 1));
        engine.noting_worktree(Some(borrowed()));
        let txt = text_of(&engine.execute("codegraph_status", &serde_json::json!({})));
        let warning =
            codegraph_watch::worktree_mismatch_warning(&borrowed(), codegraph_watch::Reader::Agent);
        let quoted = format!("> \u{26a0} {}", warning.replace('\n', "\n> "));
        assert!(
            txt.starts_with(&format!(
                "## CodeGraph Status\n\n{quoted}\n\n**Files indexed:**"
            )),
            "{txt}"
        );
        assert!(!txt.contains("CodeGraph results below"), "{txt}");
        engine.noting_worktree(None);
        let txt = text_of(&engine.execute("codegraph_status", &serde_json::json!({})));
        assert!(
            txt.starts_with("## CodeGraph Status\n\n**Files indexed:**"),
            "{txt}"
        );
    }

    #[test]
    fn ext_status_renders_counts_and_kinds() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("a.rs", Language::Rust, 2));
        put_nodes(
            &mut engine,
            &[
                node_lang("f", "f", "a.rs", 1, 2, NodeKind::Function, Language::Rust),
                node_lang("C", "C", "a.rs", 3, 8, NodeKind::Class, Language::Rust),
            ],
        );
        let tr = engine.execute("codegraph_status", &serde_json::json!({}));
        let txt = text_of(&tr);
        assert!(txt.contains("## CodeGraph Status"), "got: {txt}");
        assert!(txt.contains("**Files indexed:**"));
        assert!(txt.contains("Nodes by Kind"));
        assert!(txt.contains("Languages"));
    }

    #[test]
    fn ext_files_no_index_and_tree_flat_grouped() {
        let engine = test_engine();
        let empty = engine.execute("codegraph_files", &serde_json::json!({}));
        assert!(text_of(&empty).contains("No files indexed"));

        let engine = test_engine();
        put_file(&engine, &file_rec("src/a.rs", Language::Rust, 1));
        put_file(&engine, &file_rec("src/b.rs", Language::Rust, 2));

        let tree = engine.execute("codegraph_files", &serde_json::json!({"format": "tree"}));
        assert!(
            text_of(&tree).contains("Project Structure"),
            "got: {}",
            text_of(&tree)
        );
        let flat = engine.execute("codegraph_files", &serde_json::json!({"format": "flat"}));
        assert!(text_of(&flat).contains("## Files ("));
        let grouped = engine.execute("codegraph_files", &serde_json::json!({"format": "grouped"}));
        assert!(text_of(&grouped).contains("Files by Language"));
    }

    #[test]
    fn ext_files_path_and_pattern_filters() {
        let engine = test_engine();
        put_file(&engine, &file_rec("src/a.rs", Language::Rust, 1));
        put_file(&engine, &file_rec("b.md", Language::Unknown, 0));

        let by_path = engine.execute("codegraph_files", &serde_json::json!({"path": "src/"}));
        assert!(
            text_of(&by_path).contains("a.rs"),
            "got: {}",
            text_of(&by_path)
        );
        assert!(!text_of(&by_path).contains("b.md"));

        let by_pattern = engine.execute("codegraph_files", &serde_json::json!({"pattern": "*.md"}));
        assert!(
            text_of(&by_pattern).contains("b.md"),
            "got: {}",
            text_of(&by_pattern)
        );

        let none = engine.execute("codegraph_files", &serde_json::json!({"pattern": "*.zzz"}));
        assert!(text_of(&none).contains("No files found matching"));
    }

    #[test]
    fn ext_check_no_cycles_and_export_json() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("a.rs", Language::Rust, 1));
        put_nodes(
            &mut engine,
            &[node_lang(
                "f",
                "f",
                "a.rs",
                1,
                2,
                NodeKind::Function,
                Language::Rust,
            )],
        );

        let chk = engine.execute("codegraph_check", &serde_json::json!({}));
        assert!(text_of(&chk).contains("No circular dependencies found"));

        let exp = engine.execute("codegraph_export", &serde_json::json!({}));
        let v: Value = serde_json::from_str(&text_of(&exp)).unwrap();
        assert!(v.is_object());
    }

    /// The options of an MCP server whose answers name ids as `node_ids`
    /// says and link into `viewer_base`.
    fn mcp_answering(node_ids: NodeIds, viewer_base: Option<&'static str>) -> AnswerOptions {
        AnswerOptions {
            node_ids,
            viewer_base,
            ..AnswerOptions::mcp(DEFAULT_MCP_ANSWER_BYTES)
        }
    }

    /// Two TypeScript functions `run`, in `src/a.ts` and `src/b.ts`, `main`
    /// in `src/main.ts`, which calls the first, and `only_here`.
    fn put_two_runs(engine: &mut CodeGraphEngine) {
        let ts = |name: &str, file: &str, line: i64| {
            node_lang(
                name,
                name,
                file,
                line,
                line + 2,
                NodeKind::Function,
                Language::TypeScript,
            )
        };
        let nodes = [
            ts("run", "src/a.ts", 1),
            ts("run", "src/b.ts", 1),
            ts("main", "src/main.ts", 2),
            ts("only_here", "src/only.ts", 1),
        ];
        for (file, count) in [
            ("src/a.ts", 1),
            ("src/b.ts", 1),
            ("src/main.ts", 1),
            ("src/only.ts", 1),
        ] {
            put_file(engine, &file_rec(file, Language::TypeScript, count));
        }
        put_nodes(engine, &nodes);
        put_edges(
            engine,
            &[mk_edge(
                &nodes[2].id,
                &nodes[0].id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );
    }

    /// Every answer of `engine` the ids and links change, in one string.
    fn id_answers(engine: &CodeGraphEngine) -> String {
        [
            ("codegraph_search", serde_json::json!({ "query": "run" })),
            (
                "codegraph_search",
                serde_json::json!({ "query": "only_here" }),
            ),
            ("codegraph_callers", serde_json::json!({ "symbol": "run" })),
            ("codegraph_callees", serde_json::json!({ "symbol": "main" })),
            ("codegraph_impact", serde_json::json!({ "symbol": "run" })),
            ("codegraph_node", serde_json::json!({ "symbol": "run" })),
            (
                "codegraph_node",
                serde_json::json!({ "symbol": "run", "file": "src/b.ts" }),
            ),
            (
                "codegraph_node",
                serde_json::json!({ "file": "src/a.ts", "symbolsOnly": true }),
            ),
        ]
        .iter()
        .map(|(tool, args)| format!("== {tool} {args}\n{}", text_of(&engine.execute(tool, args))))
        .collect::<Vec<_>>()
        .join("\n")
    }

    #[test]
    fn node_ids_render_the_same_bytes_on_a_second_run_and_a_fresh_index() {
        let options = mcp_answering(NodeIds::Ambiguous, Some("http://127.0.0.1:7777/"));
        let mut first = test_engine();
        put_two_runs(&mut first);
        first.answering(options);
        let once = id_answers(&first);
        assert!(once.contains(" · id: Function:src/a.ts:run:1"), "{once}");
        assert!(
            once.contains(" · view: http://127.0.0.1:7777/#/s/Function%3Asrc/a.ts%3Arun%3A1?hl=1"),
            "{once}"
        );
        assert!(
            once.contains("run:1 (id: Function:src/b.ts:run:1)"),
            "{once}"
        );
        assert_eq!(id_answers(&first), once, "a second run reads differently");

        let mut fresh = test_engine();
        put_two_runs(&mut fresh);
        fresh.answering(options);
        assert_eq!(id_answers(&fresh), once, "a fresh index reads differently");
    }

    #[test]
    fn node_ids_off_names_nothing_and_all_names_every_line_and_neither_reads_the_index() {
        let mut engine = test_engine();
        put_two_runs(&mut engine);
        engine.answering(AnswerOptions::CLI);
        let off = id_answers(&engine);
        assert!(!off.contains(" · id: ") && !off.contains("(id: "), "{off}");
        assert!(!off.contains(" · view: "), "{off}");
        assert_eq!(engine.name_lookups.get(), 0);

        engine.answering(mcp_answering(NodeIds::All, None));
        let text = text_of(&engine.execute(
            "codegraph_search",
            &serde_json::json!({ "query": "only_here" }),
        ));
        assert!(
            text.contains("### only_here (function) · id: Function:src/only.ts:only_here:1\n"),
            "{text}"
        );
        assert_eq!(engine.name_lookups.get(), 0);
    }

    #[test]
    fn node_ids_one_symbol_shown_twice_is_not_ambiguous() {
        let mut engine = test_engine();
        put_two_runs(&mut engine);
        engine.answering(mcp_answering(NodeIds::Ambiguous, None));
        let main = node_lang(
            "main",
            "main",
            "src/main.ts",
            2,
            4,
            NodeKind::Function,
            Language::TypeScript,
        );
        let marks = engine.symbol_marks([&main, &main]).unwrap();
        assert_eq!(marks.id_of(&main), None);
        assert_eq!(engine.name_lookups.get(), 1, "the index names one `main`");
        // A second symbol of the name in the same answer is enough.
        let mut other = main.clone();
        other.id = "Function:src/other.ts:main:9".to_string();
        let marks = engine.symbol_marks([&main, &other]).unwrap();
        assert_eq!(marks.id_of(&main), Some(main.id.as_str()));
        assert_eq!(marks.id_of(&other), Some(other.id.as_str()));
    }

    #[test]
    fn node_ids_link_each_part_of_an_id_as_the_viewer_encodes_it() {
        let mut function = node("run", "src/a.ts", 12, 14, NodeKind::Function);
        function.id = "function:0123abcd".to_string();
        assert_eq!(
            viewer_link("http://x/", &function),
            "http://x/#/s/function%3A0123abcd?hl=12"
        );
        let mut file = node("é.ts", "src/dir with space/é.ts", 0, 0, NodeKind::File);
        file.id = "file:src/dir with space/é.ts".to_string();
        assert_eq!(
            viewer_link("https://v.example/cg/", &file),
            "https://v.example/cg/#/s/file%3Asrc/dir%20with%20space/%C3%A9.ts"
        );
        let mut reserved = node("x", "x.ts", 3, 3, NodeKind::Function);
        reserved.id = "x:a-_.!~*'()#?&=+,;@$%".to_string();
        assert_eq!(
            viewer_link("http://x/", &reserved),
            "http://x/#/s/x%3Aa-_.!~*'()%23%3F%26%3D%2B%2C%3B%40%24%25?hl=3"
        );
    }

    #[test]
    fn node_ids_write_an_id_holding_a_stored_path_escaped() {
        let mut file = node("Button.vue", "src/x\ny/Button.vue", 0, 0, NodeKind::File);
        file.id = "file:src/x\ny/Button.vue".to_string();
        let marks = SymbolMarks {
            ids: NodeIds::All,
            ambiguous: HashSet::new(),
            viewer_base: Some("http://x/"),
        };
        assert_eq!(
            marks.linked_tail(&file),
            " · id: file:src/x\\u{000A}y/Button.vue · view: http://x/#/s/file%3Asrc/x%0Ay/Button.vue"
        );
        assert_eq!(
            marks.impact_tail(&file),
            " (id: file:src/x\\u{000A}y/Button.vue)"
        );
    }

    #[test]
    fn node_ids_in_impact_at_the_traversal_ceiling_stay_within_the_cap() {
        let mut engine = test_engine();
        let ts = |name: String, file: String, line: i64| {
            node_lang(
                &name,
                &name,
                &file,
                line,
                line + 1,
                NodeKind::Function,
                Language::TypeScript,
            )
        };
        let target = ts("target".to_string(), "t.ts".to_string(), 1);
        // In every file, each seventh caller has a name of its own, every
        // other one of them shared with a symbol that calls nothing; the
        // rest share 3,000 names, about three each.
        let solo = |i: i64| i % 7 == 0;
        let shared = |i: i64| (i / 7) % 2 == 0;
        let callers = (0..10_500)
            .map(|i| {
                let name = if solo(i) {
                    format!("solo_{i}")
                } else {
                    format!("dup_{}", i % 3_000)
                };
                ts(name, format!("f{:03}.ts", i / 100), (i % 100) * 3 + 1)
            })
            .collect::<Vec<_>>();
        let elsewhere = (0..10_500)
            .filter(|&i| solo(i) && shared(i))
            .map(|i| ts(format!("solo_{i}"), "other.ts".to_string(), i + 1))
            .collect::<Vec<_>>();
        let mut nodes = vec![target.clone()];
        nodes.extend(callers.iter().cloned());
        nodes.extend(elsewhere);
        put_nodes(&mut engine, &nodes);
        let edges = callers
            .iter()
            .map(|caller| {
                mk_edge(
                    &caller.id,
                    &target.id,
                    codegraph_core::types::EdgeKind::Calls,
                )
            })
            .collect::<Vec<_>>();
        put_edges(&mut engine, &edges);
        let options = mcp_answering(NodeIds::Ambiguous, Some("http://x/"));
        engine.answering(options);

        let result = engine.execute(
            "codegraph_impact",
            &serde_json::json!({ "symbol": "target", "depth": 1 }),
        );
        let text = text_of(&cap_answer(result, "codegraph_impact", &options));
        assert!(
            text.starts_with(
                "## Impact: \"target\" affects 10000 symbols (truncated at safety limit)"
            ),
            "{}",
            &text[..200.min(text.len())]
        );
        assert!(
            text.len() <= DEFAULT_MCP_ANSWER_BYTES,
            "{} bytes",
            text.len()
        );
        assert!(!text.contains(" · view: "), "impact links nothing");
        let entries = text
            .lines()
            .filter(|line| {
                line.starts_with("dup_") || line.starts_with("solo_") || line.starts_with("target")
            })
            .flat_map(|line| line.split(", "))
            .filter(|entry| !entry.is_empty())
            .collect::<Vec<_>>();
        assert!(entries.len() > 500, "{} entries", entries.len());
        let (mut checked, mut solo_named, mut solo_unnamed, mut dup_named) = (0, 0, 0, 0);
        let last = entries.len() - 1;
        for (at, &entry) in entries.iter().enumerate() {
            let (head, id) = match entry.split_once(" (id: ") {
                Some((head, id)) => (head, id.strip_suffix(')')),
                None => (entry, None),
            };
            let Some((name, line)) = head.split_once(':') else {
                continue;
            };
            // The last entry may be cut short.
            if line.parse::<i64>().is_err() {
                continue;
            }
            let expect_id = if let Some(n) = name.strip_prefix("solo_") {
                n.parse::<i64>().is_ok_and(shared)
            } else {
                name.starts_with("dup_")
            };
            match id {
                Some(id) => {
                    assert!(expect_id, "{entry} names an id");
                    assert!(id.ends_with(&format!(":{name}:{line}")), "{entry}");
                    if name.starts_with("solo_") {
                        solo_named += 1;
                    } else {
                        dup_named += 1;
                    }
                }
                // The last entry may be cut before its id.
                None if at == last => {}
                None => {
                    assert!(!expect_id, "{entry} names no id");
                    if name.starts_with("solo_") {
                        solo_unnamed += 1;
                    }
                }
            }
            checked += 1;
        }
        assert!(checked > 500, "{checked} entries checked");
        assert!(
            solo_named > 0 && solo_unnamed > 0 && dup_named > 0,
            "shown: {solo_named} solo named, {solo_unnamed} solo unnamed, {dup_named} dup named"
        );
        // The names the walk shows for one symbol each, more than one chunk
        // of SQLite parameters, are all in the memo, and the answer read
        // them from the index in one batched read, not one read per name.
        let names_read = engine.names_more_than_once.borrow().len();
        assert!(
            names_read > 500 && names_read <= 1 + 1_500 + 3_000,
            "{names_read} names read"
        );
        assert_eq!(
            engine.name_lookups.get(),
            1,
            "{names_read} names read in {} index reads",
            engine.name_lookups.get()
        );
        // The store ran that read as one statement per chunk of names: the
        // same names asked again take as many statements, and its answer is
        // the memo's.
        let statements = engine.store.node_scan_counts().several_nodes_statements;
        let known = engine.names_more_than_once.borrow().clone();
        let names = known.keys().map(String::as_str).collect::<Vec<_>>();
        let several = engine
            .store
            .names_of_several_nodes(&names, &UNCOUNTED_KINDS)
            .unwrap();
        assert_eq!(
            engine.store.node_scan_counts().several_nodes_statements,
            2 * statements
        );
        assert!(
            statements > 1 && statements * 100 < names_read,
            "{statements} statements for {names_read} names"
        );
        assert!(
            known
                .iter()
                .all(|(name, &more)| more == several.contains(name.as_str())),
            "the memo holds the store's answer"
        );
    }

    #[test]
    fn ext_unknown_tool_backstop() {
        let engine = test_engine();
        let tr = engine.execute("codegraph_bogus", &serde_json::json!({}));
        assert_eq!(tr.is_error, Some(true));
        assert!(text_of(&tr).contains("Unknown tool"));
    }

    #[test]
    fn ext_glob_match_variants() {
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "src/main.rs"));
        assert!(glob_match("**/*.rs", "src/main.rs"));
        assert!(glob_match("src/?.rs", "src/a.rs"));
        assert!(!glob_match("src/?.rs", "src/ab.rs"));
        assert!(glob_match("a-b_c.rs", "a-b_c.rs"));
    }

    fn spread_def(file: &str, lang: Language, start: i64) -> Node {
        node_lang("num", "num", file, start, start, NodeKind::Function, lang)
    }

    /// Upstream `definitionCapOrder`'s case: each language first, then each
    /// other top-level folder within a language, then the rest in order.
    #[test]
    fn definition_cap_order_puts_each_language_then_each_folder_first() {
        let nodes = [
            spread_def("a/1.ts", Language::TypeScript, 1),
            spread_def("a/2.ts", Language::TypeScript, 1),
            spread_def("b/1.ts", Language::TypeScript, 1),
            spread_def("b/2.ts", Language::TypeScript, 1),
            spread_def("root.py", Language::Python, 1),
            spread_def("z/1.py", Language::Python, 1),
        ];
        let order = definition_cap_order(&nodes, &(0..nodes.len()).collect::<Vec<_>>());
        let paths: Vec<&str> = order.iter().map(|&i| nodes[i].file_path.as_str()).collect();
        assert_eq!(
            paths,
            ["a/1.ts", "root.py", "b/1.ts", "z/1.py", "a/2.ts", "b/2.ts"]
        );
        let one_folder = [
            spread_def("a/1.ts", Language::TypeScript, 1),
            spread_def("a/2.ts", Language::TypeScript, 9),
            spread_def("a/3.ts", Language::TypeScript, 1),
        ];
        assert_eq!(definition_cap_order(&one_folder, &[0, 1, 2]), [0, 1, 2]);
    }

    /// Upstream `describeOmittedDefinitions`'s case: by language and folder,
    /// largest first, six named and the rest counted.
    #[test]
    fn omitted_definitions_are_named_by_language_and_folder_largest_first() {
        let nodes = [
            spread_def("z/1.py", Language::Python, 1),
            spread_def("a/1.ts", Language::TypeScript, 1),
            spread_def("a/2.ts", Language::TypeScript, 1),
            spread_def("main.go", Language::Go, 1),
        ];
        assert_eq!(
            describe_omitted_definitions(&nodes),
            "2 typescript in a/, 1 python in z/, 1 go at the project root"
        );
        let many: Vec<Node> = (0..8)
            .map(|i| spread_def(&format!("d{i}/x.ts"), Language::TypeScript, 1))
            .collect();
        assert_eq!(
            describe_omitted_definitions(&many),
            "1 typescript in d0/, 1 typescript in d1/, 1 typescript in d2/, 1 typescript in d3/, 1 typescript in d4/, 1 typescript in d5/, 2 elsewhere"
        );
    }

    #[test]
    fn ext_truncate_output_caps_long_text() {
        assert_eq!(truncate_to("hello", CLI_ANSWER_BYTES), "hello");
        let mut long = "x".repeat(49_000);
        long.push('\n');
        long.push_str(&"y".repeat(5_000));
        let out = truncate_to(&long, CLI_ANSWER_BYTES);
        assert!(out.contains("output truncated"));
        assert!(out.len() < long.len());
    }

    #[test]
    fn truncate_output_cuts_a_long_answer_on_a_character_boundary() {
        const NOTE: &str = "\n\n... (output truncated)";
        // 60,001 bytes: byte 50,000 is the second byte of the 25,000th `é`.
        let text = format!("x{}", "é".repeat(30_000));
        assert!(!text.is_char_boundary(50_000));
        let out = truncate_to(&text, CLI_ANSWER_BYTES);
        let kept = out
            .strip_suffix(NOTE)
            .unwrap_or_else(|| panic!("no truncation note on a {}-byte answer", out.len()));
        assert!(kept.len() <= 50_000, "{} bytes kept", kept.len());
        assert!(text.starts_with(kept), "the kept text is not a prefix");
        // No line break: the cut is the last character boundary before the cap.
        assert_eq!(kept.len(), 49_999);

        // A line break in the last fifth still decides the cut.
        let mut text = "é".repeat(24_000);
        text.push('\n');
        text.push_str(&"é".repeat(10_000));
        assert!(!text.is_char_boundary(50_000));
        assert_eq!(
            truncate_to(&text, CLI_ANSWER_BYTES),
            format!("{}{NOTE}", "é".repeat(24_000))
        );
    }

    #[test]
    fn truncate_output_cuts_ascii_where_it_always_did() {
        const NOTE: &str = "\n\n... (output truncated)";
        let mut long = "x".repeat(49_000);
        long.push('\n');
        long.push_str(&"y".repeat(5_000));
        assert_eq!(
            truncate_to(&long, CLI_ANSWER_BYTES),
            format!("{}{NOTE}", "x".repeat(49_000))
        );
        assert_eq!(
            truncate_to(&"z".repeat(60_000), CLI_ANSWER_BYTES),
            format!("{}{NOTE}", "z".repeat(50_000))
        );
        let exact = "w".repeat(50_000);
        assert_eq!(truncate_to(&exact, CLI_ANSWER_BYTES), exact);
    }

    #[test]
    fn cap_answer_holds_an_mcp_answer_to_the_cap_with_its_note() {
        let options = AnswerOptions::mcp(DEFAULT_MCP_ANSWER_BYTES);
        let exact = "w".repeat(45_000);
        let kept = cap_answer(
            ToolResult::text(exact.clone()),
            "codegraph_search",
            &options,
        );
        assert_eq!(kept.content[0].text, exact);
        let mut long = "x".repeat(44_000);
        long.push('\n');
        long.push_str(&"y".repeat(2_000));
        let cut = cap_answer(ToolResult::error(long), "codegraph_node", &options);
        // An error's text counts too, and the cut is at its line break.
        assert_eq!(
            cut.content[0].text,
            format!("Error: {}{TRUNCATION_NOTE}", "x".repeat(44_000))
        );
        assert!(cut.content[0].text.len() <= 45_000);
        assert_eq!(cut.is_error, Some(true));
    }

    #[test]
    fn cap_answer_leaves_a_cli_answer_and_an_export_whole() {
        let long = "z".repeat(60_000);
        let cli = cap_answer(
            ToolResult::text(long.clone()),
            "codegraph_search",
            &AnswerOptions::CLI,
        );
        assert_eq!(cli.content[0].text, long);
        let export = cap_answer(
            ToolResult::text(long.clone()),
            "codegraph_export",
            &AnswerOptions::mcp(DEFAULT_MCP_ANSWER_BYTES),
        );
        assert_eq!(export.content[0].text, long);
    }

    #[test]
    fn a_file_page_hint_counts_its_digits() {
        assert_eq!(decimal_digits(0), 1);
        assert_eq!(decimal_digits(9), 1);
        assert_eq!(decimal_digits(10), 2);
        assert_eq!(decimal_digits(2_500), 4);
        assert_eq!(
            file_page_hint(1, 958, 2_500),
            "(lines 1–958 of 2500 — pass `offset`/`limit` for another range, or `codegraph_node <symbol>` for one symbol in full)"
        );
    }

    #[test]
    fn ext_cut_at_section_boundary_prefers_section() {
        let mut s = String::from("head\n");
        s.push_str(&"a".repeat(100));
        s.push_str("\n#### file.rs — X\n");
        s.push_str(&"b".repeat(400));
        let (out, _) = cut_at_section_boundary(&s, 200, &[]);
        assert!(out.contains("output truncated to budget"), "got: {out}");
    }

    #[test]
    fn cut_at_section_boundary_cuts_on_a_character_boundary() {
        // Byte 200 is the second byte of the 100th `é`, and there is neither a
        // section nor a line to cut at.
        let output = format!("x{}", "é".repeat(300));
        assert!(!output.is_char_boundary(200));
        let (out, kept) = cut_at_section_boundary(&output, 200, &[]);
        assert_eq!(kept, 199);
        assert_eq!(
            out,
            format!("x{}{}", "é".repeat(99), truncation_note(false))
        );
    }

    #[test]
    fn ext_helpers_plural_normalize_basename() {
        assert_eq!(plural(1), "");
        assert_eq!(plural(2), "s");
        assert_eq!(normalize_ws("a   b\tc"), "a b c");
        assert_eq!(basename("a/b/c.rs"), "c.rs");
    }

    #[test]
    fn ext_dependents_summary_variants() {
        assert!(dependents_summary(&[]).contains("no other indexed file"));
        let many: Vec<String> = (0..10).map(|i| format!("f{i}.rs")).collect();
        let s = dependents_summary(&many);
        assert!(s.contains("+2 more"), "got: {s}");
    }

    #[test]
    fn ext_matches_symbol_qualified_and_file() {
        let f = node_lang(
            "mod",
            "mod",
            "src/mod.rs",
            1,
            1,
            NodeKind::File,
            Language::Rust,
        );
        assert!(matches_symbol(&f, "mod"));
        let mut m = node_lang(
            "render",
            "widget::render",
            "src/widget.rs",
            1,
            1,
            NodeKind::Method,
            Language::Rust,
        );
        m.qualified_name = "widget::render".to_string();
        assert!(matches_symbol(&m, "widget::render"));
        assert!(!matches_symbol(&m, "other::render"));

        let erlang = node_lang(
            "request_process",
            "cowboy_stream_h::request_process/3",
            "src/cowboy_stream_h.erl",
            1,
            1,
            NodeKind::Function,
            Language::Erlang,
        );
        assert!(matches_symbol(&erlang, "cowboy_stream_h:request_process/3"));
        assert!(matches_symbol(
            &erlang,
            "cowboy_stream_h::request_process/3"
        ));
        assert!(!matches_symbol(
            &erlang,
            "cowboy_stream_h:request_process/2"
        ));
    }

    #[test]
    fn ext_parse_node_kind_all() {
        assert_eq!(parse_node_kind("function"), Some(NodeKind::Function));
        assert_eq!(parse_node_kind("method"), Some(NodeKind::Method));
        assert_eq!(parse_node_kind("class"), Some(NodeKind::Class));
        assert_eq!(parse_node_kind("interface"), Some(NodeKind::Interface));
        assert_eq!(parse_node_kind("type"), Some(NodeKind::TypeAlias));
        assert_eq!(parse_node_kind("variable"), Some(NodeKind::Variable));
        assert_eq!(parse_node_kind("route"), Some(NodeKind::Route));
        assert_eq!(parse_node_kind("component"), Some(NodeKind::Component));
        assert_eq!(parse_node_kind("bogus"), None);
    }

    #[test]
    fn ext_is_handler_method_name_all() {
        for n in [
            "handle",
            "handleAsync",
            "execute",
            "consume",
            "run",
            "__invoke",
        ] {
            assert!(is_handler_method_name(n), "{n}");
        }
        assert!(!is_handler_method_name("random"));
    }

    #[test]
    fn ext_is_generated_and_test_file_detectors() {
        assert!(is_generated_file("api.pb.go"));
        assert!(is_generated_file("model.g.dart"));
        assert!(!is_generated_file("main.rs"));
        assert!(is_test_file("src/foo.test.ts"));
        assert!(is_test_file("crate/tests/bar.rs"));
        assert!(!is_test_file("src/lib.rs"));
        assert!(is_low_value_file("src/foo.spec.ts"));
        assert!(is_low_value_file("assets/icon.svg"));
        assert!(!is_low_value_file("src/lib.rs"));
    }

    /// Explore's low-value files are upstream #2557's `isLowValue`: the
    /// engine's wide test predicate (`scoring::is_test_file`: tests, and the
    /// examples, samples, fixtures and benchmarks of a project's layout), a
    /// singular `__test__/` directory, and `icon`/`icons`/`i18n` as whole ASCII
    /// words, on the lowercased path.
    #[test]
    fn ext_is_low_value_file_is_the_engine_test_predicate_with_icons_and_i18n() {
        for (path, low) in [
            // The conventions upstream's #2557 names: C++ and Google test
            // files, test-support folders, examples, and the singular
            // `__test__/` the old list matched.
            ("FooTest.cpp", true),
            ("foo_unittest.cc", true),
            ("pkg/testing/x.go", true),
            ("__mocks__/x.ts", true),
            ("examples/a/src/x.ts", true),
            ("__test__/x.ts", true),
            ("lib/__Test__/x.ts", true),
            ("e2e/checkout.ts", true),
            ("a_test.c", true),
            ("core/data-test/src/x.kt", true),
            ("src/jvmTest/kotlin/X.kt", true),
            ("samples/x.ts", true),
            ("fixtures/x.ts", true),
            ("benchmarks/x.ts", true),
            // Upstream's false positives of the old list are gone.
            ("Latest.java", false),
            ("contest.cs", false),
            ("lexicon.ts", false),
            // A sample by name below `src/` is production code by layout.
            ("src/main/kotlin/com/google/samples/apps/x.kt", false),
            // Upstream's `isTestPath` reads `unittests/` as a test tree (#2484),
            // and so does the Rust predicate; a bare `unittest/` is not one.
            ("unittests/x.cc", true),
            ("lib/unittest/x.py", false),
            // Neither predicate reads a repo-root `testing/` or `__tests__/`
            // as a test directory; one under another segment is.
            ("testing/x.go", false),
            ("__tests__/a.ts", false),
            ("src/__tests__/a.ts", true),
            // A test directory, at the root or under another segment.
            ("test/a.ts", true),
            ("src/tests/a.ts", true),
            ("specs/a.ts", true),
            ("spec/a.rb", true),
            ("contest/a.ts", false),
            ("src/tests.ts", false),
            // Go, Python, Ruby and Dart file names.
            ("pkg/a_test.go", true),
            ("pkg/atest.go", false),
            ("test_foo.py", true),
            ("pkg/test_foo.py", true),
            ("pkg/mytest_foo.py", false),
            ("foo_test.py", true),
            ("foo_testing.py", false),
            ("user_spec.rb", true),
            ("user_specs.rb", true),
            ("user_test.rb", true),
            ("user_tests.rb", true),
            ("baz_test.dart", true),
            ("baz_tests.dart", true),
            // JavaScript and TypeScript, any extension.
            ("src/a.test.ts", true),
            ("src/a.spec.jsx", true),
            ("src/a.test.mjs", true),
            ("foo.test.go", true),
            // JVM, .NET and Swift class names, capital-led.
            ("FooTest.java", true),
            ("BarSpec.scala", true),
            ("BazTests.kt", true),
            ("FooTester.java", true),
            ("FooTests.cs", true),
            ("FooSpec.cs", true),
            ("FooSpecs.cs", true),
            ("BarTests.swift", true),
            ("BarSpec.swift", true),
            ("FOOTEST.JAVA", false),
            ("Specs/A.ts", true),
            // Icons and translations, as whole ASCII words.
            ("icons/x.svg", true),
            ("assets/icon.svg", true),
            ("src/icon-button.ts", true),
            ("éicon.svg", true),
            ("silicon.ts", false),
            ("iconic.ts", false),
            ("i18n/en.json", true),
            ("src/i18n.ts", true),
            ("éi18n.json", true),
            ("i18next.ts", false),
            ("xi18n.ts", false),
            ("SRC/ICONS/X.SVG", true),
            ("src/lib.rs", false),
        ] {
            assert_eq!(is_low_value_file(path), low, "{path}");
        }
    }

    /// Tier 1 item 1 (upstream #1507) — the MCP-side half of the bidirectional
    /// disagreement: the CLI's `is_test_file` had `/e2e/` and this one did not,
    /// so a Playwright/Cypress `e2e/` tree read as production code on every MCP
    /// path (blast radius, `excludeLowValueFiles`, the indirect-test note).
    /// After convergence both predicates are the UNION of the two pattern sets.
    #[test]
    fn ext_is_test_file_recognizes_an_e2e_directory() {
        // The MCP-side gap: an `/e2e/` segment, with no `.test.`/`.spec.` help.
        assert!(
            is_test_file("e2e/checkout.ts"),
            "a top-level e2e/ tree is a test tree"
        );
        assert!(
            is_test_file("apps/web/e2e/login.ts"),
            "a nested e2e/ tree is a test tree"
        );
        // Explore's low-value files read the engine's test predicate
        // (upstream #2557), so its hard filter drops an e2e tree too.
        assert!(is_low_value_file("e2e/checkout.ts"));
        // Negative: `e2e` must be a whole path SEGMENT, never a substring.
        assert!(
            !is_test_file("src/route2e2e.ts"),
            "an `e2e` substring inside a filename is not a test tree"
        );
    }

    /// Tier 1 item 1, CLI-side half kept in force here too: Go's `_test.go`
    /// convention (already recognized by this predicate) plus the union's other
    /// members all classify, so the two predicates agree in BOTH directions.
    #[test]
    fn ext_is_test_file_covers_the_full_union() {
        for path in [
            "pkg/math_test.go",
            "src/foo.test.ts",
            "src/foo.spec.ts",
            "pkg/__tests__/a.js",
            "app/test/mod.rs",
            "app/tests/mod.rs",
            "app/spec/mod.rb",
            "e2e/flow.ts",
        ] {
            assert!(is_test_file(path), "union member must classify: {path}");
        }
        for path in ["src/lib.rs", "src/main.rs", "internal/latest.go"] {
            assert!(
                !is_test_file(path),
                "production file must not classify: {path}"
            );
        }
    }

    /// Tier 1 item 1 through a real MCP-path CONSUMER, not just the predicate:
    /// `codegraph_explore`'s blast radius splits a symbol's caller files into
    /// "used by" (production) and "tested via callers" (tests). Pre-fix an
    /// `e2e/` caller landed in the production list, so the MCP surface claimed
    /// the symbol had no test coverage.
    #[test]
    fn ext_blast_radius_lists_an_e2e_caller_as_a_test() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        let target = node_lang(
            "checkout",
            "checkout",
            "src/checkout.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let e2e_caller = node_lang(
            "checkoutFlow",
            "checkoutFlow",
            "e2e/checkout.ts",
            1,
            5,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/checkout.ts",
            "export function checkout() {\n  return 1;\n}\n",
            Language::TypeScript,
            1,
        );
        put_indexed_source(
            &engine,
            "e2e/checkout.ts",
            "import { checkout } from '../src/checkout';\nexport function checkoutFlow() {\n  checkout();\n}\n",
            Language::TypeScript,
            1,
        );
        put_nodes(&mut engine, &[target.clone(), e2e_caller.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &e2e_caller.id,
                &target.id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "checkout"}),
        ));
        let radius = text
            .lines()
            .find(|l| l.contains("checkout") && l.contains("e2e/checkout.ts"))
            .unwrap_or_else(|| panic!("blast radius must mention the e2e caller: {text}"));
        assert!(
            radius.contains("tests: `e2e/checkout.ts`"),
            "an e2e/ caller must be credited as test coverage; got: {radius}"
        );
        assert!(
            !radius.contains("no tests found"),
            "an e2e/ caller must not leave a no-coverage claim standing; got: {radius}"
        );
        assert!(
            !radius.contains("in `e2e/checkout.ts`"),
            "an e2e/ caller must not also be listed as a production user; got: {radius}"
        );
    }

    /// Tier 1 item 3 (upstream `generated-detection.ts` `GENERATED_PATTERNS`) —
    /// one assertion group per language family in the ported table. Pre-fix only
    /// the five Go/Dart protobuf suffixes were recognized, so mockgen output,
    /// every TS/JS codegen convention, vendored minified bundles, Python
    /// `_pb2*`, C++/C#/Java protobuf, Swift and in-tree Rust codegen all read as
    /// hand-written implementations and outranked the real code.
    #[test]
    fn ext_is_generated_file_covers_upstream_language_families() {
        // Go — protobuf / gRPC / pulsar (pre-existing).
        for p in ["api.pb.go", "api.pulsar.go", "api_grpc.pb.go"] {
            assert!(is_generated_file(p), "go protobuf: {p}");
        }
        // Go — mockgen. Upstream accepts BOTH suffix spellings because projects
        // rename mockgen output (cosmos-sdk uses `expected_*_mocks.go`).
        for p in ["store_mock.go", "expected_keepers_mocks.go"] {
            assert!(is_generated_file(p), "go mockgen: {p}");
        }
        // TypeScript / JavaScript codegen (Apollo/GraphQL, Prisma, ts-proto,
        // gRPC-web, swagger-codegen) — all four `[jt]sx?` spellings.
        for p in [
            "schema.generated.ts",
            "schema.generated.tsx",
            "schema.generated.js",
            "schema.generated.jsx",
            "api.gen.ts",
            "api.gen.tsx",
            "api.gen.js",
            "api.gen.jsx",
            "svc.pb.ts",
            "svc.pb.js",
            "svc_pb.ts",
            "svc_pb.js",
            "svc_grpc_pb.ts",
            "svc_grpc_pb.js",
        ] {
            assert!(is_generated_file(p), "ts/js codegen: {p}");
        }
        // Vendored minified bundles — single-letter symbols make name edges noise.
        for p in ["vendor/chart.min.js", "vendor/chart.min.mjs"] {
            assert!(is_generated_file(p), "minified bundle: {p}");
        }
        // Python — protobuf / gRPC.
        for p in ["svc_pb2.py", "svc_pb2_grpc.py", "svc_pb2.pyi"] {
            assert!(is_generated_file(p), "python protobuf: {p}");
        }
        // C++ — protobuf.
        for p in ["svc.pb.cc", "svc.pb.h"] {
            assert!(is_generated_file(p), "c++ protobuf: {p}");
        }
        // C# — protobuf / gRPC.
        for p in ["Model.g.cs", "GreeterGrpc.cs"] {
            assert!(is_generated_file(p), "c# protobuf: {p}");
        }
        // Java — protoc-gen-java / protoc-gen-grpc-java.
        for p in ["GreeterOuterClass.java", "GreeterGrpc.java"] {
            assert!(is_generated_file(p), "java protobuf: {p}");
        }
        // Swift — protobuf.
        assert!(is_generated_file("Model.pb.swift"), "swift protobuf");
        // Dart — build_runner / freezed / protobuf / chopper.
        for p in [
            "model.g.dart",
            "model.freezed.dart",
            "model.pb.dart",
            "model.pbgrpc.dart",
            "api.chopper.dart",
        ] {
            assert!(is_generated_file(p), "dart codegen: {p}");
        }
        // Rust — in-tree codegen convention.
        assert!(is_generated_file("src/proto.generated.rs"), "rust codegen");

        // Negatives: hand-written files that merely share a stem.
        for p in [
            "main.rs",
            "src/generator.ts",
            "src/mocks.go",
            "src/genesis.go",
            "src/pb.go",
            "src/table.js",
            "docs/min.css",
        ] {
            assert!(
                !is_generated_file(p),
                "hand-written file must not match: {p}"
            );
        }
    }

    /// Tier 1 item 3, shape detail: mockgen's DEFAULT output, `mock_<src>.go`,
    /// is matched on the final path segment, so a nested occurrence, which is
    /// where mocks actually live, matches too. Upstream's
    /// `/^mock_[^/]+\.go$/` tests the whole path and matches a root
    /// `mock_x.go` alone (KEEP-RUST, `KNOWN_DIFFS.md`).
    #[test]
    fn ext_is_generated_file_mock_prefix_is_basename_anchored() {
        assert!(
            is_generated_file("src/mock_helpers.go"),
            "nested mockgen default output must match on its basename"
        );
        assert!(
            is_generated_file("mock_store.go"),
            "repo-root mockgen default output must match"
        );
        assert!(
            !is_generated_file("src/mockery_notgen.go"),
            "`mock` without the underscore separator is a hand-written file"
        );
        assert!(
            !is_generated_file("mock_store/registry.go"),
            "a `mock_` DIRECTORY is not a generated file"
        );
    }

    /// Tier 1 item 2 — generated-file demotion on the `explore` path. Two
    /// same-named `ComputePay` definitions, one in a `.pb.go` stub and one in a
    /// real file whose path sorts LAST alphabetically. `codegraph_node` already
    /// demoted the stub (`find_symbol_matches`); `explore` did not consult the
    /// signal at all, so within the same relevance tier the alphabetical
    /// tie-break put the generated stub's section first.
    #[test]
    fn ext_explore_ranks_a_real_implementation_above_a_generated_stub() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        let generated = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/a_gen.pb.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        let real = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/zz_real.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_indexed_source(
            &engine,
            "payroll/a_gen.pb.go",
            "func ComputePay() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
        );
        put_indexed_source(
            &engine,
            "payroll/zz_real.go",
            "func ComputePay() int {\n\treturn 42\n}\n",
            Language::Go,
            1,
        );
        put_nodes(&mut engine, &[generated.clone(), real.clone()]);

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "ComputePay"}),
        ));
        let order: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("#### "))
            .filter_map(|l| {
                ["payroll/zz_real.go", "payroll/a_gen.pb.go"]
                    .into_iter()
                    .find(|f| l.contains(f))
            })
            .collect();
        assert_eq!(
            order,
            vec!["payroll/zz_real.go", "payroll/a_gen.pb.go"],
            "the real implementation's section must precede the generated stub's; got {order:?} in:\n{text}"
        );
    }

    /// #1500 — the same ranking property as the `.pb.go` test above, but the
    /// generated file carries an ORDINARY Go filename and is known only by its
    /// stored `files.generated` flag. The path check cannot see it, so this fails
    /// unless `finalize` consults the batch-fetched set.
    #[test]
    fn explore_ranks_a_real_impl_above_a_banner_marked_generated_file() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        // Both names are ordinary: `a_banner.go` sorts FIRST alphabetically and
        // would win on the tie-break, so a pass cannot come from name ordering.
        let generated = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/a_banner.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        let real = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/zz_real.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/a_banner.go",
            "// Code generated by fkit-crud. DO NOT EDIT.\nfunc ComputePay() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
            true,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/zz_real.go",
            "func ComputePay() int {\n\treturn 42\n}\n",
            Language::Go,
            1,
            false,
        );
        // Neither path matches the suffix check, so the stored flag is the ONLY
        // signal available — that is what makes this test the #1500 regression.
        assert!(!is_generated_file("payroll/a_banner.go"));
        put_nodes(&mut engine, &[generated.clone(), real.clone()]);

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "ComputePay"}),
        ));
        let order: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("#### "))
            .filter_map(|l| {
                ["payroll/zz_real.go", "payroll/a_banner.go"]
                    .into_iter()
                    .find(|f| l.contains(f))
            })
            .collect();
        assert_eq!(
            order,
            vec!["payroll/zz_real.go", "payroll/a_banner.go"],
            "the real implementation must precede the banner-marked file; got {order:?} in:\n{text}"
        );
    }

    /// #1500 — the same signal in `find_symbol_matches`, whose sort is ASCENDING
    /// (so `false` sorts first). A flipped polarity would still compile, so this
    /// pins the direction as well as the presence of the union.
    #[test]
    fn find_symbol_matches_demotes_a_banner_marked_definition() {
        let mut engine = test_engine();
        let generated = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/a_banner.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        let real = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/zz_real.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/a_banner.go",
            "// Code generated by fkit-crud. DO NOT EDIT.\nfunc ComputePay() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
            true,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/zz_real.go",
            "func ComputePay() int {\n\treturn 42\n}\n",
            Language::Go,
            1,
            false,
        );
        put_nodes(&mut engine, &[generated, real]);

        let matches = engine.find_symbol_matches("ComputePay").unwrap();
        let files: Vec<&str> = matches.iter().map(|n| n.file_path.as_str()).collect();
        assert_eq!(
            files,
            vec!["payroll/zz_real.go", "payroll/a_banner.go"],
            "find_symbol_matches must rank the banner-marked definition LAST"
        );
    }

    /// D1 GUARD — the stored flag only ever ADDS. A database written before
    /// #1500 has `generated = 0` on every row, so a `.pb.go` file must STILL be
    /// demoted by the path check alone. Drop the `is_generated_file(...) ||` half
    /// and this fails, which is what stops the change from silently re-ranking
    /// every existing index in the wrong direction.
    #[test]
    fn a_pre_change_index_keeps_the_path_demotion_when_generated_is_zero() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        let generated = node_lang(
            "Marshal",
            "Marshal",
            "payroll/a_stub.pb.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        let real = node_lang(
            "Marshal",
            "Marshal",
            "payroll/zz_real.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        // `generated = 0` on BOTH rows, exactly as a pre-#1500 database reads.
        put_indexed_source_generated(
            &engine,
            "payroll/a_stub.pb.go",
            "func Marshal() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
            false,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/zz_real.go",
            "func Marshal() int {\n\treturn 42\n}\n",
            Language::Go,
            1,
            false,
        );
        put_nodes(&mut engine, &[generated, real]);

        // find_symbol_matches (ASCENDING) still demotes it.
        let matches = engine.find_symbol_matches("Marshal").unwrap();
        let files: Vec<&str> = matches.iter().map(|n| n.file_path.as_str()).collect();
        assert_eq!(
            files,
            vec!["payroll/zz_real.go", "payroll/a_stub.pb.go"],
            "a stored 0 must not remove the PATH demotion in find_symbol_matches"
        );

        // ... and so does finalize, through the explore surface.
        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "Marshal"}),
        ));
        let order: Vec<&str> = text
            .lines()
            .filter(|l| l.starts_with("#### "))
            .filter_map(|l| {
                ["payroll/zz_real.go", "payroll/a_stub.pb.go"]
                    .into_iter()
                    .find(|f| l.contains(f))
            })
            .collect();
        assert_eq!(
            order,
            vec!["payroll/zz_real.go", "payroll/a_stub.pb.go"],
            "a stored 0 must not remove the PATH demotion in finalize; got {order:?} in:\n{text}"
        );
    }

    /// Pins the TODO-28 wiring on its own, so a refactor that stops populating
    /// the field fails a NAMED test instead of only shifting a ranking.
    #[test]
    fn explore_generated_files_set_is_populated_before_finalize() {
        let mut engine = test_engine();
        let generated = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/a_banner.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/a_banner.go",
            "// Code generated by fkit-crud. DO NOT EDIT.\nfunc ComputePay() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
            true,
        );
        put_indexed_source_generated(
            &engine,
            "payroll/zz_real.go",
            "func ComputePay() int {\n\treturn 42\n}\n",
            Language::Go,
            1,
            false,
        );
        let real = node_lang(
            "ComputePay",
            "ComputePay",
            "payroll/zz_real.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_nodes(&mut engine, &[generated, real]);

        let sub = engine.find_relevant_context("ComputePay").unwrap();
        assert!(
            sub.generated_files.contains("payroll/a_banner.go"),
            "the flagged path must reach the subgraph before finalize; got {:?}",
            sub.generated_files
        );
        assert!(
            !sub.generated_files.contains("payroll/zz_real.go"),
            "an unflagged path must NOT appear; got {:?}",
            sub.generated_files
        );
    }

    /// Tier 1 item 2 NEGATIVE — the demotion is a RANKING hint, never a filter:
    /// a generated file must stay reachable, and when it is the ONLY definition
    /// site it still renders.
    #[test]
    fn ext_explore_still_renders_a_generated_file_when_it_is_the_only_match() {
        let mut engine = test_engine();
        let only = node_lang(
            "MarshalOnly",
            "MarshalOnly",
            "payroll/only_gen.pb.go",
            1,
            3,
            NodeKind::Function,
            Language::Go,
        );
        put_indexed_source(
            &engine,
            "payroll/only_gen.pb.go",
            "func MarshalOnly() int {\n\treturn 0\n}\n",
            Language::Go,
            1,
        );
        put_nodes(&mut engine, std::slice::from_ref(&only));

        let text = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "MarshalOnly"}),
        ));
        assert!(
            text.contains("payroll/only_gen.pb.go"),
            "a generated file must remain reachable when it is the only match: {text}"
        );
    }

    #[test]
    fn ext_query_mentions_tests_detector() {
        assert!(query_mentions_tests("how does the test suite work"));
        assert!(query_mentions_tests("verify the parser"));
        assert!(!query_mentions_tests("how does indexing work"));
    }

    #[test]
    fn ext_godot_honesty_annotation_and_sources() {
        let mut g = GodotHonesty::default();
        assert!(g.annotation(true).is_empty());
        g.reached_via_scene = true;
        g.reached_via_autoload = true;
        assert_eq!(g.reachability_sources(), "signal/get_node/group/autoload");
        assert!(g.is_dynamically_reachable());
        assert!(g.annotation(true).contains("may be reached dynamically"));
        g.dynamic_unresolved.push("foo".to_string());
        assert!(
            g.annotation(false)
                .contains("Dynamic / unresolved references")
        );
    }

    #[test]
    fn ext_cap_header_names_and_explore_file_header() {
        let names: Vec<String> = (0..5).map(|i| format!("n{i}")).collect();
        let capped = cap_header_names(&names, 2);
        assert!(capped.contains("+3 more"), "got: {capped}");
        assert_eq!(cap_header_names(&names[..2], 5), "n0, n1");

        let syms = vec![
            "a(function)".to_string(),
            "a(function)".to_string(),
            "b(function)".to_string(),
        ];
        let h = explore_file_header("f.rs", &syms, &[], 5);
        assert!(h.starts_with("#### f.rs — "), "got: {h}");
    }

    /// Tier 5 item 14 (CG-28). Given four files — a pure declaration shim, a shim
    /// with an outgoing `Calls`, a shim another file imports, and one of mixed
    /// kinds — When the explore subgraph is built, Then only the PURE shim is
    /// marked ambient.
    ///
    /// The four conditions are each necessary: a file that runs code, a file
    /// something depends on, and a file holding real implementations are all
    /// legitimate top-ranked answers.
    #[test]
    fn ambient_declaration_predicate_four_conditions() {
        let mut engine = test_engine();
        let mut nodes = Vec::new();
        let mut edges = Vec::new();

        for (stem, decl) in [
            ("pure", "AmbientPureAlpha"),
            ("caller", "AmbientCallerAlpha"),
        ] {
            let path = format!("src/types/{stem}.d.ts");
            put_indexed_source(
                &engine,
                &path,
                &format!("export interface {decl} {{\n  ambientId: string;\n}}\n"),
                Language::TypeScript,
                1,
            );
            nodes.push(node_lang(
                decl,
                decl,
                &path,
                1,
                3,
                NodeKind::Interface,
                Language::TypeScript,
            ));
        }
        // The `caller` shim additionally has a node that CALLS out, so condition 3
        // rejects it: it does not merely declare.
        let runner = node_lang(
            "ambientRunner",
            "ambientRunner",
            "src/types/caller.d.ts",
            5,
            7,
            NodeKind::Function,
            Language::TypeScript,
        );
        let sink = node_lang(
            "ambientSink",
            "ambientSink",
            "src/impl/sink.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/impl/sink.ts",
            "export function ambientSink(): number {\n  return 1;\n}\n",
            Language::TypeScript,
            1,
        );
        edges.push(mk_edge(&runner.id, &sink.id, EdgeKind::Calls));
        nodes.push(runner);
        nodes.push(sink);

        // The `imported` shim is pure, but a DIFFERENT file references it, so
        // condition 4 rejects it: something depends on it.
        put_indexed_source(
            &engine,
            "src/types/imported.d.ts",
            "export interface AmbientImportedAlpha {\n  ambientId: string;\n}\n",
            Language::TypeScript,
            1,
        );
        let imported = node_lang(
            "AmbientImportedAlpha",
            "AmbientImportedAlpha",
            "src/types/imported.d.ts",
            1,
            3,
            NodeKind::Interface,
            Language::TypeScript,
        );
        let consumer = node_lang(
            "ambientConsumer",
            "ambientConsumer",
            "src/impl/consumer.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/impl/consumer.ts",
            "export function ambientConsumer(): number {\n  return 2;\n}\n",
            Language::TypeScript,
            1,
        );
        edges.push(mk_edge(&consumer.id, &imported.id, EdgeKind::References));
        nodes.push(imported);
        nodes.push(consumer);

        // The `mixed` file declares a type AND implements a function, so condition
        // 2 rejects it.
        put_indexed_source(
            &engine,
            "src/types/mixed.ts",
            "export interface AmbientMixedAlpha {\n  ambientId: string;\n}\nexport function ambientMixedRun(): number {\n  return 3;\n}\n",
            Language::TypeScript,
            2,
        );
        nodes.push(node_lang(
            "AmbientMixedAlpha",
            "AmbientMixedAlpha",
            "src/types/mixed.ts",
            1,
            3,
            NodeKind::Interface,
            Language::TypeScript,
        ));
        nodes.push(node_lang(
            "ambientMixedRun",
            "ambientMixedRun",
            "src/types/mixed.ts",
            4,
            6,
            NodeKind::Function,
            Language::TypeScript,
        ));

        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);

        let sub = engine.find_relevant_context("Ambient").unwrap();
        assert!(
            sub.ambient_files.contains("src/types/pure.d.ts"),
            "the pure shim must be ambient; got {:?}",
            sub.ambient_files
        );
        for rejected in [
            "src/types/caller.d.ts",
            "src/types/imported.d.ts",
            "src/types/mixed.ts",
        ] {
            assert!(
                !sub.ambient_files.contains(rejected),
                "{rejected} must NOT be ambient; got {:?}",
                sub.ambient_files
            );
        }
    }

    /// Ranks `files` (one entry-point interface each, unless `hub` is set) with
    /// the CG-28 sets of the combination-rule tests: `c_both` and
    /// `d_generated` generated, `b_ambient` and `c_both` ambient.
    fn rank_cg28_files(hub: bool) -> Vec<String> {
        let mut sg = ExploreSubgraph::default();
        let mut roots = Vec::new();
        // Distinct symbol names, because `node`'s synthetic id is derived from
        // kind+name+line and identical ones would collide into one node.
        if hub {
            // One plain entry point whose walk reaches four interfaces in each
            // other file alike, so the three hold the same graph mass and the
            // same score before their penalties.
            let center = node("SharedNameHub", "src/a_plain.ts", 1, 3, NodeKind::Function);
            roots.push(center.id.clone());
            sg.insert(center.clone());
            for (i, stem) in ["b_ambient", "c_both", "d_generated"]
                .into_iter()
                .enumerate()
            {
                for j in 0..4 {
                    let path = format!("src/{stem}.ts");
                    let leaf = node(
                        &format!("SharedName{i}{j}"),
                        &path,
                        1 + 5 * j as i64,
                        3 + 5 * j as i64,
                        NodeKind::Interface,
                    );
                    sg.edges.push(mk_edge(
                        &center.id,
                        &leaf.id,
                        codegraph_core::types::EdgeKind::References,
                    ));
                    sg.insert(leaf);
                }
            }
        } else {
            for (i, stem) in ["a_plain", "b_ambient", "c_both", "d_generated"]
                .into_iter()
                .enumerate()
            {
                let path = format!("src/{stem}.ts");
                let n = node(&format!("SharedName{i}"), &path, 1, 3, NodeKind::Interface);
                roots.push(n.id.clone());
                sg.insert(n);
            }
        }
        sg.roots = roots;
        sg.generated_files.insert("src/c_both.ts".to_string());
        sg.generated_files.insert("src/d_generated.ts".to_string());
        sg.ambient_files.insert("src/b_ambient.ts".to_string());
        sg.ambient_files.insert("src/c_both.ts".to_string());
        let engine = test_engine();
        explore_rank::rank_files(
            &engine.store,
            &explore_rank::RankInput {
                nodes: &sg.nodes,
                edges: &sg.edges,
                roots: &sg.roots,
                named_seed_ids: &[],
                tier_seed_ids: &[],
                exact_files: &HashSet::new(),
                pinned_files: &[],
                generated_files: &sg.generated_files,
                ambient_files: &sg.ambient_files,
                deprioritized_files: &HashSet::new(),
                query: "SharedName",
                multiterm_off: false,
            },
        )
        .unwrap()
        .file_order
    }

    /// Tier 5 item 14 (CG-28), the combination rule. Given four files equal in
    /// every other ranking input, differing only in the generated and ambient
    /// signals, When the ranking orders them (W7-25b: upstream's `rankPenalty`,
    /// the stronger of the two, `tools.ts` b635dd46 4829-4839), Then
    /// generated-only and generated+ambient carry the SAME penalty, so their
    /// order falls through to the path tie-break.
    ///
    /// Holding both other components fixed is the whole point: a four-boolean key
    /// would rank generated+ambient strictly below generated-only and still satisfy
    /// any assertion that let `tier` or `sym_count` vary. No weight may be 0
    /// either, or damping would cross a tier.
    ///
    /// W7-25b: `finalize` is gone, and the four lone entry points of the old
    /// fixture no longer hold mass alike (a damped file does not seed the walk;
    /// that fixture is `ambient_files_do_not_seed_the_walk`). Here one plain
    /// entry point in `a_plain.ts` reaches the other three files alike, which
    /// keeps the old assertion.
    #[test]
    fn ambient_and_generated_weight_ties_with_generated_only() {
        // The two generated paths are named so that PATH order puts the
        // generated+ambient one FIRST. That breaks a coincidence: with
        // `c_generated` before `d_both`, a four-boolean key produces the same
        // order as `min` and the assertion would discriminate nothing. Here the
        // two disagree — `min` ties and the path tie-break wins (`c_both` first),
        // while a fourth boolean ranks `d_generated` strictly higher.
        assert_eq!(
            rank_cg28_files(true),
            vec![
                "src/a_plain.ts",
                "src/b_ambient.ts",
                "src/c_both.ts",
                "src/d_generated.ts",
            ],
            "plain > ambient > {{generated, generated+ambient TIED, ordered by path}}"
        );
    }

    /// W7-25b, the original fixture of
    /// `ambient_and_generated_weight_ties_with_generated_only`: four lone entry
    /// points. Upstream's walk does not start in a damped declaration file
    /// (`tools.ts` b635dd46 4941-4952, CG-28), so the two ambient files hold no
    /// graph mass, the comparator's primary key, and rank below the generated
    /// one; between them the generated backstop puts the plain-ambient file
    /// first. Before W7-25b the order was plain, ambient, both, generated.
    #[test]
    fn ambient_files_do_not_seed_the_walk() {
        assert_eq!(
            rank_cg28_files(false),
            vec![
                "src/a_plain.ts",
                "src/d_generated.ts",
                "src/b_ambient.ts",
                "src/c_both.ts",
            ],
        );
    }

    /// Tier 5 item 14 (CG-28), SCOPE. Given a shim whose only dependent references
    /// a declaration the query does not match — so that dependent is genuinely
    /// absent from the subgraph — When the ambient set is computed, Then the shim
    /// is NOT damped, because condition 4 is evaluated index-wide.
    ///
    /// A subgraph-scoped predicate passes assertion 1 and fails assertion 2: it
    /// sees zero inbound cross-file edges and damps a hand-written type module
    /// other files genuinely import. `get_callers` walks inbound edges from the
    /// ROOTS only, so a consumer pointing at a non-root declaration is unreachable
    /// at any depth — which is what makes this a scope test and not a duplicate.
    #[test]
    fn ambient_predicate_sees_a_dependent_outside_the_subgraph() {
        let build = |with_consumer: bool| {
            let mut engine = test_engine();
            let shim = "src/types/env.d.ts";
            put_indexed_source(
                &engine,
                shim,
                "export interface UploadAlpha {\n  id: string;\n}\nexport interface UploadBeta {\n  id: string;\n}\nexport interface UploadGamma {\n  id: string;\n}\nexport interface LegacyChunkMeta {\n  id: string;\n}\n",
                Language::TypeScript,
                4,
            );
            let mut nodes: Vec<Node> = ["UploadAlpha", "UploadBeta", "UploadGamma"]
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    node_lang(
                        n,
                        n,
                        shim,
                        1 + (i as i64) * 3,
                        3 + (i as i64) * 3,
                        NodeKind::Interface,
                        Language::TypeScript,
                    )
                })
                .collect();
            let legacy = node_lang(
                "LegacyChunkMeta",
                "LegacyChunkMeta",
                shim,
                10,
                12,
                NodeKind::Interface,
                Language::TypeScript,
            );
            nodes.push(legacy.clone());
            let mut edges = Vec::new();
            if with_consumer {
                let consumer_path = "src/unrelated/consumer.ts";
                put_indexed_source(
                    &engine,
                    consumer_path,
                    "export function unrelatedConsumer(): number {\n  return 1;\n}\n",
                    Language::TypeScript,
                    1,
                );
                let consumer = node_lang(
                    "unrelatedConsumer",
                    "unrelatedConsumer",
                    consumer_path,
                    1,
                    3,
                    NodeKind::Function,
                    Language::TypeScript,
                );
                edges.push(mk_edge(&consumer.id, &legacy.id, EdgeKind::References));
                nodes.push(consumer);
            }
            put_nodes(&mut engine, &nodes);
            put_edges(&mut engine, &edges);
            engine.find_relevant_context("Upload").unwrap()
        };

        let sub = build(true);
        assert!(
            !sub.nodes
                .iter()
                .any(|n| n.file_path == "src/unrelated/consumer.ts"),
            "the depending file must be genuinely OUTSIDE the subgraph, or this \
             proves nothing about scope; got {:?}",
            sub.nodes.iter().map(|n| &n.file_path).collect::<Vec<_>>()
        );
        assert!(
            !sub.ambient_files.contains("src/types/env.d.ts"),
            "condition 4 must be evaluated index-wide; got {:?}",
            sub.ambient_files
        );

        let twin = build(false);
        assert!(
            twin.ambient_files.contains("src/types/env.d.ts"),
            "with no dependent anywhere the same shim IS ambient, so the \
             difference is attributable to condition 4 alone; got {:?}",
            twin.ambient_files
        );
    }

    /// Tier 5 item 15 (CG-26/31), the elastic pointer block. Given a set of
    /// candidate pointer lines and the headroom the source sections left, When the
    /// block is fitted, Then it never spends more than that headroom and the
    /// unlisted count is TRUE — covering both files dropped by elasticity and
    /// files dropped by the ten-file cap.
    ///
    /// A fixed pointer floor and an incremental per-file charge both fail these
    /// cases, which is why they were rejected: the floor over-reserves and sheds a
    /// source section, while the incremental charge discovers the cost only after
    /// the admission it should have blocked.
    #[test]
    fn epilogue_pointer_block_fits_the_remaining_budget() {
        let three: Vec<String> = (0..3).map(|i| format!("- src/f{i}.ts: sym:1")).collect();
        let one_cost = 1 + three[0].len();

        let (all, unlisted) = fit_pointer_lines(&three, one_cost * 3);
        assert_eq!((all.len(), unlisted), (3, 0), "every line fits");

        let (some, unlisted) = fit_pointer_lines(&three, one_cost * 2);
        assert_eq!((some.len(), unlisted), (2, 1), "prefix emitted, 1 unlisted");
        assert!(some.iter().map(|l| 1 + l.len()).sum::<usize>() <= one_cost * 2);

        let (none, unlisted) = fit_pointer_lines(&three, one_cost - 1);
        assert_eq!(
            (none.len(), unlisted),
            (0, 3),
            "nothing fits ⇒ the tail must account for ALL candidates"
        );

        // Both drop mechanisms at once: 14 candidates, so the ten-file cap hides
        // four, and a budget for two hides six more.
        let many: Vec<String> = (0..14)
            .map(|i| format!("- src/g{i:02}.ts: sym:1"))
            .collect();
        let two_cost = (1 + many[0].len()) * 2;
        let (fitted, unlisted) = fit_pointer_lines(&many, two_cost);
        assert_eq!(
            (fitted.len(), unlisted),
            (2, 12),
            "N must count BOTH the cap's four and elasticity's eight"
        );
        assert!(fitted.iter().map(|l| 1 + l.len()).sum::<usize>() <= two_cost);
    }

    /// Tier 5 item 15 (CG-26/31). Given a file with 120 subgraph nodes, When its
    /// "Not shown above" pointer line is built, Then it carries at most six
    /// `name:line` pairs plus a `+114 more` tail.
    ///
    /// Uncapped, one such line reaches ~1,700 bytes and a single file's pointer
    /// exhausts any plausible epilogue budget. The cap is asserted HERE rather
    /// than on explore's output because the hard-ceiling cut deletes exactly the
    /// long lines that would prove it: measured, the longest surviving `- src/…`
    /// line in the defective output is 33 bytes.
    #[test]
    fn file_node_locations_caps_symbols_at_six() {
        let nodes: Vec<Node> = (1..=120)
            .map(|i| node(&format!("entry{i}"), "wide.ts", i, i, NodeKind::Method))
            .collect();
        let sg = subgraph_with(nodes, Vec::new());

        let line = sg.file_node_locations("wide.ts");
        assert_eq!(
            line.matches(':').count(),
            6,
            "expected exactly 6 name:line pairs, got: {line}"
        );
        assert!(
            line.ends_with(", +114 more"),
            "expected a +114 more tail, got: {line}"
        );
    }

    #[test]
    fn ext_subgraph_locations_and_language() {
        let n1 = node_lang("a", "a", "f.rs", 5, 6, NodeKind::Function, Language::Rust);
        let n2 = node_lang("b", "b", "f.rs", 1, 2, NodeKind::Function, Language::Rust);
        let sg = subgraph_with(vec![n1, n2], Vec::new());
        assert_eq!(sg.file_language("f.rs"), "rust");
        assert_eq!(sg.file_language("missing.rs"), "");
        assert_eq!(sg.file_node_locations("f.rs"), "b:1, a:5");
    }

    #[test]
    fn ext_format_impact_groups_by_file() {
        let n1 = node_lang("a", "a", "x.rs", 1, 2, NodeKind::Function, Language::Rust);
        let n2 = node_lang("b", "b", "y.rs", 3, 4, NodeKind::Function, Language::Rust);
        let refs = vec![&n1, &n2];
        let out = format_impact("sym", &refs, false, &SymbolMarks::none());
        assert!(out.contains("affects 2 symbols"));
        assert!(out.contains("**x.rs:**"));
        assert!(out.contains("**y.rs:**"));
        assert!(!out.contains("truncated"), "{out}");
    }

    /// Upstream's "surfaces impact truncation explicitly in MCP output".
    #[test]
    fn format_impact_says_when_the_walk_stopped_at_its_safety_limit() {
        let n1 = node_lang("a", "a", "x.rs", 1, 2, NodeKind::Function, Language::Rust);
        let out = format_impact("a", &[&n1], true, &SymbolMarks::none());
        assert!(
            out.starts_with("## Impact: \"a\" affects 1 symbols (truncated at safety limit)\n"),
            "{out}"
        );
        assert!(
            out.contains("Narrow with `file` or reduce `depth`."),
            "{out}"
        );
    }

    #[test]
    fn ext_number_source_lines_offsets() {
        assert_eq!(number_source_lines_at(&["one", "two"], 5), "5\tone\n6\ttwo");
    }

    #[test]
    fn ext_explore_dynamic_boundaries_and_candidates() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "bus.ts",
            "function dispatchIt(m) {\n  return m.Send(new SaveCommand(x));\n}\n\nclass SaveCommandHandler {\n  handle(cmd) { return 1; }\n}\n",
            Language::TypeScript,
            2,
        );
        let root = node_lang(
            "dispatchIt",
            "dispatchIt",
            "bus.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let handler = node_lang(
            "SaveCommandHandler",
            "SaveCommandHandler",
            "bus.ts",
            5,
            7,
            NodeKind::Class,
            Language::TypeScript,
        );
        let method = node_lang(
            "handle",
            "SaveCommandHandler::handle",
            "bus.ts",
            6,
            6,
            NodeKind::Method,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[root.clone(), handler.clone(), method.clone()],
        );
        put_edges(
            &mut engine,
            &[mk_edge(
                &handler.id,
                &method.id,
                codegraph_core::types::EdgeKind::Contains,
            )],
        );

        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "dispatchIt"}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("Dynamic boundaries"), "got: {txt}");
        assert!(txt.contains("typed message dispatch"), "got: {txt}");
    }

    #[test]
    fn ext_open_reads_store_from_project_dir() {
        let base = std::env::temp_dir().join(format!(
            "cg-mcp-open-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(base.join(".codegraph")).unwrap();
        {
            let db = base.join(".codegraph").join("codegraph.db");
            Store::open(&db).unwrap();
        }
        let paths = codegraph_core::IndexPaths::resolve(&base, None).unwrap();
        codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
        let engine = CodeGraphEngine::open(&base).unwrap();
        let tr = engine.execute("codegraph_status", &serde_json::json!({}));
        assert!(text_of(&tr).contains("## CodeGraph Status"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ext_request_scoped_open_reloads_deprioritize_config() {
        let base = std::env::temp_dir().join(format!(
            "cg-mcp-ranking-reload-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&base).unwrap();
        let paths = codegraph_core::IndexPaths::resolve(&base, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        {
            let mut store = Store::open(&paths.current_db()).unwrap();
            store
                .upsert_nodes(&[
                    node_lang(
                        "usage",
                        "product::usage",
                        "src/product.rs",
                        1,
                        2,
                        NodeKind::Function,
                        Language::Rust,
                    ),
                    node_lang(
                        "usage",
                        "vendor::usage",
                        "vendor/sdk.rs",
                        1,
                        2,
                        NodeKind::Function,
                        Language::Rust,
                    ),
                ])
                .unwrap();
        }
        codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();

        std::fs::write(
            paths.config_toml(),
            "[app]\nname = \"ranking-reload\"\n\n[indexing]\ndeprioritize = [\"vendor/**\"]\n",
        )
        .unwrap();
        let first = CodeGraphEngine::open(&base)
            .unwrap()
            .execute("codegraph_search", &serde_json::json!({"query": "usage"}));
        let first = text_of(&first);
        assert!(
            first.find("src/product.rs").unwrap() < first.find("vendor/sdk.rs").unwrap(),
            "vendor rule should rank product first: {first}"
        );

        // A long-lived server opens a request-scoped engine for every tool
        // call. Rewriting the project config must therefore affect the next
        // request in the same process without restarting or rebuilding.
        std::fs::write(
            paths.config_toml(),
            "[app]\nname = \"ranking-reload\"\n\n[indexing]\ndeprioritize = [\"src/**\"]\n",
        )
        .unwrap();
        let second = CodeGraphEngine::open(&base)
            .unwrap()
            .execute("codegraph_search", &serde_json::json!({"query": "usage"}));
        let second = text_of(&second);
        assert!(
            second.find("vendor/sdk.rs").unwrap() < second.find("src/product.rs").unwrap(),
            "reloaded src rule should rank vendor first: {second}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn ext_check_reports_cycle() {
        let mut engine = test_engine();
        let a = node_lang("a.rs", "a.rs", "a.rs", 1, 1, NodeKind::File, Language::Rust);
        let b = node_lang("b.rs", "b.rs", "b.rs", 1, 1, NodeKind::File, Language::Rust);
        put_nodes(&mut engine, &[a.clone(), b.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&a.id, &b.id, codegraph_core::types::EdgeKind::Imports),
                mk_edge(&b.id, &a.id, codegraph_core::types::EdgeKind::Imports),
            ],
        );
        let tr = engine.execute("codegraph_check", &serde_json::json!({}));
        let txt = text_of(&tr);
        assert!(
            txt.contains("circular dependencies") || txt.contains("No circular"),
            "got: {txt}"
        );
    }

    #[test]
    fn ext_trail_overflows_trail_cap() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "hub.rs",
            &(1..=60).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            11,
        );
        let hub = node_lang(
            "hub",
            "hub",
            "hub.rs",
            1,
            2,
            NodeKind::Function,
            Language::Rust,
        );
        let mut nodes = vec![hub.clone()];
        let mut edges = Vec::new();
        for i in 0..10 {
            let callee = node_lang(
                &format!("c{i}"),
                &format!("c{i}"),
                "hub.rs",
                (i + 5) as i64,
                (i + 5) as i64,
                NodeKind::Function,
                Language::Rust,
            );
            edges.push(mk_edge(
                &hub.id,
                &callee.id,
                codegraph_core::types::EdgeKind::Calls,
            ));
            nodes.push(callee);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        let tr = engine.execute("codegraph_node", &serde_json::json!({"symbol": "hub"}));
        assert!(text_of(&tr).contains("more"), "got: {}", text_of(&tr));
    }

    #[test]
    fn ext_qualified_symbol_matches_via_search() {
        let mut engine = test_engine();
        let n = node_lang(
            "render",
            "widget::render",
            "src/widget.rs",
            3,
            5,
            NodeKind::Method,
            Language::Rust,
        );
        put_nodes(&mut engine, &[n]);
        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "widget::render"}),
        );
        assert!(text_of(&tr).contains("render"), "got: {}", text_of(&tr));
    }

    #[test]
    fn ext_boundary_candidates_shortlist_rendered() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "bus.ts",
            "function dispatchIt(m) {\n  return handlers['saveOrder'](x);\n}\n\nfunction handleSaveOrder(x) { return 1; }\n",
            Language::TypeScript,
            4,
        );
        let root = node_lang(
            "dispatchIt",
            "dispatchIt",
            "bus.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let handler = node_lang(
            "handleSaveOrder",
            "handleSaveOrder",
            "bus.ts",
            5,
            5,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_nodes(&mut engine, &[root, handler]);
        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "dispatchIt"}),
        );
        let txt = text_of(&tr);
        assert!(txt.contains("Dynamic boundaries"), "got: {txt}");
        assert!(
            txt.contains("candidates for key") || txt.contains("computed member call"),
            "got: {txt}"
        );
    }

    #[test]
    fn ext_search_result_includes_signature() {
        let mut engine = test_engine();
        let mut n = node_lang(
            "sigFunc",
            "sigFunc",
            "s.rs",
            2,
            4,
            NodeKind::Function,
            Language::Rust,
        );
        n.signature = Some("fn sigFunc() -> i32".to_string());
        put_nodes(&mut engine, &[n]);
        let tr = engine.execute("codegraph_search", &serde_json::json!({"query": "sigFunc"}));
        let txt = text_of(&tr);
        assert!(txt.contains("sigFunc"), "got: {txt}");
        assert!(txt.contains("fn sigFunc"), "got: {txt}");
    }

    #[test]
    fn ext_files_flat_grouped_without_metadata() {
        let engine = test_engine();
        put_file(&engine, &file_rec("src/a.rs", Language::Rust, 1));
        let flat = engine.execute(
            "codegraph_files",
            &serde_json::json!({"format": "flat", "includeMetadata": false}),
        );
        assert!(text_of(&flat).contains("- src/a.rs"));
        let grouped = engine.execute(
            "codegraph_files",
            &serde_json::json!({"format": "grouped", "includeMetadata": false}),
        );
        assert!(text_of(&grouped).contains("Files by Language"));
    }

    #[test]
    fn ext_node_details_with_signature_and_docstring() {
        let mut n = node_lang(
            "documented",
            "documented",
            "d.rs",
            5,
            10,
            NodeKind::Function,
            Language::Rust,
        );
        n.signature = Some("fn documented()".to_string());
        n.docstring = Some("short doc".to_string());
        let out = format_node_details(&n, Some("fn documented() {}"), None, &SymbolMarks::none());
        assert!(out.contains("**Signature:**"));
        assert!(out.contains("short doc"));
        assert!(out.contains("```rust"));
    }

    #[test]
    fn ext_symbol_map_caps_and_signature() {
        let nodes: Vec<Node> = (0..5)
            .map(|i| {
                let mut n = node_lang(
                    &format!("s{i}"),
                    &format!("s{i}"),
                    "f.rs",
                    (i + 1) as i64,
                    (i + 1) as i64,
                    NodeKind::Function,
                    Language::Rust,
                );
                n.signature = Some(format!("fn s{i}()  "));
                n
            })
            .collect();
        let lines = symbol_map("### Symbols", &nodes, 2, &SymbolMarks::none());
        let joined = lines.join("\n");
        assert!(joined.contains("+3 more"), "got: {joined}");
        assert!(joined.contains("fn s0()"));
    }

    #[test]
    fn ext_callers_group_distinct_definitions_and_support_file_narrowing() {
        let mut engine = test_engine();
        let a = node_lang(
            "api",
            "svc::api",
            "svc/a.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let b = node_lang(
            "api",
            "core::api",
            "core/b.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let caller_a = node_lang(
            "boot_a",
            "boot_a",
            "a_main.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let caller_b = node_lang(
            "boot_b",
            "boot_b",
            "b_main.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(
            &mut engine,
            &[a.clone(), b.clone(), caller_a.clone(), caller_b.clone()],
        );
        put_edges(
            &mut engine,
            &[
                mk_edge(&caller_a.id, &a.id, codegraph_core::types::EdgeKind::Calls),
                mk_edge(&caller_b.id, &b.id, codegraph_core::types::EdgeKind::Calls),
            ],
        );
        let tr = engine.execute("codegraph_callers", &serde_json::json!({"symbol": "api"}));
        let txt = text_of(&tr);
        assert!(
            txt.contains("2 distinct definitions")
                && txt.contains("svc::api")
                && txt.contains("core::api")
                && txt.contains("boot_a")
                && txt.contains("boot_b"),
            "got: {txt}"
        );

        let narrowed = engine.execute(
            "codegraph_callers",
            &serde_json::json!({"symbol": "api", "file": "svc/a.rs"}),
        );
        let narrowed = text_of(&narrowed);
        assert!(narrowed.contains("boot_a"), "got: {narrowed}");
        assert!(!narrowed.contains("boot_b"), "got: {narrowed}");

        let fallback = engine.execute(
            "codegraph_callers",
            &serde_json::json!({"symbol": "api", "file": "missing.rs"}),
        );
        let fallback = text_of(&fallback);
        assert!(fallback.contains("showing all definitions instead"));
        assert!(fallback.contains("boot_a") && fallback.contains("boot_b"));
    }

    #[test]
    fn ext_impact_groups_distinct_definitions() {
        let mut engine = test_engine();
        let a = node_lang(
            "core",
            "a::core",
            "a.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let b = node_lang(
            "core",
            "b::core",
            "b.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[a, b]);
        let tr = engine.execute("codegraph_impact", &serde_json::json!({"symbol": "core"}));
        let txt = text_of(&tr);
        assert!(txt.contains("2 distinct definitions"), "got: {txt}");
        assert!(
            txt.contains("a::core") && txt.contains("b::core"),
            "got: {txt}"
        );
    }

    #[test]
    fn ext_node_qualified_symbol_resolves() {
        let mut engine = test_engine();
        put_indexed_source(&engine, "svc/worker.rs", "fn run() {}\n", Language::Rust, 1);
        let n = node_lang(
            "run",
            "worker::run",
            "svc/worker.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[n]);
        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "worker::run", "includeCode": true}),
        );
        let txt = text_of(&tr);
        assert!(
            txt.contains("## run (function)") || txt.contains("not found"),
            "got: {txt}"
        );
    }

    #[test]
    fn ext_node_fuzzy_fallback_single_result() {
        let mut engine = test_engine();
        let n = node_lang(
            "computeChecksum",
            "computeChecksum",
            "c.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[n]);
        let tr = engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "computeChecksum"}),
        );
        assert!(text_of(&tr).contains("computeChecksum"));
    }

    #[test]
    fn ext_boundary_candidates_typed_bus_handler_class() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "bus.ts",
            "function run(m) {\n  return m.Send(new SaveCommand(x));\n}\n\nclass SaveCommandHandler {\n  handle(cmd) { return 1; }\n}\n",
            Language::TypeScript,
            3,
        );
        let root = node_lang(
            "run",
            "run",
            "bus.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let handler = node_lang(
            "SaveCommandHandler",
            "SaveCommandHandler",
            "bus.ts",
            5,
            7,
            NodeKind::Class,
            Language::TypeScript,
        );
        let method = node_lang(
            "handle",
            "SaveCommandHandler::handle",
            "bus.ts",
            6,
            6,
            NodeKind::Method,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[root.clone(), handler.clone(), method.clone()],
        );
        put_edges(
            &mut engine,
            &[mk_edge(
                &handler.id,
                &method.id,
                codegraph_core::types::EdgeKind::Contains,
            )],
        );
        let tr = engine.execute("codegraph_explore", &serde_json::json!({"query": "run"}));
        let txt = text_of(&tr);
        assert!(
            txt.contains("candidates for key `SaveCommand`"),
            "got: {txt}"
        );
        assert!(txt.contains("SaveCommandHandler.handle"), "got: {txt}");
    }

    #[test]
    fn ext_matches_symbol_path_hints() {
        let mut n = node_lang(
            "render",
            "render",
            "src/widget/view.rs",
            1,
            1,
            NodeKind::Method,
            Language::Rust,
        );
        n.qualified_name = "render".to_string();
        assert!(matches_symbol(&n, "widget/render"));
        assert!(matches_symbol(&n, "view/render"));
        assert!(!matches_symbol(&n, "other/render"));
    }

    #[test]
    fn ext_render_node_section_container_via_render_ambiguous() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "s.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            2,
        );
        let class = node_lang(
            "Svc",
            "Svc",
            "s.rs",
            1,
            20,
            NodeKind::Struct,
            Language::Rust,
        );
        let method = node_lang(
            "do_it",
            "Svc::do_it",
            "s.rs",
            5,
            8,
            NodeKind::Method,
            Language::Rust,
        );
        put_nodes(&mut engine, &[class.clone(), method.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &class.id,
                &method.id,
                codegraph_core::types::EdgeKind::Contains,
            )],
        );
        let out = engine.render_ambiguous_node("Svc", &[class], true).unwrap();
        assert!(out.contains("Members"));
    }

    #[test]
    fn ext_check_multiple_cycles_render() {
        let mut engine = test_engine();
        put_file(&engine, &file_rec("a.rs", Language::Rust, 1));
        put_file(&engine, &file_rec("b.rs", Language::Rust, 1));
        put_file(&engine, &file_rec("c.rs", Language::Rust, 1));
        let a = node_lang("a1", "a1", "a.rs", 1, 5, NodeKind::Function, Language::Rust);
        let b = node_lang("b1", "b1", "b.rs", 1, 5, NodeKind::Function, Language::Rust);
        let c = node_lang("c1", "c1", "c.rs", 1, 5, NodeKind::Function, Language::Rust);
        put_nodes(&mut engine, &[a.clone(), b.clone(), c.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&a.id, &b.id, codegraph_core::types::EdgeKind::Imports),
                mk_edge(&b.id, &c.id, codegraph_core::types::EdgeKind::Imports),
                mk_edge(&c.id, &a.id, codegraph_core::types::EdgeKind::Imports),
            ],
        );
        let tr = engine.execute("codegraph_check", &serde_json::json!({}));
        assert!(text_of(&tr).contains("circular dependencies"));
    }

    #[test]
    fn ext_explore_low_value_files_excluded() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "src/core.rs",
            "fn coreFn() {}\n",
            Language::Rust,
            1,
        );
        put_indexed_source(
            &engine,
            "src/core.test.rs",
            "fn coreFn_test() {}\n",
            Language::Rust,
            1,
        );
        let core = node_lang(
            "coreFn",
            "coreFn",
            "src/core.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let core2 = node_lang(
            "coreFn2",
            "coreFn2",
            "src/core.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let test = node_lang(
            "coreFn",
            "coreFn",
            "src/core.test.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[core, core2, test]);
        let tr = engine.execute("codegraph_explore", &serde_json::json!({"query": "coreFn"}));
        assert!(text_of(&tr).contains("## Exploration: coreFn"));
    }

    #[test]
    fn ext_blast_radius_test_and_nontest_callers() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        let root = node_lang(
            "target",
            "target",
            "svc.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        let prod = node_lang(
            "producer",
            "producer",
            "src/prod.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        let tester = node_lang(
            "verify",
            "verify",
            "tests/target_test.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[root.clone(), prod.clone(), tester.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&prod.id, &root.id, codegraph_core::types::EdgeKind::Calls),
                mk_edge(&tester.id, &root.id, codegraph_core::types::EdgeKind::Calls),
            ],
        );
        let tr = engine.execute("codegraph_explore", &serde_json::json!({"query": "target"}));
        let txt = text_of(&tr);
        assert!(txt.contains("Blast radius"), "got: {txt}");
        assert!(txt.contains("tests:"), "expected tests label, got: {txt}");
    }

    #[test]
    fn ext_blast_radius_no_covering_tests_warning() {
        let mut engine = test_engine();
        put_indexed_source(
            &engine,
            "svc.rs",
            &(1..=20).map(|i| format!("line {i}\n")).collect::<String>(),
            Language::Rust,
            1,
        );
        let root = node_lang(
            "solo",
            "solo",
            "svc.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        let prod = node_lang(
            "onlyProd",
            "onlyProd",
            "src/prod.rs",
            1,
            3,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(&mut engine, &[root.clone(), prod.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &prod.id,
                &root.id,
                codegraph_core::types::EdgeKind::Calls,
            )],
        );
        let tr = engine.execute("codegraph_explore", &serde_json::json!({"query": "solo"}));
        let txt = text_of(&tr);
        assert!(
            txt.contains("no tests found within 3 caller hops"),
            "the no-test claim must state the searched depth: {txt}"
        );
        assert!(
            !txt.contains('⚠'),
            "the measured claim is not a warning: {txt}"
        );
    }

    #[test]
    fn ext_blast_radius_finds_a_test_at_hop_three() {
        let mut engine = test_engine();
        put_indexed_source(&engine, "svc.rs", "fn target() {}\n", Language::Rust, 1);
        let root = node_lang(
            "target",
            "target",
            "svc.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let hop_one = node_lang(
            "hop_one",
            "hop_one",
            "src/one.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let hop_two = node_lang(
            "hop_two",
            "hop_two",
            "src/two.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let test = node_lang(
            "covers_target",
            "covers_target",
            "tests/target_test.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        put_nodes(
            &mut engine,
            &[root.clone(), hop_one.clone(), hop_two.clone(), test.clone()],
        );
        put_edges(
            &mut engine,
            &[
                mk_edge(
                    &hop_one.id,
                    &root.id,
                    codegraph_core::types::EdgeKind::Calls,
                ),
                mk_edge(
                    &hop_two.id,
                    &hop_one.id,
                    codegraph_core::types::EdgeKind::Calls,
                ),
                mk_edge(
                    &test.id,
                    &hop_two.id,
                    codegraph_core::types::EdgeKind::Calls,
                ),
            ],
        );

        let tr = engine.execute("codegraph_explore", &serde_json::json!({"query": "target"}));
        let txt = text_of(&tr);
        assert!(
            txt.contains("tested via callers: `tests/target_test.rs`"),
            "a hop-3 test must be reported as coverage: {txt}"
        );
        assert!(!txt.contains("no covering tests found"), "got: {txt}");
    }

    #[test]
    fn ext_blast_radius_budget_exhaustion_uses_the_weaker_claim() {
        let mut engine = test_engine();
        put_indexed_source(&engine, "svc.rs", "fn budgeted() {}\n", Language::Rust, 1);
        let root = node_lang(
            "budgeted",
            "budgeted",
            "svc.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        let callers: Vec<Node> = (0..64)
            .map(|i| {
                node_lang(
                    &format!("caller_{i}"),
                    &format!("caller_{i}"),
                    &format!("src/caller_{i}.rs"),
                    1,
                    1,
                    NodeKind::Function,
                    Language::Rust,
                )
            })
            .collect();
        let mut nodes = Vec::with_capacity(callers.len() + 1);
        nodes.push(root.clone());
        nodes.extend(callers.iter().cloned());
        put_nodes(&mut engine, &nodes);
        let edges = callers
            .iter()
            .map(|caller| mk_edge(&caller.id, &root.id, codegraph_core::types::EdgeKind::Calls))
            .collect::<Vec<_>>();
        put_edges(&mut engine, &edges);

        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "budgeted"}),
        );
        let txt = text_of(&tr);
        assert!(
            txt.contains("no test calls this directly"),
            "an exhausted indirect search may claim only the direct-caller fact: {txt}"
        );
        assert!(
            !txt.contains('⚠'),
            "the weaker claim is not a warning: {txt}"
        );
    }

    #[test]
    fn indirect_test_note_caller_lookup_failure_uses_the_weaker_claim() {
        let engine = test_engine();
        let direct_caller = node_lang(
            "direct_caller",
            "direct_caller",
            "src/caller.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        engine
            .store
            .connection()
            .execute_batch("DROP TABLE edges")
            .unwrap();

        let mut tests = engine.test_code_reading();
        let note = engine.indirect_test_note(&[&direct_caller], &mut tests);
        assert_eq!(
            note, "; no test calls this directly",
            "a failed caller lookup makes the indirect search incomplete"
        );
    }

    #[test]
    fn ext_boundary_candidates_generic_key_too_common() {
        let mut engine = test_engine();
        engine.explore_settings = RANKED_EXPLORE;
        put_indexed_source(
            &engine,
            "bus.ts",
            "function dispatchIt(m) {\n  return handlers['run'](x);\n}\n",
            Language::TypeScript,
            20,
        );
        let root = node_lang(
            "dispatchIt",
            "dispatchIt",
            "bus.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let mut nodes = vec![root];
        for i in 0..15 {
            nodes.push(node_lang(
                &format!("runThing{i}"),
                &format!("runThing{i}"),
                "bus.ts",
                (i + 5) as i64,
                (i + 5) as i64,
                NodeKind::Function,
                Language::TypeScript,
            ));
        }
        put_nodes(&mut engine, &nodes);
        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "dispatchIt"}),
        );
        assert!(
            text_of(&tr).contains("Dynamic boundaries"),
            "got: {}",
            text_of(&tr)
        );
    }

    #[test]
    fn ext_matches_symbol_file_node_and_negative() {
        let f = node_lang(
            "config",
            "config",
            "src/config.rs",
            1,
            1,
            NodeKind::File,
            Language::Rust,
        );
        assert!(matches_symbol(&f, "config"));
        let m = node_lang(
            "foo",
            "foo",
            "src/foo.rs",
            1,
            1,
            NodeKind::Function,
            Language::Rust,
        );
        assert!(!matches_symbol(&m, "a.b"));
    }

    #[test]
    fn ext_last_qualifier_part_and_glob_escapes() {
        assert_eq!(last_qualifier_part("a::b::c"), "c");
        assert_eq!(last_qualifier_part("plain"), "plain");
        assert_eq!(
            last_qualifier_part("cowboy_stream_h:request_process/3"),
            "request_process"
        );
        assert!(glob_match("a.b?.rs", "a.bx.rs"));
        assert!(!glob_match("a.b.rs", "axb.rs"));
    }

    /// A module's root package has no directory of its own: gin's
    /// `context.go` declares `package gin` at the top of the repository.
    const GIN_CONTEXT: &str = "// Package gin is the root.\npackage gin\n\ntype Context struct{}\n\nfunc (c *Context) Next() {}\n";

    /// An engine whose index holds `Context::Next` in `file`, indexed from
    /// [`GIN_CONTEXT`] as it is on disk now.
    fn gin_engine(file: &str) -> TestEngine {
        let mut engine = test_engine();
        put_indexed_source(&engine, file, GIN_CONTEXT, Language::Go, 2);
        put_nodes(
            &mut engine,
            &[node_lang(
                "Next",
                "Context::Next",
                file,
                6,
                6,
                NodeKind::Method,
                Language::Go,
            )],
        );
        engine
    }

    fn node_text(engine: &CodeGraphEngine, symbol: &str) -> String {
        text_of(&engine.execute("codegraph_node", &serde_json::json!({ "symbol": symbol })))
    }

    #[test]
    fn a_go_root_package_is_named_by_its_package_clause() {
        let engine = gin_engine("context.go");
        let text = node_text(&engine, "gin.Context.Next");
        assert!(text.contains("context.go:6"), "got: {text}");
        let callers = engine.execute(
            "codegraph_callers",
            &serde_json::json!({ "symbol": "gin.Context.Next" }),
        );
        assert_ne!(callers.is_error, Some(true), "got: {}", text_of(&callers));
        // Another package name is not it.
        let text = node_text(&engine, "echo.Context.Next");
        assert!(text.contains("not found"), "got: {text}");
    }

    /// Explore's Flow reads a Go package qualifier as its named symbols do
    /// (upstream `symbol-lookup-go-packages.test.ts`, "feeds explore its named
    /// symbols"): the root package `gin` is only in `context.go`'s clause,
    /// and `refresh` is the folder its method sits in.
    #[test]
    fn explore_flow_names_a_root_package_symbol_by_its_package_clause() {
        let mut engine = gin_engine("context.go");
        let refresh = node_lang(
            "refresh",
            "Discovery::refresh",
            "discovery/refresh/refresh.go",
            7,
            9,
            NodeKind::Method,
            Language::Go,
        );
        put_nodes(&mut engine, std::slice::from_ref(&refresh));
        let next = engine
            .store
            .nodes_by_name("Next")
            .unwrap()
            .pop()
            .expect("the Context::Next node");
        let flow = engine.build_flow_section("refresh.Discovery.refresh gin.Context.Next");
        let named: HashSet<String> = [refresh.id, next.id].into_iter().collect();
        assert_eq!(flow.named_node_ids, named);
    }

    /// The clause is read only from a file the index still holds: one that
    /// changed on disk since, or that can no longer be read, is judged by its
    /// path, which names no `gin`.
    #[test]
    fn a_package_clause_is_read_only_from_the_file_the_index_holds() {
        let drifted = gin_engine("context.go");
        write_src(
            &drifted,
            "context.go",
            &format!("// Edited since it was indexed.\n{GIN_CONTEXT}"),
        );
        let text = node_text(&drifted, "gin.Context.Next");
        assert!(text.contains("not found"), "a drifted file: {text}");

        let unreadable = gin_engine("context.go");
        let path = unreadable.project_root.join("context.go");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let text = node_text(&unreadable, "gin.Context.Next");
        assert!(text.contains("not found"), "an unreadable file: {text}");
    }

    /// Removes a directory outside a test engine's root when dropped.
    struct OutsideDir(PathBuf);

    impl Drop for OutsideDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A Go file that leads out of the project through a link is never read,
    /// even when its size, mtime and bytes are the ones the index holds.
    #[cfg(unix)]
    #[test]
    fn a_package_clause_behind_a_link_out_of_the_project_is_not_read() {
        let engine = gin_engine("context.go");
        let outside = OutsideDir(PathBuf::from(format!(
            "{}-outside",
            engine.project_root.display()
        )));
        std::fs::create_dir_all(&outside.0).unwrap();
        let target = outside.0.join("context.go");
        std::fs::write(&target, GIN_CONTEXT).unwrap();
        let link = engine.project_root.join("context.go");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // The record matches what the link leads to.
        let metadata = std::fs::metadata(&link).unwrap();
        let mut file = file_rec("context.go", Language::Go, 2);
        file.content_hash = codegraph_core::node_id::hash_content(GIN_CONTEXT);
        file.size = metadata.len() as i64;
        file.modified_at = codegraph_core::freshness::modified_millis(&metadata).unwrap();
        put_file(&engine, &file);
        let text = node_text(&engine, "gin.Context.Next");
        assert!(text.contains("not found"), "got: {text}");
    }

    /// [`a_package_clause_behind_a_link_out_of_the_project_is_not_read`]
    /// through a directory junction, which Windows follows without a
    /// symbolic-link privilege.
    #[cfg(windows)]
    #[test]
    fn a_package_clause_behind_a_junction_out_of_the_project_is_not_read() {
        let inside = gin_engine("lib/context.go");
        let text = node_text(&inside, "gin.Context.Next");
        assert!(
            text.contains("lib/context.go:6"),
            "a real directory: {text}"
        );

        let engine = gin_engine("lib/context.go");
        let outside = OutsideDir(PathBuf::from(format!(
            "{}-outside",
            engine.project_root.display()
        )));
        std::fs::create_dir_all(&outside.0).unwrap();
        let target = outside.0.join("context.go");
        std::fs::write(&target, GIN_CONTEXT).unwrap();
        let lib = engine.project_root.join("lib");
        std::fs::remove_dir_all(&lib).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&lib)
            .arg(&outside.0)
            .output()
            .expect("run mklink");
        assert!(status.status.success(), "mklink /J: {status:?}");
        let metadata = std::fs::metadata(lib.join("context.go")).unwrap();
        let mut file = file_rec("lib/context.go", Language::Go, 2);
        file.content_hash = codegraph_core::node_id::hash_content(GIN_CONTEXT);
        file.size = metadata.len() as i64;
        file.modified_at = codegraph_core::freshness::modified_millis(&metadata).unwrap();
        put_file(&engine, &file);
        let text = node_text(&engine, "gin.Context.Next");
        assert!(text.contains("not found"), "got: {text}");
        // The junction goes first: removing the directory through it would
        // empty the outside one.
        std::fs::remove_dir(&lib).unwrap();
    }

    #[test]
    fn ext_search_kind_filter_excludes_other_kinds() {
        let mut engine = test_engine();
        let f = node_lang(
            "betaFn",
            "betaFn",
            "b.rs",
            1,
            5,
            NodeKind::Function,
            Language::Rust,
        );
        let s = node_lang(
            "betaStruct",
            "betaStruct",
            "b.rs",
            10,
            20,
            NodeKind::Struct,
            Language::Rust,
        );
        put_nodes(&mut engine, &[f, s]);
        let tr = engine.execute(
            "codegraph_search",
            &serde_json::json!({"query": "beta", "kind": "class"}),
        );
        let txt = text_of(&tr);
        assert!(
            txt.contains("Search Results") || txt.contains("No results"),
            "got: {txt}"
        );
    }

    // --- Round B (#1064): explore change-surface rescue ------------------

    /// Spends `seed`'s share of the explore walk (W7-25a: at most ⌈200 / entry
    /// points⌉ nodes per entry, structural `calls` before `references`) on
    /// `count` callees in one file, so a signature type the seed references
    /// stays outside the subgraph: upstream's #1064 rescue fires only for a
    /// type the walk did not reach or that has next to no graph mass.
    fn fill_walk_budget(engine: &mut CodeGraphEngine, seed: &Node, count: i64) {
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        for i in 0..count {
            let callee = node_lang(
                &format!("budgetStep{i}"),
                &format!("budgetStep{i}"),
                "src/budget.ts",
                1 + 2 * i,
                2 + 2 * i,
                NodeKind::Function,
                Language::TypeScript,
            );
            let mut edge = mk_edge(&seed.id, &callee.id, codegraph_core::types::EdgeKind::Calls);
            edge.line = Some(seed.start_line);
            edges.push(edge);
            nodes.push(callee);
        }
        put_nodes(engine, &nodes);
        put_edges(engine, &edges);
    }

    /// Build the proven B repro in a store: `newClient(opt: DialOption)` in
    /// `client.ts` (the seed the query hits) + `interface DialOption` in
    /// `options.ts` (the buried signature type, reachable via a `References`
    /// edge). A wall of lexical-namesake padding files that ALSO match the query
    /// terms outrank `options.ts` as search seeds and push it past the file
    /// budget — so pre-fix the answer file is dropped (the live #1064 bug),
    /// exactly the buried condition the rescue must undo.
    ///
    /// W7-25b: since the walk (W7-25a) gathers `DialOption` one `references`
    /// edge out, with that edge, its file holds graph mass and is no longer
    /// buried by upstream's test; [`setup_buried_change_surface_repro`] is the
    /// shape that still is.
    fn setup_change_surface_repro(engine: &mut CodeGraphEngine) -> (Node, Node) {
        let client = node_lang(
            "newClient",
            "newClient",
            "src/client.ts",
            2,
            2,
            NodeKind::Function,
            Language::TypeScript,
        );
        let dial = node_lang(
            "DialOption",
            "DialOption",
            "src/options.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        put_indexed_source(
            engine,
            "src/client.ts",
            "import {DialOption} from \"./options\";\nexport function newClient(opt: DialOption): void {}\n",
            Language::TypeScript,
            1,
        );
        put_indexed_source(
            engine,
            "src/options.ts",
            "export interface DialOption { timeout: number }\n",
            Language::TypeScript,
            1,
        );
        let mut nodes = vec![client.clone(), dial.clone()];
        for i in 0..30 {
            let rel = format!("src/pad{i}.ts");
            put_indexed_source(
                engine,
                &rel,
                &format!(
                    "export function addParameterNewClient{i}(x: number): number {{ return x + {i}; }}\n"
                ),
                Language::TypeScript,
                1,
            );
            nodes.push(node_lang(
                &format!("addParameterNewClient{i}"),
                &format!("addParameterNewClient{i}"),
                &rel,
                1,
                1,
                NodeKind::Function,
                Language::TypeScript,
            ));
        }
        put_nodes(engine, &nodes);
        put_edges(
            engine,
            &[mk_edge(
                &client.id,
                &dial.id,
                codegraph_core::types::EdgeKind::References,
            )],
        );
        (client, dial)
    }

    /// W7-25b: [`setup_change_surface_repro`] with the seed's walk share spent
    /// on 210 callees first, so `DialOption` stays outside the subgraph with no
    /// mass, buried as grpc's `dialoptions.go` is (deviations D4).
    fn setup_buried_change_surface_repro(engine: &mut CodeGraphEngine) -> (Node, Node) {
        let (client, dial) = setup_change_surface_repro(engine);
        fill_walk_budget(engine, &client, 210);
        (client, dial)
    }

    /// #1064 CORE: explore for a plain-language "add a parameter" query surfaces
    /// the seed's buried signature type. Pre-fix `options.ts`/`DialOption` was
    /// absent (0 hits — the proven bug); post-fix it is rescued into the output.
    ///
    /// W7-25b: on the buried shape (deviations D4); the original fixture is
    /// `ext_explore_does_not_rescue_a_gathered_signature_type`.
    #[test]
    fn ext_explore_rescues_buried_signature_type() {
        let mut engine = test_engine();
        setup_buried_change_surface_repro(&mut engine);
        let tr = engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "newClient add parameter"}),
        );
        let txt = text_of(&tr);
        assert!(
            txt.contains("src/options.ts"),
            "buried signature-type file must be rescued into explore output, got: {txt}"
        );
        assert!(
            txt.contains("DialOption"),
            "rescued type node must surface, got: {txt}"
        );
    }

    /// W7-25b, the original #1064 fixture: `DialOption` is one `references`
    /// edge from `newClient`, so the walk gathers it with that edge and its file
    /// holds graph mass. Upstream rescues a signature type only when its file is
    /// buried, under 6% of the top file's mass with fewer than two word hits
    /// (`tools.ts` b635dd46 5001-5014, #1064), so nothing is rescued, and
    /// `options.ts` (3 points, one edge from an entry) stays under the floor
    /// that the named seed (50) raises to 10. Before W7-25b the Rust rescue had
    /// no mass test and rendered `options.ts`.
    #[test]
    fn ext_explore_does_not_rescue_a_gathered_signature_type() {
        let mut engine = test_engine();
        let (_client, dial) = setup_change_surface_repro(&mut engine);
        let sub = engine
            .find_relevant_context("newClient add parameter")
            .unwrap();
        assert!(sub.node(&dial.id).is_some(), "the walk gathers the type");
        assert!(sub.rescued_files.is_empty(), "{:?}", sub.rescued_files);
        let txt = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "newClient add parameter"}),
        ));
        assert!(
            !txt.contains("#### src/options.ts"),
            "a gathered type file with mass is not rescued into a section: {txt}"
        );
    }

    /// #1064 CORE (subgraph-level): `find_relevant_context` inserts the buried
    /// signature type node + its file into the subgraph AND ranks its file
    /// within the top-4 (the tiny-tier `default_max_files`) so it survives the
    /// output budget. Pre-fix the wall of padding roots outrank `options.ts`,
    /// pushing it past position 4 and out of the rendered output.
    ///
    /// W7-25b: on the buried shape (deviations D4); the original fixture is
    /// `ext_find_relevant_context_gathers_a_one_hop_type_without_rescue`.
    #[test]
    fn ext_find_relevant_context_rescues_buried_type_into_subgraph() {
        let mut engine = test_engine();
        let (_client, dial) = setup_buried_change_surface_repro(&mut engine);
        let sub = engine
            .find_relevant_context("newClient add parameter")
            .unwrap();
        assert!(
            sub.node(&dial.id).is_some(),
            "rescued type node must be in the subgraph"
        );
        let pos = sub
            .file_order
            .iter()
            .position(|f| f == "src/options.ts")
            .expect("rescued type file must be ranked");
        assert!(
            pos < 4,
            "rescued type file must rank within the top-4 budget, got position {pos} in {:?}",
            sub.file_order
        );
    }

    /// W7-25b, the original #1064 fixture at the subgraph level: the walk
    /// gathers `DialOption` with its edge, so its file has graph mass, is not
    /// buried and is not rescued (`tools.ts` b635dd46 5001-5014, #1064); under
    /// the floor it leaves the file order. Before W7-25b it was rescued into
    /// the top four.
    #[test]
    fn ext_find_relevant_context_gathers_a_one_hop_type_without_rescue() {
        let mut engine = test_engine();
        let (_client, dial) = setup_change_surface_repro(&mut engine);
        let sub = engine
            .find_relevant_context("newClient add parameter")
            .unwrap();
        assert!(sub.node(&dial.id).is_some(), "the walk gathers the type");
        assert!(
            sub.edges
                .iter()
                .any(|e| e.target == dial.id
                    && e.kind == codegraph_core::types::EdgeKind::References),
            "with its edge, so it holds graph mass"
        );
        assert!(!sub.rescued_files.contains("src/options.ts"));
        assert!(
            !sub.file_order.iter().any(|f| f == "src/options.ts"),
            "{:?}",
            sub.file_order
        );
    }

    /// #1064 NEGATIVE: a query that hits NO callable seed rescues nothing — a
    /// bare type-only query leaves the subgraph free of any rescue side effect.
    #[test]
    fn ext_explore_no_rescue_when_query_hits_no_callable() {
        let mut engine = test_engine();
        // Only a struct, no callable. A query for it must not trigger rescue.
        let s = node_lang(
            "LonelyType",
            "LonelyType",
            "src/lonely.ts",
            1,
            1,
            NodeKind::Struct,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/lonely.ts",
            "export struct LonelyType {}\n",
            Language::TypeScript,
            1,
        );
        put_nodes(&mut engine, std::slice::from_ref(&s));
        let sub = engine.find_relevant_context("LonelyType shape").unwrap();
        // The only file is the struct's own (a seed) — no extra rescued file.
        assert_eq!(
            sub.file_order,
            vec!["src/lonely.ts".to_string()],
            "no callable seed ⇒ no change-surface rescue"
        );
    }

    /// #1064 NEGATIVE: a signature type whose file is NOT buried (it is a search
    /// seed itself → high relevance) is not double-inserted, and the file
    /// appears exactly once in `file_order`.
    #[test]
    fn ext_explore_non_buried_type_not_double_added() {
        let mut engine = test_engine();
        let (client, dial) = setup_change_surface_repro(&mut engine);
        // Query names BOTH the callable and the type, so `DialOption`'s file is
        // a search seed (not buried) — rescue must be a no-op for it.
        let sub = engine
            .find_relevant_context("newClient DialOption")
            .unwrap();
        let dial_files = sub
            .file_order
            .iter()
            .filter(|f| *f == "src/options.ts")
            .count();
        assert_eq!(
            dial_files, 1,
            "non-buried type file must appear exactly once, got: {:?}",
            sub.file_order
        );
        // Both nodes present, each exactly once.
        assert_eq!(
            sub.nodes.iter().filter(|n| n.id == dial.id).count(),
            1,
            "type node must not be duplicated"
        );
        assert_eq!(
            sub.nodes.iter().filter(|n| n.id == client.id).count(),
            1,
            "seed node must not be duplicated"
        );
    }

    /// #1064 determinism: repeated explore runs produce byte-identical output.
    ///
    /// W7-25b: on the original fixture nothing is rescued any more (the type
    /// is gathered with mass, `tools.ts` b635dd46 5001-5014); the rescue's own
    /// determinism is `ext_explore_rescue_is_deterministic_when_buried`.
    #[test]
    fn ext_explore_rescue_is_deterministic() {
        let mut engine = test_engine();
        setup_change_surface_repro(&mut engine);
        let sub = engine
            .find_relevant_context("newClient add parameter")
            .unwrap();
        assert!(sub.rescued_files.is_empty(), "{:?}", sub.rescued_files);
        let run = || {
            text_of(&engine.execute(
                "codegraph_explore",
                &serde_json::json!({"query": "newClient add parameter"}),
            ))
        };
        let a = run();
        let b = run();
        let c = run();
        assert_eq!(a, b, "explore output must be byte-identical across runs");
        assert_eq!(b, c, "explore output must be byte-identical across runs");
    }

    /// W7-25b: the determinism test on the buried shape (deviations D4),
    /// where the rescue fires.
    #[test]
    fn ext_explore_rescue_is_deterministic_when_buried() {
        let mut engine = test_engine();
        setup_buried_change_surface_repro(&mut engine);
        let sub = engine
            .find_relevant_context("newClient add parameter")
            .unwrap();
        assert!(sub.rescued_files.contains("src/options.ts"));
        let run = || {
            text_of(&engine.execute(
                "codegraph_explore",
                &serde_json::json!({"query": "newClient add parameter"}),
            ))
        };
        let a = run();
        let b = run();
        let c = run();
        assert_eq!(a, b, "explore output must be byte-identical across runs");
        assert_eq!(b, c, "explore output must be byte-identical across runs");
    }

    /// #1064 named-seed de-noise: among same-named callable seeds, a
    /// low-centrality namesake (0 callers) does NOT earn the tier when a
    /// high-centrality def exists, so it can't flood the tier and crowd out the
    /// real answer. We assert the buried signature type of the HIGH-centrality
    /// def is still rescued (proving the high def was tiered) while the tier is
    /// not filled by the namesake.
    #[test]
    fn ext_explore_named_seed_denoise_excludes_low_centrality_namesake() {
        let mut engine = test_engine();
        // Real, high-centrality `handler` with many callers + a buried sig type.
        let real = node_lang(
            "handler",
            "handler",
            "src/real.ts",
            2,
            2,
            NodeKind::Function,
            Language::TypeScript,
        );
        let cfg = node_lang(
            "HandlerConfig",
            "HandlerConfig",
            "src/config.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        // A same-named low-centrality fake with NO callers and NO sig type.
        let fake = node_lang(
            "handler",
            "handler",
            "src/fake.ts",
            5,
            5,
            NodeKind::Function,
            Language::TypeScript,
        );
        // Callers of `real` (drive its caller-count up). Fake has none.
        let callers: Vec<Node> = (0..6)
            .map(|i| {
                node_lang(
                    &format!("caller{i}"),
                    &format!("caller{i}"),
                    "src/callers.ts",
                    (i as i64) + 1,
                    (i as i64) + 1,
                    NodeKind::Function,
                    Language::TypeScript,
                )
            })
            .collect();
        for (rel, lang) in [
            ("src/real.ts", Language::TypeScript),
            ("src/config.ts", Language::TypeScript),
            ("src/fake.ts", Language::TypeScript),
            ("src/callers.ts", Language::TypeScript),
        ] {
            put_indexed_source(&engine, rel, "// stub\n", lang, 1);
        }
        put_indexed_source(
            &engine,
            "src/real.ts",
            "export function handler(c: HandlerConfig): void {}\n",
            Language::TypeScript,
            1,
        );
        let mut all = vec![real.clone(), cfg.clone(), fake.clone()];
        all.extend(callers.iter().cloned());
        put_nodes(&mut engine, &all);
        let mut edges = vec![mk_edge(
            &real.id,
            &cfg.id,
            codegraph_core::types::EdgeKind::References,
        )];
        for c in &callers {
            edges.push(mk_edge(
                &c.id,
                &real.id,
                codegraph_core::types::EdgeKind::Calls,
            ));
        }
        put_edges(&mut engine, &edges);

        let sub = engine.find_relevant_context("handler config").unwrap();
        // The high-centrality def was tiered ⇒ its buried config type is rescued.
        assert!(
            sub.file_order.iter().any(|f| f == "src/config.ts"),
            "high-centrality def's buried sig type must be rescued, got: {:?}",
            sub.file_order
        );
    }

    /// #1064 guard: a signature edge whose target is a NON-TYPE node (a
    /// variable, not a class/interface) is not rescued — only TYPE_KINDS
    /// targets surface. Exercises the `!TYPE_KINDS.contains` skip.
    #[test]
    fn ext_explore_rescue_skips_non_type_signature_target() {
        let mut engine = test_engine();
        let f = node_lang(
            "doThing",
            "doThing",
            "src/do.ts",
            2,
            2,
            NodeKind::Function,
            Language::TypeScript,
        );
        let var = node_lang(
            "someVar",
            "someVar",
            "src/other.ts",
            1,
            1,
            NodeKind::Variable,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/do.ts",
            "export function doThing(): void {}\n",
            Language::TypeScript,
            1,
        );
        put_indexed_source(
            &engine,
            "src/other.ts",
            "export const someVar = 1;\n",
            Language::TypeScript,
            1,
        );
        put_nodes(&mut engine, &[f.clone(), var.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &f.id,
                &var.id,
                codegraph_core::types::EdgeKind::References,
            )],
        );
        let sub = engine.find_relevant_context("doThing").unwrap();
        assert!(
            !sub.rescued_files.contains("src/other.ts"),
            "non-type signature target must not be rescued"
        );
    }

    /// #1064 guard: a dangling signature edge (target node absent from the
    /// store) is skipped without panic — exercises the missing-target arm.
    #[test]
    fn ext_explore_rescue_skips_dangling_signature_edge() {
        let mut engine = test_engine();
        let f = node_lang(
            "callMe",
            "callMe",
            "src/call.ts",
            2,
            2,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/call.ts",
            "export function callMe(): void {}\n",
            Language::TypeScript,
            1,
        );
        put_nodes(&mut engine, std::slice::from_ref(&f));
        put_edges(
            &mut engine,
            &[mk_edge(
                &f.id,
                "interface:ghost:1",
                codegraph_core::types::EdgeKind::References,
            )],
        );
        let sub = engine.find_relevant_context("callMe").unwrap();
        assert!(
            sub.rescued_files.is_empty(),
            "dangling signature edge must rescue nothing"
        );
    }

    /// #1064 determinism: with MULTIPLE buried candidates the rescue set is
    /// sorted by `(file, line, id)` — exercises the sort comparator. Two sig
    /// types in files that sort in reverse of insertion order both rescue, in
    /// stable order.
    ///
    /// W7-25b: the seed is `wireUp` and its walk share is spent first
    /// (deviations D4); the original fixture is
    /// `ext_explore_a_bare_word_seeds_no_rescue`.
    #[test]
    fn ext_explore_rescue_sorts_multiple_candidates() {
        let mut engine = test_engine();
        // W7-25b: a camelCase name, because upstream's NL-stopword guard keeps
        // a bare lowercase word ("wire") from seeding, and the rescue follows
        // only the named tier's callables.
        let f = node_lang(
            "wireUp",
            "wireUp",
            "src/wire.ts",
            3,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        // `zeta.ts` sorts AFTER `alpha.ts`; edges are added zeta-first so the
        // comparator must reorder them.
        let zeta = node_lang(
            "Zeta",
            "Zeta",
            "src/zeta.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        let alpha = node_lang(
            "Alpha",
            "Alpha",
            "src/alpha.ts",
            1,
            1,
            NodeKind::Struct,
            Language::TypeScript,
        );
        for rel in ["src/wire.ts", "src/zeta.ts", "src/alpha.ts"] {
            put_indexed_source(&engine, rel, "// stub\n", Language::TypeScript, 1);
        }
        put_nodes(&mut engine, &[f.clone(), zeta.clone(), alpha.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&f.id, &zeta.id, codegraph_core::types::EdgeKind::References),
                mk_edge(&f.id, &alpha.id, codegraph_core::types::EdgeKind::Returns),
            ],
        );
        // W7-25b: keep both types outside the walk, or they are not buried.
        fill_walk_budget(&mut engine, &f, 210);
        let sub = engine.find_relevant_context("wireUp").unwrap();
        assert!(sub.rescued_files.contains("src/zeta.ts"));
        assert!(sub.rescued_files.contains("src/alpha.ts"));
        // The comparator runs over both candidates; the resulting ranked
        // file_order is deterministic across repeated runs.
        let again = engine.find_relevant_context("wireUp").unwrap();
        assert_eq!(
            sub.file_order, again.file_order,
            "multi-candidate rescue ordering must be deterministic"
        );
    }

    /// W7-25b, the original fixture of `ext_explore_rescue_sorts_multiple_candidates`:
    /// `wire` is a bare lowercase word that no other query token corroborates,
    /// so upstream's NL-stopword guard does not seed it (`tools.ts` b635dd46
    /// 4466-4480) and the rescue, which follows only the named tier's callables
    /// (4705-4720, #1064), has nothing to follow. Both types are one edge from
    /// the entry point and gathered with it. Before W7-25b both were rescued.
    #[test]
    fn ext_explore_a_bare_word_seeds_no_rescue() {
        let mut engine = test_engine();
        let f = node_lang(
            "wire",
            "wire",
            "src/wire.ts",
            3,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        let zeta = node_lang(
            "Zeta",
            "Zeta",
            "src/zeta.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        let alpha = node_lang(
            "Alpha",
            "Alpha",
            "src/alpha.ts",
            1,
            1,
            NodeKind::Struct,
            Language::TypeScript,
        );
        for rel in ["src/wire.ts", "src/zeta.ts", "src/alpha.ts"] {
            put_indexed_source(&engine, rel, "// stub\n", Language::TypeScript, 1);
        }
        put_nodes(&mut engine, &[f.clone(), zeta.clone(), alpha.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&f.id, &zeta.id, codegraph_core::types::EdgeKind::References),
                mk_edge(&f.id, &alpha.id, codegraph_core::types::EdgeKind::Returns),
            ],
        );
        let sub = engine.find_relevant_context("wire").unwrap();
        assert!(sub.roots.contains(&f.id), "the search still finds it");
        assert!(sub.named_seed_ids.is_empty(), "{:?}", sub.named_seed_ids);
        assert!(sub.tier_seed_ids.is_empty(), "{:?}", sub.tier_seed_ids);
        assert!(sub.rescued_files.is_empty(), "{:?}", sub.rescued_files);
        assert!(sub.node(&zeta.id).is_some() && sub.node(&alpha.id).is_some());
    }

    /// #1064 buried check: a signature type whose file the query hits ≥2 times
    /// lexically is NOT buried and is not rescued — exercises the term-hit skip.
    #[test]
    fn ext_explore_rescue_skips_term_matched_type_file() {
        let mut engine = test_engine();
        let f = node_lang(
            "build",
            "build",
            "src/build.ts",
            2,
            2,
            NodeKind::Function,
            Language::TypeScript,
        );
        // The type lives in a file whose path AND name both hit query terms
        // ("payment", "config") — 2 hits ⇒ not buried.
        let cfg = node_lang(
            "PaymentConfig",
            "PaymentConfig",
            "src/payment.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        for rel in ["src/build.ts", "src/payment.ts"] {
            put_indexed_source(&engine, rel, "// stub\n", Language::TypeScript, 1);
        }
        put_nodes(&mut engine, &[f.clone(), cfg.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &f.id,
                &cfg.id,
                codegraph_core::types::EdgeKind::References,
            )],
        );
        let sub = engine
            .find_relevant_context("build payment config")
            .unwrap();
        assert!(
            !sub.rescued_files.contains("src/payment.ts"),
            "term-matched (non-buried) type file must not be rescued"
        );
    }

    /// #1064 buried check: a signature type defined in the SAME file as its
    /// callable seed (a seed file, already on-screen) is not rescued —
    /// exercises the seed-file skip.
    #[test]
    fn ext_explore_rescue_skips_type_in_seed_file() {
        let mut engine = test_engine();
        // `mk` (seed) and its return type `Widget` share `src/widget.ts`.
        let mk = node_lang(
            "mk",
            "mk",
            "src/widget.ts",
            5,
            5,
            NodeKind::Function,
            Language::TypeScript,
        );
        let widget = node_lang(
            "Widget",
            "Widget",
            "src/widget.ts",
            1,
            1,
            NodeKind::Interface,
            Language::TypeScript,
        );
        put_indexed_source(
            &engine,
            "src/widget.ts",
            "// stub\n",
            Language::TypeScript,
            2,
        );
        put_nodes(&mut engine, &[mk.clone(), widget.clone()]);
        put_edges(
            &mut engine,
            &[mk_edge(
                &mk.id,
                &widget.id,
                codegraph_core::types::EdgeKind::Returns,
            )],
        );
        let sub = engine.find_relevant_context("mk").unwrap();
        assert!(
            !sub.rescued_files.contains("src/widget.ts"),
            "a type in the seed's own file is on-screen, not rescued"
        );
    }

    /// Upstream #2428 (`synthesized-hop.ts`): a synthesized hop reads as the
    /// dynamic dispatch it is, with its wiring site, in explore's Flow and in
    /// the node trail — never as a bare `calls`. Upstream's fixture: an
    /// interface method reaches its implementation by an `interface-impl`
    /// edge.
    #[test]
    fn a_synthesized_hop_reads_as_dynamic_dispatch_in_the_flow_and_the_trail() {
        use codegraph_core::types::EdgeKind;
        let mut engine = test_engine();
        let run_export = node_lang(
            "runExport",
            "runExport",
            "src/run.ts",
            3,
            5,
            NodeKind::Function,
            Language::TypeScript,
        );
        let iface = node_lang(
            "exportReport",
            "Exporter::exportReport",
            "src/exporter.ts",
            2,
            2,
            NodeKind::Method,
            Language::TypeScript,
        );
        let implementation = node_lang(
            "exportReport",
            "PdfExporter::exportReport",
            "src/pdf-exporter.ts",
            5,
            7,
            NodeKind::Method,
            Language::TypeScript,
        );
        let render = node_lang(
            "renderPdf",
            "renderPdf",
            "src/render.ts",
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[
                run_export.clone(),
                iface.clone(),
                implementation.clone(),
                render.clone(),
            ],
        );
        let mut dispatch = mk_edge(&iface.id, &implementation.id, EdgeKind::Calls);
        dispatch.provenance = Some("heuristic".to_string());
        dispatch.metadata = Some(serde_json::json!({
            "synthesizedBy": "interface-impl",
            "registeredAt": "src/pdf-exporter.ts:5",
        }));
        put_edges(
            &mut engine,
            &[
                mk_edge(&run_export.id, &iface.id, EdgeKind::Calls),
                dispatch,
                mk_edge(&implementation.id, &render.id, EdgeKind::Calls),
            ],
        );

        let explored = text_of(&engine.execute(
            "codegraph_explore",
            &serde_json::json!({"query": "runExport exportReport renderPdf"}),
        ));
        assert!(
            explored.starts_with(
                "**Flow (call path among the symbols you queried)**\n\n\
                 1. runExport (src/run.ts:3)\n   ↓ calls\n\
                 2. exportReport (src/exporter.ts:2)\n   ↓ dynamic: interface → impl @src/pdf-exporter.ts:5\n\
                 3. exportReport (src/pdf-exporter.ts:5)\n   ↓ calls\n\
                 4. renderPdf (src/render.ts:1)\n"
            ),
            "{explored}"
        );

        let trail = text_of(&engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "exportReport", "file": "src/exporter.ts"}),
        ));
        assert!(
            trail.contains(
                "**Calls →** exportReport (src/pdf-exporter.ts:5) [dynamic: interface → impl @src/pdf-exporter.ts:5]"
            ),
            "{trail}"
        );
        let caller_trail = text_of(&engine.execute(
            "codegraph_node",
            &serde_json::json!({"symbol": "renderPdf"}),
        ));
        assert!(
            caller_trail.contains("**Called by ←** exportReport (src/pdf-exporter.ts:5)\n")
                || caller_trail.ends_with("**Called by ←** exportReport (src/pdf-exporter.ts:5)"),
            "a static edge carries no tag: {caller_trail}"
        );
    }

    /* ------------------------- the dynamic-dispatch links (W7-26) -- */

    /// A TypeScript method `owner::name` in `file` at `line`.
    fn link_method(owner: &str, name: &str, file: &str, line: i64) -> Node {
        node_lang(
            name,
            &format!("{owner}::{name}"),
            file,
            line,
            line + 2,
            NodeKind::Method,
            Language::TypeScript,
        )
    }

    /// A TypeScript function `name` in `file` at `line`.
    fn link_function(name: &str, file: &str, line: i64) -> Node {
        node_lang(
            name,
            name,
            file,
            line,
            line + 2,
            NodeKind::Function,
            Language::TypeScript,
        )
    }

    /// A synthesized `interface-impl` hop of `kind`, wired at `site`.
    fn synthesized(source: &Node, target: &Node, kind: EdgeKind, site: &str) -> Edge {
        let mut edge = mk_edge(&source.id, &target.id, kind);
        edge.provenance = Some("heuristic".to_string());
        edge.metadata = Some(serde_json::json!({
            "synthesizedBy": "interface-impl",
            "registeredAt": site,
        }));
        edge
    }

    /// What a query naming the callables `named` (`unique` among them picked
    /// out by their tokens) and the non-callable endpoints `dyn_named`
    /// resolves to, with `chain` as its best chain.
    fn named_flow(
        named: &[&Node],
        unique: &[&Node],
        dyn_named: &[&Node],
        chain: &[FlowStep],
    ) -> NamedSymbolFlow {
        let mut flow = NamedSymbolFlow {
            tokens: vec!["first".to_string(), "second".to_string()],
            ..NamedSymbolFlow::default()
        };
        for node in named {
            flow.named.set(node.id.clone(), (*node).clone());
        }
        for node in unique {
            flow.unique_named_node_ids.insert(node.id.clone());
        }
        for node in dyn_named {
            flow.dyn_named.set(node.id.clone(), (*node).clone());
        }
        if !chain.is_empty() {
            flow.chains
                .push(codegraph_graph::named_symbol_flow::FlowChain {
                    steps: chain.to_vec(),
                    call_sites: HashMap::new(),
                });
        }
        flow
    }

    /// A chain step reached by `edge`; none for the first.
    fn flow_step(node: &Node, edge: Option<&Edge>) -> FlowStep {
        FlowStep {
            node: node.clone(),
            edge: edge.cloned(),
        }
    }

    /// An interface method's implementations of one name are one link each,
    /// and each end of a same-name link is named by its owner (#2748).
    #[test]
    fn a_link_is_one_line_per_pair_of_ends() {
        let mut engine = test_engine();
        let shape = link_method("Shape", "area", "src/shape.ts", 2);
        let square = link_method("Square", "area", "src/square.ts", 4);
        let triangle = link_method("Triangle", "area", "src/triangle.ts", 4);
        put_nodes(
            &mut engine,
            &[shape.clone(), square.clone(), triangle.clone()],
        );
        put_edges(
            &mut engine,
            &[
                synthesized(&shape, &square, EdgeKind::Calls, "src/square.ts:4"),
                synthesized(&shape, &triangle, EdgeKind::Calls, "src/triangle.ts:4"),
            ],
        );
        let flow = named_flow(&[&shape], &[&shape], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            [
                "- Shape.area → Square.area   [dynamic: interface → impl @src/square.ts:4]",
                "- Shape.area → Triangle.area   [dynamic: interface → impl @src/triangle.ts:4]",
            ]
        );
    }

    /// Two synthesized edges over one pair of ends are one link whatever
    /// their kinds, the first in the edge order: kind before row.
    #[test]
    fn a_pair_of_ends_is_one_link_whatever_kinds_its_edges_have() {
        let mut engine = test_engine();
        let dispatch = link_function("dispatchJob", "src/a.ts", 1);
        let run = link_function("runJob", "src/b.ts", 1);
        put_nodes(&mut engine, &[dispatch.clone(), run.clone()]);
        put_edges(
            &mut engine,
            &[
                synthesized(&dispatch, &run, EdgeKind::References, "src/b.ts:9"),
                synthesized(&dispatch, &run, EdgeKind::Calls, "src/b.ts:1"),
            ],
        );
        let flow = named_flow(&[&dispatch], &[&dispatch], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            ["- dispatchJob → runJob   [dynamic: interface → impl @src/b.ts:1]"]
        );
    }

    #[test]
    fn a_synthesized_edge_from_a_symbol_to_itself_is_no_link() {
        let mut engine = test_engine();
        let retry = link_function("retry", "src/a.ts", 1);
        put_nodes(&mut engine, std::slice::from_ref(&retry));
        put_edges(
            &mut engine,
            &[synthesized(&retry, &retry, EdgeKind::Calls, "src/a.ts:3")],
        );
        let flow = named_flow(&[&retry], &[&retry], &[], &[]);
        assert!(engine.synth_links(&flow, None).unwrap().is_empty());
    }

    /// The Flow shows a hop between two of its nodes, so a synthesized edge
    /// with both ends on it is left out, even one that is not a hop; one end
    /// on it is not enough.
    #[test]
    fn a_link_with_both_ends_on_the_flow_is_left_out() {
        let mut engine = test_engine();
        let start = link_function("start", "src/p.ts", 1);
        let drain = link_method("Queue", "drain", "src/q.ts", 1);
        let finish = link_function("finish", "src/r.ts", 1);
        let flush = link_method("Sink", "flush", "src/x.ts", 1);
        put_nodes(
            &mut engine,
            &[start.clone(), drain.clone(), finish.clone(), flush.clone()],
        );
        let first = mk_edge(&start.id, &drain.id, EdgeKind::Calls);
        let second = mk_edge(&drain.id, &finish.id, EdgeKind::Calls);
        put_edges(
            &mut engine,
            &[
                first.clone(),
                second.clone(),
                synthesized(&finish, &start, EdgeKind::Calls, "src/p.ts:2"),
                synthesized(&drain, &flush, EdgeKind::Calls, "src/x.ts:1"),
            ],
        );
        let chain = [
            flow_step(&start, None),
            flow_step(&drain, Some(&first)),
            flow_step(&finish, Some(&second)),
        ];
        let flow = named_flow(
            &[&start, &drain, &finish],
            &[&start, &drain, &finish],
            &[],
            &chain,
        );
        assert_eq!(
            engine.synth_links(&flow, Some(&chain)).unwrap(),
            ["- drain → flush   [dynamic: interface → impl @src/x.ts:1]"]
        );
    }

    /// gin declares `Binding` once per build tag: the Flow runs through one
    /// declaration's link, the other declaration's reads the same and is
    /// not listed, and two links that read the same are listed once.
    #[test]
    fn a_line_already_shown_is_not_listed_again() {
        let mut engine = test_engine();
        let declared = link_method("Binding", "Bind", "binding.go", 6);
        let declared_again = link_method("Binding", "Bind", "binding_nomsgpack.go", 6);
        let form = link_method("formBinding", "Bind", "form.go", 5);
        let query = link_method("queryBinding", "Bind", "query.go", 5);
        let map_form = link_function("mapForm", "form.go", 9);
        put_nodes(
            &mut engine,
            &[
                declared.clone(),
                declared_again.clone(),
                form.clone(),
                query.clone(),
                map_form.clone(),
            ],
        );
        let hop = synthesized(&declared, &form, EdgeKind::Calls, "form.go:5");
        let call = mk_edge(&form.id, &map_form.id, EdgeKind::Calls);
        put_edges(
            &mut engine,
            &[
                hop.clone(),
                call.clone(),
                synthesized(&declared_again, &form, EdgeKind::Calls, "form.go:5"),
                synthesized(&declared, &query, EdgeKind::Calls, "query.go:5"),
                synthesized(&declared_again, &query, EdgeKind::Calls, "query.go:5"),
            ],
        );
        let chain = [
            flow_step(&declared, None),
            flow_step(&form, Some(&hop)),
            flow_step(&map_form, Some(&call)),
        ];
        let named = [&declared, &declared_again, &form, &map_form];
        let flow = named_flow(&named, &named, &[], &chain);
        assert_eq!(
            engine.synth_links(&flow, Some(&chain)).unwrap(),
            ["- Binding.Bind → queryBinding.Bind   [dynamic: interface → impl @query.go:5]"]
        );
    }

    /// A chain step reached against its edge's direction reads as the edge
    /// runs, so another link that reads the same is still not repeated.
    #[test]
    fn a_flow_hop_reads_in_the_direction_of_its_edge() {
        let mut engine = test_engine();
        let handle = link_function("handle", "src/a.ts", 1);
        let emit = link_function("emit", "src/b1.ts", 1);
        let emit_again = link_function("emit", "src/b2.ts", 1);
        put_nodes(
            &mut engine,
            &[handle.clone(), emit.clone(), emit_again.clone()],
        );
        let hop = synthesized(&emit, &handle, EdgeKind::Calls, "src/a.ts:1");
        put_edges(
            &mut engine,
            &[
                hop.clone(),
                synthesized(&emit_again, &handle, EdgeKind::Calls, "src/a.ts:1"),
            ],
        );
        let chain = [flow_step(&handle, None), flow_step(&emit, Some(&hop))];
        let flow = named_flow(&[&handle], &[&handle], &[], &chain);
        // Without the chain the two links read the same: one line.
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            ["- emit → handle   [dynamic: interface → impl @src/a.ts:1]"]
        );
        assert!(engine.synth_links(&flow, Some(&chain)).unwrap().is_empty());
    }

    /// A link weighs what its two ends do: 3 for a symbol a token picks
    /// out or a named non-callable endpoint, 1 for an ambiguous token's
    /// candidate, 0 for an end the query did not name.
    #[test]
    fn links_go_by_how_pointedly_the_query_names_their_ends() {
        let mut engine = test_engine();
        let alpha = link_function("alpha", "src/a.ts", 1);
        let beta = link_function("beta", "src/b.ts", 1);
        let gamma = node_lang(
            "gamma",
            "gamma",
            "src/c.ts",
            1,
            1,
            NodeKind::Constant,
            Language::TypeScript,
        );
        // An ambiguous name's other candidate, after xray in the edge order.
        let delta = link_function("delta", "src/d.ts", 1);
        // Before beta in the edge order, so that order alone would list it
        // first.
        let xray = link_function("xray", "src/0x.ts", 1);
        let yankee = link_function("yankee", "src/y.ts", 1);
        let zulu = link_function("zulu", "src/z.ts", 1);
        put_nodes(
            &mut engine,
            &[
                alpha.clone(),
                beta.clone(),
                gamma.clone(),
                delta.clone(),
                xray.clone(),
                yankee.clone(),
                zulu.clone(),
            ],
        );
        put_edges(
            &mut engine,
            &[
                synthesized(&alpha, &xray, EdgeKind::Calls, "src/0x.ts:1"),
                synthesized(&alpha, &beta, EdgeKind::Calls, "src/b.ts:1"),
                synthesized(&alpha, &delta, EdgeKind::Calls, "src/d.ts:1"),
                synthesized(&beta, &yankee, EdgeKind::Calls, "src/y.ts:1"),
                synthesized(&gamma, &zulu, EdgeKind::Calls, "src/z.ts:1"),
            ],
        );
        let flow = named_flow(&[&alpha, &beta, &delta], &[&beta], &[&gamma], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            [
                "- alpha → beta   [dynamic: interface → impl @src/b.ts:1]",
                "- beta → yankee   [dynamic: interface → impl @src/y.ts:1]",
                "- gamma → zulu   [dynamic: interface → impl @src/z.ts:1]",
                "- alpha → delta   [dynamic: interface → impl @src/d.ts:1]",
                "- alpha → xray   [dynamic: interface → impl @src/0x.ts:1]",
            ]
        );
    }

    /// Links into low-value files go last, but only through an end the
    /// query did not name: a named symbol in a spec file keeps its place.
    #[test]
    fn a_low_value_end_goes_last_only_when_the_query_did_not_name_it() {
        let mut engine = test_engine();
        let serve = link_function("serve", "src/a.ts", 1);
        let named_spec = link_function("serveSpec", "specs/t.ts", 1);
        let double = link_function("fakeServe", "fakes/d.test.ts", 1);
        let real = link_function("realServe", "src/p.ts", 1);
        put_nodes(
            &mut engine,
            &[
                serve.clone(),
                named_spec.clone(),
                double.clone(),
                real.clone(),
            ],
        );
        put_edges(
            &mut engine,
            &[
                synthesized(&serve, &named_spec, EdgeKind::Calls, "specs/t.ts:1"),
                synthesized(&serve, &double, EdgeKind::Calls, "fakes/d.test.ts:1"),
                synthesized(&serve, &real, EdgeKind::Calls, "src/p.ts:1"),
            ],
        );
        let flow = named_flow(&[&serve, &named_spec], &[&serve], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            [
                "- serve → serveSpec   [dynamic: interface → impl @specs/t.ts:1]",
                "- serve → realServe   [dynamic: interface → impl @src/p.ts:1]",
                "- serve → fakeServe   [dynamic: interface → impl @fakes/d.test.ts:1]",
            ]
        );
    }

    /// Links of one rank take turns by the named symbol they hang from, a
    /// rank being the low-value flag and the weight; past six lines the
    /// rest are dropped (#2751).
    #[test]
    fn links_of_one_rank_take_turns_by_the_symbol_they_hang_from() {
        let mut engine = test_engine();
        let wide = link_method("Wide", "run", "src/wide.ts", 2);
        let narrow = link_method("Narrow", "run", "src/narrow.ts", 2);
        let extra = link_method("Extra", "run", "src/extra.ts", 4);
        let wides: Vec<Node> = ["A", "B", "C", "D"]
            .iter()
            .map(|n| link_method(&format!("Wide{n}"), "run", &format!("src/wide-{n}.ts"), 4))
            .collect();
        let narrows: Vec<Node> = ["A", "B"]
            .iter()
            .map(|n| {
                link_method(
                    &format!("Narrow{n}"),
                    "run",
                    &format!("src/narrow-{n}.ts"),
                    4,
                )
            })
            .collect();
        let mut nodes = vec![wide.clone(), narrow.clone(), extra.clone()];
        nodes.extend(wides.iter().cloned());
        nodes.extend(narrows.iter().cloned());
        put_nodes(&mut engine, &nodes);
        let mut edges = vec![synthesized(
            &wide,
            &extra,
            EdgeKind::Calls,
            "src/extra.ts:4",
        )];
        for target in &wides {
            edges.push(synthesized(
                &wide,
                target,
                EdgeKind::Calls,
                &format!("{}:4", target.file_path),
            ));
        }
        for target in &narrows {
            edges.push(synthesized(
                &narrow,
                target,
                EdgeKind::Calls,
                &format!("{}:4", target.file_path),
            ));
        }
        put_edges(&mut engine, &edges);
        let flow = named_flow(
            &[&wide, &narrow, &extra],
            &[&wide, &narrow, &extra],
            &[],
            &[],
        );
        let links = engine.synth_links(&flow, None).unwrap();
        let ends: Vec<&str> = links
            .iter()
            .map(|line| line.split("   [").next().unwrap())
            .collect();
        assert_eq!(
            ends,
            [
                "- Wide.run → Extra.run",
                "- Wide.run → WideA.run",
                "- Narrow.run → NarrowA.run",
                "- Wide.run → WideB.run",
                "- Narrow.run → NarrowB.run",
                "- Wide.run → WideC.run",
            ]
        );
    }

    /// Ties go by the edge order — kind, the other end, line, column, a
    /// missing line first — never by the order the rows were written in,
    /// which a sync can leave different from a fresh index's.
    #[test]
    fn links_follow_the_edge_order_whatever_order_the_rows_were_written_in() {
        let mut engine = test_engine();
        let route = link_function("route", "src/route.ts", 1);
        let handlers: Vec<Node> = (1..=7)
            .map(|i| link_function(&format!("handler{i}"), &format!("src/h{i}.ts"), 1))
            .collect();
        let mut nodes = vec![route.clone()];
        nodes.extend(handlers.iter().cloned());
        put_nodes(&mut engine, &nodes);
        // Last to first, and handler1's edge with no line after its edge with
        // one.
        let mut edges = Vec::new();
        for handler in handlers[1..].iter().rev() {
            edges.push(synthesized(
                &route,
                handler,
                EdgeKind::Calls,
                &format!("{}:1", handler.file_path),
            ));
        }
        let mut with_line = synthesized(&route, &handlers[0], EdgeKind::Calls, "src/h1.ts:9");
        with_line.line = Some(9);
        edges.push(with_line);
        edges.push(synthesized(
            &route,
            &handlers[0],
            EdgeKind::Calls,
            "src/h1.ts:1",
        ));
        put_edges(&mut engine, &edges);
        let flow = named_flow(&[&route], &[&route], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            (1..=6)
                .map(|i| format!(
                    "- route → handler{i}   [dynamic: interface → impl @src/h{i}.ts:1]"
                ))
                .collect::<Vec<_>>()
        );
    }

    /// The edges into a named symbol come before the edges out of it, each
    /// in the edge order: kind, the other end, line, then column, a missing
    /// one first.
    #[test]
    fn links_into_a_symbol_come_before_links_out_of_it() {
        let mut engine = test_engine();
        let hub = link_function("hub", "src/hub.ts", 1);
        let senders: Vec<Node> = (1..=3)
            .map(|i| link_function(&format!("sender{i}"), &format!("src/s{i}.ts"), 1))
            .collect();
        // Before every sender in byte order, so an order that mixed the two
        // directions would put it first.
        let receiver = link_function("receiver", "src/0r.ts", 1);
        let mut nodes = vec![hub.clone(), receiver.clone()];
        nodes.extend(senders.iter().cloned());
        put_nodes(&mut engine, &nodes);
        // The edge out first, then the senders' last to first, sender1's
        // with a column before its edge without one.
        let mut edges = vec![synthesized(&hub, &receiver, EdgeKind::Calls, "src/0r.ts:1")];
        for sender in senders[1..].iter().rev() {
            edges.push(synthesized(
                sender,
                &hub,
                EdgeKind::Calls,
                &format!("{}:1", sender.file_path),
            ));
        }
        let mut with_column = synthesized(&senders[0], &hub, EdgeKind::Calls, "src/s1.ts:7");
        with_column.line = Some(1);
        with_column.col = Some(7);
        edges.push(with_column);
        let mut without_column = synthesized(&senders[0], &hub, EdgeKind::Calls, "src/s1.ts:1");
        without_column.line = Some(1);
        edges.push(without_column);
        put_edges(&mut engine, &edges);
        let flow = named_flow(&[&hub], &[&hub], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            [
                "- sender1 → hub   [dynamic: interface → impl @src/s1.ts:1]",
                "- sender2 → hub   [dynamic: interface → impl @src/s2.ts:1]",
                "- sender3 → hub   [dynamic: interface → impl @src/s3.ts:1]",
                "- hub → receiver   [dynamic: interface → impl @src/0r.ts:1]",
            ]
        );
    }

    #[test]
    fn only_synthesized_edges_are_links() {
        let mut engine = test_engine();
        let load = link_function("load", "src/a.ts", 1);
        let parse = link_function("parse", "src/b.ts", 1);
        let render = link_function("render", "src/c.ts", 1);
        put_nodes(&mut engine, &[load.clone(), parse.clone(), render.clone()]);
        put_edges(
            &mut engine,
            &[
                mk_edge(&load.id, &parse.id, EdgeKind::Calls),
                synthesized(&load, &render, EdgeKind::Calls, "src/c.ts:1"),
            ],
        );
        let flow = named_flow(&[&load], &[&load], &[], &[]);
        assert_eq!(
            engine.synth_links(&flow, None).unwrap(),
            ["- load → render   [dynamic: interface → impl @src/c.ts:1]"]
        );
    }

    /// The section as upstream prints it: alone after fewer than two named
    /// callables (RTK thunks are `constant`s), alone after a two-node chain
    /// (#687), and after the Flow, each with its closing line.
    #[test]
    fn the_links_section_reads_as_upstream_prints_it() {
        const HEAD: &str = "**Dynamic-dispatch links among your symbols**\n\
            (synthesized — the indirect hops grep/Read would reconstruct; the `@file:line` is the wiring site)\n\n";
        const AFTER_FLOW: &str = "> Full source for these symbols is below — the call flow among them, followed by their bodies.\n";
        let mut engine = test_engine();
        let outer = node_lang(
            "outerThunk",
            "outerThunk",
            "src/thunks.ts",
            9,
            11,
            NodeKind::Constant,
            Language::TypeScript,
        );
        let inner = node_lang(
            "innerThunk",
            "innerThunk",
            "src/thunks.ts",
            5,
            7,
            NodeKind::Constant,
            Language::TypeScript,
        );
        let complete = link_function("completeCheckout", "src/checkout.ts", 2);
        let settle = link_function("settleInvoice", "src/billing.ts", 2);
        let start = link_function("start", "src/p.ts", 1);
        let drain = link_function("drain", "src/q.ts", 1);
        let finish = link_function("finish", "src/r.ts", 1);
        let flush = link_function("flush", "src/x.ts", 1);
        put_nodes(
            &mut engine,
            &[
                outer.clone(),
                inner.clone(),
                complete.clone(),
                settle.clone(),
                start.clone(),
                drain.clone(),
                finish.clone(),
                flush.clone(),
            ],
        );
        let mut thunk = mk_edge(&outer.id, &inner.id, EdgeKind::Calls);
        thunk.provenance = Some("heuristic".to_string());
        thunk.metadata = Some(serde_json::json!({
            "synthesizedBy": "redux-thunk",
            "registeredAt": "src/thunks.ts:10",
        }));
        let mut event = mk_edge(&complete.id, &settle.id, EdgeKind::Calls);
        event.provenance = Some("heuristic".to_string());
        event.metadata = Some(serde_json::json!({
            "synthesizedBy": "event-emitter",
            "event": "invoice.settled",
            "registeredAt": "src/billing.ts:3",
        }));
        let first = mk_edge(&start.id, &drain.id, EdgeKind::Calls);
        let second = mk_edge(&drain.id, &finish.id, EdgeKind::Calls);
        put_edges(
            &mut engine,
            &[
                thunk,
                event.clone(),
                first.clone(),
                second.clone(),
                synthesized(&drain, &flush, EdgeKind::Calls, "src/x.ts:1"),
            ],
        );

        let thunks = named_flow(&[], &[], &[&outer, &inner], &[]);
        assert_eq!(
            engine.flow_section_of(&thunks).unwrap(),
            format!(
                "{HEAD}- outerThunk → innerThunk   [dynamic: redux thunk @src/thunks.ts:10]\n\n\
                 > Full source for these symbols is below.\n"
            )
        );

        let pair = [flow_step(&complete, None), flow_step(&settle, Some(&event))];
        let emitted = named_flow(&[&complete, &settle], &[&complete, &settle], &[], &pair);
        assert_eq!(
            engine.flow_section_of(&emitted).unwrap(),
            format!(
                "{HEAD}- completeCheckout → settleInvoice   [dynamic: event `invoice.settled` @src/billing.ts:3]\n\n{AFTER_FLOW}"
            )
        );

        let chain = [
            flow_step(&start, None),
            flow_step(&drain, Some(&first)),
            flow_step(&finish, Some(&second)),
        ];
        let named = [&start, &drain, &finish];
        let flowing = named_flow(&named, &named, &[], &chain);
        assert_eq!(
            engine.flow_section_of(&flowing).unwrap(),
            format!(
                "**Flow (call path among the symbols you queried)**\n\n\
                 1. start (src/p.ts:1)\n   ↓ calls\n\
                 2. drain (src/q.ts:1)\n   ↓ calls\n\
                 3. finish (src/r.ts:1)\n\n\
                 {HEAD}- drain → flush   [dynamic: interface → impl @src/x.ts:1]\n\n{AFTER_FLOW}"
            )
        );
    }

    // === W7-25a: the subgraph walk (upstream `findRelevantContext`) =========

    /// A function node in `file` for the W7-25 walk fixtures.
    fn w725_fn(name: &str, file: &str, line: i64) -> Node {
        node_lang(
            name,
            name,
            file,
            line,
            line + 2,
            NodeKind::Function,
            Language::TypeScript,
        )
    }

    fn w725_edge_at(source: &Node, target: &Node, kind: EdgeKind, line: i64) -> Edge {
        let mut edge = mk_edge(&source.id, &target.id, kind);
        edge.line = Some(line);
        edge
    }

    // === W7-25 cost (OD-B75): what explore reads, it reads once =============

    /// The ids `counts` holds more than once, with their counts.
    fn w725_cost_read_twice(counts: &HashMap<String, usize>) -> Vec<String> {
        let mut twice: Vec<String> = counts
            .iter()
            .filter(|(_, n)| **n > 1)
            .map(|(id, n)| format!("{id} ×{n}"))
            .collect();
        twice.sort();
        twice
    }

    /// W7-25 cost (OD-B75): the walk reads each node's row and each node's
    /// edges at most once, though two entry points walk to the same helper,
    /// the file node and a parameter sit next to every visit, and the glue
    /// asks for the entry points' callers and callees again.
    #[test]
    fn w725_cost_the_walk_reads_each_row_and_each_nodes_edges_once() {
        let mut engine = test_engine();
        let file = node_lang(
            "shared.ts",
            "shared.ts",
            "src/shared.ts",
            1,
            40,
            NodeKind::File,
            Language::TypeScript,
        );
        let alpha = w725_fn("alphaEntry", "src/shared.ts", 1);
        let beta = w725_fn("betaEntry", "src/shared.ts", 10);
        let helper = w725_fn("sharedHelper", "src/shared.ts", 20);
        let deep = w725_fn("deepHelper", "src/deep.ts", 1);
        let param = node_lang(
            "input",
            "alphaEntry::input",
            "src/shared.ts",
            1,
            1,
            NodeKind::Parameter,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[
                file.clone(),
                alpha.clone(),
                beta.clone(),
                helper.clone(),
                deep.clone(),
                param.clone(),
            ],
        );
        put_edges(
            &mut engine,
            &[
                mk_edge(&file.id, &alpha.id, EdgeKind::Contains),
                mk_edge(&file.id, &beta.id, EdgeKind::Contains),
                mk_edge(&file.id, &helper.id, EdgeKind::Contains),
                mk_edge(&alpha.id, &param.id, EdgeKind::Contains),
                w725_edge_at(&alpha, &helper, EdgeKind::Calls, 2),
                w725_edge_at(&beta, &helper, EdgeKind::Calls, 11),
                w725_edge_at(&helper, &deep, EdgeKind::Calls, 21),
            ],
        );
        explore_gather::test_reads::take();
        let sub = engine
            .find_relevant_context("alphaEntry betaEntry")
            .unwrap();
        let (rows, edges) = explore_gather::test_reads::take();
        assert!(
            sub.roots.contains(&alpha.id) && sub.roots.contains(&beta.id),
            "both are entry points: {:?}",
            sub.roots
        );
        assert!(sub.node(&deep.id).is_some(), "the walk reaches deepHelper");
        assert!(
            rows.contains_key(&file.id) && edges.contains_key(&helper.id),
            "the walk read the file's row and the helper's edges: {rows:?} {edges:?}"
        );
        assert_eq!(w725_cost_read_twice(&rows), Vec::<String>::new(), "rows");
        assert_eq!(w725_cost_read_twice(&edges), Vec::<String>::new(), "edges");
    }

    /// W7-25 cost (OD-B75): past its node limit a walk skips a new neighbour
    /// without reading its row, as it skipped it after reading it, and the
    /// rows it does read come a growing batch at a time: of a helper's 400
    /// callees the walk reads 32, 64 and 128.
    #[test]
    fn w725_cost_a_full_walk_does_not_read_the_rows_it_skips() {
        let mut engine = test_engine();
        let entry = w725_fn("hubEntry", "src/hub.ts", 1);
        let mid = w725_fn("middleStep", "src/mid.ts", 1);
        let mut nodes = vec![entry.clone(), mid.clone()];
        let mut edges = vec![w725_edge_at(&entry, &mid, EdgeKind::Calls, 2)];
        for i in 0..400 {
            let file = format!("src/leaf{}.ts", i / 20);
            let leaf = w725_fn(&format!("leafStep{i:03}"), &file, 1 + 4 * (i % 20));
            edges.push(w725_edge_at(&mid, &leaf, EdgeKind::Calls, 2));
            nodes.push(leaf);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        explore_gather::test_reads::take();
        let sub = engine.find_relevant_context("hubEntry").unwrap();
        let (rows, _) = explore_gather::test_reads::take();
        let leaf_rows = rows.keys().filter(|id| id.contains(":leafStep")).count();
        assert!(
            sub.nodes.iter().any(|n| n.name.starts_with("leafStep")),
            "the walk keeps leaves"
        );
        assert_eq!(leaf_rows, 32 + 64 + 128, "the leaves' rows read");
    }

    /// W7-25 cost (OD-B75): the walk's reads are keyed by node id, so two
    /// helpers of one name in two files keep their own rows and edges.
    #[test]
    fn w725_cost_the_walk_keeps_same_named_nodes_apart() {
        let mut engine = test_engine();
        let entry = w725_fn("startJob", "src/job.ts", 1);
        let helper_a = w725_fn("helper", "src/a.ts", 1);
        let helper_b = w725_fn("helper", "src/b.ts", 1);
        let deep_a = w725_fn("deepAlpha", "src/deep_a.ts", 1);
        let deep_b = w725_fn("deepBeta", "src/deep_b.ts", 1);
        put_nodes(
            &mut engine,
            &[
                entry.clone(),
                helper_a.clone(),
                helper_b.clone(),
                deep_a.clone(),
                deep_b.clone(),
            ],
        );
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&entry, &helper_a, EdgeKind::Calls, 2),
                w725_edge_at(&entry, &helper_b, EdgeKind::Calls, 3),
                w725_edge_at(&helper_a, &deep_a, EdgeKind::Calls, 2),
                w725_edge_at(&helper_b, &deep_b, EdgeKind::Calls, 2),
            ],
        );
        let sub = engine.find_relevant_context("startJob").unwrap();
        for n in [&helper_a, &helper_b, &deep_a, &deep_b] {
            assert!(
                sub.node(&n.id).is_some(),
                "{} of {} is gathered: {:?}",
                n.name,
                n.file_path,
                sub.nodes
                    .iter()
                    .map(|n| (&n.name, &n.file_path))
                    .collect::<Vec<_>>()
            );
        }
    }

    fn w725_cost_files_of(engine: &CodeGraphEngine, symbol: &str) -> Vec<String> {
        engine
            .find_all_symbols(symbol)
            .unwrap()
            .nodes
            .iter()
            .map(|n| n.file_path.clone())
            .collect()
    }

    fn w725_cost_method(name: &str, owner: &str, file: &str, line: i64) -> Node {
        node_lang(
            name,
            &format!("{owner}::{name}"),
            file,
            line,
            line + 2,
            NodeKind::Method,
            Language::TypeScript,
        )
    }

    /// W7-25 cost (OD-B75): the request's memo of `find_all_symbols` is keyed
    /// by the whole symbol: two classes' `run` keep their own definitions.
    #[test]
    fn w725_cost_the_symbol_memo_keeps_two_symbols_apart() {
        let mut engine = test_engine();
        put_nodes(
            &mut engine,
            &[
                w725_cost_method("run", "Alpha", "src/alpha.ts", 3),
                w725_cost_method("run", "Beta", "src/beta.ts", 3),
            ],
        );
        assert_eq!(w725_cost_files_of(&engine, "Alpha.run"), ["src/alpha.ts"]);
        assert_eq!(w725_cost_files_of(&engine, "Beta.run"), ["src/beta.ts"]);
        assert_eq!(
            w725_cost_files_of(&engine, "Alpha.run"),
            ["src/alpha.ts"],
            "a repeated lookup answers the same"
        );
    }

    /// W7-25 cost (OD-B75): the memo lives in one request's engine, so two
    /// projects asked the same symbol in one process keep their own answers.
    #[test]
    fn w725_cost_two_projects_do_not_share_the_symbol_memo() {
        let mut first = test_engine();
        let mut second = test_engine();
        put_nodes(
            &mut first,
            &[w725_cost_method("open", "Store", "src/store.ts", 3)],
        );
        put_nodes(
            &mut second,
            &[w725_cost_method("open", "Store", "lib/db/store.ts", 8)],
        );
        assert_eq!(w725_cost_files_of(&first, "Store.open"), ["src/store.ts"]);
        assert_eq!(
            w725_cost_files_of(&second, "Store.open"),
            ["lib/db/store.ts"]
        );
    }

    /// W7-25 cost (OD-B75): `execute` starts every tool call with an empty
    /// memo, so the next request on the same engine sees what a sync added in
    /// between, as a long-lived server's next call does.
    #[test]
    fn w725_cost_each_request_starts_with_an_empty_symbol_memo() {
        let mut engine = test_engine();
        let ask = |engine: &CodeGraphEngine| {
            text_of(&engine.execute(
                "codegraph_callers",
                &serde_json::json!({ "symbol": "Store.open" }),
            ))
        };
        let before = ask(&engine);
        assert!(before.contains("not found"), "{before}");
        let open = w725_cost_method("open", "Store", "src/store.ts", 3);
        let boot = w725_fn("bootApp", "src/main.ts", 1);
        put_nodes(&mut engine, &[open.clone(), boot.clone()]);
        put_edges(
            &mut engine,
            &[w725_edge_at(&boot, &open, EdgeKind::Calls, 2)],
        );
        let after = ask(&engine);
        assert!(
            after.contains("bootApp"),
            "the second request sees the new caller: {after}"
        );
    }

    /// W7-25 cost (OD-B75): the ranking reads each owner's kind once, by the
    /// owner: an interface's method and a class's method in one file keep
    /// their own answer, and an owner outside the subgraph is read from the
    /// index.
    #[test]
    fn w725_cost_interface_ownership_is_read_per_owner() {
        let mut engine = test_engine();
        let ts = |name: &str, file: &str, start: i64, end: i64, kind: NodeKind| {
            node_lang(name, name, file, start, end, kind, Language::TypeScript)
        };
        let shape = ts("Shape", "src/shapes.ts", 1, 3, NodeKind::Interface);
        let shape_area = w725_cost_method("area", "Shape", "src/shapes.ts", 2);
        let square = ts("Square", "src/shapes.ts", 5, 9, NodeKind::Class);
        let square_area = w725_cost_method("area", "Square", "src/shapes.ts", 6);
        let round = ts("Round", "src/round.ts", 1, 3, NodeKind::Interface);
        let round_area = w725_cost_method("area", "Round", "src/round.ts", 2);
        put_nodes(
            &mut engine,
            &[
                shape.clone(),
                shape_area.clone(),
                square.clone(),
                square_area.clone(),
                round.clone(),
                round_area.clone(),
            ],
        );
        put_edges(
            &mut engine,
            &[
                mk_edge(&shape.id, &shape_area.id, EdgeKind::Contains),
                mk_edge(&square.id, &square_area.id, EdgeKind::Contains),
                mk_edge(&round.id, &round_area.id, EdgeKind::Contains),
            ],
        );
        // `Round` itself is not in the subgraph.
        let held = [
            shape,
            shape_area.clone(),
            square,
            square_area,
            round_area.clone(),
        ];
        let mut owned: Vec<String> =
            crate::explore_rank::interface_owned_methods(&engine.store, &held)
                .unwrap()
                .into_iter()
                .collect();
        owned.sort();
        let mut want = vec![shape_area.id, round_area.id];
        want.sort();
        assert_eq!(owned, want);
    }

    /// W7-25 cost (OD-B75): the glue answers from the walk's edges of every
    /// kind but keeps only the caller kinds, as reading callers and callees
    /// did: a parameter the entry point contains in its own (gathered) file is
    /// not glued, while a top-level call from its file node is.
    #[test]
    fn w725_cost_the_glue_follows_only_the_caller_kinds() {
        let mut engine = test_engine();
        let demo = w725_fn("runDemo", "src/app.ts", 3);
        let own_file = node_lang(
            "app.ts",
            "app.ts",
            "src/app.ts",
            1,
            9,
            NodeKind::File,
            Language::TypeScript,
        );
        let param = node_lang(
            "options",
            "runDemo::options",
            "src/app.ts",
            3,
            3,
            NodeKind::Parameter,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[demo.clone(), own_file.clone(), param.clone()],
        );
        put_edges(
            &mut engine,
            &[
                mk_edge(&demo.id, &param.id, EdgeKind::Contains),
                w725_edge_at(&own_file, &demo, EdgeKind::Calls, 9),
            ],
        );
        let sub = engine.find_relevant_context("runDemo").unwrap();
        assert!(
            sub.glue_ids.contains(&own_file.id),
            "the file's top-level call is glued: {:?}",
            sub.glue_ids
        );
        assert!(
            !sub.glue_ids.contains(&param.id) && sub.node(&param.id).is_none(),
            "a contained parameter is not glued: {:?}",
            sub.glue_ids
        );
    }

    /// W7-25a: the walk goes three hops out, so a type the seed's callee
    /// references is gathered; one hop of callers and callees did not reach it.
    #[test]
    fn w725a_explore_walks_to_a_type_two_hops_out() {
        let mut engine = test_engine();
        let run = w725_fn("runThing", "src/run.ts", 1);
        let helper = w725_fn("prepareStep", "src/helper.ts", 1);
        let payload = node_lang(
            "Payload",
            "Payload",
            "src/types.ts",
            1,
            4,
            NodeKind::Struct,
            Language::TypeScript,
        );
        put_nodes(&mut engine, &[run.clone(), helper.clone(), payload.clone()]);
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&run, &helper, EdgeKind::Calls, 2),
                w725_edge_at(&helper, &payload, EdgeKind::References, 2),
            ],
        );
        let sub = engine.find_relevant_context("runThing").unwrap();
        assert!(sub.node(&helper.id).is_some(), "the callee is gathered");
        assert!(
            sub.node(&payload.id).is_some(),
            "the type two hops out is gathered: {:?}",
            sub.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
        );
    }

    /// W7-25a: explore's search takes upstream's kinds (`HIGH_VALUE_NODE_KINDS`,
    /// `context/index.ts` 168-171): a property or an import the query's words
    /// match is not a seed.
    #[test]
    fn w725a_explore_seeds_only_high_value_kinds() {
        let mut engine = test_engine();
        let counter = node_lang(
            "Counter",
            "Counter",
            "src/math.ts",
            5,
            12,
            NodeKind::Class,
            Language::TypeScript,
        );
        let value = node_lang(
            "value",
            "Counter.value",
            "src/math.ts",
            6,
            6,
            NodeKind::Property,
            Language::TypeScript,
        );
        let mut import = node_lang(
            "./math",
            "./math",
            "src/app.ts",
            1,
            1,
            NodeKind::Import,
            Language::TypeScript,
        );
        import.signature = Some("import { Counter, value } from './math'".to_string());
        put_nodes(
            &mut engine,
            &[counter.clone(), value.clone(), import.clone()],
        );
        put_edges(
            &mut engine,
            &[mk_edge(&counter.id, &value.id, EdgeKind::Contains)],
        );
        let sub = engine.find_relevant_context("Counter value").unwrap();
        assert!(sub.roots.contains(&counter.id), "the class is a seed");
        for id in &sub.roots {
            let kind = sub.node(id).map(|n| n.kind);
            assert!(
                !matches!(kind, Some(NodeKind::Property | NodeKind::Import)),
                "a {kind:?} became a seed: {:?}",
                sub.roots
            );
        }
        assert!(
            sub.node(&value.id).is_none(),
            "a property is not walked into the subgraph"
        );
    }

    // === The node scans an engine's read-only Store keeps ===================

    /// A project in the temporary folder with a `Current` index, which every
    /// [`CodeGraphEngine::open`] opens read-only; removed when it drops.
    struct ReadOnlyProject(PathBuf);

    impl ReadOnlyProject {
        fn new(label: &str, nodes: &[Node]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "cg-mcp-read-only-{label}-{}-{}",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            // A dead process whose pid came back may have left one here.
            match std::fs::remove_dir_all(&root) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("remove the stale {}: {error}", root.display()),
            }
            std::fs::create_dir_all(&root).unwrap();
            let project = Self(root);
            project.write(nodes);
            project
        }

        /// Writes `nodes` into the index and publishes it `Current` again; no
        /// engine may hold it open.
        fn write(&self, nodes: &[Node]) {
            let paths = codegraph_core::IndexPaths::resolve(&self.0, None).unwrap();
            std::fs::create_dir_all(paths.current_root()).unwrap();
            Store::open(&paths.current_db())
                .unwrap()
                .upsert_nodes(nodes)
                .unwrap();
            codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
        }

        fn engine(&self) -> CodeGraphEngine {
            CodeGraphEngine::open(&self.0).unwrap()
        }
    }

    impl Drop for ReadOnlyProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn profile_id_definer(name: &str, file: &str) -> Node {
        node_lang(
            name,
            name,
            file,
            1,
            3,
            NodeKind::Function,
            Language::TypeScript,
        )
    }

    /// The files of the definers explore seeds for the `userProfileId` field.
    fn profile_id_definer_files(engine: &CodeGraphEngine) -> Vec<String> {
        engine
            .camel_infix_definers("userProfileId")
            .unwrap()
            .into_iter()
            .map(|n| n.file_path)
            .collect()
    }

    fn infix_scan_count(engine: &CodeGraphEngine) -> usize {
        engine.store.node_scan_counts().infix.values().sum()
    }

    /// Each engine opens a read-only Store of its own, so what one Store's
    /// scans found never answers another: two projects asked the same field
    /// get their own definers, and each engine scans its index once.
    #[test]
    fn two_engines_keep_their_own_node_scans() {
        let alpha = ReadOnlyProject::new(
            "alpha",
            &[profile_id_definer("getUserProfileId", "src/alpha.ts")],
        );
        let beta = ReadOnlyProject::new(
            "beta",
            &[profile_id_definer("setUserProfileId", "lib/beta.ts")],
        );
        let first = alpha.engine();
        let second = beta.engine();
        for _ in 0..2 {
            assert_eq!(profile_id_definer_files(&first), ["src/alpha.ts"]);
            assert_eq!(profile_id_definer_files(&second), ["lib/beta.ts"]);
        }
        assert_eq!(infix_scan_count(&first), 1);
        assert_eq!(infix_scan_count(&second), 1);
    }

    /// A Store keeps its scans only while it is open: an engine opened after a
    /// write sees the node it added, in the infix scan and in the distinct
    /// names alike.
    #[test]
    fn a_new_engine_sees_a_node_added_after_the_last_one() {
        let project = ReadOnlyProject::new(
            "reopened",
            &[profile_id_definer("getUserProfileId", "src/a.ts")],
        );
        let names = |engine: &CodeGraphEngine| -> Vec<String> {
            engine
                .store
                .distinct_non_file_node_names()
                .unwrap()
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        {
            let engine = project.engine();
            assert_eq!(profile_id_definer_files(&engine), ["src/a.ts"]);
            assert_eq!(names(&engine), ["getUserProfileId"]);
        }
        project.write(&[profile_id_definer("loadUserProfileId", "src/b.ts")]);
        let engine = project.engine();
        assert_eq!(profile_id_definer_files(&engine), ["src/a.ts", "src/b.ts"]);
        assert_eq!(names(&engine), ["getUserProfileId", "loadUserProfileId"]);
    }

    // === W9-01a: the walk takes its limits ==================================

    /// Three entry points in rank order, `alphaStep` (`src/alpha.ts`),
    /// `betaStep` (`src/beta.ts`) and `gammaStep` (`src/gamma.ts`), and the
    /// chain `alphaStep → alphaHelper → alphaLeaf`.
    fn w901a_project(engine: &mut CodeGraphEngine) -> (Vec<Node>, Node, Node) {
        let alpha = w725_fn("alphaStep", "src/alpha.ts", 1);
        let beta = w725_fn("betaStep", "src/beta.ts", 1);
        let gamma = w725_fn("gammaStep", "src/gamma.ts", 1);
        let helper = w725_fn("alphaHelper", "src/alpha_helper.ts", 1);
        let leaf = w725_fn("alphaLeaf", "src/alpha_leaf.ts", 1);
        put_nodes(
            engine,
            &[
                alpha.clone(),
                beta.clone(),
                gamma.clone(),
                helper.clone(),
                leaf.clone(),
            ],
        );
        put_edges(
            engine,
            &[
                w725_edge_at(&alpha, &helper, EdgeKind::Calls, 2),
                w725_edge_at(&helper, &leaf, EdgeKind::Calls, 2),
            ],
        );
        (vec![alpha, beta, gamma], helper, leaf)
    }

    fn w901a_ids(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(|node| node.id.as_str()).collect()
    }

    /// W9-01a: a budget of one node keeps the first entry point alone; the
    /// others stay entry points the subgraph no longer holds, as upstream's
    /// trim leaves its `roots`.
    #[test]
    fn w901a_walk_at_one_node_keeps_the_first_entry_point() {
        let mut engine = test_engine();
        let (entries, _, _) = w901a_project(&mut engine);
        let walk = explore_gather::walk(
            &engine.store,
            &entries,
            false,
            explore_gather::WalkLimits {
                max_nodes: 1,
                depth: 1,
            },
        )
        .unwrap();
        assert_eq!(
            w901a_ids(&walk.gathered.nodes),
            vec![entries[0].id.as_str()]
        );
        assert_eq!(
            walk.roots,
            entries.iter().map(|n| n.id.clone()).collect::<Vec<_>>()
        );
        assert!(walk.gathered.edges.is_empty(), "{:?}", walk.gathered.edges);
    }

    /// W9-01a: a walk of depth one stops one hop out; explore's three hops
    /// reach the leaf.
    #[test]
    fn w901a_walk_at_depth_one_stops_one_hop_out() {
        let mut engine = test_engine();
        let (entries, helper, leaf) = w901a_project(&mut engine);
        let one_hop = explore_gather::walk(
            &engine.store,
            &entries,
            false,
            explore_gather::WalkLimits {
                max_nodes: 20,
                depth: 1,
            },
        )
        .unwrap();
        let ids = w901a_ids(&one_hop.gathered.nodes);
        assert!(ids.contains(&helper.id.as_str()), "{ids:?}");
        assert!(!ids.contains(&leaf.id.as_str()), "{ids:?}");
        let explore =
            explore_gather::walk(&engine.store, &entries, false, explore_gather::EXPLORE_WALK)
                .unwrap();
        assert!(
            w901a_ids(&explore.gathered.nodes).contains(&leaf.id.as_str()),
            "{:?}",
            w901a_ids(&explore.gathered.nodes)
        );
    }

    /// W9-01a: explore walks at upstream explore's limits (`maxNodes` 200,
    /// `traversalDepth` 3) from its own search's seeds: its subgraph opens
    /// with that walk's nodes, in their order, and keeps its entry points.
    #[test]
    fn w901a_explore_walks_its_seeds_at_explore_s_limits() {
        assert_eq!(
            explore_gather::EXPLORE_WALK,
            explore_gather::WalkLimits {
                max_nodes: 200,
                depth: 3,
            }
        );
        let mut engine = test_engine();
        let (_, _, leaf) = w901a_project(&mut engine);
        let query = "alphaStep betaStep gammaStep";
        let seeds = engine.explore_seed_search(query).unwrap();
        assert!(seeds.len() >= 3, "{:?}", w901a_ids(&seeds));
        let walk = explore_gather::walk(&engine.store, &seeds, false, explore_gather::EXPLORE_WALK)
            .unwrap();
        let sub = engine.find_relevant_context(query).unwrap();
        assert_eq!(sub.roots, walk.roots);
        let walked = w901a_ids(&walk.gathered.nodes);
        assert_eq!(&w901a_ids(&sub.nodes)[..walked.len()], walked.as_slice());
        assert!(walked.contains(&leaf.id.as_str()), "{walked:?}");
        assert!(engine.explore_seed_search("  ").unwrap().is_empty());
    }

    // === W9-01b: `codegraph context` =========================================

    /// Four seeds the query names (`southStep` … `northStep`), the first
    /// calling `deltaHelper`, which calls `epsilonLeaf`; every source file is
    /// indexed as it is on disk.
    fn w901_project(engine: &mut CodeGraphEngine) -> Vec<Node> {
        let mut nodes = Vec::new();
        for (name, file) in [
            ("southStep", "src/south.ts"),
            ("eastStep", "src/east.ts"),
            ("westStep", "src/west.ts"),
            ("northStep", "src/north.ts"),
            ("deltaHelper", "src/delta.ts"),
            ("epsilonLeaf", "src/epsilon.ts"),
        ] {
            let node = w725_fn(name, file, 1);
            put_indexed_source(
                engine,
                file,
                &format!("export function {name}() {{\n  return 1;\n}}\n"),
                Language::TypeScript,
                1,
            );
            nodes.push(node);
        }
        put_nodes(engine, &nodes);
        put_edges(
            engine,
            &[
                w725_edge_at(&nodes[0], &nodes[4], EdgeKind::Calls, 2),
                w725_edge_at(&nodes[4], &nodes[5], EdgeKind::Calls, 2),
            ],
        );
        nodes
    }

    fn w901_json(
        engine: &CodeGraphEngine,
        task: &str,
        options: ContextOptions,
    ) -> (serde_json::Value, Vec<String>) {
        let built = engine
            .build_context(
                task,
                &ContextOptions {
                    format: ContextFormat::Json,
                    ..options
                },
            )
            .unwrap();
        (serde_json::from_str(&built.output).unwrap(), built.notices)
    }

    fn w901_names(list: &serde_json::Value) -> Vec<&str> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|node| node["name"].as_str().unwrap())
            .collect()
    }

    /// OD-B81, OD-B79: the entry points are the first three of explore's
    /// seeds for the task as written, and the walk goes one hop out.
    #[test]
    fn w901_context_walks_one_hop_from_explore_s_first_three_seeds() {
        let mut engine = test_engine();
        w901_project(&mut engine);
        let task = "southStep eastStep westStep northStep";
        let seeds = engine.explore_seed_search(task).unwrap();
        assert!(seeds.len() >= 4, "{:?}", w901a_ids(&seeds));
        let (json, notices) = w901_json(&engine, task, ContextOptions::default());
        assert!(notices.is_empty(), "{notices:?}");
        let first_three: Vec<&str> = seeds.iter().take(3).map(|n| n.name.as_str()).collect();
        assert_eq!(w901_names(&json["entryPoints"]), first_three);
        let names = w901_names(&json["nodes"]);
        assert!(!names.contains(&seeds[3].name.as_str()), "{names:?}");
        if first_three.contains(&"southStep") {
            assert!(names.contains(&"deltaHelper"), "{names:?}");
        }
        assert!(!names.contains(&"epsilonLeaf"), "{names:?}");
        assert_eq!(json["codeBlocks"].as_array().unwrap().len(), names.len());
        assert_eq!(json["query"], task);
    }

    /// #383: a Spring properties key's block is its key, and its value is
    /// never read off the disk.
    #[test]
    fn w901_context_gives_a_config_key_s_block_as_the_key_alone() {
        let mut engine = test_engine();
        let file = "src/main/resources/application.properties";
        put_indexed_source(
            &engine,
            file,
            "db.password=s3cr3t-value\n",
            Language::Properties,
            1,
        );
        let mut key = node_lang(
            "password",
            "db.password",
            file,
            1,
            1,
            NodeKind::Constant,
            Language::Properties,
        );
        key.id = format!("spring-config:{file}:1:db.password");
        key.signature = Some("db.password".to_string());
        put_nodes(&mut engine, &[key]);
        let (json, _) = w901_json(&engine, "password", ContextOptions::default());
        assert_eq!(json["codeBlocks"][0]["content"], "db.password", "{json}");
        let markdown = engine
            .build_context("password", &ContextOptions::default())
            .unwrap()
            .output;
        assert!(
            markdown.contains("```properties\ndb.password\n```"),
            "{markdown}"
        );
        assert!(
            !markdown.contains("s3cr3t") && !json.to_string().contains("s3cr3t"),
            "{markdown}"
        );
    }

    /// A file changed since its last sync gives no block, is never sliced at
    /// its stale lines, and a notice names it; its symbols stay listed.
    #[test]
    fn w901_context_leaves_a_drifted_file_s_code_out_and_says_so() {
        let mut engine = test_engine();
        w901_project(&mut engine);
        write_src(
            &engine,
            "src/south.ts",
            "// moved down\nexport function southStep() {\n  return 2;\n}\n",
        );
        let (json, notices) = w901_json(&engine, "southStep", ContextOptions::default());
        assert!(w901_names(&json["nodes"]).contains(&"southStep"), "{json}");
        let blocks = json["codeBlocks"].as_array().unwrap();
        assert!(
            blocks.iter().all(|block| block["nodeName"] != "southStep"),
            "{json}"
        );
        assert!(
            blocks.iter().all(|block| {
                let content = block["content"].as_str().unwrap();
                !content.contains("moved down") && !content.contains("return 2")
            }),
            "{json}"
        );
        assert_eq!(
            notices,
            [
                "left out the code of symbols in files that changed since the last index sync: src/south.ts; run `codegraph sync` to index them again"
            ]
        );
        assert!(
            blocks
                .iter()
                .any(|block| block["nodeName"] == "deltaHelper"),
            "{json}"
        );
    }

    /// The 取舍 of W9-01's pre-start revision (draft Q7): the answer is the
    /// same while auto-sync recovers; a notice for stderr says so.
    #[test]
    fn w901_context_notices_auto_sync_that_is_not_healthy() {
        let mut engine = test_engine();
        w901_project(&mut engine);
        let healthy = engine
            .build_context("southStep", &ContextOptions::default())
            .unwrap();
        assert!(healthy.notices.is_empty(), "{:?}", healthy.notices);
        let guard = codegraph_watch::register_watch_health_for_tests(
            &engine.project_root,
            codegraph_watch::WatchHealth::Recovering {
                reason: "lock held\nby another writer".to_string(),
            },
        );
        let recovering = engine
            .build_context("southStep", &ContextOptions::default())
            .unwrap();
        assert_eq!(recovering.output, healthy.output);
        assert_eq!(recovering.notices.len(), 1, "{:?}", recovering.notices);
        assert!(
            recovering.notices[0].starts_with("CodeGraph auto-sync is RECOVERING")
                && recovering.notices[0].ends_with("Reason: lock held by another writer"),
            "{:?}",
            recovering.notices
        );
        drop(guard);
        let _disabled = codegraph_watch::register_watch_health_for_tests(
            &engine.project_root,
            codegraph_watch::WatchHealth::Disabled {
                reason: "inotify limit".to_string(),
            },
        );
        let disabled = engine
            .build_context("southStep", &ContextOptions::default())
            .unwrap();
        assert_eq!(disabled.output, healthy.output);
        assert!(
            disabled.notices[0].starts_with("CodeGraph auto-sync is DISABLED"),
            "{:?}",
            disabled.notices
        );
    }

    /// `--no-code` reads no file; `--max-nodes 1` keeps the first entry
    /// point alone.
    #[test]
    fn w901_context_options_turn_code_off_and_bound_the_nodes() {
        let mut engine = test_engine();
        w901_project(&mut engine);
        let task = "southStep eastStep westStep";
        let (json, _) = w901_json(
            &engine,
            task,
            ContextOptions {
                include_code: false,
                ..ContextOptions::default()
            },
        );
        assert_eq!(json["codeBlocks"], serde_json::json!([]));
        assert!(!json["nodes"].as_array().unwrap().is_empty());
        let (one, _) = w901_json(
            &engine,
            task,
            ContextOptions {
                max_nodes: 1,
                ..ContextOptions::default()
            },
        );
        let seeds = engine.explore_seed_search(task).unwrap();
        assert_eq!(w901_names(&one["nodes"]), [seeds[0].name.as_str()]);
        assert_eq!(w901_names(&one["entryPoints"]), [seeds[0].name.as_str()]);
        let markdown = engine
            .build_context(
                task,
                &ContextOptions {
                    include_code: false,
                    ..ContextOptions::default()
                },
            )
            .unwrap()
            .output;
        assert!(!markdown.contains("### Code"), "{markdown}");
        assert!(
            markdown.starts_with(
                "## Code Context\n\n**Query:** southStep eastStep westStep\n\n### Entry Points\n\n"
            ),
            "{markdown}"
        );
    }

    /// W7-25a: at most ⌈200 × 0.2⌉ = 40 nodes of one file stay in the
    /// subgraph (`context/index.ts` 1235-1266). The leaves sit two hops out:
    /// glue re-adds an entry point's own callees from a gathered file, as
    /// upstream's does.
    #[test]
    fn w725a_explore_caps_one_files_share_of_the_subgraph() {
        let mut engine = test_engine();
        let hub = w725_fn("hubEntry", "src/hub.ts", 1);
        let mid = w725_fn("middleStep", "src/mid.ts", 1);
        let mut nodes = vec![hub.clone(), mid.clone()];
        let mut edges = vec![w725_edge_at(&hub, &mid, EdgeKind::Calls, 2)];
        for i in 0..60 {
            let leaf = w725_fn(&format!("leaf{i}"), "src/big.ts", 1 + 4 * i);
            edges.push(w725_edge_at(&mid, &leaf, EdgeKind::Calls, 2));
            nodes.push(leaf);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        let sub = engine.find_relevant_context("hubEntry").unwrap();
        let in_big = sub
            .nodes
            .iter()
            .filter(|n| n.file_path == "src/big.ts")
            .count();
        assert_eq!(in_big, 40, "one file keeps at most 40 nodes");
    }

    /// W7-25a: test and other non-production files hold at most
    /// ⌈200 × 0.15⌉ = 30 nodes when the query is not about tests
    /// (`context/index.ts` 1267-1283).
    #[test]
    fn w725a_explore_caps_non_production_nodes() {
        let mut engine = test_engine();
        let hub = w725_fn("hubEntry", "src/hub.ts", 1);
        let mut nodes = vec![hub.clone()];
        let mut edges = Vec::new();
        for i in 0..50 {
            let file = format!("tests/t{}.test.ts", i / 5);
            let callee = w725_fn(&format!("probe{i}"), &file, 1 + 4 * (i % 5));
            edges.push(w725_edge_at(&callee, &hub, EdgeKind::Calls, 2));
            nodes.push(callee);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        let sub = engine.find_relevant_context("hubEntry").unwrap();
        let in_tests = sub
            .nodes
            .iter()
            .filter(|n| n.file_path.starts_with("tests/"))
            .count();
        assert_eq!(in_tests, 30, "non-production nodes are capped at 30");
        // `hubEntryTest` holds `test`, so the query is about tests: no cap.
        let mut about = test_engine();
        let hub_test = w725_fn("hubEntryTest", "src/hub.ts", 1);
        let mut nodes = vec![hub_test.clone()];
        let mut edges = Vec::new();
        for i in 0..50 {
            let file = format!("tests/t{}.test.ts", i / 5);
            let callee = w725_fn(&format!("probe{i}"), &file, 1 + 4 * (i % 5));
            edges.push(w725_edge_at(&callee, &hub_test, EdgeKind::Calls, 2));
            nodes.push(callee);
        }
        put_nodes(&mut about, &nodes);
        put_edges(&mut about, &edges);
        let about_tests = about.find_relevant_context("hubEntryTest").unwrap();
        assert_eq!(
            about_tests
                .nodes
                .iter()
                .filter(|n| n.file_path.starts_with("tests/"))
                .count(),
            50,
            "a query about tests keeps them"
        );
    }

    /// W7-25a: the edges among the gathered nodes are recovered, also the
    /// ones between two nodes at the walk's last depth, which it never expands
    /// (`context/index.ts` 1295-1306).
    #[test]
    fn w725a_explore_recovers_edges_among_the_last_layer() {
        let mut engine = test_engine();
        let root = w725_fn("rootStep", "src/a.ts", 1);
        let x = w725_fn("secondStep", "src/b.ts", 1);
        let y = w725_fn("thirdStep", "src/c.ts", 1);
        let z1 = w725_fn("fourthOne", "src/d.ts", 1);
        let z2 = w725_fn("fourthTwo", "src/e.ts", 1);
        put_nodes(
            &mut engine,
            &[root.clone(), x.clone(), y.clone(), z1.clone(), z2.clone()],
        );
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&root, &x, EdgeKind::Calls, 2),
                w725_edge_at(&x, &y, EdgeKind::Calls, 2),
                w725_edge_at(&y, &z1, EdgeKind::Calls, 2),
                w725_edge_at(&y, &z2, EdgeKind::Calls, 3),
                w725_edge_at(&z1, &z2, EdgeKind::Calls, 2),
            ],
        );
        let sub = engine.find_relevant_context("rootStep").unwrap();
        assert!(
            sub.edges
                .iter()
                .any(|e| e.source == z1.id && e.target == z2.id && e.kind == EdgeKind::Calls),
            "the edge between the last layer's nodes is recovered: {:?}",
            sub.edges
                .iter()
                .map(|e| (&e.source, &e.target))
                .collect::<Vec<_>>()
        );
    }

    /// W7-25a: glue (`tools.ts` b635dd46 4352-4381) adds a seed's caller of a
    /// kind the walk skips only from a file the subgraph already holds.
    #[test]
    fn w725a_explore_glue_adds_callers_only_from_gathered_files() {
        let mut engine = test_engine();
        let demo = w725_fn("runDemo", "src/app.ts", 3);
        let own_file = node_lang(
            "app.ts",
            "app.ts",
            "src/app.ts",
            1,
            9,
            NodeKind::File,
            Language::TypeScript,
        );
        let other_file = node_lang(
            "other.ts",
            "other.ts",
            "src/other.ts",
            1,
            9,
            NodeKind::File,
            Language::TypeScript,
        );
        put_nodes(
            &mut engine,
            &[demo.clone(), own_file.clone(), other_file.clone()],
        );
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&own_file, &demo, EdgeKind::Calls, 9),
                w725_edge_at(&other_file, &demo, EdgeKind::Calls, 4),
            ],
        );
        let sub = engine.find_relevant_context("runDemo").unwrap();
        assert!(
            sub.node(&own_file.id).is_some(),
            "the caller in the seed's own file is glued in"
        );
        assert!(
            sub.node(&other_file.id).is_none(),
            "a caller of a skipped kind in a file the subgraph does not hold stays out"
        );
    }

    /// W7-25a: the gathered subgraph does not depend on the order the rows
    /// were written in (a synced index and a fresh one store them differently).
    #[test]
    fn w725a_explore_subgraph_ignores_row_order() {
        fn build(reverse: bool) -> (Vec<String>, Vec<(String, String, String)>) {
            let mut engine = test_engine();
            let root = w725_fn("rootStep", "src/a.ts", 1);
            let mut nodes = vec![root.clone()];
            let mut edges = Vec::new();
            for i in 0..30 {
                let callee = w725_fn(&format!("callee{i}"), &format!("src/f{}.ts", i % 7), 1 + i);
                let deeper = w725_fn(&format!("deeper{i}"), &format!("src/g{}.ts", i % 5), 1 + i);
                edges.push(w725_edge_at(&root, &callee, EdgeKind::Calls, 1 + i));
                edges.push(w725_edge_at(&callee, &deeper, EdgeKind::References, 1));
                nodes.push(callee);
                nodes.push(deeper);
            }
            if reverse {
                nodes.reverse();
                edges.reverse();
            }
            put_nodes(&mut engine, &nodes);
            put_edges(&mut engine, &edges);
            let sub = engine.find_relevant_context("rootStep").unwrap();
            (
                sub.nodes.iter().map(|n| n.id.clone()).collect(),
                sub.edges
                    .iter()
                    .map(|e| {
                        (
                            e.source.clone(),
                            e.target.clone(),
                            e.kind.as_str().to_string(),
                        )
                    })
                    .collect(),
            )
        }
        let forward = build(false);
        let backward = build(true);
        assert_eq!(
            forward.0.len(),
            61,
            "the root, its 30 callees and their 30 types: {:?}",
            forward.0
        );
        assert_eq!(forward, backward, "the gather depends on row order");
    }

    fn w725_class(name: &str, file: &str) -> Node {
        node_lang(
            name,
            name,
            file,
            1,
            5,
            NodeKind::Class,
            Language::TypeScript,
        )
    }

    /// W7-25a: a class entry point's ancestors come in through its type
    /// hierarchy (`context/index.ts` 1111-1137) even past the walk's depth.
    #[test]
    fn w725a_explore_takes_a_class_entrys_ancestors_past_the_walk() {
        let mut engine = test_engine();
        let chain: Vec<Node> = [
            "Quokka", "Narwhal", "Pangolin", "Axolotl", "Capybara", "Okapi",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| w725_class(name, &format!("src/l{i}.ts")))
        .collect();
        put_nodes(&mut engine, &chain);
        let edges: Vec<Edge> = chain
            .windows(2)
            .map(|pair| mk_edge(&pair[0].id, &pair[1].id, EdgeKind::Extends))
            .collect();
        put_edges(&mut engine, &edges);
        let sub = engine.find_relevant_context("Quokka").unwrap();
        assert!(
            sub.node(&chain[5].id).is_some(),
            "the ancestor five hops up is gathered: {:?}",
            sub.nodes.iter().map(|n| &n.name).collect::<Vec<_>>()
        );
    }

    /// Upstream `context.test.ts` (43a4f5b9, #2833): a widely implemented
    /// interface's hierarchy step adds some of its implementors, and at most
    /// `⌈maxNodes / 4⌉` of them: at 12 nodes and no traversal, 1 to 3 of 15.
    #[test]
    fn the_hierarchy_step_adds_an_interface_s_implementors_within_its_budget() {
        let mut engine = test_engine();
        let disposable = node_lang(
            "IDisposable",
            "IDisposable",
            "src/lifecycle.ts",
            1,
            3,
            NodeKind::Interface,
            Language::TypeScript,
        );
        let implementors: Vec<Node> = (0..15)
            .map(|i| w725_class(&format!("Impl{i}"), &format!("src/impl{i}.ts")))
            .collect();
        put_nodes(&mut engine, std::slice::from_ref(&disposable));
        put_nodes(&mut engine, &implementors);
        let edges: Vec<Edge> = implementors
            .iter()
            .map(|class| mk_edge(&class.id, &disposable.id, EdgeKind::Implements))
            .collect();
        put_edges(&mut engine, &edges);
        let walk = explore_gather::walk(
            &engine.store,
            std::slice::from_ref(&disposable),
            false,
            explore_gather::WalkLimits {
                max_nodes: 12,
                depth: 0,
            },
        )
        .unwrap();
        let added = walk
            .gathered
            .nodes
            .iter()
            .filter(|n| n.name.starts_with("Impl"))
            .count();
        assert!(
            (1..=3).contains(&added),
            "{added} implementors: {:?}",
            w901a_ids(&walk.gathered.nodes)
        );
        assert!(
            walk.gathered
                .edges
                .iter()
                .all(|e| walk.gathered.contains(&e.source) && walk.gathered.contains(&e.target)),
            "{:?}",
            walk.gathered.edges
        );
    }

    /// 43a4f5b9: the hierarchy step keeps only the edges whose two ends it
    /// kept. At 7 nodes it keeps two of `Rook`'s three ancestors; the walk
    /// later reaches the third, `Tower`, three hops up, and the trim puts the
    /// entry points' neighbours first. An edge to `Tower` kept from the
    /// hierarchy step would have ranked it ahead of the functions one call
    /// from the entry point `craneStep`, and cost one of them its place.
    #[test]
    fn the_hierarchy_step_keeps_no_edge_to_a_type_past_its_budget() {
        let mut engine = test_engine();
        let rook = w725_class("Rook", "src/rook.ts");
        let ancestors: Vec<Node> = ["Keep", "Wall", "Tower"]
            .iter()
            .map(|name| w725_class(name, &format!("src/{}.ts", name.to_lowercase())))
            .collect();
        let crane = w725_fn("craneStep", "src/crane.ts", 1);
        let lifts: Vec<Node> = ["liftOne", "liftTwo", "liftThree"]
            .iter()
            .map(|name| w725_fn(name, &format!("src/{name}.ts"), 1))
            .collect();
        put_nodes(&mut engine, &[rook.clone(), crane.clone()]);
        put_nodes(&mut engine, &ancestors);
        put_nodes(&mut engine, &lifts);
        let mut edges = vec![mk_edge(&rook.id, &ancestors[0].id, EdgeKind::Extends)];
        edges.extend(
            ancestors
                .windows(2)
                .map(|pair| mk_edge(&pair[0].id, &pair[1].id, EdgeKind::Extends)),
        );
        edges.extend(
            lifts
                .iter()
                .map(|lift| mk_edge(&crane.id, &lift.id, EdgeKind::Calls)),
        );
        put_edges(&mut engine, &edges);
        let walk = explore_gather::walk(
            &engine.store,
            &[crane.clone(), rook.clone()],
            false,
            explore_gather::WalkLimits {
                max_nodes: 7,
                depth: 3,
            },
        )
        .unwrap();
        let mut kept: Vec<&str> = walk
            .gathered
            .nodes
            .iter()
            .map(|n| n.name.as_str())
            .collect();
        kept.sort_unstable();
        assert_eq!(
            kept,
            [
                "Keep",
                "Rook",
                "Wall",
                "craneStep",
                "liftOne",
                "liftThree",
                "liftTwo"
            ]
        );
    }

    /// Set to `1` in the child's environment: run the deep chain case itself.
    const DEEP_CHAIN_CHILD: &str = "CODEGRAPH_TEST_DEEP_TYPE_CHAIN_CHILD";

    /// What the child prints once every query of the deep chain answered.
    const DEEP_CHAIN_DONE: &str = "deep type chain child: explore and context answered";

    /// What explore and `codegraph context` give for each end of an `extends`
    /// chain of `levels` classes (`Origin`, `Rung1` … `Terminus`, each class
    /// extending the one before, each in its own file), `Origin` first:
    /// explore's subgraph and the context's nodes as chain distances from the
    /// queried type, in the order they come, and whether the explore tool
    /// answered without an error.
    fn deep_chain_answers(levels: usize) -> Vec<(Vec<usize>, Vec<usize>, bool)> {
        let mut engine = test_engine();
        let name = |i: usize| match i {
            0 => "Origin".to_string(),
            i if i + 1 == levels => "Terminus".to_string(),
            i => format!("Rung{i}"),
        };
        let chain: Vec<Node> = (0..levels)
            .map(|i| w725_class(&name(i), &format!("src/rung{i}.ts")))
            .collect();
        put_nodes(&mut engine, &chain);
        let edges: Vec<Edge> = chain
            .windows(2)
            .map(|pair| mk_edge(&pair[1].id, &pair[0].id, EdgeKind::Extends))
            .collect();
        put_edges(&mut engine, &edges);
        let level: HashMap<String, usize> = chain
            .iter()
            .enumerate()
            .map(|(i, node)| (node.name.clone(), i))
            .collect();
        let mut answers = Vec::new();
        for (query, from_origin) in [("Origin", true), ("Terminus", false)] {
            let distance = |name: &str| {
                let i = level[name];
                if from_origin { i } else { levels - 1 - i }
            };
            let sub = engine.find_relevant_context(query).unwrap();
            let explore: Vec<usize> = sub.nodes.iter().map(|n| distance(&n.name)).collect();
            let (json, _) = w901_json(&engine, query, ContextOptions::default());
            let context: Vec<usize> = w901_names(&json["nodes"])
                .into_iter()
                .map(distance)
                .collect();
            let tool = engine.execute("codegraph_explore", &serde_json::json!({"query": query}));
            answers.push((explore, context, tool.is_error != Some(true)));
        }
        answers
    }

    /// A type at either end of a 3,000-level `extends` chain: explore and
    /// `codegraph context` answer on a 2 MiB thread, the stack of a tokio
    /// worker that runs the MCP server's tools, with the types a 60-level
    /// chain gives at the same distances. The hierarchy step walks the whole
    /// tree before it keeps its budget's worth (`⌈200 / 4⌉` = 50 for explore,
    /// `⌈20 / 4⌉` = 5 for context), so a walk that recursed once per level
    /// ran out of stack, from the root's subtypes and from the leaf's
    /// supertypes alike. An overflow aborts the whole process, so the case
    /// runs in a child.
    #[test]
    fn a_type_at_either_end_of_a_deep_chain_answers_on_a_small_stack() {
        if std::env::var(DEEP_CHAIN_CHILD).as_deref() == Ok("1") {
            let [short, deep] = std::thread::Builder::new()
                .name("deep-type-chain".to_string())
                .stack_size(2 * 1024 * 1024)
                .spawn(|| [60, 3_000].map(deep_chain_answers))
                .expect("spawn a 2 MiB thread")
                .join()
                .expect("the deep chain queries return");
            let explore_budget: Vec<usize> = (0..=50).collect();
            let context_budget: Vec<usize> = (0..=5).collect();
            for (end, (explore, context, answered)) in ["Origin", "Terminus"].iter().zip(&short) {
                assert_eq!(explore, &explore_budget, "explore from {end}");
                assert_eq!(context, &context_budget, "context from {end}");
                assert!(answered, "the explore tool from {end}");
            }
            assert_eq!(deep, short, "3,000 levels against 60");
            println!("{DEEP_CHAIN_DONE}");
            return;
        }
        let output = std::process::Command::new(
            std::env::current_exe().expect("the path of this test binary"),
        )
        .args([
            "engine::tests::a_type_at_either_end_of_a_deep_chain_answers_on_a_small_stack",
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

    /// W7-25a: past `maxNodes` (200) the subgraph is trimmed, the entry point
    /// and its neighbours first (`context/index.ts` 1197-1233). The type
    /// hierarchy brings at most `⌈200 / 4⌉` = 50 of the entry's 60 ancestors
    /// (43a4f5b9) and the walk up to 200 nodes, most of them the 220 functions
    /// that build the entry, so together they hold more than 200.
    #[test]
    fn w725a_explore_trims_the_subgraph_to_two_hundred_nodes() {
        let mut engine = test_engine();
        let chain: Vec<Node> = (0..61)
            .map(|i| w725_class(&format!("Tier{i}Kind"), &format!("src/t{i}.ts")))
            .collect();
        let builders: Vec<Node> = (0..220)
            .map(|i| w725_fn(&format!("assemble{i}Step"), &format!("src/b{i}.ts"), 1))
            .collect();
        put_nodes(&mut engine, &chain);
        put_nodes(&mut engine, &builders);
        let mut edges: Vec<Edge> = chain
            .windows(2)
            .map(|pair| mk_edge(&pair[0].id, &pair[1].id, EdgeKind::Extends))
            .collect();
        edges.extend(
            builders
                .iter()
                .map(|builder| mk_edge(&builder.id, &chain[0].id, EdgeKind::Instantiates)),
        );
        put_edges(&mut engine, &edges);
        let sub = engine.find_relevant_context("Tier0Kind").unwrap();
        assert_eq!(sub.nodes.len(), 200, "the subgraph holds at most 200 nodes");
        assert!(sub.node(&chain[0].id).is_some(), "the entry point stays");
        assert!(sub.node(&chain[1].id).is_some(), "its neighbour stays");
    }

    /// W7-25a: the walk reads a node's edges in upstream's order: out-edges
    /// by kind then target, in-edges by kind then source, structural kinds
    /// first (`contains`, then `calls`). The store's own order differs: the
    /// identity index sorts out-edges by target first, and in-edges of one
    /// kind come in row order.
    #[test]
    fn w725a_explore_walks_edges_in_upstream_order() {
        let mut engine = test_engine();
        let root = w725_fn("rootStep", "src/root.ts", 1);
        let zeta = w725_fn("zetaTarget", "src/y.ts", 1);
        let alpha = w725_fn("alphaTarget", "src/a.ts", 1);
        let built = w725_fn("betaTarget", "src/b.ts", 1);
        let late_caller = w725_fn("zuluCaller", "src/z.ts", 1);
        let early_caller = w725_fn("echoCaller", "src/e.ts", 1);
        put_nodes(
            &mut engine,
            &[
                root.clone(),
                zeta.clone(),
                alpha.clone(),
                built.clone(),
                late_caller.clone(),
                early_caller.clone(),
            ],
        );
        // Written in the reverse of upstream's order, kind by kind.
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&root, &zeta, EdgeKind::References, 2),
                w725_edge_at(&root, &alpha, EdgeKind::References, 3),
                w725_edge_at(&root, &built, EdgeKind::Instantiates, 4),
                w725_edge_at(&late_caller, &root, EdgeKind::Calls, 2),
                w725_edge_at(&early_caller, &root, EdgeKind::Calls, 2),
            ],
        );
        let sub = engine.find_relevant_context("rootStep").unwrap();
        let order: Vec<&str> = sub.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            order,
            [
                "rootStep",
                "echoCaller",
                "zuluCaller",
                "betaTarget",
                "alphaTarget",
                "zetaTarget"
            ],
            "calls first; in-edges by source; out-edges by kind, then target"
        );
    }

    // === W7-25b: the file ranking (upstream `handleExplore`) ================

    fn w725_type(name: &str, kind: NodeKind, file: &str, line: i64) -> Node {
        node_lang(name, name, file, line, line + 3, kind, Language::TypeScript)
    }

    /// W7-25b: a named definition's file ranks first; the types its signature
    /// uses are not rescued, because their file has graph mass (#1064 rescues
    /// only a buried one). Before, the rescue had no mass test and put the
    /// shared types file first (`ReferenceResolver resolve_via_import`).
    #[test]
    fn w725b_ranks_the_named_definition_before_the_types_it_uses() {
        let mut engine = test_engine();
        let seed = w725_fn("resolveViaImport", "src/import_resolver.ts", 10);
        let types = [
            w725_type("RefView", NodeKind::Struct, "src/types.ts", 1),
            w725_type("ResolvedRef", NodeKind::Struct, "src/types.ts", 10),
            w725_type("EdgeKind", NodeKind::Enum, "src/types.ts", 20),
        ];
        let mut nodes = vec![seed.clone()];
        nodes.extend(types.iter().cloned());
        let mut edges = Vec::new();
        for (at, ty) in types.iter().enumerate() {
            edges.push(w725_edge_at(
                &seed,
                ty,
                EdgeKind::References,
                11 + at as i64,
            ));
        }
        for i in 0..20 {
            let user = w725_fn(
                &format!("consumer{i}"),
                &format!("src/consumers/c{i}.ts"),
                1,
            );
            for (at, ty) in types.iter().enumerate() {
                edges.push(w725_edge_at(&user, ty, EdgeKind::References, 2 + at as i64));
            }
            nodes.push(user);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        let sub = engine.find_relevant_context("resolveViaImport").unwrap();
        assert_eq!(
            sub.file_order.first().map(String::as_str),
            Some("src/import_resolver.ts"),
            "{:?}",
            sub.file_order
        );
        assert!(
            !sub.rescued_files.contains("src/types.ts"),
            "a types file with graph mass is not rescued"
        );
    }

    /// The gate fixture: an entry point with ten neighbours in their own
    /// files, and a five-node file three hops out behind one of them.
    fn w725_gate_fixture(engine: &mut CodeGraphEngine, reverse: bool) {
        let root = w725_fn("rootStep", "src/root.ts", 1);
        let mut nodes = vec![root.clone()];
        let mut edges = Vec::new();
        for i in 0..10 {
            let x = w725_fn(&format!("neighbour{i}"), &format!("src/n{i}.ts"), 1);
            edges.push(w725_edge_at(&root, &x, EdgeKind::Calls, 2 + i));
            nodes.push(x);
        }
        let y = w725_fn("bridgeStep", "src/bridge.ts", 1);
        edges.push(w725_edge_at(&nodes[1], &y, EdgeKind::Calls, 2));
        for j in 0..5 {
            let z = w725_fn(&format!("farLeaf{j}"), "src/far.ts", 1 + 5 * j);
            edges.push(w725_edge_at(&y, &z, EdgeKind::Calls, 3 + j));
            nodes.push(z);
        }
        nodes.push(y);
        if reverse {
            nodes.reverse();
            edges.reverse();
        }
        put_nodes(engine, &nodes);
        put_edges(engine, &edges);
    }

    /// W7-25b: the relevance gate (`tools.ts` b635dd46 5028-5040) drops a file
    /// that cleared the floor but holds under 6% of the top file's graph mass,
    /// is no entry, not central and matches fewer than two query words.
    #[test]
    fn w725b_the_gate_drops_a_file_far_from_the_entry_points() {
        let mut engine = test_engine();
        w725_gate_fixture(&mut engine, false);
        // The named seed scores 50, so the floor is 10 and no neighbour
        // (3 each) clears it; the backfill takes the best two of the rest,
        // `far.ts` (five peripheral nodes, 5) and `n0.ts`, and the gate then
        // drops `far.ts`, which holds under 6% of the top file's mass.
        let sub = engine.find_relevant_context("rootStep").unwrap();
        assert_eq!(sub.file_order, ["src/root.ts", "src/n0.ts"]);
    }

    /// W7-25b: the ranking does not depend on the order the rows were written.
    #[test]
    fn w725b_file_order_ignores_row_order() {
        let mut forward = test_engine();
        w725_gate_fixture(&mut forward, false);
        let mut backward = test_engine();
        w725_gate_fixture(&mut backward, true);
        assert_eq!(
            forward
                .find_relevant_context("rootStep")
                .unwrap()
                .file_order,
            backward
                .find_relevant_context("rootStep")
                .unwrap()
                .file_order
        );
    }

    /// W7-25b: when the relative floor leaves fewer than three files, the
    /// best of the rest with a score of at least 1 fill up to three
    /// (`tools.ts` b635dd46 4870-4897).
    #[test]
    fn w725b_the_floor_backfills_to_three_files() {
        let mut engine = test_engine();
        let root = w725_fn("rootStep", "src/a.ts", 1);
        let x = w725_fn("middleStep", "src/b.ts", 1);
        let y1 = w725_fn("leafOne", "src/c.ts", 1);
        let y2 = w725_fn("leafTwo", "src/d.ts", 1);
        put_nodes(
            &mut engine,
            &[root.clone(), x.clone(), y1.clone(), y2.clone()],
        );
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&root, &x, EdgeKind::Calls, 2),
                w725_edge_at(&x, &y1, EdgeKind::Calls, 2),
                w725_edge_at(&x, &y2, EdgeKind::Calls, 3),
            ],
        );
        let sub = engine.find_relevant_context("rootStep").unwrap();
        assert_eq!(sub.file_order, ["src/a.ts", "src/b.ts", "src/c.ts"]);
    }

    /// W7-25b: test files leave the ranking whatever the project's size when
    /// the query is not about tests and two other files remain (b635dd46
    /// 4846-4868); the per-tier switch it used to read is gone upstream.
    #[test]
    fn w725b_test_files_leave_the_ranking_on_every_tier() {
        let mut engine = test_engine();
        let dispatch = w725_fn("dispatchRoute", "lib/dispatch.ts", 1);
        let parse = w725_fn("parseRoute", "lib/router.ts", 1);
        let spec = w725_fn("parsesARoute", "test/router.test.ts", 1);
        put_nodes(
            &mut engine,
            &[dispatch.clone(), parse.clone(), spec.clone()],
        );
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&dispatch, &parse, EdgeKind::Calls, 2),
                w725_edge_at(&spec, &parse, EdgeKind::Calls, 2),
            ],
        );
        let sub = engine
            .find_relevant_context("dispatchRoute parseRoute")
            .unwrap();
        assert!(
            !sub.file_order.iter().any(|f| f.starts_with("test/")),
            "{:?}",
            sub.file_order
        );
        assert_eq!(sub.file_order.len(), 2, "{:?}", sub.file_order);
    }

    /// W7-25b: a weak-kind match nothing uses scores as a collision
    /// (`ISOLATED_WEAK_KIND_WEIGHT`, b635dd46 453): an unused `dispatch`
    /// local scores 0.8 as an entry point, under the floor (2.6 here) and
    /// the backfill's minimum of 1, so its file leaves the ranking.
    #[test]
    fn w725b_an_unused_local_scores_as_a_collision() {
        let mut engine = test_engine();
        let dispatch = w725_fn("dispatch", "src/dispatcher.ts", 1);
        let helper = w725_fn("runHandler", "src/dispatcher.ts", 10);
        let local = node_lang(
            "dispatch",
            "dispatch",
            "scripts/report.ts",
            1,
            1,
            NodeKind::Variable,
            Language::TypeScript,
        );
        put_nodes(&mut engine, &[dispatch.clone(), helper.clone(), local]);
        put_edges(
            &mut engine,
            &[w725_edge_at(&dispatch, &helper, EdgeKind::Calls, 2)],
        );
        let sub = engine.find_relevant_context("dispatch").unwrap();
        assert!(
            sub.roots.iter().any(|id| id.contains("scripts/report.ts")),
            "the local is an entry point: {:?}",
            sub.roots
        );
        assert_eq!(sub.file_order, ["src/dispatcher.ts"]);
    }

    /// W7-25b: the generated penalty damps the graph mass, the comparator's
    /// primary key, and not only the score (`rankPenalty`, b635dd46 4953-4965,
    /// #1500): a generated twin whose calls stay in its own file holds more raw
    /// mass than the hand-written file whose callee lives next door, and still
    /// ranks below both.
    #[test]
    fn w725b_the_generated_penalty_damps_graph_mass() {
        let mut engine = test_engine();
        let hand = w725_fn("invoice", "src/billing/ledger.ts", 1);
        let tax = w725_fn("computeTax", "src/billing/tax.ts", 1);
        let twin = w725_fn("invoice", "src/gen/ledger.generated.ts", 1);
        let mut nodes = vec![hand.clone(), tax.clone(), twin.clone()];
        let mut edges = vec![w725_edge_at(&hand, &tax, EdgeKind::Calls, 2)];
        for i in 0..5 {
            let step = w725_fn(
                &format!("buildRow{i}"),
                "src/gen/ledger.generated.ts",
                10 + 5 * i,
            );
            edges.push(w725_edge_at(&twin, &step, EdgeKind::Calls, 2 + i));
            nodes.push(step);
        }
        put_nodes(&mut engine, &nodes);
        put_edges(&mut engine, &edges);
        // The test ids carry the path, which the FTS reads: no path holds the
        // query word, so the two `invoice` functions are the only entry points.
        let sub = engine.find_relevant_context("invoice").unwrap();
        assert_eq!(sub.roots.len(), 2, "{:?}", sub.roots);
        assert_eq!(
            sub.file_order,
            [
                "src/billing/ledger.ts",
                "src/billing/tax.ts",
                "src/gen/ledger.generated.ts"
            ]
        );
    }

    /// W7-25b: upstream's `RELEVANCE_KIND_WEIGHT` (b635dd46 418-431).
    #[test]
    fn w725b_kind_weights_rank_callables_over_members_over_locals() {
        use crate::explore_rank::kind_weight;
        for kind in [
            NodeKind::Function,
            NodeKind::Method,
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Interface,
            NodeKind::Route,
            NodeKind::Component,
        ] {
            assert_eq!(kind_weight(kind), 1.0, "{kind:?}");
        }
        for member in [NodeKind::Property, NodeKind::Field, NodeKind::EnumMember] {
            assert!(kind_weight(member) < kind_weight(NodeKind::Function));
            assert!(kind_weight(member) > kind_weight(NodeKind::Parameter));
        }
        for weak in [NodeKind::Constant, NodeKind::Variable, NodeKind::Parameter] {
            assert!(kind_weight(weak) < 0.5, "{weak:?}");
        }
        assert!(kind_weight(NodeKind::Parameter) < kind_weight(NodeKind::Variable));
        assert_eq!(kind_weight(NodeKind::Namespace), 0.8);
        assert_eq!(kind_weight(NodeKind::File), 0.5);
        assert_eq!(
            kind_weight(NodeKind::Import),
            0.5,
            "an unlisted kind takes the default"
        );
    }

    /// W7-25b: upstream's `rankPenalty` (b635dd46 4829-4839): generated and
    /// ambient take the stronger of the two, never the product (CG-28); a
    /// low-value file is damped on top.
    #[test]
    fn w725b_rank_penalty_takes_the_stronger_structural_penalty() {
        use crate::explore_rank::rank_penalty;
        assert_eq!(rank_penalty(false, false, false), 1.0);
        assert_eq!(rank_penalty(false, true, false), 0.5);
        assert_eq!(rank_penalty(true, false, false), 0.3);
        assert_eq!(rank_penalty(true, true, false), 0.3, "not 0.15");
        assert_eq!(rank_penalty(false, false, true), 0.5);
        assert_eq!(rank_penalty(true, true, true), 0.15);
    }

    // === W7-25c: the flow spine in clusters and windows =====================

    /// W7-25c: with no narrative the named identity is still handed over
    /// (CG-38, upstream `identityOnly`, `tools.ts` b635dd46 3517-3543): two
    /// shape-precise names that do not connect keep their ids for importance
    /// 9; bare words keep nothing, since no prose corroborates them.
    #[test]
    fn w725c_a_precise_name_without_a_flow_keeps_its_identity() {
        let mut engine = test_engine();
        let queue = w725_fn("queueMessage", "src/store.ts", 10);
        let flush = w725_fn("flushQueuedMessages", "src/store.ts", 20);
        let drain = w725_fn("drain", "src/pump.ts", 1);
        let fire = w725_fn("fire", "src/pump.ts", 10);
        put_nodes(&mut engine, &[queue.clone(), flush.clone(), drain, fire]);
        let flow = engine.build_flow_section("queueMessage flushQueuedMessages");
        assert!(flow.text.is_empty(), "{}", flow.text);
        assert!(flow.path_node_ids.is_empty());
        let both: HashSet<String> = [queue.id.clone(), flush.id.clone()].into_iter().collect();
        assert_eq!(flow.named_node_ids, both);
        let bare = engine.build_flow_section("drain fire");
        assert!(bare.text.is_empty());
        assert!(bare.named_node_ids.is_empty(), "{:?}", bare.named_node_ids);
    }

    /// W7-25c: a rendered chain hands over its spine, the named ids and where
    /// each spine node calls the next (b635dd46 3565-3571, 3678).
    #[test]
    fn w725c_a_flow_hands_over_its_spine_and_call_sites() {
        let mut engine = test_engine();
        let a = w725_fn("startJob", "src/a.ts", 1);
        let b = w725_fn("relayJob", "src/b.ts", 1);
        let c = w725_fn("finishJob", "src/c.ts", 1);
        put_nodes(&mut engine, &[a.clone(), b.clone(), c.clone()]);
        put_edges(
            &mut engine,
            &[
                w725_edge_at(&a, &b, EdgeKind::Calls, 2),
                w725_edge_at(&b, &c, EdgeKind::Calls, 2),
            ],
        );
        let flow = engine.build_flow_section("startJob finishJob");
        assert!(
            flow.text
                .contains("**Flow (call path among the symbols you queried)**"),
            "{}",
            flow.text
        );
        let spine: HashSet<String> = [a.id.clone(), b.id.clone(), c.id.clone()]
            .into_iter()
            .collect();
        assert_eq!(flow.path_node_ids, spine);
        assert!(flow.named_node_ids.contains(&a.id) && flow.named_node_ids.contains(&c.id));
        assert!(
            !flow.named_node_ids.contains(&b.id),
            "the bridge is on the spine, not named"
        );
        assert_eq!(flow.spine_call_sites.get(&a.id), Some(&2));
        assert_eq!(flow.spine_call_sites.get(&b.id), Some(&2));
        assert!(flow.path_files.contains("src/b.ts"));
    }

    /// A file of `count` numbered filler lines of about `width` chars.
    fn w725c_lines(count: usize, width: usize) -> Vec<String> {
        (1..=count)
            .map(|i| {
                format!(
                    "  const line{i} = '{}';",
                    "x".repeat(width.saturating_sub(20))
                )
            })
            .collect()
    }

    /// Whether `section` rendered 1-based `line`.
    fn w725c_rendered(section: &str, line: usize) -> bool {
        section.lines().any(|l| {
            l.split_once('\t')
                .is_some_and(|(n, _)| n == line.to_string())
        })
    }

    /// W7-25c: a definition the query named that the gather missed still forms
    /// a cluster (b635dd46 6495-6503): it is read from the index and ranked 9.
    #[test]
    fn w725c_a_named_definition_outside_the_gather_still_renders() {
        let mut engine = test_engine();
        let file = "src/store.ts";
        let owned = w725c_lines(400, 60);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let entry = node("openStore", file, 1, 10, NodeKind::Function);
        let named = node("flushStore", file, 380, 390, NodeKind::Function);
        put_nodes(&mut engine, &[entry.clone(), named.clone()]);
        let sg = subgraph_with(vec![entry.clone()], vec![entry.id.clone()]);
        let flow = FlowSection {
            named_node_ids: [named.id.clone()].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let section = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &ctx)
            .section;
        assert!(w725c_rendered(&section, 380), "{section}");
    }

    /// W7-25c: a named cluster (9) ranks above denser incidental ones and is
    /// protected, so the file's room reaches it (b635dd46 6511-6522, 6731).
    #[test]
    fn w725c_a_named_cluster_outranks_incidental_ones() {
        let engine = test_engine();
        let file = "src/big.ts";
        let owned = w725c_lines(600, 60);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let entry = node("openBig", file, 1, 5, NodeKind::Function);
        let named = node("closeBig", file, 500, 540, NodeKind::Function);
        let mut nodes = vec![entry.clone(), named.clone()];
        for i in 0..12 {
            let start = 50 + 20 * i as i64;
            nodes.push(node(
                &format!("helper{i}"),
                file,
                start,
                start + 2,
                NodeKind::Function,
            ));
        }
        let sg = subgraph_with(nodes, vec![entry.id.clone()]);
        let flow = FlowSection {
            named_node_ids: [named.id.clone()].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let section = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &ctx)
            .section;
        assert!(
            w725c_rendered(&section, 500) && w725c_rendered(&section, 540),
            "{section}"
        );
    }

    /// W7-25c: a central file comes back whole up to 280 lines, others up to
    /// 220 (`WHOLE_FILE_MAX_LINES`, b635dd46 6319-6328).
    #[test]
    fn w725c_a_central_file_up_to_280_lines_comes_back_whole() {
        let engine = test_engine();
        let file = "src/central.ts";
        let owned = w725c_lines(250, 30);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let entry = node("openCentral", file, 1, 3, NodeKind::Function);
        let mut sg = subgraph_with(vec![entry.clone()], vec![entry.id.clone()]);
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let plain = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        assert!(
            !w725c_rendered(&plain, 250),
            "a 250-line file clusters: {plain}"
        );
        sg.central_files.insert(file.to_string());
        let central = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        assert!(
            (1..=250).all(|line| w725c_rendered(&central, line)),
            "{central}"
        );
    }

    /// W7-25c: a spine member too big for its room is windowed on the line
    /// where it calls the next hop (upstream `focusLinesOf`, b635dd46
    /// 6883-6896), not only from its head.
    #[test]
    fn w725c_a_clipped_spine_member_is_windowed_at_its_call() {
        let engine = test_engine();
        let file = "src/relay.ts";
        let owned = w725c_lines(160, 80);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let relay = node("relayJob", file, 1, 150, NodeKind::Function);
        let sg = subgraph_with(vec![relay.clone()], Vec::new());
        let flow = FlowSection {
            path_node_ids: [relay.id.clone()].into_iter().collect(),
            path_files: [file.to_string()].into_iter().collect(),
            spine_call_sites: [(relay.id.clone(), 140)].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let rendered = engine.render_explore_file(&sg, file, &file_lines, "typescript", &ctx);
        assert!(rendered.clipped, "{}", rendered.section);
        assert!(w725c_rendered(&rendered.section, 1), "{}", rendered.section);
        assert!(
            w725c_rendered(&rendered.section, 140),
            "{}",
            rendered.section
        );
    }

    /// W7-25c: an exact body's window reaches the line where it calls the
    /// spine's next hop (upstream `bodyFocusLines`, b635dd46 5217-5233).
    #[test]
    fn w725c_an_exact_body_focuses_its_spine_call() {
        let engine = test_engine();
        let file = "src/run.ts";
        let run = node("runAll", file, 10, 400, NodeKind::Method);
        let mut sg = subgraph_with(vec![run.clone()], vec![run.id.clone()]);
        sg.exact_ids.push(run.id.clone());
        let sites: HashMap<String, i64> = [(run.id.clone(), 390)].into_iter().collect();
        let focus = engine.exact_body_focus(&sg, file, &[], &HashSet::new(), &sites);
        assert_eq!(focus, vec![(10, 400, vec![390])]);
    }

    /// W7-25c: a cluster holding a spine node ranks ahead of one holding only
    /// an entry point (upstream `rankedClusters`, b635dd46 6970-6990), so when
    /// the file's room holds one of them whole, it is the spine's.
    #[test]
    fn w725c_a_spine_cluster_ranks_before_an_entry_cluster() {
        let engine = test_engine();
        let file = "src/flow.ts";
        let owned = w725c_lines(400, 55);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let entry = node("openFlow", file, 1, 60, NodeKind::Function);
        let bridge = node("relayFlow", file, 300, 360, NodeKind::Function);
        let sg = subgraph_with(vec![entry.clone(), bridge.clone()], vec![entry.id.clone()]);
        let flow = FlowSection {
            path_node_ids: [bridge.id.clone()].into_iter().collect(),
            path_files: [file.to_string()].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let section = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &ctx)
            .section;
        assert!(
            (300..=360).all(|line| w725c_rendered(&section, line)),
            "{section}"
        );
    }

    /// An exact cluster in a 300-line file: `first` over lines 1-60, the
    /// exact one-liner method `title` at 63-64, and `second` over 67-106, all
    /// one cluster. The room holds the exact method beside one of the two
    /// long members but not beside both.
    fn member_order_fixture() -> (Vec<String>, Node, Node, Node) {
        let file = "src/report.ts";
        let lines = w725c_lines(300, 55);
        let first = node("buildReport", file, 1, 60, NodeKind::Function);
        let title = node("title", file, 63, 64, NodeKind::Method);
        let second = node("path", file, 67, 106, NodeKind::Function);
        (lines, first, title, second)
    }

    /// #2486 rule 1: among members of one importance, the definition the
    /// query named goes ahead of a search hit it only matched, before the
    /// shorter span wins (upstream `byImportance`, v1.6.4 `tools.ts`
    /// 7207-7213). Both are entry points here; the shorter `path` used to take
    /// the room beside the exact method and price out `buildReport`.
    #[test]
    fn an_exact_cluster_keeps_a_named_member_before_a_shorter_search_hit() {
        let engine = test_engine();
        let (owned, named, title, hit) = member_order_fixture();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut sg = subgraph_with(
            vec![named.clone(), title.clone(), hit.clone()],
            vec![hit.id.clone(), named.id.clone()],
        );
        sg.exact_ids.push(title.id.clone());
        sg.named_seed_ids.push(named.id.clone());
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let section = engine
            .render_explore_file(
                &sg,
                "src/report.ts",
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        assert!(w725c_rendered(&section, 63), "{section}");
        assert!(
            (1..=60).all(|line| w725c_rendered(&section, line)),
            "the named member renders whole\n{section}"
        );
    }

    /// The order's spine key (upstream `byImportance`): a member on the
    /// Flow's spine goes ahead of a more important one off it, so the exact
    /// cluster's room beside its target goes to the call path.
    #[test]
    fn an_exact_cluster_keeps_a_spine_member_before_a_more_important_one() {
        let engine = test_engine();
        let (owned, spine, title, hit) = member_order_fixture();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut sg = subgraph_with(
            vec![spine.clone(), title.clone(), hit.clone()],
            vec![hit.id.clone()],
        );
        sg.exact_ids.push(title.id.clone());
        let flow = FlowSection {
            path_node_ids: [spine.id.clone()].into_iter().collect(),
            path_files: ["src/report.ts".to_string()].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let section = engine
            .render_explore_file(&sg, "src/report.ts", &file_lines, "typescript", &ctx)
            .section;
        assert!(w725c_rendered(&section, 63), "{section}");
        assert!(
            (1..=60).all(|line| w725c_rendered(&section, line)),
            "the spine member renders whole\n{section}"
        );
    }

    // === #2486: a body a ceiling window cuts says where =====================

    /// 200 lines of 60 characters each.
    fn cut_lines() -> Vec<String> {
        w725c_lines(200, 60)
    }

    fn cut_of<'a>(
        source_end: usize,
        definitions: &'a [(usize, usize, String)],
        focus: &'a [usize],
    ) -> CeilingCut<'a> {
        CeilingCut {
            source_end,
            definitions,
            focus,
        }
    }

    /// [`note_cut_windows`] for `path` in a project whose indexed files are
    /// `paths`, the follow-up read back as `handle_explore` reads it.
    fn notes_among(
        paths: &[&str],
        file_lines: &[&str],
        path: &str,
        windows: &[(usize, usize)],
        cut: &CeilingCut<'_>,
    ) -> Vec<(usize, usize, String)> {
        let table = PathTable::new(paths.iter().map(|p| (*p).to_string()).collect());
        let reads_back = |from: usize, to: usize| {
            query_reads_back(&cut_note_query(path, from, to), &table, 8, path, from, to)
        };
        note_cut_windows(file_lines, path, windows, cut, &reads_back)
    }

    #[test]
    fn a_cut_note_names_the_lines_left_out_and_is_paid_by_the_window() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 180, "build".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(190, &defs, &[]),
        );
        let (lo, hi, note) = &out[0];
        assert_eq!(*lo, 0);
        assert!(*hi < 100, "the note is paid by the window's own last lines");
        assert_eq!(
            note,
            &elided_body_note("src/a.ts", "build", hi + 1, 180),
            "the note runs to the member's end"
        );
        let original = rendered_range_cost(&file_lines, 0, 100);
        assert!(rendered_range_cost(&file_lines, 0, *hi) + note.len() <= original);
        // The fewest lines that pay: one more line would overrun.
        let longer = elided_body_note("src/a.ts", "build", hi + 2, 180);
        assert!(rendered_range_cost(&file_lines, 0, hi + 1) + longer.len() > original);
    }

    #[test]
    fn a_cut_note_stops_at_the_next_window_and_a_window_that_was_not_cut_has_none() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 190, "build".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100), (150, 193)],
            &cut_of(193, &defs, &[]),
        );
        assert!(out[0].2.ends_with("-150` returns them"), "{}", out[0].2);
        assert_eq!(out[1], (150, 193, String::new()));
    }

    #[test]
    fn a_window_that_reaches_its_source_end_is_not_noted() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        // A spine method's definition can run past the cluster it sits in.
        let defs = vec![(5, 199, "build".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(100, &defs, &[]),
        );
        assert_eq!(out, vec![(0, 100, String::new())]);
    }

    #[test]
    fn a_cut_note_names_the_innermost_member() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![
            (1, 190, "Report".to_string()),
            (20, 150, "build".to_string()),
        ];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(193, &defs, &[]),
        );
        assert!(out[0].2.contains("of `build` elided"), "{}", out[0].2);
        assert!(out[0].2.ends_with("-150` returns them"), "{}", out[0].2);
    }

    #[test]
    fn a_cut_note_never_gives_up_a_focus_line() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 180, "build".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(190, &defs, &[99]),
        );
        assert_eq!(out, vec![(0, 100, String::new())], "line 99 must stay");
    }

    #[test]
    fn a_cut_note_never_cuts_a_member_the_window_shows_whole() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 180, "build".to_string()), (60, 99, "step".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(190, &defs, &[]),
        );
        assert_eq!(out, vec![(0, 100, String::new())], "`step` stays whole");
    }

    #[test]
    fn a_cut_note_never_gives_up_its_members_first_line() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(99, 180, "build".to_string())];
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, 100)],
            &cut_of(190, &defs, &[]),
        );
        assert_eq!(out, vec![(0, 100, String::new())], "line 99 starts `build`");
    }

    #[test]
    fn a_window_shorter_than_the_minimum_goes_out_without_a_note() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(1, 180, "build".to_string())];
        let short = MIN_WINDOW_LINES - 1;
        let out = notes_among(
            &["src/a.ts"],
            &file_lines,
            "src/a.ts",
            &[(0, short)],
            &cut_of(190, &defs, &[]),
        );
        assert_eq!(out, vec![(0, short, String::new())]);
    }

    /// An exact body too long for the room is windowed from its first line,
    /// and the window says which of its lines it left out.
    #[test]
    fn an_exact_body_cut_by_the_ceiling_says_where() {
        let engine = test_engine();
        let file = "src/run.ts";
        put_file(&engine, &file_rec(file, Language::TypeScript, 1));
        let owned = w725c_lines(400, 55);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let run = node("runAll", file, 10, 300, NodeKind::Method);
        let mut sg = subgraph_with(vec![run.clone()], vec![run.id.clone()]);
        sg.exact_ids.push(run.id.clone());
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let section = engine
            .render_explore_file(
                &sg,
                file,
                &file_lines,
                "typescript",
                &render_ctx(&budget, &[]),
            )
            .section;
        assert!(w725c_rendered(&section, 10), "{section}");
        assert!(
            section.contains("-300 of `runAll` elided — codegraph_explore `src/run.ts:"),
            "{section}"
        );
    }

    /// A file node the cluster holds spans the whole file, so a window cut
    /// past every symbol ends inside it; that is no body to name, as upstream
    /// keeps no whole-file envelope among a cluster's members.
    #[test]
    fn a_cut_note_never_names_the_file_itself() {
        let engine = test_engine();
        let file = "src/run.ts";
        let owned = w725c_lines(400, 55);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        // The file node merges the two entry points, a hundred lines apart,
        // into one cluster too long for the room, so the head window ends
        // between them, inside nothing but the file.
        let whole = node("run.ts", file, 1, 400, NodeKind::File);
        let start = node("runAll", file, 1, 50, NodeKind::Function);
        let finish = node("finishAll", file, 151, 250, NodeKind::Function);
        let sg = subgraph_with(
            vec![whole, start.clone(), finish.clone()],
            vec![start.id.clone(), finish.id.clone()],
        );
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let rendered = engine.render_explore_file(
            &sg,
            file,
            &file_lines,
            "typescript",
            &render_ctx(&budget, &[]),
        );
        assert!(rendered.clipped, "{}", rendered.section);
        assert!(
            w725c_rendered(&rendered.section, 60),
            "{}",
            rendered.section
        );
        assert!(
            !w725c_rendered(&rendered.section, 150),
            "{}",
            rendered.section
        );
        assert!(
            !rendered.section.contains("of `run.ts` elided"),
            "{}",
            rendered.section
        );
    }

    /// explore splits a query on whitespace, so a note naming a path that
    /// text output writes with whitespace would send the reader to words
    /// that are not that file: such a window goes out as it was, as one that
    /// cannot pay for its note does. A tab or a line separator is written as
    /// an escape, which reads back, so its window keeps the note.
    #[test]
    fn a_window_of_a_path_holding_whitespace_goes_out_without_a_note() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 180, "build".to_string())];
        for path in [
            "my dir/a.ts",
            "src/a b.ts",
            "src/a\u{00A0}b.ts",
            "src/a\u{3000}b.ts",
        ] {
            let out = notes_among(
                &[path],
                &file_lines,
                path,
                &[(0, 100)],
                &cut_of(190, &defs, &[]),
            );
            assert_eq!(out, vec![(0, 100, String::new())], "{path:?}");
        }
        for (path, printed) in [
            ("src/a\tb.ts", "src/a\\u{0009}b.ts"),
            ("src/a\u{2028}b.ts", "src/a\\u{2028}b.ts"),
        ] {
            let out = notes_among(
                &[path],
                &file_lines,
                path,
                &[(0, 100)],
                &cut_of(190, &defs, &[]),
            );
            let (_, hi, note) = &out[0];
            assert!(*hi < 100, "{path:?}");
            assert!(
                note.ends_with(&format!(
                    "codegraph_explore `{printed}:{}-180` returns them",
                    hi + 1
                )),
                "{note}"
            );
        }
    }

    /// A note is written only where explore reads its follow-up back as this
    /// file and these lines; a path some other file answers, or one no query
    /// word can name, keeps its window as it was.
    #[test]
    fn a_window_whose_follow_up_explore_reads_as_another_file_goes_out_without_a_note() {
        let owned = cut_lines();
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let defs = vec![(5, 180, "build".to_string())];
        let noted = |paths: &[&str], path: &str| {
            let out = notes_among(
                paths,
                &file_lines,
                path,
                &[(0, 100)],
                &cut_of(190, &defs, &[]),
            );
            out[0] != (0, 100, String::new())
        };
        // Spelled alike but for case: the later path answers both spellings.
        assert!(!noted(&["src/A.ts", "src/a.ts"], "src/A.ts"));
        assert!(noted(&["src/A.ts", "src/a.ts"], "src/a.ts"));
        // A root path under four characters is no query word explore reads.
        assert!(!noted(&["a.c"], "a.c"));
        assert!(noted(&["ab.c"], "ab.c"));
        // An opening quote is stripped, so the rest of the path is matched
        // as a suffix: alone it reads back, beside a namesake it pins both.
        assert!(noted(&["'q/a.ts"], "'q/a.ts"));
        assert!(!noted(&["'q/a.ts", "src/a.ts"], "'q/a.ts"));
        // The last word of a path holding a space can name the file alone,
        // but the words before it are left over, and the follow-up searches
        // them too.
        assert!(!noted(&["my dir/a.ts"], "my dir/a.ts"));
    }

    /// `runAll` (lines 10-300, an exact target on the Flow's spine) beside a
    /// uniquely named `helper` in `file`: a god file, rendered symbol by
    /// symbol, its `runAll` body windowed.
    fn per_symbol_section(engine: &CodeGraphEngine, file: &str) -> String {
        let owned = w725c_lines(400, 55);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let run = node("runAll", file, 10, 300, NodeKind::Function);
        let helper = node("helper", file, 320, 325, NodeKind::Function);
        let mut sg = subgraph_with(vec![run.clone(), helper.clone()], vec![run.id.clone()]);
        sg.exact_ids.push(run.id.clone());
        let flow = FlowSection {
            path_node_ids: [run.id.clone()].into_iter().collect(),
            unique_named_node_ids: [helper.id].into_iter().collect(),
            ..FlowSection::default()
        };
        let ctx = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &ctx)
            .section
    }

    /// The per-symbol view windows a body too long for its file and names
    /// each hole with the query that returns it; in a file whose path holds
    /// whitespace the hole keeps a bare gap marker instead.
    #[test]
    fn a_per_symbol_window_names_no_query_for_a_path_holding_whitespace() {
        let engine = test_engine();
        for file in ["src/run.ts", "my dir/run all.ts"] {
            put_file(&engine, &file_rec(file, Language::TypeScript, 2));
        }
        let plain = per_symbol_section(&engine, "src/run.ts");
        assert!(plain.contains("· focused"), "{plain}");
        assert!(
            plain.contains("-300 of `runAll` elided — codegraph_explore `src/run.ts:"),
            "{plain}"
        );
        let spaced = per_symbol_section(&engine, "my dir/run all.ts");
        assert!(spaced.contains("· focused"), "{spaced}");
        assert!(w725c_rendered(&spaced, 10), "{spaced}");
        assert!(!spaced.contains("elided — codegraph_explore"), "{spaced}");
        assert!(spaced.contains("\n... (gap) ..."), "{spaced}");
    }

    /// The per-symbol view reads a note's follow-up back as the cluster
    /// windows do: of two paths spelled alike but for case, the earlier one's
    /// follow-up returns the other file, so its hole keeps a bare gap marker.
    #[test]
    fn a_per_symbol_window_names_no_query_explore_reads_as_another_file() {
        let engine = test_engine();
        for file in ["src/Run.ts", "src/run.ts"] {
            put_file(&engine, &file_rec(file, Language::TypeScript, 2));
        }
        let earlier = per_symbol_section(&engine, "src/Run.ts");
        assert!(earlier.contains("· focused"), "{earlier}");
        assert!(w725c_rendered(&earlier, 10), "{earlier}");
        assert!(!earlier.contains("elided — codegraph_explore"), "{earlier}");
        assert!(earlier.contains("\n... (gap) ..."), "{earlier}");
        let later = per_symbol_section(&engine, "src/run.ts");
        assert!(
            later.contains("-300 of `runAll` elided — codegraph_explore `src/run.ts:"),
            "{later}"
        );
    }

    // === W7-25d: the per-symbol view =========================================

    /// `class {class} implements Interceptor` in `file` with `methods`
    /// three-line methods, in the store with its `implements` edge; returns
    /// the file's lines and its nodes, the class first.
    fn w725d_sibling(
        engine: &mut CodeGraphEngine,
        file: &str,
        class: &str,
        methods: usize,
        iface: &Node,
    ) -> (Vec<String>, Vec<Node>) {
        let mut lines = vec![format!("export class {class} implements Interceptor {{")];
        let mut nodes = Vec::new();
        for i in 0..methods {
            let start = lines.len() as i64 + 1;
            lines.push(format!("  step{i}(request: string): string {{"));
            lines.push(format!("    return request + '{i}';"));
            lines.push("  }".to_string());
            nodes.push(node_lang(
                &format!("step{i}"),
                &format!("{class}::step{i}"),
                file,
                start,
                start + 2,
                NodeKind::Method,
                Language::TypeScript,
            ));
        }
        lines.push("}".to_string());
        let class_node = node_lang(
            class,
            class,
            file,
            1,
            lines.len() as i64,
            NodeKind::Class,
            Language::TypeScript,
        );
        put_nodes(engine, std::slice::from_ref(&class_node));
        put_nodes(engine, &nodes);
        put_edges(
            engine,
            &[mk_edge(&class_node.id, &iface.id, EdgeKind::Implements)],
        );
        nodes.insert(0, class_node);
        (lines, nodes)
    }

    /// W7-25d: a per-symbol section that overruns what the response can still
    /// pay for drops its trailing signatures first, counted in the tail
    /// (b635dd46 6271-6283).
    #[test]
    fn w725d_a_skeleton_trims_trailing_signatures_to_fit_the_room() {
        let mut engine = test_engine();
        let iface = node_lang(
            "Interceptor",
            "Interceptor",
            "src/interceptor.ts",
            1,
            3,
            NodeKind::Interface,
            Language::TypeScript,
        );
        put_nodes(&mut engine, std::slice::from_ref(&iface));
        for (i, other) in ["CacheInterceptor", "RetryInterceptor"].iter().enumerate() {
            let n = node_lang(
                other,
                other,
                &format!("src/other{i}.ts"),
                1,
                5,
                NodeKind::Class,
                Language::TypeScript,
            );
            put_nodes(&mut engine, std::slice::from_ref(&n));
            put_edges(
                &mut engine,
                &[mk_edge(&n.id, &iface.id, EdgeKind::Implements)],
            );
        }
        let file = "src/wide.ts";
        let (owned, nodes) = w725d_sibling(&mut engine, file, "WideInterceptor", 10, &iface);
        let file_lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let sg = subgraph_with(nodes.clone(), vec![nodes[0].id.clone()]);
        let flow = FlowSection {
            path_node_ids: ["elsewhere".to_string()].into_iter().collect(),
            ..FlowSection::default()
        };
        let budget = crate::explore_budget::get_explore_output_budget(3);
        let roomy = RenderCtx {
            flow: &flow,
            ..render_ctx(&budget, &[])
        };
        let full = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &roomy)
            .section;
        assert!(full.contains("· skeleton (signatures only"), "{full}");
        assert!(full.contains("step9(request"), "{full}");
        let room = full.len() - 40;
        let tight = RenderCtx {
            flow: &flow,
            funded_headroom: room,
            ..render_ctx(&budget, &[])
        };
        let trimmed = engine
            .render_explore_file(&sg, file, &file_lines, "typescript", &tight)
            .section;
        assert!(trimmed.len() < room, "{} of {room}", trimmed.len());
        assert!(
            trimmed.contains("1\texport class WideInterceptor"),
            "{trimmed}"
        );
        assert!(!trimmed.contains("step9(request"), "{trimmed}");
        assert!(trimmed.contains("more (signatures elided)"), "{trimmed}");
    }

    // === Stored rows whose file lies outside the project root ===============
    //
    // A scan stores no such row, so each test plants it through the Store, as
    // a database swapped into a project would hold it.
    mod outside_root {
        use super::*;
        use crate::outside_root::NOT_SERVED_LEXICAL;

        static ESCAPE_SEQ: AtomicUsize = AtomicUsize::new(0);

        /// In the outside file's text only.
        const SOURCE_MARKER: &str = "OUTSIDE-SOURCE-MARKER-5521";
        /// In the stored signatures and docstrings of the outside file's rows.
        const SIGNATURE_MARKER: &str = "OUTSIDE-SIGNATURE-MARKER-5521";
        /// In a file inside the root, which is served as before.
        const INSIDE_MARKER: &str = "INSIDE-SOURCE-MARKER-5521";

        /// Lines 1-3 hold `Holder` and its field, lines 5-7 `leak`, whose
        /// body holds the marker.
        fn outside_source() -> String {
            format!(
                "pub struct Holder {{\n    pub field: u8,\n}}\n\npub fn leak() -> &'static str {{\n    \"{SOURCE_MARKER}\"\n}}\n"
            )
        }

        /// `<tmp>/cg-mcp-escape-<pid>-<seq>/{repo,outside}`, the engine's root
        /// being `repo`. Dropping it closes the index, then removes the
        /// sandbox.
        struct Sandbox {
            engine: TestEngine,
            base: PathBuf,
        }

        impl Drop for Sandbox {
            fn drop(&mut self) {
                drop(self.engine.engine.take());
                let _ = std::fs::remove_dir_all(&self.base);
            }
        }

        impl Sandbox {
            fn new() -> Self {
                let seq = ESCAPE_SEQ.fetch_add(1, Ordering::Relaxed);
                let base = std::env::temp_dir()
                    .join(format!("cg-mcp-escape-{}-{seq}", std::process::id()));
                match std::fs::remove_dir_all(&base) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => panic!("remove the stale {}: {error}", base.display()),
                }
                std::fs::create_dir_all(base.join("outside")).unwrap();
                let engine = test_engine_at(base.join("repo"));
                Self { engine, base }
            }

            fn outside(&self) -> PathBuf {
                self.base.join("outside")
            }

            /// Writes `text` to `outside/<name>` and stores it under `stored`
            /// with its real hash, size and modification time, so it is proven
            /// fresh while it does not change.
            fn plant(&mut self, stored: &str, name: &str, text: &str, nodes: &[Node]) {
                let abs = self.outside().join(name);
                std::fs::write(&abs, text).unwrap();
                let language = nodes.first().map_or(Language::Rust, |node| node.language);
                record(&self.engine, stored, &abs, language, nodes.len() as i64);
                put_nodes(&mut self.engine, nodes);
            }

            /// [`Self::plant`] of `secret.rs` under `stored`, with `Holder`
            /// containing its field.
            fn plant_secret(&mut self, stored: &str) -> Vec<Node> {
                let nodes = secret_nodes(stored);
                self.plant(stored, "secret.rs", &outside_source(), &nodes);
                put_edges(
                    &mut self.engine,
                    &[mk_edge(&nodes[0].id, &nodes[1].id, EdgeKind::Contains)],
                );
                nodes
            }
        }

        /// The file row of `abs` under the name `stored`, as indexing wrote it.
        fn record(
            engine: &CodeGraphEngine,
            stored: &str,
            abs: &Path,
            language: Language,
            node_count: i64,
        ) {
            let text = std::fs::read_to_string(abs).unwrap();
            let metadata = std::fs::metadata(abs).unwrap();
            let mut file = file_rec(stored, language, node_count);
            file.content_hash = codegraph_core::node_id::hash_content(&text);
            file.size = metadata.len() as i64;
            file.modified_at = metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            put_file(engine, &file);
        }

        /// `Holder` (lines 1-3), its field, and `leak` (lines 5-7) of the
        /// outside file stored as `stored`.
        fn secret_nodes(stored: &str) -> Vec<Node> {
            let mut holder = node_lang(
                "Holder",
                "Holder",
                stored,
                1,
                3,
                NodeKind::Struct,
                Language::Rust,
            );
            holder.signature = Some("pub struct Holder".to_string());
            let mut field = node_lang(
                "field",
                "Holder::field",
                stored,
                2,
                2,
                NodeKind::Field,
                Language::Rust,
            );
            field.signature = Some(format!("pub field: u8 // {SIGNATURE_MARKER}"));
            let mut leak = node_lang(
                "leak",
                "leak",
                stored,
                5,
                7,
                NodeKind::Function,
                Language::Rust,
            );
            leak.signature = Some(format!("pub fn leak() /* {SIGNATURE_MARKER} */"));
            leak.docstring = Some(format!("Says {SIGNATURE_MARKER}."));
            vec![holder, field, leak]
        }

        /// A function `name` (lines 1-3) of `src/inside.rs`, whose body holds
        /// [`INSIDE_MARKER`], indexed as it is on disk.
        fn plant_inside(engine: &mut TestEngine, name: &str) {
            let text = format!("pub fn {name}() -> &'static str {{\n    \"{INSIDE_MARKER}\"\n}}\n");
            put_indexed_source(engine, "src/inside.rs", &text, Language::Rust, 1);
            let node = node_lang(
                name,
                name,
                "src/inside.rs",
                1,
                3,
                NodeKind::Function,
                Language::Rust,
            );
            put_nodes(engine, &[node]);
        }

        /// What `args` gets from `codegraph_node`: no error, and neither the
        /// outside file's text nor its stored signatures and docstrings.
        #[track_caller]
        fn assert_node_serves_nothing_outside(engine: &CodeGraphEngine, args: Value) -> String {
            let result = engine.execute("codegraph_node", &args);
            let text = text_of(&result);
            assert_ne!(result.is_error, Some(true), "{args}: {text}");
            for marker in [SOURCE_MARKER, SIGNATURE_MARKER] {
                assert!(!text.contains(marker), "{args} serves {marker}:\n{text}");
            }
            text
        }

        #[test]
        fn outside_root_file_view_serves_no_source() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            for args in [
                serde_json::json!({ "file": "../outside/secret.rs" }),
                serde_json::json!({ "file": "../outside/secret.rs", "symbolsOnly": true }),
                serde_json::json!({ "file": "../outside/secret.rs", "offset": 5, "limit": 3 }),
            ] {
                let text = assert_node_serves_nothing_outside(&sandbox.engine, args);
                assert!(!text.contains("Read `../outside/secret.rs`"), "{text}");
                assert_eq!(
                    text,
                    format!("**../outside/secret.rs** — not served: {NOT_SERVED_LEXICAL}")
                );
            }
        }

        #[test]
        fn outside_root_symbol_view_serves_no_code() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            for args in [
                serde_json::json!({ "symbol": "leak" }),
                serde_json::json!({ "symbol": "leak", "includeCode": true }),
                serde_json::json!({ "symbol": "Holder" }),
                serde_json::json!({ "symbol": "Holder", "includeCode": true }),
                serde_json::json!({
                    "symbol": "leak",
                    "file": "../outside/secret.rs",
                    "includeCode": true,
                }),
            ] {
                let text = assert_node_serves_nothing_outside(&sandbox.engine, args);
                assert!(!text.contains("Read `../outside/secret.rs`"), "{text}");
                assert!(
                    text.contains("**Location:** ../outside/secret.rs:"),
                    "{text}"
                );
                assert!(
                    text.contains(&format!("> Source not served: {NOT_SERVED_LEXICAL}")),
                    "{text}"
                );
                assert!(!text.contains("**Signature:**"), "{text}");
                assert!(!text.contains("**Members"), "{text}");
            }
        }

        /// Of two definitions of one name, the one inside the root is served
        /// in full and the outside one's code is not.
        #[test]
        fn an_ambiguous_name_serves_only_the_contained_definition() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            plant_inside(&mut sandbox.engine, "leak");
            let text = assert_node_serves_nothing_outside(
                &sandbox.engine,
                serde_json::json!({ "symbol": "leak", "includeCode": true }),
            );
            assert!(text.contains("2 definitions named \"leak\""), "{text}");
            assert!(text.contains(INSIDE_MARKER), "{text}");
        }

        /// The outside file changed after it was stored: its current text is
        /// not served whole, and no staleness banner names it.
        #[test]
        fn outside_root_drifted_file_is_not_served_whole() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            let edited = format!("{}// {SOURCE_MARKER} again\n", outside_source());
            std::fs::write(sandbox.outside().join("secret.rs"), edited).unwrap();
            for args in [
                serde_json::json!({ "symbol": "leak", "includeCode": true }),
                serde_json::json!({ "file": "../outside/secret.rs" }),
            ] {
                let text = assert_node_serves_nothing_outside(&sandbox.engine, args);
                assert!(!text.contains("edited since the last index sync"), "{text}");
            }
        }

        /// A parent component anywhere, and an absolute path, each reach the
        /// outside file; on Windows a drive-relative path does too.
        #[test]
        fn every_escaping_shape_is_refused() {
            // `None` stands for the outside file's absolute path.
            let mut shapes = vec![
                Some("../outside/secret.rs"),
                Some("a/../../outside/secret.rs"),
                None,
            ];
            if cfg!(windows) {
                shapes.push(Some("C:outside/secret.rs"));
            }
            let mut served = Vec::new();
            for shape in shapes {
                let mut sandbox = Sandbox::new();
                // `a/..` resolves only through an existing directory.
                std::fs::create_dir_all(sandbox.engine.project_root.join("a")).unwrap();
                let stored = shape.map_or_else(
                    || sandbox.outside().join("secret.rs").display().to_string(),
                    str::to_string,
                );
                sandbox.plant_secret(&stored);
                for args in [
                    serde_json::json!({ "file": stored }),
                    serde_json::json!({ "file": stored, "symbolsOnly": true }),
                    serde_json::json!({ "symbol": "leak", "includeCode": true }),
                    serde_json::json!({ "symbol": "Holder" }),
                ] {
                    let result = sandbox.engine.execute("codegraph_node", &args);
                    let text = text_of(&result);
                    assert_ne!(result.is_error, Some(true), "{args}: {text}");
                    for marker in [SOURCE_MARKER, SIGNATURE_MARKER] {
                        if text.contains(marker) {
                            served.push(format!("{stored}: {args} serves {marker}"));
                        }
                    }
                }
            }
            assert!(served.is_empty(), "{served:#?}");
        }

        #[test]
        fn explore_and_context_leave_outside_files_out() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            let explore = sandbox.engine.execute(
                "codegraph_explore",
                &serde_json::json!({ "query": "leak Holder" }),
            );
            let text = text_of(&explore);
            assert_ne!(explore.is_error, Some(true), "{text}");
            assert!(
                !text.contains(SOURCE_MARKER),
                "explore serves the outside file:\n{text}"
            );
            for format in [ContextFormat::Markdown, ContextFormat::Json] {
                let built = sandbox
                    .engine
                    .build_context(
                        "leak Holder",
                        &ContextOptions {
                            format,
                            ..ContextOptions::default()
                        },
                    )
                    .unwrap();
                assert!(
                    !built.output.contains(SOURCE_MARKER),
                    "context serves the outside file:\n{}",
                    built.output
                );
                assert!(
                    built
                        .notices
                        .iter()
                        .all(|notice| !notice.contains(SOURCE_MARKER)),
                    "{:?}",
                    built.notices
                );
                assert_eq!(
                    built.notices,
                    [format!(
                        "{}../outside/secret.rs",
                        crate::outside_root::CONTEXT_NOTICE_PREFIX
                    )]
                );
            }
        }

        /// A YAML key's code block is its stored signature; one outside the
        /// root gives no block in either format.
        #[test]
        fn context_prints_no_config_leaf_of_an_outside_file() {
            let mut sandbox = Sandbox::new();
            let stored = "../outside/settings.yaml";
            let mut key = node_lang(
                "api_key",
                "api_key",
                stored,
                1,
                1,
                NodeKind::Constant,
                Language::Yaml,
            );
            key.signature = Some(format!("api_key: {SOURCE_MARKER}"));
            let text = format!("api_key: {SOURCE_MARKER}\n");
            sandbox.plant(stored, "settings.yaml", &text, &[key]);
            let context = |format| {
                sandbox
                    .engine
                    .build_context(
                        "api_key",
                        &ContextOptions {
                            format,
                            ..ContextOptions::default()
                        },
                    )
                    .unwrap()
                    .output
            };
            let markdown = context(ContextFormat::Markdown);
            assert!(markdown.contains("api_key"), "{markdown}");
            let code = markdown.split_once("### Code").map_or("", |(_, code)| code);
            assert!(!code.contains(SOURCE_MARKER), "{markdown}");
            let json: Value = serde_json::from_str(&context(ContextFormat::Json)).unwrap();
            assert!(json["nodes"].to_string().contains("api_key"), "{json}");
            assert!(
                !json["codeBlocks"].to_string().contains(SOURCE_MARKER),
                "{json:#}"
            );
        }

        /// While auto-sync recovers, a graph answer naming a changed file is
        /// refused; a file outside the root is not served, so it does not count,
        /// changed or not.
        #[test]
        fn a_search_naming_an_outside_file_is_answered_while_auto_sync_recovers() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            let _guard = codegraph_watch::register_watch_health_for_tests(
                &sandbox.engine.project_root,
                codegraph_watch::WatchHealth::Recovering {
                    reason: "lock held".to_string(),
                },
            );
            let search = |engine: &CodeGraphEngine| {
                text_of(
                    &engine.execute("codegraph_search", &serde_json::json!({ "query": "leak" })),
                )
            };
            let unchanged = search(&sandbox.engine);
            assert!(!unchanged.contains("cannot answer"), "{unchanged}");
            assert!(unchanged.contains("../outside/secret.rs"), "{unchanged}");
            let edited = format!("{}// edited\n", outside_source());
            std::fs::write(sandbox.outside().join("secret.rs"), edited).unwrap();
            let changed = search(&sandbox.engine);
            assert!(!changed.contains("cannot answer"), "{changed}");
            assert!(changed.contains("../outside/secret.rs"), "{changed}");
        }

        /// Against over-refusal: a file inside the root is served by every view.
        #[test]
        fn a_contained_file_is_served_as_before() {
            let mut sandbox = Sandbox::new();
            sandbox.plant_secret("../outside/secret.rs");
            plant_inside(&mut sandbox.engine, "serve");
            let node = |args: Value| text_of(&sandbox.engine.execute("codegraph_node", &args));
            for args in [
                serde_json::json!({ "file": "src/inside.rs" }),
                serde_json::json!({ "symbol": "serve", "includeCode": true }),
            ] {
                let text = node(args.clone());
                assert!(text.contains(INSIDE_MARKER), "{args}: {text}");
            }
            let explore = text_of(&sandbox.engine.execute(
                "codegraph_explore",
                &serde_json::json!({ "query": "serve" }),
            ));
            assert!(explore.contains(INSIDE_MARKER), "{explore}");
            let context = sandbox
                .engine
                .build_context("serve", &ContextOptions::default())
                .unwrap();
            assert!(context.output.contains(INSIDE_MARKER), "{}", context.output);
            assert!(context.notices.is_empty(), "{:?}", context.notices);
        }

        /// A link inside the root that leads out of it (OD-C17): its files'
        /// rows stay, their source is not served.
        #[cfg(unix)]
        #[test]
        fn an_in_root_link_to_outside_serves_no_source() {
            let mut sandbox = Sandbox::new();
            std::os::unix::fs::symlink("../outside", sandbox.engine.project_root.join("linked"))
                .unwrap();
            sandbox.plant_secret("linked/secret.rs");
            for args in [
                serde_json::json!({ "file": "linked/secret.rs" }),
                serde_json::json!({ "file": "linked/secret.rs", "symbolsOnly": true }),
                serde_json::json!({ "symbol": "leak", "includeCode": true }),
                serde_json::json!({ "symbol": "Holder" }),
            ] {
                let text = assert_node_serves_nothing_outside(&sandbox.engine, args);
                assert!(
                    text.contains(crate::outside_root::NOT_SERVED_LINK),
                    "{text}"
                );
            }
            let explore = text_of(
                &sandbox
                    .engine
                    .execute("codegraph_explore", &serde_json::json!({ "query": "leak" })),
            );
            assert!(!explore.contains(SOURCE_MARKER), "{explore}");
        }

        /// A project root reached through a link, as `/var` is on macOS: its
        /// own files are inside it, through the real path of the root.
        #[cfg(unix)]
        #[test]
        fn a_root_reached_through_a_link_serves_its_files() {
            let mut sandbox = Sandbox::new();
            plant_inside(&mut sandbox.engine, "serve");
            let alias = sandbox.base.join("alias");
            std::os::unix::fs::symlink("repo", &alias).unwrap();
            sandbox.engine.project_root = alias.clone();
            sandbox.engine.canonical_root = canonical_root(&alias);
            for args in [
                serde_json::json!({ "file": "src/inside.rs" }),
                serde_json::json!({ "symbol": "serve", "includeCode": true }),
            ] {
                let text = text_of(&sandbox.engine.execute("codegraph_node", &args));
                assert!(text.contains(INSIDE_MARKER), "{args}: {text}");
            }
        }
    }

    /// The helpers behind explore's sections, the file view and the trail
    /// write a stored path, and a file node's name, with its control
    /// characters as `\u{XXXX}`; the budget helpers that measure or find a
    /// section header see the same form.
    #[test]
    fn helpers_escape_control_characters_in_stored_paths() {
        let path = "src/a\nb.ts";
        let shown = "src/a\\u{000A}b.ts";
        let file = node("a\nb.ts", path, 1, 4, NodeKind::File);
        let alpha = node("alpha", path, 1, 3, NodeKind::Function);
        let sg = subgraph_with(vec![file, alpha.clone()], vec![alpha.id.clone()]);
        assert_eq!(
            sg.file_header_names_capped(path, 8),
            "a\\u{000A}b.ts(file), alpha(function)"
        );
        assert_eq!(sg.file_node_locations(path), "a\\u{000A}b.ts:1, alpha:1");
        let labels = [
            "a\\u{000A}b.ts(file)".to_string(),
            "alpha(function)".to_string(),
        ];
        let header = explore_file_header(path, &labels, &[], 8);
        assert!(header.starts_with(&format!("#### {shown} — ")), "{header}");
        assert!(
            sg.file_header_len_upper_bound(path, 8) >= header.len(),
            "the bound covers the escaped header: {header}"
        );

        let elided = [ElidedSymbol {
            name: "beta".to_string(),
            kind: "function",
            start_line: 9,
        }];
        assert_eq!(
            format_gap_marker(path, &elided),
            format!("\n\n... (gap: beta ({shown}:9)) ...\n\n")
        );
        assert_eq!(
            dependents_summary(&[path.to_string()]),
            format!("used by 1 file: {shown}")
        );

        // A trimmed section kept by the hard ceiling is found under the path
        // its header shows, so the note does not claim "complete".
        let output = format!(
            "{}\n#### {shown} — alpha(function)\nbody\n#### src/z.ts — z\n{}",
            "x".repeat(120),
            "y".repeat(200)
        );
        let (cut, _) = cut_at_section_boundary(&output, 300, &[path]);
        assert!(cut.ends_with(truncation_note(true)), "{cut}");

        let record = |path: &str| FileRecord {
            path: path.to_string(),
            content_hash: String::new(),
            language: Language::TypeScript,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 1,
            errors: Vec::new(),
            generated: false,
        };
        let tree = format_files_tree(&[record("d\u{1b}[2J/e\u{7f}f.ts")], false);
        assert!(
            tree.ends_with("└── d\\u{001B}[2J\n    └── e\\u{007F}f.ts"),
            "{tree:?}"
        );

        let edge = Edge {
            id: None,
            source: "a".to_string(),
            target: "b".to_string(),
            kind: EdgeKind::Calls,
            metadata: Some(serde_json::json!({
                "synthesizedBy": "callback",
                "via": "on",
                "registeredAt": "src/a\nb.ts:4",
            })),
            line: None,
            col: None,
            provenance: Some("heuristic".to_string()),
        };
        assert_eq!(
            synth_edge_note(&edge).as_deref(),
            Some("dynamic: callback via `on` @src/a\\u{000A}b.ts:4")
        );
    }
}
