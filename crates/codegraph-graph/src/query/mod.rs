pub mod parser;
pub mod scoring;

use std::collections::HashSet;
use std::sync::Arc;

use codegraph_core::deprioritize::DeprioritizeMatcher;
use codegraph_core::types::{Language, Node, NodeKind};
use codegraph_store::Store;
use codegraph_store::queries::{FieldFilters, SearchResult};

pub use parser::{ParsedQuery, bounded_edit_distance, filter_word_spans, parse_query};

/// #1319 infix-seeding bounds: how many callable candidates the store returns
/// per token, and how many survive the segment-boundary filter into the result
/// set. Both are hard caps so a hot substring can never flood the ranking.
const INFIX_CANDIDATE_CAP: i64 = 50;
const INFIX_SEED_CAP: usize = 3;

/// Base score for an infix-seeded definer. Deliberately small: the definer earns
/// its rank from the `kind_bonus` + `name_match_bonus` pass that follows, so it
/// can never outrank a genuine exact-name hit.
const INFIX_SEED_SCORE: f64 = 1.0;

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub kinds: Vec<NodeKind>,
    pub languages: Vec<Language>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Exact names supplied by a higher-level retrieval surface, such as
    /// explore's identifier-segment vocabulary. Ordinary search leaves this
    /// empty, avoiding an all-name vocabulary scan on its hot path.
    pub seed_names: Vec<String>,
    /// Ranking-only project path matcher. `None` preserves the pre-config
    /// ordering byte-for-byte.
    pub deprioritize: Option<Arc<DeprioritizeMatcher>>,
}

fn merge_unique<T: Clone + PartialEq>(base: &[T], extra: &[T]) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for item in base.iter().chain(extra.iter()) {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

pub fn search_nodes(
    store: &Store,
    query: &str,
    options: &SearchOptions,
    project_name_tokens: &HashSet<String>,
) -> rusqlite::Result<Vec<SearchResult>> {
    search_parsed_nodes(
        store,
        query,
        &parse_query(query),
        options,
        project_name_tokens,
    )
}

/// [`search_nodes`] for a query its caller has parsed: `parsed` holds the
/// text that the full-text, substring and fuzzy searches and the scoring
/// read, and the filters; `words` is what the exact-name lookups and the
/// multi-segment seeds read, one whitespace-separated word at a time.
/// [`search_nodes`] hands over the query as typed and as [`parse_query`]
/// reads it. Explore bounds a long query's text this way, so the filters
/// stay those of the query as typed, and nothing parses the bounded text
/// again.
pub fn search_parsed_nodes(
    store: &Store,
    words: &str,
    parsed: &ParsedQuery,
    options: &SearchOptions,
    project_name_tokens: &HashSet<String>,
) -> rusqlite::Result<Vec<SearchResult>> {
    let limit = options.limit.unwrap_or(100);
    let offset = options.offset.unwrap_or(0);

    let merged_kinds = if !parsed.kinds.is_empty() {
        merge_unique(&options.kinds, &parsed.kinds)
    } else {
        options.kinds.clone()
    };
    let merged_languages = if !parsed.languages.is_empty() {
        merge_unique(&options.languages, &parsed.languages)
    } else {
        options.languages.clone()
    };
    // `path:` and `name:` are hard filters, and every candidate source below
    // applies them before its own limit and offset. Applied only to the final
    // list, they found nothing whenever the rows that filled the limit all lay
    // elsewhere, so a match was shown only at a larger limit (upstream #3018).
    let filters = FieldFilters::new(&parsed.path_filters, &parsed.name_filters);
    let filters = filters.as_ref();
    let text = parsed.text.clone();
    let kinds = merged_kinds;
    let languages = merged_languages;

    let mut results: Vec<SearchResult> = if !text.is_empty() {
        store.search_nodes_fts_filtered(&text, &kinds, &languages, limit, offset, filters)?
    } else {
        store.search_all_by_filters(&kinds, &languages, limit * 5, offset, filters)?
    };

    if results.is_empty() && text.chars().count() >= 2 {
        results = store.search_nodes_like(&text, &kinds, &languages, limit, offset, filters)?;
    }

    if results.is_empty() && text.chars().count() >= 3 {
        results = search_nodes_fuzzy(store, &text, &kinds, &languages, limit, filters)?;
    }

    if !results.is_empty() && !words.is_empty() {
        let mut existing_ids: HashSet<String> = results.iter().map(|r| r.node.id.clone()).collect();
        let max_fts_score = results
            .iter()
            .map(|r| r.score)
            .fold(f64::NEG_INFINITY, f64::max);
        let terms: Vec<&str> = words
            .split_whitespace()
            .filter(|t| t.chars().count() >= 2)
            .collect();
        for term in terms {
            let rows = store.nodes_by_exact_name_nocase(term, &kinds, &languages, filters)?;
            for node in rows {
                if !existing_ids.contains(&node.id) {
                    existing_ids.insert(node.id.clone());
                    results.push(SearchResult {
                        node,
                        score: max_fts_score,
                    });
                }
            }
        }
    }

    seed_named_nodes(
        store,
        &options.seed_names,
        &kinds,
        &languages,
        filters,
        &mut results,
    )?;
    seed_multi_segment_definers(store, words, &kinds, &languages, filters, &mut results)?;

    // The filters once more, before the cut below: every source above applies
    // them already, so this only guards against a source that someday doesn't.
    if let Some(filters) = filters {
        results.retain(|r| filters.passes(&r.node.name, &r.node.file_path));
    }

    if !results.is_empty() && (!text.is_empty() || !words.is_empty()) {
        let scoring_query = if !text.is_empty() { &text } else { words };
        for result in &mut results {
            let deprioritized = options
                .deprioritize
                .as_ref()
                .is_some_and(|matcher| matcher.is_match(&result.node.file_path));
            let name_bonus = scoring::name_match_bonus(&result.node.name, scoring_query);
            result.score += scoring::kind_bonus(result.node.kind)
                + scoring::score_path_relevance(
                    &result.node.file_path,
                    scoring_query,
                    project_name_tokens,
                    deprioritized,
                )
                + if deprioritized {
                    (name_bonus * 0.75).round()
                } else {
                    name_bonus
                };
        }

        sort_by_exact_name_then_score_desc(
            &mut results,
            scoring_query,
            options.deprioritize.as_deref(),
        );
        if results.len() > limit as usize {
            results.truncate(limit as usize);
        }
    }

    Ok(results)
}

fn sort_by_score_desc(results: &mut [SearchResult]) {
    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

fn sort_by_exact_name_then_score_desc(
    results: &mut [SearchResult],
    query: &str,
    deprioritize: Option<&DeprioritizeMatcher>,
) {
    // Both sorts are stable: establish score order first, then group exact whole-name
    // matches ahead of non-exact rows without mutating the externally visible scores.
    sort_by_score_desc(results);
    results.sort_by(|a, b| {
        let a_is_exact = scoring::is_exact_name_match(&a.node.name, query)
            && !deprioritize.is_some_and(|matcher| matcher.is_match(&a.node.file_path));
        let b_is_exact = scoring::is_exact_name_match(&b.node.name, query)
            && !deprioritize.is_some_and(|matcher| matcher.is_match(&b.node.file_path));
        b_is_exact.cmp(&a_is_exact)
    });
}

fn seed_named_nodes(
    store: &Store,
    seed_names: &[String],
    kinds: &[NodeKind],
    languages: &[Language],
    filters: Option<&FieldFilters>,
    results: &mut Vec<SearchResult>,
) -> rusqlite::Result<()> {
    if seed_names.is_empty() {
        return Ok(());
    }
    let mut existing = results
        .iter()
        .map(|result| result.node.id.clone())
        .collect::<HashSet<_>>();
    for name in seed_names {
        for node in store.nodes_by_exact_name_nocase(name, kinds, languages, filters)? {
            if existing.insert(node.id.clone()) {
                results.push(SearchResult {
                    node,
                    score: INFIX_SEED_SCORE * 0.6,
                });
            }
        }
    }
    Ok(())
}

/// Multi-hump field-name seeding (upstream `1de7e8f` #1319).
///
/// A query token that names a multi-SEGMENT field (`userProfileId`,
/// `user_profile_id`, `ProfileInfo`) but matches no symbol EXACTLY is seeded
/// with the callables that DEFINE it — the ones whose own segments contain the
/// query's segment run contiguously. Scoped to multi-segment tokens so the
/// natural-language guard on bare words is untouched, and applied only when the
/// token is not already an exact symbol name so exact matches always win.
///
/// A candidate whose name merely CONTAINS the lowercase run without a segment
/// boundary (`xxprofileinfoxx`) is rejected: a silent miss beats a wrong answer.
/// The kinds, languages and filters narrow the definers as they narrow every
/// other source.
fn seed_multi_segment_definers(
    store: &Store,
    query: &str,
    kinds: &[NodeKind],
    languages: &[Language],
    filters: Option<&FieldFilters>,
    results: &mut Vec<SearchResult>,
) -> rusqlite::Result<()> {
    let mut existing: HashSet<String> = results.iter().map(|r| r.node.id.clone()).collect();
    for token in query.split_whitespace() {
        if !scoring::is_multi_segment_identifier(token) {
            continue;
        }
        if results.iter().any(|r| r.node.name == token) {
            continue;
        }
        if !store.nodes_by_lower_name(&token.to_lowercase())?.is_empty() {
            continue;
        }
        let needle: String = token
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        if needle.is_empty() {
            continue;
        }
        let mut seeded = 0usize;
        for node in store.seedable_nodes_by_name_infix(&needle, INFIX_CANDIDATE_CAP)? {
            if seeded >= INFIX_SEED_CAP {
                break;
            }
            if !kinds.is_empty() && !kinds.contains(&node.kind) {
                continue;
            }
            if !languages.is_empty() && !languages.contains(&node.language) {
                continue;
            }
            // A seed slot is not spent on a definer outside the filters.
            if filters.is_some_and(|filters| !filters.passes(&node.name, &node.file_path)) {
                continue;
            }
            if !scoring::name_segments_contain_run(&node.name, token) {
                continue;
            }
            if !existing.insert(node.id.clone()) {
                continue;
            }
            results.push(SearchResult {
                node,
                score: INFIX_SEED_SCORE,
            });
            seeded += 1;
        }
    }
    Ok(())
}

fn search_nodes_fuzzy(
    store: &Store,
    text: &str,
    kinds: &[NodeKind],
    languages: &[Language],
    limit: i64,
    filters: Option<&FieldFilters>,
) -> rusqlite::Result<Vec<SearchResult>> {
    let lowered = text.to_lowercase();
    let max_dist = if lowered.chars().count() <= 4 { 1 } else { 2 };

    let all_names = match filters {
        Some(filters) => store.node_names_passing(filters)?,
        None => store.all_node_names()?,
    };
    let mut candidates: Vec<(String, usize)> = Vec::new();
    for name in all_names {
        let dist = bounded_edit_distance(&name.to_lowercase(), &lowered, max_dist);
        if dist <= max_dist {
            candidates.push((name, dist));
        }
    }
    candidates.sort_by_key(|a| a.1);

    // With `path:`/`name:` filters the follow-up cap could be spent on names
    // whose symbols all lie outside them, ahead of the one that matches, so a
    // filtered search looks names up until it has `limit` results (upstream
    // #3018). Every lookup is an index seek on one name.
    let followup_cap = std::cmp::max(limit * 2, 50) as usize;
    let capped: Vec<(String, usize)> = if filters.is_some() {
        candidates
    } else {
        candidates.into_iter().take(followup_cap).collect()
    };

    let mut results: Vec<SearchResult> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (name, dist) in capped {
        if results.len() >= limit as usize {
            break;
        }
        let rows: Vec<Node> =
            store.nodes_by_exact_name_filtered(&name, kinds, languages, filters)?;
        for node in rows {
            if seen.contains(&node.id) {
                continue;
            }
            seen.insert(node.id.clone());
            results.push(SearchResult {
                node,
                score: 1.0 / (1.0 + dist as f64),
            });
            if results.len() >= limit as usize {
                break;
            }
        }
    }
    Ok(results)
}
