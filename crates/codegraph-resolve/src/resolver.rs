//! Reference-resolution orchestrator.
//!
//! Ports `upstream resolution/index.ts` — the `ReferenceResolver`
//! class. Coordinates the deterministic strategies (import resolution + name
//! matching) over a [`ResolutionContext`], turns resolved references into edges,
//! and persists them to the [`Store`]. The heuristic add-on layer (the
//! `FrameworkResolver` extension point and callback synthesis) is deferred to v1
//! follow-ups — see `KNOWN_DIFFS.md`. Resolution is synchronous (rusqlite).

use crate::alias_binding::resolve_alias_binding;
use crate::framework::FrameworkResolver;
use crate::import_resolver::{
    PhpImportedStaticCallResolution, is_bound_to_out_of_repo_module, is_dart_import_ref,
    is_js_path_import_ref, is_lua_require_ref, is_nix_path_import_ref, is_php_include_path_ref,
    python_module_member_is_claimed, resolve_jvm_import, resolve_php_imported_static_call,
    resolve_via_import,
};
use crate::name_matcher::{
    crosses_code_boundary, gate_language_match, is_js_name_target_visible,
    is_php_property_receiver_shape, is_python_class_function_ref_target, match_dotted_call_chain,
    match_function_ref, match_method_call, match_reference, match_scoped_call_chain,
    same_language_family,
};
use crate::snapshot_context::{SnapshotResolutionContext, build_edge_adjacency};
use crate::source_facts::SourceFacts;
use crate::strip_comments::{CommentLang, strip_comments_for_regex};
use crate::types::{
    RefView, ResolutionContext, ResolutionResult, ResolutionStats, ResolvedBy, ResolvedRef,
};
use codegraph_core::types::{Edge, EdgeKind, Language, Node, NodeKind, UnresolvedRef};
use codegraph_extract::lang::{cpp_constructor_shape, parse_cpp_constructor_reference_name};
use codegraph_store::Store;
use codegraph_store::queries::{FileReferenceSite, ReferenceSite};
use rayon::prelude::*;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Read-only deferred-pass intent returned by [`ReferenceResolver::resolve_one_pure`]
/// instead of the deferred-list pushes [`ReferenceResolver::resolve_one`] performs, so
/// the pure path stays callable from the `rayon` parallel map over the `Sync`
/// snapshot. Serial reassembly drains these in index order into the same lists.
pub(crate) enum DeferredIntent {
    /// `deferred_chain_refs` push (#750 conformance pass).
    ChainRef(RefView),
    /// `deferred_this_member_refs` push (#808 supertype pass).
    ThisMemberRef(RefView),
}

/// Languages whose chained static-factory/fluent calls defer to the conformance
/// second pass (`CHAIN_LANGUAGES`, `index.ts:40`).
fn is_chain_language(language: Language) -> bool {
    matches!(
        language,
        Language::Java
            | Language::Kotlin
            | Language::CSharp
            | Language::Swift
            | Language::Rust
            | Language::Go
            | Language::Scala
            | Language::Dart
            | Language::ObjC
            | Language::Pascal
    )
}

/// `::`-receiver chain languages resolve via `match_scoped_call_chain`; the
/// dotted ones via `match_dotted_call_chain` (`SCOPED_CHAIN_LANGUAGES`,
/// `index.ts:41`).
fn is_scoped_chain_language(language: Language) -> bool {
    language == Language::Rust
}

/// A TS/JS/Python call whose receiver is itself a call, encoded
/// `<inner>().<method>` (#1683): nothing proves what the inner call returns.
fn is_call_result_chain(reference: &RefView) -> bool {
    reference.reference_kind == EdgeKind::Calls
        && matches!(
            reference.language,
            Language::TypeScript
                | Language::Tsx
                | Language::JavaScript
                | Language::Jsx
                | Language::Python
        )
        && reference.reference_name.contains("().")
}

/// A retained untyped TS/JS member chain — `holder.values.get`, three or more
/// plain segments not rooted at `this`/`window` (upstream v1.6.1
/// `isUnresolvedJsMemberCall`, #1862). It is call-site evidence, not
/// permission to infer a property type: only a framework resolver may bind it.
pub(crate) fn is_unresolved_js_member_call(reference: &RefView) -> bool {
    fn is_segment(segment: &str) -> bool {
        let mut chars = segment.chars();
        chars
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || matches!(ch, '_' | '$'))
            && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$'))
    }
    let name = reference.reference_name.as_str();
    reference.reference_kind == EdgeKind::Calls
        && matches!(
            reference.language,
            Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
        )
        && !name.starts_with("this.")
        && !name.starts_with("window.")
        && name.split('.').count() >= 3
        && name.split('.').all(is_segment)
}

/// The extractor's chained-receiver encoding `<inner>().<method>`
/// (`CHAIN_SHAPE`, `index.ts:44`).
fn has_chain_shape(name: &str) -> bool {
    let Some(suffix_start) = name.rfind("().") else {
        return false;
    };
    let inner = &name[..suffix_start];
    let method = &name[suffix_start + 3..];
    !inner.is_empty()
        && !method.is_empty()
        && method.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// Whether a constructor signature names `initializer_list` as a whole word.
fn mentions_initializer_list(signature: &str) -> bool {
    let bytes = signature.as_bytes();
    signature
        .match_indices("initializer_list")
        .any(|(start, word)| {
            let end = start + word.len();
            (start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
                && bytes
                    .get(end)
                    .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'_'))
        })
}

/// Whether the FIRST parameter of a constructor signature (`(a, b)` or a
/// prototype's `(a, b);`) names `initializer_list`.
fn first_parameter_mentions_initializer_list(signature: &str) -> bool {
    let Some(open) = signature.find('(') else {
        return false;
    };
    let mut depth = 0usize;
    for (offset, byte) in signature[open + 1..].bytes().enumerate() {
        match byte {
            b'(' | b'<' | b'[' | b'{' => depth += 1,
            b')' if depth == 0 => {
                return mentions_initializer_list(&signature[open + 1..open + 1 + offset]);
            }
            b',' if depth == 0 => {
                return mentions_initializer_list(&signature[open + 1..open + 1 + offset]);
            }
            b')' | b'>' | b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// Whether the C++ construction `reference` anchors is `T x(<literal>, …)`:
/// the anchor is the `(` of the initializer, its balanced argument text holds
/// no `{` (a braced list, or a lambda body, could be or build an
/// initializer_list), and the first argument is a literal — numeric,
/// character, string, `true`, `false` or `nullptr`. Such an argument can never
/// be, or convert to, a `std::initializer_list`.
fn paren_construction_from_a_literal(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    static LITERAL: OnceLock<Regex> = OnceLock::new();
    let literal = LITERAL.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:true|false|nullptr",
            r"|[-+]?(?:0[xX][0-9a-fA-F']+|0[bB][01']+",
            r"|[0-9][0-9']*(?:\.[0-9']*)?(?:[eE][-+]?[0-9']+)?",
            r"|\.[0-9][0-9']*(?:[eE][-+]?[0-9']+)?)[uUlLfFzZ]*",
            r#"|(?:u8|u|U|L)?'(?:\\.|[^'\\])+'"#,
            r#"|(?:u8|u|U|L)?"(?:\\.|[^"\\])*")$"#,
        ))
        .expect("C++ literal pattern")
    });
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let (Some(line), Ok(column)) = (
        usize::try_from(reference.line)
            .ok()
            .and_then(|line| line.checked_sub(1)),
        usize::try_from(reference.column),
    ) else {
        return false;
    };
    let Some(start) = facts.lines().raw_line_start(line) else {
        return false;
    };
    let source = facts.source();
    let Some(text) = source.get(start + column..) else {
        return false;
    };
    let Some(arguments) = cpp_paren_arguments(text) else {
        return false;
    };
    literal.is_match(first_cpp_argument(arguments).trim())
}

/// The text inside the balanced `( … )` that `text` opens, or `None` when it
/// does not open one, never closes, or holds a `{` outside quotes and
/// comments.
fn cpp_paren_arguments(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'(') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => i = skip_cpp_quoted(bytes, i, b'"'),
            // A digit separator (`1'000`) follows a word character.
            b'\'' if i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') => {
                i = skip_cpp_quoted(bytes, i, b'\'');
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = text[i..].find('\n').map_or(bytes.len(), |end| i + end);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = text[i + 2..].find("*/").map(|end| i + 2 + end + 2)?;
            }
            b'{' => return None,
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return text.get(1..i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// The index just past the literal quoted by `quote` that opens at `start`.
fn skip_cpp_quoted(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != quote {
        i += if bytes[i] == b'\\' { 2 } else { 1 };
    }
    i + 1
}

/// The first comma-separated argument of an argument list's inner text.
fn first_cpp_argument(arguments: &str) -> &str {
    let bytes = arguments.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i = skip_cpp_quoted(bytes, i, b'"');
                continue;
            }
            b'\'' if i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') => {
                i = skip_cpp_quoted(bytes, i, b'\'');
                continue;
            }
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => return &arguments[..i],
            _ => {}
        }
        i += 1;
    }
    arguments
}

fn cpp_type_spelling_matches(spelled: &str, qualified: &str) -> bool {
    if spelled.contains("::") {
        qualified == spelled
            || qualified
                .strip_suffix(spelled)
                .is_some_and(|prefix| prefix.ends_with("::"))
    } else {
        qualified.rsplit("::").next() == Some(spelled)
    }
}

/// Pick one C++ type owner without using file proximity as namespace proof.
/// An unqualified spelling may be resolved by the caller's lexical qualified
/// scope (longest segment-aligned prefix), or by `lexical_scope` when the
/// spelling was written somewhere else (an alias's own scope), otherwise the
/// project must contain exactly one matching owner. Equal-best candidates
/// remain unresolved.
fn unique_cpp_type_owner(
    mut candidates: Vec<Arc<Node>>,
    lexical_scope: Option<&str>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    candidates.sort_by(|left, right| left.id.cmp(&right.id));
    candidates.dedup_by(|left, right| left.id == right.id);
    if candidates.len() == 1 {
        return candidates.pop();
    }
    let from;
    let caller_scope = match lexical_scope {
        Some(scope) => scope,
        None => {
            from = context.get_node_by_id_shared(&reference.from_node_id)?;
            from.qualified_name
                .rsplit_once("::")
                .map_or("", |(scope, _)| scope)
        }
    };
    let mut scoped = candidates
        .into_iter()
        .filter_map(|candidate| {
            let owner_scope = candidate
                .qualified_name
                .rsplit_once("::")
                .map_or("", |(scope, _)| scope);
            let in_scope = owner_scope.is_empty()
                || caller_scope == owner_scope
                || caller_scope
                    .strip_prefix(owner_scope)
                    .is_some_and(|tail| tail.starts_with("::"));
            let depth = if owner_scope.is_empty() {
                0
            } else {
                owner_scope.split("::").count()
            };
            in_scope.then_some((depth, candidate))
        })
        .collect::<Vec<_>>();
    let best_depth = scoped.iter().map(|(depth, _)| *depth).max()?;
    scoped.retain(|(depth, _)| *depth == best_depth);
    (scoped.len() == 1).then(|| scoped.pop().expect("one scoped owner").1)
}

/// Node-count threshold at/above which batched resolution switches from the
/// whole-graph [`SnapshotResolutionContext`] + rayon path to the memory-bounded
/// STREAMING FALLBACK (a per-batch [`StoreResolutionContext`](crate::context::StoreResolutionContext)
/// over the live store, resolved serially) — the applicable Rust port of upstream
/// #1212's whole-graph-snapshot OOM fix. The default is set VERY HIGH (1M nodes) so
/// normal projects ALWAYS keep the unchanged snapshot path (byte-identical output,
/// every golden fixture exercises it); the streaming fallback only engages at
/// kernel-scale graphs (upstream's failure was 2.05M nodes). Override for tests via
/// [`resolve_streaming_threshold`].
const RESOLVE_STREAMING_NODE_THRESHOLD: usize = 1_000_000;

/// Env override for [`RESOLVE_STREAMING_NODE_THRESHOLD`]
/// (`CODEGRAPH_RESOLVE_STREAMING_THRESHOLD`). A value of `0` forces the streaming
/// fallback on any non-empty graph, letting the dual-path equivalence test exercise
/// it on a tiny fixture. Empty / non-numeric falls back to the default, so production
/// behavior is unchanged unless the operator explicitly sets it.
fn resolve_streaming_threshold() -> usize {
    match std::env::var("CODEGRAPH_RESOLVE_STREAMING_THRESHOLD") {
        Ok(raw) if !raw.is_empty() => raw
            .parse::<usize>()
            .unwrap_or(RESOLVE_STREAMING_NODE_THRESHOLD),
        _ => RESOLVE_STREAMING_NODE_THRESHOLD,
    }
}

/// Test-visible telemetry from a single batched-resolution run: how many batches
/// the rowid cursor iterated, whether the STREAMING FALLBACK path was taken, and
/// how many times the WAL valve TRUNCATE-folded DURING the resolution-batch write
/// loop (attributing the checkpoint to the resolution tail specifically, not
/// spill-replay/finalization). Returned by
/// [`ReferenceResolver::resolve_and_persist_batched_inner`]; the public wrappers
/// discard it, so it changes no production behavior.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BatchedRunTelemetry {
    pub batches: usize,
    pub streaming: bool,
    pub wal_checkpoints: usize,
}

/// Read-only lifecycle events from the batched resolver. Observers cannot alter
/// the selected mode, batch size, ordering, or resolution result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionObservation {
    Setup {
        node_count: u64,
        reference_count: u64,
        streaming: bool,
        batch_size: usize,
    },
    BatchComplete {
        batch: usize,
        processed: u64,
        total: u64,
    },
    /// Where the run spent its time, sent once after the last pass.
    Timings(ResolutionTimings),
}

/// Where one batched-resolution run spent its time (W9-00a): each part summed
/// over the batches. Measuring is a few clock reads per batch, so it is always
/// on; the CLI prints it under `CODEGRAPH_PHASE_TIMINGS=1`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResolutionTimings {
    /// Arming the incomplete-resolution marker, warming the caches, and
    /// counting the references and nodes.
    pub setup: Duration,
    /// Reading each batch of unresolved references.
    pub read: Duration,
    /// Building each batch's resolution context: the node snapshot and the
    /// inheritance adjacency on the first batch, the adjacency's copy on each.
    pub snapshot: Duration,
    /// Resolving the batch's references. On the snapshot path, the first
    /// batch's resolution and then the wait for each next batch's, which
    /// runs while the batch before it is written (table 9.1 row 2).
    pub resolve: Duration,
    /// Turning the resolved references into edges, and on the snapshot path
    /// folding the new inheritance edges into the adjacency.
    pub create_edges: Duration,
    /// Inserting the edges.
    pub insert_edges: Duration,
    /// Moving the resolved rows from `unresolved_refs` to `resolved_refs`.
    pub move_refs: Duration,
    /// The WAL valve: its size check, and its fold when the WAL is over it.
    pub wal_fold: Duration,
    /// The #750 conformance pass after the batches.
    pub conformance: Duration,
    /// The #808 deferred `this`-member pass after the batches.
    pub this_members: Duration,
    /// The batches the run read, as [`BatchedRunTelemetry::batches`] counts.
    pub batches: usize,
}

impl ResolutionTimings {
    /// Every part by its name, in the order the run reaches them.
    pub fn parts(&self) -> [(&'static str, Duration); 10] {
        [
            ("setup", self.setup),
            ("read", self.read),
            ("snapshot", self.snapshot),
            ("resolve", self.resolve),
            ("create_edges", self.create_edges),
            ("insert_edges", self.insert_edges),
            ("move_refs", self.move_refs),
            ("wal_fold", self.wal_fold),
            ("conformance", self.conformance),
            ("this_members", self.this_members),
        ]
    }
}

/// What the detected resolvers' cross-file passes want changed in a store
/// ([`ReferenceResolver::plan_cross_file_nodes`]).
#[derive(Debug, Default)]
pub struct CrossFilePlan {
    /// The owned nodes no pass wants, or wants changed: deleted.
    remove: Vec<String>,
    /// The wanted nodes the store lacks, the removed ones put back included.
    insert: Vec<Node>,
    /// The references of `insert`, pending.
    insert_refs: Vec<UnresolvedRef>,
    /// Every wanted node's references, by the node's file.
    refs_by_file: BTreeMap<String, Vec<UnresolvedRef>>,
}

impl CrossFilePlan {
    /// Whether applying the plan changes the store.
    pub fn changes_store(&self) -> bool {
        !self.remove.is_empty() || !self.insert.is_empty()
    }

    /// The references of every node the passes want in `file_path`, removed
    /// and put back or kept: what a re-extraction of the file merges in, as
    /// no single file's extraction makes them.
    pub fn refs_of_file(&self, file_path: &str) -> &[UnresolvedRef] {
        self.refs_by_file
            .get(file_path)
            .map_or(&[][..], Vec::as_slice)
    }
}

/// What [`ReferenceResolver::apply_cross_file_plan`] moved.
#[derive(Debug, Default)]
pub struct CrossFileApplied {
    /// The reference sites of the edges into the removed nodes, with their
    /// sources' files, read before the nodes went.
    pub incoming: Vec<FileReferenceSite>,
    /// The sites of the references the inserted nodes make.
    pub inserted_sites: BTreeSet<ReferenceSite>,
}

/// Whether two nodes are the same but for when they were made.
fn same_cross_file_node(old: &Node, new: &Node) -> bool {
    let mut probe = new.clone();
    probe.updated_at = old.updated_at;
    probe == *old
}

/// Whether two lists hold the same references, as multisets, row ids and
/// candidate lists aside.
fn same_references(left: &[UnresolvedRef], right: &[UnresolvedRef]) -> bool {
    let key = |reference: &UnresolvedRef| {
        (
            reference.from_node_id.clone(),
            reference.reference_name.clone(),
            reference.reference_kind.as_str(),
            reference.line,
            reference.col,
            reference.file_path.clone(),
            reference.language.as_str(),
            reference.is_function_ref,
            reference.reference_subkind.map(|subkind| subkind.as_str()),
        )
    };
    let mut left: Vec<_> = left.iter().map(key).collect();
    let mut right: Vec<_> = right.iter().map(key).collect();
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

/// Read-only aggregate from the detected framework resolvers' per-file extract
/// passes. Callers may select its refs before persistence; the normal full-file
/// path persists `nodes` first and then `unresolved_references`.
#[derive(Debug, Default)]
pub struct FrameworkExtractionCollection {
    pub nodes: Vec<Node>,
    pub unresolved_references: Vec<UnresolvedRef>,
}

/// JS/TS built-in identifiers (`JS_BUILT_INS`, `index.ts:67-73`).
pub(crate) fn js_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "console",
            "window",
            "document",
            "global",
            "process",
            "Promise",
            "Array",
            "Object",
            "String",
            "Number",
            "Boolean",
            "Date",
            "Math",
            "JSON",
            "RegExp",
            "Error",
            "Map",
            "Set",
            "setTimeout",
            "setInterval",
            "clearTimeout",
            "clearInterval",
            "fetch",
            "require",
            "module",
            "exports",
            "__dirname",
            "__filename",
        ]
        .into_iter()
        .collect()
    })
}

/// Languages that see the JS built-ins (upstream `isBuiltInOrExternal`'s
/// `isJsTs`): the script languages, ArkTS and, since #2128, Vue, Svelte and
/// Astro components.
fn has_js_built_ins(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::JavaScript
            | Language::Tsx
            | Language::Jsx
            | Language::ArkTs
            | Language::Vue
            | Language::Svelte
            | Language::Astro
    )
}

/// Does the file import its own binding of a JS built-in's name
/// (`import Map from './Map.svelte'`)? Then the reference is that import,
/// not the built-in (upstream #2128).
fn imports_its_own_built_in(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    has_js_built_ins(reference.language)
        && js_built_ins().contains(reference.reference_name.as_str())
        && context
            .get_import_mappings(&reference.file_path, reference.language)
            .iter()
            .any(|mapping| mapping.local_name == reference.reference_name)
}

/// Whether a dotted Go reference whose first segment is named like a
/// standard-library package (`go_stdlib_packages`) is no reference into that
/// package where it is written: an import of a project package of the name
/// (harbor's `errors.New(…)` through its `lib/errors`, upstream `16f2d357`),
/// or a local bound from a type assertion of a type the project can tell,
/// named like one (grpc-go's `parser.ParseConfig(…)` after `parser, ok :=
/// b.(balancer.ConfigParser)`; upstream #2478).
fn go_stdlib_named_ref_reaches_the_project(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.language != Language::Go {
        return false;
    }
    let Some((pkg, _)) = reference.reference_name.split_once('.') else {
        return false;
    };
    if pkg.is_empty() || !go_stdlib_packages().contains(pkg) {
        return false;
    }
    // What the file imports decides before the name does: a project package
    // may be called `errors`, `log` or `types` too. A qualifier the file
    // imports, by its last path segment, the name goimports assumes for an
    // unaliased import, or an alias, from a package of one of the project's
    // own modules is a project package (upstream `16f2d357`).
    if context
        .get_import_mappings(&reference.file_path, Language::Go)
        .iter()
        .any(|import| {
            import.local_name == pkg
                && crate::go_packages::go_import_package_dir(
                    &import.source,
                    Some(&reference.file_path),
                    context,
                )
                .is_some()
        })
    {
        return true;
    }
    // Nor a call on any other parameter or local of the name that can hold
    // one of the project's values: gin's `context.AbortWithError(…)` in
    // `func(context *Context)` (upstream #2489).
    crate::go_packages::is_go_asserted_local(pkg, reference, context)
        || crate::go_packages::is_go_project_local_call(reference, context)
}

/// Whether `name` is one of [`go_stdlib_packages`]: a dotted Go reference
/// through it is taken for a call into that package unless the name is a
/// parameter or local where the call is written.
pub(crate) fn is_go_stdlib_package(name: &str) -> bool {
    go_stdlib_packages().contains(name)
}

/// React hooks from React itself (`REACT_HOOKS`, `index.ts:75-78`).
fn react_hooks() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "useState",
            "useEffect",
            "useContext",
            "useReducer",
            "useCallback",
            "useMemo",
            "useRef",
            "useLayoutEffect",
            "useImperativeHandle",
            "useDebugValue",
        ]
        .into_iter()
        .collect()
    })
}

/// Python built-ins (`PYTHON_BUILT_INS`, `index.ts:80-84`).
fn python_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "print",
            "len",
            "range",
            "str",
            "int",
            "float",
            "list",
            "dict",
            "set",
            "tuple",
            "open",
            "input",
            "type",
            "isinstance",
            "hasattr",
            "getattr",
            "setattr",
            "super",
            "self",
            "cls",
            "None",
            "True",
            "False",
        ]
        .into_iter()
        .collect()
    })
}

/// Python built-in types (`PYTHON_BUILT_IN_TYPES`, `index.ts:86-89`).
fn python_built_in_types() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "list",
            "dict",
            "set",
            "tuple",
            "str",
            "int",
            "float",
            "bool",
            "bytes",
            "bytearray",
            "frozenset",
            "object",
            "super",
        ]
        .into_iter()
        .collect()
    })
}

/// Python built-in methods (`PYTHON_BUILT_IN_METHODS`, `index.ts:91-99`).
fn python_built_in_methods() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "append",
            "extend",
            "insert",
            "remove",
            "pop",
            "clear",
            "sort",
            "reverse",
            "copy",
            "update",
            "keys",
            "values",
            "items",
            "get",
            "add",
            "discard",
            "union",
            "intersection",
            "difference",
            "split",
            "join",
            "strip",
            "lstrip",
            "rstrip",
            "replace",
            "lower",
            "upper",
            "startswith",
            "endswith",
            "find",
            "index",
            "count",
            "encode",
            "decode",
            "format",
            "isdigit",
            "isalpha",
            "isalnum",
            "read",
            "write",
            "readline",
            "readlines",
            "close",
            "flush",
            "seek",
        ]
        .into_iter()
        .collect()
    })
}

/// Go standard-library packages (`GO_STDLIB_PACKAGES`, `index.ts:101-113`).
fn go_stdlib_packages() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "fmt",
            "os",
            "io",
            "net",
            "http",
            "log",
            "math",
            "sort",
            "sync",
            "time",
            "path",
            "bytes",
            "strings",
            "strconv",
            "errors",
            "context",
            "json",
            "xml",
            "csv",
            "html",
            "template",
            "regexp",
            "reflect",
            "runtime",
            "testing",
            "flag",
            "bufio",
            "crypto",
            "encoding",
            "filepath",
            "hash",
            "mime",
            "rand",
            "signal",
            "sql",
            "syscall",
            "unicode",
            "unsafe",
            "atomic",
            "binary",
            "debug",
            "exec",
            "heap",
            "ring",
            "scanner",
            "tar",
            "zip",
            "gzip",
            "zlib",
            "tls",
            "url",
            "user",
            "pprof",
            "trace",
            "ast",
            "build",
            "parser",
            "printer",
            "token",
            "types",
            "cgo",
            "plugin",
            "race",
            "ioutil",
            "utilruntime",
            "utilwait",
            "utilnet",
        ]
        .into_iter()
        .collect()
    })
}

/// Go built-ins (`GO_BUILT_INS`, `index.ts:115-123`).
fn go_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "make",
            "new",
            "len",
            "cap",
            "append",
            "copy",
            "delete",
            "close",
            "panic",
            "recover",
            "print",
            "println",
            "complex",
            "real",
            "imag",
            "error",
            "nil",
            "true",
            "false",
            "iota",
            "int",
            "int8",
            "int16",
            "int32",
            "int64",
            "uint",
            "uint8",
            "uint16",
            "uint32",
            "uint64",
            "uintptr",
            "float32",
            "float64",
            "complex64",
            "complex128",
            "string",
            "bool",
            "byte",
            "rune",
            "any",
        ]
        .into_iter()
        .collect()
    })
}

/// Pascal/Delphi standard-unit prefixes (`PASCAL_UNIT_PREFIXES`, `index.ts:125-129`).
const PASCAL_UNIT_PREFIXES: [&str; 14] = [
    "System.",
    "Winapi.",
    "Vcl.",
    "Fmx.",
    "Data.",
    "Datasnap.",
    "Soap.",
    "Xml.",
    "Web.",
    "REST.",
    "FireDAC.",
    "IBX.",
    "IdHTTP",
    "IdTCP",
];

/// Pascal/Delphi built-ins (`PASCAL_BUILT_INS`, `index.ts:131-149`).
fn pascal_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "System",
            "SysUtils",
            "Classes",
            "Types",
            "Variants",
            "StrUtils",
            "Math",
            "DateUtils",
            "IOUtils",
            "Generics.Collections",
            "Generics.Defaults",
            "Rtti",
            "TypInfo",
            "SyncObjs",
            "RegularExpressions",
            "SysInit",
            "Windows",
            "Messages",
            "Graphics",
            "Controls",
            "Forms",
            "Dialogs",
            "StdCtrls",
            "ExtCtrls",
            "ComCtrls",
            "Menus",
            "ActnList",
            "WriteLn",
            "Write",
            "ReadLn",
            "Read",
            "Inc",
            "Dec",
            "Ord",
            "Chr",
            "Length",
            "SetLength",
            "High",
            "Low",
            "Assigned",
            "FreeAndNil",
            "Format",
            "IntToStr",
            "StrToInt",
            "FloatToStr",
            "StrToFloat",
            "Trim",
            "UpperCase",
            "LowerCase",
            "Pos",
            "Copy",
            "Delete",
            "Insert",
            "Now",
            "Date",
            "Time",
            "DateToStr",
            "StrToDate",
            "Raise",
            "Exit",
            "Break",
            "Continue",
            "Abort",
            "True",
            "False",
            "nil",
            "Self",
            "Result",
            "Create",
            "Destroy",
            "Free",
            "TObject",
            "TComponent",
            "TPersistent",
            "TInterfacedObject",
            "TList",
            "TStringList",
            "TStrings",
            "TStream",
            "TMemoryStream",
            "TFileStream",
            "Exception",
            "EAbort",
            "EConvertError",
            "EAccessViolation",
            "IInterface",
            "IUnknown",
        ]
        .into_iter()
        .collect()
    })
}

/// C standard-library symbols (`C_BUILT_INS`, `index.ts:151-181`).
fn c_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "printf",
            "fprintf",
            "sprintf",
            "snprintf",
            "scanf",
            "fscanf",
            "sscanf",
            "malloc",
            "calloc",
            "realloc",
            "free",
            "memcpy",
            "memmove",
            "memset",
            "memcmp",
            "memchr",
            "strlen",
            "strcpy",
            "strncpy",
            "strcat",
            "strncat",
            "strcmp",
            "strncmp",
            "strstr",
            "strchr",
            "strrchr",
            "strtok",
            "strdup",
            "fopen",
            "fclose",
            "fread",
            "fwrite",
            "fgets",
            "fputs",
            "fputc",
            "fgetc",
            "feof",
            "ferror",
            "fflush",
            "fseek",
            "ftell",
            "rewind",
            "exit",
            "abort",
            "atexit",
            "atoi",
            "atol",
            "atof",
            "strtol",
            "strtoul",
            "strtod",
            "qsort",
            "bsearch",
            "abs",
            "labs",
            "rand",
            "srand",
            "sin",
            "cos",
            "tan",
            "sqrt",
            "pow",
            "log",
            "log10",
            "exp",
            "ceil",
            "floor",
            "fabs",
            "time",
            "clock",
            "difftime",
            "mktime",
            "localtime",
            "gmtime",
            "strftime",
            "asctime",
            "assert",
            "errno",
            "perror",
            "remove",
            "rename",
            "tmpfile",
            "tmpnam",
            "getenv",
            "system",
            "signal",
            "raise",
            "setjmp",
            "longjmp",
            "va_start",
            "va_end",
            "va_arg",
            "va_copy",
            "NULL",
            "EOF",
            "BUFSIZ",
            "FILENAME_MAX",
            "RAND_MAX",
            "EXIT_SUCCESS",
            "EXIT_FAILURE",
            "size_t",
            "ptrdiff_t",
            "wchar_t",
            "intptr_t",
            "uintptr_t",
            "int8_t",
            "int16_t",
            "int32_t",
            "int64_t",
            "uint8_t",
            "uint16_t",
            "uint32_t",
            "uint64_t",
            "FILE",
            "stat",
            "lstat",
            "fstat",
            "open",
            "close",
            "read",
            "write",
            "pipe",
            "fork",
            "exec",
            "waitpid",
            "getpid",
            "getppid",
            "kill",
            "sleep",
            "usleep",
            "pthread_create",
            "pthread_join",
            "pthread_mutex_lock",
            "pthread_mutex_unlock",
            "dlopen",
            "dlsym",
            "dlclose",
        ]
        .into_iter()
        .collect()
    })
}

/// C++ built-ins (`CPP_BUILT_INS`, `index.ts:183-192`).
fn cpp_built_ins() -> &'static BTreeSet<&'static str> {
    static SET: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "cout",
            "cin",
            "cerr",
            "clog",
            "endl",
            "flush",
            "ws",
            "std",
            "nullptr",
            "true",
            "false",
            "this",
            "sizeof",
            "alignof",
            "typeid",
            "static_cast",
            "dynamic_cast",
            "reinterpret_cast",
            "const_cast",
            "make_unique",
            "make_shared",
            "make_pair",
            "move",
            "forward",
            "swap",
        ]
        .into_iter()
        .collect()
    })
}

fn c_family_static_function_is_file_local(
    target: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let translation_unit = [".c", ".cc", ".cpp", ".cxx", ".c++", ".m", ".mm"]
        .iter()
        .any(|extension| target.file_path.to_ascii_lowercase().ends_with(extension));
    if !matches!(
        target.language,
        Language::C | Language::Cpp | Language::ObjC
    ) || target.kind != NodeKind::Function
        || target.file_path == reference.file_path
        || !translation_unit
    {
        return false;
    }
    let Some(facts) = context.source_facts(&target.file_path) else {
        return false;
    };
    facts.node_decision("c_static", &target.id, |facts| {
        let line_count = facts.line_count();
        if line_count == 0 {
            return false;
        }
        // A tree-sitter `function_definition` starts at its storage/type
        // specifier. Inspect only this definition's bounded header (never the
        // preceding line, which may be a different one-line static function).
        let line = (target.start_line.max(1) - 1) as usize;
        let end = (line + 16).min(line_count);
        if line >= end {
            return false;
        }
        let head = facts.join_lines(line, end, "\n");
        let head = head.split_once('{').map_or(head.as_str(), |(head, _)| head);
        let head = strip_comments_for_regex(head, CommentLang::Java);
        static STATIC_RE: OnceLock<Regex> = OnceLock::new();
        STATIC_RE
            .get_or_init(|| Regex::new(r"(?:^|[\s;}])static(?:\s|$)").expect("C static regex"))
            .is_match(&head)
    })
}

/// The one inheritance-eligible node a TypeScript value shares its name and
/// file with (`sameNamedTypeOfValue`, upstream #2055).
fn same_named_type_of_value(value: &Node, context: &dyn ResolutionContext) -> Option<Arc<Node>> {
    if !matches!(value.kind, NodeKind::Constant | NodeKind::Variable)
        || !matches!(value.language, Language::TypeScript | Language::Tsx)
    {
        return None;
    }
    let types: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(&value.file_path)
        .into_iter()
        .filter(|node| {
            node.name == value.name
                && crate::types::node_is_eligible_target(EdgeKind::Implements, node)
        })
        .collect();
    let [type_node] = types.as_slice() else {
        return None;
    };
    Some(Arc::clone(type_node))
}

fn rust_module_dir(file_path: &str) -> String {
    let normalized = file_path.replace('\\', "/");
    let dir = crate::pathutil::dirname(&normalized);
    let base = crate::pathutil::basename(&normalized);
    if matches!(base, "lib.rs" | "main.rs" | "mod.rs") {
        dir
    } else {
        let stem = base.strip_suffix(".rs").unwrap_or(base);
        if dir.is_empty() {
            stem.to_string()
        } else {
            format!("{dir}/{stem}")
        }
    }
}

fn rust_method_is_trait_visible(target: &Node, context: &dyn ResolutionContext) -> bool {
    if target.kind != NodeKind::Method {
        return false;
    }
    // A trait's own (default) method is as visible as the trait itself.
    if let Some((owner, _)) = target.qualified_name.rsplit_once("::")
        && context
            .get_nodes_by_name_shared(owner.rsplit("::").next().unwrap_or(owner))
            .iter()
            .any(|node| {
                node.language == Language::Rust
                    && node.kind == NodeKind::Trait
                    && node.qualified_name == owner
            })
    {
        return true;
    }
    let Some(facts) = context.source_facts(&target.file_path) else {
        return false;
    };
    facts.node_decision("rust_trait_impl", &target.id, |facts| {
        rust_method_is_in_trait_impl(facts, target.start_line)
    })
}

/// Whether the method starting at 1-based `start_line` sits in an
/// `impl Trait for Type` block (`isRustTraitImplMethod`, upstream v1.6.1):
/// read upward to the nearest `impl` header; a top-level item line above the
/// method means it was not inside an impl at all.
fn rust_method_is_in_trait_impl(facts: &SourceFacts, start_line: i64) -> bool {
    static IMPL_HEADER: OnceLock<Regex> = OnceLock::new();
    static TOP_LEVEL_ITEM: OnceLock<Regex> = OnceLock::new();
    static FOR_CLAUSE: OnceLock<Regex> = OnceLock::new();
    let impl_header = IMPL_HEADER.get_or_init(|| {
        Regex::new(r"^\s*(pub(\([^)]*\))?\s+)?(unsafe\s+)?impl(?-u:\b)").expect("Rust impl header")
    });
    let top_level_item = TOP_LEVEL_ITEM.get_or_init(|| {
        Regex::new(r"^(pub(\([^)]*\))?\s+)?(fn|struct|enum|mod|trait|const|static|type)(?-u:\b)")
            .expect("Rust top-level item")
    });
    let for_clause =
        FOR_CLAUSE.get_or_init(|| Regex::new(r"\sfor\s").expect("Rust impl for clause"));
    let Some(mut index) = usize::try_from(start_line)
        .ok()
        .and_then(|line| line.checked_sub(2))
    else {
        return false;
    };
    loop {
        let line = facts.raw_line(index).unwrap_or("");
        if impl_header.is_match(line) {
            let code = line.split_once("//").map_or(line, |(code, _)| code);
            return for_clause.is_match(code);
        }
        if top_level_item.is_match(line) {
            return false;
        }
        let Some(previous) = index.checked_sub(1) else {
            return false;
        };
        index = previous;
    }
}

/// A minified or bundled script, by name (`jquery.min.js`, `underscore-min.js`)
/// or by its text (upstream #2204 `isMinifiedScript`, judged once per file and
/// pass).
pub(crate) fn is_minified_script(file_path: &str, context: &dyn ResolutionContext) -> bool {
    if !codegraph_core::generated_header::is_minifiable_script(file_path) {
        return false;
    }
    let lower = file_path.to_ascii_lowercase();
    if [".min.js", "-min.js", ".min.mjs", "-min.mjs"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }
    context.source_facts(file_path).is_some_and(|facts| {
        facts.minified_script(|source| {
            codegraph_core::generated_header::is_minified_content(file_path, source)
        })
    })
}

/// `reference` named without the `\` of a PHP call to a function in the
/// global namespace (`\helper()`), or `None` for any other reference.
fn php_rooted_function_call(reference: &RefView) -> Option<RefView> {
    let name = reference.reference_name.strip_prefix('\\')?;
    (reference.language == Language::Php
        && reference.reference_kind == EdgeKind::Calls
        && !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then(|| RefView {
        reference_name: name.to_string(),
        ..reference.clone()
    })
}

pub(crate) fn target_is_visible_across_files(
    target: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    // Go's `context.Context`, `http.Handler`: written through a package from
    // outside the project, so nothing in it, not even the same file's method
    // `Stream.Context` (upstream #2233); through one of the project's
    // packages, only that package's symbol: a `job.OPCommand` result type is
    // not the method `Context.OPCommand` beside it (upstream #2322).
    if target.language == Language::Go
        && reference.language == Language::Go
        && (crate::go_packages::is_go_external_qualified(reference, context)
            || !crate::go_packages::is_in_go_qualifier_package(target, reference, context))
    {
        return false;
    }
    if target.file_path == reference.file_path {
        return true;
    }
    if c_family_static_function_is_file_local(target, reference, context) {
        return false;
    }
    // A C# type is in reach of the namespaces that can see it, and a nested
    // one only from inside its owner or a type deriving from it (upstream
    // #2216, #2220).
    if crate::csharp_types::is_csharp_bare_type_candidate(target, reference)
        && (!crate::csharp_types::is_csharp_type_visible(target, reference, context)
            || !crate::csharp_types::is_csharp_nested_type_in_scope(target, reference, context))
    {
        return false;
    }
    // An unnamed Dart `extension on X` applies only in its own library, the
    // file and its parts (upstream #2237, #2386): a subclass's bare call in
    // another library is no member of it, though the extension sits `on` its
    // base (#2145). The extractor names it `<anonymous>`, so no name means it.
    if crate::dart_scope::is_dart_unnamed_extension_member(target, context)
        && !crate::dart_libraries::in_same_dart_library(
            &reference.file_path,
            &target.file_path,
            context,
        )
    {
        return false;
    }
    // An R test file runs in an environment of its own (testthat): its
    // top-level `c <- ggplot(…)` is not what the package's 2,843 `c(…)` calls
    // mean, nor another test's. The `helper-*.R` and `setup-*.R` files are
    // sourced for every test, so theirs are shared (upstream #2144).
    if target.language == Language::R
        && matches!(target.kind, NodeKind::Variable | NodeKind::Constant)
        && crate::r_scope::is_r_test_environment(&target.file_path)
    {
        return false;
    }
    // A Lua `local` belongs to its chunk: kong's spec helpers' `local it = it`
    // took busted's `it(…)` in every other spec file. Its module can still
    // hand it out (`return { check = check_phase }`) to a file that names it
    // through a `require` alias (upstream #2143, #2188).
    if crate::lua_scope::is_lua(target.language)
        && crate::name_matcher::is_lua_local(target, context)
    {
        return crate::lua_scope::is_lua_bare_call(reference)
            && crate::lua_scope::lua_alias_target(reference, context)
                .flatten()
                .is_some_and(|aliased| aliased.target_node_id == target.id);
    }
    // A bare PHP class name is its namespace's class, or the one a `use`
    // names (upstream #2235).
    if !crate::php_scope::is_php_class_visible(target, reference, context) {
        return false;
    }
    // A Scala package object's member is in scope in its package and those
    // under it, or through an import: cats.laws' `Eq` is the `cats` package
    // object's alias, not the `algebra` one's (upstream #2230).
    if target.language == Language::Scala
        && reference.language == Language::Scala
        && !crate::scala_scope::is_scala_package_object_member_visible(target, reference, context)
    {
        return false;
    }
    // A Dart `_name` is private to its library, the library file and the
    // files its `part` directives name: another file of the library names
    // it, a file of another library never does (upstream #2832).
    if crate::dart_libraries::is_dart_library_private(target) {
        return reference.language == Language::Dart
            && crate::dart_libraries::dart_private_visible(
                &reference.file_path,
                &target.file_path,
                context,
            );
    }
    if matches!(
        target.language,
        Language::Kotlin
            | Language::Java
            | Language::CSharp
            | Language::Swift
            | Language::Scala
            | Language::Dart
            | Language::Php
    ) && target.visibility.as_deref() == Some("private")
    {
        return false;
    }
    if target.language == Language::Go
        && target
            .name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase())
    {
        return crate::pathutil::dirname(&target.file_path)
            == crate::pathutil::dirname(&reference.file_path);
    }
    if target.language == Language::Rust && target.visibility.as_deref() == Some("private") {
        if rust_method_is_trait_visible(target, context) {
            return true;
        }
        let owner = rust_module_dir(&target.file_path);
        let from = reference.file_path.replace('\\', "/");
        return !owner.is_empty() && from.starts_with(&format!("{owner}/"));
    }
    true
}

/// The reference kinds that wire files and types together, which every
/// persist entry resolves and persists before the rest (upstream #1789
/// `isPrerequisite`): a call resolved after them sees the `extends` and
/// `implements` edges they make, so a receiver typed as a subclass reaches a
/// method its base declares.
const WIRING_KINDS: [EdgeKind; 3] = [EdgeKind::Imports, EdgeKind::Extends, EdgeKind::Implements];

fn is_wiring_reference(reference: &UnresolvedRef) -> bool {
    WIRING_KINDS.contains(&reference.reference_kind)
}

/// `references` split into the wiring ones and the rest, each in its order.
fn wiring_first(references: Vec<UnresolvedRef>) -> [Vec<UnresolvedRef>; 2] {
    let (wiring, rest): (Vec<_>, Vec<_>) = references.into_iter().partition(is_wiring_reference);
    [wiring, rest]
}

/// `into` with `from` folded in, as one pass over both would report.
fn merge_resolution(into: &mut ResolutionResult, from: ResolutionResult) {
    into.stats.total += from.stats.total;
    into.stats.resolved += from.stats.resolved;
    into.stats.unresolved += from.stats.unresolved;
    for (method, count) in from.stats.by_method {
        *into.stats.by_method.entry(method).or_default() += count;
    }
    into.resolved.extend(from.resolved);
    into.unresolved.extend(from.unresolved);
}

fn empty_resolution() -> ResolutionResult {
    ResolutionResult {
        stats: ResolutionStats {
            total: 0,
            resolved: 0,
            unresolved: 0,
            by_method: std::collections::BTreeMap::new(),
        },
        resolved: Vec::new(),
        unresolved: Vec::new(),
    }
}

/// Orchestrates reference resolution using multiple strategies
/// (`ReferenceResolver`, `index.ts:199-1189`).
///
/// The `FrameworkResolver` extension-point list is empty until
/// [`Self::initialize`] runs detection; on a non-framework project it stays
/// empty and the strategy loop is a no-op (matching the upstream with zero detected
/// `FrameworkResolver`s).
pub struct ReferenceResolver {
    project_root: String,
    /// Largest file resolution reads, the project's extraction limit
    /// (`indexing.max_file_size`), handed to every context the resolver builds.
    max_file_size: u64,
    /// The files whose class-head rows the contexts must not read, when the
    /// rows are trusted ([`Self::trust_recorded_class_heads`]).
    recorded_heads_stale: Option<Arc<std::collections::HashSet<String>>>,
    /// The files whose bridge-facts rows the contexts must not read, when
    /// the rows are trusted ([`Self::trust_recorded_bridge_rows`]).
    recorded_bridge_stale: Option<Arc<std::collections::HashSet<String>>>,
    /// The C/C++ namespace tables a sync built from its namespace rows
    /// ([`Self::trust_recorded_namespace_tables`]).
    recorded_namespace_tables: Option<Arc<crate::cpp_namespaces::CppNamespaceTables>>,
    /// Detected `FrameworkResolver` implementations (`frameworks` field,
    /// `index.ts:264`). Empty until [`Self::initialize`] detects react/vue/nestjs.
    framework_resolver_extensions: Vec<Box<dyn FrameworkResolver>>,
    /// Which detected frameworks extract which files (upstream #2129
    /// `frameworksForFile`), set by [`Self::initialize`]; a `Mutex` so its
    /// manifest reads are memoized behind `&self`.
    app_gating: std::sync::Mutex<crate::frameworks::package_deps::AppGating>,
    /// [`crate::frameworks::package_deps::AppGating::digest`] over the
    /// indexed files when [`Self::initialize`] ran; `None` when no detected
    /// framework is gated.
    framework_gating: Option<String>,
    /// Distinct symbol names known to the graph, for the fast pre-filter
    /// (`knownNames`, `index.ts:224`). Populated by `warm_caches`.
    known_names: Option<BTreeSet<String>>,
    /// `known_names` lowercased, built the first time a language whose names
    /// ignore case asks (upstream #2141 `knownLowerNames`).
    known_lower_names: std::sync::OnceLock<BTreeSet<String>>,
    /// Per-file directive summaries and per-root macro timelines for C/C++
    /// translation-unit macro visibility (#1838), filled on demand by the
    /// parallel resolver and cleared with the other resolution caches. Every
    /// entry is a pure function of the files, so evaluation order cannot reach
    /// the output.
    macro_visibility: std::sync::Mutex<crate::c_macro_visibility::MacroVisibility>,
    /// The C/C++ include graph the test-suite rule reads (upstream #2421),
    /// filled on demand and cleared with the other resolution caches.
    cpp_includers: std::sync::Mutex<crate::cpp_includers::CppIncluders>,
    /// Same-owner overload sets by method id (upstream #2212), filled on
    /// demand and cleared with the other resolution caches.
    overload_sets: crate::overloads::OverloadSets,
    /// Declared type and Scala value parameters by declaration id (upstream
    /// #2123), filled on demand and cleared with the other resolution caches.
    type_parameters: std::sync::Mutex<crate::type_parameters::TypeParameterMemos>,
    /// `this.<member>` fn-refs whose member wasn't on the enclosing class
    /// itself — retried in the supertype pass once implements/extends edges
    /// exist (`deferredThisMemberRefs`, index.ts:214 / #808). A `Mutex` (not
    /// `RefCell`) so the resolver is `Sync` for the parallel chunk resolve; it
    /// is only ever pushed from serial code, never inside the `rayon` map.
    deferred_this_member_refs: std::sync::Mutex<Vec<RefView>>,
    /// Chained static-factory/fluent `calls` refs the first pass couldn't
    /// resolve — drained by [`Self::resolve_chained_calls_via_conformance`]
    /// once implements/extends edges exist (`deferredChainRefs`,
    /// index.ts:209 / #750). A `Mutex` for the same `Sync` reason as
    /// `deferred_this_member_refs`; pushed only from serial code.
    deferred_chain_refs: std::sync::Mutex<Vec<RefView>>,
    /// The project's custom Lua module loaders and roots, handed to every
    /// context the resolver builds ([`Self::with_lua_loaders`]).
    lua_loaders: Arc<codegraph_extract::LuaLoaders>,
    /// The pool the batched resolution resolves its chunks in
    /// ([`Self::with_resolution_pool`]); `None` resolves each where it is
    /// called from.
    resolution_pool: Option<Arc<rayon::ThreadPool>>,
    /// How many threads each chunk's parallel resolution saw, in order.
    #[cfg(test)]
    chunk_threads: std::sync::Mutex<Vec<usize>>,
}

impl ReferenceResolver {
    /// Build a resolver for `project_root`. The `FrameworkResolver` list starts
    /// empty; call [`Self::initialize`] to detect react/vue/nestjs before
    /// resolving (`index.ts:258-261`).
    pub fn new(project_root: impl Into<String>) -> Self {
        Self {
            project_root: project_root.into(),
            max_file_size: codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
            recorded_heads_stale: None,
            recorded_bridge_stale: None,
            recorded_namespace_tables: None,
            framework_resolver_extensions: Vec::new(),
            app_gating: std::sync::Mutex::default(),
            framework_gating: None,
            known_names: None,
            known_lower_names: std::sync::OnceLock::new(),
            macro_visibility: std::sync::Mutex::default(),
            cpp_includers: std::sync::Mutex::default(),
            overload_sets: std::sync::Mutex::default(),
            type_parameters: std::sync::Mutex::default(),
            deferred_this_member_refs: std::sync::Mutex::new(Vec::new()),
            deferred_chain_refs: std::sync::Mutex::new(Vec::new()),
            lua_loaders: codegraph_extract::LuaLoaders::empty(),
            resolution_pool: None,
            #[cfg(test)]
            chunk_threads: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Read files up to the addressed project's extraction limit
    /// (`indexing.max_file_size`) instead of the default one, so resolution
    /// never reads a file extraction would skip and never skips one it indexed.
    #[must_use]
    pub fn with_max_file_size(mut self, max_file_size: u64) -> Self {
        self.max_file_size = max_file_size;
        self
    }

    /// Resolve Lua `require`s and loader calls under the addressed project's
    /// custom Lua module settings (`ExtractOptions::lua_loaders`, #1617), in
    /// every context the resolver builds.
    #[must_use]
    pub fn with_lua_loaders(mut self, lua_loaders: Arc<codegraph_extract::LuaLoaders>) -> Self {
        self.lua_loaders = lua_loaders;
        self
    }

    /// Resolve every chunk of the batched resolution in `pool`
    /// ([`Self::resolve_and_persist_batched`]), the chunk resolved beside the
    /// writes of the one before it too. That chunk resolves on a thread of
    /// the resolution's own, which belongs to no pool, so without this its
    /// parallel resolution runs on rayon's global pool even when the caller
    /// runs in a smaller one. A caller that bounds the threads a rebuild uses
    /// hands its pool here. Without a pool each chunk resolves where it is
    /// called from, as before.
    ///
    /// The pool needs at least two threads when the caller itself runs in
    /// it: the caller's worker waits for the resolution's thread, which
    /// installs its chunk in the same pool, so a one-thread pool would wait
    /// forever. `codegraph sync` never rebuilds in a single-thread process.
    #[must_use]
    pub fn with_resolution_pool(mut self, pool: Arc<rayon::ThreadPool>) -> Self {
        self.resolution_pool = Some(pool);
        self
    }

    /// A store-backed resolution context for this resolver's project and file
    /// size limit.
    pub fn store_context<'a>(
        &self,
        store: &'a Store,
    ) -> crate::context::StoreResolutionContext<'a> {
        crate::context::StoreResolutionContext::new(store, &self.project_root)
            .with_max_file_size(self.max_file_size)
            .with_recorded_class_heads(self.recorded_heads_stale.clone())
            .with_recorded_bridge_rows(self.recorded_bridge_stale.clone())
            .with_recorded_namespace_tables(self.recorded_namespace_tables.clone())
            .with_lua_loaders(Arc::clone(&self.lua_loaders))
    }

    /// Read class heads from the store's class-head rows for every file but
    /// `stale` in the contexts this resolver builds (W5-08): a sync whose
    /// rows were current when it began passes the files it changed.
    pub fn trust_recorded_class_heads(&mut self, stale: std::collections::HashSet<String>) {
        self.recorded_heads_stale = Some(Arc::new(stale));
    }

    /// Read the React Native and Expo bridges' facts from the store's
    /// bridge-facts rows for every indexed file but `stale` in the contexts
    /// this resolver builds (W7-21): a sync whose rows were current when it
    /// began passes the files it changed.
    pub fn trust_recorded_bridge_rows(&mut self, stale: std::collections::HashSet<String>) {
        self.recorded_bridge_stale = Some(Arc::new(stale));
    }

    /// Answer the C/C++ namespace tables with `tables` in the contexts this
    /// resolver builds: a sync whose namespace rows were current when it
    /// began builds them from the rows ([`crate::cpp_namespaces::CppNamespaceTables::from_facts`]),
    /// instead of each pass reading every file's text for them.
    pub fn trust_recorded_namespace_tables(
        &mut self,
        tables: crate::cpp_namespaces::CppNamespaceTables,
    ) {
        self.recorded_namespace_tables = Some(Arc::new(tables));
    }

    /// Detect the project's frameworks and populate the resolver's
    /// `FrameworkResolver` list (`initialize`, `index.ts:263-266`). Must run
    /// before `resolve_all` so Strategy-1 dispatch sees the detected resolvers.
    pub fn initialize(&mut self, context: &dyn ResolutionContext) {
        self.install_frameworks(crate::frameworks::detect_frameworks(context), context);
    }

    /// Run `frameworks`, which `context`'s project uses, and decide which of
    /// their extractors run on which files.
    fn install_frameworks(
        &mut self,
        frameworks: Vec<Box<dyn FrameworkResolver>>,
        context: &dyn ResolutionContext,
    ) {
        self.framework_resolver_extensions = frameworks;
        let mut gating = crate::frameworks::package_deps::AppGating::new(
            self.framework_resolver_extensions
                .iter()
                .map(|resolver| (resolver.name(), resolver.app_dependencies())),
            &context.declared_dependencies(),
            self.max_file_size,
        );
        self.framework_gating = gating.digest(
            context.get_all_files_shared().iter().map(String::as_str),
            std::path::Path::new(&self.project_root),
        );
        *self
            .app_gating
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = gating;
    }

    /// Has at least one `FrameworkResolver` been detected?
    pub fn has_framework_resolvers(&self) -> bool {
        !self.framework_resolver_extensions.is_empty()
    }

    /// The names of the detected `FrameworkResolver`s, sorted: what a sync
    /// compares to know when a framework came or went (W5-06).
    pub fn framework_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .framework_resolver_extensions
            .iter()
            .map(|resolver| resolver.name().to_string())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// [`Self::framework_names`], then `gating:` and the digest of which
    /// files the gated frameworks extract when any is gated: the frameworks
    /// row a sync compares, so a manifest edit that moves an app's
    /// frameworks re-extracts every file like a framework that came or went.
    pub fn framework_signature(&self) -> Vec<String> {
        let mut signature = self.framework_names();
        if let Some(digest) = &self.framework_gating {
            signature.push(format!("gating:{digest}"));
        }
        signature
    }

    /// Run each detected resolver's `post_extract` finalization and persist the
    /// returned node updates (`runPostExtract`, `index.ts:276-295`). Idempotent —
    /// safe after every index and every incremental sync. Returns the number of
    /// nodes updated.
    pub fn run_post_extract(&self, store: &mut Store) -> anyhow::Result<usize> {
        let all_updates = self.post_extract_updates(store);
        let updated = all_updates.len();
        if !all_updates.is_empty() {
            store.upsert_nodes(&all_updates)?;
        }
        Ok(updated)
    }

    /// The node updates [`Self::run_post_extract`] persists, read without
    /// writing them, in the order it upserts them: a sync compares them with
    /// the stored nodes before it writes them.
    pub fn post_extract_updates(&self, store: &Store) -> Vec<Node> {
        let context = self.store_context(store);
        let mut all_updates: Vec<Node> = Vec::new();
        for resolver in &self.framework_resolver_extensions {
            if let Some(nodes) = resolver.post_extract(&context) {
                all_updates.extend(nodes);
            }
        }
        all_updates
    }

    /// What the detected resolvers' cross-file passes
    /// ([`crate::framework::FrameworkResolver::cross_file_nodes`]) want
    /// changed in `store`, compared with the nodes each pass owns there
    /// (upstream's `reconcileCrossFileNodes`, W7-09d). Reads the store only;
    /// [`Self::apply_cross_file_plan`] makes the change. A node no pass
    /// wants any more goes, and so does one wanted with another name,
    /// qualified name or set of references, to come back as wanted: upstream
    /// renames it in place and keeps its references, so a consumer's edit
    /// could leave them stale where a fresh index has the new ones.
    /// The files a sync re-resolves whole because the files at `paths` came,
    /// went, or gained or lost their nodes across `max_file_size` (W7-27): a
    /// C or C++ translation unit's include walk takes the first indexed
    /// candidate of each include and reads it, and decides by what it read
    /// whether a call is a macro expansion. The files whose `#include`
    /// spells one of those files' names or stems, with every file including
    /// them; none when the index holds no function-like macro. Sorted.
    pub fn include_walk_dependents(&self, store: &Store, paths: &[String]) -> BTreeSet<String> {
        let context = self.store_context(store);
        crate::cpp_includers::include_walk_dependents(paths, &context)
    }

    /// The files `reference`'s answer is read from through a module it
    /// lazily loads, as every detected framework reads them
    /// ([`FrameworkResolver::lazy_modules`], upstream #2452), sorted: a
    /// sync's route-module lane sends the reference back when one changed
    /// (W7-23a).
    pub fn lazy_modules(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Vec<String> {
        let mut files = BTreeSet::new();
        for resolver in &self.framework_resolver_extensions {
            files.extend(resolver.lazy_modules(reference, context));
        }
        files.into_iter().collect()
    }

    /// Whether `reference` is a JSX tag of a JavaScript file, the one
    /// JavaScript reference React's component rules and its lookup through a
    /// lazy value read (W7-28): a sync asks [`Self::lazy_modules`] of a tag
    /// apart from a reference of the name that is none.
    pub fn is_javascript_tag(&self, reference: &RefView, context: &dyn ResolutionContext) -> bool {
        crate::jsx_tags::is_javascript_tag(reference, context)
    }

    /// The file a route's module path names from `from_file`, read the way
    /// React reads a lazy route's module (`lazyModuleFile`): by the route
    /// file's own extensions, else by TypeScript's (W7-23a).
    pub fn route_module_file(
        &self,
        module_path: &str,
        from_file: &str,
        context: &dyn ResolutionContext,
    ) -> Option<String> {
        crate::frameworks::react::lazy_module_file(module_path, from_file, context)
    }

    /// Whether a detected router binds navigation calls to its routes
    /// (upstream `hasNavigationRouters`, #2425): a sync then compares its
    /// routes before and after its change (W7-23b).
    pub fn has_navigation_routers(&self) -> bool {
        self.framework_resolver_extensions
            .iter()
            .any(|resolver| resolver.navigation().is_some())
    }

    /// The routers whose calls a sync's changes may move, each with the
    /// files whose calls it may answer (upstream `reopenNavigationsFor`'s
    /// plans, #2425, W7-23b's N1). Each route of `changed` scopes its
    /// router's calls ([`crate::framework::NavigationCalls::scope`]). So does
    /// each route of `rewritten_routes` (the routes of the files the sync
    /// re-extracted or removed, before and after) for a router whose table
    /// reads its route files' text, and each file of `rewritten` the table
    /// reads although it holds no route. Every route is scoped through
    /// `context`, the store after the change, the routes before it too.
    pub fn navigation_plan(
        &self,
        changed: &[Node],
        rewritten_routes: &[Node],
        rewritten: &BTreeSet<String>,
        context: &dyn ResolutionContext,
    ) -> crate::navigation::NavigationPlan<'_> {
        let mut routers = Vec::new();
        for resolver in &self.framework_resolver_extensions {
            let Some(navigation) = resolver.navigation() else {
                continue;
            };
            let mut scopes: BTreeSet<String> = BTreeSet::new();
            for route in changed {
                scopes.extend(navigation.scope(route, context).unwrap_or_default());
            }
            if navigation.table_reads_route_files() {
                for route in rewritten_routes {
                    scopes.extend(navigation.scope(route, context).unwrap_or_default());
                }
            }
            for file in rewritten {
                scopes.extend(
                    navigation
                        .scopes_read_from(file, context)
                        .unwrap_or_default(),
                );
            }
            if !scopes.is_empty() {
                routers.push((resolver.as_ref(), scopes.into_iter().collect()));
            }
        }
        crate::navigation::NavigationPlan::new(routers)
    }

    /// The routers that read a call's destination through files other than
    /// the call's, each for every file (W7-23b's N2,
    /// [`crate::framework::NavigationCalls::destinations_read_other_files`]).
    pub fn destination_plan(&self) -> crate::navigation::NavigationPlan<'_> {
        crate::navigation::NavigationPlan::new(
            self.framework_resolver_extensions
                .iter()
                .filter(|resolver| {
                    resolver
                        .navigation()
                        .is_some_and(|navigation| navigation.destinations_read_other_files())
                })
                .map(|resolver| (resolver.as_ref(), vec![String::new()]))
                .collect(),
        )
    }

    pub fn plan_cross_file_nodes(&self, store: &Store) -> anyhow::Result<CrossFilePlan> {
        let mut passes = Vec::new();
        {
            let context = self.store_context(store);
            for resolver in &self.framework_resolver_extensions {
                if let Some(pass) = resolver.cross_file_nodes(&context) {
                    passes.push(pass);
                }
            }
        }
        let mut plan = CrossFilePlan::default();
        for pass in passes {
            let owns = pass.owns;
            let wanted: BTreeMap<String, Node> = pass
                .extraction
                .nodes
                .into_iter()
                .filter(owns)
                .map(|node| (node.id.clone(), node))
                .collect();
            let mut wanted_refs: BTreeMap<String, Vec<UnresolvedRef>> = BTreeMap::new();
            for reference in &pass.extraction.references {
                if wanted.contains_key(&reference.from_node_id) {
                    wanted_refs
                        .entry(reference.from_node_id.clone())
                        .or_default()
                        .push(ref_view_to_unresolved(reference));
                }
            }
            let existing: BTreeMap<String, Node> = store
                .nodes_by_kind(pass.kind)?
                .into_iter()
                .filter(owns)
                .map(|node| (node.id.clone(), node))
                .collect();
            let mut stored: BTreeMap<String, Vec<UnresolvedRef>> = BTreeMap::new();
            let files: BTreeSet<&str> = existing
                .values()
                .map(|node| node.file_path.as_str())
                .collect();
            for file in files {
                for reference in store.stored_refs_of_file(file)? {
                    if existing.contains_key(&reference.from_node_id) {
                        stored
                            .entry(reference.from_node_id.clone())
                            .or_default()
                            .push(reference);
                    }
                }
            }
            let mut removed = std::collections::HashSet::new();
            for (id, old) in &existing {
                let kept = wanted.get(id).is_some_and(|new| {
                    same_cross_file_node(old, new)
                        && same_references(
                            stored.get(id).map_or(&[][..], Vec::as_slice),
                            wanted_refs.get(id).map_or(&[][..], Vec::as_slice),
                        )
                });
                if !kept {
                    removed.insert(id.clone());
                    plan.remove.push(id.clone());
                }
            }
            for (id, node) in wanted {
                let refs = wanted_refs.remove(&id).unwrap_or_default();
                plan.refs_by_file
                    .entry(node.file_path.clone())
                    .or_default()
                    .extend(refs.iter().cloned());
                if !existing.contains_key(&id) || removed.contains(&id) {
                    plan.insert_refs.extend(refs);
                    plan.insert.push(node);
                }
            }
        }
        Ok(plan)
    }

    /// Make `plan`'s change in `store`, in one transaction, and say what it
    /// moved: the reference sites of the edges into the nodes it removed,
    /// read before they went, and the sites of the references it inserted.
    /// With `reopen_incoming`, those incoming sites are put back in
    /// `unresolved_refs` in the same transaction, for a resolution of every
    /// pending reference to rebind; a sync instead re-reads them as an
    /// unchanged dependent's sites.
    pub fn apply_cross_file_plan(
        &self,
        store: &mut Store,
        plan: &CrossFilePlan,
        reopen_incoming: bool,
    ) -> anyhow::Result<CrossFileApplied> {
        if !plan.changes_store() {
            return Ok(CrossFileApplied::default());
        }
        let removed: std::collections::HashSet<&str> =
            plan.remove.iter().map(String::as_str).collect();
        let incoming: Vec<FileReferenceSite> = store
            .reference_sites_of_edges_to_targets(&plan.remove)?
            .into_iter()
            .filter(|affected| {
                affected
                    .site
                    .as_ref()
                    .is_none_or(|site| !removed.contains(site.from_node_id.as_str()))
            })
            .collect();
        let reopen: &[FileReferenceSite] = if reopen_incoming { &incoming } else { &[] };
        store.replace_cross_file_nodes(&plan.remove, &plan.insert, &plan.insert_refs, reopen)?;
        let inserted_sites = plan
            .insert_refs
            .iter()
            .map(|reference| ReferenceSite {
                from_node_id: reference.from_node_id.clone(),
                line: reference.line,
                col: reference.col,
            })
            .collect();
        Ok(CrossFileApplied {
            incoming,
            inserted_sites,
        })
    }

    /// [`Self::plan_cross_file_nodes`] and [`Self::apply_cross_file_plan`]
    /// together, the incoming sites re-opened: what an index, a migration
    /// and the orphan sweep run after [`Self::run_post_extract`], before a
    /// resolution of every pending reference.
    pub fn run_cross_file_nodes(&self, store: &mut Store) -> anyhow::Result<CrossFileApplied> {
        let plan = self.plan_cross_file_nodes(store)?;
        self.apply_cross_file_plan(store, &plan, true)
    }

    /// Run each detected resolver's per-file `extract` over `relative_files`,
    /// persisting the framework nodes then references (`tree-sitter.ts:4796-4819`,
    /// gated by `getApplicableFrameworks`). Nodes are upserted before refs so
    /// `insert_unresolved_refs` (which drops refs with no source node) keeps them.
    pub fn extract_and_persist_frameworks(
        &self,
        store: &mut Store,
        relative_files: &[String],
    ) -> anyhow::Result<()> {
        self.extract_and_persist_frameworks_with(
            store,
            relative_files,
            &crate::framework::FrameworkExtractionContext::without_config(&self.project_root),
            &codegraph_extract::ext_config::ExtensionOverrides::default(),
        )?;
        Ok(())
    }

    /// Like [`Self::extract_and_persist_frameworks`] but driven by the addressed
    /// project's EXPLICITLY loaded configuration: `context` carries its framework
    /// config (Godot DSL fields) and `extensions` its custom extension→language
    /// overrides, so language gating and framework extraction both reflect that
    /// one project and never another's. Returns the files the persisted nodes
    /// are in.
    pub fn extract_and_persist_frameworks_with(
        &self,
        store: &mut Store,
        relative_files: &[String],
        context: &crate::framework::FrameworkExtractionContext,
        extensions: &codegraph_extract::ext_config::ExtensionOverrides,
    ) -> anyhow::Result<BTreeSet<String>> {
        let collection =
            self.collect_framework_extraction_with(relative_files, context, extensions);
        if !collection.nodes.is_empty() {
            store.upsert_nodes(&collection.nodes)?;
        }
        if !collection.unresolved_references.is_empty() {
            store.insert_unresolved_refs(&collection.unresolved_references)?;
        }
        Ok(collection
            .nodes
            .iter()
            .map(|node| node.file_path.clone())
            .collect())
    }

    /// Whether a framework resolver's extraction of `file_path` reads other
    /// files ([`crate::framework::FrameworkResolver::extraction_reads_other_files`]).
    pub fn framework_extraction_reads_other_files(&self, file_path: &str) -> bool {
        self.framework_resolver_extensions
            .iter()
            .any(|resolver| resolver.extraction_reads_other_files(file_path))
    }

    /// Collect detected framework nodes and refs without mutating the Store. This
    /// is the selective-sync seam for unchanged dependents: base and framework
    /// refs can be merged and filtered by complete source-site groups first.
    pub fn collect_framework_extraction_with(
        &self,
        relative_files: &[String],
        context: &crate::framework::FrameworkExtractionContext,
        extensions: &codegraph_extract::ext_config::ExtensionOverrides,
    ) -> FrameworkExtractionCollection {
        self.collect_framework_extraction_with_reader(
            relative_files,
            context,
            extensions,
            |relative| {
                crate::context::read_source_file(
                    &crate::pathutil::lexical_path_within_root(&self.project_root, relative)?,
                    relative,
                    self.max_file_size,
                )
            },
        )
    }

    fn collect_framework_extraction_with_reader(
        &self,
        relative_files: &[String],
        context: &crate::framework::FrameworkExtractionContext,
        extensions: &codegraph_extract::ext_config::ExtensionOverrides,
        mut read_file: impl FnMut(&str) -> Option<String>,
    ) -> FrameworkExtractionCollection {
        let mut collection = FrameworkExtractionCollection::default();
        let mut gating = self
            .app_gating
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let project_root = std::path::Path::new(&self.project_root);
        for relative in relative_files {
            let detected = codegraph_extract::detect_language_with(relative, extensions);
            // A `.h` header may turn out C++ or Objective-C once read, so it
            // is read whenever a resolver applies to any language it can be.
            let candidates: &[Language] = if detected == Language::C {
                &[Language::C, Language::Cpp, Language::ObjC]
            } else {
                std::slice::from_ref(&detected)
            };
            let has_applicable = self.framework_resolver_extensions.iter().any(|resolver| {
                candidates
                    .iter()
                    .any(|&language| applies_to_language(resolver.as_ref(), language))
            });
            if !has_applicable {
                continue;
            }
            let Some(content) = read_file(relative) else {
                continue;
            };
            // The file's language as extraction and its file row see it.
            let language =
                codegraph_extract::detect_language_for_source(relative, &content, extensions);
            for resolver in &self.framework_resolver_extensions {
                // A framework that runs only in its own apps (#2129)
                // extracts only the files of one of them.
                if !applies_to_language(resolver.as_ref(), language)
                    || !gating.applies(resolver.name(), relative, project_root)
                {
                    continue;
                }
                if let Some(result) = resolver.extract(relative, &content, context) {
                    collection.nodes.extend(result.nodes);
                    for reference in result.references {
                        collection
                            .unresolved_references
                            .push(ref_view_to_unresolved(&reference));
                    }
                }
            }
        }
        collection
    }

    /// Project root the resolver was built for.
    pub fn project_root(&self) -> &str {
        &self.project_root
    }

    /// Pre-build the known-symbol-name set for the fast pre-filter
    /// (`warmCaches`, `index.ts:298-308`). Reads only the distinct name column
    /// via `known_node_names`, avoiding full-node materialization.
    pub fn warm_caches(&mut self, context: &dyn ResolutionContext) {
        let names: BTreeSet<String> = context.known_node_names().into_iter().collect();
        self.known_names = Some(names);
        self.known_lower_names = std::sync::OnceLock::new();
        *self
            .macro_visibility
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
        *self
            .cpp_includers
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
        self.overload_sets
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .type_parameters
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
    }

    /// Resolve all unresolved references (`resolveAll`, `index.ts:511-572`).
    ///
    /// `unresolved_refs` are the persisted rows; each is denormalized into a
    /// [`RefView`] (filePath/language always present — they are NOT NULL in the
    /// store schema, so no node lookup is needed, unlike the upstream `index.ts:529-530`).
    pub fn resolve_all(
        &mut self,
        unresolved_refs: &[UnresolvedRef],
        context: &dyn ResolutionContext,
    ) -> ResolutionResult {
        if self.known_names.is_none() {
            self.warm_caches(context);
        }

        let mut resolved: Vec<ResolvedRef> = Vec::new();
        let mut unresolved: Vec<RefView> = Vec::new();
        let mut by_method: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();

        let refs: Vec<RefView> = unresolved_refs.iter().map(to_ref_view).collect();
        let total = refs.len();

        for reference in &refs {
            match self.resolve_one(reference, context) {
                Some(result) => {
                    *by_method
                        .entry(result.resolved_by.as_str().to_string())
                        .or_insert(0) += 1;
                    resolved.push(result);
                }
                None if parse_cpp_constructor_reference_name(&reference.reference_name)
                    .is_some() =>
                {
                    // Internal claimed reference: a miss means "no uniquely
                    // proven constructor", not a dangling source call.
                }
                None => unresolved.push(reference.clone()),
            }
        }

        ResolutionResult {
            stats: ResolutionStats {
                total,
                resolved: resolved.len(),
                unresolved: unresolved.len(),
                by_method,
            },
            resolved,
            unresolved,
        }
    }

    /// Resolve a single reference (`resolveOne`, `index.ts:652-746`).
    ///
    /// Serial wrapper over [`Self::resolve_one_pure`]: pushes any returned
    /// deferred intent to the matching deferred list, reproducing the original
    /// in-place push behavior for the non-parallel callers.
    pub fn resolve_one(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let (resolved, deferred) = self.resolve_one_pure(reference, context);
        match deferred {
            Some(DeferredIntent::ChainRef(reference)) => {
                self.deferred_chain_refs.lock().unwrap().push(reference);
            }
            Some(DeferredIntent::ThisMemberRef(reference)) => {
                self.deferred_this_member_refs
                    .lock()
                    .unwrap()
                    .push(reference);
            }
            None => {}
        }
        resolved
    }

    /// The nodes the stored `reference` would link to over `context` now:
    /// the target [`Self::resolve_one`] finds and any other its resolution
    /// names, none when it stays unresolved. Records no deferred intent: a
    /// sync asks it what a changed file's reference will mean, to compare
    /// with the edges the reference held before the change.
    pub fn targets_of(
        &self,
        reference: &UnresolvedRef,
        context: &dyn ResolutionContext,
    ) -> Vec<String> {
        let (resolved, _) = self.resolve_one_pure(&to_ref_view(reference), context);
        resolved.map_or_else(Vec::new, |resolved| {
            let mut targets = vec![resolved.target_node_id];
            if let Some(shape) = resolved.edge {
                targets.extend(
                    shape
                        .also_targets
                        .into_iter()
                        .map(|also| also.target_node_id),
                );
            }
            targets
        })
    }

    /// Read-only twin of [`Self::resolve_one`] for the parallel resolve path.
    ///
    /// Identical resolution logic, but instead of pushing to the resolver's
    /// deferred lists it RETURNS a [`DeferredIntent`], so it can run
    /// inside a `rayon` parallel map over a `Sync` [`ResolutionContext`]
    /// (`SnapshotResolutionContext`). `&self` is shared read-only here:
    /// `known_names` is set once in `warm_caches` and only read, and the
    /// `framework_resolver_extensions` are read-only.
    pub(crate) fn resolve_one_pure(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> (Option<ResolvedRef>, Option<DeferredIntent>) {
        // Code that is no test resolves as if the project's manual mocks
        // were not indexed (upstream #2790 `resolveOne`): every strategy
        // below reads the graph through the view. A view answers `None`
        // itself, so this recurses once at most.
        if let Some(view) = context.mockless_view(&reference.file_path) {
            return self.resolve_one_pure(reference, view);
        }
        // Code outside the named class expressions resolves as if their
        // classes were not indexed (upstream #2499): their names are bound
        // inside the expressions alone. A mockless view's twin hides both.
        if let Some(view) = context.class_expression_free_view(reference) {
            return self.resolve_one_pure(reference, view);
        }
        // A PHP function called from the global namespace (`\helper()`) is
        // `helper` (upstream #2103's form). KEEP-RUST: the extractor keeps
        // the `\` in the name, upstream's records the name without it.
        if let Some(rooted) = php_rooted_function_call(reference) {
            return self.resolve_one_pure(&rooted, context);
        }
        let (resolved, deferred) = self.resolve_one_pure_inner(reference, context);
        let resolved = self.gate_target_kind(resolved, reference, context);
        // The module a Python import statement names is a module, never a
        // symbol (upstream #2603, #3331).
        let resolved = crate::python_module_refs::gate_module_target(resolved, reference, context);
        // A name a Python from-import binds under an alias is what an import
        // finds, never a namesake.
        let resolved = crate::python_module_refs::gate_aliased_name(resolved, reference, context);
        // A Python `@overload` stub stands for the def below it that runs
        // (upstream #3349).
        let resolved =
            crate::python_globals::scope::attributes::self_call(resolved, reference, context);
        let resolved = crate::python_overloads::past_overload_stub(resolved, reference, context);
        // A Java record's implicit accessor is no name-only answer from
        // outside the record (upstream `3a93f57a`).
        let resolved = crate::java_records::gate_record_accessor(resolved, reference, context);
        // A Swift type reference never lands on an `extension X {}` node, nor
        // on a nested type it cannot name bare (upstream #2107).
        let resolved =
            crate::swift_type_visibility::gate_swift_type_target(resolved, reference, context);
        // A name a declaration around the reference declares as a type
        // parameter (`def f[A]`, `class Foo<T>`) is that parameter, whichever
        // strategy chose a namesake (upstream #2123).
        let resolved = crate::type_parameters::gate_type_parameter(
            resolved,
            reference,
            context,
            &self.type_parameters,
        );
        // A Dart call to a parameter or local calls that, never a namesake
        // (upstream #2379 `gateDartLocal`).
        let resolved = crate::dart_local_scope::gate_dart_local(resolved, reference, context);
        // A bare Rust name reaches only what is in scope, whichever strategy
        // chose it (upstream #2214 `gateRustScope`).
        let resolved = crate::rust_scope::gate_rust_scope(resolved, reference, context);
        let resolved = self.gate_import_locality(resolved, reference, context);
        let resolved = self.gate_c_macro_calls(resolved, reference, context);
        let resolved = self.forward_alias_binding(resolved, reference, context);
        // Every chosen result — including an alias-forwarded one — obeys the
        // code-family boundary (upstream v1.6.1 `resolveOne`); framework
        // bridges keep their calls.
        let resolved = match &resolved {
            Some(result) if result.resolved_by == ResolvedBy::Framework => {
                self.gate_framework_resolver_extension_language(resolved, reference, context)
            }
            _ => self.gate_language(resolved, reference, context),
        };
        let resolved = self.gate_super_self_call(resolved, reference, context);
        // A name the calling JS/TS function binds itself (a parameter, a
        // local) where the reference is written is that binding, even when
        // the file imports the name, which the import resolver answers
        // before the name matcher's own check (upstream #2732).
        let resolved = resolved.filter(|result| {
            !crate::name_matcher::is_import_shadowed_by_js_binding(result, reference, context)
        });
        // A Dart class whose field holds its own type (`class Node { Node?
        // next; }`) names itself: a self-edge that says nothing (upstream
        // #2327).
        let resolved = resolved.filter(|result| {
            !(reference.language == Language::Dart
                && reference.reference_kind == EdgeKind::References
                && result.target_node_id == reference.from_node_id)
        });
        let resolved = self.gate_language_visibility(resolved, reference, context);
        let resolved = self.gate_js_visibility(resolved, reference, context);
        // A JSX tag naming a local of its component renders that local
        // (upstream #2442).
        let resolved = crate::jsx_tags::gate_jsx_local_tag(resolved, reference, context);
        (resolved, deferred)
    }

    /// `super.didMoveToWindow()` inside an override of `didMoveToWindow` calls
    /// the parent's implementation, never the method making the call
    /// (upstream #2136 `gateSuperSelfCall`). Extraction keeps a `super` call
    /// under the bare method name, so every strategy found the enclosing
    /// method itself. Only a call written through `super` / `base` (C#) /
    /// `[super …]` (Objective-C) / `parent::` (PHP) / `super().` /
    /// `super(C, self).` (Python) is declined; real recursion keeps its edge.
    fn gate_super_self_call(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        if reference.reference_kind != EdgeKind::Calls
            || result.target_node_id != reference.from_node_id
        {
            return Some(result);
        }
        // A TS/JS call is read where it starts, so a `this.run()` that shares
        // its line with a `super.run()` keeps its edge (upstream #2497).
        if crate::js_super_calls::is_js_super_call_language(reference.language) {
            return (!crate::js_super_calls::is_js_super_call_site(reference, context))
                .then_some(result);
        }
        let name = &reference.reference_name;
        let name = &name[name.rfind(['.', ':']).map_or(0, |cut| cut + 1)..];
        if !crate::name_matcher::is_simple_js_identifier(name) {
            return Some(result);
        }
        let Some(line) = usize::try_from(reference.line)
            .ok()
            .and_then(|line| line.checked_sub(1))
            .and_then(|index| {
                context
                    .source_facts(&reference.file_path)
                    .and_then(|facts| facts.raw_line(index).map(str::to_string))
            })
        else {
            return Some(result);
        };
        let via_super = Regex::new(&format!(
            r"(?:(?-u:\b)(?:super|base)\s*(?:\(\s*(?:[A-Za-z0-9_.]+\s*,\s*[A-Za-z0-9_]+)?\s*\))?\s*\??\.\s*|\[\s*super\s+|(?-u:\b)parent\s*::\s*){}(?-u:\b)",
            regex::escape(name)
        ));
        match via_super {
            Ok(via_super) if via_super.is_match(&line) => None,
            _ => Some(result),
        }
    }

    /// A test suite is not linked into the program, so no name match from a
    /// non-test file reaches a symbol in one (upstream #2209): typeorm's
    /// `Record<K, V>` is not a test entity `Record`. Test-support code a
    /// project ships (`testing/`, `fakes/`, a `*-test` module) stays in reach,
    /// and so does a C or C++ file the reference's translation unit includes,
    /// whatever its name (#2421). No name match from another file reaches
    /// into a minified script either (#2204). Upstream checks both in
    /// `isVisibleAcrossFiles`, which it applies to the name match and fuzzy's
    /// survivor only, so an import still binds what it names.
    fn gate_test_suite(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
            return Some(result);
        };
        if target.file_path == reference.file_path {
            return Some(result);
        }
        // A vendored minified bundle keeps mangled one-letter names, so a name
        // written in another file never means one of them (upstream #2204,
        // in `isVisibleAcrossFiles` beside this rule): healthchecks' `$(…)`,
        // jQuery loaded as a global, went to a helper inside
        // bootstrap-native.min.js. Calls inside a bundle still resolve.
        if is_minified_script(&target.file_path, context) {
            return None;
        }
        if codegraph_core::file_class::is_test_suite_path(&target.file_path)
            && !codegraph_core::file_class::is_test_path(&reference.file_path)
            && !self.is_included_cpp_test_suite(&target, reference, context)
        {
            return None;
        }
        // A top-level binding an ES module does not export (upstream #2162):
        // sveltekit's `generate_manifest.js` keeps an unexported `resolve`
        // that twenty other files' `resolve(…)` calls went to.
        if !crate::name_matcher::is_name_match_reachable(&target, reference, context) {
            return None;
        }
        // A Svelte component's instance script, or a Vue SFC's `<script
        // setup>`, is private to the component (upstream #2227):
        // shadcn-svelte's `<Item.Root>` (a namespace import) went to a
        // `type Item` one example component declares for itself.
        if crate::sfc_scripts::is_sfc_private(&target, context) {
            return None;
        }
        // A bare Java type name is its package's, an import's, or a nested
        // type in reach (upstream #2236).
        if !crate::java_scope::is_java_type_visible(&target, reference, context) {
            return None;
        }
        Some(result)
    }

    /// Whether a C or C++ file named like a test suite is part of `reference`'s
    /// translation unit (upstream #2421 `isIncludedCppTestSuite`): the
    /// reference's file includes it, or, for a definition in a source file,
    /// the same-named test-suite header it includes (`conformance_test.cc` →
    /// `conformance_test.h`).
    fn is_included_cpp_test_suite(
        &self,
        candidate: &Node,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> bool {
        let c_family = |language| matches!(language, Language::C | Language::Cpp);
        if !c_family(candidate.language) || !c_family(reference.language) {
            return false;
        }
        let mut includers = self
            .cpp_includers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if includers
            .includers(&candidate.file_path, context)
            .contains(&reference.file_path)
        {
            return true;
        }
        let stem = crate::cpp_includers::file_stem(&candidate.file_path);
        for include in context.get_nodes_in_file_shared(&candidate.file_path) {
            if include.kind != NodeKind::Import
                || crate::cpp_includers::file_stem(&include.name) != stem
            {
                continue;
            }
            if let Some(header) = includers.included_file_of(&include, context)
                && header != candidate.file_path
                && crate::cpp_includers::file_stem(&header) == stem
                && codegraph_core::file_class::is_test_suite_path(&header)
                && includers
                    .includers(&header, context)
                    .contains(&reference.file_path)
            {
                return true;
            }
        }
        false
    }

    /// C/C++ preprocessor binding gate (upstream #1838). A call spelled like
    /// a function-like macro definitely visible at the call site, or a name
    /// only macros bear, is an expansion, not a call; and a `#define` is a
    /// value, never a callee, whichever strategy produced it. (A receiver-less
    /// Go call is kept off methods inside the name matchers, #1857.)
    fn gate_c_macro_calls(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let mut result = result?;
        if reference.reference_kind != EdgeKind::Calls {
            return Some(result);
        }
        if let Some(target) = context.get_node_by_id_shared(&result.target_node_id) {
            if crate::c_macro_visibility::is_define_constant(&target) {
                return None;
            }
            if crate::cpp_receivers::macro_method_head(&target).is_some() {
                result.target_node_id =
                    crate::cpp_receivers::specialized_macro_target(&target, reference, context)?;
            }
        }
        if crate::c_macro_visibility::is_visible_macro(&self.macro_visibility, reference, context) {
            return None;
        }
        Some(result)
    }

    fn gate_language_visibility(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        if result.resolved_by == ResolvedBy::Framework {
            // A framework resolver supplies its own reachability proof (for
            // example a private Rust `#[tauri::command]` invoked from TS).
            // Language-local name matching rules must not erase that bridge.
            return Some(result);
        }
        let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
            return Some(result);
        };
        target_is_visible_across_files(&target, reference, context).then_some(result)
    }

    fn forward_alias_binding(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let mut result = result?;
        if reference.reference_kind != EdgeKind::Calls {
            return Some(result);
        }
        let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
            return Some(result);
        };
        let member = reference
            .reference_name
            .rsplit_once('.')
            .map(|(_, member)| member);
        let Some(forwarded) = resolve_alias_binding(&target, member, context) else {
            return Some(result);
        };
        if forwarded.id != result.target_node_id {
            result.target_node_id = forwarded.id;
            result.confidence = result.confidence.min(0.85);
        }
        Some(result)
    }

    /// A JS/TS name target its module keeps from other files is no other
    /// file's (`isVisibleAcrossFiles`, upstream v1.6.1). Upstream checks the
    /// name match's pick alone (`index.ts` at `461a5d87`); this gate runs
    /// after every strategy, so a file the import resolver gives passes
    /// whatever the module exports, as upstream's import answer returns
    /// before the check: a module path (`import './setup'`, `export * from
    /// './fixA'`) and a namespace or default import's binding (`import * as
    /// ns from './fixA'`, upstream `resolveModuleImportToFile`) name a module
    /// that imports and exports nothing all the same. A name in that module
    /// stays out of reach.
    fn gate_js_visibility(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
            return Some(result);
        };
        if target.kind == NodeKind::File && result.resolved_by == ResolvedBy::Import {
            return Some(result);
        }
        is_js_name_target_visible(&target, reference, context).then_some(result)
    }

    /// Drop a result whose reference name is bound by an import from OUTSIDE the
    /// repository (#1537/#1536).
    ///
    /// Kind eligibility and locality are two independent gates and both are
    /// needed: a kind filter alone RELOCATES the false edge onto a same-named node
    /// of a legal kind (an out-of-repo supertype moving from an `enum_member` to a
    /// sibling `type_alias`), and an out-of-repo `imports` ref binds a `function`,
    /// which is importable.
    ///
    /// Scoped to the three reference kinds item 6 owns. A `calls` or `references`
    /// ref through an external import is a wider claim with its own measurement,
    /// not made here.
    fn gate_import_locality(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        if !crate::types::is_inheritance_ref(reference.reference_kind)
            && reference.reference_kind != EdgeKind::Imports
        {
            return Some(result);
        }
        if is_bound_to_out_of_repo_module(reference, context) {
            return None;
        }
        Some(result)
    }

    /// Drop a result whose target kind the reference kind forbids (#1537/#1536):
    /// an `extends`/`implements` target that declares no type, or an `imports`
    /// target that is a type member.
    ///
    /// Applied at the single seam every strategy returns through — framework,
    /// import, name-match, fuzzy and chain alike — so no strategy can produce such
    /// an edge by a route the candidate filter in `match_by_exact_name` does not
    /// see. Judged on the reference kind as extracted, BEFORE `create_edges`
    /// promotes `Extends` → `Implements`.
    ///
    /// One-way: it only ever removes an edge, and the dropped reference stays in
    /// `unresolved_refs` as failed — the honest record for a supertype the
    /// repository does not contain.
    fn gate_target_kind(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        // A Go call made through an expression — `h.Validate().Error()`, a
        // `.Metrics()` chained onto the line above — calls a method of
        // whatever the expression is. A type is called only bare (`T(x)`,
        // `(*T)(x)`) or through its package; as a struct here it read as an
        // instantiation (upstream #2408).
        if reference.language == Language::Go
            && reference.reference_kind == EdgeKind::Calls
            && !reference.reference_name.contains('.')
            && context
                .get_node_by_id_shared(&result.target_node_id)
                .is_some_and(|target| {
                    matches!(
                        target.kind,
                        NodeKind::Struct | NodeKind::Interface | NodeKind::TypeAlias
                    )
                })
            && !crate::name_matcher::is_go_bare_name(reference, context)
        {
            return None;
        }
        // A Go type embedded through a package (`yaml.Node`) is that
        // package's, and so is the type a Go type declaration names — an
        // alias, a defined type, a struct's fields: when the package is none
        // of the file's imports as indexed, the type found by its bare name
        // is another package's namesake, or the declaration itself (`op
        // clientv3.Op` beside the file's own `Op`; upstream #2397, #2417,
        // #2655).
        if reference.language == Language::Go
            && (crate::types::is_inheritance_ref(reference.reference_kind)
                || (reference.reference_kind == EdgeKind::References
                    && context
                        .get_node_by_id_shared(&reference.from_node_id)
                        .is_some_and(|from| crate::go_packages::is_go_type_kind(from.kind))))
            && crate::go_packages::is_go_unknown_qualified(reference, context)
        {
            return None;
        }
        // A Go type position — a parameter or result type, a composite
        // literal's type — names a type of the package Go reads it from; a
        // method value (`rs.Get`) and a route's handler are references too,
        // but values (upstream #2416).
        if reference.language == Language::Go
            && !reference.is_function_ref
            && (reference.reference_kind == EdgeKind::Instantiates
                || (reference.reference_kind == EdgeKind::References
                    && context
                        .get_node_by_id_shared(&reference.from_node_id)
                        .is_none_or(|from| from.kind != NodeKind::Route)))
        {
            return crate::go_packages::go_type_position_target(result, reference, context);
        }
        if !crate::types::is_inheritance_ref(reference.reference_kind)
            && reference.reference_kind != EdgeKind::Imports
        {
            return Some(result);
        }
        let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
            return Some(result);
        };
        // #2392 — an `imports` reference never names the import statement it
        // was written in. A module path no file answers (`./missing`,
        // `stdio.h`, `pkg.mod`) reaches that statement by its qualified name;
        // as an edge to itself it is never retried, while a failed reference is
        // retried by the sync that adds the file it names.
        if reference.reference_kind == EdgeKind::Imports
            && target.kind == NodeKind::Import
            && target.file_path == reference.file_path
        {
            return None;
        }
        if crate::types::node_is_eligible_target(reference.reference_kind, &target) {
            return Some(result);
        }
        // One exception: a TypeScript VALUE sharing its name with a type in the
        // same file (`export const IFoo = createDecorator<IFoo>('foo')` beside
        // `export interface IFoo`, VS Code's service idiom). The strategy found
        // the right file and name; the type declared there is the supertype, so
        // the edge moves to it instead of being dropped (upstream #2055).
        if crate::types::is_inheritance_ref(reference.reference_kind)
            && let Some(type_node) = same_named_type_of_value(&target, context)
        {
            let mut moved = result;
            moved.target_node_id = type_node.id.clone();
            return Some(moved);
        }
        None
    }

    fn resolve_one_pure_inner(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> (Option<ResolvedRef>, Option<DeferredIntent>) {
        // C++ local object initialization is encoded separately from ordinary
        // calls. It is a claimed reference: only one lexically-owned type and
        // one constructor accepting the recorded arity may resolve, and a miss
        // must never fall through to a same-spelled class/function (#1839).
        if parse_cpp_constructor_reference_name(&reference.reference_name).is_some() {
            return (self.resolve_cpp_constructor(reference, context), None);
        }
        // A C or C++ base is the class C++ name lookup finds for it, and no
        // other strategy sees it (upstream #2407).
        if crate::cpp_supertypes::is_cpp_supertype_ref(reference) {
            return (
                crate::cpp_supertypes::match_cpp_supertype(reference, context),
                None,
            );
        }
        // A Dart member read (`x.area`) links the getter the receiver's type
        // reaches, as a call, or nothing: never a guess by name (upstream
        // #2338).
        if crate::dart_members::is_dart_member_read(reference) {
            return (
                crate::dart_members::match_dart_member_read(reference, context),
                None,
            );
        }
        // So does a later link of a Dart call chain (`X.autoDispose.family(…)`,
        // `events.map(f).transform(…)`), which arrives by its bare name or by
        // its receiver's last segment: a member of what the chain's head and
        // links are declared to be, or nothing (upstream #2376).
        if let Some(result) = crate::dart_chains::dart_chain_link(reference, context) {
            return (result, None);
        }
        // A Dart annotation (`@riverpod`, `@Riverpod(…)`) is a constant or a
        // constructor call, as written: never a method or function by its
        // name (upstream #2390).
        if crate::dart_annotations::is_dart_annotation(reference) {
            return (
                crate::dart_annotations::match_dart_annotation(reference, context),
                None,
            );
        }
        // A section or snippet a Shopify theme's file names is that theme's
        // own, or nothing: Shopify never looks in another theme (upstream
        // #2396).
        if let Some(result) = crate::shopify_themes::match_shopify_theme_file(reference, context) {
            return (result, None);
        }
        // A Go call through a type assertion (`srv.(KVServer).Range(ctx,
        // in)`), which arrives by its bare name, is to a method of the
        // asserted type, or to nothing the project declares (upstream #2444).
        if let Some(asserted) = crate::go_packages::match_go_asserted_call(reference, context) {
            return (asserted, None);
        }
        // A TS/JS `super.run(…)` runs the method of the class's parent or a
        // nearer ancestor, or one outside the project: never a method found
        // by its name alone (upstream #2497).
        if let Some(result) = crate::js_super_calls::match_js_super_call(reference, context) {
            return (result, None);
        }
        if crate::python_globals::builtins::unbound(reference, context) {
            return (None, None);
        }
        if self.is_built_in_or_external(reference)
            && !imports_its_own_built_in(reference, context)
            && !go_stdlib_named_ref_reaches_the_project(reference, context)
        {
            if reference.language == Language::Python
                && reference.reference_kind == EdgeKind::Calls
                && let Some((receiver, member)) = reference.reference_name.split_once('.')
                && !python_built_in_types().contains(receiver)
                && python_built_in_methods().contains(member)
            {
                let found =
                    crate::import_resolver::python_builtin_named_module_call(reference, context);
                return (self.gate_language(found, reference, context), None);
            }
            return (None, None);
        }
        // A CFML supertype written as a component path (upstream #1152,
        // #1154) has a dedicated, path-corroborated matcher and no fallback:
        // the class is indexed under the last segment only, so the whole path
        // could only ever mis-match downstream.
        if crate::cfml_scope::is_cfml_component_path_ref(reference) {
            return (
                crate::cfml_scope::resolve_cfml_component_path(reference, context),
                None,
            );
        }
        // A PHP class written with a namespace in it: `new Alias\X()` through a
        // `use Ns as Alias;` namespace alias, `extends Sub\Base`, `\Ns\X::make()`
        // (upstream #2286). The pre-filter below would drop most of these
        // before any import strategy ran, and PHP gives each one exactly one
        // meaning; resolve it first.
        if let Some(claimed) =
            crate::import_resolver::resolve_php_qualified_class_ref(reference, context)
        {
            return (self.gate_language(claimed, reference, context), None);
        }
        // A bare Rust name a `use` renames (`use crate::util::take as consume;
        // consume()`) is the item its path names, which no declaration carries
        // by that name — the pre-filter below would drop it — and a call to a
        // name a local binds where it is written (a parameter, a `let`, a
        // closure's) is to that local, whatever the file imports (upstream
        // #3014 `matchRustUseBoundName`).
        if let Some(bound) = crate::rust_modules::match_use_bound_name(reference, context) {
            return (self.gate_language(bound, reference, context), None);
        }

        // Fast pre-filter (index.ts:664-670). The `FrameworkResolver`
        // claims-reference escape is a no-op while the extension-point list is
        // empty.
        let existence_name = if reference.language == Language::Erlang {
            strip_erlang_arity(&reference.reference_name)
        } else if reference.language == Language::ArkTs
            && let Some(attribute) = reference.reference_name.strip_prefix('.')
        {
            // A chained ArkUI attribute (`.titleStyle`) exists when its
            // helper's name does (upstream #1186).
            attribute
        } else if matches!(reference.language, Language::C | Language::Cpp) {
            // A C or C++ name written from the global scope
            // (`::_pbi::PrivateAccess::GenerateParseTable`, `::memset`)
            // exists when the name under the `::` does (upstream #2445).
            reference
                .reference_name
                .strip_prefix("::")
                .unwrap_or(&reference.reference_name)
        } else {
            &reference.reference_name
        };
        let call_result_chain = is_call_result_chain(reference);
        // A JS/TS module path names a file, not a symbol (#2263); a CommonJS
        // `require('./x')` has no node of that name to pass the check. So
        // does a Nix path import (upstream #1190).
        if !is_js_path_import_ref(reference)
            && !is_nix_path_import_ref(reference)
            && !self.has_any_possible_match_for_hiding(
                existence_name,
                reference.language,
                context.hidden_class_expressions().as_deref(),
            )
            // PHP, Pascal and CFML names ignore case: `formatprice()` calls
            // `FormatPrice`, which the exact-name set never lists (upstream
            // #2141).
            && !(crate::name_matcher::is_case_insensitive_language(reference.language)
                && self.has_any_possible_match_ignoring_case(existence_name))
            && !self.matches_any_import(reference, context)
            // Only a resolver that reads the reference's language may claim
            // it (upstream `frameworksFor`, #2415): Play claims every `X.y`
            // name, which would otherwise pass any language's past the check.
            && !self
                .framework_resolver_extensions
                .iter()
                .filter(|f| resolves_language(f.as_ref(), reference.language))
                .any(|f| f.claims(reference))
            && !call_result_chain
        {
            // A store-bound bare call need not share its action's name
            // (#1862), so it gets one chance past the existence check.
            return (
                self.gate_language(
                    crate::js_store::match_js_store_binding_call(reference, context),
                    reference,
                    context,
                ),
                None,
            );
        }

        // Function-as-value refs (#756) get a dedicated, strictly-gated path,
        // never reaching framework/fuzzy strategies (index.ts:686-699).
        if reference.is_function_ref {
            if reference
                .reference_name
                .strip_prefix("this.")
                .is_some_and(|member| !member.contains('.'))
            {
                let (resolved, deferred) = self.resolve_this_member_fn_ref_pure(reference, context);
                return (self.gate_language(resolved, reference, context), deferred);
            }
            // Python, Go and C# member values are scoped by their receiver;
            // import lookups happen inside that scoping (#1820, #3391).
            if matches!(
                reference.language,
                Language::Python | Language::Go | Language::CSharp
            ) && reference.reference_name.contains('.')
            {
                return (
                    self.gate_language(match_function_ref(reference, context), reference, context),
                    None,
                );
            }
            // A local of the name in scope is the value handed on, which
            // `match_function_ref` finds (upstream #3345).
            if let Some(via_import) =
                self.gate_language(resolve_via_import(reference, context), reference, context)
                && !crate::name_matcher::is_import_shadowed_by_js_binding(
                    &via_import,
                    reference,
                    context,
                )
            {
                if let Some(target) = context.get_node_by_id_shared(&via_import.target_node_id) {
                    if matches!(target.kind, NodeKind::Function | NodeKind::Method)
                        || is_python_class_function_ref_target(reference.language, target.kind)
                    {
                        return (Some(via_import), None);
                    }
                }
            }
            return (
                self.gate_language(match_function_ref(reference, context), reference, context),
                None,
            );
        }

        // JVM FQN imports skip everything else (index.ts:675-676).
        if let Some(jvm_import) = resolve_jvm_import(reference, context) {
            return (Some(jvm_import), None);
        }

        // An explicit PHP class import owns its static calls. If the imported
        // class or method is absent/ambiguous, keep the reference unresolved
        // rather than guessing an unrelated same-named target (#1545).
        match resolve_php_imported_static_call(reference, context) {
            PhpImportedStaticCallResolution::NotApplicable => {}
            PhpImportedStaticCallResolution::Claimed(result) => {
                return (self.gate_language(result, reference, context), None);
            }
        }

        let mut candidates: Vec<ResolvedRef> = Vec::new();

        // Strategy 1: `FrameworkResolver` extension point (index.ts:695-701),
        // by the resolvers that read this reference's language (upstream
        // #2415): Express's `logger` rule took a Go result type for the
        // method itself. Bridges list the language their references are
        // written in.
        for resolver in self
            .framework_resolver_extensions
            .iter()
            .filter(|resolver| resolves_language(resolver.as_ref(), reference.language))
        {
            // The resolver's name rides on the edges it makes (upstream
            // #2159).
            if let Some(result) = self.gate_framework_resolver_extension_language(
                resolver
                    .resolve(reference, context)
                    .map(|result| result.named_by(resolver.name())),
                reference,
                context,
            ) {
                if result.confidence >= 0.9 {
                    return (Some(result), None);
                }
                candidates.push(result);
            }
        }

        // A Spring binding's key is the Spring resolver's to link, at any
        // confidence: name matching would take the binding node itself,
        // named as its key, or a profile's key over the base file's
        // (KEEP-RUST; upstream lets both through). A Play routes line's
        // action is Play's alike: name matching would guess another
        // project's controller for a line Play leaves (KEEP-RUST). So is a
        // Drupal routing file's handler: `_entity_form: menu.delete` names
        // the entity type's delete form, which instance-method matching took
        // for `Menu::delete()` (KEEP-RUST).
        if crate::frameworks::spring::is_binding_reference(reference)
            || crate::frameworks::play::is_routes_reference(reference)
            || crate::frameworks::drupal::is_routing_reference(reference)
        {
            return (best_candidate(candidates, reference, context), None);
        }

        // An imported root in `make().run()` does not prove what `make`
        // returns. Preserve any framework result, but never let import or
        // unique-name heuristics guess the result type (#1683). A retained
        // untyped member chain is the same kind of evidence: importing its
        // root does not make the root its call target (#1862).
        if call_result_chain {
            // A constructed receiver, `new Runner().run`, is an instance of the
            // class written at the call (upstream `0d46dba0`).
            if crate::ts_typed_receivers::parse_new_receiver_call(&reference.reference_name)
                .is_some()
            {
                if let Some(method) = self.gate_language(
                    crate::ts_typed_receivers::match_new_receiver_call(reference, context),
                    reference,
                    context,
                ) {
                    candidates.push(method);
                }
                return (best_candidate(candidates, reference, context), None);
            }
            // The one call-result receiver with an identified target is a store
            // accessor (`useStore.getState().reset`, #1862).
            if let Some(action) = self.gate_language(
                crate::js_store::match_store_accessor_chain(reference, context),
                reference,
                context,
            ) {
                candidates.push(action);
            }
            return (best_candidate(candidates, reference, context), None);
        }
        if is_unresolved_js_member_call(reference) {
            // A path through module namespaces is not untyped:
            // `z.coerce.number()` after `import * as z`, where the barrel has
            // `export * as coerce` (upstream #2192). Only the import resolver
            // answers it, and only with a callable or a value; any framework
            // result is preserved beside it.
            let root = reference
                .reference_name
                .split('.')
                .next()
                .unwrap_or_default();
            let namespace = context
                .get_import_mappings(&reference.file_path, reference.language)
                .iter()
                .any(|mapping| mapping.is_namespace && mapping.local_name == root);
            if !namespace {
                // `App.utils.fmt()` through a path an object literal was hung
                // on (upstream #2363).
                if let Some(member) = self.gate_language(
                    crate::object_owners::match_object_path_call(reference, context),
                    reference,
                    context,
                ) {
                    candidates.push(member);
                }
            } else if let Some(through) =
                self.gate_language(resolve_via_import(reference, context), reference, context)
                && context
                    .get_node_by_id_shared(&through.target_node_id)
                    .is_some_and(|target| {
                        matches!(
                            target.kind,
                            NodeKind::Function
                                | NodeKind::Method
                                | NodeKind::Class
                                | NodeKind::Constant
                                | NodeKind::Variable
                        )
                    })
            {
                candidates.push(through);
            }
            return (best_candidate(candidates, reference, context), None);
        }

        // KEEP-RUST (P15): a Rust method call whose receiver the extractor
        // dropped — `root().join(x)`, a chain broken across lines — is still a
        // method call. It never resolves through a `use` binding or a fuzzy
        // guess: it binds only a same-named method, and never one that shares a
        // std method's name.
        if crate::name_matcher::rust_call_shape(reference, context)
            == Some(crate::name_matcher::RustCallShape::Method)
        {
            // A name match like Strategy 3's, so its self vetoes apply
            // (upstream #2223: `self.0.into_route(state)` inside `into_route`).
            if let Some(result) = self.gate_test_suite(
                crate::name_matcher::veto_self_target(
                    self.gate_language(
                        crate::name_matcher::match_rust_lost_receiver_call(reference, context),
                        reference,
                        context,
                    ),
                    reference,
                    context,
                ),
                reference,
                context,
            ) {
                candidates.push(result);
            }
            return (best_candidate(candidates, reference, context), None);
        }

        // Strategy 2: import-based resolution (index.ts:704-708).
        // `self.get_ip()` is a method call on the instance even when the file
        // also imports a function named `get_ip`: the import never names it
        // (upstream #2290). Nor does TS/JS's `this.findAll()` name the file's
        // `import { findAll }` (upstream #3345).
        let self_call = reference.reference_kind == EdgeKind::Calls
            && (reference.language == Language::Python
                || crate::name_matcher::is_js_family(reference.language))
            && context
                .get_import_mappings_shared(&reference.file_path, reference.language)
                .iter()
                .any(|mapping| mapping.local_name == reference.reference_name)
            && (crate::python_values::is_python_self_call(reference, context)
                || crate::name_matcher::is_js_this_call(reference, context));
        // A name the calling code binds where the reference is written (a
        // parameter, a local, a nested function, in the calling function or
        // one around it) is that binding, which the name match below finds,
        // and so is the receiver of `stream.onAbort()` (upstream #3345).
        if !self_call
            && let Some(import_result) =
                self.gate_language(resolve_via_import(reference, context), reference, context)
            && !crate::name_matcher::is_import_shadowed_by_js_binding(
                &import_result,
                reference,
                context,
            )
        {
            if import_result.confidence >= 0.9 {
                return (Some(import_result), None);
            }
            candidates.push(import_result);
        }

        // PHP include path: never fall through to name-matcher (index.ts:714-720).
        // A Lua / Luau `require` reaches a module file or nothing: its leaf
        // name-matched the local it is assigned to (#2392). So does a Dart
        // import's URI: `package:flutter/foundation.dart` matched by its last
        // segment went to riverpod's own foundation.dart (#2388), and a Nix
        // path import: `./x.nix` would name-match an unrelated node (#1190).
        // A Terraform reference is the framework resolver's whole: its scope
        // is a module directory, and a qualified-name match could only add a
        // cross-module edge (#1173).
        if is_php_include_path_ref(reference)
            || is_lua_require_ref(reference)
            || is_dart_import_ref(reference)
            || is_nix_path_import_ref(reference)
            || reference.language == Language::Terraform
        {
            return (best_candidate(candidates, reference, context), None);
        }

        // A Python receiver bound to an imported module is authoritative. If
        // that module/member is missing or ambiguous, retain the unresolved
        // reference rather than guessing a same-named global callable.
        if python_module_member_is_claimed(reference, context) {
            return (best_candidate(candidates, reference, context), None);
        }

        // Strategy 3: name matching (index.ts:723-726), with the name
        // matcher's self vetoes (upstream #2221, #2223, #2229), the JS/TS
        // function-local shadow (#2226) and R's data bindings (#2239).
        // A call reaches the overload its arguments fit (upstream #2212,
        // #2213, #2238, #2241), before the test-suite rule judges the target.
        let name_result = crate::name_matcher::veto_c_method_target(
            crate::r_scope::veto_r_data_binding(
                crate::name_matcher::veto_js_local_shadow(
                    crate::name_matcher::veto_self_target(
                        self.gate_language(match_reference(reference, context), reference, context),
                        reference,
                        context,
                    ),
                    reference,
                    context,
                ),
                reference,
                context,
            ),
            reference,
            context,
        )
        .map(|result| {
            crate::overloads::retarget_overload(result, reference, context, &self.overload_sets)
        });
        // Nix has no ambient cross-file namespace: a name binds in its own
        // file, or through an import the path branch resolved, so a name
        // match into another file is wrong by construction (every module
        // `inherit (lib) mkOption`s the same helpers). And no other language
        // names a Nix binding: interop is evaluation, never a linkable
        // symbol. `gate_language` already drops that for a language of
        // another code family, not for one with none, such as GDScript
        // (upstream #1190, `resolution/index.ts` at `b635dd46`).
        let name_result = name_result.filter(|result| {
            let target = context.get_node_by_id_shared(&result.target_node_id);
            if reference.language == Language::Nix {
                target.is_some_and(|target| target.file_path == reference.file_path)
            } else {
                !target.is_some_and(|target| target.language == Language::Nix)
            }
        });
        if let Some(name_result) = self.gate_test_suite(name_result, reference, context) {
            candidates.push(name_result);
        }

        if candidates.is_empty() {
            // Defer a chained static-factory/fluent `calls` ref the first pass
            // couldn't resolve — its method may live on a supertype the receiver
            // conforms to, resolvable once implements/extends edges exist
            // (the conformance pass, index.ts:758-768 / #750).
            if reference.reference_kind == EdgeKind::Calls
                && is_chain_language(reference.language)
                && has_chain_shape(&reference.reference_name)
            {
                return (None, Some(DeferredIntent::ChainRef(reference.clone())));
            }
            // PHP `$this->prop->method()` (encoded `this->prop.method`): its
            // method may live on the property's declared supertype, resolvable
            // only once implements/extends edges exist — defer to the same
            // conformance pass (index.ts:925-933 / #1220).
            if reference.reference_kind == EdgeKind::Calls
                && reference.language == Language::Php
                && is_php_property_receiver_shape(&reference.reference_name)
            {
                return (None, Some(DeferredIntent::ChainRef(reference.clone())));
            }
            return (None, None);
        }

        (best_candidate(candidates, reference, context), None)
    }

    fn resolve_cpp_constructor(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        if reference.language != Language::Cpp || reference.reference_kind != EdgeKind::Calls {
            return None;
        }
        let (spelled_type, call_arity) =
            parse_cpp_constructor_reference_name(&reference.reference_name)?;
        // A type named through an alias (`Table::Iterator iter(&table_);` under
        // `typedef SkipList<…> Table;`) constructs the type the alias names,
        // looked up from where the alias wrote it, never an outer class the
        // alias hides (upstream #2399).
        let mut lexical_scope = None;
        let aliased_spelling;
        let spelled_type = if spelled_type.starts_with("::") {
            spelled_type
        } else {
            match crate::cpp_type_aliases::resolve_cpp_aliased_type(
                spelled_type,
                reference,
                context,
            ) {
                crate::cpp_type_aliases::CppAliased::NotAnAlias => spelled_type,
                crate::cpp_type_aliases::CppAliased::Unreadable => return None,
                crate::cpp_type_aliases::CppAliased::Followed(aliased) => {
                    aliased_spelling = aliased
                        .target
                        .iter()
                        .chain(&aliased.rest)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("::");
                    lexical_scope = Some(aliased.scope);
                    aliased_spelling.as_str()
                }
            }
        };
        let base_name = spelled_type
            .rsplit("::")
            .find(|segment| !segment.is_empty())?;

        let owners = context
            .get_nodes_by_name_shared(base_name)
            .into_iter()
            .filter(|candidate| {
                candidate.language == Language::Cpp
                    && matches!(
                        candidate.kind,
                        NodeKind::Class | NodeKind::Struct | NodeKind::Union
                    )
                    && cpp_type_spelling_matches(spelled_type, &candidate.qualified_name)
            })
            .collect::<Vec<_>>();
        let owner = unique_cpp_type_owner(owners, lexical_scope.as_deref(), reference, context)?;
        let constructor_name = format!("{}::{base_name}", owner.qualified_name);
        let constructors = context
            .get_nodes_by_name_shared(base_name)
            .into_iter()
            .filter(|candidate| {
                candidate.language == Language::Cpp
                    && candidate.kind == NodeKind::Method
                    && candidate.qualified_name == constructor_name
            })
            .collect::<Vec<_>>();
        // Brace-init prefers an initializer_list overload over arity, a choice
        // that needs the argument types, so decline (upstream #1839). Upstream
        // declines every form; the port keeps `T x(<literal>, …)`: a literal is
        // never an initializer_list, so a constructor whose FIRST parameter is
        // the list cannot take it, and the rest compete by arity (KEEP-RUST).
        let mut constructors = constructors;
        if constructors.iter().any(|candidate| {
            candidate
                .signature
                .as_deref()
                .is_some_and(mentions_initializer_list)
        }) {
            let list_first_only = constructors.iter().all(|candidate| {
                candidate.signature.as_deref().is_none_or(|signature| {
                    !mentions_initializer_list(signature)
                        || first_parameter_mentions_initializer_list(signature)
                })
            });
            if !list_first_only || !paren_construction_from_a_literal(reference, context) {
                return None;
            }
            constructors.retain(|candidate| {
                !candidate
                    .signature
                    .as_deref()
                    .is_some_and(first_parameter_mentions_initializer_list)
            });
        }
        // A prototype and its out-of-line definition describe one overload:
        // merge their admissible counts, so a default declared on the
        // prototype reaches the definition, then prefer the executable
        // definition. A signature that cannot be read declines the whole set.
        let mut overloads: BTreeMap<String, (Vec<Arc<Node>>, usize, usize)> = BTreeMap::new();
        for candidate in constructors {
            let shape = cpp_constructor_shape(candidate.signature.as_deref()?)?;
            let entry = overloads
                .entry(shape.key)
                .or_insert_with(|| (Vec::new(), shape.min, shape.max));
            entry.1 = entry.1.min(shape.min);
            entry.0.push(candidate);
        }
        let admitting = overloads
            .into_values()
            .filter(|(_, minimum, maximum)| *minimum <= call_arity && call_arity <= *maximum)
            .collect::<Vec<_>>();
        let [(nodes, _, _)] = admitting.as_slice() else {
            return None;
        };
        let definitions = nodes
            .iter()
            .filter(|node| {
                !node
                    .signature
                    .as_deref()
                    .is_some_and(|signature| signature.trim_end().ends_with(';'))
            })
            .collect::<Vec<_>>();
        let targets = if definitions.is_empty() {
            nodes.iter().collect()
        } else {
            definitions
        };
        let [target] = targets.as_slice() else {
            return None;
        };
        Some(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.98,
            ResolvedBy::QualifiedName,
        ))
    }

    /// Resolve a `this.<member>` function_ref against the enclosing class's own
    /// members (same file, function/method kind); a member not on the class
    /// RETURNS [`DeferredIntent::ThisMemberRef`] for the #808 supertype pass
    /// instead of pushing it. Ports `resolveThisMemberFnRef` (index.ts:1210-1248).
    fn resolve_this_member_fn_ref_pure(
        &self,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> (Option<ResolvedRef>, Option<DeferredIntent>) {
        let Some(member) = reference.reference_name.strip_prefix("this.") else {
            return (None, None);
        };
        if member.is_empty() {
            return (None, None);
        }
        let Some(written) = context.get_node_by_id_shared(&reference.from_node_id) else {
            return (None, None);
        };
        // Inside an object literal: its own method's `this` is the object, an
        // arrow member's is the method around the literal (upstream #2363).
        let from_node = crate::object_owners::this_scope_caller(written, context);
        let class_prefix = if matches!(
            from_node.kind,
            NodeKind::Class
                | NodeKind::Struct
                | NodeKind::Union
                | NodeKind::Interface
                | NodeKind::Trait
                | NodeKind::Protocol
                | NodeKind::Enum
                | NodeKind::Module
        ) {
            from_node.qualified_name.clone()
        } else {
            let Some(sep) = from_node.qualified_name.rfind("::") else {
                return (None, None);
            };
            if sep == 0 {
                return (None, None);
            }
            from_node.qualified_name[..sep].to_string()
        };
        let qualified = format!("{class_prefix}::{member}");
        let target = context
            .get_nodes_by_qualified_name_shared(&qualified)
            .into_iter()
            .filter(|n| {
                matches!(n.kind, NodeKind::Function | NodeKind::Method)
                    && n.file_path == reference.file_path
                    && n.id != reference.from_node_id
            })
            .reduce(|a, b| if a.start_line <= b.start_line { a } else { b });
        match target {
            Some(target) => (
                Some(ResolvedRef::new(
                    reference.clone(),
                    target.id.clone(),
                    0.95,
                    ResolvedBy::FunctionRef,
                )),
                None,
            ),
            // Not on the class itself — possibly INHERITED. Retry in the
            // supertype pass once implements/extends edges exist
            // (index.ts:1234-1239).
            None => (None, Some(DeferredIntent::ThisMemberRef(reference.clone()))),
        }
    }

    /// Second pass for `this.<member>` fn-refs whose member wasn't on the
    /// enclosing class itself (#808): once implements/extends edges exist,
    /// NODE-anchored BFS up the supertype graph resolves the member on the
    /// nearest supertype declaring it. Ports `resolveDeferredThisMemberRefs`
    /// (index.ts:1260-1356). Returns the number of newly-created edges.
    pub fn resolve_deferred_this_member_refs(&self, store: &mut Store) -> anyhow::Result<usize> {
        let deferred = std::mem::take(&mut *self.deferred_this_member_refs.lock().unwrap());
        if deferred.is_empty() {
            return Ok(0);
        }

        let mut resolved: Vec<ResolvedRef> = Vec::new();
        let context = self.store_context(store);
        for reference in &deferred {
            let Some(member) = reference.reference_name.strip_prefix("this.") else {
                continue;
            };
            if member.is_empty() {
                continue;
            }
            let Some(written) = context.get_node_by_id_shared(&reference.from_node_id) else {
                continue;
            };
            // An arrow member of an object literal has the `this` of the
            // method around the literal (upstream #2363).
            let from_node = crate::object_owners::this_scope_caller(written, &context);
            // Class-body-level hooks (Ruby) attribute to the CLASS node itself;
            // members strip the member segment (index.ts:1271-1282).
            let class_name = if is_supertype_bearing_or_module(from_node.kind) {
                from_node.name.clone()
            } else {
                let Some(sep) = from_node.qualified_name.rfind("::") else {
                    continue;
                };
                if sep == 0 {
                    continue;
                }
                let class_prefix = &from_node.qualified_name[..sep];
                match class_prefix.rfind("::") {
                    Some(s) => class_prefix[s + 2..].to_string(),
                    None => class_prefix.to_string(),
                }
            };

            if let Some(target) = find_inherited_member(store, &class_name, member, reference) {
                resolved.push(ResolvedRef::new(
                    reference.clone(),
                    target,
                    0.85,
                    ResolvedBy::FunctionRef,
                ));
            }
        }
        drop(context);

        if resolved.is_empty() {
            return Ok(0);
        }
        let edges = self.create_edges(&resolved, store);
        let count = edges.len();
        if !edges.is_empty() {
            store.insert_edges(&edges)?;
        }
        Ok(count)
    }

    /// Second resolution pass for chained static-factory/fluent calls whose
    /// chained method is defined on a SUPERTYPE the receiver's type conforms to
    /// (#750). The first pass can't resolve these because implements/extends
    /// edges aren't built yet; this runs AFTER they are persisted, so
    /// `context.get_supertypes` (and the conformance fallback in
    /// `resolve_method_on_type`) can walk them. Ports
    /// `resolveChainedCallsViaConformance` (index.ts:877-904); drains the
    /// in-memory deferred list ONCE (the resolved rows were already deleted in
    /// pass 1, so re-resolution can't re-insert them). Returns the number of
    /// newly-created edges.
    pub fn resolve_chained_calls_via_conformance(
        &self,
        store: &mut Store,
    ) -> anyhow::Result<usize> {
        let deferred = std::mem::take(&mut *self.deferred_chain_refs.lock().unwrap());
        if deferred.is_empty() {
            return Ok(0);
        }

        let resolved: Vec<ResolvedRef> = {
            let context = self.store_context(store);
            deferred
                .iter()
                .filter_map(|reference| {
                    // PHP `this->prop.method` resolves via match_method_call
                    // (declared-type inference + resolve_method_on_type supertype
                    // walk); `::`-receiver languages (Rust) split on `::`; other
                    // dotted-receiver languages on `.` (index.ts:1129-1138 / #1220).
                    let chain_match = if reference.language == Language::Php
                        && is_php_property_receiver_shape(&reference.reference_name)
                    {
                        match_method_call(reference, &context)
                    } else if is_scoped_chain_language(reference.language) {
                        match_scoped_call_chain(reference, &context)
                    } else {
                        match_dotted_call_chain(reference, &context)
                    };
                    self.gate_language(chain_match, reference, &context)
                })
                .collect()
        };

        if resolved.is_empty() {
            return Ok(0);
        }
        let edges = self.create_edges(&resolved, store);
        let count = edges.len();
        if !edges.is_empty() {
            store.insert_edges(&edges)?;
        }
        Ok(count)
    }

    /// Create edges from resolved references (`createEdges`, `index.ts:1546-1614`).
    pub fn create_edges(&self, resolved: &[ResolvedRef], store: &Store) -> Vec<Edge> {
        // The kind of each node a promotion below asks about, read once: the
        // store does not change while the edges are made.
        let mut kinds: HashMap<String, Option<NodeKind>> = HashMap::new();
        let mut kind_of = |id: &str| -> Option<NodeKind> {
            if let Some(kind) = kinds.get(id) {
                return *kind;
            }
            let kind = match store.node_by_id(id) {
                Ok(Some(node)) => Some(node.kind),
                _ => None,
            };
            kinds.insert(id.to_string(), kind);
            kind
        };
        resolved
            .iter()
            .flat_map(|reference| {
                let shape = reference.edge.as_deref();
                let mut kind = match shape.and_then(|shape| shape.edge_kind) {
                    // The kind a framework resolution gives its edges when it
                    // is not the reference's own (`edgeKind`): a router's
                    // `navigates`.
                    Some(kind) => kind,
                    // A Dart member read runs the getter it links (upstream
                    // #2338's `edgeKind: 'calls'`): `calls` is what callers,
                    // impact and flows follow.
                    None if crate::dart_members::is_dart_member_read(&reference.original) => {
                        EdgeKind::Calls
                    }
                    None => reference.original.reference_kind,
                };

                // Promote extends → implements (index.ts:756-764).
                if kind == EdgeKind::Extends
                    && matches!(
                        kind_of(&reference.target_node_id),
                        Some(NodeKind::Interface | NodeKind::Protocol)
                    )
                    && kind_of(&reference.original.from_node_id).is_some_and(|source| {
                        !matches!(source, NodeKind::Interface | NodeKind::Protocol)
                    })
                {
                    kind = EdgeKind::Implements;
                }

                // Promote calls → instantiates (index.ts:771-776).
                if kind == EdgeKind::Calls
                    && matches!(
                        kind_of(&reference.target_node_id),
                        Some(NodeKind::Class | NodeKind::Struct | NodeKind::Union)
                    )
                {
                    kind = EdgeKind::Instantiates;
                }

                // One reference can name several targets — a navigation whose
                // destination is a conditional reaches every arm. Each becomes
                // its own edge, sharing this resolution's kind and confidence.
                let empty = serde_json::Map::new();
                let mut targets = vec![(
                    reference.target_node_id.as_str(),
                    shape.map_or(&empty, |shape| &shape.metadata),
                )];
                if let Some(shape) = shape {
                    targets.extend(
                        shape
                            .also_targets
                            .iter()
                            .map(|also| (also.target_node_id.as_str(), &also.metadata)),
                    );
                }
                targets
                    .into_iter()
                    .map(|(target, extra)| Edge {
                        id: None,
                        source: reference.original.from_node_id.clone(),
                        target: target.to_string(),
                        kind,
                        metadata: Some(build_edge_metadata(reference, extra)),
                        line: Some(reference.original.line),
                        col: Some(reference.original.column),
                        provenance: None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Resolve all refs in the store and persist the resulting edges
    /// (`resolveAndPersist`, `index.ts:795-821`).
    ///
    /// Reads `unresolved_refs`, resolves them, inserts edges, then deletes the
    /// resolved rows so metrics stay accurate.
    pub fn resolve_and_persist(&mut self, store: &mut Store) -> anyhow::Result<ResolutionResult> {
        let unresolved_refs = store.all_unresolved_refs()?;
        // The wiring references first, persisted, then the rest against
        // their edges (upstream #1789).
        let mut result = empty_resolution();
        for phase in wiring_first(unresolved_refs.clone()) {
            if phase.is_empty() {
                continue;
            }
            // The store is only read while the phase resolves: its edges and
            // rows are written once the context is gone, and no file row
            // moves, so the indexed paths are read once.
            let phase_result = {
                let context = self.store_context(store).with_indexed_files_read_once();
                self.resolve_all(&phase, &context)
            };
            let edges = self.create_edges(&phase_result.resolved, store);
            if !edges.is_empty() {
                store.insert_edges(&edges)?;
            }
            if !phase_result.resolved.is_empty() {
                delete_resolved_rows(store, &phase_result.resolved)?;
            }
            merge_resolution(&mut result, phase_result);
        }
        delete_internal_constructor_rows(store, &unresolved_refs)?;

        // #750 conformance pass for chained calls whose method lives on a
        // supertype, then #808 supertype pass for inherited this.<member> refs —
        // both after the main pass built implements/extends edges (index.ts:384-387).
        self.resolve_chained_calls_via_conformance(store)?;
        self.resolve_deferred_this_member_refs(store)?;

        Ok(result)
    }

    /// Memory-bounded form of [`Self::resolve_and_persist`] (`resolveAndPersistBatched`,
    /// `index.ts:870-953`): reads refs through a rowid cursor in `batch_size` chunks
    /// instead of materializing the whole graph. Byte-equivalence rests on four
    /// invariants: `warm_caches` runs ONCE over the full node set; the cursor reads
    /// refs in ascending rowid order so edges insert in the same global order with
    /// identical autoinc ids; resolved-row deletion is keyed on `unresolved_refs.id`,
    /// so a batch deletes exactly the rows it resolved and can reach neither a
    /// not-yet-read row from a later batch nor a sibling call site sharing its
    /// `(from,name,kind)` tuple (`unresolved_refs` has no UNIQUE constraint, so that
    /// tuple repeats both within and across batches); and only resolved rows are
    /// deleted, leaving the same final `unresolved_refs` table.
    ///
    /// Each chunk's refs are resolved IN PARALLEL via an order-preserving
    /// `par_iter().map().collect()` over a `Sync` [`SnapshotResolutionContext`],
    /// then the results are reassembled SERIALLY in index order — identical to the
    /// serial path. The WHOLE-RUN node snapshot is built LAZILY on first-chunk
    /// entry (AFTER framework extraction has injected its nodes/refs at the call
    /// site); the per-chunk `implements`/`extends` edge map is rebuilt from the
    /// live store before each chunk so `get_supertypes` sees per-chunk edge growth.
    pub fn resolve_and_persist_batched(
        &mut self,
        store: &mut Store,
        batch_size: usize,
    ) -> anyhow::Result<ResolutionResult> {
        self.resolve_and_persist_batched_with_progress(store, batch_size, |_, _| {})
    }

    /// Like [`Self::resolve_and_persist_batched`] but reports progress via
    /// `on_progress(processed, total)` after each chunk, letting a caller drive a
    /// `pos/len` bar without `codegraph-resolve` depending on the bar library.
    /// `total` is the post-framework `unresolved_refs` count; `processed`
    /// accumulates `batch.len()` per chunk (refs PROCESSED — resolved rows are
    /// deleted). `on_progress` never gates or reorders work, so resolution output
    /// stays byte-equivalent to the no-callback path.
    pub fn resolve_and_persist_batched_with_progress(
        &mut self,
        store: &mut Store,
        batch_size: usize,
        on_progress: impl FnMut(u64, u64),
    ) -> anyhow::Result<ResolutionResult> {
        let (result, _telemetry) = self.resolve_and_persist_batched_inner(
            store,
            batch_size,
            resolve_streaming_threshold(),
            codegraph_store::wal_valve_threshold_bytes(),
            on_progress,
            |_| {},
        )?;
        Ok(result)
    }

    /// Like [`Self::resolve_and_persist_batched_with_progress`], with additive
    /// setup/mode/batch observations for diagnostics. The observer is
    /// notification-only and cannot cancel or influence resolution.
    pub fn resolve_and_persist_batched_with_observer(
        &mut self,
        store: &mut Store,
        batch_size: usize,
        on_progress: impl FnMut(u64, u64),
        on_observation: impl FnMut(ResolutionObservation),
    ) -> anyhow::Result<ResolutionResult> {
        let (result, _telemetry) = self.resolve_and_persist_batched_inner(
            store,
            batch_size,
            resolve_streaming_threshold(),
            codegraph_store::wal_valve_threshold_bytes(),
            on_progress,
            on_observation,
        )?;
        Ok(result)
    }

    /// Batched-resolution engine shared by the public wrappers, parameterized on
    /// the streaming-fallback node threshold and the WAL-valve fold size so tests
    /// can force either path and observe [`BatchedRunTelemetry`]. Production always
    /// passes [`resolve_streaming_threshold`] + [`codegraph_store::wal_valve_threshold_bytes`],
    /// so behavior is byte-identical to before this parameterization.
    ///
    /// Two resolution paths produce IDENTICAL ordered output; only the memory
    /// profile differs:
    ///
    /// * SNAPSHOT + rayon (node count `<` threshold — the unchanged default path):
    ///   one whole-graph [`SnapshotResolutionContext`] built lazily on first chunk,
    ///   each chunk resolved in parallel with a forward-folded in-memory adjacency.
    /// * STREAMING FALLBACK (node count `>=` threshold): NO whole-graph snapshot and
    ///   NO `build_edge_adjacency`; each chunk is resolved SERIALLY through a
    ///   per-batch [`StoreResolutionContext`](crate::context::StoreResolutionContext)
    ///   over the LIVE store (bounded LRUs). Because prior batches' `implements`/
    ///   `extends` edges are COMMITTED to the store before the next batch reads it,
    ///   `get_supertypes` sees the same cross-batch edge growth the snapshot path's
    ///   folded adjacency provides — so the resolved graph is byte-identical.
    ///
    /// Both paths share the SAME rowid cursor, `create_edges`→`insert_edges` order,
    /// `delete_resolved_unresolved_refs_up_to` deletion, incomplete-resolution
    /// marker, and post-loop #750/#808 passes.
    pub(crate) fn resolve_and_persist_batched_inner(
        &mut self,
        store: &mut Store,
        batch_size: usize,
        streaming_threshold: usize,
        wal_valve_bytes: u64,
        mut on_progress: impl FnMut(u64, u64),
        mut on_observation: impl FnMut(ResolutionObservation),
    ) -> anyhow::Result<(ResolutionResult, BatchedRunTelemetry)> {
        let mut timings = ResolutionTimings::default();
        let setup_started = Instant::now();
        // Incomplete-resolution marker (#1187): armed BEFORE the first batch and
        // cleared only after the deferred passes complete below. An interrupted
        // run (crash / Ctrl-C / #1122 watchdog kill) leaves it set, so the next
        // `sync` knows to sweep the refs this run never reached into edges.
        store.set_resolution_incomplete()?;

        {
            let context = self.store_context(store);
            self.warm_caches(&context);
        }

        let total_refs = store.unresolved_refs_count()? as u64;
        let mut processed: u64 = 0;

        // Streaming decision made ONCE up front (before the loop) on the current
        // node count, so every batch of a run takes the same path (#1212 port).
        let node_count = store.counts()?.node_count as usize;
        let streaming = node_count >= streaming_threshold;
        let mut telemetry = BatchedRunTelemetry {
            batches: 0,
            streaming,
            wal_checkpoints: 0,
        };
        timings.setup = setup_started.elapsed();
        on_observation(ResolutionObservation::Setup {
            node_count: node_count as u64,
            reference_count: total_refs,
            streaming,
            batch_size,
        });

        // Built lazily on first-chunk entry, AFTER framework extraction injected
        // its nodes — never in `new`/`initialize` (would miss framework nodes).
        // Unused on the streaming path.
        let mut node_snapshot: Option<SnapshotResolutionContext> = None;
        // Implements/Extends adjacency for `get_supertypes`, seeded once from the
        // store and folded forward per chunk. `create_edges` is the sole producer
        // of inheritance edges between chunks, so a chunk seeing edges from chunks
        // 0..N-1 here is byte-identical to a fresh per-chunk store rebuild — but
        // without that rebuild's per-chunk query storm. Holds only Implements/
        // Extends, so it stays small (inheritance edges, not Calls/References).
        let mut base_adjacency: HashMap<String, Vec<crate::snapshot_context::AdjacentEdge>> =
            HashMap::new();

        let mut aggregate = ResolutionResult {
            stats: ResolutionStats {
                total: 0,
                resolved: 0,
                unresolved: 0,
                by_method: std::collections::BTreeMap::new(),
            },
            resolved: Vec::new(),
            unresolved: Vec::new(),
        };

        // The wiring references first, every batch of them persisted, then
        // the rest from the start of the table (upstream #1789).
        let mut reader = BatchReader {
            cursor: 0,
            wiring_phase: true,
            batch_size,
        };
        // Write a resolved batch, count it, and report it.
        let mut finish_batch = |store: &mut Store,
                                batch: &[UnresolvedRef],
                                result: ResolutionResult,
                                edges: &[Edge],
                                timings: &mut ResolutionTimings|
         -> anyhow::Result<()> {
            persist_resolved_batch(
                store,
                batch,
                result,
                edges,
                wal_valve_bytes,
                timings,
                &mut telemetry,
                &mut aggregate,
            )?;
            processed += batch.len() as u64;
            on_observation(ResolutionObservation::BatchComplete {
                batch: telemetry.batches,
                processed,
                total: total_refs,
            });
            on_progress(processed, total_refs);
            Ok(())
        };
        if streaming {
            while let Some(batch) = reader.next(store, &mut timings)? {
                // STREAMING FALLBACK: resolve serially over a per-batch live-store
                // context. Prior batches' inheritance edges are already committed
                // (persisted at the bottom of this loop), so `get_supertypes`
                // reads them straight from the store — no snapshot, no adjacency.
                let started = Instant::now();
                let context = self.store_context(store);
                timings.snapshot += started.elapsed();
                let started = Instant::now();
                let result = self.resolve_all(&batch, &context);
                timings.resolve += started.elapsed();
                drop(context);
                let started = Instant::now();
                let edges = self.create_edges(&result.resolved, store);
                timings.create_edges += started.elapsed();
                finish_batch(store, &batch, result, &edges, &mut timings)?;
            }
        } else {
            // Double buffer (table 9.1 row 2, upstream a2f3c31): batch k+1
            // resolves on the pool while batch k's edges and moved references
            // are written. Batch k's inheritance edges join the adjacency
            // before k+1's context is built, so k+1 sees batches 0..k as the
            // serial loop shows them; k's edges are still inserted before
            // k+1's, and the deferred references are queued in batch order.
            // Resolution reads only `&self` and the snapshot, never the store,
            // so the writes can run beside it.
            let mut resolved = match reader.next(store, &mut timings)? {
                Some(batch) => {
                    let context = self.chunk_context(
                        store,
                        &mut node_snapshot,
                        &mut base_adjacency,
                        &mut timings,
                    )?;
                    let started = Instant::now();
                    let result = self.resolve_chunk_in_pool(&batch, &context);
                    timings.resolve += started.elapsed();
                    Some((batch, result))
                }
                None => None,
            };
            while let Some((batch, result)) = resolved.take() {
                let started = Instant::now();
                let edges = self.create_edges(&result.resolved, store);
                // Fold this chunk's NEW Implements/Extends edges into the
                // adjacency before the next chunk's context is built, so chunk
                // N+1 sees chunks 0..N — the same forward visibility the
                // per-chunk rebuild produced.
                for edge in &edges {
                    if matches!(edge.kind, EdgeKind::Implements | EdgeKind::Extends) {
                        base_adjacency
                            .entry(edge.source.clone())
                            .or_default()
                            .push(crate::snapshot_context::AdjacentEdge::of(edge));
                    }
                }
                timings.create_edges += started.elapsed();
                #[cfg(test)]
                if tests::SERIAL_BATCHES.with(std::cell::Cell::get) {
                    // The loop as it was before the double buffer: write this
                    // batch, then read and resolve the next.
                    finish_batch(store, &batch, result, &edges, &mut timings)?;
                    resolved = match reader.next(store, &mut timings)? {
                        Some(next) => {
                            let context = self.chunk_context(
                                store,
                                &mut node_snapshot,
                                &mut base_adjacency,
                                &mut timings,
                            )?;
                            let started = Instant::now();
                            let result = self.resolve_chunk_in_pool(&next, &context);
                            timings.resolve += started.elapsed();
                            Some((next, result))
                        }
                        None => None,
                    };
                    continue;
                }
                let Some(next) = reader.next(store, &mut timings)? else {
                    finish_batch(store, &batch, result, &edges, &mut timings)?;
                    break;
                };
                let context = self.chunk_context(
                    store,
                    &mut node_snapshot,
                    &mut base_adjacency,
                    &mut timings,
                )?;
                let this: &Self = self;
                let (written, next_result, waited) = std::thread::scope(|scope| {
                    let worker = scope.spawn(|| this.resolve_chunk_in_pool(&next, &context));
                    let written = finish_batch(store, &batch, result, &edges, &mut timings);
                    let waiting = Instant::now();
                    let next_result = worker.join();
                    (written, next_result, waiting.elapsed())
                });
                // The time the loop waited for the next batch's resolution;
                // the rest of it ran beside this batch's writes.
                timings.resolve += waited;
                let next_result =
                    next_result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                written?;
                resolved = Some((next, next_result));
            }
        }

        // #750 conformance pass then #808 supertype pass, after implements/extends
        // edges exist (index.ts:508-511).
        let started = Instant::now();
        self.resolve_chained_calls_via_conformance(store)?;
        timings.conformance = started.elapsed();
        let started = Instant::now();
        self.resolve_deferred_this_member_refs(store)?;
        timings.this_members = started.elapsed();

        // Full pass completed: clear the #1187 marker set at the top.
        store.clear_resolution_incomplete()?;
        on_observation(ResolutionObservation::Timings(timings));

        Ok((aggregate, telemetry))
    }

    /// The resolution context of the next chunk: the node snapshot, built
    /// on the first chunk after framework extraction injected its nodes
    /// (never in `new`/`initialize`, which would miss them), with the
    /// inheritance adjacency of the chunks before it installed.
    fn chunk_context(
        &self,
        store: &Store,
        node_snapshot: &mut Option<SnapshotResolutionContext>,
        base_adjacency: &mut HashMap<String, Vec<crate::snapshot_context::AdjacentEdge>>,
        timings: &mut ResolutionTimings,
    ) -> anyhow::Result<SnapshotResolutionContext> {
        let started = Instant::now();
        let base = match node_snapshot {
            Some(snapshot) => snapshot,
            None => {
                *base_adjacency = (*build_edge_adjacency(store)?).clone();
                node_snapshot.insert(
                    SnapshotResolutionContext::from_store(store, &self.project_root)?
                        .with_max_file_size(self.max_file_size)
                        .with_recorded_namespace_tables(self.recorded_namespace_tables.clone())
                        .with_lua_loaders(Arc::clone(&self.lua_loaders)),
                )
            }
        };
        // Install the adjacency from chunks 0..N-1 BEFORE resolving chunk N
        // (matches the old per-chunk full rebuild's observable state).
        let context = base.with_edge_adjacency(Arc::new(base_adjacency.clone()));
        timings.snapshot += started.elapsed();
        Ok(context)
    }

    /// [`Self::resolve_chunk_parallel`] in the pool
    /// [`Self::with_resolution_pool`] set, or on the calling thread's pool
    /// when none is set.
    fn resolve_chunk_in_pool(
        &self,
        batch: &[UnresolvedRef],
        context: &SnapshotResolutionContext,
    ) -> ResolutionResult {
        match &self.resolution_pool {
            Some(pool) => pool.install(|| self.resolve_chunk_parallel(batch, context)),
            None => self.resolve_chunk_parallel(batch, context),
        }
    }

    /// Resolve one chunk's refs in parallel over the `Sync` snapshot context,
    /// then reassemble SERIALLY in index order — byte-identical to the serial
    /// [`Self::resolve_all`].
    ///
    /// The parallel map is order-preserving (`par_iter().map().collect()`); the
    /// reassembly iterates the collected `Vec` in index order, so resolved-ref
    /// order, `by_method` stats, and the deferred push order all match
    /// the serial batch-slice traversal exactly. `resolve_one_pure` reads `&self`
    /// and the snapshot read-only — no shared mutation inside the map.
    fn resolve_chunk_parallel(
        &self,
        batch: &[UnresolvedRef],
        context: &SnapshotResolutionContext,
    ) -> ResolutionResult {
        let refs: Vec<RefView> = batch.iter().map(to_ref_view).collect();
        let total = refs.len();

        #[cfg(test)]
        self.chunk_threads
            .lock()
            .unwrap()
            .push(rayon::current_num_threads());
        let results: Vec<(Option<ResolvedRef>, Option<DeferredIntent>)> = refs
            .par_iter()
            .map(|reference| self.resolve_one_pure(reference, context))
            .collect();

        let mut resolved: Vec<ResolvedRef> = Vec::new();
        let mut unresolved: Vec<RefView> = Vec::new();
        let mut by_method: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();

        for (reference, (maybe_resolved, deferred)) in refs.iter().zip(results) {
            match deferred {
                Some(DeferredIntent::ChainRef(reference)) => {
                    self.deferred_chain_refs.lock().unwrap().push(reference);
                }
                Some(DeferredIntent::ThisMemberRef(reference)) => {
                    self.deferred_this_member_refs
                        .lock()
                        .unwrap()
                        .push(reference);
                }
                None => {}
            }
            match maybe_resolved {
                Some(result) => {
                    *by_method
                        .entry(result.resolved_by.as_str().to_string())
                        .or_insert(0) += 1;
                    resolved.push(result);
                }
                None if parse_cpp_constructor_reference_name(&reference.reference_name)
                    .is_some() => {}
                None => unresolved.push(reference.clone()),
            }
        }

        ResolutionResult {
            stats: ResolutionStats {
                total,
                resolved: resolved.len(),
                unresolved: unresolved.len(),
                by_method,
            },
            resolved,
            unresolved,
        }
    }

    /// Incremental form of [`Self::resolve_and_persist`] for `sync`.
    ///
    /// Resolves the row-id union of three correctness lanes: all refs from truly
    /// reindexed or whole-file-fallback files, complete groups from refreshed
    /// source sites, and refs selected by changed target names. A physical row
    /// reached through several lanes resolves once; semantically identical rows
    /// with different ids retain their multiplicity. Every queried row must carry
    /// its persisted id or the operation fails before resolution.
    pub fn resolve_incremental_and_persist(
        &mut self,
        store: &mut Store,
        scope_files: &std::collections::HashSet<String>,
        scope_sites: &BTreeSet<ReferenceSite>,
        changed_names: &std::collections::HashSet<String>,
    ) -> anyhow::Result<ResolutionResult> {
        let files: Vec<String> = scope_files.iter().cloned().collect();
        let sites: Vec<ReferenceSite> = scope_sites.iter().cloned().collect();
        let names: Vec<String> = changed_names.iter().cloned().collect();

        let by_files = store.unresolved_refs_by_files(&files)?;
        let by_sites = store.unresolved_refs_by_sites(&sites)?;
        let by_names = store.unresolved_refs_by_names(&names)?;
        // What else waits for one of the names, read in one pass (W5-08): a
        // qualified reference (`User.create`) for its tail's name, which the
        // whole-name lookup above never matches (upstream #1240); a PHP call
        // to a global function written `\helper()` for `helper` in any case,
        // as PHP names functions, and a static call through a class written
        // with a namespace (`F\FirstName::make()`) for the class's or the
        // method's name, however many share the method's tail (W4-PHP-02);
        // and a PHP, Pascal or CFML name in another case (`formatprice()`)
        // for its name in any case (W4-PHP-03).
        let by_retry = store.unresolved_refs_retried_by_names(
            &names,
            NAME_TAIL_RETRY_CEILING,
            &crate::name_matcher::CASE_INSENSITIVE_LANGUAGES,
        )?;
        let scoped = union_persisted_refs([by_files, by_sites, by_names, by_retry])?;

        // The wiring references first, persisted, then the rest against
        // their edges, as a full index orders them (upstream #1789).
        let mut result = empty_resolution();
        for phase in wiring_first(scoped.clone()) {
            if phase.is_empty() {
                continue;
            }
            // The store is only read while the phase resolves: its edges and
            // rows are written once the context is gone, and no file row
            // moves, so the indexed paths are read once.
            let phase_result = {
                let context = self.store_context(store).with_indexed_files_read_once();
                self.resolve_all(&phase, &context)
            };
            let edges = self.create_edges(&phase_result.resolved, store);
            if !edges.is_empty() {
                store.insert_edges(&edges)?;
            }
            if !phase_result.resolved.is_empty() {
                delete_resolved_rows(store, &phase_result.resolved)?;
            }
            merge_resolution(&mut result, phase_result);
        }
        delete_internal_constructor_rows(store, &scoped)?;

        // #750 conformance pass then #808 supertype pass, after implements/extends
        // edges exist (index.ts:508-511).
        self.resolve_chained_calls_via_conformance(store)?;
        self.resolve_deferred_this_member_refs(store)?;

        Ok(result)
    }

    /// Check if a reference is to a built-in / external symbol
    /// (`isBuiltInOrExternal`, `index.ts:982-1081`).
    fn is_built_in_or_external(&self, reference: &RefView) -> bool {
        let name = &reference.reference_name;
        let is_js_ts = has_js_built_ins(reference.language);

        if is_js_ts && js_built_ins().contains(name.as_str()) {
            return true;
        }
        // ArkUI's resource intrinsics (`$r('app.string.x')`,
        // `$rawfile('x.png')`) are the framework's, never a project symbol of
        // the name, such as a checked-in hvigor wrapper's `$r` (upstream
        // #1186).
        if reference.language == Language::ArkTs && matches!(name.as_str(), "$r" | "$rawfile") {
            return true;
        }
        if is_js_ts
            && (name.starts_with("console.")
                || name.starts_with("Math.")
                || name.starts_with("JSON."))
        {
            return true;
        }
        if is_js_ts && react_hooks().contains(name.as_str()) {
            return true;
        }

        if reference.language == Language::Python && python_built_ins().contains(name.as_str()) {
            return true;
        }

        if reference.language == Language::Python {
            if let Some(dot) = name.find('.') {
                if dot > 0 {
                    let receiver = &name[..dot];
                    let method = &name[dot + 1..];
                    if python_built_in_types().contains(receiver) {
                        return true;
                    }
                    if python_built_in_methods().contains(method) {
                        let capitalized = capitalize(receiver);
                        if !self
                            .known_names
                            .as_ref()
                            .is_some_and(|k| k.contains(&capitalized))
                        {
                            return true;
                        }
                    }
                }
            }
            if python_built_in_methods().contains(name.as_str())
                && !self.known_names.as_ref().is_some_and(|k| k.contains(name))
            {
                return true;
            }
        }

        if reference.language == Language::Go {
            if let Some(dot) = name.find('.') {
                if dot > 0 {
                    let pkg = &name[..dot];
                    if go_stdlib_packages().contains(pkg) {
                        return true;
                    }
                }
            }
            if go_built_ins().contains(name.as_str()) {
                return true;
            }
        }

        if reference.language == Language::Pascal {
            if PASCAL_UNIT_PREFIXES.iter().any(|p| name.starts_with(p)) {
                return true;
            }
            if pascal_built_ins().contains(name.as_str()) {
                return true;
            }
        }

        if matches!(reference.language, Language::C | Language::Cpp) {
            // A leading `::` names the global scope: `::std::move` is
            // `std::move`, `::memset` is `memset` (upstream #2445).
            let scoped = name.strip_prefix("::").unwrap_or(name);
            if scoped.starts_with("std::") {
                return true;
            }
            if c_built_ins().contains(scoped) || cpp_built_ins().contains(scoped) {
                return !self.has_any_possible_match(scoped);
            }
        }

        false
    }

    /// Fast pre-filter (`hasAnyPossibleMatch`, `index.ts:579-628`).
    fn has_any_possible_match(&self, name: &str) -> bool {
        self.has_any_possible_match_hiding(name, None)
    }

    /// [`Self::has_any_possible_match`] in a view that hides `hidden`'s class
    /// expressions: the names only their classes and members carry name
    /// nothing there (upstream #2499).
    fn has_any_possible_match_hiding(
        &self,
        name: &str,
        hidden: Option<&crate::js_class_expressions::ClassExpressions>,
    ) -> bool {
        let Some(names) = &self.known_names else {
            return true;
        };
        let only = hidden.map(crate::js_class_expressions::ClassExpressions::only_names);
        let known = Known { names, only };
        if known.contains(name) {
            return true;
        }

        if let Some(dot) = name.find('.') {
            if dot > 0 {
                let receiver = &name[..dot];
                let member = &name[dot + 1..];
                if known.contains(receiver) || known.contains(member) {
                    return true;
                }
                let capitalized = capitalize(receiver);
                if known.contains(&capitalized) {
                    return true;
                }
                if let Some(last_dot) = name.rfind('.') {
                    if last_dot > dot {
                        let tail = &name[last_dot + 1..];
                        if !tail.is_empty() && known.contains(tail) {
                            return true;
                        }
                    }
                }
            }
        }

        if let Some(colon) = name.find("::") {
            if colon > 0 {
                let receiver = &name[..colon];
                let member = &name[colon + 2..];
                if known.contains(receiver) || known.contains(member) {
                    return true;
                }
                if let Some(last_colon) = name.rfind("::") {
                    if last_colon > colon {
                        let tail = &name[last_colon + 2..];
                        if !tail.is_empty() && known.contains(tail) {
                            return true;
                        }
                    }
                }
            }
        }

        if let Some(slash) = name.rfind('/') {
            if slash > 0 {
                let file_name = &name[slash + 1..];
                if known.contains(file_name) {
                    return true;
                }
            }
        }

        false
    }

    /// Language-aware extension of the generic fast pre-filter.
    ///
    /// Lua/Luau method calls use `receiver:method`, while R member calls use
    /// `receiver$method`. Admit those forms when either side is a known project
    /// symbol without interpreting their separators in unrelated languages.
    /// [`Self::has_any_possible_match`] for a language whose names ignore case
    /// (upstream #2141 `hasAnyPossibleMatchIgnoringCase`): the name, or any
    /// `.` / `::` / `->` part of it, lowercased, among the known names
    /// lowercased once.
    fn has_any_possible_match_ignoring_case(&self, name: &str) -> bool {
        let Some(known) = &self.known_names else {
            return true;
        };
        let lower_known = self
            .known_lower_names
            .get_or_init(|| known.iter().map(|name| name.to_lowercase()).collect());
        let lower = name.to_lowercase();
        lower_known.contains(&lower)
            || lower
                .split("::")
                .flat_map(|part| part.split("->"))
                .flat_map(|part| part.split('.'))
                .any(|part| !part.is_empty() && lower_known.contains(part))
    }

    #[cfg(test)]
    fn has_any_possible_match_for(&self, name: &str, language: Language) -> bool {
        self.has_any_possible_match_for_hiding(name, language, None)
    }

    /// [`Self::has_any_possible_match_for`] in a view that hides `hidden`'s
    /// class expressions.
    fn has_any_possible_match_for_hiding(
        &self,
        name: &str,
        language: Language,
        hidden: Option<&crate::js_class_expressions::ClassExpressions>,
    ) -> bool {
        if self.has_any_possible_match_hiding(name, hidden) {
            return true;
        }
        let Some(known) = &self.known_names else {
            return true;
        };

        let separator = match language {
            Language::Lua | Language::Luau => ':',
            Language::R => '$',
            _ => return false,
        };
        let Some((receiver, member)) = name.split_once(separator) else {
            return false;
        };
        if receiver.is_empty()
            || member.is_empty()
            || (separator == ':' && member.starts_with(':'))
            || member.contains(separator)
        {
            return false;
        }

        known.contains(receiver) || known.contains(member)
    }

    /// Does `reference.reference_name` match an import in its file?
    /// (`matchesAnyImport`, `index.ts:635-647`).
    fn matches_any_import(&self, reference: &RefView, context: &dyn ResolutionContext) -> bool {
        let imports = crate::python_globals::scope::imports_for(reference, context);
        imports.iter().any(|imp| {
            imp.local_name == reference.reference_name
                || reference
                    .reference_name
                    .starts_with(&format!("{}.", imp.local_name))
        })
    }

    /// Drop an import/name-strategy result that crosses a language family
    /// (`gateLanguage`, `index.ts:1160-1167`).
    fn gate_language(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        gate_language_match(result, reference, context)
    }

    /// Framework calls carry their own bridge evidence (a Tauri IPC command, a
    /// Godot autoload); every other framework result obeys the code-family
    /// boundary, while config/markup transitions stay open
    /// (`gateFrameworkLanguage`, upstream v1.6.1).
    fn gate_framework_resolver_extension_language(
        &self,
        result: Option<ResolvedRef>,
        reference: &RefView,
        context: &dyn ResolutionContext,
    ) -> Option<ResolvedRef> {
        let result = result?;
        if reference.reference_kind == EdgeKind::Calls {
            return Some(result);
        }
        if let Some(target_language) = self.language_of_target(&result.target_node_id, context)
            && crosses_code_boundary(target_language, reference.language)
        {
            return None;
        }
        Some(result)
    }

    /// Resolve a target node id to its language (`getLanguageFromNodeId`,
    /// `index.ts:1094-1097`); `None` when the node is absent (gate passes through).
    fn language_of_target(
        &self,
        target_node_id: &str,
        context: &dyn ResolutionContext,
    ) -> Option<Language> {
        context
            .get_node_by_id_shared(target_node_id)
            .map(|n| n.language)
    }
}

/// Denormalize a stored [`UnresolvedRef`] into a [`RefView`] (`index.ts:522-531`).
fn to_ref_view(reference: &UnresolvedRef) -> RefView {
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

/// Convert a framework-extracted [`RefView`] back into a stored [`UnresolvedRef`]
/// for persistence (inverse of [`to_ref_view`]).
fn ref_view_to_unresolved(reference: &RefView) -> UnresolvedRef {
    UnresolvedRef {
        id: reference.row_id,
        from_node_id: reference.from_node_id.clone(),
        reference_name: reference.reference_name.clone(),
        reference_kind: reference.reference_kind,
        line: reference.line,
        col: reference.column,
        candidates: None,
        file_path: reference.file_path.clone(),
        language: reference.language,
        is_function_ref: reference.is_function_ref,
        reference_subkind: reference.reference_subkind,
    }
}

/// Build a resolved edge's `metadata` JSON: the target's own metadata from a
/// framework resolution (`href`, the `framework` that made it, …), then
/// `confidence`+`resolvedBy`, plus `fnRef: true` for function-as-value edges
/// (#756, index.ts:824-827) and `subkind` for Godot refs carrying a
/// `reference_subkind`. The base shape (no `fnRef`, no `subkind`) stays
/// byte-identical to the prior output, keeping existing resolved-edge goldens
/// stable.
fn build_edge_metadata(
    reference: &ResolvedRef,
    extra: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    let mut map = extra.clone();
    map.insert(
        "confidence".to_string(),
        serde_json::json!(reference.confidence),
    );
    map.insert(
        "resolvedBy".to_string(),
        serde_json::json!(reference.resolved_by.as_str()),
    );
    if reference.original.is_function_ref {
        map.insert("fnRef".to_string(), serde_json::json!(true));
    }
    if let Some(subkind) = reference.original.reference_subkind {
        map.insert("subkind".to_string(), serde_json::json!(subkind.as_str()));
    }
    serde_json::Value::Object(map)
}

/// Does a `FrameworkResolver`'s `resolve()` read a reference written in
/// `language`? (`getResolvingFrameworks`, upstream #2415): its
/// `resolve_languages`, which default to its `languages`; none = universal.
fn resolves_language(resolver: &dyn FrameworkResolver, language: Language) -> bool {
    resolver
        .resolve_languages()
        .is_none_or(|langs| langs.contains(&language))
}

/// Does a `FrameworkResolver` apply to `language`? (`getApplicableFrameworks`,
/// `frameworks/index.ts:104-111`): no `languages` list = universal.
fn applies_to_language(resolver: &dyn FrameworkResolver, language: Language) -> bool {
    match resolver.languages() {
        None => true,
        Some(langs) => langs.contains(&language),
    }
}

/// SUPERTYPE_BEARING kinds plus `module` (index.ts:1219 / 1273).
fn is_supertype_bearing_or_module(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Union
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::Protocol
            | NodeKind::Enum
            | NodeKind::Module
    )
}

/// NODE-anchored BFS up the supertype graph for an inherited `member`
/// (index.ts:1290-1346). The frontier starts at the class node in the ref's
/// own file (a same-named class elsewhere is wrong); supertypes are followed
/// via implements/extends edges, members looked up via `contains` edges. No
/// name-based unions. Returns the target node id, if any.
fn find_inherited_member(
    store: &Store,
    class_name: &str,
    member: &str,
    reference: &RefView,
) -> Option<String> {
    let by_name = store.nodes_by_name(class_name).unwrap_or_default();
    let mut frontier: Vec<Node> = by_name
        .iter()
        .filter(|n| is_supertype_bearing_or_module(n.kind) && n.file_path == reference.file_path)
        .cloned()
        .collect();
    if frontier.is_empty() {
        frontier = by_name
            .into_iter()
            .filter(|n| {
                is_supertype_bearing_or_module(n.kind)
                    && same_language_family(n.language, reference.language)
            })
            .collect();
    }

    let mut seen: std::collections::HashSet<String> =
        frontier.iter().map(|n| n.id.clone()).collect();

    for _ in 0..5 {
        if frontier.is_empty() {
            return None;
        }
        let mut next: Vec<Node> = Vec::new();
        for type_node in &frontier {
            for kind in [EdgeKind::Implements, EdgeKind::Extends] {
                let edges = store
                    .edges_by_source_kind(&type_node.id, Some(kind))
                    .unwrap_or_default();
                for edge in edges {
                    let Some(super_node) = store.node_by_id(&edge.target).ok().flatten() else {
                        continue;
                    };
                    if !seen.insert(super_node.id.clone()) {
                        continue;
                    }
                    if !is_supertype_bearing_or_module(super_node.kind) {
                        continue;
                    }
                    let contains = store
                        .edges_by_source_kind(&super_node.id, Some(EdgeKind::Contains))
                        .unwrap_or_default();
                    for c in contains {
                        if let Some(m) = store.node_by_id(&c.target).ok().flatten() {
                            if m.name == member
                                && matches!(m.kind, NodeKind::Function | NodeKind::Method)
                                && same_language_family(m.language, reference.language)
                            {
                                return Some(m.id);
                            }
                        }
                    }
                    next.push(super_node);
                }
            }
        }
        frontier = next;
    }
    None
}

/// Return the higher-confidence of two candidates (`reduce` in `index.ts:743-745`).
fn highest_confidence(best: ResolvedRef, curr: ResolvedRef) -> ResolvedRef {
    if curr.confidence > best.confidence {
        curr
    } else {
        best
    }
}

/// The bridges whose answers below `0.9` only fill in (KEEP-RUST, W7-21):
/// they guess a native method by its name alone, and colby's merge let that
/// `0.6` guess beat a weaker match in the reference's own language. A sync
/// re-resolves such an answer when a declaration of its reference's name
/// comes or goes (`codegraph-watch`'s bridge lane).
pub const FILL_IN_BRIDGES: [&str; 2] = [
    crate::frameworks::swift_objc::NAME,
    crate::frameworks::react_native::NAME,
];

/// Whether `candidate` is a [`FILL_IN_BRIDGES`] bridge's answer below `0.9`,
/// by the resolver its edge names.
fn is_fill_in_bridge_answer(candidate: &ResolvedRef) -> bool {
    candidate.confidence < 0.9
        && candidate
            .edge
            .as_ref()
            .and_then(|edge| edge.metadata.get("framework"))
            .and_then(serde_json::Value::as_str)
            .is_some_and(|framework| FILL_IN_BRIDGES.contains(&framework))
}

/// A language as the bridge rule compares it: TypeScript, TSX, JavaScript
/// and JSX are one script language, and every other language is its own,
/// Swift and Objective-C two though name matching takes them for one family.
fn bridge_rule_language(language: Language) -> Language {
    match language {
        Language::Tsx | Language::JavaScript | Language::Jsx => Language::TypeScript,
        other => other,
    }
}

/// The best of a reference's candidates, the most confident and the
/// earlier on a tie (`reduce` in `index.ts:743-745`), after a
/// [`FILL_IN_BRIDGES`] bridge's answer below `0.9` has given way to any
/// other candidate whose target is in the reference's own language, however
/// confident (KEEP-RUST, W7-21): the bridges fill in only where that
/// language has no candidate.
fn best_candidate(
    candidates: Vec<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if candidates.len() < 2 || !candidates.iter().any(is_fill_in_bridge_answer) {
        return candidates.into_iter().reduce(highest_confidence);
    }
    let own = bridge_rule_language(reference.language);
    let in_own_language: Vec<bool> = candidates
        .iter()
        .map(|candidate| {
            context
                .get_node_by_id_shared(&candidate.target_node_id)
                .is_some_and(|target| bridge_rule_language(target.language) == own)
        })
        .collect();
    candidates
        .into_iter()
        .enumerate()
        .filter(|(index, candidate)| {
            !(is_fill_in_bridge_answer(candidate)
                && in_own_language
                    .iter()
                    .enumerate()
                    .any(|(other, &same)| other != *index && same))
        })
        .map(|(_, candidate)| candidate)
        .reduce(highest_confidence)
}

/// Delete resolved rows from `unresolved_refs`
/// (`deleteSpecificResolvedReferences`, `index.ts:811-817`).
fn delete_resolved_rows(store: &mut Store, resolved: &[ResolvedRef]) -> anyhow::Result<()> {
    let row_ids: Vec<i64> = resolved.iter().filter_map(|r| r.original.row_id).collect();
    store.delete_resolved_unresolved_refs(&row_ids)?;
    Ok(())
}

fn delete_internal_constructor_rows(
    store: &mut Store,
    references: &[UnresolvedRef],
) -> anyhow::Result<()> {
    let mut row_ids = references
        .iter()
        .filter(|reference| {
            parse_cpp_constructor_reference_name(&reference.reference_name).is_some()
        })
        .filter_map(|reference| reference.id)
        .collect::<Vec<_>>();
    row_ids.sort_unstable();
    row_ids.dedup();
    if !row_ids.is_empty() {
        store.delete_resolved_unresolved_refs(&row_ids)?;
    }
    Ok(())
}

/// How many qualified references one tail may wake in a sync (upstream's
/// per-name retry ceiling): a tail more share is a name too common for one
/// new definition to settle.
const NAME_TAIL_RETRY_CEILING: usize = 500;

fn union_persisted_refs(
    lanes: impl IntoIterator<Item = Vec<UnresolvedRef>>,
) -> anyhow::Result<Vec<UnresolvedRef>> {
    let mut by_id = BTreeMap::new();
    for lane in lanes {
        for reference in lane {
            let row_id = reference.id.ok_or_else(|| {
                anyhow::anyhow!(
                    "incremental resolution query returned a persisted reference without an id"
                )
            })?;
            by_id.entry(row_id).or_insert(reference);
        }
    }
    Ok(by_id.into_values().collect())
}

/// The project's node names the pre-filter reads, less `only`: the names
/// only hidden class expressions carry (upstream #2499).
struct Known<'k> {
    names: &'k BTreeSet<String>,
    only: Option<&'k std::collections::HashSet<String>>,
}

impl Known<'_> {
    fn contains(&self, name: &str) -> bool {
        self.names.contains(name) && !self.only.is_some_and(|only| only.contains(name))
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn strip_erlang_arity(name: &str) -> &str {
    let Some((base, arity)) = name.rsplit_once('/') else {
        return name;
    };
    if !base.is_empty()
        && (1..=3).contains(&arity.len())
        && arity.bytes().all(|byte| byte.is_ascii_digit())
    {
        base
    } else {
        name
    }
}

/// Where the batched resolution reads its next batch: past `cursor`, the
/// wiring references first, then from the start of the table the rest once
/// they run out (upstream #1789). A batch's writes only remove its own rows,
/// so reading the next one before they land reads the same rows.
struct BatchReader {
    cursor: i64,
    wiring_phase: bool,
    batch_size: usize,
}

impl BatchReader {
    fn next(
        &mut self,
        store: &Store,
        timings: &mut ResolutionTimings,
    ) -> anyhow::Result<Option<Vec<UnresolvedRef>>> {
        loop {
            let started = Instant::now();
            let batch = store.unresolved_refs_batch_by_kinds(
                self.cursor,
                self.batch_size,
                &WIRING_KINDS,
                self.wiring_phase,
            )?;
            timings.read += started.elapsed();
            if batch.is_empty() {
                if self.wiring_phase {
                    self.wiring_phase = false;
                    self.cursor = 0;
                    continue;
                }
                return Ok(None);
            }
            self.cursor = batch
                .iter()
                .filter_map(|reference| reference.id)
                .max()
                .unwrap_or(self.cursor);
            return Ok(Some(batch));
        }
    }
}

/// Write one resolved batch: its edges; the rows it resolved moved to
/// `resolved_refs` (with the C++ constructor references it consumed); and
/// the WAL valve; then add its stats.
#[allow(clippy::too_many_arguments)]
fn persist_resolved_batch(
    store: &mut Store,
    batch: &[UnresolvedRef],
    result: ResolutionResult,
    edges: &[Edge],
    wal_valve_bytes: u64,
    timings: &mut ResolutionTimings,
    telemetry: &mut BatchedRunTelemetry,
    aggregate: &mut ResolutionResult,
) -> anyhow::Result<()> {
    let started = Instant::now();
    if !edges.is_empty() {
        store.insert_edges(edges)?;
    }
    timings.insert_edges += started.elapsed();

    // Per-batch deletion (peak-memory bound on large graphs) is precise
    // because the key is `row_id`: a batch can only delete rows it read, so
    // neither a later batch's row nor a sibling call site sharing this
    // row's (from,name,kind) tuple is reachable from here.
    let started = Instant::now();
    let batch_row_ids: Vec<i64> = result
        .resolved
        .iter()
        .filter_map(|reference| reference.original.row_id)
        .chain(batch.iter().filter_map(|reference| {
            parse_cpp_constructor_reference_name(&reference.reference_name)
                .is_some()
                .then_some(reference.id)
                .flatten()
        }))
        .collect();
    if !batch_row_ids.is_empty() {
        store.delete_resolved_unresolved_refs(&batch_row_ids)?;
    }
    timings.move_refs += started.elapsed();

    // WAL valve in the resolution write loop (#1212 port / resolution-loop
    // half of #1231): fold the WAL back into the main DB once it grows past
    // `wal_valve_bytes`, bounding WAL growth through the resolution tail too
    // — not just spill-replay. TRUNCATE is row-neutral, so index output stays
    // byte-identical. `CODEGRAPH_NO_WAL_DEFER=1` keeps SQLite's default
    // autocheckpoint; the valve is then a cheap size check.
    let started = Instant::now();
    if store.checkpoint_wal_if_over(wal_valve_bytes)? {
        telemetry.wal_checkpoints += 1;
    }
    timings.wal_fold += started.elapsed();

    aggregate.stats.total += result.stats.total;
    aggregate.stats.resolved += result.stats.resolved;
    aggregate.stats.unresolved += result.stats.unresolved;
    for (method, count) in result.stats.by_method {
        *aggregate.stats.by_method.entry(method).or_insert(0) += count;
    }
    telemetry.batches += 1;
    timings.batches += 1;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Run the snapshot path's batches one after the other, each written
        /// before the next is read and resolved, as before the double buffer.
        pub(super) static SERIAL_BATCHES: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }
    use crate::types::ImportMapping;
    use codegraph_core::types::FileRecord;
    use std::collections::HashMap;

    // ---------------------------------------------------------------------
    // Free-function units (no store needed)
    // ---------------------------------------------------------------------

    #[test]
    fn capitalize_units() {
        assert_eq!(capitalize("foo"), "Foo");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("A"), "A");
    }

    #[test]
    fn is_chain_language_covers_members_and_negatives() {
        for lang in [
            Language::Java,
            Language::Kotlin,
            Language::CSharp,
            Language::Swift,
            Language::Rust,
            Language::Go,
            Language::Scala,
            Language::Dart,
            Language::ObjC,
            Language::Pascal,
        ] {
            assert!(is_chain_language(lang), "{lang:?} should chain");
        }
        assert!(!is_chain_language(Language::Python));
        assert!(!is_chain_language(Language::TypeScript));
    }

    #[test]
    fn is_scoped_chain_language_only_rust() {
        assert!(is_scoped_chain_language(Language::Rust));
        assert!(!is_scoped_chain_language(Language::Java));
    }

    #[test]
    fn has_chain_shape_units() {
        assert!(has_chain_shape("foo().bar"));
        assert!(has_chain_shape("a.b().method_1"));
        assert!(!has_chain_shape("plain"));
        // empty inner before "()." fails.
        assert!(!has_chain_shape("().bar"));
        // empty method after "()." fails.
        assert!(!has_chain_shape("foo()."));
        // non-ident method char fails.
        assert!(!has_chain_shape("foo().bar-baz"));
    }

    #[test]
    fn builtin_sets_contain_expected_members() {
        assert!(js_built_ins().contains("console"));
        assert!(react_hooks().contains("useState"));
        assert!(python_built_ins().contains("print"));
        assert!(python_built_in_types().contains("dict"));
        assert!(python_built_in_methods().contains("append"));
        assert!(go_stdlib_packages().contains("fmt"));
        assert!(go_built_ins().contains("make"));
        assert!(pascal_built_ins().contains("WriteLn"));
        assert!(c_built_ins().contains("printf"));
        assert!(cpp_built_ins().contains("cout"));
    }

    #[test]
    fn highest_confidence_picks_greater() {
        let a = resolved_ref("a", 0.5);
        let b = resolved_ref("b", 0.9);
        assert_eq!(highest_confidence(a.clone(), b.clone()).target_node_id, "b");
        // Ties keep the first argument (`best`).
        let c = resolved_ref("c", 0.9);
        assert_eq!(highest_confidence(b, c).target_node_id, "b");
    }

    #[test]
    fn is_supertype_bearing_or_module_units() {
        for k in [
            NodeKind::Class,
            NodeKind::Struct,
            NodeKind::Interface,
            NodeKind::Trait,
            NodeKind::Protocol,
            NodeKind::Enum,
            NodeKind::Module,
        ] {
            assert!(is_supertype_bearing_or_module(k), "{k:?}");
        }
        assert!(!is_supertype_bearing_or_module(NodeKind::Function));
    }

    #[test]
    fn esm_chained_call_is_never_deferred_as_chain_ref() {
        // The receiver-type visibility gate (#1566) installs at ONE site,
        // `match_reference` → `match_method_call`. The #750 conformance pass
        // reaches `match_method_call` on its PHP branch only, and a ref can only
        // reach that pass by being deferred as a `ChainRef` — which requires
        // `is_chain_language`. No ESM language is in it, so gating that pass would
        // be dead code. Pinned here so adding a language cannot silently
        // invalidate the premise.
        for language in crate::types::ESM_LANGUAGES {
            assert!(
                !is_chain_language(language),
                "{language:?} must not defer as a ChainRef, or item 5 needs a second gate site"
            );
        }
        // The languages that DO defer, so this is a discriminating assertion
        // rather than a vacuous one.
        assert!(is_chain_language(Language::Java));
        assert!(is_chain_language(Language::Rust));
    }

    #[test]
    fn to_ref_view_and_back_roundtrip() {
        let stored = UnresolvedRef {
            id: Some(7),
            from_node_id: "from".to_string(),
            reference_name: "X".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 3,
            col: 4,
            candidates: None,
            file_path: "a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: true,
            reference_subkind: None,
        };
        let view = to_ref_view(&stored);
        assert_eq!(view.from_node_id, "from");
        assert_eq!(view.line, 3);
        assert_eq!(view.column, 4);
        assert!(view.is_function_ref);
        assert_eq!(view.row_id, Some(7));
        let back = ref_view_to_unresolved(&view);
        assert_eq!(back.reference_name, "X");
        assert_eq!(back.col, 4);
        assert!(back.is_function_ref);
        assert_eq!(back.id, Some(7));
    }

    #[test]
    fn ref_view_to_unresolved_keeps_framework_ref_row_id_absent() {
        let synthesized = RefView {
            row_id: None,
            from_node_id: "from".to_string(),
            reference_name: "Autoload.ping".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            column: 0,
            file_path: "a.gd".to_string(),
            language: Language::Gdscript,
            is_function_ref: false,
            reference_subkind: None,
        };
        assert_eq!(ref_view_to_unresolved(&synthesized).id, None);
    }

    #[test]
    fn build_edge_metadata_base_and_fn_ref() {
        let mut r = resolved_ref("t", 0.75);
        let base = build_edge_metadata(&r, &serde_json::Map::new());
        assert_eq!(base["confidence"].as_f64(), Some(0.75));
        assert_eq!(base["resolvedBy"].as_str(), Some("import"));
        assert!(base.get("fnRef").is_none());
        r.original.is_function_ref = true;
        let with_fn = build_edge_metadata(&r, &serde_json::Map::new());
        assert_eq!(with_fn["fnRef"].as_bool(), Some(true));
    }

    #[test]
    fn build_edge_metadata_includes_subkind() {
        let mut r = resolved_ref("t", 0.9);
        r.original.reference_subkind = Some(codegraph_core::types::ReferenceSubkind::ScriptAttach);
        let meta = build_edge_metadata(&r, &serde_json::Map::new());
        assert_eq!(meta["subkind"].as_str(), Some("script_attach"));
    }

    #[test]
    fn constructor_argument_scans_see_only_real_syntax() {
        assert!(first_parameter_mentions_initializer_list(
            "(std::initializer_list<int> values)"
        ));
        assert!(first_parameter_mentions_initializer_list(
            "(const std::initializer_list<std::pair<int, int>>& values);"
        ));
        assert!(!first_parameter_mentions_initializer_list(
            "(int a, std::initializer_list<int> rest)"
        ));
        assert!(!first_parameter_mentions_initializer_list("(int one)"));

        assert_eq!(
            cpp_paren_arguments("(1, \"a{\", 'b') rest"),
            Some("1, \"a{\", 'b'")
        );
        assert_eq!(cpp_paren_arguments("(1 /* { */ ) x"), Some("1 /* { */ "));
        assert_eq!(cpp_paren_arguments("(1'000)"), Some("1'000"));
        assert_eq!(cpp_paren_arguments("(\n    1); }"), Some("\n    1"));
        // Any brace could be or build a list: a braced argument, a lambda.
        assert_eq!(cpp_paren_arguments("({1})"), None);
        assert_eq!(cpp_paren_arguments("(f([] { return 1; }))"), None);
        assert_eq!(cpp_paren_arguments("(1"), None);
        assert_eq!(cpp_paren_arguments("x(1)"), None);

        assert_eq!(first_cpp_argument("f(a, b), 2"), "f(a, b)");
        assert_eq!(first_cpp_argument("'a', 2"), "'a'");
        assert_eq!(first_cpp_argument("\",\", 2"), "\",\"");
    }

    #[test]
    fn applies_to_language_universal_and_scoped() {
        assert!(applies_to_language(&ReactLike, Language::TypeScript));
        assert!(!applies_to_language(&ReactLike, Language::Python));
        assert!(applies_to_language(&Universal, Language::Python));
    }

    // ---------------------------------------------------------------------
    // is_built_in_or_external / has_any_possible_match / gates via a resolver
    // ---------------------------------------------------------------------

    #[test]
    fn is_built_in_or_external_js_family() {
        let r = ReferenceResolver::new("/root");
        assert!(r.is_built_in_or_external(&mk_ref(
            "console",
            EdgeKind::Calls,
            Language::TypeScript
        )));
        assert!(r.is_built_in_or_external(&mk_ref(
            "console.log",
            EdgeKind::Calls,
            Language::TypeScript
        )));
        assert!(r.is_built_in_or_external(&mk_ref(
            "Math.max",
            EdgeKind::Calls,
            Language::JavaScript
        )));
        assert!(r.is_built_in_or_external(&mk_ref("useState", EdgeKind::Calls, Language::Tsx)));
        assert!(!r.is_built_in_or_external(&mk_ref(
            "myFunc",
            EdgeKind::Calls,
            Language::TypeScript
        )));
        // Vue, Svelte and Astro components and ArkTS see the same built-ins
        // (upstream #2128).
        assert!(r.is_built_in_or_external(&mk_ref("fetch", EdgeKind::Calls, Language::Svelte)));
        assert!(r.is_built_in_or_external(&mk_ref("console.log", EdgeKind::Calls, Language::Vue)));
        assert!(r.is_built_in_or_external(&mk_ref("Map", EdgeKind::Calls, Language::Astro)));
        assert!(r.is_built_in_or_external(&mk_ref("JSON.parse", EdgeKind::Calls, Language::ArkTs)));
        assert!(!r.is_built_in_or_external(&mk_ref("t", EdgeKind::Calls, Language::Vue)));
    }

    #[test]
    fn a_package_is_outside_only_when_a_manifest_declares_it() {
        use crate::package_manifests::is_declared_outside_package;
        let files = [
            (
                "package.json",
                r#"{"name":"root","dependencies":{"lodash":"^4"}}"#,
            ),
            (
                "frontend/package.json",
                r#"{"name":"frontend","dependencies":{"dayjs":"*","@app/shared":"workspace:*"},"devDependencies":{"@sveltejs/kit":"*"}}"#,
            ),
            (
                "deno/deno.jsonc",
                "{\n  // JSR packages\n  \"imports\": {\"@oak/oak\": \"jsr:@oak/oak@^17\", \"app/\": \"../src/\",},\n}\n",
            ),
            ("kit/package.json", r#"{"name":"@sveltejs/kit"}"#),
        ];
        let ctx = MinimalCtx {
            files: files
                .iter()
                .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
                .collect(),
        };
        let outside = |source: &str, from: &str| is_declared_outside_package(source, from, &ctx);
        // Declared by the file's package.json or an enclosing one.
        assert!(outside("dayjs/plugin/utc", "frontend/pages/a.vue"));
        assert!(outside("lodash", "frontend/pages/a.vue"));
        assert!(outside("lodash", "src/a.ts"));
        assert!(!outside("dayjs", "src/a.ts"));
        // A `workspace:` dependency and the package itself are the project's.
        assert!(!outside("@app/shared", "frontend/pages/a.vue"));
        assert!(!outside("frontend/utils", "frontend/pages/a.vue"));
        // An alias nothing declares stays the project's.
        assert!(!outside("$lib/design", "frontend/pages/a.vue"));
        assert!(!outside("~/composables/store", "frontend/pages/a.vue"));
        // Node built-ins, runtime schemes, `@std/…`, Deno import maps.
        assert!(outside("fs/promises", "src/a.ts"));
        assert!(outside("node:sqlite", "src/a.ts"));
        assert!(outside("@std/assert", "src/a.ts"));
        assert!(outside("@oak/oak", "deno/main.ts"));
        assert!(!outside("app/handlers", "deno/main.ts"));
        // A framework's virtual module, unless the repository is that framework.
        assert!(outside("$app/navigation", "frontend/routes/+page.svelte"));
        assert!(outside("astro:content", "src/pages/a.astro"));
        assert!(!outside("$app/navigation", "kit/src/runtime/a.js"));
    }

    #[test]
    fn is_built_in_or_external_python_receiver_and_method() {
        let r = ReferenceResolver::new("/root");
        // built-in type receiver dict.get.
        assert!(r.is_built_in_or_external(&mk_ref("dict.get", EdgeKind::Calls, Language::Python)));
        // built-in method with unknown capitalized receiver -> external.
        assert!(r.is_built_in_or_external(&mk_ref("x.append", EdgeKind::Calls, Language::Python)));
        // bare built-in.
        assert!(r.is_built_in_or_external(&mk_ref("print", EdgeKind::Calls, Language::Python)));
        // bare built-in method with no known name -> external.
        assert!(r.is_built_in_or_external(&mk_ref("append", EdgeKind::Calls, Language::Python)));
    }

    #[test]
    fn is_built_in_or_external_python_method_known_type_not_external() {
        let mut r = ReferenceResolver::new("/root");
        // If the capitalized receiver IS a known name, x.append is NOT external.
        let mut known = BTreeSet::new();
        known.insert("X".to_string());
        r.known_names = Some(known);
        assert!(!r.is_built_in_or_external(&mk_ref("x.append", EdgeKind::Calls, Language::Python)));
    }

    #[test]
    fn is_built_in_or_external_go_pascal_c_cpp() {
        let mut r = ReferenceResolver::new("/root");
        assert!(r.is_built_in_or_external(&mk_ref("fmt.Println", EdgeKind::Calls, Language::Go)));
        assert!(r.is_built_in_or_external(&mk_ref("make", EdgeKind::Calls, Language::Go)));
        assert!(r.is_built_in_or_external(&mk_ref(
            "System.SysUtils",
            EdgeKind::Imports,
            Language::Pascal
        )));
        assert!(r.is_built_in_or_external(&mk_ref("WriteLn", EdgeKind::Calls, Language::Pascal)));
        assert!(r.is_built_in_or_external(&mk_ref("std::vector", EdgeKind::Calls, Language::Cpp)));
        // A C built-in is external only when it has NO possible match; a warmed
        // (empty) known-set makes has_any_possible_match false, so printf is external.
        r.known_names = Some(BTreeSet::new());
        assert!(r.is_built_in_or_external(&mk_ref("printf", EdgeKind::Calls, Language::C)));
    }

    /// Upstream #2499: where the class expressions are hidden, a name only
    /// they carry is no possible match, alone or as a part of a dotted or
    /// scoped name; every other known name still is.
    #[test]
    fn a_name_only_hidden_class_expressions_carry_is_no_possible_match() {
        let names: BTreeSet<String> = ["HTMLElement", "appendChild", "Formatter"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let only: std::collections::HashSet<String> = ["HTMLElement", "appendChild"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let hidden = Known {
            names: &names,
            only: Some(&only),
        };
        assert!(!hidden.contains("HTMLElement"));
        assert!(!hidden.contains("appendChild"));
        assert!(hidden.contains("Formatter"));
        let whole = Known {
            names: &names,
            only: None,
        };
        assert!(whole.contains("HTMLElement"));
    }

    #[test]
    fn has_any_possible_match_none_known_returns_true() {
        // Without warmed caches, everything is a possible match.
        let r = ReferenceResolver::new("/root");
        assert!(r.has_any_possible_match("anything"));
    }

    #[test]
    fn has_any_possible_match_dotted_scoped_and_slash() {
        let mut r = ReferenceResolver::new("/root");
        let mut known = BTreeSet::new();
        known.insert("Foo".to_string());
        known.insert("bar".to_string());
        known.insert("Widget".to_string());
        known.insert("helper".to_string());
        r.known_names = Some(known);
        // direct.
        assert!(r.has_any_possible_match("Foo"));
        // dotted receiver known.
        assert!(r.has_any_possible_match("Foo.method"));
        // dotted member known.
        assert!(r.has_any_possible_match("obj.bar"));
        // capitalized receiver known (foo -> Foo).
        assert!(r.has_any_possible_match("foo.thing"));
        // scoped receiver/member.
        assert!(r.has_any_possible_match("Widget::render"));
        assert!(r.has_any_possible_match("thing::helper"));
        // slash tail known.
        assert!(r.has_any_possible_match("path/to/Foo"));
        // nothing known.
        assert!(!r.has_any_possible_match("unrelated.symbol"));
    }

    #[test]
    fn has_any_possible_match_ignoring_case_folds_the_name_and_its_parts() {
        // Upstream #2141 (a): a name, or any `.` / `::` / `->` part of it, in
        // any case.
        let mut r = ReferenceResolver::new("/root");
        r.known_names = Some(BTreeSet::from([
            "FormatPrice".to_string(),
            "Money".to_string(),
        ]));
        assert!(r.has_any_possible_match_ignoring_case("formatprice"));
        assert!(r.has_any_possible_match_ignoring_case("x.FORMATPRICE"));
        assert!(r.has_any_possible_match_ignoring_case("money::make"));
        assert!(r.has_any_possible_match_ignoring_case("$a->formatPrice"));
        assert!(!r.has_any_possible_match_ignoring_case("price"));
        // The case-sensitive set alone still drops it.
        assert!(!r.has_any_possible_match("formatprice"));
        // Without warmed caches, everything is a possible match.
        assert!(ReferenceResolver::new("/root").has_any_possible_match_ignoring_case("x"));
    }

    #[test]
    fn has_any_possible_match_language_separators() {
        let mut r = ReferenceResolver::new("/root");
        r.known_names = Some(BTreeSet::from([
            "assignedFn".to_string(),
            "log".to_string(),
        ]));

        assert!(r.has_any_possible_match_for("M:assignedFn", Language::Lua));
        assert!(r.has_any_possible_match_for("M:assignedFn", Language::Luau));
        assert!(r.has_any_possible_match_for("logger$log", Language::R));
        assert!(!r.has_any_possible_match_for("M:assignedFn", Language::TypeScript));
        assert!(!r.has_any_possible_match_for("M:a:b", Language::Lua));
    }

    // ---------------------------------------------------------------------
    // Store-driven: create_edges promotions + resolve_all/persist paths
    // ---------------------------------------------------------------------

    fn temp_db(slug: &str) -> std::path::PathBuf {
        let mut p = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        p.push(format!(
            "codegraph-resolver-ut-{slug}-{}-{nanos}.db",
            std::process::id()
        ));
        p
    }

    #[test]
    fn create_edges_promotes_extends_to_implements_and_calls_to_instantiates() {
        let mut store = Store::open(&temp_db("promote")).expect("open");
        // Interface + non-interface source -> extends promotes to implements.
        let iface = mk_node("interface:I", NodeKind::Interface, "I", "a.ts");
        let cls = mk_node("class:C", NodeKind::Class, "C", "a.ts");
        // A class target for calls->instantiates.
        let target_cls = mk_node("class:D", NodeKind::Class, "D", "a.ts");
        let caller = mk_node("function:f", NodeKind::Function, "f", "a.ts");
        store
            .upsert_nodes(&[
                iface.clone(),
                cls.clone(),
                target_cls.clone(),
                caller.clone(),
            ])
            .expect("upsert");

        let resolver = ReferenceResolver::new("/root");

        let extends = ResolvedRef::new(
            RefView {
                row_id: None,
                from_node_id: cls.id.clone(),
                reference_name: "I".to_string(),
                reference_kind: EdgeKind::Extends,
                line: 1,
                column: 0,
                file_path: "a.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            },
            iface.id.clone(),
            0.9,
            ResolvedBy::Import,
        );
        let calls = ResolvedRef::new(
            RefView {
                row_id: None,
                from_node_id: caller.id.clone(),
                reference_name: "D".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 2,
                column: 0,
                file_path: "a.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            },
            target_cls.id.clone(),
            0.9,
            ResolvedBy::Import,
        );
        let edges = resolver.create_edges(&[extends, calls], &store);
        assert_eq!(edges.len(), 2);
        assert!(edges.iter().any(|e| e.kind == EdgeKind::Implements));
        assert!(edges.iter().any(|e| e.kind == EdgeKind::Instantiates));
    }

    /// A framework resolution's edge shape (upstream `edgeKind`, `metadata`,
    /// `alsoTargets`): the edges take its kind, never promoted, one per
    /// target, each with that target's metadata under the resolution's
    /// `confidence` and `resolvedBy`.
    #[test]
    fn create_edges_draws_a_framework_edge_shape() {
        let mut store = Store::open(&temp_db("edge-shape")).expect("open");
        let caller = mk_node("function:go", NodeKind::Function, "go", "a.tsx");
        // Class-kind targets: a plain `calls` edge to one would be promoted.
        let login = mk_node("class:Login", NodeKind::Class, "Login", "login.tsx");
        let search = mk_node("class:Search", NodeKind::Class, "Search", "search.tsx");
        store
            .upsert_nodes(&[caller.clone(), login.clone(), search.clone()])
            .expect("upsert");
        let resolver = ReferenceResolver::new("/root");
        let href = |value: &str| {
            let mut map = serde_json::Map::new();
            map.insert("href".to_string(), serde_json::json!(value));
            // A key the resolution's own metadata overrides.
            map.insert("confidence".to_string(), serde_json::json!(0.1));
            map
        };
        let mut original = mk_ref("router.push", EdgeKind::Calls, Language::Tsx);
        original.from_node_id = caller.id.clone();
        original.line = 7;
        original.column = 4;
        let navigation = ResolvedRef::new(original, login.id.clone(), 0.9, ResolvedBy::Framework)
            .with_edge(crate::types::EdgeShape {
                edge_kind: Some(EdgeKind::Navigates),
                metadata: href("/login"),
                also_targets: vec![crate::types::AlsoTarget {
                    target_node_id: search.id.clone(),
                    metadata: href("/search"),
                }],
            });

        let edges = resolver.create_edges(&[navigation], &store);
        let drawn: Vec<String> = edges
            .iter()
            .map(|edge| {
                let metadata = edge.metadata.as_ref().expect("metadata");
                format!(
                    "{} {} {} {} {} {:?}:{:?}",
                    edge.target,
                    edge.kind.as_str(),
                    metadata["href"].as_str().unwrap(),
                    metadata["confidence"],
                    metadata["resolvedBy"].as_str().unwrap(),
                    edge.line,
                    edge.col,
                )
            })
            .collect();
        assert_eq!(
            drawn,
            [
                format!(
                    "{} navigates /login 0.9 framework Some(7):Some(4)",
                    login.id
                ),
                format!(
                    "{} navigates /search 0.9 framework Some(7):Some(4)",
                    search.id
                ),
            ]
        );
        assert!(edges.iter().all(|edge| edge.source == caller.id));
    }

    #[test]
    fn extends_ref_judged_before_implements_promotion() {
        // `create_edges` promotes `Extends` → `Implements` when the target is an
        // interface, so the kind gate must judge the reference kind as EXTRACTED.
        // Reading the post-promotion kind would test the wrong thing entirely.
        let mut store = Store::open(&temp_db("promote-order")).expect("open");
        let iface = mk_node("interface:I", NodeKind::Interface, "I", "a.ts");
        let member = mk_node("enum_member:I", NodeKind::EnumMember, "I", "a.ts");
        let cls = mk_node("class:C", NodeKind::Class, "C", "a.ts");
        store
            .upsert_nodes(&[iface.clone(), member.clone(), cls.clone()])
            .expect("upsert");
        let resolver = ReferenceResolver::new("/root");
        let context = crate::context::StoreResolutionContext::new(&store, "/root");

        let extends_ref = RefView {
            row_id: None,
            from_node_id: cls.id.clone(),
            reference_name: "I".to_string(),
            reference_kind: EdgeKind::Extends,
            line: 1,
            column: 0,
            file_path: "a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        let to_member = ResolvedRef::new(
            extends_ref.clone(),
            member.id.clone(),
            0.9,
            ResolvedBy::ExactMatch,
        );
        let to_iface = ResolvedRef::new(extends_ref, iface.id.clone(), 0.9, ResolvedBy::ExactMatch);

        assert!(
            resolver
                .gate_target_kind(Some(to_member.clone()), &to_member.original, &context)
                .is_none(),
            "an Extends ref must be judged against the supertype set, and an enum member fails it"
        );
        assert!(
            resolver
                .gate_target_kind(Some(to_iface.clone()), &to_iface.original, &context)
                .is_some(),
            "an interface target passes the supertype set and only THEN promotes"
        );
        let edges = resolver.create_edges(&[to_iface], &store);
        assert_eq!(edges.len(), 1);
        assert_eq!(
            edges[0].kind,
            EdgeKind::Implements,
            "promotion still happens after the gate"
        );
    }

    #[test]
    fn resolve_all_reports_stats_and_skips_built_ins() {
        let mut store = Store::open(&temp_db("resolveall")).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        store
            .upsert_nodes(std::slice::from_ref(&add))
            .expect("upsert");
        let mut resolver = ReferenceResolver::new("/root");

        let refs = vec![
            // resolvable by name match.
            UnresolvedRef {
                id: Some(1),
                from_node_id: "function:caller".to_string(),
                reference_name: "add".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 1,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            },
            // built-in, skipped (unresolved).
            UnresolvedRef {
                id: Some(2),
                from_node_id: "function:caller".to_string(),
                reference_name: "console".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 2,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            },
        ];
        let ctx = crate::context::StoreResolutionContext::new(&store, "/root");
        let result = resolver.resolve_all(&refs, &ctx);
        assert_eq!(result.stats.total, 2);
        assert_eq!(result.stats.resolved, 1);
        assert_eq!(result.stats.unresolved, 1);
    }

    #[test]
    fn resolve_and_persist_batched_matches_serial_edge_count() {
        // Build the same tiny graph twice; the serial and batched persist paths
        // must produce the same number of resolved edges.
        let serial = run_persist(false);
        let batched = run_persist(true);
        assert_eq!(serial, batched);
        assert!(serial > 0, "expected at least one resolved edge");
    }

    /// A bridge that resolves `bridge.call` to two targets, the way a router
    /// resolves a conditional navigation.
    struct Bridge;
    impl FrameworkResolver for Bridge {
        fn name(&self) -> &str {
            "bridge"
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn claims_reference(&self, name: &str) -> bool {
            name == "bridge.call"
        }
        fn resolve(&self, r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            (r.reference_name == "bridge.call").then(|| {
                ResolvedRef::new(
                    r.clone(),
                    "function:native".to_string(),
                    0.95,
                    ResolvedBy::Framework,
                )
                .with_edge(crate::types::EdgeShape {
                    also_targets: vec![crate::types::AlsoTarget {
                        target_node_id: "function:fallback".to_string(),
                        metadata: serde_json::Map::new(),
                    }],
                    ..Default::default()
                })
            })
        }
    }

    /// Upstream #2159: the edge a framework resolver made to its target names
    /// that resolver in `metadata.framework`, on the serial and the batched
    /// path; an also-target's edge keeps its own metadata, and a resolution no
    /// framework made names none.
    #[test]
    fn a_framework_resolved_edge_names_its_resolver() {
        for batched in [false, true] {
            let mut store = Store::open(&temp_db("framework-name")).expect("open");
            let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
            let native = mk_node("function:native", NodeKind::Function, "native", "n.ts");
            let fallback = mk_node("function:fallback", NodeKind::Function, "fallback", "f.ts");
            let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
            for file in ["app.ts", "n.ts", "f.ts", "math.ts"] {
                store.upsert_file(&file_rec(file)).expect("file");
            }
            store
                .upsert_nodes(&[caller.clone(), native, fallback, add])
                .expect("nodes");
            let reference = |name: &str, line: i64| UnresolvedRef {
                id: None,
                from_node_id: caller.id.clone(),
                reference_name: name.to_string(),
                reference_kind: EdgeKind::Calls,
                line,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            };
            store
                .insert_unresolved_refs(&[reference("bridge.call", 1), reference("add", 2)])
                .expect("refs");
            let mut resolver = ReferenceResolver::new("/root");
            resolver.framework_resolver_extensions = vec![Box::new(Bridge)];
            if batched {
                resolver
                    .resolve_and_persist_batched(&mut store, 10)
                    .expect("batched");
            } else {
                resolver.resolve_and_persist(&mut store).expect("serial");
            }
            let mut named: Vec<String> = store
                .edges_by_source_kind(&caller.id, Some(EdgeKind::Calls))
                .expect("edges")
                .into_iter()
                .map(|edge| {
                    let metadata = edge.metadata.expect("metadata");
                    format!(
                        "{} {} {}",
                        edge.target,
                        metadata["resolvedBy"].as_str().unwrap_or("-"),
                        metadata
                            .get("framework")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("-"),
                    )
                })
                .collect();
            named.sort();
            assert_eq!(
                named,
                [
                    "function:add exact-match -",
                    "function:fallback framework -",
                    "function:native framework bridge",
                ],
                "batched: {batched}"
            );
        }
    }

    /// Claims `Ghost.call` for Scala references only.
    struct ScalaClaimer;
    impl FrameworkResolver for ScalaClaimer {
        fn name(&self) -> &str {
            "scala-claimer"
        }
        fn languages(&self) -> Option<&[Language]> {
            Some(&[Language::Scala])
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn claims_reference(&self, name: &str) -> bool {
            name == "Ghost.call"
        }
        fn resolve(&self, _r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            None
        }
    }

    /// Resolves `Ghost.call` in any language, claiming nothing.
    struct GhostTarget;
    impl FrameworkResolver for GhostTarget {
        fn name(&self) -> &str {
            "ghost-target"
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            (r.reference_name == "Ghost.call").then(|| {
                ResolvedRef::new(
                    r.clone(),
                    "function:native".to_string(),
                    0.95,
                    ResolvedBy::Framework,
                )
            })
        }
    }

    /// Links a binding's `key.name` to the base file's key at 0.75, as
    /// Spring does when several files define it.
    struct ProfilePick;
    impl FrameworkResolver for ProfilePick {
        fn name(&self) -> &str {
            "profile-pick"
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            (r.reference_name == "key.name").then(|| {
                ResolvedRef::new(
                    r.clone(),
                    "constant:base".to_string(),
                    0.75,
                    ResolvedBy::Framework,
                )
            })
        }
    }

    /// A Spring binding's reference takes the framework resolvers' answer
    /// alone, below 0.9 too: name matching would link it to the binding node
    /// itself, named as its key. Another node's reference by the same name
    /// still goes through name matching.
    #[test]
    fn a_spring_binding_s_reference_takes_only_the_framework_s_answer() {
        let mut store = Store::open(&temp_db("spring-binding")).expect("open");
        let bound = mk_node2(
            "spring-value:J.java:1:key.name",
            NodeKind::Constant,
            "key.name",
            "J.java",
            Language::Java,
        );
        let unbound = mk_node2(
            "spring-cp:J.java:2:other.key",
            NodeKind::Constant,
            "other.key",
            "J.java",
            Language::Java,
        );
        let method = mk_node2(
            "method:run",
            NodeKind::Method,
            "run",
            "J.java",
            Language::Java,
        );
        let base = mk_node2(
            "constant:base",
            NodeKind::Constant,
            "name",
            "application.yml",
            Language::Yaml,
        );
        for file in ["J.java", "application.yml"] {
            store.upsert_file(&file_rec(file)).expect("file");
        }
        store
            .upsert_nodes(&[bound.clone(), unbound.clone(), method.clone(), base])
            .expect("nodes");
        let reference = |from: &Node, name: &str| UnresolvedRef {
            id: None,
            from_node_id: from.id.clone(),
            reference_name: name.to_string(),
            reference_kind: EdgeKind::References,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "J.java".to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                reference(&bound, "key.name"),
                reference(&unbound, "other.key"),
                reference(&method, "key.name"),
            ])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.framework_resolver_extensions = vec![Box::new(ProfilePick)];
        resolver.resolve_and_persist(&mut store).expect("resolve");
        let targets = |from: &Node| -> Vec<String> {
            store
                .edges_by_source_kind(&from.id, Some(EdgeKind::References))
                .expect("edges")
                .into_iter()
                .map(|edge| edge.target)
                .collect()
        };
        assert_eq!(targets(&bound), ["constant:base"]);
        assert!(targets(&unbound).is_empty(), "{:?}", targets(&unbound));
        assert_eq!(targets(&method), [bound.id.as_str()]);
    }

    /// A Play routes line's action is Play's alone: with no framework
    /// answer (Play leaves two controllers at one distance), name matching
    /// does not guess it, while the same name a Scala call writes resolves
    /// by its qualified name (KEEP-RUST).
    #[test]
    fn a_play_routes_line_takes_only_the_framework_s_answer() {
        let mut store = Store::open(&temp_db("play-routes-gate")).expect("open");
        let class = mk_node2(
            "class:home",
            NodeKind::Class,
            "HomeController",
            "app/HomeController.scala",
            Language::Scala,
        );
        let mut index = mk_node2(
            "method:index",
            NodeKind::Method,
            "index",
            "app/HomeController.scala",
            Language::Scala,
        );
        index.qualified_name = "HomeController::index".to_string();
        let route = mk_node2(
            "route:conf/routes:1:GET:/",
            NodeKind::Route,
            "GET /",
            "conf/routes",
            Language::Scala,
        );
        let boot = mk_node2(
            "method:run",
            NodeKind::Method,
            "run",
            "app/Boot.scala",
            Language::Scala,
        );
        for file in ["app/HomeController.scala", "conf/routes", "app/Boot.scala"] {
            store.upsert_file(&file_rec(file)).expect("file");
        }
        store
            .upsert_nodes(&[class, index.clone(), route.clone(), boot.clone()])
            .expect("nodes");
        let reference = |from: &Node, kind: EdgeKind| UnresolvedRef {
            id: None,
            from_node_id: from.id.clone(),
            reference_name: "HomeController.index".to_string(),
            reference_kind: kind,
            line: 1,
            col: 0,
            candidates: None,
            file_path: from.file_path.clone(),
            language: Language::Scala,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                reference(&route, EdgeKind::References),
                reference(&boot, EdgeKind::Calls),
            ])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.resolve_and_persist(&mut store).expect("resolve");
        let targets = |from: &Node, kind: EdgeKind| -> Vec<String> {
            store
                .edges_by_source_kind(&from.id, Some(kind))
                .expect("edges")
                .into_iter()
                .map(|edge| edge.target)
                .collect()
        };
        assert!(
            targets(&route, EdgeKind::References).is_empty(),
            "{:?}",
            targets(&route, EdgeKind::References)
        );
        assert_eq!(targets(&boot, EdgeKind::Calls), [index.id.as_str()]);
    }

    /// Upstream `frameworksFor` (#2415) in the pre-filter: a claim passes a
    /// reference past the existence check only when the claiming resolver
    /// reads the reference's language.
    #[test]
    fn only_a_resolver_reading_the_language_claims_past_the_pre_filter() {
        let mut store = Store::open(&temp_db("claim-language")).expect("open");
        let script = mk_node("function:ts", NodeKind::Function, "ts", "app.ts");
        let scala = mk_node("function:sc", NodeKind::Function, "sc", "App.scala");
        let native = mk_node("function:native", NodeKind::Function, "native", "n.ts");
        for file in ["app.ts", "App.scala", "n.ts"] {
            store.upsert_file(&file_rec(file)).expect("file");
        }
        store
            .upsert_nodes(&[script.clone(), scala.clone(), native])
            .expect("nodes");
        let reference = |from: &Node, file: &str, language: Language| UnresolvedRef {
            id: None,
            from_node_id: from.id.clone(),
            reference_name: "Ghost.call".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: file.to_string(),
            language,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[
                reference(&script, "app.ts", Language::TypeScript),
                reference(&scala, "App.scala", Language::Scala),
            ])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.framework_resolver_extensions =
            vec![Box::new(ScalaClaimer), Box::new(GhostTarget)];
        resolver.resolve_and_persist(&mut store).expect("resolve");
        let targets = |from: &Node| -> Vec<String> {
            store
                .edges_by_source_kind(&from.id, Some(EdgeKind::Calls))
                .expect("edges")
                .into_iter()
                .map(|edge| edge.target)
                .collect()
        };
        assert_eq!(targets(&scala), ["function:native"]);
        assert!(targets(&script).is_empty());
    }

    fn run_persist(batched: bool) -> usize {
        let slug = if batched { "batched" } else { "serial" };
        let mut store = Store::open(&temp_db(slug)).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
        store.upsert_file(&file_rec("math.ts")).expect("file");
        store.upsert_file(&file_rec("app.ts")).expect("file");
        store
            .upsert_nodes(&[add.clone(), caller.clone()])
            .expect("nodes");
        store
            .insert_unresolved_refs(&[UnresolvedRef {
                id: None,
                from_node_id: caller.id.clone(),
                reference_name: "add".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 1,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            }])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        if batched {
            resolver
                .resolve_and_persist_batched(&mut store, 10)
                .expect("batched");
        } else {
            resolver.resolve_and_persist(&mut store).expect("serial");
        }
        store
            .edges_by_source_kind(&caller.id, Some(EdgeKind::Calls))
            .expect("edges")
            .len()
    }

    // -----------------------------------------------------------------
    // #1212 PORT: streaming-fallback dual-path equivalence + WAL valve
    // -----------------------------------------------------------------

    fn fresh_fixture_dir(slug: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("cg-stream-{slug}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).expect("mkdir fixture");
        dir
    }

    /// Write the cross-batch inheritance fixture used by the dual-path test:
    /// `Sub extends Base`, `Base` owns `ping()`, and `App.run` calls
    /// `sub.ping()`. Resolving `sub.ping()` requires the `Sub -> Base` extends
    /// edge to already be persisted — the exact cross-batch-visibility property
    /// the streaming fallback must uphold via the live store.
    fn write_cross_batch_fixture(dir: &std::path::Path) -> Vec<&'static str> {
        std::fs::write(
            dir.join("src/Base.java"),
            "class Base {\n    public void ping() {}\n}\n",
        )
        .expect("write Base.java");
        std::fs::write(dir.join("src/Sub.java"), "class Sub extends Base {}\n")
            .expect("write Sub.java");
        std::fs::write(
            dir.join("src/App.java"),
            "class App {\n    void run() {\n        Sub sub = new Sub();\n        sub.ping();\n    }\n}\n",
        )
        .expect("write App.java");
        // Insertion order fixes rowid order: Sub.java (the `extends` ref) BEFORE
        // App.java (the `sub.ping()` call), so with batch_size 1 the extends edge
        // resolves in an earlier batch than the call that consumes it.
        vec!["src/Base.java", "src/Sub.java", "src/App.java"]
    }

    fn index_java_fixture(
        slug: &str,
        root: &std::path::Path,
        relative_files: &[&str],
    ) -> (Store, std::path::PathBuf) {
        let db = temp_db(slug);
        let mut store = Store::open(&db).expect("open store");
        for &relative in relative_files {
            let result = codegraph_extract::extract_file(root, relative).expect("extract");
            store
                .upsert_file(&FileRecord {
                    path: relative.to_string(),
                    content_hash: "fixture".to_string(),
                    language: Language::Java,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: Vec::new(),
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
            store.insert_edges(&result.edges).expect("insert edges");
            store
                .insert_unresolved_refs(&result.unresolved_references)
                .expect("insert refs");
        }
        (store, db)
    }

    /// Ordered, byte-comparable dump of the whole resolved graph.
    fn dump_graph(store: &Store) -> (String, String, String) {
        let nodes = store
            .all_nodes()
            .expect("all_nodes")
            .iter()
            .map(|n| format!("{}|{:?}|{}|{}", n.id, n.kind, n.name, n.file_path))
            .collect::<Vec<_>>()
            .join("\n");
        let edges = store
            .all_edges()
            .expect("all_edges")
            .iter()
            .map(|e| format!("{}|{:?}|{}", e.source, e.kind, e.target))
            .collect::<Vec<_>>()
            .join("\n");
        let mut refs = store
            .all_unresolved_refs()
            .expect("all_unresolved_refs")
            .iter()
            .map(|r| {
                format!(
                    "{}|{}|{:?}|{}:{}",
                    r.from_node_id, r.reference_name, r.reference_kind, r.line, r.col
                )
            })
            .collect::<Vec<_>>();
        refs.sort();
        (nodes, edges, refs.join("\n"))
    }

    #[test]
    fn streaming_fallback_matches_snapshot_across_multiple_batches() {
        let dir = fresh_fixture_dir("dualpath");
        let files = write_cross_batch_fixture(&dir);
        let root = dir.to_string_lossy().to_string();

        // Force batch_size 1 so resolution splits across >=2 batches.
        let (mut snap_store, snap_db) = index_java_fixture("dualpath-snap", &dir, &files);
        let mut snap_resolver = ReferenceResolver::new(root.clone());
        let (_snap_result, snap_tel) = snap_resolver
            .resolve_and_persist_batched_inner(
                &mut snap_store,
                1,
                usize::MAX,
                u64::MAX,
                |_, _| {},
                |_| {},
            )
            .expect("snapshot path");

        let (mut stream_store, stream_db) = index_java_fixture("dualpath-stream", &dir, &files);
        let mut stream_resolver = ReferenceResolver::new(root.clone());
        let (_stream_result, stream_tel) = stream_resolver
            .resolve_and_persist_batched_inner(&mut stream_store, 1, 0, u64::MAX, |_, _| {}, |_| {})
            .expect("streaming path");

        assert!(
            !snap_tel.streaming,
            "usize::MAX threshold must keep the snapshot path"
        );
        assert!(
            stream_tel.streaming,
            "threshold 0 must take the streaming fallback"
        );
        assert!(
            snap_tel.batches >= 2,
            "expected >=2 batches on the snapshot path, got {}",
            snap_tel.batches
        );
        assert!(
            stream_tel.batches >= 2,
            "expected >=2 batches on the streaming path, got {}",
            stream_tel.batches
        );

        let snap_dump = dump_graph(&snap_store);
        let stream_dump = dump_graph(&stream_store);
        assert_eq!(snap_dump.0, stream_dump.0, "nodes differ between paths");
        assert_eq!(snap_dump.1, stream_dump.1, "edges differ between paths");
        assert_eq!(
            snap_dump.2, stream_dump.2,
            "unresolved_refs differ between paths"
        );

        // Prove the cross-batch edge was actually consumed: `sub.ping()` (a later
        // batch) resolved to `Base::ping` only because the `Sub -> Base` extends
        // edge (an earlier batch) was visible. Both paths must show the Extends
        // edge AND a Calls edge landing on the Base.ping method.
        let has_extends = stream_store
            .all_edges()
            .expect("edges")
            .iter()
            .any(|e| e.kind == EdgeKind::Extends);
        assert!(has_extends, "expected a persisted Sub -> Base extends edge");
        let ping_id = stream_store
            .all_nodes()
            .expect("nodes")
            .into_iter()
            .find(|n| n.kind == NodeKind::Method && n.name == "ping")
            .map(|n| n.id)
            .expect("Base.ping method node");
        let ping_consumed = stream_store
            .all_edges()
            .expect("edges")
            .iter()
            .any(|e| e.kind == EdgeKind::Calls && e.target == ping_id);
        assert!(
            ping_consumed,
            "sub.ping() must resolve to Base.ping via the cross-batch extends edge"
        );

        let _ = std::fs::remove_file(&snap_db);
        let _ = std::fs::remove_file(&stream_db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every row of `table` with every column, in rowid order.
    fn table_rows(store: &Store, table: &str) -> Vec<String> {
        let mut stmt = store
            .connection()
            .prepare(&format!("SELECT rowid, * FROM {table} ORDER BY rowid"))
            .expect("prepare the table dump");
        let columns = stmt.column_count();
        let mut rows = stmt.query([]).expect("dump the table");
        let mut dumped = Vec::new();
        while let Some(row) = rows.next().expect("read a row") {
            let fields: Vec<String> = (0..columns)
                .map(|column| {
                    let value = row.get_ref(column).expect("read a column");
                    value
                        .as_str()
                        .map(|text| format!("{text:?}"))
                        .unwrap_or_else(|_| format!("{value:?}"))
                })
                .collect();
            dumped.push(fields.join("|"));
        }
        dumped
    }

    /// Table 9.1 row 2 (upstream a2f3c31): with batch k+1 resolving while
    /// batch k is written, every table is what the loop writing each batch
    /// before reading the next writes, row ids included, for batches of 1, 2
    /// and 3 over the cross-batch inheritance fixture: `sub.ping()` reaches
    /// `Base.ping` only through the `extends` edge an earlier batch resolved.
    #[test]
    fn double_buffered_batches_write_what_the_serial_loop_writes() {
        let dir = fresh_fixture_dir("doublebuffer");
        let files = write_cross_batch_fixture(&dir);
        let root = dir.to_string_lossy().to_string();
        for batch_size in [1, 2, 3] {
            let run = |label: &str, serial: bool| {
                let (mut store, db) =
                    index_java_fixture(&format!("dbuf-{label}-{batch_size}"), &dir, &files);
                SERIAL_BATCHES.with(|flag| flag.set(serial));
                let outcome = ReferenceResolver::new(root.clone())
                    .resolve_and_persist_batched_inner(
                        &mut store,
                        batch_size,
                        usize::MAX,
                        u64::MAX,
                        |_, _| {},
                        |_| {},
                    );
                SERIAL_BATCHES.with(|flag| flag.set(false));
                let (_, telemetry) = outcome.expect("batched resolution");
                let tables: Vec<Vec<String>> =
                    ["nodes", "edges", "unresolved_refs", "resolved_refs"]
                        .iter()
                        .map(|table| table_rows(&store, table))
                        .collect();
                drop(store);
                let _ = std::fs::remove_file(&db);
                (telemetry, tables)
            };
            let (piped, piped_tables) = run("piped", false);
            let (serial, serial_tables) = run("serial", true);
            assert!(!piped.streaming, "the snapshot path runs");
            assert!(
                piped.batches >= 2,
                "batch size {batch_size} splits the fixture, got {} batches",
                piped.batches
            );
            assert_eq!(piped.batches, serial.batches);
            for (table, (piped, serial)) in ["nodes", "edges", "unresolved_refs", "resolved_refs"]
                .iter()
                .zip(piped_tables.iter().zip(&serial_tables))
            {
                assert_eq!(piped, serial, "{table} with batches of {batch_size}");
            }
            assert!(
                piped_tables[1]
                    .iter()
                    .any(|edge| edge.contains("\"calls\"")),
                "the fixture resolves calls: {:?}",
                piped_tables[1]
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With a resolution pool, every chunk resolves in it, the chunks
    /// resolved beside the writes of the one before them too: each sees the
    /// pool's threads, not the global pool's. Without one, each resolves on
    /// the global pool, as the calling thread belongs to no other.
    #[test]
    fn a_resolution_pool_resolves_every_chunk() {
        let dir = fresh_fixture_dir("resolutionpool");
        let files = write_cross_batch_fixture(&dir);
        let root = dir.to_string_lossy().to_string();
        let global = rayon::current_num_threads();
        // A size the global pool cannot have.
        let size = global + 1;
        let pool = Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(size)
                .build()
                .expect("build the resolution pool"),
        );
        for (label, pool, expected) in [("pooled", Some(pool), size), ("global", None, global)] {
            let (mut store, db) = index_java_fixture(&format!("pool-{label}"), &dir, &files);
            let mut resolver = ReferenceResolver::new(root.clone());
            if let Some(pool) = pool {
                resolver = resolver.with_resolution_pool(pool);
            }
            let (_, telemetry) = resolver
                .resolve_and_persist_batched_inner(
                    &mut store,
                    1,
                    usize::MAX,
                    u64::MAX,
                    |_, _| {},
                    |_| {},
                )
                .expect("batched resolution");
            assert!(!telemetry.streaming, "the snapshot path runs");
            assert!(
                telemetry.batches >= 3,
                "batches of 1 resolve chunks beside writes, got {} batches",
                telemetry.batches
            );
            let seen = resolver.chunk_threads.lock().unwrap().clone();
            assert_eq!(seen.len(), telemetry.batches, "{label}: {seen:?}");
            assert!(
                seen.iter().all(|&threads| threads == expected),
                "{label}: every chunk sees {expected} threads, saw {seen:?}"
            );
            drop(store);
            let _ = std::fs::remove_file(&db);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wal_valve_fires_during_resolution_batch_writes() {
        let dir = fresh_fixture_dir("walvalve");
        let files = write_cross_batch_fixture(&dir);
        let root = dir.to_string_lossy().to_string();

        // Valve forced ON (threshold 0): every batch's post-write size check
        // trips TRUNCATE, so the checkpoint fires DURING the resolution loop.
        let (mut on_store, on_db) = index_java_fixture("walvalve-on", &dir, &files);
        let mut on_resolver = ReferenceResolver::new(root.clone());
        let (_on_result, on_tel) = on_resolver
            .resolve_and_persist_batched_inner(&mut on_store, 1, usize::MAX, 0, |_, _| {}, |_| {})
            .expect("valve on");
        assert!(
            on_tel.batches >= 2,
            "need >=2 batches to attribute the valve"
        );
        assert!(
            on_tel.wal_checkpoints >= 1,
            "WAL valve must fire during the resolution-batch loop (got {})",
            on_tel.wal_checkpoints
        );

        // Valve effectively OFF (huge threshold): no checkpoint fires.
        let (mut off_store, off_db) = index_java_fixture("walvalve-off", &dir, &files);
        let mut off_resolver = ReferenceResolver::new(root.clone());
        let (_off_result, off_tel) = off_resolver
            .resolve_and_persist_batched_inner(
                &mut off_store,
                1,
                usize::MAX,
                u64::MAX,
                |_, _| {},
                |_| {},
            )
            .expect("valve off");
        assert_eq!(
            off_tel.wal_checkpoints, 0,
            "no checkpoint should fire when the threshold is never crossed"
        );

        // Row-neutral: the valve only folds the WAL into the main DB, so the
        // resolved graph is byte-identical with the valve on vs off.
        let on_dump = dump_graph(&on_store);
        let off_dump = dump_graph(&off_store);
        assert_eq!(on_dump.0, off_dump.0, "valve changed nodes");
        assert_eq!(on_dump.1, off_dump.1, "valve changed edges");
        assert_eq!(on_dump.2, off_dump.2, "valve changed unresolved_refs");

        let _ = std::fs::remove_file(&on_db);
        let _ = std::fs::remove_file(&off_db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batched_pass_clears_incomplete_marker_on_success() {
        let mut store = Store::open(&temp_db("marker-clear")).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
        store.upsert_file(&file_rec("math.ts")).expect("file");
        store.upsert_file(&file_rec("app.ts")).expect("file");
        store.upsert_nodes(&[add, caller.clone()]).expect("nodes");
        store
            .insert_unresolved_refs(&[UnresolvedRef {
                id: None,
                from_node_id: caller.id,
                reference_name: "add".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 1,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            }])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        resolver
            .resolve_and_persist_batched(&mut store, 10)
            .expect("batched");
        assert!(
            !store.is_resolution_incomplete().expect("marker read"),
            "a completed batched pass must clear the #1187 incomplete marker"
        );
    }

    #[test]
    fn resolve_and_persist_batched_reports_progress() {
        let mut store = Store::open(&temp_db("progress")).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
        store.upsert_file(&file_rec("math.ts")).expect("file");
        store.upsert_file(&file_rec("app.ts")).expect("file");
        store.upsert_nodes(&[add, caller.clone()]).expect("nodes");
        store
            .insert_unresolved_refs(&[UnresolvedRef {
                id: None,
                from_node_id: caller.id,
                reference_name: "add".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 1,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            }])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        let mut last_total = 0u64;
        let mut observations = Vec::new();
        resolver
            .resolve_and_persist_batched_with_observer(
                &mut store,
                10,
                |_processed, total| {
                    last_total = total;
                },
                |observation| observations.push(observation),
            )
            .expect("batched");
        assert_eq!(last_total, 1);
        let Some(ResolutionObservation::Timings(timings)) = observations.pop() else {
            panic!("the last observation is the run's timings: {observations:?}");
        };
        assert_eq!(timings.batches, 1);
        assert_eq!(
            observations,
            vec![
                ResolutionObservation::Setup {
                    node_count: 2,
                    reference_count: 1,
                    streaming: false,
                    batch_size: 10,
                },
                ResolutionObservation::BatchComplete {
                    batch: 1,
                    processed: 1,
                    total: 1,
                },
            ]
        );
    }

    /// The run's timings arrive once, last, on both paths: their parts sum to
    /// no more than the run took, and they count the batches the telemetry
    /// counts (W9-00a).
    #[test]
    fn batched_run_reports_its_timings_once_within_its_wall_time() {
        let dir = fresh_fixture_dir("timings");
        let files = write_cross_batch_fixture(&dir);
        let root = dir.to_string_lossy().to_string();
        for (label, streaming_threshold) in [("snapshot", usize::MAX), ("streaming", 0)] {
            let (mut store, db) = index_java_fixture(&format!("timings-{label}"), &dir, &files);
            let mut resolver = ReferenceResolver::new(root.clone());
            let mut observations = Vec::new();
            let started = Instant::now();
            let (_result, telemetry) = resolver
                .resolve_and_persist_batched_inner(
                    &mut store,
                    1,
                    streaming_threshold,
                    u64::MAX,
                    |_, _| {},
                    |observation| observations.push(observation),
                )
                .expect("batched");
            let wall = started.elapsed();
            assert!(telemetry.batches >= 2, "{label}: one batch per reference");
            let timings: Vec<ResolutionTimings> = observations
                .iter()
                .filter_map(|observation| match observation {
                    ResolutionObservation::Timings(timings) => Some(*timings),
                    _ => None,
                })
                .collect();
            assert_eq!(timings.len(), 1, "{label}: {observations:?}");
            assert!(
                matches!(observations.last(), Some(ResolutionObservation::Timings(_))),
                "{label}: the timings come last"
            );
            let timings = timings[0];
            assert_eq!(timings.batches, telemetry.batches, "{label}");
            let sum: Duration = timings.parts().iter().map(|(_, part)| *part).sum();
            assert!(
                sum <= wall,
                "{label}: parts {sum:?} over the run's {wall:?}"
            );
            assert!(timings.read > Duration::ZERO, "{label}: batches were read");
            assert!(
                timings.resolve > Duration::ZERO,
                "{label}: batches resolved"
            );
            let _ = std::fs::remove_file(&db);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_incremental_and_persist_resolves_scope_file() {
        let mut store = Store::open(&temp_db("incremental")).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
        store.upsert_file(&file_rec("math.ts")).expect("file");
        store.upsert_file(&file_rec("app.ts")).expect("file");
        store.upsert_nodes(&[add, caller.clone()]).expect("nodes");
        store
            .insert_unresolved_refs(&[UnresolvedRef {
                id: None,
                from_node_id: caller.id.clone(),
                reference_name: "add".to_string(),
                reference_kind: EdgeKind::Calls,
                line: 1,
                col: 0,
                candidates: None,
                file_path: "app.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: false,
                reference_subkind: None,
            }])
            .expect("refs");
        let mut resolver = ReferenceResolver::new("/root");
        let mut scope = std::collections::HashSet::new();
        scope.insert("app.ts".to_string());
        let names = std::collections::HashSet::new();
        let sites = BTreeSet::new();
        let result = resolver
            .resolve_incremental_and_persist(&mut store, &scope, &sites, &names)
            .expect("incremental");
        assert_eq!(result.stats.resolved, 1);
    }

    #[test]
    fn dependent_ref_narrowing_three_lane_union_uses_only_persisted_row_ids() {
        let mut store = Store::open(&temp_db("dependent-ref-three-lanes")).expect("open");
        let add = mk_node("function:add", NodeKind::Function, "add", "math.ts");
        let caller = mk_node("function:run", NodeKind::Function, "run", "app.ts");
        store.upsert_file(&file_rec("math.ts")).expect("file");
        store.upsert_file(&file_rec("app.ts")).expect("file");
        store.upsert_nodes(&[add, caller.clone()]).expect("nodes");
        let duplicate = UnresolvedRef {
            id: None,
            from_node_id: caller.id.clone(),
            reference_name: "add".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "app.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        store
            .insert_unresolved_refs(&[duplicate.clone(), duplicate])
            .expect("refs");
        let row_ids = store
            .all_unresolved_refs()
            .expect("persisted refs")
            .into_iter()
            .map(|reference| reference.id.expect("persisted id"))
            .collect::<BTreeSet<_>>();
        assert_eq!(row_ids.len(), 2, "fixture requires genuine duplicate rows");

        let mut files = std::collections::HashSet::new();
        files.insert("app.ts".to_string());
        let sites = BTreeSet::from([ReferenceSite {
            from_node_id: caller.id,
            line: 1,
            col: 0,
        }]);
        let mut names = std::collections::HashSet::new();
        names.insert("add".to_string());
        let mut resolver = ReferenceResolver::new("/root");
        let result = resolver
            .resolve_incremental_and_persist(&mut store, &files, &sites, &names)
            .expect("incremental");
        assert_eq!(
            result.stats.total, 2,
            "three overlapping lanes must resolve each physical row once while retaining different ids"
        );
        assert_eq!(result.stats.resolved, 2);
        assert_eq!(store.unresolved_refs_count().expect("remaining refs"), 0);
    }

    #[test]
    fn dependent_ref_narrowing_three_lane_union_rejects_a_missing_row_id() {
        let reference = UnresolvedRef {
            id: None,
            from_node_id: "function:run".to_string(),
            reference_name: "add".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 1,
            col: 0,
            candidates: None,
            file_path: "app.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None,
        };
        let error = union_persisted_refs([vec![reference]]).unwrap_err();
        assert!(
            error.to_string().contains("without an id"),
            "unexpected typed error: {error}"
        );
    }

    #[test]
    fn dependent_ref_narrowing_godot_collector_is_read_only_and_complete() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root")
            .join("crates/codegraph-bench/fixtures/godot");
        let project_file = std::fs::read_to_string(root.join("project.godot")).expect("fixture");
        let context = MinimalCtx {
            files: HashMap::from([("project.godot".to_string(), project_file)]),
        };
        let mut resolver = ReferenceResolver::new(root.to_string_lossy());
        resolver.initialize(&context);
        assert!(resolver.has_framework_resolvers());

        let store = Store::open(&temp_db("dependent-ref-godot-collector")).expect("open");
        let collection = resolver.collect_framework_extraction_with(
            &["stage_manager.gd".to_string()],
            &crate::framework::FrameworkExtractionContext::without_config(root.to_string_lossy()),
            &codegraph_extract::ext_config::ExtensionOverrides::default(),
        );
        let mut relevant_sites = collection
            .unresolved_references
            .iter()
            .filter(|reference| matches!(reference.line, 5 | 6 | 9 | 10))
            .map(|reference| (reference.line, reference.col))
            .collect::<Vec<_>>();
        relevant_sites.sort_unstable();
        assert_eq!(
            relevant_sites,
            vec![(5, 0), (6, 0), (9, 0), (9, 0), (10, 0), (10, 0)],
            "collector must return both F2 handler refs and both F1 sibling pairs"
        );
        assert!(collection.nodes.is_empty());
        assert_eq!(
            store.unresolved_refs_count().expect("unresolved count"),
            0,
            "read-only collection must not persist framework refs"
        );
        assert!(store.all_nodes().expect("nodes").is_empty());
    }

    #[test]
    fn has_framework_resolvers_and_initialize() {
        let mut resolver = ReferenceResolver::new("/root");
        assert!(!resolver.has_framework_resolvers());
        assert_eq!(resolver.project_root(), "/root");
        let ctx = MinimalCtx {
            files: HashMap::from([(
                "package.json".to_string(),
                r#"{"dependencies":{"react":"18"}}"#.to_string(),
            )]),
        };
        resolver.initialize(&ctx);
        assert!(resolver.has_framework_resolvers());
    }

    #[test]
    fn run_post_extract_and_extract_frameworks_noop_without_detection() {
        let mut store = Store::open(&temp_db("noframework")).expect("open");
        let resolver = ReferenceResolver::new("/root");
        assert_eq!(resolver.run_post_extract(&mut store).expect("post"), 0);
        assert!(
            resolver
                .extract_and_persist_frameworks(&mut store, &["a.ts".to_string()])
                .is_ok()
        );
    }

    #[test]
    fn deferred_passes_empty_are_noops() {
        let mut store = Store::open(&temp_db("deferred")).expect("open");
        let resolver = ReferenceResolver::new("/root");
        assert_eq!(
            resolver
                .resolve_deferred_this_member_refs(&mut store)
                .expect("deferred"),
            0
        );
        assert_eq!(
            resolver
                .resolve_chained_calls_via_conformance(&mut store)
                .expect("chain"),
            0
        );
    }

    #[test]
    fn gate_language_none_passthrough_and_family_drop() {
        let mut store = Store::open(&temp_db("gate")).expect("open");
        let py_node = mk_node2(
            "function:py",
            NodeKind::Function,
            "py",
            "a.py",
            Language::Python,
        );
        store
            .upsert_nodes(std::slice::from_ref(&py_node))
            .expect("nodes");
        let resolver = ReferenceResolver::new("/root");
        let ctx = crate::context::StoreResolutionContext::new(&store, "/root");
        // None input -> None.
        assert!(
            resolver
                .gate_language(
                    None,
                    &mk_ref("x", EdgeKind::References, Language::TypeScript),
                    &ctx
                )
                .is_none()
        );
        // References ref to a Python target from a TS source -> dropped (different family).
        let candidate = ResolvedRef::new(
            mk_ref("py", EdgeKind::References, Language::TypeScript),
            py_node.id.clone(),
            0.8,
            ResolvedBy::Import,
        );
        assert!(
            resolver
                .gate_language(
                    Some(candidate),
                    &mk_ref("py", EdgeKind::References, Language::TypeScript),
                    &ctx
                )
                .is_none()
        );
    }

    #[test]
    fn resolve_one_this_member_resolves_to_own_class_method() {
        // A `this.helper()` function_ref inside a class method resolves to the
        // class's own `helper` method (resolve_this_member_fn_ref_pure hit).
        let mut store = Store::open(&temp_db("thismember")).expect("open");
        let cls = mk_node2(
            "class:C",
            NodeKind::Class,
            "C",
            "a.ts",
            Language::TypeScript,
        );
        let mut helper = mk_node2(
            "method:helper",
            NodeKind::Method,
            "helper",
            "a.ts",
            Language::TypeScript,
        );
        helper.qualified_name = "a.ts::C::helper".to_string();
        helper.start_line = 5;
        let mut caller = mk_node2(
            "method:run",
            NodeKind::Method,
            "run",
            "a.ts",
            Language::TypeScript,
        );
        caller.qualified_name = "a.ts::C::run".to_string();
        caller.start_line = 2;
        store
            .upsert_nodes(&[cls, helper.clone(), caller.clone()])
            .expect("nodes");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.warm_caches(&crate::context::StoreResolutionContext::new(
            &store, "/root",
        ));
        let ctx = crate::context::StoreResolutionContext::new(&store, "/root");
        let reference = RefView {
            row_id: None,
            from_node_id: caller.id.clone(),
            reference_name: "this.helper".to_string(),
            reference_kind: EdgeKind::References,
            line: 3,
            column: 0,
            file_path: "a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: true,
            reference_subkind: None,
        };
        let resolved = resolver.resolve_one(&reference, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, helper.id);
        assert_eq!(resolved.resolved_by, ResolvedBy::FunctionRef);
    }

    #[test]
    fn resolve_one_this_member_missing_defers_then_noop_without_supertypes() {
        // `this.absent` is not on the class; resolve_one defers it. Running the
        // #808 pass with no implements/extends edges resolves nothing.
        let mut store = Store::open(&temp_db("thisdefer")).expect("open");
        let cls = mk_node2(
            "class:C",
            NodeKind::Class,
            "C",
            "a.ts",
            Language::TypeScript,
        );
        let mut caller = mk_node2(
            "method:run",
            NodeKind::Method,
            "run",
            "a.ts",
            Language::TypeScript,
        );
        caller.qualified_name = "a.ts::C::run".to_string();
        store.upsert_nodes(&[cls, caller.clone()]).expect("nodes");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.warm_caches(&crate::context::StoreResolutionContext::new(
            &store, "/root",
        ));
        {
            let ctx = crate::context::StoreResolutionContext::new(&store, "/root");
            let reference = RefView {
                row_id: None,
                from_node_id: caller.id.clone(),
                reference_name: "this.absent".to_string(),
                reference_kind: EdgeKind::References,
                line: 3,
                column: 0,
                file_path: "a.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: true,
                reference_subkind: None,
            };
            assert!(resolver.resolve_one(&reference, &ctx).is_none());
        }
        assert_eq!(
            resolver
                .resolve_deferred_this_member_refs(&mut store)
                .expect("pass"),
            0
        );
    }

    #[test]
    fn resolve_one_function_ref_via_import_target_kind() {
        // A bare function_ref (not this.*) resolves through match_function_ref to
        // the function node in the same file.
        let mut store = Store::open(&temp_db("fnref")).expect("open");
        let onblur = mk_node2(
            "function:onBlur",
            NodeKind::Function,
            "onBlur",
            "a.ts",
            Language::TypeScript,
        );
        let caller = mk_node2(
            "function:setup",
            NodeKind::Function,
            "setup",
            "a.ts",
            Language::TypeScript,
        );
        store
            .upsert_nodes(&[onblur.clone(), caller.clone()])
            .expect("nodes");
        let mut resolver = ReferenceResolver::new("/root");
        resolver.warm_caches(&crate::context::StoreResolutionContext::new(
            &store, "/root",
        ));
        let ctx = crate::context::StoreResolutionContext::new(&store, "/root");
        let reference = RefView {
            row_id: None,
            from_node_id: caller.id.clone(),
            reference_name: "onBlur".to_string(),
            reference_kind: EdgeKind::References,
            line: 2,
            column: 0,
            file_path: "a.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: true,
            reference_subkind: None,
        };
        let resolved = resolver.resolve_one(&reference, &ctx).expect("resolves");
        assert_eq!(resolved.target_node_id, onblur.id);
    }

    #[test]
    fn resolve_one_lua_colon_static_table_member_survives_fast_prefilter() {
        let mut store = Store::open(&temp_db("lua-colon-table-member")).expect("open");
        let mut member = mk_node2(
            "method:assigned",
            NodeKind::Method,
            "assignedFn",
            "a.lua",
            Language::Lua,
        );
        member.qualified_name = "M::assignedFn".to_string();
        let caller = mk_node2(
            "function:caller",
            NodeKind::Function,
            "caller",
            "a.lua",
            Language::Lua,
        );
        store
            .upsert_nodes(&[member.clone(), caller.clone()])
            .expect("nodes");

        let mut resolver = ReferenceResolver::new("/root");
        resolver.warm_caches(&crate::context::StoreResolutionContext::new(
            &store, "/root",
        ));
        let context = crate::context::StoreResolutionContext::new(&store, "/root");
        let reference = RefView {
            row_id: None,
            from_node_id: caller.id,
            reference_name: "M:assignedFn".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 3,
            column: 0,
            file_path: "a.lua".to_string(),
            language: Language::Lua,
            is_function_ref: false,
            reference_subkind: None,
        };

        let resolved = resolver
            .resolve_one(&reference, &context)
            .expect("resolves");
        assert_eq!(resolved.target_node_id, member.id);
    }

    /// Observe the same scope cache as the production lookup. A pass may
    /// serve a simple base or own method without reading every assignment.
    fn python_lookup(
        source: &str,
        name: &str,
        line: i64,
        kind: EdgeKind,
        own_method: bool,
    ) -> (Vec<String>, bool) {
        let root = fresh_fixture_dir("python-binding-lookup");
        let file = "src/client.py";
        std::fs::write(root.join(file), source).unwrap();
        let extracted = codegraph_extract::extract_file(&root, file).unwrap();
        let mut store = Store::open(&root.join("index.db")).unwrap();
        store.upsert_nodes(&extracted.nodes).unwrap();
        let ctx = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let r = to_ref_view(
            extracted
                .unresolved_references
                .iter()
                .find(|r| r.reference_kind == kind && r.reference_name == name && r.line == line)
                .expect("the reference must be emitted"),
        );
        let found = if own_method {
            let target = extracted
                .nodes
                .iter()
                .find(|n| n.kind == NodeKind::Method && n.name == name)
                .unwrap();
            let result =
                ResolvedRef::new(r.clone(), target.id.clone(), 1.0, ResolvedBy::ExactMatch);
            let kept = crate::python_globals::scope::attributes::self_call(Some(result), &r, &ctx)
                .unwrap();
            assert_eq!(kept.target_node_id, target.id);
            vec![target.qualified_name.clone()]
        } else {
            crate::python_globals::scope::imports_for(&r, &ctx)
                .iter()
                .filter(|i| i.local_name == name)
                .map(|i| i.source.clone())
                .collect()
        };
        let scanned =
            crate::python_globals::scope::has_binding_table(&ctx.source_facts(file).unwrap());
        drop(ctx);
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
        (found, scanned)
    }

    #[test]
    fn python_lookup_distinguishes_a_base_from_longer_identifiers() {
        let src = "from parent import Base\nclass Child(Base):\n    pass\nOtherBase = BaseFlag\nBase_2 = OtherBase\n";
        let (targets, scanned) = python_lookup(src, "Base", 2, EdgeKind::Extends, false);
        assert_eq!(targets, ["parent"]);
        assert!(!scanned);
        // A separate use of the actual name still needs a scope check.
        let (targets, scanned) = python_lookup(
            &format!("{src}copy = Base\n"),
            "Base",
            2,
            EdgeKind::Extends,
            false,
        );
        assert_eq!(targets, ["parent"]);
        assert!(scanned);
    }

    #[test]
    fn python_lookup_checks_class_writes_before_collecting_all_locals() {
        use crate::python_globals::scope::{attributes::self_call, has_binding_table};
        let source = r#"def helper(): pass
class Worker:
    def send(self):
        self.absent()
        self.action()
        self.other()
        self.values()
    def install(self, enabled):
        if enabled:
            self.action = helper
        (self.other,
         self.values) = pair()
        report(absent=helper)
"#;
        let root = fresh_fixture_dir("python-attribute-write");
        let file = "src/client.py";
        std::fs::write(root.join(file), source).unwrap();
        let extracted = codegraph_extract::extract_file(&root, file).unwrap();
        let mut store = Store::open(&root.join("index.db")).unwrap();
        store.upsert_nodes(&extracted.nodes).unwrap();
        let helper = extracted
            .nodes
            .iter()
            .find(|n| n.name == "helper" && n.kind == NodeKind::Function)
            .unwrap();
        let mut names = ["absent", "action", "other", "values"];
        for _ in 0..2 {
            let ctx = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
            let facts = ctx.source_facts(file).unwrap();
            for (i, name) in names.iter().enumerate() {
                let call = to_ref_view(
                    extracted
                        .unresolved_references
                        .iter()
                        .find(|r| r.reference_kind == EdgeKind::Calls && r.reference_name == *name)
                        .expect("emitted self call"),
                );
                let prior = matches!(*name, "other" | "values").then(|| {
                    ResolvedRef::new(call.clone(), helper.id.clone(), 1.0, ResolvedBy::ExactMatch)
                });
                let resolved = self_call(prior, &call, &ctx);
                assert_eq!(
                    resolved.as_ref().map(|v| &v.target_node_id),
                    (*name == "action").then_some(&helper.id),
                    "{name}"
                );
                if i == 0 && *name == "absent" {
                    assert!(!has_binding_table(&facts));
                }
            }
            assert!(has_binding_table(&facts));
            names.reverse();
        }
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_direct_base_needs_no_assignment_scan() {
        let src = "from parent import Base as Parent\nclass Child(Mixin, Parent):\n    pass\n";
        let (targets, scanned) = python_lookup(src, "Parent", 2, EdgeKind::Extends, false);
        assert_eq!(targets, ["parent"]);
        assert!(!scanned);
    }

    #[test]
    fn python_own_method_needs_no_assignment_scan() {
        let src = "class Child:\n    def go(self): pass\n    def run(self): self.go()\n";
        let (targets, scanned) = python_lookup(src, "go", 3, EdgeKind::Calls, true);
        assert_eq!(targets, ["Child::go"]);
        assert!(!scanned);
    }

    #[test]
    fn python_import_in_a_function_name_is_no_inline_import() {
        let src = "def test_import_items():\n    unknown()\n";
        let (targets, scanned) = python_lookup(src, "unknown", 2, EdgeKind::Calls, false);
        assert!(targets.is_empty());
        assert!(!scanned);
    }

    #[test]
    fn python_same_named_local_and_module_bases_still_require_binding_lookup() {
        for suite in [
            "def local(): from alternate import Parent; return Parent()\n",
            "def local():\n    from alternate import Parent\n    return Parent()\n",
        ] {
            let src = format!(
                "from parent import Base as Parent\nclass Child(Parent):\n    pass\n{suite}"
            );
            let (base, scanned) = python_lookup(&src, "Parent", 2, EdgeKind::Extends, false);
            assert_eq!(base, ["parent"]);
            assert!(scanned);
            let line = src.lines().count() as i64;
            let (call, scanned) = python_lookup(&src, "Parent", line, EdgeKind::Calls, false);
            assert_eq!(call, ["alternate"]);
            assert!(scanned);
        }
    }

    #[test]
    fn python_base_scan_bound_is_independent_of_query_order() {
        for n in [4, 256] {
            let root = fresh_fixture_dir("python-direct-bases");
            let file = "src/client.py";
            let mut source = String::new();
            for i in 0..n {
                source.push_str(&format!("from lib import Base_{i:03}\n"));
            }
            for i in 0..n {
                source.push_str(&format!("class Child_{i:03}(Base_{i:03}):\n    pass\n"));
            }
            std::fs::write(root.join(file), source).unwrap();
            let mut store = Store::open(&root.join("index.db")).unwrap();
            let extracted = codegraph_extract::extract_file(&root, file).unwrap();
            store.upsert_nodes(&extracted.nodes).unwrap();
            let mut bases: Vec<_> = extracted
                .unresolved_references
                .iter()
                .filter(|r| r.reference_kind == EdgeKind::Extends)
                .map(to_ref_view)
                .collect();
            assert_eq!(bases.len(), n);
            for _ in 0..2 {
                let ctx =
                    crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
                let facts = ctx.source_facts(file).unwrap();
                for base in &bases {
                    let found = crate::python_globals::scope::imports_for(base, &ctx);
                    assert_eq!(found.len(), 1);
                    assert_eq!(found[0].local_name, base.reference_name);
                    assert_eq!(found[0].source, "lib");
                    assert_eq!(
                        crate::python_globals::scope::has_binding_table(&facts),
                        n == 256
                    );
                }
                bases.reverse();
            }
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
    // Synthetic kind-gate coverage only: this test hand-sets `is_exported = true`
    // on Python class nodes, a state the extractor never produces because Python
    // inherits `LanguageSpec::is_exported`'s `false` (`spec.rs:106`). Real Python
    // indexing cannot reach this import path: `find_exported_symbol` requires
    // `is_exported` at `import_resolver.rs:1476`, `:1489`, and `:1496`. This proves
    // only that the upstream kind gate and shared B1 helper are wired; it must not
    // be cited as golden, hands-on QA, or `ResolvedBy::Import` acceptance evidence
    // for a real Python import.
    #[test]
    fn resolve_one_function_ref_imported_python_class_synthetic_kind_gate_accepts_python_class() {
        let root = temp_db("fnref-imported-python-class").with_extension("project");
        std::fs::create_dir_all(&root).expect("create project");
        std::fs::write(root.join("models.py"), "class ImportedClass:\n    pass\n")
            .expect("write imported class");
        std::fs::write(root.join("decoy.py"), "class ImportedClass:\n    pass\n")
            .expect("write decoy class");
        std::fs::write(
            root.join("consumer.py"),
            "from models import ImportedClass\n\ndef choose():\n    return ImportedClass\n",
        )
        .expect("write consumer");

        let mut store = Store::open(&root.join("codegraph.db")).expect("open");
        let mut imported = mk_node2(
            "class:imported",
            NodeKind::Class,
            "ImportedClass",
            "models.py",
            Language::Python,
        );
        imported.is_exported = true;
        let mut decoy = mk_node2(
            "class:decoy",
            NodeKind::Class,
            "ImportedClass",
            "decoy.py",
            Language::Python,
        );
        decoy.is_exported = true;
        let caller = mk_node2(
            "function:choose",
            NodeKind::Function,
            "choose",
            "consumer.py",
            Language::Python,
        );
        store
            .upsert_nodes(&[imported.clone(), decoy, caller.clone()])
            .expect("nodes");
        // The index's file rows: an import's candidates are the indexed
        // files (W7-27), not whatever lies on disk.
        for path in ["models.py", "decoy.py", "consumer.py"] {
            store
                .upsert_file(&FileRecord {
                    language: Language::Python,
                    ..file_rec(path)
                })
                .expect("file");
        }

        let project_root = root.to_string_lossy().into_owned();
        let mut resolver = ReferenceResolver::new(project_root.clone());
        resolver.warm_caches(&crate::context::StoreResolutionContext::new(
            &store,
            project_root.clone(),
        ));
        let ctx = crate::context::StoreResolutionContext::new(&store, project_root);
        let reference = RefView {
            row_id: None,
            from_node_id: caller.id,
            reference_name: "ImportedClass".to_string(),
            reference_kind: EdgeKind::References,
            line: 4,
            column: 11,
            file_path: "consumer.py".to_string(),
            language: Language::Python,
            is_function_ref: true,
            reference_subkind: None,
        };
        let resolved = resolver.resolve_one(&reference, &ctx);
        drop(ctx);
        drop(store);
        std::fs::remove_dir_all(&root).expect("remove project");

        let resolved = resolved.expect("imported Python class resolves");
        assert_eq!(resolved.target_node_id, imported.id);
        assert_eq!(resolved.resolved_by, ResolvedBy::Import);
    }

    #[test]
    fn helper_stubs_are_exercised() {
        // Drives the test-only ReactLike / Universal / MinimalCtx stub methods so
        // they are not counted as uncovered noise.
        let ctx = MinimalCtx {
            files: HashMap::from([("f.ts".to_string(), "x".to_string())]),
        };
        for f in [ReactLike.name().to_string(), Universal.name().to_string()] {
            assert!(!f.is_empty());
        }
        assert!(ReactLike.languages().is_some());
        assert!(Universal.languages().is_none());
        assert!(ReactLike.detect(&ctx));
        assert!(Universal.detect(&ctx));
        assert!(
            ReactLike
                .resolve(&mk_ref("x", EdgeKind::Calls, Language::TypeScript), &ctx)
                .is_none()
        );
        assert!(
            Universal
                .resolve(&mk_ref("x", EdgeKind::Calls, Language::TypeScript), &ctx)
                .is_none()
        );
        assert!(ctx.get_nodes_in_file("f.ts").is_empty());
        assert!(ctx.get_nodes_by_name("x").is_empty());
        assert!(ctx.get_nodes_by_qualified_name("x").is_empty());
        assert!(ctx.get_nodes_by_kind(NodeKind::Function).is_empty());
        assert!(ctx.file_exists("f.ts"));
        assert_eq!(ctx.read_file("f.ts").as_deref(), Some("x"));
        assert_eq!(ctx.get_project_root(), "/root");
        assert_eq!(ctx.get_all_files().len(), 1);
        assert!(ctx.get_nodes_by_lower_name("x").is_empty());
        assert!(ctx.get_node_by_id("x").is_none());
        assert!(
            ctx.get_import_mappings("f.ts", Language::TypeScript)
                .is_empty()
        );
    }

    #[test]
    fn framework_extraction_does_not_read_files_with_no_applicable_resolver() {
        let mut resolver = ReferenceResolver::new("/root");
        resolver.framework_resolver_extensions = vec![Box::new(ReactLike)];
        let files = vec![
            "module/src/App.java".to_string(),
            "pages/about.ts".to_string(),
        ];
        let mut reads = Vec::new();

        let collection = resolver.collect_framework_extraction_with_reader(
            &files,
            &crate::framework::FrameworkExtractionContext::without_config("/root"),
            &codegraph_extract::ext_config::ExtensionOverrides::default(),
            |relative| {
                reads.push(relative.to_string());
                Some(String::new())
            },
        );

        assert!(collection.nodes.is_empty());
        assert!(collection.unresolved_references.is_empty());
        assert_eq!(
            reads,
            vec!["pages/about.ts".to_string()],
            "the Java file must be rejected by language gating before any read"
        );
    }

    #[test]
    fn has_any_possible_match_deep_tail_branches() {
        let mut r = ReferenceResolver::new("/root");
        let mut known = BTreeSet::new();
        known.insert("leaf".to_string());
        known.insert("Scoped".to_string());
        r.known_names = Some(known);
        // Dotted chain a.b.leaf: none of head/cap match, but the last-dot tail does.
        assert!(r.has_any_possible_match("a.b.leaf"));
        // Scoped chain a::b::Scoped: last-colon tail matches.
        assert!(r.has_any_possible_match("a::b::Scoped"));
        // Neither head nor any tail known.
        assert!(!r.has_any_possible_match("a.b.c"));
        assert!(!r.has_any_possible_match("a::b::c"));
    }

    #[test]
    fn extract_and_persist_frameworks_runs_when_detected() {
        // With a Next.js project detected, extract_and_persist_frameworks reads
        // the relative file and persists any framework nodes/refs it emits.
        let dir = std::env::temp_dir().join(format!(
            "codegraph-fw-extract-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("pages")).expect("mkdir");
        std::fs::write(
            dir.join("package.json"),
            r#"{"dependencies":{"next":"14"}}"#,
        )
        .expect("pkg");
        // A Next.js page: the Next resolver extracts its route.
        std::fs::write(
            dir.join("pages/about.ts"),
            "export default function About() { return 1; }",
        )
        .expect("page");
        let mut store = Store::open(&temp_db("fwextract")).expect("open");
        let mut resolver = ReferenceResolver::new(dir.to_string_lossy().to_string());
        {
            let ctx = crate::context::StoreResolutionContext::new(
                &store,
                resolver.project_root().to_string(),
            );
            resolver.initialize(&ctx);
        }
        assert!(resolver.has_framework_resolvers());
        resolver
            .extract_and_persist_frameworks(&mut store, &["pages/about.ts".to_string()])
            .expect("extract");
        let routes = store.nodes_by_kind(NodeKind::Route).expect("routes");
        assert!(routes.iter().any(|n| n.name == "/about"), "got {routes:#?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn conformance_pass_resolves_inherited_this_member() {
        // Sub has no `greet`; its supertype Base does. A deferred `this.greet`
        // resolves via find_inherited_member's BFS once extends edges exist.
        let mut store = Store::open(&temp_db("inherit")).expect("open");
        let base = mk_node2(
            "class:Base",
            NodeKind::Class,
            "Base",
            "base.ts",
            Language::TypeScript,
        );
        let mut greet = mk_node2(
            "method:greet",
            NodeKind::Method,
            "greet",
            "base.ts",
            Language::TypeScript,
        );
        greet.qualified_name = "base.ts::Base::greet".to_string();
        let sub = mk_node2(
            "class:Sub",
            NodeKind::Class,
            "Sub",
            "sub.ts",
            Language::TypeScript,
        );
        let mut run = mk_node2(
            "method:run",
            NodeKind::Method,
            "run",
            "sub.ts",
            Language::TypeScript,
        );
        run.qualified_name = "sub.ts::Sub::run".to_string();
        store
            .upsert_nodes(&[base.clone(), greet.clone(), sub.clone(), run.clone()])
            .expect("nodes");
        // contains edges: Base -> greet ; extends edge: Sub -> Base.
        store
            .insert_edges(&[
                Edge {
                    id: None,
                    source: base.id.clone(),
                    target: greet.id.clone(),
                    kind: EdgeKind::Contains,
                    metadata: None,
                    line: Some(1),
                    col: Some(0),
                    provenance: None,
                },
                Edge {
                    id: None,
                    source: sub.id.clone(),
                    target: base.id.clone(),
                    kind: EdgeKind::Extends,
                    metadata: None,
                    line: Some(1),
                    col: Some(0),
                    provenance: None,
                },
            ])
            .expect("edges");
        let target = find_inherited_member(
            &store,
            "Sub",
            "greet",
            &RefView {
                row_id: None,
                from_node_id: run.id.clone(),
                reference_name: "this.greet".to_string(),
                reference_kind: EdgeKind::References,
                line: 2,
                column: 0,
                file_path: "sub.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: true,
                reference_subkind: None,
            },
        );
        assert_eq!(target.as_deref(), Some(greet.id.as_str()));
    }

    #[test]
    fn find_inherited_member_none_when_no_supertype_has_member() {
        // Class exists but neither it nor its (absent) supertypes declare `gone`.
        let mut store = Store::open(&temp_db("inherit-none")).expect("open");
        let cls = mk_node2(
            "class:C",
            NodeKind::Class,
            "C",
            "a.ts",
            Language::TypeScript,
        );
        store
            .upsert_nodes(std::slice::from_ref(&cls))
            .expect("nodes");
        let target = find_inherited_member(
            &store,
            "C",
            "gone",
            &RefView {
                row_id: None,
                from_node_id: "x".to_string(),
                reference_name: "this.gone".to_string(),
                reference_kind: EdgeKind::References,
                line: 1,
                column: 0,
                file_path: "a.ts".to_string(),
                language: Language::TypeScript,
                is_function_ref: true,
                reference_subkind: None,
            },
        );
        assert!(target.is_none());
    }

    /// Upstream #2235: whichever strategy chose it, a bare PHP class name
    /// reaches another file's class only when it is the one its file's
    /// namespace or `use` names.
    #[test]
    fn a_php_class_of_another_namespace_is_invisible_across_files() {
        let mut reference = mk_ref("Request", EdgeKind::Extends, Language::Php);
        reference.file_path = "app/API/DeleteSongsRequest.php".to_string();
        reference.line = 5;
        reference.column = 33;
        let ctx = MinimalCtx {
            files: HashMap::from([(
                reference.file_path.clone(),
                "<?php\n\nnamespace App\\API;\n\nclass DeleteSongsRequest extends Request {}\n"
                    .to_string(),
            )]),
        };
        let class = |qualified_name: &str, file: &str| {
            let mut node = mk_node2(
                &format!("class:{qualified_name}"),
                NodeKind::Class,
                "Request",
                file,
                Language::Php,
            );
            node.qualified_name = qualified_name.to_string();
            node
        };
        assert!(!target_is_visible_across_files(
            &class(
                "App\\API\\Interaction::Request",
                "app/API/Interaction/Request.php"
            ),
            &reference,
            &ctx
        ));
        assert!(target_is_visible_across_files(
            &class("App\\API::Request", "app/API/Request.php"),
            &reference,
            &ctx
        ));
    }

    #[test]
    fn cross_file_visibility_matrix_is_fail_closed() {
        let mut reference = mk_ref("hidden", EdgeKind::Calls, Language::Kotlin);
        reference.file_path = "src/use.kt".to_string();
        for language in [
            Language::Kotlin,
            Language::Java,
            Language::CSharp,
            Language::Swift,
            Language::Scala,
            Language::Dart,
            Language::Php,
        ] {
            reference.language = language;
            let mut target = mk_node2(
                "method:hidden",
                NodeKind::Method,
                "hidden",
                "src/owner.file",
                language,
            );
            target.visibility = Some("private".to_string());
            assert!(!target_is_visible_across_files(
                &target,
                &reference,
                &MinimalCtx {
                    files: HashMap::new()
                }
            ));
            target.file_path = reference.file_path.clone();
            assert!(target_is_visible_across_files(
                &target,
                &reference,
                &MinimalCtx {
                    files: HashMap::new()
                }
            ));
        }

        let mut rust_reference = mk_ref("shared", EdgeKind::Calls, Language::Rust);
        rust_reference.file_path = "src/net/tcp.rs".to_string();
        let mut rust_private = mk_node2(
            "function:shared",
            NodeKind::Function,
            "shared",
            "src/net.rs",
            Language::Rust,
        );
        rust_private.visibility = Some("private".to_string());
        assert!(target_is_visible_across_files(
            &rust_private,
            &rust_reference,
            &MinimalCtx {
                files: HashMap::new()
            }
        ));
        rust_reference.file_path = "src/util.rs".to_string();
        assert!(!target_is_visible_across_files(
            &rust_private,
            &rust_reference,
            &MinimalCtx {
                files: HashMap::new()
            }
        ));

        let mut trait_method = mk_node2(
            "method:area",
            NodeKind::Method,
            "area",
            "src/shape.rs",
            Language::Rust,
        );
        trait_method.qualified_name = "Circle::area".to_string();
        trait_method.visibility = Some("private".to_string());
        trait_method.start_line = 4;
        rust_reference.file_path = "src/draw.rs".to_string();
        let ctx = MinimalCtx {
            files: HashMap::from([(
                "src/shape.rs".to_string(),
                "pub trait Area { fn area(&self); }\npub struct Circle;\nimpl Area for Circle {\n fn area(&self) {}\n}\n"
                    .to_string(),
            )]),
        };
        assert!(target_is_visible_across_files(
            &trait_method,
            &rust_reference,
            &ctx
        ));

        let mut c_reference = mk_ref("hidden", EdgeKind::Calls, Language::Cpp);
        c_reference.file_path = "main.cpp".to_string();
        let target = mk_node2(
            "function:hidden",
            NodeKind::Function,
            "hidden",
            "other.cpp",
            Language::Cpp,
        );
        let ctx = MinimalCtx {
            files: HashMap::from([(
                "other.cpp".to_string(),
                "static void hidden() {}\n".to_string(),
            )]),
        };
        assert!(!target_is_visible_across_files(&target, &c_reference, &ctx));
        let mut header = target;
        header.file_path = "shared.hpp".to_string();
        assert!(target_is_visible_across_files(&header, &c_reference, &ctx));
    }

    // ---------------------------------------------------------------------
    // helpers
    // ---------------------------------------------------------------------

    struct ReactLike;
    impl FrameworkResolver for ReactLike {
        fn name(&self) -> &str {
            "react-like"
        }
        fn languages(&self) -> Option<&[Language]> {
            const L: [Language; 1] = [Language::TypeScript];
            Some(&L)
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, _r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            None
        }
    }

    struct Universal;
    impl FrameworkResolver for Universal {
        fn name(&self) -> &str {
            "universal"
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, _r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            None
        }
    }

    /// A file-based router that runs only in its own apps (upstream #2129):
    /// one route node per file it extracts.
    struct AppRouter;
    impl FrameworkResolver for AppRouter {
        fn name(&self) -> &str {
            "app-router"
        }
        fn languages(&self) -> Option<&[Language]> {
            const L: [Language; 1] = [Language::TypeScript];
            Some(&L)
        }
        fn app_dependencies(&self) -> Option<&'static [&'static str]> {
            Some(&["app-router"])
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, _r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            None
        }
        fn extract(
            &self,
            file_path: &str,
            _content: &str,
            _context: &crate::framework::FrameworkExtractionContext,
        ) -> Option<crate::types::FrameworkResolverExtractionResult> {
            let mut route = mk_node(
                &format!("route:{file_path}"),
                NodeKind::Route,
                file_path,
                file_path,
            );
            route.language = Language::TypeScript;
            Some(crate::types::FrameworkResolverExtractionResult {
                nodes: vec![route],
                references: Vec::new(),
            })
        }
    }

    /// The same extractor, run on every file of its language.
    struct EveryFileRouter;
    impl FrameworkResolver for EveryFileRouter {
        fn name(&self) -> &str {
            "every-file"
        }
        fn languages(&self) -> Option<&[Language]> {
            AppRouter.languages()
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn resolve(&self, _r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            None
        }
        fn extract(
            &self,
            file_path: &str,
            content: &str,
            context: &crate::framework::FrameworkExtractionContext,
        ) -> Option<crate::types::FrameworkResolverExtractionResult> {
            let mut result = AppRouter.extract(file_path, content, context)?;
            for node in &mut result.nodes {
                node.id = format!("every:{file_path}");
            }
            Some(result)
        }
    }

    /// A context over files on disk under `root`, all of them indexed.
    struct DiskCtx {
        root: std::path::PathBuf,
        files: Vec<String>,
    }
    impl ResolutionContext for DiskCtx {
        fn get_nodes_in_file(&self, _f: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_name(&self, _n: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_qualified_name(&self, _q: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _k: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, f: &str) -> bool {
            self.root.join(f).is_file()
        }
        fn read_file(&self, f: &str) -> Option<String> {
            std::fs::read_to_string(self.root.join(f)).ok()
        }
        fn get_project_root(&self) -> &str {
            self.root.to_str().expect("utf-8 root")
        }
        fn get_all_files(&self) -> Vec<String> {
            self.files.clone()
        }
        fn get_nodes_by_lower_name(&self, _n: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, _id: &str) -> Option<Node> {
            None
        }
        fn get_import_mappings(&self, _f: &str, _l: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    /// A temporary project tree, removed on drop.
    struct TempTree(std::path::PathBuf);
    impl TempTree {
        fn new(slug: &str, files: &[(&str, &str)]) -> Self {
            let root = temp_db(slug).with_extension("tree");
            let _ = std::fs::remove_dir_all(&root);
            let tree = Self(root);
            for (path, content) in files {
                tree.write(path, content);
            }
            tree
        }
        fn write(&self, path: &str, content: &str) {
            let full = self.0.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, content).expect("write");
        }
    }
    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Upstream #2129 through the extraction seam: a framework that names
    /// its app dependencies extracts only the files of an app whose nearest
    /// manifest declares one, an ungated framework every file, and the
    /// frameworks signature moves when a manifest moves an app.
    #[test]
    fn a_gated_framework_extracts_only_the_files_of_its_apps() {
        let tree = TempTree::new(
            "app-gating",
            &[
                ("package.json", r#"{"name":"mono","private":true}"#),
                (
                    "apps/web/package.json",
                    r#"{"dependencies":{"app-router":"*"}}"#,
                ),
                ("apps/web/app/page.ts", "export const page = 1;\n"),
                (
                    "apps/admin/package.json",
                    r#"{"dependencies":{"left-pad":"*"}}"#,
                ),
                ("apps/admin/app/page.ts", "export const page = 2;\n"),
            ],
        );
        let files = vec![
            "apps/admin/app/page.ts".to_string(),
            "apps/web/app/page.ts".to_string(),
        ];
        let context = DiskCtx {
            root: tree.0.clone(),
            files: files.clone(),
        };
        let root = tree.0.to_string_lossy().to_string();
        let extract = |resolver: &ReferenceResolver| -> Vec<String> {
            let mut ids: Vec<String> = resolver
                .collect_framework_extraction_with(
                    &files,
                    &crate::framework::FrameworkExtractionContext::without_config(&root),
                    &codegraph_extract::ext_config::ExtensionOverrides::default(),
                )
                .nodes
                .into_iter()
                .map(|node| node.id)
                .collect();
            ids.sort();
            ids
        };

        let mut resolver = ReferenceResolver::new(&root);
        resolver.install_frameworks(
            vec![Box::new(AppRouter), Box::new(EveryFileRouter)],
            &context,
        );
        assert_eq!(
            extract(&resolver),
            [
                "every:apps/admin/app/page.ts",
                "every:apps/web/app/page.ts",
                "route:apps/web/app/page.ts",
            ]
        );
        let signature = resolver.framework_signature();
        assert_eq!(signature[..2], ["app-router", "every-file"]);
        assert!(signature[2].starts_with("gating:"), "{signature:?}");

        // The admin app moves onto the router: its file is extracted too, and
        // the signature a sync compares moves with it.
        tree.write(
            "apps/admin/package.json",
            r#"{"dependencies":{"app-router":"*"}}"#,
        );
        let mut moved = ReferenceResolver::new(&root);
        moved.install_frameworks(
            vec![Box::new(AppRouter), Box::new(EveryFileRouter)],
            &context,
        );
        assert_eq!(
            extract(&moved),
            [
                "every:apps/admin/app/page.ts",
                "every:apps/web/app/page.ts",
                "route:apps/admin/app/page.ts",
                "route:apps/web/app/page.ts",
            ]
        );
        assert_ne!(moved.framework_signature(), signature);

        // A manifest edit that moves no app leaves the signature alone.
        tree.write(
            "apps/admin/package.json",
            r#"{"dependencies":{"app-router":"^2"}}"#,
        );
        let mut again = ReferenceResolver::new(&root);
        again.install_frameworks(
            vec![Box::new(AppRouter), Box::new(EveryFileRouter)],
            &context,
        );
        assert_eq!(again.framework_signature(), moved.framework_signature());
    }

    /// When no manifest names a gated framework's packages, detection found
    /// it by other evidence: it extracts every file, and the signature is
    /// the framework names alone, as before gating.
    #[test]
    fn an_undeclared_app_framework_extracts_every_file() {
        let tree = TempTree::new(
            "app-gating-undeclared",
            &[
                ("package.json", r#"{"name":"demo"}"#),
                ("app/page.ts", "export const page = 1;\n"),
            ],
        );
        let files = vec!["app/page.ts".to_string()];
        let context = DiskCtx {
            root: tree.0.clone(),
            files: files.clone(),
        };
        let root = tree.0.to_string_lossy().to_string();
        let mut resolver = ReferenceResolver::new(&root);
        resolver.install_frameworks(vec![Box::new(AppRouter)], &context);
        let nodes = resolver
            .collect_framework_extraction_with(
                &files,
                &crate::framework::FrameworkExtractionContext::without_config(&root),
                &codegraph_extract::ext_config::ExtensionOverrides::default(),
            )
            .nodes;
        assert_eq!(nodes.len(), 1);
        assert_eq!(resolver.framework_signature(), ["app-router"]);
        assert_eq!(resolver.framework_signature(), resolver.framework_names());
    }

    struct MinimalCtx {
        files: HashMap<String, String>,
    }
    impl ResolutionContext for MinimalCtx {
        fn get_nodes_in_file(&self, _f: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_name(&self, _n: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_qualified_name(&self, _q: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _k: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, f: &str) -> bool {
            self.files.contains_key(f)
        }
        fn read_file(&self, f: &str) -> Option<String> {
            self.files.get(f).cloned()
        }
        fn get_project_root(&self) -> &str {
            "/root"
        }
        fn get_all_files(&self) -> Vec<String> {
            self.files.keys().cloned().collect()
        }
        fn get_nodes_by_lower_name(&self, _n: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, _id: &str) -> Option<Node> {
            None
        }
        fn get_import_mappings(&self, _f: &str, _l: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn mk_ref(name: &str, kind: EdgeKind, lang: Language) -> RefView {
        RefView {
            row_id: None,
            from_node_id: "from".to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line: 1,
            column: 0,
            file_path: "a.ts".to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    fn resolved_ref(target: &str, confidence: f64) -> ResolvedRef {
        ResolvedRef::new(
            mk_ref("x", EdgeKind::Calls, Language::TypeScript),
            target.to_string(),
            confidence,
            ResolvedBy::Import,
        )
    }

    fn mk_node(id: &str, kind: NodeKind, name: &str, file: &str) -> Node {
        mk_node2(id, kind, name, file, Language::TypeScript)
    }

    fn mk_node2(id: &str, kind: NodeKind, name: &str, file: &str, lang: Language) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: format!("{file}::{name}"),
            file_path: file.to_string(),
            language: lang,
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
        }
    }

    fn file_rec(path: &str) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: "h".to_string(),
            language: Language::TypeScript,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        }
    }

    // ----------------------------------------------------------------------
    // #1230 PORT: literal receivers + nested locals stop fabricating edges
    // ----------------------------------------------------------------------

    /// Upstream's exact repro, end-to-end through `resolve_and_persist`:
    /// `format_fields` (lines 1-5) holds a NESTED `join`; `report_missing`
    /// (lines 8-10) calls `", ".join(...)`. The nested `join` is the decoy — a
    /// bare-name fallback binds the string builtin straight to it.
    fn write_literal_and_nested_fixture(dir: &std::path::Path) -> &'static str {
        std::fs::write(
            dir.join("src/repro.py"),
            concat!(
                "def format_fields(values):\n",
                "    def join(vals):\n",
                "        return \"-\".join(sorted(vals))\n",
                "\n",
                "    return join(values)\n",
                "\n",
                "\n",
                "def report_missing(unresolved):\n",
                "    missing_list = \", \".join(sorted(unresolved))\n",
                "    return missing_list\n",
            ),
        )
        .expect("write repro.py");
        "src/repro.py"
    }

    fn index_python_fixture(
        slug: &str,
        root: &std::path::Path,
        relative: &str,
    ) -> (Store, std::path::PathBuf) {
        let db = temp_db(slug);
        let mut store = Store::open(&db).expect("open store");
        let result = codegraph_extract::extract_file(root, relative).expect("extract");
        store
            .upsert_file(&FileRecord {
                path: relative.to_string(),
                content_hash: "fixture".to_string(),
                language: Language::Python,
                size: 0,
                modified_at: 0,
                indexed_at: 0,
                node_count: result.nodes.len() as i64,
                errors: Vec::new(),
                generated: false,
            })
            .expect("upsert file");
        store.upsert_nodes(&result.nodes).expect("upsert nodes");
        store.insert_edges(&result.edges).expect("insert edges");
        store
            .insert_unresolved_refs(&result.unresolved_references)
            .expect("insert refs");
        (store, db)
    }

    #[test]
    fn literal_receiver_and_nested_local_produce_no_fabricated_call_edge() {
        let dir = fresh_fixture_dir("lit-nested");
        let relative = write_literal_and_nested_fixture(&dir);
        let root = dir.to_string_lossy().to_string();
        let (mut store, db) = index_python_fixture("lit-nested", &dir, relative);

        let mut resolver = ReferenceResolver::new(root);
        resolver
            .resolve_and_persist(&mut store)
            .expect("resolve_and_persist");

        let nodes = store.all_nodes().expect("nodes");
        let by_name = |name: &str| -> String {
            nodes
                .iter()
                .find(|n| n.kind == NodeKind::Function && n.name == name)
                .map(|n| n.id.clone())
                .unwrap_or_else(|| panic!("missing function {name}"))
        };
        let join_id = by_name("join");
        let format_fields_id = by_name("format_fields");
        let report_missing_id = by_name("report_missing");

        let edges = store.all_edges().expect("edges");
        let callers_of_join: Vec<&str> = edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls && e.target == join_id)
            .map(|e| e.source.as_str())
            .collect();
        assert_eq!(
            callers_of_join,
            vec![format_fields_id.as_str()],
            "the nested `join` must have exactly ONE caller (its own container)"
        );
        assert!(
            !edges
                .iter()
                .any(|e| e.kind == EdgeKind::Calls && e.source == report_missing_id),
            "`report_missing` calls only string/`sorted` builtins, so it must have NO project callee"
        );

        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ----------------------------------------------------------------------
    // #1269/#1270 PORT: cleanup by row id keeps sibling call sites
    // ----------------------------------------------------------------------

    /// `run` calls `thing.render()` TWICE (lines 12 and 14) — two
    /// `unresolved_refs` rows agreeing on `from_node_id`, `reference_name` and
    /// `reference_kind`, differing only in `line`. Only the line-14 call resolves
    /// (`thing = Widget()` precedes it), so cleanup must remove exactly that row
    /// and leave line 12's for the next resolve pass.
    fn write_sibling_call_sites_fixture(dir: &std::path::Path) -> &'static str {
        std::fs::write(
            dir.join("src/siblings.py"),
            concat!(
                "class Widget:\n",
                "    def render(self):\n",
                "        return 1\n",
                "\n",
                "\n",
                "class Gadget:\n",
                "    def render(self):\n",
                "        return 2\n",
                "\n",
                "\n",
                "def run(thing):\n",
                "    thing.render()\n",
                "    thing = Widget()\n",
                "    thing.render()\n",
            ),
        )
        .expect("write siblings.py");
        "src/siblings.py"
    }

    #[test]
    fn resolving_one_call_site_keeps_its_tuple_identical_sibling_row() {
        let dir = fresh_fixture_dir("sibling-rows");
        let relative = write_sibling_call_sites_fixture(&dir);
        let root = dir.to_string_lossy().to_string();
        let (mut store, db) = index_python_fixture("sibling-rows", &dir, relative);

        let seeded = store.all_unresolved_refs().expect("seeded refs");
        let seeded_siblings: Vec<&UnresolvedRef> = seeded
            .iter()
            .filter(|r| r.reference_name == "thing.render")
            .collect();
        assert_eq!(
            seeded_siblings.len(),
            2,
            "fixture must seed TWO tuple-identical rows, got {seeded:?}"
        );

        let mut resolver = ReferenceResolver::new(root);
        let result = resolver
            .resolve_and_persist(&mut store)
            .expect("resolve_and_persist");

        let resolved_siblings: Vec<&ResolvedRef> = result
            .resolved
            .iter()
            .filter(|r| r.original.reference_name == "thing.render")
            .collect();
        assert_eq!(
            resolved_siblings.len(),
            1,
            "exactly ONE of the two call sites resolves"
        );
        let resolved_line = resolved_siblings[0].original.line;

        let survivors: Vec<UnresolvedRef> = store
            .all_unresolved_refs()
            .expect("remaining refs")
            .into_iter()
            .filter(|r| r.reference_name == "thing.render")
            .collect();
        assert_eq!(
            survivors.len(),
            1,
            "the UNRESOLVED sibling must survive cleanup of its resolved twin"
        );
        assert_ne!(survivors[0].line, resolved_line);

        let _ = std::fs::remove_file(&db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_trait_impl_scan_reads_upward_to_the_nearest_impl_header() {
        let source = "pub trait Tr { fn t(&self); }\npub struct S;\nimpl Tr for S {\n    fn helper() { simple(); }\n    fn t(&self) {}\n}\nimpl S {\n    fn u(&self) {}\n}\npub(crate) unsafe impl Send for S {}\nfn free() {}\nimpl<T> Tr for Vec<T> // comment for S\n{\n    fn t(&self) {}\n}\n";
        let facts = crate::source_facts::SourceFacts::new(std::sync::Arc::from(source));
        // `fn t` in `impl Tr for S`, past a body that spells `simple`.
        assert!(rust_method_is_in_trait_impl(&facts, 5));
        assert!(!rust_method_is_in_trait_impl(&facts, 8), "inherent impl");
        assert!(
            rust_method_is_in_trait_impl(&facts, 14),
            "the header's for-clause is read before any comment"
        );
        assert!(!rust_method_is_in_trait_impl(&facts, 1));
        assert!(!rust_method_is_in_trait_impl(&facts, 0));
    }

    // ---------------------------------------------------------------------
    // W7-21 (KEEP-RUST, OD-B28): a bridge's answer below 0.9 fills in only
    // where no candidate of the reference's own language is
    // ---------------------------------------------------------------------

    /// Answers one reference name with one target at one confidence, under
    /// `name`: a bridge's, or another framework's.
    struct Answer {
        name: &'static str,
        reference: &'static str,
        target: &'static str,
        confidence: f64,
    }
    impl FrameworkResolver for Answer {
        fn name(&self) -> &str {
            self.name
        }
        fn detect(&self, _c: &dyn ResolutionContext) -> bool {
            true
        }
        fn claims_reference(&self, name: &str) -> bool {
            name == self.reference
        }
        fn resolve(&self, r: &RefView, _c: &dyn ResolutionContext) -> Option<ResolvedRef> {
            (r.reference_name == self.reference).then(|| {
                ResolvedRef::new(
                    r.clone(),
                    self.target.to_string(),
                    self.confidence,
                    ResolvedBy::Framework,
                )
            })
        }
    }

    /// The two bridges whose answers below 0.9 fill in.
    const FILL_IN: [&str; 2] = [
        crate::frameworks::swift_objc::NAME,
        crate::frameworks::react_native::NAME,
    ];

    /// The four script languages, one language to a bridge.
    const SCRIPTS: [Language; 4] = [
        Language::TypeScript,
        Language::Tsx,
        Language::JavaScript,
        Language::Jsx,
    ];

    /// A `kind` reference named `name`, written in `file` in `language` by
    /// `from` at `line`:`column`.
    fn bridge_reference(
        name: &str,
        kind: EdgeKind,
        language: Language,
        file: &str,
        from: &str,
        (line, column): (i64, i64),
    ) -> RefView {
        RefView {
            row_id: None,
            from_node_id: from.to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line,
            column,
            file_path: file.to_string(),
            language,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    /// `reference` resolved over `nodes`, with `files` on disk, by `answers`
    /// (asked in that order) and the rest of the pipeline.
    fn resolve_among(
        slug: &str,
        nodes: &[Node],
        files: &[(&str, &str)],
        answers: Vec<Answer>,
        reference: &RefView,
    ) -> Option<ResolvedRef> {
        let tree = TempTree::new(slug, files);
        let db = temp_db(slug);
        let resolved = {
            let mut store = Store::open(&db).expect("open");
            let mut paths: Vec<&str> = nodes.iter().map(|node| node.file_path.as_str()).collect();
            paths.sort_unstable();
            paths.dedup();
            for path in paths {
                store.upsert_file(&file_rec(path)).expect("file");
            }
            store.upsert_nodes(nodes).expect("nodes");
            let root = tree.0.to_string_lossy().to_string();
            let mut resolver = ReferenceResolver::new(root.clone());
            resolver.framework_resolver_extensions = answers
                .into_iter()
                .map(|answer| Box::new(answer) as Box<dyn FrameworkResolver>)
                .collect();
            let context = crate::context::StoreResolutionContext::new(&store, root);
            resolver.warm_caches(&context);
            resolver.resolve_one(reference, &context)
        };
        let _ = std::fs::remove_file(&db);
        resolved
    }

    /// `bridge` answering `reference` with `bridged` at `confidence`, and
    /// another framework with `other` at 0.5.
    fn bridge_and_other(
        bridge: &'static str,
        reference: &'static str,
        bridged: &'static str,
        confidence: f64,
        other: &'static str,
    ) -> Vec<Answer> {
        vec![
            Answer {
                name: bridge,
                reference,
                target: bridged,
                confidence,
            },
            Answer {
                name: "another-framework",
                reference,
                target: other,
                confidence: 0.5,
            },
        ]
    }

    /// A caller in `file`, the bridge's target `bridged` in
    /// `bridged_language` and the other answer's `other` in
    /// `other_language`.
    fn bridge_nodes(
        file: &str,
        language: Language,
        bridged_language: Language,
        other_language: Language,
    ) -> Vec<Node> {
        vec![
            mk_node2(
                "function:caller",
                NodeKind::Function,
                "caller",
                file,
                language,
            ),
            mk_node2(
                "function:bridged",
                NodeKind::Function,
                "bridged",
                "native/Bridged.src",
                bridged_language,
            ),
            mk_node2(
                "function:other",
                NodeKind::Function,
                "other",
                "lib/Other.src",
                other_language,
            ),
        ]
    }

    /// The reference languages each bridge answers, and a language of its
    /// targets.
    fn bridge_languages(bridge: &str) -> Vec<(Language, Language)> {
        if bridge == crate::frameworks::swift_objc::NAME {
            vec![
                (Language::ObjC, Language::Swift),
                (Language::Swift, Language::ObjC),
            ]
        } else {
            SCRIPTS
                .iter()
                .map(|&script| (script, Language::Java))
                .collect()
        }
    }

    /// KEEP-RUST (W7-21): each bridge's answer below 0.9 gives way to a
    /// candidate whose target is in the reference's own language, though
    /// that candidate is less confident; the bridge fills in only where no
    /// such candidate is.
    #[test]
    fn a_weak_bridge_answer_gives_way_to_a_candidate_in_the_references_language() {
        for bridge in FILL_IN {
            for (language, native) in bridge_languages(bridge) {
                let reference = bridge_reference(
                    "ping",
                    EdgeKind::Calls,
                    language,
                    "app/Caller.src",
                    "function:caller",
                    (2, 4),
                );
                let resolved = resolve_among(
                    "bridge-gives-way",
                    &bridge_nodes("app/Caller.src", language, native, language),
                    &[],
                    bridge_and_other(bridge, "ping", "function:bridged", 0.6, "function:other"),
                    &reference,
                )
                .unwrap_or_else(|| panic!("{bridge} {language:?}: resolves"));
                assert_eq!(
                    (resolved.target_node_id.as_str(), resolved.confidence),
                    ("function:other", 0.5),
                    "{bridge} {language:?}"
                );
            }
        }
    }

    /// KEEP-RUST (W7-21): beside candidates in other languages only, the
    /// bridge's answer stands, those of the reference's own family (Swift,
    /// Objective-C, C and C++; the web languages) included.
    #[test]
    fn a_weak_bridge_answer_stands_beside_other_languages_only() {
        for bridge in FILL_IN {
            for (language, native) in bridge_languages(bridge) {
                let others: &[Language] = if bridge == crate::frameworks::swift_objc::NAME {
                    &[Language::Swift, Language::ObjC, Language::C, Language::Cpp]
                } else {
                    &[
                        Language::Vue,
                        Language::Svelte,
                        Language::Astro,
                        Language::ArkTs,
                        Language::Java,
                    ]
                };
                for &other in others.iter().filter(|&&other| other != language) {
                    let reference = bridge_reference(
                        "ping",
                        EdgeKind::Calls,
                        language,
                        "app/Caller.src",
                        "function:caller",
                        (2, 4),
                    );
                    let resolved = resolve_among(
                        "bridge-stands",
                        &bridge_nodes("app/Caller.src", language, native, other),
                        &[],
                        bridge_and_other(bridge, "ping", "function:bridged", 0.6, "function:other"),
                        &reference,
                    )
                    .unwrap_or_else(|| panic!("{bridge} {language:?} {other:?}: resolves"));
                    assert_eq!(
                        (resolved.target_node_id.as_str(), resolved.confidence),
                        ("function:bridged", 0.6),
                        "{bridge} {language:?} beside {other:?}"
                    );
                }
            }
        }
    }

    /// W7-21: a bridge's answer at 0.9 or more returns before any other
    /// strategy runs, as every framework's does: a candidate in the
    /// reference's own language does not take its place.
    #[test]
    fn a_strong_bridge_answer_is_kept_beside_a_candidate_in_the_references_language() {
        for bridge in FILL_IN {
            for (language, native) in bridge_languages(bridge) {
                for confidence in [0.9, 0.95] {
                    let reference = bridge_reference(
                        "ping",
                        EdgeKind::Calls,
                        language,
                        "app/Caller.src",
                        "function:caller",
                        (2, 4),
                    );
                    let resolved = resolve_among(
                        "bridge-strong",
                        &bridge_nodes("app/Caller.src", language, native, language),
                        &[],
                        bridge_and_other(
                            bridge,
                            "ping",
                            "function:bridged",
                            confidence,
                            "function:other",
                        ),
                        &reference,
                    )
                    .unwrap_or_else(|| panic!("{bridge} {language:?}: resolves"));
                    assert_eq!(
                        (resolved.target_node_id.as_str(), resolved.confidence),
                        ("function:bridged", confidence),
                        "{bridge} {language:?} at {confidence}"
                    );
                }
            }
        }
    }

    /// KEEP-RUST (W7-21): TypeScript, TSX, JavaScript and JSX are one
    /// language to a bridge: a call in any of them gives the bridge's weak
    /// answer up for a candidate in any other of them.
    #[test]
    fn the_script_languages_are_one_language_to_a_bridge() {
        for bridge in FILL_IN {
            for language in SCRIPTS {
                for other in SCRIPTS {
                    let reference = bridge_reference(
                        "ping",
                        EdgeKind::Calls,
                        language,
                        "app/Caller.src",
                        "function:caller",
                        (2, 4),
                    );
                    let resolved = resolve_among(
                        "bridge-scripts",
                        &bridge_nodes("app/Caller.src", language, Language::Java, other),
                        &[],
                        bridge_and_other(bridge, "ping", "function:bridged", 0.6, "function:other"),
                        &reference,
                    )
                    .unwrap_or_else(|| panic!("{language:?} {other:?}: resolves"));
                    assert_eq!(
                        resolved.target_node_id, "function:other",
                        "{bridge}: {language:?} beside {other:?}"
                    );
                }
            }
        }
    }

    /// W7-21: only the two bridges fill in: another framework's answer
    /// below 0.9 is weighed against the other candidates by confidence
    /// alone, as upstream weighs every one.
    #[test]
    fn another_frameworks_weak_answer_is_weighed_by_confidence_alone() {
        let reference = bridge_reference(
            "ping",
            EdgeKind::Calls,
            Language::TypeScript,
            "app/Caller.src",
            "function:caller",
            (2, 4),
        );
        let resolved = resolve_among(
            "bridge-other-framework",
            &bridge_nodes(
                "app/Caller.src",
                Language::TypeScript,
                Language::Java,
                Language::TypeScript,
            ),
            &[],
            bridge_and_other("express", "ping", "function:bridged", 0.6, "function:other"),
            &reference,
        )
        .expect("resolves");
        assert_eq!(
            (resolved.target_node_id.as_str(), resolved.confidence),
            ("function:bridged", 0.6)
        );
    }

    /// KEEP-RUST (W7-21): a bridge's weak answer gives way to another
    /// candidate in the reference's language, never to itself: one whose
    /// own target is in that language stands beside a candidate in another.
    #[test]
    fn a_weak_bridge_answer_gives_way_to_another_candidate_only() {
        for bridge in FILL_IN {
            for (language, native) in bridge_languages(bridge) {
                let reference = bridge_reference(
                    "ping",
                    EdgeKind::Calls,
                    language,
                    "app/Caller.src",
                    "function:caller",
                    (2, 4),
                );
                let resolved = resolve_among(
                    "bridge-own-target",
                    &bridge_nodes("app/Caller.src", language, language, native),
                    &[],
                    bridge_and_other(bridge, "ping", "function:bridged", 0.6, "function:other"),
                    &reference,
                )
                .unwrap_or_else(|| panic!("{bridge} {language:?}: resolves"));
                assert_eq!(
                    (resolved.target_node_id.as_str(), resolved.confidence),
                    ("function:bridged", 0.6),
                    "{bridge} {language:?}"
                );
            }
        }
    }

    /// W7-21: the merge lets only a bridge's answer below 0.9 give way. One
    /// of 0.9 or more never reaches it through the pipeline, Strategy 1
    /// returning it first, but kept beside a candidate in the reference's
    /// language it stands there too.
    #[test]
    fn the_merge_keeps_a_strong_bridge_answer() {
        let nodes = bridge_nodes(
            "app/caller.ts",
            Language::TypeScript,
            Language::Java,
            Language::TypeScript,
        );
        let db = temp_db("bridge-merge-strong");
        {
            let mut store = Store::open(&db).expect("open");
            for path in ["app/caller.ts", "native/Bridged.src", "lib/Other.src"] {
                store.upsert_file(&file_rec(path)).expect("file");
            }
            store.upsert_nodes(&nodes).expect("nodes");
            let context = crate::context::StoreResolutionContext::new(&store, "/project");
            let reference = bridge_reference(
                "ping",
                EdgeKind::Calls,
                Language::TypeScript,
                "app/caller.ts",
                "function:caller",
                (2, 4),
            );
            let answer = |target: &str, confidence: f64, by: &str| {
                ResolvedRef::new(
                    reference.clone(),
                    target.to_string(),
                    confidence,
                    ResolvedBy::Framework,
                )
                .named_by(by)
            };
            for bridge in FILL_IN {
                for (confidence, kept) in [(0.6, "function:other"), (0.9, "function:bridged")] {
                    let best = best_candidate(
                        vec![
                            answer("function:bridged", confidence, bridge),
                            answer("function:other", 0.5, "another-framework"),
                        ],
                        &reference,
                        &context,
                    )
                    .expect("a candidate");
                    assert_eq!(best.target_node_id, kept, "{bridge} at {confidence}");
                }
            }
        }
        let _ = std::fs::remove_file(&db);
    }

    /// KEEP-RUST (W7-21): every branch that returns the best of the
    /// candidates gathered so far weighs a bridge's weak answer as the
    /// final merge does: a Spring binding's key, a Play routes line's
    /// action, a Drupal routing file's handler, a call on a call's result,
    /// an untyped member chain, a Rust method call whose receiver was
    /// dropped, a PHP include path, a Lua `require`, a Dart import, a Python
    /// module member, and the final merge itself.
    #[test]
    fn every_merge_lets_a_weak_bridge_answer_give_way() {
        struct Shape {
            label: &'static str,
            name: &'static str,
            kind: EdgeKind,
            language: Language,
            file: &'static str,
            from: &'static str,
            at: (i64, i64),
            bridged: Language,
            source: &'static str,
        }
        let shapes = [
            Shape {
                label: "final merge",
                name: "ping",
                kind: EdgeKind::Calls,
                language: Language::TypeScript,
                file: "app/caller.ts",
                from: "function:caller",
                at: (2, 4),
                bridged: Language::Java,
                source: "",
            },
            Shape {
                label: "call on a call's result",
                name: "make().ping",
                kind: EdgeKind::Calls,
                language: Language::TypeScript,
                file: "app/caller.ts",
                from: "function:caller",
                at: (2, 4),
                bridged: Language::Java,
                source: "",
            },
            Shape {
                label: "untyped member chain",
                name: "holder.values.ping",
                kind: EdgeKind::Calls,
                language: Language::TypeScript,
                file: "app/caller.ts",
                from: "function:caller",
                at: (2, 4),
                bridged: Language::Java,
                source: "",
            },
            Shape {
                label: "Spring binding",
                name: "key.name",
                kind: EdgeKind::References,
                language: Language::Java,
                file: "app/Config.java",
                from: "spring-value:app/Config.java:1:key.name",
                at: (1, 0),
                bridged: Language::Kotlin,
                source: "",
            },
            Shape {
                label: "Play routes line",
                name: "HomeController.index",
                kind: EdgeKind::Calls,
                language: Language::Scala,
                file: "conf/routes",
                from: "function:caller",
                at: (1, 0),
                bridged: Language::Java,
                source: "",
            },
            Shape {
                label: "Drupal routing file",
                name: "menu.delete",
                kind: EdgeKind::References,
                language: Language::Yaml,
                file: "menu.routing.yml",
                from: "route:menu.routing.yml:1",
                at: (1, 0),
                bridged: Language::Php,
                source: "",
            },
            Shape {
                label: "Rust call without its receiver",
                name: "ping",
                kind: EdgeKind::Calls,
                language: Language::Rust,
                file: "src/lib.rs",
                from: "function:caller",
                at: (2, 4),
                bridged: Language::C,
                source: "fn caller() {\n    root()\n        .ping(1);\n}\n",
            },
            Shape {
                label: "PHP include path",
                name: "lib/helpers.php",
                kind: EdgeKind::Imports,
                language: Language::Php,
                file: "index.php",
                from: "file:index.php",
                at: (1, 0),
                bridged: Language::Yaml,
                source: "",
            },
            Shape {
                label: "Lua require",
                name: "app.util",
                kind: EdgeKind::Imports,
                language: Language::Lua,
                file: "main.lua",
                from: "file:main.lua",
                at: (1, 0),
                bridged: Language::Yaml,
                source: "",
            },
            Shape {
                label: "Dart import",
                name: "package:app/util.dart",
                kind: EdgeKind::Imports,
                language: Language::Dart,
                file: "lib/main.dart",
                from: "file:lib/main.dart",
                at: (1, 0),
                bridged: Language::Yaml,
                source: "",
            },
            Shape {
                label: "Python module member",
                name: "m.ping",
                kind: EdgeKind::Calls,
                language: Language::Python,
                file: "app.py",
                from: "function:caller",
                at: (4, 4),
                bridged: Language::Java,
                source: "import pkg.mod as m\n\ndef caller():\n    m.ping()\n",
            },
        ];
        for bridge in FILL_IN {
            for shape in &shapes {
                let mut nodes =
                    bridge_nodes(shape.file, shape.language, shape.bridged, shape.language);
                nodes[0].id = shape.from.to_string();
                // In the reference's own file, in scope wherever a scope rule
                // reads one (a bare Rust name's).
                nodes[2].file_path = shape.file.to_string();
                nodes[2].qualified_name = format!("{}::other", shape.file);
                let files: Vec<(&str, &str)> = if shape.source.is_empty() {
                    Vec::new()
                } else {
                    vec![(shape.file, shape.source)]
                };
                let reference = bridge_reference(
                    shape.name,
                    shape.kind,
                    shape.language,
                    shape.file,
                    shape.from,
                    shape.at,
                );
                let name: &'static str = shape.name;
                let resolved = resolve_among(
                    "bridge-every-merge",
                    &nodes,
                    &files,
                    bridge_and_other(bridge, name, "function:bridged", 0.6, "function:other"),
                    &reference,
                )
                .unwrap_or_else(|| panic!("{bridge}, {}: resolves", shape.label));
                assert_eq!(
                    (resolved.target_node_id.as_str(), resolved.confidence),
                    ("function:other", 0.5),
                    "{bridge}, {}",
                    shape.label
                );
            }
        }
    }
}
