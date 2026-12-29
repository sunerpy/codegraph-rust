//! The stage: a read-only view of the base graph, the passes in merge
//! order, the merge, and the replacement (upstream `synthesizeCallbackEdges`
//! and `SynthesisStage`).

use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::Result;
use codegraph_core::file_class::is_test_path;
use codegraph_core::node_id::hash_content;
use codegraph_core::source_file::{SourceText, oversize_stamp, read_source_file};
use codegraph_core::types::{Edge, EdgeKind, FileRecord, Language, Node, NodeKind, UnresolvedRef};
use codegraph_extract::ExtractOptions;
use codegraph_store::queries::{MethodHeader, NodeSpan, ReferenceSite};
use codegraph_store::{ChangeSet, Store};
use rayon::prelude::*;

use super::context::ViewContext;
use super::footprint::{
    Footprint, GateInput, PASS_RECORD_VERSION, PassRecord, PassRecordHead, Predicate, Recorder,
    STAGE_RECORD_SCHEME, Slice, StageRecord, TableFootprints, TableReaders, TextGate,
    decode_output_row, keys,
};
use super::inputs::{INPUTS_KEY, Inputs, UnindexedReader};
use super::reuse::{Now, Probe, rerun_reason};
use super::shared_store::{SharedStore, SharedStoreContext, StoreRef};
use super::{
    EDGES_KEY_SUFFIX, PASS_KEY_PREFIX, STAGE_KEY, angular, arkui, c_fnptr, callback, dispatch,
    erlang, framework, go, go_dispatch, go_func_field, goframe, iface, is_synthesized, jsx, links,
    nix, react_native, registry, sveltekit, tier, vue,
};
use crate::frameworks::route_href::{RouteTableObserver, RouteTables};

/// What one run of the stage did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StageStats {
    /// The merged edges the passes produced; for a sync that kept every step
    /// and wrote back what the cascade dropped, the synthesized edges the
    /// index holds after it.
    pub edges: usize,
    /// The stored synthesized edges the replacement removed: each one the
    /// stage did not make again unchanged (W7-18c0).
    pub removed: usize,
    /// The edges it inserted: the merged ones whose identity no base edge
    /// holds and that no stored synthesized edge already equals.
    pub inserted: usize,
    /// The prerequisite steps and passes that ran, one bit each in registry
    /// order ([`step_names`]): the prerequisite steps first, then the
    /// passes. A step whose language gate is closed has no bit.
    pub rerun: u64,
    /// The steps whose recorded output a sync kept instead of running them
    /// (W9-00 row 27).
    pub reused: usize,
}

/// The prerequisite steps' and the passes' names in registry order: bit `i`
/// of [`StageStats::rerun`] is the `i`-th.
pub fn step_names() -> impl Iterator<Item = &'static str> {
    PREREQUISITES.iter().chain(PASSES).map(|(name, _, _)| *name)
}

/// How long each part of one stage run took (W9-00a), for
/// `CODEGRAPH_PHASE_TIMINGS`. Kept beside [`StageStats`], which compares as a
/// result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StageTimings {
    /// Reading the indexed files' text and the project's languages.
    pub read: Duration,
    /// Each prerequisite step and pass that ran, by its upstream name, in run
    /// order; a pass its gate closes does not run and is not listed.
    pub passes: Vec<(&'static str, Duration)>,
    /// Merging and sorting the passes' edges.
    pub merge: Duration,
    /// Replacing the stored synthesized edges with the merged ones.
    pub replace: Duration,
    /// Encoding the records of what the stage read: the files beside the
    /// index and each step's record.
    pub inputs: Duration,
    /// Whether a sync's run kept steps' recorded outputs ([`run_stage_reusing`]),
    /// rather than running every step.
    pub reusing: bool,
    /// A reusing run's reading of the records and the sync's changes.
    pub decide: Duration,
    /// Each step a reusing run kept, by its upstream name, in run order, with
    /// the time its decision took.
    pub kept: Vec<(&'static str, Duration)>,
    /// A reusing run that kept every step: writing back the synthesized
    /// edges the sync's cascade dropped, in place of the merge and the
    /// replacement.
    pub restore: Option<Duration>,
}

/// A pass: the edges it synthesizes over the view, in its own order.
type Pass = fn(&View<'_>) -> Result<Vec<Edge>>;

/// Whether a pass can find anything in a project of these file languages
/// (upstream's `gate`): a pass it closes is provably empty, so it is
/// skipped without changing the output.
type Gate = fn(&HashSet<Language>) -> bool;

fn always(_: &HashSet<Language>) -> bool {
    true
}

/// Upstream's prerequisite steps (CS:5265-5295), in their order: each
/// step's edges join the view before the next step and the passes run, so
/// all of them read those edges as base edges, and they are written beside
/// the merged edges, never merged with them (upstream inserts them first).
const PREREQUISITES: &[(&str, Gate, Pass)] = &[
    ("goMethodContains", go::gate, go::method_contains_edges),
    ("goImplements", go::gate, go::implements_edges),
];

/// The ported passes in upstream `SYNTH_PASSES` order, which is the merge
/// order: the first pass to emit a `source>target` pair keeps it.
const PASSES: &[(&str, Gate, Pass)] = &[
    ("fieldEdges", always, callback::field_edges),
    (
        "closureCollEdges",
        always,
        callback::closure_collection_edges,
    ),
    // Before the in-process emitter pass: a pair both draw keeps the edge
    // that says which tier it crosses (upstream CS:5081-5084).
    ("tierEdges", jsx::gate, tier::cross_tier_edges),
    (
        "testRequestEdges",
        tier::test_request_gate,
        tier::test_request_edges,
    ),
    ("emitterEdges", always, callback::event_emitter_edges),
    ("renderEdges", always, dispatch::react_render_edges),
    ("jsxEdges", jsx::gate, jsx::jsx_render_edges),
    (
        "vueEdges",
        |languages| languages.contains(&Language::Vue),
        vue::template_edges,
    ),
    (
        "svelteKitEdges",
        |languages| languages.contains(&Language::Svelte),
        sveltekit::load_edges,
    ),
    ("pascalEdges", always, dispatch::pascal_form_edges),
    (
        "flutterEdges",
        |languages| languages.contains(&Language::Dart),
        dispatch::flutter_build_edges,
    ),
    ("arkuiStateEdges", arkui::gate, arkui::state_build_edges),
    ("arkuiEmitter", arkui::gate, arkui::emitter_edges),
    ("arkuiRoutes", arkui::gate, arkui::router_edges),
    (
        "cppEdges",
        |languages| languages.contains(&Language::Cpp),
        dispatch::cpp_override_edges,
    ),
    ("ifaceEdges", iface::gate, iface::interface_override_edges),
    (
        "kotlinExpectActual",
        |languages| languages.contains(&Language::Kotlin),
        dispatch::kotlin_expect_actual_edges,
    ),
    ("goGrpcEdges", go::gate, go_dispatch::grpc_stub_impl_edges),
    ("rnEventEdgesList", jsx::gate, react_native::rn_event_edges),
    (
        "fabricNativeEdges",
        always,
        react_native::fabric_native_impl_edges,
    ),
    (
        "expoXPlatEdges",
        |languages| languages.contains(&Language::Swift) && languages.contains(&Language::Kotlin),
        react_native::expo_cross_platform_edges,
    ),
    (
        "rnXPlatEdges",
        jsx::gate,
        react_native::rn_cross_platform_edges,
    ),
    (
        "mybatisEdges",
        |languages| {
            (languages.contains(&Language::Java) || languages.contains(&Language::Kotlin))
                && languages.contains(&Language::Xml)
        },
        dispatch::mybatis_edges,
    ),
    (
        "ginEdges",
        go::gate,
        go_dispatch::gin_middleware_chain_edges,
    ),
    ("thunkEdges", jsx::gate, framework::redux_thunk_edges),
    ("registryEdges", always, registry::object_registry_edges),
    ("rtkEdges", jsx::gate, framework::rtk_query_edges),
    (
        "piniaEdges",
        framework::store_gate,
        framework::pinia_store_edges,
    ),
    (
        "vuexEdges",
        framework::store_gate,
        framework::vuex_dispatch_edges,
    ),
    (
        "celeryEdges",
        |languages| languages.contains(&Language::Python),
        framework::celery_dispatch_edges,
    ),
    (
        "springEdges",
        |languages| languages.contains(&Language::Java),
        framework::spring_event_edges,
    ),
    (
        "mediatrEdges",
        |languages| languages.contains(&Language::CSharp),
        framework::mediatr_dispatch_edges,
    ),
    (
        "sidekiqEdges",
        |languages| languages.contains(&Language::Ruby),
        framework::sidekiq_dispatch_edges,
    ),
    (
        "erlangBehaviourEdges",
        erlang::gate,
        erlang::behaviour_dispatch_edges,
    ),
    (
        "laravelEdges",
        |languages| languages.contains(&Language::Php),
        framework::laravel_event_edges,
    ),
    (
        "cFnPtrEdges",
        |languages| languages.contains(&Language::C) || languages.contains(&Language::Cpp),
        c_fnptr::c_fn_pointer_dispatch_edges,
    ),
    ("goframeEdges", go::gate, goframe::route_edges),
    (
        "goFuncFieldEdges",
        go::gate,
        go_func_field::func_field_edges,
    ),
    (
        "expoRouterReturnEdges",
        jsx::gate,
        links::expo_router_return_edges,
    ),
    ("nextLinkEdges", jsx::gate, links::next_link_edges),
    (
        "reactRouterLinkEdges",
        jsx::gate,
        links::react_router_link_edges,
    ),
    ("tanstackLinkEdges", jsx::gate, links::tanstack_link_edges),
    (
        "vueRouterLinkEdges",
        framework::store_gate,
        links::vue_router_link_edges,
    ),
    (
        "angularTemplateEdges",
        angular::gate,
        angular::template_edges,
    ),
    (
        "svelteKitPageEdges",
        |languages| languages.contains(&Language::Svelte),
        sveltekit::page_component_edges,
    ),
    (
        "svelteKitLinkEdges",
        |languages| languages.contains(&Language::Svelte),
        links::sveltekit_link_edges,
    ),
    ("nixOptionEdges", nix::gate, nix::option_path_edges),
];

/// The passes that take longest on large projects, by a rough relative
/// cost (upstream `SYNTH_PASS_COST_HINT`, its weights measured again on
/// this engine): passes that run at once start in this order, the heaviest
/// first, so the longest ones do not wait behind short ones; a pass not
/// listed starts after these, in registry order. A wrong weight costs wall
/// time, never edges: the merge reads the passes' outputs in registry order.
const PASS_COST_HINT: &[(&str, u32)] = &[
    ("cFnPtrEdges", 100),
    ("fieldEdges", 70),
    ("tierEdges", 68),
    ("registryEdges", 60),
    ("goFuncFieldEdges", 40),
    ("ginEdges", 30),
    ("emitterEdges", 25),
    ("ifaceEdges", 20),
    ("jsxEdges", 15),
    ("vueEdges", 12),
    ("vuexEdges", 10),
    ("piniaEdges", 5),
];

/// The relative cost [`PASS_COST_HINT`] gives `pass`; 0 when not listed.
fn cost_hint(pass: &str) -> u32 {
    PASS_COST_HINT
        .iter()
        .find(|(name, _)| *name == pass)
        .map_or(0, |(_, cost)| *cost)
}

/// The fewest indexed files a stage runs its passes at once for: below it
/// every pass is quick, most of its time is the store's queries, which the
/// lock runs one at a time anyway, and waking the pool's threads is no gain.
const PARALLEL_MIN_FILES: usize = 32;

/// The most threads a stage runs passes on at once (upstream sizes its
/// worker pool at six at most): the heaviest pass bounds the stage, and more
/// threads than this only contend for the one store connection and the CPU.
const MAX_PASS_LANES: usize = 6;

/// How a stage run hands its passes to the pool: at once from
/// [`PARALLEL_MIN_FILES`] indexed files on, the heaviest first. Only a test
/// sets another bound, starts the passes the other way round or logs which
/// ran at once.
#[derive(Clone)]
struct Dispatch {
    /// The fewest indexed files the passes run at once for.
    min_files: usize,
    /// Tests: the passes start in the reverse of the cost order.
    #[cfg(test)]
    reversed: bool,
    /// Tests: each pass that ran on a lane, as it ends.
    #[cfg(test)]
    ran_at_once: Option<Arc<Mutex<Vec<&'static str>>>>,
}

impl Default for Dispatch {
    fn default() -> Self {
        Self {
            min_files: PARALLEL_MIN_FILES,
            #[cfg(test)]
            reversed: false,
            #[cfg(test)]
            ran_at_once: None,
        }
    }
}

/// What running one step made: its edges, what it read and how long it
/// took.
type StepRun = (Vec<Edge>, Footprint, Duration);

/// `step` run over `stage` in a [`View`] of its own.
fn run_step(stage: &Stage<'_>, step: Pass) -> Result<StepRun> {
    let started = Instant::now();
    let view = View::new(stage);
    view.recorder.begin_pass();
    let made = step(&view)?;
    let footprint = view.recorder.end_pass();
    Ok((made, footprint, started.elapsed()))
}

/// Each of `passes` run over `stage`, its result in `passes`' order, up to
/// the first that fails: when the stage [`Stage::dispatches`] them, at once
/// on up to [`MAX_PASS_LANES`] threads, the calling thread and threads of
/// the pool the stage runs in, each thread taking the next pass from one
/// queue, the heaviest first ([`PASS_COST_HINT`]); otherwise one after
/// another. The calling thread takes the heaviest pass before the others
/// start. With glibc, where each thread allocates from an arena of its own
/// and one arena's free memory is not another's, that pass then reuses the
/// memory the calling thread freed before the stage, as in a run one after
/// another; with other allocators (mimalloc in the static Linux builds) the
/// choice does no harm. A pass reads only the stage and its own view, so
/// each makes and records what it would alone. The caller takes the results
/// in order and stops at the error that ends them. A failure is what a run
/// one after another meets first, the first in `passes`' order whichever
/// failed first in time: an error ends the results, a panic goes on from
/// here with its own payload. At once, a pass after a failure already seen
/// is not started, and one that started runs to its end and is dropped.
fn run_passes(stage: &Stage<'_>, passes: &[(&'static str, Pass)]) -> Result<Vec<Result<StepRun>>> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    if !stage.dispatches(passes.len())? {
        let mut runs = Vec::with_capacity(passes.len());
        for &(_, pass) in passes {
            let run = run_step(stage, pass);
            let failed = run.is_err();
            runs.push(run);
            if failed {
                break;
            }
        }
        return Ok(runs);
    }
    // The passes as (cost, place) pairs, the heaviest first, no two alike.
    // The pairs are sorted rather than the places: the release build
    // inlines `<[usize]>::reverse` into code reference resolution runs, and
    // a sort of `usize`s here would give it another caller.
    let mut by_cost: Vec<(Reverse<u32>, usize)> = passes
        .iter()
        .enumerate()
        .map(|(at, &(name, _))| (Reverse(cost_hint(name)), at))
        .collect();
    by_cost.sort_unstable();
    #[cfg(test)]
    if stage.dispatch.reversed {
        by_cost.reverse();
    }
    let order: Vec<usize> = by_cost.into_iter().map(|(_, at)| at).collect();
    // A slot per pass, written once by the lane that runs it (a panic's
    // payload is `Send` but not `Sync`, so a lock rather than a cell).
    let runs: Vec<Mutex<Option<std::thread::Result<Result<StepRun>>>>> =
        passes.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    // The first pass in `passes`' order seen failing so far: a pass after it
    // is never one a run one after another reaches.
    let first_failed = AtomicUsize::new(usize::MAX);
    let lanes = rayon::current_num_threads()
        .min(MAX_PASS_LANES)
        .min(passes.len());
    // A pass after the first failure seen is not started. A pass's panic is
    // kept as its result, so that the other lanes go on and the first
    // failure in order is the one that goes on.
    let run_at = |at: usize| {
        if at > first_failed.load(Relaxed) {
            return;
        }
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_step(stage, passes[at].1)
        }));
        if !matches!(run, Ok(Ok(_))) {
            first_failed.fetch_min(at, Relaxed);
        }
        #[cfg(test)]
        if let Some(ran) = &stage.dispatch.ran_at_once {
            ran.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(passes[at].0);
        }
        *runs[at].lock().unwrap_or_else(PoisonError::into_inner) = Some(run);
    };
    // Each lane takes the next pass in `order` until none is left. A thread
    // that waits inside a pass's own rayon work may run another lane
    // meanwhile; no pass holds a lock across such work.
    let lane = || {
        while let Some(&at) = order.get(next.fetch_add(1, Relaxed)) {
            run_at(at);
        }
    };
    // The calling thread is a lane, and takes the first pass in `order`
    // before the other lanes start.
    rayon::in_place_scope(|scope| {
        let first = order[next.fetch_add(1, Relaxed)];
        for _ in 1..lanes {
            scope.spawn(|_| lane());
        }
        run_at(first);
        lane();
    });
    let mut results = Vec::with_capacity(passes.len());
    for run in runs {
        // A pass is passed over only after one before it failed, which ends
        // this loop first.
        let run = run.into_inner().unwrap_or_else(PoisonError::into_inner);
        match run.expect("each pass before a failure ran") {
            Ok(Ok(run)) => results.push(Ok(run)),
            Ok(Err(error)) => {
                results.push(Err(error));
                break;
            }
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
    Ok(results)
}

/// Compute every synthesized edge over `store`'s base graph and replace the
/// stored ones with them in one transaction, reading the files the index
/// does not hold within `options`' scan scope. The same transaction records
/// what the stage read beside the index (W7-17b) and what each step read
/// and emitted (W9-00 row 27). The marker is the caller's.
pub fn run_stage(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
) -> Result<StageStats> {
    Ok(run_stage_timed(store, project_root, options)?.0)
}

/// [`run_stage`], and how long each of its parts took (W9-00a).
pub fn run_stage_timed(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
) -> Result<(StageStats, StageTimings)> {
    run_stage_dispatching(store, project_root, options, Dispatch::default())
}

/// [`run_stage_timed`], its passes handed to the pool as `dispatch` says.
fn run_stage_dispatching(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
    dispatch: Dispatch,
) -> Result<(StageStats, StageTimings)> {
    let mut timings = StageTimings::default();
    let output = {
        let shared = Mutex::new(&mut *store);
        let mut stage = Stage::new(&shared, project_root, options.max_file_size);
        stage.unindexed = Some(UnindexedReader::new(project_root, options));
        stage.dispatch = dispatch;
        synthesize_in(stage, &mut timings)?
    };
    let started = Instant::now();
    let rows = output.rows(options)?;
    timings.inputs = started.elapsed();
    let started = Instant::now();
    let (removed, inserted) =
        store.replace_synthesized_edges_and_rows(&output.edges, &[PASS_KEY_PREFIX], &rows)?;
    timings.replace = started.elapsed();
    Ok((
        StageStats {
            edges: output.edges.len(),
            removed,
            inserted,
            rerun: output.rerun,
            reused: 0,
        },
        timings,
    ))
}

/// [`run_stage_timed`] for a sync that knows which base-graph rows it moved
/// (`changes`, the store's change log, W9-00 row 27): each step whose record
/// says nothing it read moved keeps its recorded output, the others run
/// again. The decision reads each step's record head; a step's raw output
/// is in a row of its own, read only when a step runs again and the outputs
/// must be merged, and used only once it is the row its head names by
/// length and hash. Then the stored synthesized edges are replaced with the
/// merged ones as a whole run does. When every step is kept, and the sync
/// removed no base edge, added no node under a new id and wrote no
/// synthesized edge, the stored edges are already the merge but for the
/// ones a re-extraction's cascade dropped, which the change log holds whole,
/// and those are written back instead: no output row is read. Only the rows
/// of the steps that ran and changed are rewritten. `None`, with nothing
/// written, when the records cannot vouch for the stage: none written,
/// written by another build, over another schema, engine version, options,
/// languages or steps, a head missing, unreadable or of another version, an
/// output row missing or of another length than its head names, or, when it
/// is read, another text; the caller runs the stage whole.
pub fn run_stage_reusing(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
    changes: &ChangeSet,
) -> Result<Option<(StageStats, StageTimings)>> {
    run_stage_reusing_dispatching(store, project_root, options, changes, Dispatch::default())
}

/// [`run_stage_reusing`], the passes it runs again handed to the pool as
/// `dispatch` says.
fn run_stage_reusing_dispatching(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
    changes: &ChangeSet,
    dispatch: Dispatch,
) -> Result<Option<(StageStats, StageTimings)>> {
    let mut timings = StageTimings::default();
    let output = {
        let shared = Mutex::new(&mut *store);
        let mut stage = Stage::new(&shared, project_root, options.max_file_size);
        stage.unindexed = Some(UnindexedReader::new(project_root, options));
        stage.dispatch = dispatch;
        let Some(output) = synthesize_reusing(
            &mut stage,
            StoreRef::Shared(&shared),
            project_root,
            options,
            changes,
            &mut timings,
        )?
        else {
            return Ok(None);
        };
        output
    };
    let started = Instant::now();
    let mut rows = Vec::new();
    for (name, record) in &output.records {
        // A head names its output row by length and hash: an unchanged one
        // is an unchanged output, and an output row is written only when
        // the hash it is named by moves.
        let written = record.to_rows()?;
        let key = head_key(name);
        if store.get_project_metadata(&key)?.as_deref() == Some(written.head_row.as_str()) {
            continue;
        }
        let same_output = output.heads.get(name).is_some_and(|old| {
            old.edges_bytes == written.head.edges_bytes && old.edges_hash == written.head.edges_hash
        });
        rows.push((key, written.head_row));
        if !same_output {
            rows.push((edges_key(name), written.edges_row));
        }
    }
    let inputs = serde_json::to_string(&output.read)?;
    if store.get_project_metadata(INPUTS_KEY)?.as_deref() != Some(inputs.as_str()) {
        rows.push((INPUTS_KEY.to_string(), inputs));
    }
    timings.inputs = started.elapsed();
    let started = Instant::now();
    let (edges, removed, inserted) = match &output.edges {
        Some(edges) => {
            let (removed, inserted) =
                store.replace_synthesized_edges_and_rows(edges, &[], &rows)?;
            timings.replace = started.elapsed();
            (edges.len(), removed, inserted)
        }
        None => {
            let inserted = store.restore_synthesized_edges(&changes.synthesized.removed, &rows)?;
            let held = store.synthesized_edge_count()?;
            timings.restore = Some(started.elapsed());
            (held, 0, inserted)
        }
    };
    Ok(Some((
        StageStats {
            edges,
            removed,
            inserted,
            rerun: output.rerun,
            reused: output.reused,
        },
        timings,
    )))
}

/// What a reusing stage run made: its edges, `None` when every step kept its
/// output and the cascade's edges are written back instead; what its steps
/// read beside the index (the kept steps' records and the others' reads);
/// the records of the steps that ran; the stored heads the decision read;
/// and which ran and how many kept their output.
struct ReusingOutput {
    edges: Option<Vec<Edge>>,
    read: Inputs,
    records: Vec<(&'static str, PassRecord)>,
    heads: HashMap<&'static str, PassRecordHead>,
    rerun: u64,
    reused: usize,
}

/// The `project_metadata` key of `step`'s record head.
fn head_key(step: &str) -> String {
    format!("{PASS_KEY_PREFIX}{step}")
}

/// The `project_metadata` key of `step`'s raw-output row.
fn edges_key(step: &str) -> String {
    format!("{PASS_KEY_PREFIX}{step}{EDGES_KEY_SUFFIX}")
}

/// A step's stored record head: `None` when it is missing, does not read
/// as this layout, or is of another version, the single-row layout of
/// version 1 among them, so a record is never read in part.
fn record_head(store: StoreRef<'_>, step: &str) -> Result<Option<PassRecordHead>> {
    Ok(store
        .read(|store| store.get_project_metadata(&head_key(step)))?
        .and_then(|row| serde_json::from_str::<PassRecordHead>(&row).ok())
        .filter(|head| head.version == PASS_RECORD_VERSION))
}

/// Whether `step`'s output row is there with the length its head names,
/// read from the row's header (`octet_length`), not its text.
fn edges_row_present(store: StoreRef<'_>, step: &str, head: &PassRecordHead) -> Result<bool> {
    Ok(
        store.read(|store| store.project_metadata_bytes(&edges_key(step)))?
            == Some(head.edges_bytes),
    )
}

/// A step's recorded raw output, read to be merged: `None` when its row is
/// missing, is not the one its head names (length and SHA-256), or does not
/// decode (base64, inflate, JSON).
fn recorded_edges(
    store: StoreRef<'_>,
    step: &str,
    head: &PassRecordHead,
) -> Result<Option<Vec<Edge>>> {
    Ok(store
        .read(|store| store.get_project_metadata(&edges_key(step)))?
        .filter(|row| head.holds(row))
        .and_then(|row| output_edges(&row)))
}

/// The edges an `:edges` row holds: `None` when it does not decode.
fn output_edges(row: &str) -> Option<Vec<Edge>> {
    let json = decode_output_row(row)?;
    serde_json::from_str::<Vec<Edge>>(&json).ok()
}

/// The stage over `stage` keeping each step its record vouches for (see
/// [`run_stage_reusing`]); `None` when the records cannot vouch for it.
fn synthesize_reusing(
    stage: &mut Stage<'_>,
    store: StoreRef<'_>,
    project_root: &Path,
    options: &ExtractOptions,
    changes: &ChangeSet,
    timings: &mut StageTimings,
) -> Result<Option<ReusingOutput>> {
    let started = Instant::now();
    let languages = stage.file_languages()?;
    let mut language_names: Vec<String> = languages
        .iter()
        .map(|language| language.as_str().to_string())
        .collect();
    language_names.sort();
    let expected = StageRecord {
        scheme: STAGE_RECORD_SCHEME,
        engine: super::VERSION.to_string(),
        build: super::BUILD_IDENTITY.to_string(),
        schema: codegraph_store::migrations::CURRENT_SCHEMA_VERSION,
        options: options_digest(options),
        languages: language_names,
        passes: PREREQUISITES
            .iter()
            .chain(PASSES)
            .filter(|(_, gate, _)| gate(&languages))
            .map(|(name, _, _)| (*name).to_string())
            .collect(),
    };
    let recorded = store
        .read(|store| store.get_project_metadata(STAGE_KEY))?
        .and_then(|row| serde_json::from_str::<StageRecord>(&row).ok());
    if recorded.as_ref() != Some(&expected) {
        return Ok(None);
    }
    // Every step's head, and its output row there with the length the head
    // names: anything else leaves the stage unvouched for.
    let mut heads: HashMap<&'static str, PassRecordHead> = HashMap::new();
    for (name, gate, _) in PREREQUISITES.iter().chain(PASSES) {
        if !gate(&languages) {
            continue;
        }
        let Some(head) = record_head(store, name)? else {
            return Ok(None);
        };
        if !edges_row_present(store, name, &head)? {
            return Ok(None);
        }
        heads.insert(*name, head);
    }
    let mut probe = Probe::new(changes);
    let now = Now::new(store, project_root, options);
    timings.reusing = true;
    timings.decide = started.elapsed();

    let mut read = Inputs::new();
    let mut records = Vec::new();
    let mut rerun = 0_u64;
    let mut reused = 0_usize;
    // Each prerequisite step that ran, its edges as made; a kept one's are
    // decoded into the overlay only once a later step reads them.
    let mut prerequisites: Vec<(&'static str, Option<Vec<Edge>>)> = Vec::new();
    let mut overlaid = 0;
    for (at, (name, gate, step)) in PREREQUISITES.iter().enumerate() {
        if !gate(&languages) {
            continue;
        }
        let started = Instant::now();
        let head = &heads[name];
        if rerun_reason(head, &probe, &now, &View::new(stage))?.is_none() {
            read.extend(head.unindexed.clone());
            prerequisites.push((*name, None));
            reused += 1;
            timings.kept.push((*name, started.elapsed()));
            continue;
        }
        // A prerequisite step's last output is what the later steps read:
        // a record past its size keeps none to tell what moved, and without
        // it nothing after the step can be vouched for.
        if head.untracked.iter().any(|what| what == "record-size") {
            return Ok(None);
        }
        let Some(before) = recorded_edges(store, name, head)? else {
            return Ok(None);
        };
        if !overlay_kept(stage, store, &heads, &mut prerequisites, overlaid)? {
            return Ok(None);
        }
        let (made, footprint, _) = run_step(stage, *step)?;
        probe.moved_overlay(&before, &made);
        read.extend(footprint.unindexed.clone());
        records.push((*name, PassRecord::new(&made, &footprint)));
        stage.overlay.extend(made.iter().cloned());
        prerequisites.push((*name, Some(made)));
        overlaid = prerequisites.len();
        rerun |= 1 << at;
        timings.passes.push((*name, started.elapsed()));
    }
    // Every pass decided against the final probe first, on its record's
    // decision fields.
    let mut decided = Vec::with_capacity(PASSES.len());
    for (at, (name, gate, pass)) in PASSES.iter().enumerate() {
        if !gate(&languages) {
            continue;
        }
        let started = Instant::now();
        let head = &heads[name];
        let keep = rerun_reason(head, &probe, &now, &View::new(stage))?.is_none();
        if keep {
            read.extend(head.unindexed.clone());
        }
        decided.push((
            at,
            *name,
            *pass,
            keep,
            !head.gates.is_empty(),
            started.elapsed(),
        ));
    }
    let all_kept = rerun == 0 && decided.iter().all(|(_, _, _, keep, _, _)| *keep);
    if all_kept && can_restore(changes) {
        for (_, name, _, _, _, decide) in &decided {
            reused += 1;
            timings.kept.push((*name, *decide));
        }
        return Ok(Some(ReusingOutput {
            edges: None,
            read,
            records,
            heads,
            rerun,
            reused,
        }));
    }
    // The outputs are merged: the kept steps' are read, a pass that runs
    // again and scans files has the texts read at once, as a whole run does.
    if !overlay_kept(stage, store, &heads, &mut prerequisites, overlaid)? {
        return Ok(None);
    }
    if decided
        .iter()
        .any(|(_, _, _, keep, gated, _)| !keep && *gated)
    {
        let started = Instant::now();
        stage.read_texts()?;
        timings.read = started.elapsed();
    }
    // The passes that run again run first, at once when the stage
    // dispatches them; then each pass in registry order takes its kept
    // output or its run's, stopping where a run one after another would.
    let again: Vec<(&'static str, Pass)> = decided
        .iter()
        .filter(|(_, _, _, keep, _, _)| !keep)
        .map(|(_, name, pass, _, _, _)| (*name, *pass))
        .collect();
    let mut runs = run_passes(stage, &again)?.into_iter();
    let mut passes = Vec::with_capacity(decided.len());
    for (at, name, _, keep, _, decide) in decided {
        if keep {
            let started = Instant::now();
            let Some(edges) = recorded_edges(store, name, &heads[name])? else {
                return Ok(None);
            };
            passes.push(edges);
            reused += 1;
            timings.kept.push((name, decide + started.elapsed()));
            continue;
        }
        let (made, footprint, took) = runs.next().expect("each pass that runs again ran")?;
        read.extend(footprint.unindexed.clone());
        records.push((name, PassRecord::new(&made, &footprint)));
        passes.push(made);
        rerun |= 1 << (PREREQUISITES.len() + at);
        timings.passes.push((name, decide + took));
    }
    let edges: Vec<Edge> = prerequisites
        .into_iter()
        .flat_map(|(_, made)| made.unwrap_or_default())
        .collect();
    let started = Instant::now();
    let edges = combine(edges, passes, &MockGuard::of(store)?)?;
    timings.merge = started.elapsed();
    Ok(Some(ReusingOutput {
        edges: Some(edges),
        read,
        records,
        heads,
        rerun,
        reused,
    }))
}

/// The kept prerequisite steps from `from` on, their recorded edges read
/// into `prerequisites` and the overlay in step order, before a later step
/// reads them; `false` when an output row is not the one its head names.
fn overlay_kept(
    stage: &mut Stage<'_>,
    store: StoreRef<'_>,
    heads: &HashMap<&'static str, PassRecordHead>,
    prerequisites: &mut [(&'static str, Option<Vec<Edge>>)],
    from: usize,
) -> Result<bool> {
    for &mut (step, ref mut made) in prerequisites.iter_mut().skip(from) {
        if made.is_none() {
            let Some(edges) = recorded_edges(store, step, &heads[step])? else {
                return Ok(false);
            };
            stage.overlay.extend(edges.iter().cloned());
            *made = Some(edges);
        }
    }
    Ok(true)
}

/// Whether, for a run that kept every step, writing back the synthesized
/// edges the sync's cascade dropped leaves what replacing the stored ones
/// with the kept outputs merged would. The stored ones were that merge but
/// for the edges the insert skipped, an identity a base edge held or a node
/// that was not there, so the sync must have removed no base edge (it frees
/// an identity such an edge takes), added no node under a new id (such an
/// edge now has its node) and written no synthesized edge.
fn can_restore(changes: &ChangeSet) -> bool {
    if !changes.edges.removed.is_empty() || !changes.synthesized.added.is_empty() {
        return false;
    }
    let removed: HashSet<&str> = changes
        .nodes
        .removed
        .iter()
        .map(|node| node.id.as_str())
        .collect();
    changes
        .nodes
        .added
        .iter()
        .all(|node| removed.contains(node.id.as_str()))
}

/// Every per-file text check a pass scans with ([`View::gated_texts`]), by
/// name: what a sync asks again of a changed file (W9-00 row 27).
static GATES: [&TextGate; 13] = [
    &callback::EMITTER_GATE,
    &registry::REGISTRY_GATE,
    &tier::TIER_GATE,
    &jsx::JSX_GATE,
    &jsx::JSX_WRAPPER_GATE,
    &framework::PINIA_FACTORY_GATE,
    &framework::PINIA_USE_GATE,
    &framework::VUEX_GATE,
    &framework::CELERY_GATE,
    &framework::SPRING_GATE,
    &framework::SIDEKIQ_GATE,
    &erlang::CALLBACK_GATE,
    &erlang::DISPATCH_GATE,
];

/// The gate a record names.
pub(super) fn gate_named(name: &str) -> Option<&'static TextGate> {
    GATES.iter().copied().find(|gate| gate.name == name)
}

/// Every synthesized edge over `store`'s base graph: each prerequisite
/// step's, and each pass's merged in registry order, sorted. It reads the
/// indexed files only, never a file the index does not hold.
pub fn synthesize(store: &mut Store, project_root: &Path, max_file_size: u64) -> Result<Vec<Edge>> {
    let shared = Mutex::new(store);
    Ok(synthesize_in(
        Stage::new(&shared, project_root, max_file_size),
        &mut StageTimings::default(),
    )?
    .edges)
}

/// The rows a stage run over `store` would write beside its edges
/// ([`StageOutput::rows`]), computed without writing anything: the control
/// the record tests compare with.
#[doc(hidden)]
pub fn stage_rows(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
) -> Result<Vec<(String, String)>> {
    let shared = Mutex::new(store);
    let mut stage = Stage::new(&shared, project_root, options.max_file_size);
    stage.unindexed = Some(UnindexedReader::new(project_root, options));
    synthesize_in(stage, &mut StageTimings::default())?.rows(options)
}

/// Each step whose gate opens over `store`, run alone in a view of its own
/// after the prerequisite steps before it (whose overlay it reads, and whose
/// reads are not its own), with the row its record would be: what a stage
/// run records for the step whatever other steps share its view's caches
/// (W9-00 row 27's control of the footprints).
#[doc(hidden)]
pub fn records_alone(
    store: &mut Store,
    project_root: &Path,
    options: &ExtractOptions,
) -> Result<Vec<(String, String)>> {
    let languages: HashSet<Language> = store.file_languages()?.into_iter().collect();
    let steps: Vec<&(&str, Gate, Pass)> = PREREQUISITES.iter().chain(PASSES).collect();
    let shared = Mutex::new(store);
    let mut rows = Vec::new();
    for (index, (name, gate, run)) in steps.iter().enumerate() {
        if !gate(&languages) {
            continue;
        }
        let mut stage = Stage::new(&shared, project_root, options.max_file_size);
        stage.unindexed = Some(UnindexedReader::new(project_root, options));
        for (at, (_, gate, step)) in PREREQUISITES.iter().enumerate() {
            if at < index && gate(&languages) {
                let made = step(&View::new(&stage))?;
                stage.overlay.extend(made);
            }
        }
        let (made, footprint, _) = run_step(&stage, *run)?;
        let written = PassRecord::new(&made, &footprint).to_rows()?;
        rows.push((head_key(name), written.head_row));
        rows.push((edges_key(name), written.edges_row));
    }
    Ok(rows)
}

/// What one stage run made: its edges, what it read beside the index, the
/// indexed files' languages, and each step's record, in run order.
pub(super) struct StageOutput {
    pub(super) edges: Vec<Edge>,
    pub(super) read: Inputs,
    pub(super) languages: Vec<String>,
    pub(super) records: Vec<(&'static str, PassRecord)>,
    /// The steps that ran, one bit each in registry order
    /// ([`StageStats::rerun`]).
    pub(super) rerun: u64,
}

impl StageOutput {
    /// The `project_metadata` rows the run writes: [`STAGE_KEY`], the two
    /// rows of each step that ran (its head under [`PASS_KEY_PREFIX`] and its
    /// output's row), and [`INPUTS_KEY`].
    pub(super) fn rows(&self, options: &ExtractOptions) -> Result<Vec<(String, String)>> {
        let stage = StageRecord {
            scheme: STAGE_RECORD_SCHEME,
            engine: super::VERSION.to_string(),
            build: super::BUILD_IDENTITY.to_string(),
            schema: codegraph_store::migrations::CURRENT_SCHEMA_VERSION,
            options: options_digest(options),
            languages: self.languages.clone(),
            passes: self
                .records
                .iter()
                .map(|(name, _)| (*name).to_string())
                .collect(),
        };
        let mut rows = vec![(STAGE_KEY.to_string(), serde_json::to_string(&stage)?)];
        for (name, record) in &self.records {
            let written = record.to_rows()?;
            rows.push((head_key(name), written.head_row));
            rows.push((edges_key(name), written.edges_row));
        }
        rows.push((INPUTS_KEY.to_string(), serde_json::to_string(&self.read)?));
        Ok(rows)
    }
}

/// The digest of the options the stage reads: the size bound of the files
/// it reads and the scan scope of the files the index does not hold, never
/// the project's place on disk.
pub(super) fn options_digest(options: &ExtractOptions) -> String {
    hash_content(&format!(
        "max_file_size={}\ninclude={:?}\nexclude={:?}\nignore_dirs={:?}\nignore_paths={:?}\n",
        options.max_file_size,
        options.include,
        options.exclude,
        options.ignore_dirs,
        options.ignore_paths,
    ))
}

/// The stage over `stage`, with what it read beside the index and each
/// step's record, timing its parts into `timings`: the prerequisite steps
/// one after another, each adding its edges to the overlay the later steps
/// read; then the passes, which read the overlay and not one another, at
/// once when the stage dispatches them ([`run_passes`]), merged in registry
/// order.
fn synthesize_in(mut stage: Stage<'_>, timings: &mut StageTimings) -> Result<StageOutput> {
    let started = Instant::now();
    stage.read_texts()?;
    let languages = stage.file_languages()?;
    timings.read = started.elapsed();
    let mut edges = Vec::new();
    let mut records = Vec::new();
    let mut rerun = 0_u64;
    for (at, (name, gate, step)) in PREREQUISITES.iter().enumerate() {
        if gate(&languages) {
            let (made, footprint, took) = run_step(&stage, *step)?;
            records.push((*name, PassRecord::new(&made, &footprint)));
            stage.overlay.extend(made.iter().cloned());
            edges.extend(made);
            rerun |= 1 << at;
            timings.passes.push((*name, took));
        }
    }
    let gated: Vec<(usize, &'static str, Pass)> = PASSES
        .iter()
        .enumerate()
        .filter(|(_, (_, gate, _))| gate(&languages))
        .map(|(at, (name, _, pass))| (at, *name, *pass))
        .collect();
    let to_run: Vec<(&'static str, Pass)> =
        gated.iter().map(|&(_, name, pass)| (name, pass)).collect();
    let mut passes = Vec::with_capacity(gated.len());
    for ((at, name, _), run) in gated.into_iter().zip(run_passes(&stage, &to_run)?) {
        let (made, footprint, took) = run?;
        records.push((name, PassRecord::new(&made, &footprint)));
        passes.push(made);
        rerun |= 1 << (PREREQUISITES.len() + at);
        timings.passes.push((name, took));
    }
    let read = stage
        .unindexed
        .take()
        .map(UnindexedReader::into_inputs)
        .unwrap_or_default();
    let started = Instant::now();
    let edges = combine(edges, passes, &MockGuard::of(stage.store())?)?;
    timings.merge = started.elapsed();
    let mut languages: Vec<String> = languages
        .iter()
        .map(|language| language.as_str().to_string())
        .collect();
    languages.sort();
    Ok(StageOutput {
        edges,
        read,
        languages,
        records,
        rerun,
    })
}

/// The stage's output: the prerequisite steps' edges as they are (upstream
/// inserts them before the passes run) beside the passes' merged ones,
/// sorted.
fn combine(
    prerequisites: Vec<Edge>,
    passes: Vec<Vec<Edge>>,
    mocks: &MockGuard<'_>,
) -> Result<Vec<Edge>> {
    let mut edges = prerequisites;
    edges.extend(merge(passes, mocks)?);
    edges.sort_by(edge_order);
    Ok(edges)
}

/// Upstream's merge: each edge takes its `source>target` key, and a later
/// edge with a taken key is dropped, so the earlier pass keeps the pair. An
/// edge whose identity a base edge holds stays here and is ignored by the
/// insert (`idx_edges_identity`), still holding its key, as upstream's stage
/// trigger skips it after the merge. An edge from code outside a test into a
/// manual mock's node is dropped too, whatever pass drew it ([`MockGuard`]).
fn merge(passes: Vec<Vec<Edge>>, mocks: &MockGuard<'_>) -> Result<Vec<Edge>> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut merged = Vec::new();
    for edge in passes.into_iter().flatten() {
        if seen.insert((edge.source.clone(), edge.target.clone())) && !mocks.drops(&edge)? {
            merged.push(edge);
        }
    }
    merged.sort_by(edge_order);
    Ok(merged)
}

/// The nodes of the indexed Jest or Vitest manual mocks (`__mocks__/`): a
/// mock answers only for test code, so the merge drops an edge from code
/// that is no test into one of them, whatever pass paired the two (upstream
/// #2790). The prerequisite steps' edges are not merged, so not guarded.
struct MockGuard<'a> {
    /// The store the edges' sources are read from; none when no mock is
    /// indexed.
    store: Option<StoreRef<'a>>,
    ids: HashSet<String>,
}

impl<'a> MockGuard<'a> {
    /// The guard over what `store` indexes. Read off the store rather than
    /// through the view, so no step's footprint records the file list; the
    /// store returns only the mocks' paths, so a project without one reads
    /// no path.
    fn of(store: StoreRef<'a>) -> Result<Self> {
        let mut ids = HashSet::new();
        for path in store.read(Store::manual_mock_file_paths)? {
            ids.extend(
                store
                    .read(|store| store.nodes_by_file_path(&path))?
                    .into_iter()
                    .map(|node| node.id),
            );
        }
        Ok(Self {
            store: (!ids.is_empty()).then_some(store),
            ids,
        })
    }

    /// A guard that drops nothing.
    #[cfg(test)]
    fn none() -> Self {
        Self {
            store: None,
            ids: HashSet::new(),
        }
    }

    /// Whether `edge` reaches a mock's node from a node of code that is no
    /// test. An edge whose source is gone is kept, as upstream keeps it.
    fn drops(&self, edge: &Edge) -> Result<bool> {
        let Some(store) = self.store else {
            return Ok(false);
        };
        if !self.ids.contains(&edge.target) {
            return Ok(false);
        }
        Ok(store
            .read(|store| store.node_by_id(&edge.source))?
            .is_some_and(|source| !is_test_path(&source.file_path)))
    }
}

/// The order the stage writes edges in.
fn edge_order(a: &Edge, b: &Edge) -> Ordering {
    (&a.source, &a.target, a.kind.as_str(), a.line, a.col).cmp(&(
        &b.source,
        &b.target,
        b.kind.as_str(),
        b.line,
        b.col,
    ))
}

/// The order upstream's node lookups return (`ORDER BY file_path,
/// start_line, id`), which a pass's caps and first matches follow.
pub(super) fn node_order(a: &Node, b: &Node) -> Ordering {
    (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
}

/// Upstream's `methodAndFunctionNodes`: every method, then every function,
/// each in [`node_order`].
fn callable_order(a: &Node, b: &Node) -> Ordering {
    let rank = |node: &Node| node.kind != NodeKind::Method;
    rank(a).cmp(&rank(b)).then_with(|| node_order(a, b))
}

/// The order of upstream's edge lookups past the kind: by the other end,
/// then line and column (`ORDER BY kind, source, line, col` into a node,
/// `kind, target, line, col` out of one; `None` first, as SQLite's NULL).
fn edge_end_order(end: impl Fn(&Edge) -> &str) -> impl Fn(&Edge, &Edge) -> Ordering {
    move |a, b| (end(a), a.line, a.col).cmp(&(end(b), b.line, b.col))
}

/// What the view reads of a file (see [`View::text`]).
#[derive(Clone)]
pub(super) enum Read {
    /// Its text, as the index holds it.
    Text(Arc<str>),
    /// No text, the same every time while the files table holds what it
    /// holds: no row, or the row of a file over the size bound (or not
    /// source) that still reads as its row says.
    Absent,
    /// A file whose row the disk no longer matches, or that could not be
    /// read (H2): read as absent, never sliced by its old nodes' lines.
    Drifted,
}

/// The files table, read once, by path.
struct FileTable {
    records: Vec<FileRecord>,
    by_path: HashMap<String, usize>,
}

/// The node kinds of [`Store::classes_and_members_by_file_paths`].
const CLASS_AND_MEMBER_KINDS: [&str; 3] = ["class", "method", "property"];
/// The node kinds of [`Store::layouts_and_callables_by_file_path`].
const LAYOUT_AND_CALLABLE_KINDS: [&str; 4] = ["struct", "union", "function", "method"];
/// The node kinds of [`Store::enclosing_candidates_by_file_path`].
const ENCLOSING_KINDS: [&str; 3] = ["function", "method", "component"];

/// `let $stage` (mutable) be a [`Stage`] over `$store`, a `&mut Store`, its
/// lock beside it in the caller's scope (tests only).
#[cfg(test)]
macro_rules! test_stage {
    ($stage:ident, $store:expr, $root:expr, $max:expr) => {
        let shared = ::std::sync::Mutex::new($store);
        #[allow(unused_mut)]
        let mut $stage = $crate::synthesis::stage::Stage::new(&shared, $root, $max);
    };
}
#[cfg(test)]
pub(super) use test_stage;

/// What the steps of one stage run share: the base graph's store behind one
/// lock, the prerequisite steps' edges, the indexed files' rows and texts
/// read once, the reader of the files the index does not hold, and the
/// routers' route tables with what each one's build read. It is `Sync`: the
/// passes read it at once from several threads, each through a [`View`] of
/// its own.
pub(super) struct Stage<'a> {
    /// The store, one call at a time on any thread.
    store: &'a (dyn SharedStore + 'a),
    project_root: PathBuf,
    max_file_size: u64,
    /// The edges of the stage's [`PREREQUISITES`], which the later steps
    /// and the passes read beside the base graph's. Only the stage adds to
    /// it, between steps.
    overlay: Overlay,
    /// Every indexed file's read, taken at once before the steps and the
    /// passes ([`Self::read_texts`]) and read without a lock after.
    texts_at_once: HashMap<String, Read>,
    /// Every other read, the first time a step asks for it.
    texts: Mutex<HashMap<String, Read>>,
    /// Every indexed file's row, read the first time a step walks them.
    files: OnceLock<FileTable>,
    /// The reader of the files the index does not hold, when the stage may
    /// read them ([`run_stage`]; never under [`synthesize`]).
    unindexed: Option<UnindexedReader>,
    /// The routers' route tables of this stage run, each built the first
    /// time a step asks for it through a [`ViewContext`] (W7-18a). Every
    /// step reads these, through [`View::route_tables`], which names the
    /// step's recorder to [`Self::table_readers`].
    route_tables: Arc<RouteTables>,
    /// The observer of [`Self::route_tables`]: which step's recorder is told
    /// of a build or reuse on each thread.
    table_readers: Arc<TableReaders>,
    /// What each route table's build read, which joins each reader's
    /// footprint.
    table_footprints: TableFootprints,
    /// How the passes are handed to the pool.
    dispatch: Dispatch,
}

impl<'a> Stage<'a> {
    pub(super) fn new(
        store: &'a (dyn SharedStore + 'a),
        project_root: &Path,
        max_file_size: u64,
    ) -> Self {
        let table_readers = Arc::new(TableReaders::default());
        Self {
            store,
            project_root: project_root.to_path_buf(),
            max_file_size,
            overlay: Overlay::default(),
            texts_at_once: HashMap::new(),
            texts: Mutex::new(HashMap::new()),
            files: OnceLock::new(),
            unindexed: None,
            route_tables: Arc::new(RouteTables::observed(
                Arc::clone(&table_readers) as Arc<dyn RouteTableObserver>
            )),
            table_readers,
            table_footprints: TableFootprints::default(),
            dispatch: Dispatch::default(),
        }
    }

    /// The store, as a context reaches it.
    fn store(&self) -> StoreRef<'a> {
        StoreRef::Shared(self.store)
    }

    /// The languages of the indexed files (upstream
    /// `getDistinctFileLanguages`): the stage's, which open the passes'
    /// gates, so no step's.
    fn file_languages(&self) -> Result<HashSet<Language>> {
        Ok(self
            .store()
            .read(|store| store.file_languages())?
            .into_iter()
            .collect())
    }

    fn file_table(&self) -> Result<&FileTable> {
        if let Some(table) = self.files.get() {
            return Ok(table);
        }
        let mut records = self.store().read(|store| store.all_files())?;
        records.sort_by(|a, b| a.path.cmp(&b.path));
        let by_path = records
            .iter()
            .enumerate()
            .map(|(at, stored)| (stored.path.clone(), at))
            .collect();
        // Two steps that ask at once read the same rows; either table is
        // the one kept.
        let _ = self.files.set(FileTable { records, by_path });
        Ok(self.files.get().expect("the files table was set above"))
    }

    /// Every indexed file's [`View::text`], read at once before the steps
    /// and the passes (W7-15p): the file records in one query, the files in
    /// parallel. The event-emitter pass reads every indexed file in each
    /// stage, so this reads no file the passes would not; a path the files
    /// table lacks is still read when asked for.
    pub(super) fn read_texts(&mut self) -> Result<()> {
        let root = &self.project_root;
        let max_file_size = self.max_file_size;
        let table = self.file_table()?;
        let texts: Vec<(String, Read)> = table
            .records
            .par_iter()
            .map(|stored| (stored.path.clone(), fresh_text(root, stored, max_file_size)))
            .collect();
        self.texts_at_once.extend(texts);
        Ok(())
    }

    /// Whether `steps` passes run at once on the threads of the pool the
    /// stage runs in: two of them or more, more than one thread, and no
    /// small project ([`Dispatch::min_files`]), whose passes take less than
    /// waking the threads.
    fn dispatches(&self, steps: usize) -> Result<bool> {
        if steps < 2 || rayon::current_num_threads() < 2 {
            return Ok(false);
        }
        Ok(self.file_table()?.records.len() >= self.dispatch.min_files)
    }
}

/// What a step reads: the stage run's shared [`Stage`], each read recorded
/// into the step's own footprint (W9-00 row 27, `footprint.rs`). Each step
/// has one of its own, with its own recorder, so steps that run at once
/// record apart.
pub(super) struct View<'a> {
    stage: &'a Stage<'a>,
    /// What this step reads.
    recorder: Arc<Recorder>,
    /// The line index of each text this step read by line, by path: the
    /// step's own, so steps that run at once share none, and dropped with
    /// the view ([`Self::indexed`]).
    line_indexes: Mutex<HashMap<String, LineIndex>>,
}

impl<'a> View<'a> {
    pub(super) fn new(stage: &'a Stage<'a>) -> Self {
        Self {
            stage,
            recorder: Arc::new(Recorder::sharing(&stage.table_footprints)),
            line_indexes: Mutex::new(HashMap::new()),
        }
    }

    /// The store, as a context reaches it.
    fn store(&self) -> StoreRef<'a> {
        self.stage.store()
    }

    /// The recorder of what the step running reads.
    pub(super) fn recorder(&self) -> &Recorder {
        &self.recorder
    }

    /// The view as the [`crate::types::ResolutionContext`] a router's table,
    /// its href readers and import resolution read through (see
    /// [`ViewContext`]).
    pub(super) fn context(&self) -> ViewContext<'_, 'a> {
        let store = SharedStoreContext::new(
            self.stage.store,
            self.stage.project_root.to_string_lossy().into_owned(),
            self.stage.max_file_size,
        );
        ViewContext::new(self, store)
    }

    /// The route tables of this stage run ([`ViewContext`]'s), whose next
    /// build or reuse on this thread is told to this step's recorder
    /// ([`TableReaders`]).
    pub(super) fn route_tables(&self) -> Arc<RouteTables> {
        self.stage.table_readers.reading(&self.recorder);
        Arc::clone(&self.stage.route_tables)
    }

    /// The text of `path`, a file the index does not hold, as
    /// [`UnindexedReader::text`] reads and records it; `None` when the
    /// stage reads no such file.
    pub(super) fn unindexed_text(&self, path: &str) -> Option<Arc<str>> {
        let reader = self.stage.unindexed.as_ref()?;
        let text = reader.text(path);
        if let Some(relative) = UnindexedReader::relative(path) {
            let hash = text.as_deref().map(hash_content);
            self.recorder.unindexed(&relative, hash.as_deref());
        }
        text
    }

    /// The project-relative path an unindexed `path` is read under, `None`
    /// for one leaving the root.
    pub(super) fn unindexed_path(path: &str) -> Option<String> {
        UnindexedReader::relative(path)
    }

    /// The Go modules of the `go.mod` files above `files`, read from disk
    /// within the root: Go's control inputs (`control_inputs.rs`), which a
    /// sync that sees one change recomputes the stage whole for.
    pub(super) fn go_modules(&self, files: &[String]) -> Vec<crate::types::GoModule> {
        self.recorder.key(keys::files());
        crate::context::load_go_modules_pub(&self.stage.project_root.to_string_lossy(), files)
    }

    /// Whether the files table flags `file` as generated (upstream
    /// `generatedPredicateFor`'s stored half; its path half is
    /// [`codegraph_core::file_class::is_generated_file`]).
    pub(super) fn is_flagged_generated(&self, file: &str) -> bool {
        self.recorder.key(keys::file_row(file));
        self.file_record(file)
            .is_some_and(|stored| stored.generated)
    }

    /// The base edges of `kind` into `target`, and the overlay's, by source,
    /// line and column.
    pub(super) fn edges_into(&self, target: &str, kind: EdgeKind) -> Result<Vec<Edge>> {
        self.recorder.key(keys::edges_into(target, kind.as_str()));
        let mut edges: Vec<Edge> = self
            .store()
            .read(|store| store.edges_by_target_kind(target, Some(kind)))?
            .into_iter()
            .filter(|edge| !is_synthesized(edge))
            .collect();
        edges.extend(self.stage.overlay.reaching(target, kind).cloned());
        edges.sort_by(edge_end_order(|edge| &edge.source));
        Ok(edges)
    }

    /// The base edges of `kind` out of `source`, and the overlay's, by
    /// target, line and column.
    pub(super) fn edges_from(&self, source: &str, kind: EdgeKind) -> Result<Vec<Edge>> {
        self.recorder.key(keys::edges_from(source, kind.as_str()));
        let mut edges: Vec<Edge> = self
            .store()
            .read(|store| store.edges_by_source_kind(source, Some(kind)))?
            .into_iter()
            .filter(|edge| !is_synthesized(edge))
            .collect();
        edges.extend(self.stage.overlay.out_of(source, kind).cloned());
        edges.sort_by(edge_end_order(|edge| &edge.target));
        Ok(edges)
    }

    /// [`Self::edges_into`] of each of `targets`, by target: the same edges
    /// in the same order, read with one query a chunk of targets rather
    /// than one a target (W7-15b's cost revision). A target without edges
    /// has no entry.
    pub(super) fn edges_into_each(
        &self,
        targets: &[String],
        kind: EdgeKind,
    ) -> Result<HashMap<String, Vec<Edge>>> {
        let keys: Vec<u64> = targets
            .iter()
            .map(|target| keys::edges_into(target, kind.as_str()))
            .collect();
        self.recorder.keys(&keys);
        let mut by_end: HashMap<String, Vec<Edge>> = HashMap::new();
        for edge in self
            .store()
            .read(|store| store.edges_by_targets_kind(targets, kind))?
        {
            if !is_synthesized(&edge) {
                by_end.entry(edge.target.clone()).or_default().push(edge);
            }
        }
        for target in targets.iter().collect::<HashSet<_>>() {
            let overlay: Vec<Edge> = self.stage.overlay.reaching(target, kind).cloned().collect();
            if !overlay.is_empty() {
                by_end.entry(target.clone()).or_default().extend(overlay);
            }
        }
        for edges in by_end.values_mut() {
            edges.sort_by(edge_end_order(|edge| &edge.source));
        }
        Ok(by_end)
    }

    /// The ones of `targets` a `calls` edge reaches from a node written in
    /// one of `languages`: the base edges and the overlay's, without the
    /// stored synthesized ones, as [`Self::edges_into_each`] reads them
    /// (W7-21's cost revision). The base edges come with one query that
    /// reads their sources' languages, neither every edge into a target nor
    /// a caller's whole row. A caller whose language moves under its id is
    /// no edge change, so that is read too.
    pub(super) fn called_from(
        &self,
        targets: &[String],
        languages: &[Language],
    ) -> Result<HashSet<String>> {
        let mut keys: Vec<u64> = targets
            .iter()
            .map(|target| keys::edges_into(target, EdgeKind::Calls.as_str()))
            .collect();
        keys.push(keys::language_move());
        self.recorder.keys(&keys);
        let mut called: HashSet<String> = self
            .store()
            .read(|store| store.calls_into_from_languages(targets, languages))?
            .into_iter()
            .filter(|edge| !is_synthesized(edge))
            .map(|edge| edge.target)
            .collect();
        let wanted: HashSet<&str> = targets.iter().map(String::as_str).collect();
        let overlaid: Vec<&Edge> = self
            .stage
            .overlay
            .of_kind(EdgeKind::Calls)
            .filter(|edge| wanted.contains(edge.target.as_str()) && !called.contains(&edge.target))
            .collect();
        if !overlaid.is_empty() {
            let callers: Vec<String> = overlaid.iter().map(|edge| edge.source.clone()).collect();
            let keys: Vec<u64> = callers.iter().map(|caller| keys::node(caller)).collect();
            self.recorder.keys(&keys);
            let callers = self.store().read(|store| store.nodes_by_ids(&callers))?;
            for edge in overlaid {
                if callers
                    .get(&edge.source)
                    .is_some_and(|caller| languages.contains(&caller.language))
                {
                    called.insert(edge.target.clone());
                }
            }
        }
        Ok(called)
    }

    /// [`Self::edges_from`] of each of `sources`, by source, read as
    /// [`Self::edges_into_each`] reads into its targets.
    pub(super) fn edges_from_each(
        &self,
        sources: &[String],
        kind: EdgeKind,
    ) -> Result<HashMap<String, Vec<Edge>>> {
        let keys: Vec<u64> = sources
            .iter()
            .map(|source| keys::edges_from(source, kind.as_str()))
            .collect();
        self.recorder.keys(&keys);
        let mut by_end: HashMap<String, Vec<Edge>> = HashMap::new();
        for edge in self
            .store()
            .read(|store| store.edges_by_sources_kind(sources, kind))?
        {
            if !is_synthesized(&edge) {
                by_end.entry(edge.source.clone()).or_default().push(edge);
            }
        }
        for source in sources.iter().collect::<HashSet<_>>() {
            let overlay: Vec<Edge> = self.stage.overlay.out_of(source, kind).cloned().collect();
            if !overlay.is_empty() {
                by_end.entry(source.clone()).or_default().extend(overlay);
            }
        }
        for edges in by_end.values_mut() {
            edges.sort_by(edge_end_order(|edge| &edge.target));
        }
        Ok(by_end)
    }

    /// Every base edge of `kind`, and the overlay's.
    pub(super) fn edges_of_kind(&self, kind: EdgeKind) -> Result<Vec<Edge>> {
        self.recorder.key(keys::edges_of_kind(kind.as_str()));
        let mut edges: Vec<Edge> = self
            .store()
            .read(|store| store.edges_by_kind(kind))?
            .into_iter()
            .filter(|edge| !is_synthesized(edge))
            .collect();
        edges.extend(self.stage.overlay.of_kind(kind).cloned());
        Ok(edges)
    }

    pub(super) fn node(&self, id: &str) -> Result<Option<Node>> {
        self.recorder.key(keys::node(id));
        Ok(self.store().read(|store| store.node_by_id(id))?)
    }

    /// The nodes of `ids` that exist, by id, read with one query a chunk.
    pub(super) fn nodes(&self, ids: &[String]) -> Result<HashMap<String, Node>> {
        let keys: Vec<u64> = ids.iter().map(|id| keys::node(id)).collect();
        self.recorder.keys(&keys);
        Ok(self.store().read(|store| store.nodes_by_ids(ids))?)
    }

    /// The nodes whose qualified name is `qualified`, in [`node_order`].
    pub(super) fn nodes_qualified(&self, qualified: &str) -> Result<Vec<Node>> {
        self.recorder.key(keys::qualified(qualified));
        let mut nodes = self
            .store()
            .read(|store| store.nodes_by_qualified_name(qualified))?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// The `language` nodes whose decorators may hold `decorator` (see
    /// [`Store::nodes_with_decorator`]), in [`node_order`].
    pub(super) fn nodes_with_decorator(
        &self,
        language: Language,
        decorator: &str,
    ) -> Result<Vec<Node>> {
        self.recorder.predicate(Predicate::Decorator {
            language: language.as_str().to_string(),
            pattern: format!("%\"{decorator}\"%"),
        });
        let mut nodes = self
            .store()
            .read(|store| store.nodes_with_decorator(language, decorator))?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// The nodes of `file`, by line and id (upstream `getNodesByFile`).
    pub(super) fn nodes_in_file(&self, file: &str) -> Result<Vec<Node>> {
        self.recorder.key(keys::file_nodes(file));
        let mut nodes = self.store().read(|store| store.nodes_by_file_path(file))?;
        nodes.sort_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)));
        Ok(nodes)
    }

    fn record_file_kinds<'f>(&self, files: impl IntoIterator<Item = &'f str>, kinds: &[&str]) {
        let mut keys = Vec::new();
        for file in files {
            keys.extend(kinds.iter().map(|kind| keys::file_kind(file, kind)));
        }
        self.recorder.keys(&keys);
    }

    /// The classes, methods and properties of each of `files`, by file, in
    /// [`Self::nodes_in_file`]'s order, read with one query for them all
    /// (W7-18d's cost revision); a file without any has no entry.
    pub(super) fn classes_and_members_in_files(
        &self,
        files: &[String],
    ) -> Result<HashMap<String, Vec<Node>>> {
        self.record_file_kinds(files.iter().map(String::as_str), &CLASS_AND_MEMBER_KINDS);
        let mut by_file: HashMap<String, Vec<Node>> = HashMap::new();
        for node in self
            .store()
            .read(|store| store.classes_and_members_by_file_paths(files))?
        {
            by_file
                .entry(node.file_path.clone())
                .or_default()
                .push(node);
        }
        for nodes in by_file.values_mut() {
            nodes.sort_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)));
        }
        Ok(by_file)
    }

    /// The structs, unions, functions and methods of [`Self::nodes_in_file`],
    /// in the same order, read without the others (W7-17a).
    pub(super) fn layouts_and_callables_in_file(&self, file: &str) -> Result<Vec<Node>> {
        self.record_file_kinds([file], &LAYOUT_AND_CALLABLE_KINDS);
        let mut nodes = self
            .store()
            .read(|store| store.layouts_and_callables_by_file_path(file))?;
        nodes.sort_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)));
        Ok(nodes)
    }

    /// The nodes of [`Self::nodes_in_file`] that [`enclosing_fn`] can
    /// return, in the same order, read without the others (W7-15d's cost
    /// revision): `enclosing_fn` over them gives what it gives over every
    /// node of the file.
    pub(super) fn callables_in_file(&self, file: &str) -> Result<Vec<Node>> {
        self.record_file_kinds([file], &ENCLOSING_KINDS);
        let mut nodes = self
            .store()
            .read(|store| store.enclosing_candidates_by_file_path(file))?;
        nodes.sort_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)));
        Ok(nodes)
    }

    fn record_kinds_in(&self, kinds: &[&str], languages: &[Language]) {
        let mut keys = Vec::new();
        for kind in kinds {
            keys.extend(
                languages
                    .iter()
                    .map(|language| keys::kind_in(kind, language.as_str())),
            );
        }
        self.recorder.keys(&keys);
    }

    /// The nodes of `kinds` written in `languages`, in [`node_order`]
    /// (upstream `iterateNodesByKindIn`).
    pub(super) fn nodes_of_kinds_in(
        &self,
        kinds: &[NodeKind],
        languages: &[Language],
    ) -> Result<Vec<Node>> {
        let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
        self.record_kinds_in(&names, languages);
        // Empty kinds never reach the store from here, as from no other
        // caller: the release build then compiles the store's function
        // without its empty-kinds test, as reference resolution runs it.
        let mut nodes = self.store().read(|store| {
            if kinds.is_empty() {
                Ok(Vec::new())
            } else {
                store.nodes_of_kinds_in_languages(kinds, languages)
            }
        })?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// [`Self::nodes_of_kinds_in`]'s nodes as [`NodeSpan`]s (id, name,
    /// file, lines), in the same [`node_order`] (W7-24 cost, OD-B73).
    pub(super) fn node_spans_of_kinds_in(
        &self,
        kinds: &[NodeKind],
        languages: &[Language],
    ) -> Result<Vec<NodeSpan>> {
        let names: Vec<&str> = kinds.iter().map(|kind| kind.as_str()).collect();
        self.record_kinds_in(&names, languages);
        let mut spans = self
            .store()
            .read(|store| store.node_spans_of_kinds_in_languages(kinds, languages))?;
        spans.sort_by(|a, b| {
            (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
        });
        Ok(spans)
    }

    /// The [`MethodHeader`]s of the methods written in `languages`, in
    /// [`node_order`]: [`Self::nodes_of_kinds_in`]'s methods, five fields of
    /// each (W7-21's cost revision).
    pub(super) fn method_headers_in(&self, languages: &[Language]) -> Result<Vec<MethodHeader>> {
        self.record_kinds_in(&[NodeKind::Method.as_str()], languages);
        let mut headers = self
            .store()
            .read(|store| store.method_headers_in_languages(languages))?;
        headers.sort_by(|a, b| {
            (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
        });
        Ok(headers)
    }

    /// The nodes of `kind` whose signature holds `text` (see
    /// [`Store::nodes_of_kind_whose_signature_holds`]), in [`node_order`].
    pub(super) fn nodes_of_kind_whose_signature_holds(
        &self,
        kind: NodeKind,
        text: &str,
    ) -> Result<Vec<Node>> {
        self.recorder.predicate(Predicate::Signature {
            node_kind: kind.as_str().to_string(),
            text: text.to_string(),
        });
        let mut nodes = self
            .store()
            .read(|store| store.nodes_of_kind_whose_signature_holds(kind, text))?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// The nodes of `kind`, in [`node_order`] (upstream `getNodesByKind`).
    pub(super) fn nodes_of_kind(&self, kind: NodeKind) -> Result<Vec<Node>> {
        self.recorder.key(keys::kind(kind.as_str()));
        let mut nodes = self.store().read(|store| store.nodes_by_kind(kind))?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// The nodes named `name`, in [`node_order`].
    pub(super) fn nodes_named(&self, name: &str) -> Result<Vec<Node>> {
        self.recorder.key(keys::name(name));
        let mut nodes = self.store().read(|store| store.nodes_by_name(name))?;
        nodes.sort_by(node_order);
        Ok(nodes)
    }

    /// The functions and methods a name pattern can match (see
    /// [`Store::callables_named_like`]): the methods, then the functions.
    pub(super) fn callables_named_like(
        &self,
        globs: &[&str],
        likes: &[&str],
        names: &[&str],
    ) -> Result<Vec<Node>> {
        let owned = |values: &[&str]| values.iter().map(|value| (*value).to_string()).collect();
        self.recorder.predicate(Predicate::Callables {
            globs: owned(globs),
            likes: owned(likes),
            names: owned(names),
        });
        let mut nodes = self
            .store()
            .read(|store| store.callables_named_like(globs, likes, names))?;
        nodes.sort_by(callable_order);
        Ok(nodes)
    }

    /// The functions and methods written in `languages`: the methods, then
    /// the functions.
    pub(super) fn callables_in_languages(&self, languages: &[Language]) -> Result<Vec<Node>> {
        self.record_kinds_in(
            &[NodeKind::Function.as_str(), NodeKind::Method.as_str()],
            languages,
        );
        let mut nodes = self
            .store()
            .read(|store| store.callables_in_languages(languages))?;
        nodes.sort_by(callable_order);
        Ok(nodes)
    }

    /// The indexed files of `languages`, by path.
    pub(super) fn files_of_languages(&self, languages: &[Language]) -> Result<Vec<String>> {
        let keys: Vec<u64> = languages
            .iter()
            .map(|language| keys::files_of(language.as_str()))
            .collect();
        self.recorder.keys(&keys);
        let mut files = Vec::new();
        for language in languages {
            files.extend(
                self.store()
                    .read(|store| store.file_paths_of_language(*language))?,
            );
        }
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// Every indexed file, by path (upstream `getAllFilePaths`).
    pub(super) fn files(&self) -> Result<Vec<String>> {
        self.recorder.key(keys::files());
        let mut files = self.store().read(|store| store.file_paths())?;
        files.sort();
        Ok(files)
    }

    /// Every unresolved reference of `kind`, in row order: what resolution
    /// left of it.
    pub(super) fn unresolved_refs_of_kind(&self, kind: EdgeKind) -> Result<Vec<UnresolvedRef>> {
        self.recorder.key(keys::refs_of_kind(kind.as_str()));
        Ok(self
            .store()
            .read(|store| store.unresolved_refs_of_kind(kind))?)
    }

    /// The stored references (`unresolved_refs` and `resolved_refs`) at
    /// `site`.
    pub(super) fn refs_at(&self, site: ReferenceSite) -> Result<Vec<UnresolvedRef>> {
        self.recorder
            .key(keys::site(&site.from_node_id, site.line, site.col));
        Ok(self
            .store()
            .read(|store| store.stored_refs_at_sites(&[site].into_iter().collect()))?)
    }

    /// `file`'s text while it is what the index holds: its size and
    /// modification time are the recorded ones, or its content hashes to the
    /// recorded hash (the MCP engine's freshness probe). A file that drifted
    /// since it was indexed is read as absent, never sliced by its old
    /// nodes' lines, and the step that read it is not kept for a later sync
    /// (H2): the sync that reindexes it recomputes the step.
    pub(super) fn text(&self, file: &str) -> Option<Arc<str>> {
        self.recorder.key(keys::text(file));
        match self.read(file) {
            Read::Text(text) => Some(text),
            Read::Absent => None,
            Read::Drifted => {
                self.recorder.taint();
                None
            }
        }
    }

    /// Lines `start..=end` of `file`'s [`Self::text`], joined back as
    /// upstream's `sliceLines` reads them ([`LineIndex::read`]). Only the
    /// lines are recorded, with their hash, so a change elsewhere in the
    /// file keeps the step.
    pub(super) fn text_lines(&self, file: &str, start: i64, end: i64) -> Option<String> {
        self.lines(file, start, end, false)
    }

    /// Line `line` of `file`'s [`Self::text`], as `split('\n').nth(line - 1)`
    /// reads it, recorded as [`Self::text_lines`] records its lines.
    pub(super) fn text_line(&self, file: &str, line: i64) -> Option<String> {
        self.lines(file, line, line, true)
    }

    fn lines(&self, file: &str, start: i64, end: i64, line: bool) -> Option<String> {
        match self.read(file) {
            Read::Text(text) => {
                let lines = self.read_lines(file, &text, start, end, line);
                self.recorder.slice(Slice {
                    path: file.to_string(),
                    start,
                    end,
                    line,
                    hash: lines.as_deref().map(hash_content),
                });
                lines
            }
            Read::Absent => {
                self.recorder.key(keys::text(file));
                None
            }
            Read::Drifted => {
                self.recorder.key(keys::text(file));
                self.recorder.taint();
                None
            }
        }
    }

    /// `read` over the [`LineIndex`] of `text`, `file`'s text as this view
    /// read it: the one the view keeps for `file` when it indexes `text`
    /// itself, else a new one kept in its place, so the step finds a text's
    /// line breaks once however many reads by line it makes (upstream
    /// 4eb8c2a5 keeps the last file's lines). `read` runs under the view's
    /// lock and reads only the index.
    fn indexed<R>(&self, file: &str, text: &Arc<str>, read: impl FnOnce(&mut LineIndex) -> R) -> R {
        let mut indexes = self
            .line_indexes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !indexes.get(file).is_some_and(|index| index.indexes(text)) {
            indexes.insert(file.to_string(), LineIndex::new(Arc::clone(text)));
        }
        read(indexes.get_mut(file).expect("the index is kept above"))
    }

    /// Lines `start..=end` of `text`, `file`'s text as this view read it,
    /// as [`Self::text_lines`] reads them, or line `start` as
    /// [`Self::text_line`] does (`line`), recording nothing.
    pub(super) fn read_lines(
        &self,
        file: &str,
        text: &Arc<str>,
        start: i64,
        end: i64,
        line: bool,
    ) -> Option<String> {
        self.indexed(file, text, |index| {
            index.read(start, end, line).map(str::to_string)
        })
    }

    /// Lines `skip..skip + take` (0-based) of `text`, `file`'s text as this
    /// view read it, joined by their line breaks as `split('\n')` cuts and
    /// `join("\n")` joins them; `None` when the text has no line `skip` or
    /// no line is asked for. Records nothing: the step recorded the text
    /// where it read it.
    pub(super) fn lines_of(
        &self,
        file: &str,
        text: &Arc<str>,
        skip: usize,
        take: usize,
    ) -> Option<String> {
        self.indexed(file, text, |index| {
            index.lines(skip, take).map(str::to_string)
        })
    }

    /// The 1-based line of byte `offset` of `text`, `file`'s text as this
    /// view read it: one more than the line breaks before it. Records
    /// nothing.
    pub(super) fn line_of(&self, file: &str, text: &Arc<str>, offset: usize) -> i64 {
        self.indexed(file, text, |index| index.line(offset))
    }

    /// The indexed files of `gate`'s scope that `keep` keeps, by path, with
    /// their texts, of those whose text `gate` passes under `flags`. Only the
    /// files it passes are recorded: a file it fails is read and dropped,
    /// and a later sync asks the gate again of a changed file.
    pub(super) fn gated_texts(
        &self,
        gate: &'static TextGate,
        flags: u32,
        keep: impl Fn(&str) -> bool,
    ) -> Result<Vec<(String, Arc<str>)>> {
        let table = self.stage.file_table()?;
        let mut passed = Vec::new();
        for stored in &table.records {
            if !(gate.scope)(&stored.path, stored.language) || !keep(&stored.path) {
                continue;
            }
            match self.read(&stored.path) {
                Read::Text(text) => {
                    let input = GateInput { text: &text, flags };
                    if (gate.check)(&input) {
                        passed.push((stored.path.clone(), text));
                    }
                }
                Read::Absent => {}
                Read::Drifted => self.recorder.taint(),
            }
        }
        let contributors: Vec<String> = passed.iter().map(|(path, _)| path.clone()).collect();
        self.recorder.gate(gate.name, flags, &contributors);
        Ok(passed)
    }

    /// What the view reads of `file`, cached for the stage run.
    pub(super) fn read(&self, file: &str) -> Read {
        if let Some(read) = self.stage.texts_at_once.get(file) {
            return read.clone();
        }
        if let Some(cached) = self
            .stage
            .texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(file)
        {
            return cached.clone();
        }
        let read = match self.file_record(file) {
            Some(stored) => fresh_text(&self.stage.project_root, &stored, self.stage.max_file_size),
            None => Read::Absent,
        };
        // Two steps that read a file at once read the same; the first kept
        // is the one every later read is given.
        self.stage
            .texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(file.to_string())
            .or_insert(read)
            .clone()
    }

    /// `file`'s row of the files table, if it has one.
    pub(super) fn file_record(&self, file: &str) -> Option<FileRecord> {
        if let Some(table) = self.stage.files.get() {
            return table.by_path.get(file).map(|&at| table.records[at].clone());
        }
        self.store()
            .read(|store| store.file_by_path(file))
            .ok()
            .flatten()
    }
}

/// What the view reads of `stored`'s file (see [`View::text`]): its text
/// when it is read within the size bound and its size and modification time
/// are the recorded ones or its content hashes to the recorded hash; absent
/// for a file over the bound or not source that still reads as its row
/// says; drifted otherwise.
fn fresh_text(project_root: &Path, stored: &FileRecord, max_file_size: u64) -> Read {
    // A row that leaves the root lexically is not read (S1f): it reads as
    // a file that could not be read.
    // `pathutil::lexical_path_within_root`'s rule, under a `Path` root.
    let Some(relative) = crate::pathutil::lexical_relative(&stored.path) else {
        return Read::Drifted;
    };
    let full = project_root.join(relative);
    let Ok((metadata, source)) = read_source_file(&full, &stored.path, max_file_size) else {
        return Read::Drifted;
    };
    let stat_matches = stored.size == metadata.len() as i64
        && metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|since| since.as_millis() as i64 == stored.modified_at);
    match source {
        SourceText::Text(text) => {
            if !stat_matches && stored.content_hash != hash_content(&text) {
                return Read::Drifted;
            }
            Read::Text(Arc::from(text))
        }
        SourceText::Oversize(size) => {
            if stat_matches || stored.content_hash == hash_content(&oversize_stamp(size)) {
                Read::Absent
            } else {
                Read::Drifted
            }
        }
        SourceText::MpegTransportStream => {
            if stat_matches {
                Read::Absent
            } else {
                Read::Drifted
            }
        }
        // The reader returns a failed read as an error, read as drifted
        // above; this is never it.
        SourceText::Unreadable(_) => Read::Drifted,
    }
}

/// The prerequisite steps' edges, indexed by each end.
#[derive(Default)]
struct Overlay {
    edges: Vec<Edge>,
    by_source: HashMap<String, Vec<usize>>,
    by_target: HashMap<String, Vec<usize>>,
}

impl Overlay {
    fn extend(&mut self, edges: impl IntoIterator<Item = Edge>) {
        for edge in edges {
            let at = self.edges.len();
            self.by_source
                .entry(edge.source.clone())
                .or_default()
                .push(at);
            self.by_target
                .entry(edge.target.clone())
                .or_default()
                .push(at);
            self.edges.push(edge);
        }
    }

    fn at<'o>(&'o self, slots: Option<&'o Vec<usize>>) -> impl Iterator<Item = &'o Edge> {
        slots.into_iter().flatten().map(|&at| &self.edges[at])
    }

    fn out_of(&self, source: &str, kind: EdgeKind) -> impl Iterator<Item = &Edge> {
        self.at(self.by_source.get(source))
            .filter(move |edge| edge.kind == kind)
    }

    fn reaching(&self, target: &str, kind: EdgeKind) -> impl Iterator<Item = &Edge> {
        self.at(self.by_target.get(target))
            .filter(move |edge| edge.kind == kind)
    }

    fn of_kind(&self, kind: EdgeKind) -> impl Iterator<Item = &Edge> {
        self.edges.iter().filter(move |edge| edge.kind == kind)
    }
}

/// Counts `$bytes`, the bytes of a text read to find where its lines break,
/// on the calling thread (tests only, [`line_steps`]); compiled out of every
/// other build, `$bytes` with it.
macro_rules! step {
    ($bytes:expr) => {{
        #[cfg(test)]
        $crate::synthesis::stage::line_steps::add($bytes);
    }};
}
pub(super) use step;

/// The bytes the line reads on this thread scanned for line breaks, as
/// [`step`] counts them (tests only): what a pass's reads by line cost,
/// counted rather than timed, so a test can bound it.
#[cfg(test)]
pub(super) mod line_steps {
    use std::cell::Cell;

    thread_local! {
        static STEPS: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) fn add(bytes: usize) {
        STEPS.with(|steps| steps.set(steps.get() + bytes));
    }

    /// The bytes counted on this thread since the last take, the count
    /// starting again.
    pub(crate) fn take() -> usize {
        STEPS.with(|steps| steps.replace(0))
    }
}

/// A project of hand-written files whose index holds exactly the nodes
/// given, with no parser in between (tests only).
#[cfg(test)]
pub(super) mod test_project {
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    use codegraph_core::node_id::hash_content;
    use codegraph_core::types::{FileRecord, Language, Node, NodeKind};
    use codegraph_store::Store;

    /// A store under a new temporary directory, `files` written under it
    /// and indexed as they are (`(path, language, text)`), `nodes` in it.
    pub(crate) fn project(
        name: &str,
        files: &[(&str, Language, &str)],
        nodes: &[Node],
    ) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "cg-lines-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        store.upsert_nodes(nodes).unwrap();
        for &(path, language, text) in files {
            let full = dir.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, text).unwrap();
            store
                .upsert_file(&FileRecord {
                    path: path.to_string(),
                    content_hash: hash_content(text),
                    language,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: 0,
                    errors: Vec::new(),
                    generated: false,
                })
                .unwrap();
        }
        (store, dir)
    }

    /// The node `name` of `kind` in `file` over `lines`, its id unique to
    /// the four.
    pub(crate) fn node(
        kind: NodeKind,
        name: &str,
        file: &str,
        language: Language,
        lines: (i64, i64),
    ) -> Node {
        Node {
            id: format!("{}:{file}:{name}:{}", kind.as_str(), lines.0),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: file.to_string(),
            language,
            start_line: lines.0,
            end_line: lines.1,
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
}

/// The 1-based line of a byte offset into one source, its newlines indexed
/// once (upstream `makeLineAt`).
pub(super) struct LineAt {
    newlines: Vec<usize>,
    base: i64,
}

impl LineAt {
    /// Lines of `source`, which starts at line `base`.
    pub(super) fn new(source: &str, base: i64) -> Self {
        step!(source.len());
        Self {
            newlines: source.match_indices('\n').map(|(at, _)| at).collect(),
            base,
        }
    }

    pub(super) fn line(&self, offset: usize) -> i64 {
        self.base + self.newlines.partition_point(|&at| at < offset) as i64
    }
}

/// A text's lines as `split('\n')` cuts it, its line breaks found only as
/// far as the reads so far needed: a step that reads many nodes or
/// matches of one text scans it once, and a read never scans further than
/// splitting the text for that read alone would.
pub(super) struct LineIndex {
    /// The text, held so the index is read over no other.
    text: Arc<str>,
    /// The offset of each `\n` before `scanned`, in order.
    newlines: Vec<usize>,
    /// How far the text is scanned: its start, just past a `\n`, or its
    /// end.
    scanned: usize,
}

impl LineIndex {
    pub(super) fn new(text: Arc<str>) -> Self {
        Self {
            text,
            newlines: Vec::new(),
            scanned: 0,
        }
    }

    /// Whether this indexes `text` itself, the same allocation: the index
    /// holds its text, so no other text is at that address.
    fn indexes(&self, text: &Arc<str>) -> bool {
        Arc::ptr_eq(&self.text, text)
    }

    /// Scans on to the next `\n`, or the end.
    fn scan_one(&mut self) {
        let from = self.scanned;
        self.scanned = match self.text[from..].find('\n') {
            Some(at) => {
                self.newlines.push(from + at);
                from + at + 1
            }
            None => self.text.len(),
        };
        step!(self.scanned - from);
    }

    /// The 1-based line of byte `offset`: one more than the `\n`s before
    /// it (upstream `makeLineAt`, as [`LineAt`]).
    pub(super) fn line(&mut self, offset: usize) -> i64 {
        while self.scanned < offset.min(self.text.len()) {
            self.scan_one();
        }
        1 + self.newlines.partition_point(|&at| at < offset) as i64
    }

    /// Lines `skip..skip + take` (0-based), as
    /// `split('\n').skip(skip).take(take)` joined by `\n` reads them: the
    /// text from line `skip`'s start to the last line's end. `None` when the
    /// text has no line `skip` or `take` is 0.
    pub(super) fn lines(&mut self, skip: usize, take: usize) -> Option<&str> {
        if take == 0 {
            return None;
        }
        // The `\n` that ends the last line asked for, or the text's end.
        let last = skip.saturating_add(take - 1);
        while self.newlines.len() <= last && self.scanned < self.text.len() {
            self.scan_one();
        }
        let start = match skip {
            0 => 0,
            _ => *self.newlines.get(skip - 1)? + 1,
        };
        let end = self.newlines.get(last).copied().unwrap_or(self.text.len());
        Some(&self.text[start..end])
    }

    /// Lines `start..=end` (1-based) as upstream's `sliceLines` reads them,
    /// `None` without both; or line `start` as `split('\n').nth(start - 1)`
    /// does (`line`).
    pub(super) fn read(&mut self, start: i64, end: i64, line: bool) -> Option<&str> {
        if line {
            let at = usize::try_from(start - 1).ok()?;
            return self.lines(at, 1);
        }
        if start < 1 || end < 1 {
            return None;
        }
        let take = (end - start + 1).max(0) as usize;
        Some(self.lines((start - 1) as usize, take).unwrap_or(""))
    }
}

/// Lines `start..=end` of `content`, joined back (upstream `sliceLines`);
/// `None` without both: what [`LineIndex::read`] reads, split again for
/// each read (tests only).
#[cfg(test)]
pub(super) fn slice_lines(content: &str, start: i64, end: i64) -> Option<String> {
    if start < 1 || end < 1 {
        return None;
    }
    let lines: Vec<&str> = content
        .split('\n')
        .skip((start - 1) as usize)
        .take((end - start + 1).max(0) as usize)
        .collect();
    Some(lines.join("\n"))
}

/// The innermost function, method or component whose lines hold `line`
/// (upstream `enclosingFn`): of those, the latest-starting, a later one in
/// `nodes`' order winning a tie.
pub(super) fn enclosing_fn(nodes: &[Node], line: i64) -> Option<&Node> {
    let mut best: Option<&Node> = None;
    for node in nodes {
        if !matches!(
            node.kind,
            NodeKind::Method | NodeKind::Function | NodeKind::Component
        ) {
            continue;
        }
        if node.start_line <= line && node.end_line.max(node.start_line) >= line {
            if best.is_none_or(|best| node.start_line >= best.start_line) {
                best = Some(node);
            }
        }
    }
    best
}

/// The latest-starting constant or variable whose lines hold `line`
/// (upstream `enclosingValue`): the value a top-level registration is
/// written inside, a later one in `nodes`' order winning a tie.
pub(super) fn enclosing_value(nodes: &[Node], line: i64) -> Option<&Node> {
    let mut best: Option<&Node> = None;
    for node in nodes {
        if !matches!(node.kind, NodeKind::Constant | NodeKind::Variable) {
            continue;
        }
        if node.start_line <= line && node.end_line.max(node.start_line) >= line {
            if best.is_none_or(|best| node.start_line >= best.start_line) {
                best = Some(node);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "cg-synthesis-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("index.db")).unwrap();
        (store, dir)
    }

    fn function(id: &str, file: &str) -> Node {
        Node {
            id: id.to_string(),
            kind: NodeKind::Function,
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: file.to_string(),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 2,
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

    fn synthesized(source: &str, target: &str, by: &str) -> Edge {
        Edge {
            id: None,
            source: source.to_string(),
            target: target.to_string(),
            kind: EdgeKind::Calls,
            metadata: Some(serde_json::json!({ "synthesizedBy": by })),
            line: None,
            col: None,
            provenance: Some("heuristic".to_string()),
        }
    }

    /// Upstream's merge: the first pass to emit a `source>target` pair keeps
    /// it, whatever a later pass says of the pair; the output is sorted.
    #[test]
    fn merge_keeps_the_first_edge_of_a_pair() {
        let by = |edge: &Edge| edge.metadata.as_ref().unwrap()["synthesizedBy"].clone();
        let merged = merge(
            vec![
                vec![
                    synthesized("c", "b", "callback"),
                    synthesized("a", "b", "callback"),
                ],
                vec![
                    synthesized("a", "b", "event-emitter"),
                    synthesized("a", "c", "event-emitter"),
                ],
            ],
            &MockGuard::none(),
        )
        .unwrap();
        let rows: Vec<(String, String, serde_json::Value)> = merged
            .iter()
            .map(|edge| (edge.source.clone(), edge.target.clone(), by(edge)))
            .collect();
        assert_eq!(
            rows,
            [
                ("a".to_string(), "b".to_string(), "callback".into()),
                ("a".to_string(), "c".to_string(), "event-emitter".into()),
                ("c".to_string(), "b".to_string(), "callback".into()),
            ]
        );
    }

    /// A prerequisite step's edge takes no `source>target` key: a pass's
    /// edge between the same two nodes is kept beside it.
    #[test]
    fn combine_keeps_prerequisite_edges_out_of_the_merge() {
        let contains = Edge {
            kind: EdgeKind::Contains,
            provenance: None,
            ..synthesized("a", "b", "go-method-contains")
        };
        let combined = combine(
            vec![contains],
            vec![vec![synthesized("a", "b", "callback")]],
            &MockGuard::none(),
        )
        .unwrap();
        let rows: Vec<(&str, &str, &str)> = combined
            .iter()
            .map(|edge| {
                (
                    edge.source.as_str(),
                    edge.target.as_str(),
                    edge.kind.as_str(),
                )
            })
            .collect();
        assert_eq!(rows, [("a", "b", "calls"), ("a", "b", "contains")]);
    }

    /// A run that kept every step writes back what the cascade dropped only
    /// while that leaves the merge's rows (W9-00 row 27): a base edge the
    /// sync removed frees an identity an edge the insert ignored takes now,
    /// a node under a new id gives an edge the insert skipped its node, and
    /// a synthesized edge written before the stage is not the merge's.
    #[test]
    fn the_cascade_is_written_back_only_while_no_identity_moved() {
        use codegraph_store::{EdgeImage, NodeImage, SynthesizedEdge};
        let node = |id: &str, end_line: i64| NodeImage {
            id: id.to_string(),
            kind: "function".to_string(),
            name: id.to_string(),
            qualified_name: id.to_string(),
            file_path: "src/a.ts".to_string(),
            language: "typescript".to_string(),
            start_line: 1,
            end_line,
            signature: None,
            decorators: None,
        };
        let base = EdgeImage {
            source: "a".to_string(),
            target: "b".to_string(),
            kind: "calls".to_string(),
            line: Some(3),
            col: Some(4),
        };
        let dropped = SynthesizedEdge {
            source: "b".to_string(),
            target: "a".to_string(),
            kind: "calls".to_string(),
            metadata: Some(r#"{"synthesizedBy":"callback"}"#.to_string()),
            line: None,
            col: None,
            provenance: Some("heuristic".to_string()),
        };
        let mut changes = ChangeSet::default();
        changes.synthesized.removed.push(dropped.clone());
        assert!(can_restore(&changes), "the cascade alone");
        changes.edges.added.push(base.clone());
        assert!(can_restore(&changes), "an added base edge frees nothing");
        changes.edges.removed.push(base);
        assert!(!can_restore(&changes), "a removed one does");
        let mut changes = ChangeSet::default();
        changes.synthesized.added.push(dropped);
        assert!(!can_restore(&changes), "a synthesized edge written");
        let mut changes = ChangeSet::default();
        changes.nodes.removed.push(node("a", 3));
        changes.nodes.added.push(node("a", 4));
        assert!(can_restore(&changes), "a node rewritten under its id");
        changes.nodes.added.push(node("b", 3));
        assert!(!can_restore(&changes), "a node under a new id");
    }

    /// A pass reads the base graph: the stored synthesized edges of the last
    /// stage are outside the view, as a fresh index has none before it.
    #[test]
    fn the_view_reads_only_base_edges() {
        let (mut store, dir) = temp_store("view");
        store
            .upsert_nodes(&[
                function("a", "src/a.ts"),
                function("b", "src/b.ts"),
                function("c", "src/c.ts"),
            ])
            .unwrap();
        let base = Edge {
            line: Some(3),
            col: Some(1),
            metadata: None,
            provenance: None,
            ..synthesized("a", "b", "base")
        };
        store
            .insert_edges(&[
                base,
                synthesized("a", "b", "callback"),
                synthesized("c", "b", "event-emitter"),
                synthesized("a", "c", "callback"),
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let ends = |edges: Vec<Edge>| -> Vec<(String, String, Option<i64>)> {
            edges
                .into_iter()
                .map(|edge| (edge.source, edge.target, edge.line))
                .collect()
        };
        let base_end = vec![("a".to_string(), "b".to_string(), Some(3))];
        assert_eq!(
            ends(view.edges_into("b", EdgeKind::Calls).unwrap()),
            base_end
        );
        assert_eq!(
            ends(view.edges_from("a", EdgeKind::Calls).unwrap()),
            base_end
        );
        assert!(view.edges_into("c", EdgeKind::Calls).unwrap().is_empty());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A file's callables read on their own are its nodes of the kinds
    /// `enclosing_fn` takes, in the order of all its nodes (W7-15d's cost
    /// revision).
    #[test]
    fn a_files_callables_are_its_enclosing_candidates_in_node_order() {
        let (mut store, dir) = temp_store("callables");
        let node = |id: &str, kind: NodeKind, line: i64| Node {
            kind,
            start_line: line,
            end_line: line + 1,
            ..function(id, "src/a.go")
        };
        store
            .upsert_nodes(&[
                node("m", NodeKind::Method, 3),
                node("s", NodeKind::Struct, 1),
                node("f", NodeKind::Function, 3),
                node("c", NodeKind::Component, 2),
                node("v", NodeKind::Variable, 2),
                node("g", NodeKind::Function, 1),
                function("other", "src/b.go"),
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let expected: Vec<String> = view
            .nodes_in_file("src/a.go")
            .unwrap()
            .into_iter()
            .filter(|node| {
                matches!(
                    node.kind,
                    NodeKind::Function | NodeKind::Method | NodeKind::Component
                )
            })
            .map(|node| node.id)
            .collect();
        let read: Vec<String> = view
            .callables_in_file("src/a.go")
            .unwrap()
            .into_iter()
            .map(|node| node.id)
            .collect();
        assert_eq!(read, expected);
        assert_eq!(expected, ["g", "c", "f", "m"]);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The classes, methods and properties of many files read at once
    /// (W7-18d's cost revision) are each file's nodes of those kinds in
    /// [`View::nodes_in_file`]'s order, by line and then id; a file without
    /// any, or not indexed, has no entry.
    #[test]
    fn many_files_classes_and_members_come_in_each_files_node_order() {
        let (mut store, dir) = temp_store("classes-and-members");
        let node = |id: &str, kind: NodeKind, file: &str, line: i64| Node {
            kind,
            start_line: line,
            end_line: line + 1,
            ..function(&format!("{file}:{id}"), file)
        };
        let mut nodes = Vec::new();
        for file in ["src/a.ts", "src/b.ts"] {
            nodes.extend([
                node("m2", NodeKind::Method, file, 3),
                node("p", NodeKind::Property, file, 2),
                node("f", NodeKind::Function, file, 2),
                node("k", NodeKind::Class, file, 1),
                node("m1", NodeKind::Method, file, 3),
                node("i", NodeKind::Import, file, 1),
            ]);
        }
        nodes.push(node("f", NodeKind::Function, "src/c.ts", 1));
        store.upsert_nodes(&nodes).unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let files = ["src/a.ts", "src/b.ts", "src/c.ts", "src/absent.ts"].map(str::to_string);
        let read = view.classes_and_members_in_files(&files).unwrap();
        for file in ["src/a.ts", "src/b.ts"] {
            let expected: Vec<Node> = view
                .nodes_in_file(file)
                .unwrap()
                .into_iter()
                .filter(|node| {
                    matches!(
                        node.kind,
                        NodeKind::Class | NodeKind::Method | NodeKind::Property
                    )
                })
                .collect();
            let ids: Vec<String> = expected.iter().map(|node| node.id.clone()).collect();
            assert_eq!(ids, ["k", "p", "m1", "m2"].map(|id| format!("{file}:{id}")));
            assert_eq!(read.get(file), Some(&expected), "{file}");
        }
        assert_eq!(read.len(), 2);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The view returns upstream's orders: a file's nodes by line and id,
    /// not column; callables method first, then by file, line and id; edges
    /// by their other end, then line, whatever order the store keeps.
    #[test]
    fn the_view_walks_upstreams_order() {
        let (mut store, dir) = temp_store("order");
        let at = |id: &str, kind: NodeKind, file: &str, line: i64, column: i64| Node {
            kind,
            name: format!("on{}", id.to_uppercase()),
            start_line: line,
            end_line: line,
            start_column: column,
            ..function(id, file)
        };
        store
            .upsert_nodes(&[
                at("b", NodeKind::Function, "src/a.ts", 3, 0),
                at("a", NodeKind::Function, "src/a.ts", 3, 9),
                at("m", NodeKind::Method, "src/z.ts", 1, 0),
                at("s1", NodeKind::Function, "src/c.ts", 1, 0),
                at("s2", NodeKind::Function, "src/c.ts", 2, 0),
            ])
            .unwrap();
        let call = |source: &str, target: &str, line: i64| Edge {
            line: Some(line),
            col: Some(0),
            metadata: None,
            provenance: None,
            ..synthesized(source, target, "base")
        };
        store
            .insert_edges(&[call("s2", "a", 1), call("s1", "b", 1), call("s1", "a", 9)])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let ids =
            |nodes: Vec<Node>| -> Vec<String> { nodes.into_iter().map(|node| node.id).collect() };
        assert_eq!(ids(view.nodes_in_file("src/a.ts").unwrap()), ["a", "b"]);
        assert_eq!(
            ids(view.callables_named_like(&["on[A-Z]*"], &[], &[]).unwrap()),
            ["m", "a", "b", "s1", "s2"]
        );
        let ends = |edges: Vec<Edge>| -> Vec<(String, String)> {
            edges
                .into_iter()
                .map(|edge| (edge.source, edge.target))
                .collect()
        };
        assert_eq!(
            ends(view.edges_into("a", EdgeKind::Calls).unwrap()),
            [
                ("s1".to_string(), "a".to_string()),
                ("s2".to_string(), "a".to_string())
            ]
        );
        assert_eq!(
            ends(view.edges_from("s1", EdgeKind::Calls).unwrap()),
            [
                ("s1".to_string(), "a".to_string()),
                ("s1".to_string(), "b".to_string())
            ]
        );
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The batched reads give each end what its own read gives: base edges
    /// and the overlay's, without the stored synthesized ones, in the same
    /// order; ids asked twice, ends without edges and more ends than one
    /// chunk holds included. Each parent's methods are `methods_of`'s.
    #[test]
    fn the_batched_reads_are_the_single_ones() {
        let (mut store, dir) = temp_store("batched");
        let at = |id: &str, kind: NodeKind| Node {
            kind,
            ..function(id, "src/a.ts")
        };
        store
            .upsert_nodes(&[
                at("t", NodeKind::Class),
                at("u", NodeKind::Class),
                at("m1", NodeKind::Method),
                at("m2", NodeKind::Method),
                at("f", NodeKind::Function),
            ])
            .unwrap();
        let contains = |source: &str, target: &str, line: Option<i64>| Edge {
            kind: EdgeKind::Contains,
            line,
            metadata: None,
            provenance: None,
            ..synthesized(source, target, "base")
        };
        store
            .insert_edges(&[
                contains("t", "m2", Some(4)),
                contains("t", "f", Some(2)),
                contains("t", "m1", Some(9)),
                contains("u", "m1", None),
                Edge {
                    kind: EdgeKind::Contains,
                    ..synthesized("u", "m2", "go-method-contains")
                },
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        stage
            .overlay
            .extend([contains("u", "m2", Some(1)), contains("t", "m1", Some(1))]);
        let view = View::new(&stage);
        let mut ids: Vec<String> = (0..1100).map(|n| format!("absent{n}")).collect();
        ids.extend(["t", "u", "m1", "m2", "f", "t", "m1"].map(String::from));
        let ends = |edges: &[Edge]| -> Vec<(String, String, Option<i64>)> {
            edges
                .iter()
                .map(|edge| (edge.source.clone(), edge.target.clone(), edge.line))
                .collect()
        };
        let into = view.edges_into_each(&ids, EdgeKind::Contains).unwrap();
        let from = view.edges_from_each(&ids, EdgeKind::Contains).unwrap();
        let methods = super::super::dispatch::methods_of_each(&view, &ids).unwrap();
        for id in &ids {
            let single = view.edges_into(id, EdgeKind::Contains).unwrap();
            assert_eq!(
                ends(into.get(id).map_or(&[][..], Vec::as_slice)),
                ends(&single),
                "into {id}"
            );
            let single = view.edges_from(id, EdgeKind::Contains).unwrap();
            assert_eq!(
                ends(from.get(id).map_or(&[][..], Vec::as_slice)),
                ends(&single),
                "from {id}"
            );
            let single: Vec<String> = super::super::dispatch::methods_of(&view, id)
                .unwrap()
                .into_iter()
                .map(|node| node.id)
                .collect();
            let batched: Vec<String> = methods[id].iter().map(|node| node.id.clone()).collect();
            assert_eq!(batched, single, "methods of {id}");
        }
        assert_eq!(
            ends(&from["t"]),
            [
                ("t".to_string(), "f".to_string(), Some(2)),
                ("t".to_string(), "m1".to_string(), Some(1)),
                ("t".to_string(), "m1".to_string(), Some(9)),
                ("t".to_string(), "m2".to_string(), Some(4)),
            ]
        );
        assert_eq!(
            methods["t"]
                .iter()
                .map(|node| node.id.as_str())
                .collect::<Vec<_>>(),
            ["m1", "m1", "m2"]
        );
        let found = view.nodes(&ids).unwrap();
        let mut found: Vec<&str> = found.keys().map(String::as_str).collect();
        found.sort_unstable();
        assert_eq!(found, ["f", "m1", "m2", "t", "u"]);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// W7-21's cost revision: the targets a script calls are read with one
    /// query beside the overlay. A base `calls` edge from a script and an
    /// overlay one count; a stored synthesized edge, another kind, a caller
    /// in another language and an overlay edge into another node do not:
    /// what [`View::edges_into_each`] and the callers' rows give.
    #[test]
    fn the_targets_a_language_calls_are_its_base_and_overlay_calls() {
        let (mut store, dir) = temp_store("called-from");
        let at = |id: &str, kind: NodeKind, language: Language| Node {
            kind,
            language,
            ..function(id, "src/a.ts")
        };
        store
            .upsert_nodes(&[
                at("ts", NodeKind::Function, Language::TypeScript),
                at("tsx", NodeKind::Function, Language::Tsx),
                at("java", NodeKind::Function, Language::Java),
                at("m1", NodeKind::Method, Language::Java),
                at("m2", NodeKind::Method, Language::Java),
                at("m3", NodeKind::Method, Language::Java),
                at("m4", NodeKind::Method, Language::Java),
                at("m5", NodeKind::Method, Language::ObjC),
                at("m6", NodeKind::Method, Language::ObjC),
            ])
            .unwrap();
        let calls = |source: &str, target: &str| Edge {
            line: Some(1),
            col: Some(0),
            metadata: None,
            provenance: None,
            ..synthesized(source, target, "base")
        };
        store
            .insert_edges(&[
                calls("ts", "m1"),
                synthesized("ts", "m2", "rn-cross-platform"),
                calls("java", "m3"),
                Edge {
                    kind: EdgeKind::References,
                    ..calls("ts", "m4")
                },
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        stage
            .overlay
            .extend([calls("tsx", "m5"), calls("java", "m4"), calls("ts", "m6")]);
        let view = View::new(&stage);
        let targets: Vec<String> = ["m1", "m2", "m3", "m4", "m5"].map(String::from).to_vec();
        let scripts = [
            Language::TypeScript,
            Language::Tsx,
            Language::JavaScript,
            Language::Jsx,
        ];
        let mut called: Vec<String> = view
            .called_from(&targets, &scripts)
            .unwrap()
            .into_iter()
            .collect();
        called.sort();
        assert_eq!(called, ["m1", "m5"]);
        let into = view.edges_into_each(&targets, EdgeKind::Calls).unwrap();
        let callers: Vec<String> = into
            .values()
            .flatten()
            .map(|edge| edge.source.clone())
            .collect();
        let sources = view.nodes(&callers).unwrap();
        let mut read: Vec<String> = targets
            .iter()
            .filter(|target| {
                into.get(*target).is_some_and(|edges| {
                    edges.iter().any(|edge| {
                        sources
                            .get(&edge.source)
                            .is_some_and(|source| scripts.contains(&source.language))
                    })
                })
            })
            .cloned()
            .collect();
        read.sort();
        assert_eq!(read, called);
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// W7-21's cost revision: the methods' light rows come in
    /// [`node_order`], the order of the whole nodes read before.
    #[test]
    fn method_headers_come_in_node_order() {
        let (mut store, dir) = temp_store("method-headers");
        let at = |id: &str, file: &str, line: i64, language: Language| Node {
            kind: NodeKind::Method,
            language,
            start_line: line,
            ..function(id, file)
        };
        store
            .upsert_nodes(&[
                at("b2", "src/b.m", 2, Language::ObjC),
                at("a9", "src/a.java", 9, Language::Java),
                at("b1z", "src/b.m", 1, Language::ObjC),
                at("b1a", "src/b.m", 1, Language::ObjC),
                at("c1", "src/c.swift", 1, Language::Swift),
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let languages = [Language::ObjC, Language::Java];
        let headers: Vec<(String, String, Language, String, i64)> = view
            .method_headers_in(&languages)
            .unwrap()
            .into_iter()
            .map(|header| {
                (
                    header.id,
                    header.name,
                    header.language,
                    header.file_path,
                    header.start_line,
                )
            })
            .collect();
        let nodes: Vec<(String, String, Language, String, i64)> = view
            .nodes_of_kinds_in(&[NodeKind::Method], &languages)
            .unwrap()
            .into_iter()
            .map(|node| {
                (
                    node.id,
                    node.name,
                    node.language,
                    node.file_path,
                    node.start_line,
                )
            })
            .collect();
        assert_eq!(headers, nodes);
        assert_eq!(
            headers
                .iter()
                .map(|header| header.0.as_str())
                .collect::<Vec<_>>(),
            ["a9", "b1a", "b1z", "b2"]
        );
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The texts read at once before the steps and the passes are the ones
    /// `text` reads one at a time (W7-15p): a file whose stat is the recorded
    /// one, one whose stat differs but whose content hashes to the recorded
    /// hash, one whose content changed, one over the size bound, an MPEG
    /// transport stream named `.ts`, and files the table lacks.
    #[test]
    fn the_texts_read_at_once_are_the_ones_read_one_at_a_time() {
        let (mut store, dir) = temp_store("texts");
        let same = "export const same = 1;\n";
        let touched = "export const touched = 2;\n";
        let big = "x".repeat(5000);
        let mut clip = vec![0_u8; 188 * 16];
        for packet in clip.chunks_mut(188) {
            packet[0] = 0x47;
        }
        for (name, bytes) in [
            ("same.ts", same.as_bytes()),
            ("touched.ts", touched.as_bytes()),
            ("edited.ts", b"export const edited = 3;\n".as_slice()),
            ("big.ts", big.as_bytes()),
            ("clip.ts", clip.as_slice()),
            ("unlisted.ts", b"export const unlisted = 4;\n".as_slice()),
        ] {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let record = |path: &str, text: &str, stat_matches: bool| {
            let metadata = std::fs::metadata(dir.join(path)).unwrap();
            let modified = metadata
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            FileRecord {
                path: path.to_string(),
                content_hash: hash_content(text),
                language: Language::TypeScript,
                size: metadata.len() as i64,
                modified_at: if stat_matches {
                    modified
                } else {
                    modified - 1000
                },
                indexed_at: 0,
                node_count: 0,
                errors: Vec::new(),
                generated: false,
            }
        };
        for file in [
            record("same.ts", "", true),
            record("touched.ts", touched, false),
            record("edited.ts", "export const before = 0;\n", false),
            record("big.ts", &big, true),
            record("clip.ts", "", true),
        ] {
            store.upsert_file(&file).unwrap();
        }
        let shared = Mutex::new(&mut store);
        let mut at_once = Stage::new(&shared, &dir, 4096);
        at_once.read_texts().unwrap();
        assert_eq!(at_once.texts_at_once.len(), 5);
        let one_at_a_time = Stage::new(&shared, &dir, 4096);
        let read = |stage: &Stage<'_>, name: &str| {
            View::new(stage).text(name).map(|text| text.to_string())
        };
        let names = [
            "same.ts",
            "touched.ts",
            "edited.ts",
            "big.ts",
            "clip.ts",
            "unlisted.ts",
            "absent.ts",
        ];
        for name in names {
            assert_eq!(read(&at_once, name), read(&one_at_a_time, name), "{name}");
        }
        assert_eq!(read(&at_once, "same.ts").as_deref(), Some(same));
        assert_eq!(read(&at_once, "touched.ts").as_deref(), Some(touched));
        for name in ["edited.ts", "big.ts", "clip.ts", "unlisted.ts", "absent.ts"] {
            assert_eq!(read(&at_once, name), None, "{name}");
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn line_at_and_slices_read_one_based_lines() {
        let source = "a\nbb\nccc\n";
        let lines = LineAt::new(source, 1);
        assert_eq!(
            [0, 1, 2, 4, 5, 8].map(|offset| lines.line(offset)),
            [1, 1, 2, 2, 3, 3]
        );
        assert_eq!(LineAt::new(source, 10).line(5), 12);
        assert_eq!(slice_lines(source, 2, 3).as_deref(), Some("bb\nccc"));
        assert_eq!(slice_lines(source, 0, 3), None);
    }

    /// A text of `lines` numbered lines, `\r\n` and multibyte characters
    /// among them.
    fn numbered(lines: usize) -> String {
        (1..=lines)
            .map(|at| match at % 3 {
                0 => format!("line {at} é\r\n"),
                1 => format!("    const a{at} = {at};\n"),
                _ => "\n".to_string(),
            })
            .collect()
    }

    /// The lines a view reads of one text, a node's lines or one line at a
    /// time, whatever their number, scan the text for its line breaks about
    /// once: the work grows with the text, not with the text times the
    /// reads (upstream 4eb8c2a5 keeps the last file's lines). Each read
    /// gives what `split('\n')` gives.
    #[test]
    fn a_views_reads_by_line_find_a_texts_line_breaks_about_once() {
        let text = numbered(600);
        let (mut store, dir) = temp_store("line-steps");
        indexed(&store, &dir, "src/many.ts", &text);
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        let split: Vec<&str> = text.split('\n').collect();
        super::line_steps::take();
        for start in 1..=split.len() as i64 + 2 {
            let end = start + start % 4;
            let lines = split
                .iter()
                .skip(start as usize - 1)
                .take((end - start + 1) as usize)
                .copied()
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                view.text_lines("src/many.ts", start, end),
                Some(lines),
                "{start}..={end}"
            );
            assert_eq!(
                view.text_line("src/many.ts", start).as_deref(),
                split.get(start as usize - 1).copied(),
                "{start}"
            );
        }
        let steps = super::line_steps::take();
        assert!(
            steps <= 2 * text.len(),
            "{steps} bytes scanned for the line breaks of a {}-byte text read {} times by line",
            text.len(),
            2 * (split.len() + 2)
        );
        drop(view);
        drop(stage);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A line index reads what splitting the text reads, in any order of
    /// reads over one index: a byte's line as [`LineAt`] and a byte count
    /// number it, lines as `split('\n')` skips, takes and joins them, a
    /// node's lines as [`slice_lines`], one line as `split('\n').nth`.
    #[test]
    fn a_line_index_reads_what_a_split_reads_in_any_order() {
        let texts = [
            String::new(),
            "a".to_string(),
            "\n".to_string(),
            "\n\n".to_string(),
            "a\r\nb\r\n".to_string(),
            "é\nü\r\n日本\nx".to_string(),
            "a\nbb\nccc\n".to_string(),
            numbered(40),
        ];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |bound: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % bound
        };
        for text in &texts {
            let split: Vec<&str> = text.split('\n').collect();
            let lines = split.len() as u64;
            let mut index = LineIndex::new(Arc::from(text.as_str()));
            let at_once = LineAt::new(text, 1);
            for _ in 0..400 {
                match next(4) {
                    0 => {
                        let offset = next(text.len() as u64 + 3) as usize;
                        let counted = 1 + text.as_bytes()[..offset.min(text.len())]
                            .iter()
                            .filter(|&&byte| byte == b'\n')
                            .count() as i64;
                        assert_eq!(index.line(offset), counted, "{text:?} at {offset}");
                        assert_eq!(index.line(offset), at_once.line(offset));
                    }
                    1 => {
                        let skip = next(lines + 3) as usize;
                        let take = next(lines + 3) as usize;
                        let read = (take > 0 && skip < split.len()).then(|| {
                            split
                                .iter()
                                .skip(skip)
                                .take(take)
                                .copied()
                                .collect::<Vec<_>>()
                                .join("\n")
                        });
                        assert_eq!(
                            index.lines(skip, take).map(str::to_string),
                            read,
                            "{text:?} lines {skip}+{take}"
                        );
                    }
                    2 => {
                        let start = next(lines + 4) as i64 - 1;
                        let end = next(lines + 4) as i64 - 1;
                        assert_eq!(
                            index.read(start, end, false).map(str::to_string),
                            slice_lines(text, start, end),
                            "{text:?} slice {start}..={end}"
                        );
                    }
                    _ => {
                        let line = next(lines + 4) as i64 - 1;
                        let nth = usize::try_from(line - 1)
                            .ok()
                            .and_then(|at| text.split('\n').nth(at));
                        assert_eq!(index.read(line, 0, true), nth, "{text:?} line {line}");
                    }
                }
            }
        }
    }

    /// A view's line index of a file is used only over the very text it was
    /// built from: a different text given for the path, of the same length,
    /// is read by its own line breaks. Dropping the view drops its indexes
    /// and the texts they hold.
    #[test]
    fn a_views_line_index_is_its_texts_own_and_goes_with_the_view() {
        let (mut store, dir) = temp_store("line-index-identity");
        indexed(&store, &dir, "src/one.ts", "a\nbb\nc\n");
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let first: Arc<str> = Arc::from("a\nbb\nc\n");
        let second: Arc<str> = Arc::from("aaa\nb\n\n");
        assert_eq!(first.len(), second.len());
        let view = View::new(&stage);
        for round in 0..2 {
            for (text, lines) in [(&first, ["a", "bb", "c"]), (&second, ["aaa", "b", ""])] {
                for (at, line) in lines.iter().enumerate() {
                    let at = at as i64 + 1;
                    assert_eq!(
                        view.read_lines("src/one.ts", text, at, at, true).as_deref(),
                        Some(*line),
                        "{text:?} line {at}, round {round}"
                    );
                    assert_eq!(view.line_of("src/one.ts", text, 0), 1);
                }
                assert_eq!(
                    view.lines_of("src/one.ts", text, 1, 2),
                    Some(lines[1..].join("\n"))
                );
            }
        }
        let held = view.text("src/one.ts").unwrap();
        let before = Arc::strong_count(&held);
        assert_eq!(
            view.text_lines("src/one.ts", 1, 2).as_deref(),
            Some("a\nbb")
        );
        assert_eq!(Arc::strong_count(&held), before + 1, "the view holds it");
        drop(view);
        assert_eq!(
            Arc::strong_count(&held),
            before,
            "the view's index went with it"
        );
        assert_eq!(Arc::strong_count(&first), 1);
        assert_eq!(Arc::strong_count(&second), 1);
        drop(held);
        drop(stage);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Two texts of one length, their line breaks elsewhere, read by line in
    /// turn: each read gives its own text's lines (upstream 4eb8c2a5's
    /// regression test, which fails when the lines are kept by length).
    #[test]
    fn two_texts_of_one_length_read_in_turn_give_their_own_lines() {
        let first = "a\n\n\nbbbb\ncc\nd\n";
        let second = "aaaa\nb\n\n\ncc\nd\n";
        assert_eq!(first.len(), second.len());
        let (mut store, dir) = temp_store("line-twins");
        indexed(&store, &dir, "src/first.ts", first);
        indexed(&store, &dir, "src/second.ts", second);
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        for round in 0..2 {
            for (path, text) in [("src/first.ts", first), ("src/second.ts", second)] {
                let split: Vec<&str> = text.split('\n').collect();
                for line in 1..=split.len() as i64 {
                    assert_eq!(
                        view.text_line(path, line).as_deref(),
                        Some(split[line as usize - 1]),
                        "{path} line {line}, round {round}"
                    );
                    assert_eq!(
                        view.text_lines(path, line, line + 1),
                        slice_lines(text, line, line + 1),
                        "{path} lines {line}..={}, round {round}",
                        line + 1
                    );
                }
            }
        }
        drop(view);
        drop(stage);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The latest-starting constant or variable holding the line, a later
    /// one in the nodes' order winning a tie; a function is no value, and a
    /// value whose end precedes its start holds its start line.
    #[test]
    fn the_enclosing_value_is_the_latest_starting_value() {
        let value = |id: &str, kind: NodeKind, lines: (i64, i64)| Node {
            kind,
            start_line: lines.0,
            end_line: lines.1,
            ..function(id, "src/a.ts")
        };
        let nodes = [
            value("outer", NodeKind::Constant, (1, 10)),
            value("inner", NodeKind::Variable, (3, 5)),
            value("callable", NodeKind::Function, (4, 4)),
            value("later", NodeKind::Constant, (3, 6)),
            value("line", NodeKind::Variable, (8, 0)),
        ];
        let at = |line: i64| enclosing_value(&nodes, line).map(|node| node.id.as_str());
        assert_eq!(at(2), Some("outer"));
        assert_eq!(at(4), Some("later"));
        assert_eq!(at(8), Some("line"));
        assert_eq!(at(9), Some("outer"));
        assert_eq!(at(11), None);
    }

    /// A timed stage lists each step and pass its gates open, once each and
    /// in run order, and its parts sum to no more than the run took
    /// (W9-00a).
    #[test]
    fn a_timed_stage_lists_each_pass_that_ran_once_in_order() {
        let (mut store, dir) = temp_store("timed");
        let text = "export function a() {}\n";
        std::fs::write(dir.join("a.ts"), text).unwrap();
        store
            .upsert_file(&FileRecord {
                path: "a.ts".to_string(),
                content_hash: hash_content(text),
                language: Language::TypeScript,
                size: text.len() as i64,
                modified_at: 0,
                indexed_at: 0,
                node_count: 1,
                errors: Vec::new(),
                generated: false,
            })
            .unwrap();
        store.upsert_nodes(&[function("a", "a.ts")]).unwrap();
        let started = Instant::now();
        let (_stats, timings) =
            run_stage_timed(&mut store, &dir, &ExtractOptions::default()).unwrap();
        let wall = started.elapsed();
        let languages: HashSet<Language> = [Language::TypeScript].into_iter().collect();
        let expected: Vec<&str> = PREREQUISITES
            .iter()
            .chain(PASSES)
            .filter(|(_, gate, _)| gate(&languages))
            .map(|(name, _, _)| *name)
            .collect();
        let ran: Vec<&str> = timings.passes.iter().map(|(name, _)| *name).collect();
        assert_eq!(ran, expected);
        assert!(ran.contains(&"fieldEdges"), "{ran:?}");
        assert!(!ran.contains(&"goImplements"), "{ran:?}");
        let passes: Duration = timings.passes.iter().map(|(_, took)| *took).sum();
        let sum = timings.read + passes + timings.merge + timings.replace + timings.inputs;
        assert!(sum <= wall, "parts {sum:?} over the stage's {wall:?}");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `path` written with `text` and indexed as it is.
    fn indexed(store: &Store, dir: &Path, path: &str, text: &str) {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, text).unwrap();
        let metadata = std::fs::metadata(&full).unwrap();
        store
            .upsert_file(&FileRecord {
                path: path.to_string(),
                content_hash: hash_content(text),
                language: Language::TypeScript,
                size: metadata.len() as i64,
                modified_at: metadata
                    .modified()
                    .unwrap()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as i64,
                indexed_at: 0,
                node_count: 0,
                errors: Vec::new(),
                generated: false,
            })
            .unwrap();
    }

    fn holds(footprint: &super::super::footprint::Footprint, key: u64) -> bool {
        footprint.keys.contains(&key)
    }

    /// Each read of the base graph records the key of what would change its
    /// answer, the pattern lookups their patterns, and an empty answer as
    /// much as a full one.
    #[test]
    fn each_read_records_what_would_change_it() {
        let (mut store, dir) = temp_store("record-reads");
        store
            .upsert_nodes(&[function("a", "src/a.ts"), function("b", "src/b.ts")])
            .unwrap();
        indexed(&store, &dir, "src/a.ts", "export function a() {}\n");
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        view.recorder.begin_pass();
        view.node("a").unwrap();
        view.node("missing").unwrap();
        view.nodes_named("b").unwrap();
        view.nodes_in_file("src/b.ts").unwrap();
        view.callables_in_file("src/a.ts").unwrap();
        view.nodes_of_kinds_in(&[NodeKind::Class], &[Language::Kotlin])
            .unwrap();
        view.edges_into("a", EdgeKind::Calls).unwrap();
        view.edges_from("b", EdgeKind::References).unwrap();
        view.edges_of_kind(EdgeKind::Implements).unwrap();
        view.files().unwrap();
        view.files_of_languages(&[Language::Tsx]).unwrap();
        view.text("src/a.ts").unwrap();
        assert!(view.text("src/none.ts").is_none());
        assert!(!view.is_flagged_generated("src/a.ts"));
        view.callables_named_like(&["on[A-Z]*"], &["%emit%"], &["watch"])
            .unwrap();
        let footprint = view.recorder.end_pass();
        for key in [
            keys::node("a"),
            keys::node("missing"),
            keys::name("b"),
            keys::file_nodes("src/b.ts"),
            keys::file_kind("src/a.ts", "function"),
            keys::file_kind("src/a.ts", "component"),
            keys::kind_in("class", "kotlin"),
            keys::edges_into("a", "calls"),
            keys::edges_from("b", "references"),
            keys::edges_of_kind("implements"),
            keys::files(),
            keys::files_of("tsx"),
            keys::text("src/a.ts"),
            keys::text("src/none.ts"),
            keys::file_row("src/a.ts"),
        ] {
            assert!(holds(&footprint, key), "{key:016x}");
        }
        assert!(!holds(&footprint, keys::text("src/b.ts")));
        assert_eq!(
            footprint.predicates.iter().cloned().collect::<Vec<_>>(),
            [Predicate::Callables {
                globs: vec!["on[A-Z]*".to_string()],
                likes: vec!["%emit%".to_string()],
                names: vec!["watch".to_string()],
            }]
        );
        assert!(footprint.reusable());
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A gated scan records the files its check passes and nothing of the
    /// ones it fails, not even the file list; lines record their hash, not
    /// the file.
    #[test]
    fn a_gate_records_what_it_passes_and_lines_their_hash() {
        let (mut store, dir) = temp_store("record-gates");
        indexed(&store, &dir, "src/bus.ts", "bus.emit('saved');\n");
        indexed(&store, &dir, "src/plain.ts", "export const x = 1;\n");
        indexed(&store, &dir, "src/lines.ts", "one\ntwo\nthree\n");
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        view.recorder.begin_pass();
        let passed = view
            .gated_texts(&callback::EMITTER_GATE, 0, |_| true)
            .unwrap();
        assert_eq!(
            passed
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            ["src/bus.ts"]
        );
        assert_eq!(
            view.text_lines("src/lines.ts", 2, 3).as_deref(),
            Some("two\nthree")
        );
        assert_eq!(view.text_line("src/lines.ts", 1).as_deref(), Some("one"));
        assert_eq!(view.text_line("src/lines.ts", 9), None);
        let footprint = view.recorder.end_pass();
        assert_eq!(
            footprint.gates.get(&("emitter".to_string(), 0)),
            Some(&["src/bus.ts".to_string()].into_iter().collect())
        );
        assert!(footprint.keys.is_empty(), "{:?}", footprint.keys);
        let slices: Vec<(i64, i64, bool, Option<String>)> = footprint
            .slices
            .iter()
            .map(|slice| (slice.start, slice.end, slice.line, slice.hash.clone()))
            .collect();
        assert_eq!(
            slices,
            [
                (1, 1, true, Some(hash_content("one"))),
                (2, 3, false, Some(hash_content("two\nthree"))),
                (9, 9, true, None),
            ]
        );
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An indexed file that drifted since it was indexed taints the step
    /// that reads it, through a plain read, a gated scan or its lines (H2);
    /// a file over the size bound that still reads as its row says does
    /// not, nor does a path the index does not hold.
    #[test]
    fn a_drifted_file_taints_its_reader() {
        let (mut store, dir) = temp_store("record-drift");
        indexed(&store, &dir, "src/drift.ts", "bus.emit('a');\n");
        indexed(&store, &dir, "src/big.ts", &"x".repeat(64));
        std::fs::write(dir.join("src/drift.ts"), "bus.emit('b'); // moved\n").unwrap();
        let mut read = |reads: &dyn Fn(&View<'_>)| {
            test_stage!(stage, &mut store, &dir, 32);
            let view = View::new(&stage);
            view.recorder.begin_pass();
            reads(&view);
            view.recorder.end_pass()
        };
        assert!(read(&|view| assert!(view.text("src/drift.ts").is_none())).tainted);
        assert!(
            read(&|view| {
                view.gated_texts(&callback::EMITTER_GATE, 0, |_| true)
                    .unwrap();
            })
            .tainted
        );
        assert!(read(&|view| assert!(view.text_lines("src/drift.ts", 1, 1).is_none())).tainted);
        let calm = read(&|view| {
            assert!(view.text("src/big.ts").is_none());
            assert!(view.text("src/unindexed.ts").is_none());
        });
        assert!(!calm.tainted && calm.reusable());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A probe on disk or a directory listing through the view's context
    /// keeps the step from a later sync; the tier pass's indexed-only probe
    /// reads the files table and does not.
    #[test]
    fn an_untracked_read_keeps_no_step() {
        use crate::types::ResolutionContext;
        let (mut store, dir) = temp_store("record-untracked");
        indexed(&store, &dir, "src/a.ts", "export const a = 1;\n");
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        view.recorder.begin_pass();
        assert!(view.context().indexed_files_only().file_exists("src/a.ts"));
        let indexed_only = view.recorder.end_pass();
        assert!(indexed_only.reusable());
        assert!(holds(&indexed_only, keys::file_row("src/a.ts")));
        view.recorder.begin_pass();
        assert!(view.context().file_exists("src/a.ts"));
        let probed = view.recorder.end_pass();
        assert!(!probed.reusable());
        view.recorder.begin_pass();
        view.context().list_directories("src");
        assert!(!view.recorder.end_pass().reusable());
        drop(view);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The records are a function of the base graph and the files: two
    /// stage runs over the same index write the same rows, and each step run
    /// alone in a view of its own records what it records in the stage, so
    /// no read leaks through a cache the steps share.
    #[test]
    fn records_are_deterministic_and_each_step_alone_reads_the_same() {
        let (mut store, dir) = temp_store("record-alone");
        let mut save = function("save", "src/bus.ts");
        save.end_line = 3;
        let mut handle = function("handle", "src/bus.ts");
        handle.start_line = 4;
        handle.end_line = 4;
        store
            .upsert_nodes(&[save, handle, function("plain", "src/plain.ts")])
            .unwrap();
        indexed(
            &store,
            &dir,
            "src/bus.ts",
            "function save() {\n  bus.emit('saved');\n}\nfunction handle() { bus.on('saved', handle); }\n",
        );
        indexed(&store, &dir, "src/plain.ts", "export function plain() {}\n");
        indexed(
            &store,
            &dir,
            "src/view.tsx",
            "export const V = () => <Child />;\n",
        );
        let options = ExtractOptions::default();
        let first = stage_rows(&mut store, &dir, &options).unwrap();
        let second = stage_rows(&mut store, &dir, &options).unwrap();
        assert_eq!(first, second);
        let in_stage: Vec<(String, String)> = first
            .into_iter()
            .filter(|(key, _)| key.starts_with(PASS_KEY_PREFIX))
            .collect();
        assert!(in_stage.len() > 10, "{}", in_stage.len());
        assert_eq!(records_alone(&mut store, &dir, &options).unwrap(), in_stage);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// S1f: a files row that leaves the project root lexically is read as
    /// drifted, never as text, though a readable file whose content hashes
    /// to the row's hash sits at that path.
    #[test]
    fn a_row_outside_the_root_is_never_read() {
        let (store, dir) = temp_store("outside-row");
        let root = dir.join("repo");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let text = "export const secret = 1;\n";
        std::fs::write(outside.join("secret.ts"), text).unwrap();
        let row = |path: String| FileRecord {
            path,
            content_hash: hash_content(text),
            language: Language::TypeScript,
            size: text.len() as i64,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        };
        let read: Vec<String> = [
            "../outside/secret.ts".to_string(),
            "src/../../outside/secret.ts".to_string(),
            outside.join("secret.ts").to_string_lossy().into_owned(),
        ]
        .into_iter()
        .filter(|path| {
            !matches!(
                fresh_text(&root, &row(path.clone()), 1 << 20),
                Read::Drifted
            )
        })
        .collect();
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(read.is_empty(), "read outside the root: {read:?}");
    }

    /// How many plain modules [`many_pass_store`] holds beside its channel
    /// and its view: a project of this many files is no small one.
    const PLAIN_MODULES: usize = 64;

    /// An index whose stage opens many steps: an emitter channel, a JSX
    /// view and [`PLAIN_MODULES`] plain modules, each file written as the
    /// index holds it.
    fn many_pass_store(name: &str) -> (Store, PathBuf) {
        let (mut store, dir) = temp_store(name);
        let mut save = function("save", "src/bus.ts");
        save.end_line = 3;
        let mut handle = function("handle", "src/bus.ts");
        handle.start_line = 4;
        handle.end_line = 4;
        let mut nodes = vec![save, handle, function("V", "src/view.tsx")];
        for at in 0..PLAIN_MODULES {
            nodes.push(function(
                &format!("plain{at}"),
                &format!("src/plain{at}.ts"),
            ));
        }
        store.upsert_nodes(&nodes).unwrap();
        indexed(
            &store,
            &dir,
            "src/bus.ts",
            "function save() {\n  bus.emit('saved');\n}\nfunction handle() { bus.on('saved', handle); }\n",
        );
        indexed(
            &store,
            &dir,
            "src/view.tsx",
            "export const V = () => <Child />;\n",
        );
        for at in 0..PLAIN_MODULES {
            indexed(
                &store,
                &dir,
                &format!("src/plain{at}.ts"),
                &format!("export function plain{at}() {{ bus.emit('plain{at}'); }}\n"),
            );
        }
        (store, dir)
    }

    /// What one stage run left: its stats, the steps that ran and the ones
    /// it kept in the order they are listed, every edge the index holds and
    /// every row the stage keeps beside them.
    type Left = (
        StageStats,
        Vec<&'static str>,
        Vec<&'static str>,
        Vec<String>,
    );

    /// The [`Left`] of a stage run over `store`.
    fn left_by(store: &Store, stats: StageStats, timings: &StageTimings) -> Left {
        let mut rows: Vec<String> = Vec::new();
        let mut statement = store
            .connection()
            .prepare(
                "SELECT source, target, kind, line, col, metadata FROM edges \
                 ORDER BY source, target, kind, line, col, metadata",
            )
            .unwrap();
        let edges = statement
            .query_map([], |row| {
                Ok(format!(
                    "{}>{} {} {:?}:{:?} {:?}",
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })
            .unwrap();
        for edge in edges {
            rows.push(edge.unwrap());
        }
        for (key, value) in store.project_metadata_with_prefix("synthesis").unwrap() {
            rows.push(format!("{key}={value}"));
        }
        (
            stats,
            timings.passes.iter().map(|(name, _)| *name).collect(),
            timings.kept.iter().map(|(name, _)| *name).collect(),
            rows,
        )
    }

    /// `run` in a pool of `threads` threads, as `RAYON_NUM_THREADS` sizes
    /// the process's own.
    fn in_pool<R: Send>(threads: usize, run: impl FnOnce() -> R + Send) -> R {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(run)
    }

    /// The stage leaves the same index on one thread as on many: the same
    /// edges, the same record of what each step read and emitted, and the
    /// same steps run and kept, for a whole run and for a sync's run that
    /// keeps the steps its change leaves alone; each step run alone in a
    /// view of its own records what it records among the others.
    #[test]
    fn the_stage_leaves_the_same_index_on_one_thread_and_many() {
        let options = ExtractOptions::default();
        let mut left = Vec::new();
        for threads in [1, 32] {
            let (mut store, dir) = many_pass_store(&format!("threads-{threads}"));
            let whole = in_pool(threads, || {
                let (stats, timings) = run_stage_timed(&mut store, &dir, &options).unwrap();
                left_by(&store, stats, &timings)
            });
            assert!(whole.1.len() > 10, "{:?}", whole.1);
            let mut alone = records_alone(&mut store, &dir, &options).unwrap();
            alone.sort();
            let mut in_stage = store.project_metadata_with_prefix(PASS_KEY_PREFIX).unwrap();
            in_stage.sort();
            assert_eq!(alone, in_stage, "{threads} threads");

            // The channel's file gains an emit, so the steps that read it
            // run again and the others keep their output.
            store.begin_change_log(1000).unwrap();
            indexed(
                &store,
                &dir,
                "src/bus.ts",
                "function save() {\n  bus.emit('saved');\n  bus.emit('again');\n}\nfunction handle() { bus.on('saved', handle); bus.on('again', handle); }\n",
            );
            let changes = store.take_change_log().unwrap().expect("the log holds it");
            let synced = in_pool(threads, || {
                let (stats, timings) = run_stage_reusing(&mut store, &dir, &options, &changes)
                    .unwrap()
                    .expect("the records vouch for the stage");
                left_by(&store, stats, &timings)
            });
            assert!(synced.1.len() >= 2, "{:?}", synced.1);
            assert!(!synced.2.is_empty(), "{:?}", synced.2);
            left.push((threads, whole, synced));
            drop(store);
            std::fs::remove_dir_all(dir).unwrap();
        }
        let (_, one_whole, one_synced) = &left[0];
        let (_, many_whole, many_synced) = &left[1];
        assert_eq!(one_whole, many_whole);
        assert_eq!(one_synced, many_synced);
    }

    /// Every pass the cost hints name is a registered pass: a misspelt name
    /// would leave its pass at the back of the queue without a word.
    #[test]
    fn every_cost_hint_names_a_registered_pass() {
        for (name, _) in PASS_COST_HINT {
            assert!(
                PASSES.iter().any(|(pass, _, _)| pass == name),
                "{name} is no pass"
            );
        }
    }

    /// The stage and a step's view can be shared across threads: what a
    /// pass is handed must stay so for the passes to run at once.
    #[test]
    fn the_stage_and_a_view_are_shared_across_threads() {
        fn shared<T: Send + Sync>() {}
        shared::<Stage<'_>>();
        shared::<View<'_>>();
        shared::<Pass>();
    }

    /// The passes run at once only with two of them or more, more than one
    /// thread, and a project of [`PARALLEL_MIN_FILES`] indexed files or more.
    #[test]
    fn the_stage_dispatches_only_what_is_worth_it() {
        let (mut store, dir) = temp_store("dispatch");
        for at in 0..PARALLEL_MIN_FILES - 1 {
            indexed(
                &store,
                &dir,
                &format!("src/m{at}.ts"),
                "export const m = 1;\n",
            );
        }
        let dispatches = |store: &mut Store, threads: usize, passes: usize| {
            in_pool(threads, || {
                test_stage!(stage, store, &dir, 1 << 20);
                stage.dispatches(passes).unwrap()
            })
        };
        assert!(!dispatches(&mut store, 4, 2), "a small project");
        indexed(&store, &dir, "src/last.ts", "export const last = 1;\n");
        assert!(dispatches(&mut store, 4, 2));
        assert!(!dispatches(&mut store, 1, 2), "one thread");
        assert!(!dispatches(&mut store, 4, 1), "one pass");
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A route table one step builds is built once for the stage run, and
    /// what its build read joins the footprint of the step that reads it
    /// after, through a view of its own.
    #[test]
    fn a_route_table_and_what_its_build_read_are_the_stage_runs() {
        let (mut store, dir) = temp_store("shared-table");
        store
            .upsert_nodes(&[function("routed", "src/routes.ts")])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let builder = View::new(&stage);
        let reader = View::new(&stage);
        let builds = std::sync::atomic::AtomicUsize::new(0);
        let build = |view: &View<'_>| {
            builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            view.node("routed").unwrap().is_some()
        };
        builder.recorder.begin_pass();
        reader.recorder.begin_pass();
        let built = builder
            .route_tables()
            .get_or_build("router", || build(&builder));
        let read = reader
            .route_tables()
            .get_or_build("router", || build(&reader));
        assert!(*built && *read);
        assert_eq!(builds.load(std::sync::atomic::Ordering::Relaxed), 1);
        let key = keys::node("routed");
        assert!(holds(&builder.recorder.end_pass(), key));
        assert!(holds(&reader.recorder.end_pass(), key));
        drop((builder, reader));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Steps that read a route table at once, each on a thread of its own,
    /// build it once, and each step's footprint holds what the build read
    /// and what the step read itself, and nothing another step read.
    #[test]
    fn steps_on_several_threads_build_a_route_table_once_and_each_hold_its_build() {
        const STEPS: usize = 4;
        let (mut store, dir) = temp_store("shared-table-threads");
        let mut nodes = vec![function("routed", "src/routes.ts")];
        nodes.extend((0..STEPS).map(|at| function(&format!("own{at}"), "src/own.ts")));
        store.upsert_nodes(&nodes).unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let builds = std::sync::atomic::AtomicUsize::new(0);
        let ready = std::sync::Barrier::new(STEPS);
        let footprints: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = (0..STEPS)
                .map(|at| {
                    let (stage, builds, ready) = (&stage, &builds, &ready);
                    scope.spawn(move || {
                        let view = View::new(stage);
                        view.recorder.begin_pass();
                        ready.wait();
                        let table = view.route_tables().get_or_build("router", || {
                            builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            std::thread::sleep(Duration::from_millis(20));
                            view.node("routed").unwrap().is_some()
                        });
                        assert!(*table);
                        assert!(view.node(&format!("own{at}")).unwrap().is_some());
                        view.recorder.end_pass()
                    })
                })
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).collect()
        });
        assert_eq!(builds.load(std::sync::atomic::Ordering::Relaxed), 1);
        for (at, footprint) in footprints.iter().enumerate() {
            assert!(holds(footprint, keys::node("routed")), "step {at}");
            for other in 0..STEPS {
                let own = keys::node(&format!("own{other}"));
                assert_eq!(holds(footprint, own), other == at, "step {at}, own{other}");
            }
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Steps that take turns on one thread: each build and reuse of a route
    /// table joins the footprint of the step that read the table, and a step
    /// that read no table between them holds no build.
    #[test]
    fn steps_on_one_thread_each_hold_only_the_route_tables_they_read() {
        let (mut store, dir) = temp_store("shared-table-turns");
        store
            .upsert_nodes(&[
                function("routed", "src/routes.ts"),
                function("linked", "src/links.ts"),
                function("other", "src/other.ts"),
            ])
            .unwrap();
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let builder = View::new(&stage);
        let bystander = View::new(&stage);
        let reader = View::new(&stage);
        for view in [&builder, &bystander, &reader] {
            view.recorder.begin_pass();
        }
        let routes = |view: &View<'_>| {
            view.route_tables()
                .get_or_build("router", || view.node("routed").unwrap().is_some())
        };
        let links = |view: &View<'_>| {
            view.route_tables()
                .get_or_build("links", || view.node("linked").unwrap().is_some())
        };
        assert!(*routes(&builder));
        assert!(bystander.node("other").unwrap().is_some());
        assert!(*links(&reader));
        assert!(*routes(&reader));
        assert!(bystander.node("other").unwrap().is_some());
        assert!(*links(&builder));
        let [builder, bystander, reader] =
            [&builder, &bystander, &reader].map(|view| view.recorder.end_pass());
        for footprint in [&builder, &reader] {
            assert!(holds(footprint, keys::node("routed")));
            assert!(holds(footprint, keys::node("linked")));
            assert!(!holds(footprint, keys::node("other")));
        }
        assert!(holds(&bystander, keys::node("other")));
        assert!(!holds(&bystander, keys::node("routed")));
        assert!(!holds(&bystander, keys::node("linked")));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A read of the stage run's route tables that no step's view named, as
    /// a second read through tables a view handed out once, fails rather
    /// than join no step's footprint, and the tables still serve after.
    #[test]
    fn a_route_table_read_no_step_named_fails() {
        let (mut store, dir) = temp_store("unnamed-table");
        test_stage!(stage, &mut store, &dir, 1 << 20);
        let view = View::new(&stage);
        view.recorder.begin_pass();
        let tables = view.route_tables();
        assert!(*tables.get_or_build("router", || true));
        let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            tables.get_or_build("router", || true)
        }));
        assert!(again.is_err());
        let served = view.route_tables().get_or_build("router", || false);
        assert!(*served, "the table built first");
        drop((tables, view));
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A test pass that finds nothing.
    fn finds_nothing(_: &View<'_>) -> Result<Vec<Edge>> {
        Ok(Vec::new())
    }

    /// On more than one thread, wait until a pass registered later has
    /// failed (`failed` set), a few seconds at most, so that the earlier
    /// pass fails last; one thread runs the passes in order and never
    /// reaches the later one.
    fn fail_after(failed: &std::sync::atomic::AtomicBool) {
        if rayon::current_num_threads() < 2 {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !failed.load(std::sync::atomic::Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The thread [`records_its_thread`] last ran on.
    static HEAVIEST_RAN_ON: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

    /// A test pass that finds nothing and records the thread it ran on.
    fn records_its_thread(_: &View<'_>) -> Result<Vec<Edge>> {
        *HEAVIEST_RAN_ON.lock().unwrap() = Some(std::thread::current().id());
        Ok(Vec::new())
    }

    /// Run at once, the heaviest pass runs on the thread that runs the
    /// stage, as it does one after another, so that what it allocates comes
    /// from the memory that thread freed before the stage (glibc gives each
    /// thread an arena of its own). The test's thread is
    /// outside the pool, as the CLI's index thread is.
    #[test]
    fn the_heaviest_pass_runs_on_the_thread_that_runs_the_stage() {
        let (mut store, dir) = temp_store("heaviest");
        for at in 0..PARALLEL_MIN_FILES {
            indexed(
                &store,
                &dir,
                &format!("src/m{at}.ts"),
                "export const m = 1;\n",
            );
        }
        let passes: [(&'static str, Pass); 4] = [
            ("fieldEdges", finds_nothing),
            ("tierEdges", finds_nothing),
            ("cFnPtrEdges", records_its_thread),
            ("registryEdges", finds_nothing),
        ];
        {
            test_stage!(stage, &mut store, &dir, 1 << 20);
            assert!(
                stage.dispatches(passes.len()).unwrap() || rayon::current_num_threads() == 1,
                "the stage runs its passes at once"
            );
            let runs = run_passes(&stage, &passes).unwrap();
            assert_eq!(runs.len(), passes.len());
            assert_eq!(
                *HEAVIEST_RAN_ON.lock().unwrap(),
                Some(std::thread::current().id())
            );
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// What running `passes` over a project the stage dispatches for, in a
    /// pool of `threads` threads, comes to for a caller that takes their
    /// results in order: the first failure, an error or a panic's message,
    /// or `ok`.
    fn passes_outcome(threads: usize, passes: &[(&'static str, Pass)]) -> String {
        let (mut store, dir) = temp_store(&format!("failing-{threads}"));
        for at in 0..PARALLEL_MIN_FILES {
            indexed(
                &store,
                &dir,
                &format!("src/m{at}.ts"),
                "export const m = 1;\n",
            );
        }
        let outcome = {
            test_stage!(stage, &mut store, &dir, 1 << 20);
            let stage = &stage;
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                in_pool(threads, || {
                    assert!(stage.dispatches(passes.len()).unwrap() || threads == 1);
                    run_passes(stage, passes)
                })
            }));
            match run {
                Err(payload) => format!(
                    "panic: {}",
                    payload
                        .downcast_ref::<&str>()
                        .map(|message| (*message).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_default()
                ),
                Ok(Err(error)) => format!("stage: {error}"),
                Ok(Ok(runs)) => runs
                    .into_iter()
                    .find_map(Result::err)
                    .map_or_else(|| "ok".to_string(), |error| format!("error: {error}")),
            }
        };
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
        outcome
    }

    /// Set by [`panics_later`] before it panics.
    static LATER_PANICKED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    fn errs_first(_: &View<'_>) -> Result<Vec<Edge>> {
        fail_after(&LATER_PANICKED);
        Err(anyhow::anyhow!("first fails"))
    }

    fn panics_later(_: &View<'_>) -> Result<Vec<Edge>> {
        LATER_PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
        panic!("later panics");
    }

    /// A pass that returns an error before a pass registered after it
    /// panics: on any number of threads the stage fails with that error, as
    /// one thread does by stopping at it, even when the later pass panics
    /// first.
    #[test]
    fn an_earlier_passs_error_wins_over_a_later_passs_panic_on_any_thread_count() {
        let passes: [(&'static str, Pass); 4] = [
            ("findsNothing", finds_nothing),
            ("errsFirst", errs_first),
            ("findsNothingAgain", finds_nothing),
            ("panicsLater", panics_later),
        ];
        for threads in [1, 2, 3, 32] {
            LATER_PANICKED.store(false, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                passes_outcome(threads, &passes),
                "error: first fails",
                "{threads} threads"
            );
        }
    }

    /// Set by [`panics_second`] before it panics.
    static SECOND_PANICKED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    fn panics_first(_: &View<'_>) -> Result<Vec<Edge>> {
        fail_after(&SECOND_PANICKED);
        panic!("first panics");
    }

    fn panics_second(_: &View<'_>) -> Result<Vec<Edge>> {
        SECOND_PANICKED.store(true, std::sync::atomic::Ordering::SeqCst);
        panic!("second panics");
    }

    /// Two passes that panic: on any number of threads the panic that goes
    /// on is the one registered first, as on one thread, even when the
    /// other panics first.
    #[test]
    fn the_first_registered_panic_goes_on_on_any_thread_count() {
        let passes: [(&'static str, Pass); 3] = [
            ("findsNothing", finds_nothing),
            ("panicsFirst", panics_first),
            ("panicsSecond", panics_second),
        ];
        for threads in [1, 2, 3, 32] {
            SECOND_PANICKED.store(false, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(
                passes_outcome(threads, &passes),
                "panic: first panics",
                "{threads} threads"
            );
        }
    }

    /// Where a project of the per-pass guard comes from.
    enum Source {
        /// A golden corpus under `crates/codegraph-bench/fixtures`.
        Corpus(&'static str),
        /// Files written here, each `(path, text)`.
        Files(&'static [(&'static str, &'static str)]),
    }

    /// A project the per-pass guard runs the stage over: its name, where it
    /// comes from, and the passes that must draw an edge on it, so that the
    /// guard compares their output and not only their empty runs.
    type PassFixture = (&'static str, Source, &'static [&'static str]);

    /// The projects the per-pass guard runs the stage over. Each registered
    /// pass runs at once with others over one of them at least
    /// ([`every_pass_runs_at_once_over_a_fixture`]): a new pass needs a
    /// fixture here. The corpora give most passes; the files, written after
    /// the CLI probes of the passes the corpora give no edge, give theirs.
    const PASS_FIXTURES: &[PassFixture] = &[
        ("synthesis", Source::Corpus("synthesis"), &[]),
        ("vue", Source::Corpus("vue"), &["vueEdges"]),
        ("mobile", Source::Corpus("mobile"), &["expoXPlatEdges"]),
        ("routers", Source::Corpus("routers"), &[]),
        (
            "arkui",
            Source::Files(&[
                (
                    "Page.ets",
                    "@Entry\n@Component\nstruct Page {\n  @State todos: string[] = [];\n  @State count: number = 0;\n\n  addTodo(t: string): void {\n    this.todos.push(t);\n  }\n\n  reset(): void {\n    this.count = 0;\n  }\n\n  describeCount(): string {\n    return `count is ${this.count}`;\n  }\n\n  build() {\n    Column() {\n      Text(this.describeCount())\n    }\n  }\n}\n",
                ),
                (
                    "Bus.ets",
                    "import emitter from '@ohos.events.emitter';\n\nexport class EmitterConst {\n  static readonly ADD_EVENT_ID: number = 2;\n}\n\nclass EventsId {\n  eventId: number;\n  constructor(eventId: number) {\n    this.eventId = eventId;\n  }\n}\n\nexport class Bus {\n  subscribeCart(callback: Function): void {\n    let addGoodDataId: EventsId = new EventsId(EmitterConst.ADD_EVENT_ID);\n    emitter.on(addGoodDataId, (eventData) => {\n      callback(eventData);\n    });\n  }\n\n  publishAdd(goodId: number): void {\n    let addToCartId: EventsId = new EventsId(EmitterConst.ADD_EVENT_ID);\n    emitter.emit(addToCartId);\n  }\n}\n",
                ),
                (
                    "entry/src/main/ets/pages/Detail.ets",
                    "@Component\nstruct Header {\n  build() {\n    Row() {}\n  }\n}\n\n@Entry\n@Component\nstruct Detail {\n  build() {\n    Column() {\n      Text(\"detail\")\n    }\n  }\n}\n",
                ),
                (
                    "entry/src/main/ets/pages/Home.ets",
                    "import router from '@ohos.router';\n\n@Entry\n@Component\nstruct Home {\n  openDetail(id: string): void {\n    router.pushUrl({ url: 'pages/Detail', params: { id: id } });\n  }\n\n  build() {\n    Column() {\n      Button('go').onClick(this.openDetail)\n    }\n  }\n}\n",
                ),
            ]),
            &["arkuiStateEdges", "arkuiEmitter", "arkuiRoutes"],
        ),
        (
            "erlang",
            Source::Files(&[
                (
                    "src/worker_behaviour.erl",
                    "-module(worker_behaviour).\n\n-callback handle_thing(Arg :: term()) -> ok | {error, term()}.\n-callback init(list()) -> {ok, term()}.\n\n-export([dispatch/2]).\n\ndispatch(Mod, Arg) ->\n    Mod:handle_thing(Arg).\n",
                ),
                (
                    "src/worker_a.erl",
                    "-module(worker_a).\n-behaviour(worker_behaviour).\n-export([handle_thing/1, init/1]).\n\nhandle_thing(X) -> {ok, X}.\ninit(_) -> {ok, state}.\n",
                ),
                (
                    "src/worker_b.erl",
                    "-module(worker_b).\n-behaviour(worker_behaviour).\n-export([handle_thing/1, init/1]).\n\nhandle_thing(X) -> {done, X}.\ninit(_) -> {ok, state}.\n",
                ),
                (
                    "src/runner.erl",
                    "-module(runner).\n-export([run/2]).\n\nrun(Mod, Arg) ->\n    Mod:handle_thing(Arg).\n",
                ),
            ]),
            &["erlangBehaviourEdges"],
        ),
        (
            "flutter",
            Source::Files(&[(
                "lib/counter.dart",
                "class CounterState extends State<Counter> {\n  int count = 0;\n  void increment() {\n    setState(() {\n      count++;\n    });\n  }\n  void log() {\n    print(count);\n  }\n  Widget build(BuildContext context) {\n    return Text('$count');\n  }\n}\n",
            )]),
            &["flutterEdges"],
        ),
        (
            "nix",
            Source::Files(&[
                (
                    "modules/launchd.nix",
                    "{ config, lib, ... }:\n{\n  options.launchd.user.agents = lib.mkOption {\n    type = lib.types.attrsOf (lib.types.submodule {});\n    default = {};\n    description = \"launchd agents\";\n  };\n}\n",
                ),
                (
                    "modules/yabai.nix",
                    "{ config, lib, ... }:\n{\n  config = lib.mkIf config.services.yabai.enable {\n    launchd.user.agents.yabai = {\n      command = \"yabai\";\n      keepAlive = true;\n    };\n  };\n}\n",
                ),
                (
                    "modules/skhd.nix",
                    "{ ... }:\n{\n  config.launchd.user.agents.skhd = {\n    command = \"skhd\";\n  };\n}\n",
                ),
            ]),
            &["nixOptionEdges"],
        ),
        (
            "sveltekit",
            Source::Files(SVELTEKIT_FILES),
            &["svelteKitEdges", "svelteKitPageEdges", "svelteKitLinkEdges"],
        ),
        (
            "dispatch",
            Source::Files(DISPATCH_FILES),
            &[
                "fieldEdges",
                "closureCollEdges",
                "renderEdges",
                "pascalEdges",
                "cppEdges",
                "registryEdges",
            ],
        ),
        (
            "tier",
            Source::Files(&[
                (
                    "package.json",
                    "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"express\":\"^4.0.0\"}}\n",
                ),
                (
                    "apps/api/app.ts",
                    "import express from 'express';\nconst app = express();\napp.post('/api/users', createUser);\napp.get('/api/orders', listOrders);\nfunction createUser(req, res) {}\nfunction listOrders(req, res) {}\n",
                ),
                (
                    "apps/web/form.ts",
                    "export function submit() {\n  return fetch('/api/users', { method: 'POST' });\n}\n",
                ),
            ]),
            &["tierEdges"],
        ),
        (
            "laravel",
            Source::Files(&[
                ("artisan", "#!/usr/bin/env php\n<?php\n"),
                (
                    "routes/api.php",
                    "<?php\n\nRoute::post('me', 'AuthController@login');\n",
                ),
                (
                    "app/Http/Controllers/AuthController.php",
                    "<?php\n\nclass AuthController\n{\n    public function login() { return 1; }\n}\n",
                ),
                (
                    "tests/TestCase.php",
                    "<?php\nabstract class TestCase {\n    protected function postAs(string $url, array $data) {\n        return $this->postJson($url, $data);\n    }\n}\n",
                ),
                (
                    "tests/Feature/LoginTest.php",
                    "<?php\nclass LoginTest extends TestCase {\n    public function testLoginViaHelper() { $this->postAs('api/me', []); }\n}\n",
                ),
            ]),
            &["testRequestEdges"],
        ),
        (
            "expo",
            Source::Files(&[
                (
                    "package.json",
                    "{\"name\":\"app\",\"dependencies\":{\"expo\":\"52\",\"expo-router\":\"4\",\"react\":\"18\"}}\n",
                ),
                (
                    "src/app/_layout.tsx",
                    "export default function Layout() { return null }\n",
                ),
                (
                    "src/app/welcome.tsx",
                    "export default function Welcome() { return null }\n",
                ),
                (
                    "src/app/home.tsx",
                    "export default function Home() { return null }\n",
                ),
                (
                    "src/services/route.ts",
                    "export function pick() {\n  return '/welcome'\n}\n",
                ),
                (
                    "src/services/login.ts",
                    "import { router } from 'expo-router'\nimport { pick } from './route'\nexport function finish() {\n  router.replace(pick())\n}\n",
                ),
            ]),
            &["expoRouterReturnEdges"],
        ),
        (
            "react-native",
            Source::Files(&[
                (
                    "package.json",
                    "{\"name\":\"x\",\"dependencies\":{\"react-native\":\"^0.76\"}}",
                ),
                (
                    "CaptureEvents.swift",
                    "import Foundation\nclass CaptureEvents: RCTEventEmitter {\n  func emitZipComplete() {\n    sendEvent(withName: \"onZipComplete\", body: [\"ok\": true])\n  }\n}\n",
                ),
                (
                    "App.tsx",
                    "import { useEffect } from 'react'\nexport default function ReviewScreen() {\n  useEffect(() => {\n    const zip = nativeEmitter.addListener('onZipComplete', (data) => {\n      upload(data)\n    })\n    return () => zip.remove()\n  }, [])\n  return null\n}\nfunction upload(d: unknown) {}\n",
                ),
                (
                    "js/RNCSegmentedControlNativeComponent.js",
                    "import { requireNativeComponent } from 'react-native';\nmodule.exports = requireNativeComponent('RNCSegmentedControl');\n",
                ),
                (
                    "js/SegmentedControl.js",
                    "import * as React from 'react';\nimport RNCSegmentedControlNativeComponent from './RNCSegmentedControlNativeComponent';\nexport default function SegmentedControl(props) {\n  return <RNCSegmentedControlNativeComponent {...props} />;\n}\n",
                ),
                (
                    "ios/RNCSegmentedControl.m",
                    "@implementation RNCSegmentedControl\n- (void)setValues:(NSArray *)values { }\n@end\n",
                ),
                (
                    "ios/RNCSegmentedControlManager.m",
                    "@implementation RNCSegmentedControlManager\nRCT_EXPORT_MODULE()\nRCT_EXPORT_VIEW_PROPERTY(values, NSArray)\n@end\n",
                ),
            ]),
            &["rnEventEdgesList", "fabricNativeEdges"],
        ),
    ];

    /// The passes no per-pass fixture draws an edge with, each with the
    /// reason no fixture can give it one: over their fixtures they run at
    /// once with other passes, so the guard compares what they read, never
    /// what they draw. [`every_pass_runs_at_once_over_a_fixture`] fails when
    /// one of them draws an edge (it then leaves this list) or when a pass
    /// not listed draws none. Every registered pass draws over a fixture
    /// today, so the list is empty.
    const PASSES_WITHOUT_EDGES: &[(&str, &str)] = &[];

    /// Small projects, after the sync matrix's cases (W9-00 row 27), on
    /// which the passes the corpora give no edge draw theirs: a field
    /// callback and a React re-render (TypeScript), a closure collection
    /// (Swift), a Delphi form, a C++ override and an object registry.
    const DISPATCH_FILES: &[(&str, &str)] = &[
        (
            "src/scene.ts",
            "type Callback = () => void;\nexport class Scene {\n  private callbacks = new Set<Callback>();\n  onUpdate(cb: Callback) {\n    this.callbacks.add(cb);\n  }\n  triggerUpdate() {\n    for (const cb of this.callbacks) cb();\n  }\n}\n",
        ),
        (
            "src/app.ts",
            "import { Scene } from './scene';\nexport class App {\n  scene = new Scene();\n  constructor() {\n    this.scene.onUpdate(this.triggerRender);\n  }\n  triggerRender() {\n    return 1;\n  }\n  triggerPaint() {\n    return 2;\n  }\n}\n",
        ),
        (
            "src/counter.ts",
            "export class Counter extends Component {\n  increment() {\n    this.setState({ count: 1 });\n  }\n  render() {\n    return null;\n  }\n}\n",
        ),
        (
            "src/save.ts",
            "export function saveDoc(x: string) { return x; }\n",
        ),
        (
            "src/load.ts",
            "export function loadDoc(x: string) { return x; }\n",
        ),
        (
            "src/route.ts",
            "import { saveDoc } from './save';\nimport { loadDoc } from './load';\nconst handlers = { save: saveDoc, load: loadDoc };\nexport function route(action: string, x: string) {\n  return handlers[action](x);\n}\n",
        ),
        (
            "Sources/A.swift",
            "class Early {\n    var handlers: [() -> Void] = []\n\n    func runHandlers() {\n        handlers.forEach { $0() }\n    }\n}\n",
        ),
        (
            "Sources/B.swift",
            "class Late {\n    var validators: [() -> Void] = []\n    var handlers: [() -> Void] = []\n\n    func complete() {\n        validators.forEach { $0() }\n        handlers.forEach { $0() }\n    }\n}\n",
        ),
        (
            "Sources/C.swift",
            "class Feeder {\n    func feed(_ job: @escaping () -> Void) {\n        validators.append(job)\n        handlers.append(job)\n    }\n}\n",
        ),
        (
            "include/iterator.h",
            "class Iterator {\n public:\n  virtual void Next() = 0;\n};\n",
        ),
        (
            "src/db_iter.cc",
            "#include \"iterator.h\"\nclass DBIter : public Iterator {\n public:\n  void Next() override {}\n};\n",
        ),
        (
            "src/UFRMAbout.pas",
            "unit UFRMAbout;\n\ninterface\n\nimplementation\n\n{$R *.dfm}\n\nend.\n",
        ),
        (
            "src/UFRMAbout.dfm",
            "object FRMAbout: TFRMAbout\n  Caption = 'About'\nend\n",
        ),
    ];

    /// A SvelteKit app: pages that link to one another, loaders beside two
    /// of them, a `goto`. Its page and link passes share the router's route
    /// table.
    const SVELTEKIT_FILES: &[(&str, &str)] = &[
        (
            "package.json",
            "{\"name\":\"conduit\",\"devDependencies\":{\"@sveltejs/kit\":\"2\",\"svelte\":\"5\"}}\n",
        ),
        (
            "src/routes/+layout.svelte",
            "<script>\n  export let data\n</script>\n<nav>\n  <a href=\"/\">Home</a>\n  <a href=\"/login\">Sign in</a>\n  <a href=\"/settings\">Settings</a>\n</nav>\n<slot />\n",
        ),
        (
            "src/routes/+page.svelte",
            "<script>\n  export let data\n</script>\n<h1>Conduit</h1>\n<a href=\"/register\">Sign up</a>\n",
        ),
        (
            "src/routes/login/+page.svelte",
            "<script>\n  export let form\n</script>\n<a href=\"/register\">Need an account?</a>\n",
        ),
        (
            "src/routes/login/+page.server.js",
            "import { redirect } from '@sveltejs/kit'\nexport function load({ locals }) {\n  if (locals.user) redirect(307, '/')\n}\nexport const actions = {\n  default: async ({ request, locals }) => {\n    const user = await signIn(request)\n    if (!user) return { errors: ['bad login'] }\n    redirect(307, '/')\n  }\n}\n",
        ),
        (
            "src/routes/register/+page.svelte",
            "<script>\n  export let form\n</script>\n<a href=\"/login\">Have an account?</a>\n",
        ),
        (
            "src/routes/settings/+page.svelte",
            "<script>\n  export let data\n</script>\n<h1>Settings</h1>\n",
        ),
        (
            "src/routes/settings/+page.server.js",
            "import { redirect } from '@sveltejs/kit'\nexport function load({ locals }) {\n  if (!locals.user) redirect(302, '/login')\n}\n",
        ),
        (
            "src/routes/editor/+page.svelte",
            "<script>\n  import { goto } from '$app/navigation'\n  async function publish() {\n    const article = await save()\n    goto(`/article/${article.slug}`)\n  }\n</script>\n<button on:click={publish}>Publish</button>\n",
        ),
        (
            "src/routes/article/[slug]/+page.svelte",
            "<script>\n  export let data\n</script>\n<a href=\"/editor\">Edit</a>\n",
        ),
    ];

    /// The workspace's root.
    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the workspace root")
            .to_path_buf()
    }

    /// `from`'s tree copied into `to`.
    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    /// The row the index keeps of `relative` under `root` as it is on disk.
    fn file_row(root: &Path, relative: &str, nodes: i64) -> FileRecord {
        let full = root.join(relative);
        let text = std::fs::read_to_string(&full).unwrap();
        let metadata = std::fs::metadata(&full).unwrap();
        FileRecord {
            path: relative.to_string(),
            content_hash: hash_content(&text),
            language: codegraph_extract::detect_language_for_source(
                relative,
                &text,
                &codegraph_extract::ExtensionOverrides::default(),
            ),
            size: metadata.len() as i64,
            modified_at: metadata
                .modified()
                .unwrap()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64,
            indexed_at: 0,
            node_count: nodes,
            errors: Vec::new(),
            generated: false,
        }
    }

    /// `root`'s files indexed into a store at `db` the way a full index has
    /// them when its stage runs: each file's row, nodes, edges and
    /// references, the frameworks' nodes, the cross-file nodes, then
    /// resolution. (A full index also writes rows only `codegraph-watch`
    /// knows; what matters here is that every run compared reads one base.)
    fn index_tree(root: &Path, db: &Path) -> (Store, Vec<String>) {
        let options = ExtractOptions::default();
        let files = codegraph_extract::engine::scan_project(root, &options).unwrap();
        let mut store = Store::open(db).unwrap();
        let (mut edges, mut refs) = (Vec::new(), Vec::new());
        for relative in &files {
            let result = codegraph_extract::extract_file(root, relative).unwrap();
            store
                .upsert_file(&file_row(root, relative, result.nodes.len() as i64))
                .unwrap();
            store.upsert_nodes(&result.nodes).unwrap();
            edges.extend(result.edges);
            refs.extend(result.unresolved_references);
        }
        store.insert_edges(&edges).unwrap();
        store.insert_unresolved_refs(&refs).unwrap();
        let mut resolver = crate::ReferenceResolver::new(root.to_string_lossy());
        {
            let context = resolver.store_context(&store);
            resolver.initialize(&context);
        }
        if resolver.has_framework_resolvers() {
            resolver
                .extract_and_persist_frameworks(&mut store, &files)
                .unwrap();
        }
        resolver.run_post_extract(&mut store).unwrap();
        resolver.run_cross_file_nodes(&mut store).unwrap();
        resolver.resolve_and_persist(&mut store).unwrap();
        (store, files)
    }

    /// A per-pass fixture on disk: its scratch directory, the project in it,
    /// the indexed base graph and the files the index holds.
    struct Prepared {
        dir: PathBuf,
        project: PathBuf,
        base: Store,
        files: Vec<String>,
    }

    impl Prepared {
        fn new(fixture: &PassFixture) -> Self {
            let (name, source, _) = fixture;
            let dir = std::env::temp_dir().join(format!(
                "cg-synthesis-fixture-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let project = dir.join("project");
            match source {
                Source::Corpus(corpus) => copy_tree(
                    &workspace_root()
                        .join("crates/codegraph-bench/fixtures")
                        .join(corpus),
                    &project,
                ),
                Source::Files(files) => {
                    for (path, text) in *files {
                        let full = project.join(path);
                        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
                        std::fs::write(full, text).unwrap();
                    }
                }
            }
            let (base, files) = index_tree(&project, &dir.join("base.db"));
            Self {
                dir,
                project,
                base,
                files,
            }
        }

        /// A store of its own holding the base graph.
        fn copy(&self, name: &str) -> Store {
            let path = self.dir.join(format!("{name}.db"));
            self.base
                .connection()
                .execute(
                    "VACUUM INTO ?1",
                    [path.to_str().expect("a UTF-8 scratch path")],
                )
                .unwrap();
            Store::open(&path).unwrap()
        }

        /// A line comment appended to each indexed file whose comment
        /// syntax is known, and the rows the index then keeps of them:
        /// every such file reads differently and keeps its nodes.
        fn edit_every_file(&self) -> Vec<FileRecord> {
            let mut rows = Vec::new();
            for relative in &self.files {
                let extension = Path::new(relative)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("");
                let comment = match extension {
                    "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "dart" | "ets" | "go" | "java"
                    | "js" | "jsx" | "kt" | "m" | "php" | "rs" | "swift" | "ts" | "tsx" => {
                        "// edited\n"
                    }
                    "nix" | "py" | "rb" | "yaml" | "yml" => "# edited\n",
                    "erl" => "% edited\n",
                    "svelte" | "vue" | "xml" => "<!-- edited -->\n",
                    _ => continue,
                };
                let full = self.project.join(relative);
                let mut text = std::fs::read_to_string(&full).unwrap();
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(comment);
                std::fs::write(&full, text).unwrap();
                let nodes = self
                    .base
                    .file_by_path(relative)
                    .unwrap()
                    .map_or(0, |row| row.node_count);
                rows.push(file_row(&self.project, relative, nodes));
            }
            rows
        }
    }

    impl Drop for Prepared {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// A test's [`Dispatch`]: a project of any size runs its passes at once,
    /// in the cost order or its reverse, and each pass that ran on a lane is
    /// logged into the returned list.
    fn at_any_size(reversed: bool) -> (Dispatch, Arc<Mutex<Vec<&'static str>>>) {
        let ran = Arc::new(Mutex::new(Vec::new()));
        (
            Dispatch {
                min_files: 0,
                reversed,
                ran_at_once: Some(Arc::clone(&ran)),
            },
            ran,
        )
    }

    /// The passes of `ran` (the steps a stage run lists as run), sorted.
    fn passes_of(ran: &[&'static str]) -> Vec<&'static str> {
        let mut passes: Vec<&'static str> = ran
            .iter()
            .copied()
            .filter(|step| !PREREQUISITES.iter().any(|(name, _, _)| name == step))
            .collect();
        passes.sort_unstable();
        passes
    }

    /// What ran on a lane, as logged, sorted.
    fn logged(ran: &Mutex<Vec<&'static str>>) -> Vec<&'static str> {
        let mut logged = std::mem::take(&mut *ran.lock().unwrap());
        logged.sort_unstable();
        logged
    }

    /// The thread counts and dispatch orders the per-pass guard compares:
    /// one thread first, the control.
    const CONFIGS: [(usize, bool); 6] = [
        (1, false),
        (2, false),
        (3, false),
        (32, false),
        (2, true),
        (32, true),
    ];

    /// Over every per-pass fixture, with every project dispatching, the
    /// stage leaves the same index on one thread as on 2, 3 and 32, the
    /// passes started heaviest first or the other way round: the same edges,
    /// the same record of what each step read and emitted, and the same
    /// steps run and kept (the rerun mask), for a whole run and for a sync's
    /// run after every file gained a comment. On more than one thread every
    /// pass that ran did so on a lane; on 32 each step's record is what it
    /// records alone; each fixture's own passes draw edges.
    #[test]
    fn every_pass_leaves_the_same_index_on_any_thread_count_over_its_fixture() {
        let options = ExtractOptions::default();
        for fixture in PASS_FIXTURES {
            let prepared = Prepared::new(fixture);
            let mut runs = Vec::new();
            for (at, &(threads, reversed)) in CONFIGS.iter().enumerate() {
                let mut store = prepared.copy(&format!("config-{at}"));
                let (dispatch, ran) = at_any_size(reversed);
                let whole = in_pool(threads, || {
                    let (stats, timings) =
                        run_stage_dispatching(&mut store, &prepared.project, &options, dispatch)
                            .unwrap();
                    left_by(&store, stats, &timings)
                });
                let passes = passes_of(&whole.1);
                let expected = if threads > 1 && passes.len() > 1 {
                    passes.clone()
                } else {
                    Vec::new()
                };
                assert_eq!(logged(&ran), expected, "{} at {threads}", fixture.0);
                if (threads, reversed) == (32, false) {
                    let mut alone = records_alone(&mut store, &prepared.project, &options).unwrap();
                    alone.sort();
                    let mut in_stage = store.project_metadata_with_prefix(PASS_KEY_PREFIX).unwrap();
                    in_stage.sort();
                    assert_eq!(alone, in_stage, "{} at {threads}", fixture.0);
                }
                for pass in fixture.2 {
                    let row = store.get_project_metadata(&edges_key(pass)).unwrap();
                    let drawn = row.as_deref().and_then(output_edges).unwrap_or_default();
                    assert!(!drawn.is_empty(), "{} draws no {pass} edge", fixture.0);
                }
                runs.push((store, whole));
            }
            let edited = prepared.edit_every_file();
            let mut left = Vec::new();
            for ((store, whole), &(threads, reversed)) in runs.iter_mut().zip(&CONFIGS) {
                store.begin_change_log(1 << 20).unwrap();
                for row in &edited {
                    store.upsert_file(row).unwrap();
                }
                let changes = store.take_change_log().unwrap().expect("the log holds it");
                let (dispatch, ran) = at_any_size(reversed);
                let synced = in_pool(threads, || {
                    run_stage_reusing_dispatching(
                        store,
                        &prepared.project,
                        &options,
                        &changes,
                        dispatch,
                    )
                    .unwrap()
                    .map(|(stats, timings)| left_by(store, stats, &timings))
                });
                let passes = synced.as_ref().map(|synced| passes_of(&synced.1));
                let expected = match passes {
                    Some(passes) if threads > 1 && passes.len() > 1 => passes,
                    _ => Vec::new(),
                };
                assert_eq!(logged(&ran), expected, "{} sync at {threads}", fixture.0);
                left.push((whole.clone(), synced));
            }
            let (control, others) = left.split_first().unwrap();
            for (other, config) in others.iter().zip(&CONFIGS[1..]) {
                assert_eq!(control.0, other.0, "{} whole run at {config:?}", fixture.0);
                assert_eq!(control.1, other.1, "{} sync at {config:?}", fixture.0);
            }
        }
    }

    /// Every registered pass draws an edge while it runs at once with other
    /// passes over one of the per-pass fixtures at least, so the guard
    /// compares its output: a pass that no fixture opens, or that runs at
    /// once only where it draws nothing, has no guard on what it draws, and
    /// a new pass needs a fixture in [`PASS_FIXTURES`]. The passes of
    /// [`PASSES_WITHOUT_EDGES`] only run at once over a fixture, and draw
    /// nothing on any.
    #[test]
    fn every_pass_runs_at_once_over_a_fixture() {
        let options = ExtractOptions::default();
        let mut ran_at_once = std::collections::BTreeSet::new();
        let mut drew_at_once = std::collections::BTreeSet::new();
        for fixture in PASS_FIXTURES {
            let prepared = Prepared::new(fixture);
            let mut store = prepared.copy("at-once");
            let (dispatch, ran) = at_any_size(false);
            in_pool(2, || {
                run_stage_dispatching(&mut store, &prepared.project, &options, dispatch).unwrap();
            });
            for pass in logged(&ran) {
                let row = store.get_project_metadata(&edges_key(pass)).unwrap();
                if !row
                    .as_deref()
                    .and_then(output_edges)
                    .unwrap_or_default()
                    .is_empty()
                {
                    drew_at_once.insert(pass);
                }
                ran_at_once.insert(pass);
            }
        }
        let without_edges = |name: &str| PASSES_WITHOUT_EDGES.iter().any(|(pass, _)| *pass == name);
        let undrawn: Vec<&str> = PASSES
            .iter()
            .map(|(name, _, _)| *name)
            .filter(|name| !drew_at_once.contains(name) && !without_edges(name))
            .collect();
        assert!(
            undrawn.is_empty(),
            "no fixture draws an edge with these at once: {undrawn:?}"
        );
        for (pass, _) in PASSES_WITHOUT_EDGES {
            assert!(ran_at_once.contains(pass), "no fixture runs {pass} at once");
            assert!(
                !drew_at_once.contains(pass),
                "{pass} draws an edge now: take it off PASSES_WITHOUT_EDGES"
            );
        }
    }

    /// The SvelteKit page and link passes read one route table: whichever
    /// of them builds it, each records the same edges and the same reads,
    /// the build's reads joining the other's footprint.
    #[test]
    fn whichever_sveltekit_pass_builds_their_route_table_each_records_the_same() {
        let fixture = PASS_FIXTURES
            .iter()
            .find(|(name, _, _)| *name == "sveltekit")
            .expect("the SvelteKit fixture");
        let prepared = Prepared::new(fixture);
        let mut store = prepared.copy("route-table");
        let pass = |wanted: &str| {
            PASSES
                .iter()
                .find(|(name, _, _)| *name == wanted)
                .map(|(name, _, pass)| (*name, *pass))
                .expect("a registered pass")
        };
        let (page, link) = (pass("svelteKitPageEdges"), pass("svelteKitLinkEdges"));
        let mut records = |order: [(&'static str, Pass); 2]| {
            test_stage!(stage, &mut store, &prepared.project, 1 << 20);
            stage.read_texts().unwrap();
            let mut rows = std::collections::BTreeMap::new();
            for (name, pass) in order {
                let (made, footprint, _) = run_step(&stage, pass).unwrap();
                assert!(!made.is_empty(), "{name} draws nothing");
                let written = PassRecord::new(&made, &footprint).to_rows().unwrap();
                rows.insert(name, (written.head_row, written.edges_row));
            }
            rows
        };
        let page_builds = records([page, link]);
        let link_builds = records([link, page]);
        assert_eq!(page_builds, link_builds);
    }
}
