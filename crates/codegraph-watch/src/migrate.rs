//! Forced full migration of an index namespace that cannot be updated incrementally.
//!
//! Frozen plan `upstream-v1.5-portable-fixes.md` lines 557-565: an incremental
//! sync classifies BEFORE mutating a row. `Missing`, `Outdated`, and a
//! recoverable `Building` are not states a file-by-file update can repair, so the
//! sync escalates HERE, reusing the SAME retained exclusive lease its
//! [`StoreWriteAuthorization`] carries — no lease is released and reacquired, and
//! no nested lock is taken.
//!
//! Migration is a from-source rebuild, so it structurally
//!
//! - bypasses every mtime and content-hash skip (it reports zero unchanged
//!   skips even when every source byte matches the outdated database),
//! - processes every current candidate in sorted `scan_project` order,
//! - drops tracked files that no longer exist on disk (they are simply not
//!   candidates, so they never enter the fresh database),
//! - reruns framework extraction, resolution, and maintenance, and
//! - publishes `phase=current` LAST through the rebuild finalizer.
//!
//! Its five canonical surfaces therefore equal a fresh `index --force`: the
//! persist order below reproduces the CLI full-index pipeline exactly — file row
//! then nodes per file in sorted order, ALL nodes before ANY edge, then edges,
//! then unresolved refs, then framework extraction, batched resolution, and
//! cross-file finalization.
//!
//! Unlike the CLI's streaming full index, which spills edges/refs to a temporary
//! file, this path buffers them in memory for the duration of one migration.
//! That keeps the crate dependency-free while preserving the exact insert order;
//! the memory profile matches the pre-existing `extract_project` API. Besides
//! the extraction-version migration, it runs when `codegraph sync` would
//! extract most of a current index again file by file and rebuilds it
//! instead, under the lease its writer hands back; there the peak is the
//! whole-graph resolution, which the caller bounds to a small pool, not
//! these buffers.

use std::path::Path;
use std::time::Instant;

use anyhow::Result;
use codegraph_core::IndexPaths;
use codegraph_core::generated_header::detect_generated_file;
use codegraph_core::source_file::{UNREADABLE_MODIFIED_AT, UNREADABLE_SIZE};
use codegraph_core::types::{Edge, FileRecord, Node, UnresolvedRef};
use codegraph_extract::{SourceText, detect_language_of};
use codegraph_resolve::ReferenceResolver;
use codegraph_store::StoreWriteAuthorization;

use crate::sync::{ProjectScope, SyncOutcome, modified_millis, now_millis};

/// Batch sizes and the resolver batch, matching the CLI full-index constants so a
/// migrated index is byte-equal to `index --force`.
const NODE_FLUSH_ROWS: usize = 10_000;
const EDGE_FLUSH_ROWS: usize = 20_000;
const REF_FLUSH_ROWS: usize = 20_000;
const RESOLVE_BATCH_ROWS: usize = 5_000;

/// The version key an index records for `codegraph status`. Same key and same
/// workspace version the CLI full index writes.
const INDEXED_WITH_VERSION_KEY: &str = "indexed_with_version";

/// Run one forced full migration under the exclusive lease `authorization`
/// already holds.
///
/// `authorization` must be the `FullRebuildRequired` capability the incremental
/// sync's state gate returned; the rebuild layer revalidates it and refuses any
/// state it did not accept for escalation. A namespace that holds the uninit
/// tombstone, which only an explicit `init` may rebuild, and a database a newer
/// codegraph wrote, which the rebuild refuses to replace, are refused before
/// git runs or a file of the project is read.
///
/// `resolution_pool`, when given, is the pool the caller runs this in, and
/// the batched resolution's own thread resolves in it too
/// ([`ReferenceResolver::with_resolution_pool`]).
pub(crate) fn migrate_project(
    project_root: &Path,
    paths: &IndexPaths,
    authorization: StoreWriteAuthorization,
    scope: &ProjectScope,
    started: Instant,
    resolution_pool: Option<std::sync::Arc<rayon::ThreadPool>>,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<SyncOutcome> {
    // Under the lease the authorization retains, as the rebuild checks again.
    // The rebuild's own order: the tombstone first, then the schema.
    codegraph_store::refuse_tombstoned_before_rebuild(paths, &authorization)?;
    codegraph_store::refuse_newer_schema_before_rebuild(paths, &authorization)?;
    // The addressed project's own scan/extract options and framework config; the
    // migration never consults a process-global value.
    let options = &scope.options;
    // `scan_project` returns a SORTED list, and every downstream pass keeps that
    // order, so no HashSet iteration order can reach the database or the outcome.
    // Capture git before the scan, so the record this build writes is race-safe.
    let git_capture = crate::git_pending::GitIndexCapture::begin(project_root, options);
    let scan = codegraph_extract::engine::scan_project_with_stats(project_root, options)?;
    let candidates = scan.files;
    let unstorable = scan.unstorable;
    let total = candidates.len();

    // Publishes `phase=building` BEFORE deleting a database byte, removes only
    // the database files, and opens the single fresh writer — all under the
    // lease the authorization retains.
    let rebuild = codegraph_store::resume_full_rebuild(paths, authorization)?;
    let mut rebuild = rebuild.open_store()?;
    rebuild.set_bulk_index_pragmas()?;
    #[cfg(test)]
    if crate::sync::tests::FAIL_AFTER_REBUILD_BEGINS.with(std::cell::Cell::get) {
        anyhow::bail!("injected failure once the rebuild has begun");
    }

    let mut pending_nodes: Vec<Node> = Vec::with_capacity(NODE_FLUSH_ROWS);
    let mut surfaces = Vec::new();
    let mut namespace_scans = Vec::new();
    let mut head_rows = Vec::new();
    let mut kotlin_rows = Vec::new();
    let mut scala_rows = Vec::new();
    let mut csharp_rows = Vec::new();
    let mut member_rows = Vec::new();
    let mut cpp_member_rows = Vec::new();
    let mut ruby_rows = Vec::new();
    let mut cfml_rows = Vec::new();
    let mut solidity_rows = Vec::new();
    let mut swift_rows = Vec::new();
    let mut objc_rows = Vec::new();
    let mut go_rows = Vec::new();
    let mut rust_module_rows = Vec::new();
    let mut php_rows = Vec::new();
    let mut class_head_rows = Vec::new();
    let mut bridge_rows = Vec::new();
    let mut terraform_rows = Vec::new();
    let mut lua_rows = Vec::new();
    let mut dart_rows = Vec::new();
    let mut dart_library_rows = Vec::new();
    let mut binding_facts_rows = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut refs: Vec<UnresolvedRef> = Vec::new();
    let mut outcome = SyncOutcome {
        files_checked: total,
        rebuilt: true,
        ..SyncOutcome::default()
    };
    outcome.set_unstorable(unstorable);

    for (done, relative) in candidates.iter().enumerate() {
        // The candidates are the scan's files, stored forms only (S1b-1).
        debug_assert!(
            codegraph_core::project_path::is_stored_form(relative),
            "scan produced {relative:?}"
        );
        let full = project_root.join(relative);
        // One bounded read per file through the reader the CLI producer uses, so
        // the oversized-file skip message and the size stamp are byte-identical.
        // A file that is there but cannot be read gets the row the CLI records
        // for it; one gone since the scan gets none, as in the CLI.
        let (metadata, source) =
            match codegraph_extract::read_source_file(&full, relative, options.max_file_size) {
                Ok((metadata, source)) => (Some(metadata), source),
                Err(error) => match SourceText::of_failed_read(&error) {
                    Some(unreadable) => (None, unreadable),
                    None => {
                        on_progress(done + 1, total);
                        continue;
                    }
                },
            };
        // A video clip named `.ts` is not source, so it gets no record (#1910).
        let Some(content_hash) = source.content_hash() else {
            on_progress(done + 1, total);
            continue;
        };
        if let SourceText::Unreadable(_) = source {
            outcome.note_unreadable(relative);
        }
        let hash_input = source.hash_input().unwrap_or_default();
        let mut result =
            codegraph_extract::engine::extraction_of(relative, &source, options, |_| {});
        let file = FileRecord {
            path: relative.clone(),
            content_hash,
            language: detect_language_of(relative, &source, &options.extensions),
            size: metadata
                .as_ref()
                .map_or(UNREADABLE_SIZE, |metadata| metadata.len() as i64),
            modified_at: metadata
                .as_ref()
                .map_or(UNREADABLE_MODIFIED_AT, modified_millis),
            indexed_at: now_millis(),
            node_count: result
                .nodes
                .iter()
                .filter(|node| node.file_path == *relative)
                .count() as i64,
            errors: result.errors.clone(),
            generated: detect_generated_file(relative, &hash_input),
        };

        rebuild.store().upsert_file(&file)?;
        if let Some(surface) = crate::module_surfaces::surface_of(relative, file.language, &source)
        {
            surfaces.push((relative.clone(), surface));
        }
        if let Some(scan) = crate::cpp_namespace_rows::scan_of(relative, file.language, &source) {
            namespace_scans.push((relative.clone(), scan));
        }
        if let Some(row) = crate::java_heads::encoded_row_of(file.language, &source, &result.nodes)
        {
            head_rows.push((relative.clone(), row));
        }
        if let Some(row) =
            crate::kotlin_surfaces::row_of(relative, file.language, &source, &result.nodes)
        {
            kotlin_rows.push((relative.clone(), row));
        }
        if let Some(row) =
            crate::scala_surfaces::row_of(relative, file.language, &source, &result.nodes)
        {
            scala_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::csharp_surfaces::row_of(file.language, &source, &result.nodes) {
            csharp_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::member_surfaces::row_of(file.language, &source, &result.nodes) {
            member_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::cpp_member_rows::row_of(file.language, &source, &result.nodes) {
            cpp_member_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::ruby_heads::row_of(file.language, &source, &result.nodes) {
            ruby_rows.push((relative.clone(), row));
        }
        if let Some(row) =
            crate::cfml_heads::row_of(relative, file.language, &source, &result.nodes)
        {
            cfml_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::solidity_heads::row_of(file.language, &source, &result.nodes) {
            solidity_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::swift_heads::row_of(file.language, &source, &result.nodes) {
            swift_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::objc_heads::row_of(file.language, &source, &result.nodes) {
            objc_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::go_heads::row_of(file.language, &source, &result.nodes) {
            go_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::rust_modules::row_of(file.language, &source, &result.nodes) {
            rust_module_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::php_heads::row_of(file.language, &source, &result.nodes) {
            php_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::class_heads::row_of(file.language, &source, &result.nodes) {
            class_head_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::rn_bridges::row_of(relative, &source, &result.nodes) {
            bridge_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::terraform_wiring::row_of(file.language, &source, &result.nodes) {
            terraform_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::lua_modules::row_of(file.language, &source, &result.nodes) {
            lua_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::dart_heads::row_of(file.language, &source, &result.nodes) {
            dart_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::dart_libraries::row_of(file.language, &source) {
            dart_library_rows.push((relative.clone(), row));
        }
        if let Some(row) = crate::binding_facts::row_of(
            relative,
            file.language,
            &source,
            &result.nodes,
            &result.edges,
        ) {
            binding_facts_rows.push((relative.clone(), row));
        }
        pending_nodes.append(&mut result.nodes);
        if pending_nodes.len() >= NODE_FLUSH_ROWS {
            rebuild.store_mut().upsert_nodes(&pending_nodes)?;
            pending_nodes.clear();
        }
        edges.append(&mut result.edges);
        refs.append(&mut result.unresolved_references);

        // Every candidate counts as reindexed: migration has no skip gate at all.
        outcome.files_reindexed += 1;
        on_progress(done + 1, total);
    }

    if !pending_nodes.is_empty() {
        rebuild.store_mut().upsert_nodes(&pending_nodes)?;
    }
    drop(pending_nodes);
    // Every file row is stored, as in the CLI full index at the same point.
    crate::module_surfaces::write_index_rows(
        rebuild.store(),
        project_root,
        options.max_file_size,
        &surfaces,
    )?;
    drop(surfaces);
    crate::cpp_namespace_rows::write_index_rows(rebuild.store(), &mut namespace_scans)?;
    drop(namespace_scans);
    crate::java_heads::write_index_rows(rebuild.store(), &mut head_rows)?;
    drop(head_rows);
    crate::kotlin_surfaces::write_index_rows(rebuild.store(), &mut kotlin_rows)?;
    drop(kotlin_rows);
    crate::scala_surfaces::write_index_rows(rebuild.store(), &mut scala_rows)?;
    drop(scala_rows);
    crate::csharp_surfaces::write_index_rows(rebuild.store(), &mut csharp_rows)?;
    drop(csharp_rows);
    crate::member_surfaces::write_index_rows(rebuild.store(), &mut member_rows)?;
    drop(member_rows);
    crate::cpp_member_rows::write_index_rows(rebuild.store(), &mut cpp_member_rows)?;
    drop(cpp_member_rows);
    crate::ruby_heads::write_index_rows(rebuild.store(), &mut ruby_rows)?;
    drop(ruby_rows);
    crate::cfml_heads::write_index_rows(rebuild.store(), &mut cfml_rows)?;
    drop(cfml_rows);
    crate::solidity_heads::write_index_rows(rebuild.store(), &mut solidity_rows)?;
    crate::shopify_themes::write_index_row(rebuild.store(), project_root)?;
    drop(solidity_rows);
    crate::swift_heads::write_index_rows(rebuild.store(), &mut swift_rows)?;
    drop(swift_rows);
    crate::objc_heads::write_index_rows(rebuild.store(), &mut objc_rows)?;
    drop(objc_rows);
    crate::go_heads::write_index_rows(rebuild.store(), &mut go_rows)?;
    drop(go_rows);
    crate::rust_modules::write_index_rows(rebuild.store(), &mut rust_module_rows)?;
    drop(rust_module_rows);
    crate::php_heads::write_index_rows(rebuild.store(), &mut php_rows)?;
    drop(php_rows);
    crate::class_heads::write_index_rows(rebuild.store(), &mut class_head_rows)?;
    drop(class_head_rows);
    crate::rn_bridges::write_index_rows(rebuild.store(), &mut bridge_rows)?;
    drop(bridge_rows);
    crate::terraform_wiring::write_index_rows(rebuild.store(), &mut terraform_rows)?;
    drop(terraform_rows);
    crate::lua_modules::write_index_rows(rebuild.store(), &mut lua_rows)?;
    drop(lua_rows);
    crate::dart_heads::write_index_rows(rebuild.store(), &mut dart_rows)?;
    drop(dart_rows);
    crate::dart_libraries::write_index_rows(rebuild.store(), &mut dart_library_rows)?;
    drop(dart_library_rows);
    crate::binding_facts::write_index_rows(rebuild.store(), &mut binding_facts_rows)?;
    drop(binding_facts_rows);
    crate::dart_libraries::write_pubspec_rows(rebuild.store(), project_root)?;
    crate::cpp_dependents::write_marker(rebuild.store())?;
    crate::java_heads::write_marker(rebuild.store())?;
    crate::kotlin_surfaces::write_marker(rebuild.store())?;
    crate::scala_surfaces::write_marker(rebuild.store())?;
    crate::csharp_surfaces::write_marker(rebuild.store())?;
    crate::member_surfaces::write_marker(rebuild.store())?;
    crate::ruby_heads::write_marker(rebuild.store())?;
    crate::cfml_heads::write_marker(rebuild.store())?;
    crate::solidity_heads::write_marker(rebuild.store())?;
    crate::shopify_themes::write_marker(rebuild.store())?;
    crate::swift_heads::write_marker(rebuild.store())?;
    crate::objc_heads::write_marker(rebuild.store())?;
    crate::go_heads::write_marker(rebuild.store())?;
    crate::rust_modules::write_marker(rebuild.store())?;
    crate::rust_receivers::write_marker(rebuild.store())?;
    crate::php_heads::write_marker(rebuild.store())?;
    crate::class_heads::write_marker(rebuild.store())?;
    crate::case_folded::write_marker(rebuild.store())?;
    crate::lua_modules::write_marker(rebuild.store())?;
    crate::lua_modules::write_loaders(rebuild.store(), &options.lua_loaders)?;
    crate::r_bindings::write_marker(rebuild.store())?;
    crate::play_routes::write_marker(rebuild.store())?;
    crate::laravel_routes::write_marker(rebuild.store())?;
    crate::drupal_refs::write_marker(rebuild.store())?;
    crate::rails_routes::write_marker(rebuild.store())?;
    crate::vapor_routes::write_marker(rebuild.store())?;
    crate::rn_bridges::write_marker(rebuild.store())?;
    crate::terraform_wiring::write_marker(rebuild.store())?;
    crate::rust_crate_roots::write_marker(rebuild.store())?;
    crate::dart_heads::write_marker(rebuild.store())?;
    crate::dart_libraries::write_marker(rebuild.store())?;

    // ALL nodes are persisted before ANY edge, because `insert_edges` drops edges
    // whose endpoints are absent. The WAL valve folds the log back during the
    // replay passes exactly as the CLI full index does.
    let wal_valve_bytes = codegraph_store::wal_valve_threshold_bytes();
    for batch in edges.chunks(EDGE_FLUSH_ROWS) {
        rebuild.store_mut().insert_edges(batch)?;
        rebuild.checkpoint_wal_if_over(wal_valve_bytes)?;
    }
    drop(edges);
    for batch in refs.chunks(REF_FLUSH_ROWS) {
        rebuild.store_mut().insert_unresolved_refs(batch)?;
        rebuild.checkpoint_wal_if_over(wal_valve_bytes)?;
    }
    drop(refs);

    let mut resolver = ReferenceResolver::new(project_root.to_string_lossy())
        .with_max_file_size(options.max_file_size)
        .with_lua_loaders(std::sync::Arc::clone(&options.lua_loaders));
    if let Some(pool) = resolution_pool {
        resolver = resolver.with_resolution_pool(pool);
    }
    {
        let context = resolver.store_context(rebuild.store());
        resolver.initialize(&context);
    }
    // What resolution reads of the control files, and the frameworks it
    // detected (W5-06), once every file row is stored.
    crate::control_inputs::write_index_rows(
        rebuild.store(),
        project_root,
        &resolver.framework_signature(),
    )?;
    if resolver.has_framework_resolvers() {
        let relative_files = rebuild
            .store()
            .all_files()?
            .into_iter()
            .map(|file| file.path)
            .collect::<Vec<_>>();
        resolver.extract_and_persist_frameworks_with(
            rebuild.store_mut(),
            &relative_files,
            &scope.framework,
            &options.extensions,
        )?;
    }
    // Cross-file framework finalization before resolution, as a full index
    // runs it.
    resolver.run_post_extract(rebuild.store_mut())?;
    resolver.run_cross_file_nodes(rebuild.store_mut())?;
    resolver.resolve_and_persist_batched(rebuild.store_mut(), RESOLVE_BATCH_ROWS)?;
    // The dispatch edges no reference names, as a full index adds them
    // (W7-14).
    codegraph_resolve::synthesis::run_stage(rebuild.store_mut(), project_root, options)?;
    codegraph_resolve::synthesis::write_marker(rebuild.store())?;
    // Every reference is now in `unresolved_refs` or `resolved_refs` (W5-09e).
    crate::resolved_refs::write_marker(rebuild.store(), options, &scope.framework)?;
    rebuild
        .store()
        .set_project_metadata(INDEXED_WITH_VERSION_KEY, env!("CARGO_PKG_VERSION"))?;
    crate::link_state::record_followed_links(rebuild.store(), &scan.links)?;
    if let Some(capture) = git_capture {
        capture.record(
            rebuild.store(),
            project_root,
            options,
            !scan.links.is_empty(),
        )?;
    }

    // The rows the rebuild wrote, read before it closes (W5-09d).
    outcome.changed_records = Some(crate::sync::changed_records(rebuild.store(), &candidates)?);

    // Explicit fallible finalization: pragma restore, checkpoint + compaction,
    // extraction stamp, stamp checkpoint, connection close, and only then the
    // atomic `phase=current` publication.
    rebuild.finish()?;

    outcome.duration_ms = started.elapsed().as_millis();
    // Deterministic, sorted, and free of any HashSet iteration order.
    outcome.changed_paths = candidates;
    Ok(outcome)
}
