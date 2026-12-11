//! Pure file-path recognition for `codegraph_explore` queries.
//!
//! Explicit paths are resolved against the indexed file list, pinned, and
//! removed from the normal text query so bracketed routes and common basenames
//! cannot dissolve into noisy symbol seeds.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use codegraph_core::display::path_readings;
use regex::Regex;

const MAX_PREFIX_DROPS: usize = 8;
const MAX_CANDIDATE_SPANS: usize = 8;
const MAX_PINS: usize = 8;
const MAX_UNRESOLVED: usize = 4;

static DOTTED_BASENAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[^\s/\\]+\.[A-Za-z][A-Za-z0-9]{0,7}$").expect("dotted basename regex is valid")
});
static KEBAB_BASENAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9]+(?:-[A-Za-z0-9]+)+$").expect("kebab basename regex is valid")
});
/// Line references that ride along in agent-written paths: `foo.ts:123`,
/// `foo.ts:12-40`, `foo.ts#L88`, `foo.ts#L88-L120`. ASCII digits only, as in
/// upstream's JavaScript `\d`.
static LINE_REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?::([0-9]+)(?:-([0-9]+))?|#L([0-9]+)(?:-L?([0-9]+))?)$")
        .expect("line-reference regex is valid")
});
/// A standalone line-number token: `900`, `900-1003`, `900–1003`, `900..1003`,
/// `L900`, `L900-L1003`. The `L` form is a line number on its own; a bare number
/// only counts after a `line`/`lines` word or directly after a path.
static LINE_NUMBER_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(L?)([0-9]+)(?:(?:-|\x{2013}|\.\.)L?([0-9]+))?$")
        .expect("line-number regex is valid")
});
static LINE_WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^lines?$").expect("line-word regex is valid"));
/// `lines 900 to 1003`: the connective between two bare numbers.
static RANGE_CONNECTIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:to|through|thru)$").expect("range-connective regex is valid")
});
/// Nothing real is this long; a larger number is a port, an id or a typo.
const MAX_LINE_NUMBER: u64 = 1_000_000;
/// A query token that names a symbol, in the shape explore's named-symbol
/// seeder reads: `clampedInt`, `SQLCompiler.as_sql`, `Engine::ServeHTTP`.
/// ASCII only, as JavaScript's `\w`.
static SYMBOL_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z_$][A-Za-z0-9_$]*(?:(?:::|\.)[A-Za-z0-9_$]+)*$")
        .expect("symbol-token regex is valid")
});
/// Symbol tokens consulted per query — the seeder's cap.
const MAX_SYMBOL_TOKENS: usize = 16;
/// Files one span may pin before it is ambiguous.
const MAX_MATCHES_PER_SPAN: usize = 3;
static LAST_EXTENSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\.[A-Za-z][A-Za-z0-9]{0,7}$").expect("last-extension regex is valid")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueryPathExtraction {
    pub stripped_query: String,
    pub pinned_files: Vec<String>,
    pub unresolved_path_spans: Vec<String>,
    /// Line spans the query anchored to a pinned file, 1-based and inclusive:
    /// `compiler.py:776`, `foo.ts:12-40`, `foo.ts#L88-L120`, or prose next to a
    /// path (`compiler.py lines 900-1003`). An agent writes these when it wants
    /// THOSE lines, so a pin that drops them answers a different question.
    /// Only a span whose path resolved to exactly one file is kept: a line
    /// number means nothing across two candidate files (upstream #2063).
    pub line_anchors: Vec<QueryLineAnchor>,
    /// Files a span matched but did NOT pin: the span named several files, some
    /// of which define a symbol the query also names, and these define none
    /// (upstream #2071). Surfaced so a set-aside file is visible, not silently
    /// dropped.
    pub set_aside_matches: Vec<QuerySetAsideMatch>,
}

/// The index lookup path extraction is given: which indexed files define a
/// symbol spelled like this query token.
pub(crate) type SymbolFiles<'a> = &'a dyn Fn(&str) -> Vec<String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QuerySetAsideMatch {
    /// The span as the query wrote it, normalized (`editorOptions.ts`), its
    /// escapes decoded: shown, it is escaped again.
    pub span: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueryLineAnchor {
    pub file: String,
    pub start: usize,
    pub end: usize,
}

/// The indexed file table a query's paths resolve against, in the order the
/// store lists it. Built once, so each query read against it pays only for
/// its own words: a cut note's follow-up is read against the same table the
/// query's own paths were ([`query_reads_back`]).
#[derive(Default)]
pub(crate) struct PathTable {
    paths: Vec<String>,
    /// Each path by its lower-case spelling; of two spelled alike, the later
    /// one holds the key.
    lower_to_original: BTreeMap<String, String>,
    /// The extensionless kebab basenames, built the first time a query word
    /// needs them.
    stems: OnceCell<BTreeMap<String, Vec<String>>>,
}

impl PathTable {
    pub(crate) fn new(paths: Vec<String>) -> Self {
        let lower_to_original = paths
            .iter()
            .map(|path| (path.to_lowercase(), path.clone()))
            .collect();
        Self {
            paths,
            lower_to_original,
            stems: OnceCell::new(),
        }
    }

    fn stems(&self) -> &BTreeMap<String, Vec<String>> {
        self.stems.get_or_init(|| build_basename_stems(&self.paths))
    }
}

pub(crate) fn query_might_contain_paths(query: &str) -> bool {
    query.split_whitespace().any(|token| {
        let (stripped, _) = strip_wrapping(token);
        stripped.contains(['/', '\\'])
            || DOTTED_BASENAME.is_match(&stripped)
            || KEBAB_BASENAME.is_match(&stripped)
    })
}

#[cfg(test)]
pub(crate) fn extract_query_paths(
    query: &str,
    indexed_paths: &[String],
    max_pins: usize,
) -> QueryPathExtraction {
    let table = PathTable::new(indexed_paths.to_vec());
    extract_query_paths_with_probes(query, &table, max_pins, None, None)
}

#[cfg(test)]
pub(crate) fn extract_query_paths_with_file_probe(
    query: &str,
    indexed_paths: &[String],
    max_pins: usize,
    exists_on_disk: &dyn Fn(&str) -> bool,
) -> QueryPathExtraction {
    let table = PathTable::new(indexed_paths.to_vec());
    extract_query_paths_with_probes(query, &table, max_pins, Some(exists_on_disk), None)
}

/// Resolve the query's paths against `table`. Both probes are injected so
/// this module stays free of the filesystem and the index, and neither may
/// fail:
///
/// - `exists_on_disk` tells a dotless path the index does not hold
///   (`scripts/deploy`) from slashed prose (`and/or`).
/// - `symbol_files` answers which indexed files define a symbol spelled like a
///   query token (`clampedInt`, `SQLCompiler.as_sql`). It is consulted only when
///   a span matches several files: the matches defining a symbol the query also
///   names are pinned and the rest set aside (upstream #2071).
pub(crate) fn extract_query_paths_with_probes(
    query: &str,
    table: &PathTable,
    max_pins: usize,
    exists_on_disk: Option<&dyn Fn(&str) -> bool>,
    symbol_files: Option<SymbolFiles<'_>>,
) -> QueryPathExtraction {
    let passthrough = || QueryPathExtraction {
        stripped_query: query.to_string(),
        pinned_files: Vec::new(),
        unresolved_path_spans: Vec::new(),
        line_anchors: Vec::new(),
        set_aside_matches: Vec::new(),
    };
    let indexed_paths = table.paths.as_slice();
    if query.trim().is_empty() || (indexed_paths.is_empty() && exists_on_disk.is_none()) {
        return passthrough();
    }
    let max_pins = max_pins.clamp(1, MAX_PINS);
    let mut narrowing = SymbolNarrowing {
        symbol_files,
        query,
        indexed_paths,
        tokens: None,
        definers_of: BTreeMap::new(),
    };
    let mut set_aside: Vec<QuerySetAsideMatch> = Vec::new();
    // A span is collected past the ambiguity budget only while narrowing is
    // possible, and still reports as ambiguous if it does not narrow into it.
    let collect_limit = if symbol_files.is_some() {
        usize::MAX
    } else {
        MAX_MATCHES_PER_SPAN
    };
    let lower_to_original = &table.lower_to_original;
    let tokens = query
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut consumed = BTreeSet::new();
    let mut pinned = Vec::new();
    let mut pinned_seen = BTreeSet::new();
    let mut unresolved = Vec::new();
    let mut anchors: Vec<QueryLineAnchor> = Vec::new();
    // Token index → the ONE file it pinned, in insertion order, for binding
    // prose line ranges to their nearest path.
    let mut single_file_at: Vec<(usize, String)> = Vec::new();
    let mut candidates_examined = 0usize;

    for (index, token) in tokens.iter().enumerate() {
        if pinned.len() >= max_pins || candidates_examined >= MAX_CANDIDATE_SPANS {
            break;
        }
        let (stripped, lines) = strip_wrapping(token);
        if stripped.chars().count() < 4 {
            continue;
        }
        let has_slash = stripped.contains(['/', '\\']);
        if !has_slash && !DOTTED_BASENAME.is_match(&stripped) {
            continue;
        }
        // The span's readings (`path_readings`): a printed path's escapes
        // decoded and, when it holds any, its `\` as a separator. The span
        // names every file a reading names; the first reading is the span.
        let readings: Vec<String> = path_readings(&stripped)
            .map(|reading| normalize_span(&reading))
            .filter(|reading| !reading.is_empty())
            .collect();
        let Some(normalized) = readings.first().cloned() else {
            continue;
        };
        candidates_examined += 1;
        let resolved = resolve_readings(&readings, lower_to_original, collect_limit);
        let collected = !resolved.matches.is_empty();
        let pinnable = if collected {
            narrowing.pinnable(&normalized, resolved.matches, &mut set_aside)
        } else {
            None
        };
        let ambiguous = resolved.ambiguous || (collected && pinnable.is_none());
        if let Some(matches) = pinnable {
            consumed.insert(index);
            for path in &matches {
                if pinned.len() >= max_pins {
                    break;
                }
                if pinned_seen.insert(path.clone()) {
                    pinned.push(path.clone());
                }
            }
            record_single_file(
                index,
                &matches,
                lines,
                &pinned_seen,
                &mut single_file_at,
                &mut anchors,
            );
        } else if ambiguous
            || readings.iter().any(|reading| {
                is_clearly_path_shaped(reading)
                    || (reading.contains('/') && exists_on_disk.is_some_and(|probe| probe(reading)))
            })
        {
            consumed.insert(index);
            if unresolved.len() < MAX_UNRESOLVED {
                unresolved.push(normalized);
            }
        }
    }

    // Extensionless kebab basenames run after explicit paths, which therefore
    // own the shared pin budget.
    for (index, token) in tokens.iter().enumerate() {
        if pinned.len() >= max_pins || candidates_examined >= MAX_CANDIDATE_SPANS {
            break;
        }
        if consumed.contains(&index) {
            continue;
        }
        let (stripped, lines) = strip_wrapping(token);
        if stripped.chars().count() < 4 || !KEBAB_BASENAME.is_match(&stripped) {
            continue;
        }
        candidates_examined += 1;
        let Some(matches) = table
            .stems()
            .get(&stripped.to_lowercase())
            .and_then(|matches| narrowing.pinnable(&stripped, matches.clone(), &mut set_aside))
        else {
            continue;
        };
        consumed.insert(index);
        for path in &matches {
            if pinned.len() >= max_pins {
                break;
            }
            if pinned_seen.insert(path.clone()) {
                pinned.push(path.clone());
            }
        }
        record_single_file(
            index,
            &matches,
            lines,
            &pinned_seen,
            &mut single_file_at,
            &mut anchors,
        );
    }

    // Third pass: prose line ranges (`lines 900-1003`, `line 42`, `L88-L120`,
    // `lines 900 to 1003`) bound to the NEAREST single-file path token. Left
    // in the query the numbers match nothing and `lines` feeds FTS a word
    // every file contains; a range with no path to bind to says nothing about
    // which file, so it is left alone.
    if !single_file_at.is_empty() {
        let nearest_file = |index: usize| -> String {
            let mut best = &single_file_at[0];
            for entry in &single_file_at {
                if entry.0.abs_diff(index) < best.0.abs_diff(index) {
                    best = entry;
                }
            }
            best.1.clone()
        };
        for index in 0..tokens.len() {
            if consumed.contains(&index) {
                continue;
            }
            let token = strip_line_token_punctuation(&tokens[index]);
            let after_word = index > 0
                && !consumed.contains(&(index - 1))
                && LINE_WORD.is_match(strip_line_token_punctuation(&tokens[index - 1]));
            let after_path = index > 0 && single_file_at.iter().any(|(at, _)| *at == index - 1);
            let Some(number) = LINE_NUMBER_TOKEN.captures(token) else {
                continue;
            };
            // A bare number is a line number only in a line context; `L900` is
            // one on its own.
            if number[1].is_empty() && !after_word && !after_path {
                continue;
            }
            let mut span = line_span(&number[2], number.get(3).map(|m| m.as_str()));
            let mut used = vec![index];
            if span.is_some()
                && number.get(3).is_none()
                && index + 2 < tokens.len()
                && RANGE_CONNECTIVE.is_match(strip_line_token_punctuation(&tokens[index + 1]))
                && let Some(tail) =
                    LINE_NUMBER_TOKEN.captures(strip_line_token_punctuation(&tokens[index + 2]))
                && tail.get(3).is_none()
            {
                span = line_span(&number[2], Some(&tail[2]));
                used.extend([index + 1, index + 2]);
            }
            let Some((start, end)) = span else {
                continue;
            };
            anchors.push(QueryLineAnchor {
                file: nearest_file(index),
                start,
                end,
            });
            consumed.extend(used);
            if after_word {
                consumed.insert(index - 1);
            }
        }
    }

    if consumed.is_empty() {
        return passthrough();
    }
    let mut seen_anchor = BTreeSet::new();
    anchors.retain(|a| seen_anchor.insert((a.file.clone(), a.start, a.end)));
    QueryPathExtraction {
        stripped_query: tokens
            .into_iter()
            .enumerate()
            .filter_map(|(index, token)| (!consumed.contains(&index)).then_some(token))
            .collect::<Vec<_>>()
            .join(" "),
        pinned_files: pinned,
        unresolved_path_spans: unresolved,
        line_anchors: anchors,
        // A file another span pinned outright (the agent also wrote its full
        // path) was not set aside after all.
        set_aside_matches: set_aside
            .into_iter()
            .map(|entry| QuerySetAsideMatch {
                span: entry.span,
                files: entry
                    .files
                    .into_iter()
                    .filter(|file| !pinned_seen.contains(file))
                    .collect(),
            })
            .filter(|entry| !entry.files.is_empty())
            .collect(),
    }
}

/// Whether explore, sent `query` on its own, reads it as `file` at lines
/// `start..=end` and nothing else: it pins `file` alone, anchors exactly that
/// span to it, and leaves no word over, no unresolved span and nothing set
/// aside. A cut note names its follow-up only when this holds, so the
/// follow-up returns the lines the note says it does.
///
/// `max_pins` is what the follow-up call pins at most, the default its
/// `maxFiles` gives. Neither probe is consulted: a disk probe only names a
/// span that pins nothing, and a symbol lookup only narrows a span that
/// matches several files, so a query that reads back without them reads
/// back the same with them, and one that would need them is not used.
pub(crate) fn query_reads_back(
    query: &str,
    table: &PathTable,
    max_pins: usize,
    file: &str,
    start: usize,
    end: usize,
) -> bool {
    query_might_contain_paths(query)
        && extract_query_paths_with_probes(query, table, max_pins, None, None)
            == QueryPathExtraction {
                stripped_query: String::new(),
                pinned_files: vec![file.to_string()],
                unresolved_path_spans: Vec::new(),
                line_anchors: vec![QueryLineAnchor {
                    file: file.to_string(),
                    start,
                    end,
                }],
                set_aside_matches: Vec::new(),
            }
}

/// Narrowing a span's matches by the symbols the query names (upstream #2071).
///
/// A bare basename two directories share (`editorOptions.ts`) used to pin every
/// match, and the matches split the pinned reservation. When the query names
/// symbols, the file it means is the one defining them: the matches defining at
/// least one are kept and the rest set aside. When no match defines one, or
/// every match does, the symbols pick nothing out and the span resolves as
/// before. The same test lets a basename shared past the ambiguity budget
/// (django's `models.py`) resolve after all, to the one defining the named
/// class.
struct SymbolNarrowing<'a> {
    symbol_files: Option<SymbolFiles<'a>>,
    query: &'a str,
    indexed_paths: &'a [String],
    /// The query's precise symbol tokens, computed on first use.
    tokens: Option<Vec<String>>,
    definers_of: BTreeMap<String, BTreeSet<String>>,
}

impl SymbolNarrowing<'_> {
    /// The matches defining a named symbol, or `None` when narrowing picks
    /// nothing out.
    fn narrow(&mut self, matches: &[String]) -> Option<Vec<String>> {
        let symbol_files = self.symbol_files?;
        if matches.len() < 2 {
            return None;
        }
        let tokens = self.tokens.get_or_insert_with(|| {
            let basenames: BTreeSet<String> = self
                .indexed_paths
                .iter()
                .map(|path| {
                    path.rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(path)
                        .to_lowercase()
                })
                .collect();
            query_symbol_tokens(self.query, &basenames)
        });
        let candidates: BTreeSet<&String> = matches.iter().collect();
        let mut definers: BTreeSet<String> = BTreeSet::new();
        for token in tokens.iter() {
            let files = self
                .definers_of
                .entry(token.clone())
                .or_insert_with(|| symbol_files(token).into_iter().collect());
            definers.extend(
                files
                    .iter()
                    .filter(|file| candidates.contains(file))
                    .cloned(),
            );
        }
        if definers.is_empty() || definers.len() == candidates.len() {
            return None;
        }
        Some(
            matches
                .iter()
                .filter(|file| definers.contains(*file))
                .cloned()
                .collect(),
        )
    }

    /// The matches a span may pin, recording what it set aside; `None` when
    /// they stay over the ambiguity budget.
    fn pinnable(
        &mut self,
        span: &str,
        matches: Vec<String>,
        set_aside: &mut Vec<QuerySetAsideMatch>,
    ) -> Option<Vec<String>> {
        if let Some(narrowed) = self.narrow(&matches)
            && narrowed.len() <= MAX_MATCHES_PER_SPAN
        {
            set_aside.push(QuerySetAsideMatch {
                span: span.to_string(),
                files: matches
                    .into_iter()
                    .filter(|file| !narrowed.contains(file))
                    .collect(),
            });
            return Some(narrowed);
        }
        (matches.len() <= MAX_MATCHES_PER_SPAN).then_some(matches)
    }
}

/// The seeder's NL-stopword test: camelCase, PascalCase, snake_case, `$` and
/// qualified tokens are unmistakably code. A bare lowercase word (`options`,
/// `render`) is also English, and a file defining one proves nothing about
/// which same-named file the agent meant.
fn is_precise_symbol_token(token: &str) -> bool {
    token.contains(['.', '_', '$'])
        || token.contains("::")
        || token.starts_with(|c: char| c.is_ascii_uppercase())
        || token
            .as_bytes()
            .windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

/// The precise symbol tokens a query names, excluding the files it names
/// (`editorOptions.ts` is identifier-shaped too). Split on the same brackets
/// the seeder splits on, so `clampedInt()` still counts.
fn query_symbol_tokens(query: &str, indexed_basenames: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in query.split_whitespace() {
        for part in raw.split([',', '(', ')', '[', ']', '{', '}']) {
            let token = part
                .trim_start_matches(['\'', '"', '`', '<'])
                .trim_end_matches(['\'', '"', '`', '>', '.', ',', ';', ':', '!', '?']);
            if token.len() < 3
                || !SYMBOL_TOKEN.is_match(token)
                || !is_precise_symbol_token(token)
                || indexed_basenames.contains(&token.to_lowercase())
            {
                continue;
            }
            if !out.iter().any(|seen| seen == token) {
                out.push(token.to_string());
            }
            if out.len() >= MAX_SYMBOL_TOKENS {
                return out;
            }
        }
    }
    out
}

/// Remember a token that resolved to exactly one pinned file, and the line
/// reference it carried, if any.
fn record_single_file(
    index: usize,
    matches: &[String],
    lines: Option<(usize, usize)>,
    pinned_seen: &BTreeSet<String>,
    single_file_at: &mut Vec<(usize, String)>,
    anchors: &mut Vec<QueryLineAnchor>,
) {
    let [file] = matches else {
        return;
    };
    if !pinned_seen.contains(file) {
        return;
    }
    single_file_at.push((index, file.clone()));
    if let Some((start, end)) = lines {
        anchors.push(QueryLineAnchor {
            file: file.clone(),
            start,
            end,
        });
    }
}

/// A 1-based inclusive span, in order, or `None` for a zero, an overflow, or a
/// number no file has.
fn line_span(start: &str, end: Option<&str>) -> Option<(usize, usize)> {
    let start = start.parse::<u64>().ok()?;
    let end = match end {
        Some(end) => end.parse::<u64>().ok()?,
        None => start,
    };
    if start < 1 || end < 1 || start > MAX_LINE_NUMBER || end > MAX_LINE_NUMBER {
        return None;
    }
    let (start, end) = (start as usize, end as usize);
    Some((start.min(end), start.max(end)))
}

/// Prose punctuation a line-number token can carry: `lines 900-1003,`, `(L88)`.
fn strip_line_token_punctuation(token: &str) -> &str {
    token
        .trim_start_matches(['(', '\'', '"', '`', '['])
        .trim_end_matches([')', '\'', '"', '`', ']', '.', ',', ';', ':', '!', '?'])
}

struct SpanResolution {
    matches: Vec<String>,
    ambiguous: bool,
}

fn resolve_span(
    normalized_lower: &str,
    lower_to_original: &BTreeMap<String, String>,
    max_matches: usize,
) -> SpanResolution {
    if let Some(exact) = lower_to_original.get(normalized_lower) {
        return SpanResolution {
            matches: vec![exact.clone()],
            ambiguous: false,
        };
    }
    let segments = normalized_lower
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    let max_drop = MAX_PREFIX_DROPS.min(segments.len().saturating_sub(1));
    for drop_count in 0..=max_drop {
        let suffix = segments[drop_count..].join("/");
        if suffix.is_empty() {
            break;
        }
        let with_slash = format!("/{suffix}");
        let mut matches = Vec::new();
        for (lower, original) in lower_to_original {
            if lower == &suffix || lower.ends_with(&with_slash) {
                matches.push(original.clone());
                if matches.len() > max_matches {
                    return SpanResolution {
                        matches: Vec::new(),
                        ambiguous: true,
                    };
                }
            }
        }
        if !matches.is_empty() {
            return SpanResolution {
                matches,
                ambiguous: false,
            };
        }
    }
    SpanResolution {
        matches: Vec::new(),
        ambiguous: false,
    }
}

/// [`resolve_span`] over each reading of a span: the matches of every
/// reading, in reading order and without repeats, ambiguous when a reading
/// is. More matches together than a span may pin are left to
/// [`SymbolNarrowing::pinnable`], as one reading's are.
fn resolve_readings(
    readings: &[String],
    lower_to_original: &BTreeMap<String, String>,
    max_matches: usize,
) -> SpanResolution {
    let ambiguous = SpanResolution {
        matches: Vec::new(),
        ambiguous: true,
    };
    let mut matches: Vec<String> = Vec::new();
    for reading in readings {
        let resolved = resolve_span(&reading.to_lowercase(), lower_to_original, max_matches);
        if resolved.ambiguous {
            return ambiguous;
        }
        for path in resolved.matches {
            if !matches.contains(&path) {
                matches.push(path);
            }
        }
    }
    SpanResolution {
        matches,
        ambiguous: false,
    }
}

fn build_basename_stems(indexed_paths: &[String]) -> BTreeMap<String, Vec<String>> {
    let mut stems = BTreeMap::<String, Vec<String>>::new();
    for path in indexed_paths {
        let basename = path.rsplit(['/', '\\']).next().unwrap_or(path.as_str());
        if !basename.contains('-') {
            continue;
        }
        let stem = LAST_EXTENSION.replace(basename, "").to_lowercase();
        if stem.is_empty() {
            continue;
        }
        stems.entry(stem).or_default().push(path.clone());
    }
    stems
}

/// Strip prose punctuation around a token without eating punctuation that is
/// part of the path, then split off a trailing line reference: the file is what
/// resolves, the lines are what the agent wants from it.
fn strip_wrapping(token: &str) -> (String, Option<(usize, usize)>) {
    let mut value = token.to_string();
    while let Some(first) = value.chars().next() {
        let strip = matches!(first, '\'' | '"' | '`' | '<')
            || (first == '(' && !value.contains(')'))
            || (first == '[' && !value.contains(']'))
            || (first == '{' && !value.contains('}'));
        if !strip {
            break;
        }
        value.remove(0);
    }
    while let Some(last) = value.chars().last() {
        let strip = matches!(last, '\'' | '"' | '`' | '>' | '.' | ',' | ';' | '!' | '?')
            || (last == ')' && !value.contains('('))
            || (last == ']' && !value.contains('['))
            || (last == '}' && !value.contains('{'));
        if !strip {
            break;
        }
        value.pop();
    }
    let Some(reference) = LINE_REFERENCE.captures(&value) else {
        return (value, None);
    };
    let lines = match (reference.get(1), reference.get(3)) {
        (Some(start), _) => line_span(start.as_str(), reference.get(2).map(|m| m.as_str())),
        (None, Some(start)) => line_span(start.as_str(), reference.get(4).map(|m| m.as_str())),
        (None, None) => None,
    };
    let path_end = reference.get(0).map_or(value.len(), |m| m.start());
    value.truncate(path_end);
    (value, lines)
}

fn normalize_span(span: &str) -> String {
    let mut normalized = span.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    normalized.trim_end_matches('/').to_string()
}

fn is_clearly_path_shaped(normalized: &str) -> bool {
    let Some(slash) = normalized.rfind('/') else {
        return false;
    };
    slash > 0 && DOTTED_BASENAME.is_match(&normalized[slash + 1..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> Vec<String> {
        [
            "src/routes/m/projects/[id]/runs/[runId]/+page.svelte",
            "src/routes/m/projects/[id]/chat/[scope]/+page.svelte",
            "src/routes/m/projects/[id]/+page.svelte",
            "src/routes/(protected)/chat-window/+page.svelte",
            "src/lib/chat-manager.ts",
            "src/lib/task-runner-manager.ts",
            "src/components/training-set-page/training-set-page.tsx",
            "src/components/training-set-page/training-set-page.module.scss",
            "src/components/training-set-page/background-image-table.tsx",
            "src/x/generic-modal.tsx",
            "src/y/generic-modal.tsx",
            "scripts/pre-commit",
            "src/a/user-profile.tsx",
            "src/b/user-profile.tsx",
            "src/c/user-profile.tsx",
            "src/d/user-profile.tsx",
        ]
        .into_iter()
        .map(str::to_string)
        .collect()
    }

    #[test]
    fn gate_distinguishes_paths_from_plain_prose_and_flags() {
        assert!(query_might_contain_paths("see src/lib/chat-manager.ts"));
        assert!(query_might_contain_paths("see background-image-table"));
        assert!(!query_might_contain_paths("how does scroll pinning work"));
        assert!(!query_might_contain_paths("use --no-cache"));
    }

    #[test]
    fn resolves_bracketed_absolute_windows_and_line_referenced_paths() {
        let paths = index();
        let bracketed = extract_query_paths(
            "scroll in src/routes/m/projects/[id]/runs/[runId]/+page.svelte atBottom",
            &paths,
            8,
        );
        assert_eq!(
            bracketed.pinned_files,
            vec!["src/routes/m/projects/[id]/runs/[runId]/+page.svelte"]
        );
        assert_eq!(bracketed.stripped_query, "scroll in atBottom");

        let absolute =
            extract_query_paths(r#"fix C:\dev\repo\src\lib\chat-manager.ts:243"#, &paths, 8);
        assert_eq!(absolute.pinned_files, vec!["src/lib/chat-manager.ts"]);

        let hash = extract_query_paths("see src/lib/task-runner-manager.ts#L88-L120", &paths, 8);
        assert_eq!(hash.pinned_files, vec!["src/lib/task-runner-manager.ts"]);

        let eight_prefixes =
            extract_query_paths("see /a/b/c/d/e/f/g/h/src/lib/chat-manager.ts", &paths, 8);
        assert_eq!(
            eight_prefixes.pinned_files,
            vec!["src/lib/chat-manager.ts"],
            "exactly eight discarded prefix segments must stay within the bound"
        );

        let nine_prefixes =
            extract_query_paths("see /a/b/c/d/e/f/g/h/i/src/lib/chat-manager.ts", &paths, 8);
        assert!(nine_prefixes.pinned_files.is_empty());
        assert_eq!(
            nine_prefixes.unresolved_path_spans,
            vec!["/a/b/c/d/e/f/g/h/i/src/lib/chat-manager.ts"]
        );
    }

    #[test]
    fn reports_only_unambiguous_path_misses() {
        let paths = index();
        let ambiguous = extract_query_paths("why all +page.svelte files flash", &paths, 8);
        assert_eq!(ambiguous.unresolved_path_spans, vec!["+page.svelte"]);
        assert_eq!(ambiguous.stripped_query, "why all files flash");

        let missing = extract_query_paths(
            "crash in src/routes/gone/missing-page.svelte on load",
            &paths,
            8,
        );
        assert_eq!(
            missing.unresolved_path_spans,
            vec!["src/routes/gone/missing-page.svelte"]
        );
        assert_eq!(missing.stripped_query, "crash in on load");

        let prose = "does gen_server:call/2 block and/or timeout";
        assert_eq!(extract_query_paths(prose, &paths, 8).stripped_query, prose);
    }

    #[test]
    fn kebab_basenames_are_bounded_and_explicit_paths_win() {
        let paths = index();
        let one = extract_query_paths("background-image-table Source", &paths, 8);
        assert_eq!(
            one.pinned_files,
            vec!["src/components/training-set-page/background-image-table.tsx"]
        );
        assert_eq!(one.stripped_query, "Source");

        let shared = extract_query_paths("generic-modal close", &paths, 8);
        assert_eq!(
            shared.pinned_files,
            vec!["src/x/generic-modal.tsx", "src/y/generic-modal.tsx"]
        );

        let hot = "refactor user-profile rendering";
        assert_eq!(extract_query_paths(hot, &paths, 8).stripped_query, hot);

        let capped = extract_query_paths(
            "background-image-table then src/lib/chat-manager.ts",
            &paths,
            1,
        );
        assert_eq!(capped.pinned_files, vec!["src/lib/chat-manager.ts"]);
        assert_eq!(capped.stripped_query, "background-image-table then");
    }

    #[test]
    fn dotless_unindexed_file_is_reported_only_when_the_safe_probe_confirms_it() {
        let seen = std::cell::RefCell::new(Vec::new());
        let exists = |path: &str| {
            seen.borrow_mut().push(path.to_string());
            path == "scripts/deploy"
        };
        let out = extract_query_paths_with_file_probe(
            "why does scripts/deploy fail on release",
            &index(),
            8,
            &exists,
        );
        assert!(out.pinned_files.is_empty());
        assert_eq!(out.unresolved_path_spans, vec!["scripts/deploy"]);
        assert_eq!(out.stripped_query, "why does fail on release");
        assert!(seen.borrow().iter().any(|path| path == "scripts/deploy"));

        let prose = extract_query_paths_with_file_probe(
            "does gen_server:call/2 block and/or timeout",
            &index(),
            8,
            &exists,
        );
        assert!(prose.unresolved_path_spans.is_empty());
        assert_eq!(
            prose.stripped_query,
            "does gen_server:call/2 block and/or timeout"
        );
        assert!(seen.borrow().iter().any(|path| path == "and/or"));
    }

    #[test]
    fn indexed_dotless_path_wins_without_consulting_the_file_probe() {
        let exists = |_path: &str| panic!("indexed path must not reach filesystem probe");
        let out = extract_query_paths_with_file_probe(
            "what does scripts/pre-commit run",
            &index(),
            8,
            &exists,
        );
        assert_eq!(out.pinned_files, vec!["scripts/pre-commit"]);
        assert!(out.unresolved_path_spans.is_empty());
    }

    fn anchor(file: &str, start: usize, end: usize) -> QueryLineAnchor {
        QueryLineAnchor {
            file: file.to_string(),
            start,
            end,
        }
    }

    const CHAT: &str = "src/lib/chat-manager.ts";

    #[test]
    fn keeps_a_line_suffix_as_an_anchor_on_the_pinned_file() {
        let paths = index();
        let anchors = |query: &str| extract_query_paths(query, &paths, 8).line_anchors;
        assert_eq!(
            anchors(&format!("body of {CHAT}:776")),
            vec![anchor(CHAT, 776, 776)]
        );
        assert_eq!(
            anchors(&format!("see {CHAT}:12-40")),
            vec![anchor(CHAT, 12, 40)]
        );
        assert_eq!(
            anchors("regression at src/lib/task-runner-manager.ts#L88-L120"),
            vec![anchor("src/lib/task-runner-manager.ts", 88, 120)]
        );
    }

    #[test]
    fn binds_a_prose_line_range_to_the_adjacent_path_and_strips_it() {
        let paths = index();
        let out = extract_query_paths(&format!("{CHAT} lines 900-1003 flushQueue tail"), &paths, 8);
        assert_eq!(out.line_anchors, vec![anchor(CHAT, 900, 1003)]);
        // `lines` would feed FTS a word every file holds; the numbers match nothing.
        assert_eq!(out.stripped_query, "flushQueue tail");
    }

    #[test]
    fn accepts_the_other_line_range_spellings() {
        let paths = index();
        let anchors = |query: &str| extract_query_paths(query, &paths, 8).line_anchors;
        for query in [
            format!("lines 900 to 1003 of {CHAT}"),
            format!("L900-L1003 in {CHAT}"),
            format!("{CHAT} 900-1003"),
            format!("{CHAT} (lines 1003-900)"),
            format!("{CHAT} lines 900\u{2013}1003"),
            format!("{CHAT} lines 900..1003"),
            format!("{CHAT} lines 900 through 1003"),
            format!("{CHAT} lines 900 thru L1003."),
        ] {
            assert_eq!(anchors(&query), vec![anchor(CHAT, 900, 1003)], "{query}");
        }
        assert_eq!(
            anchors(&format!("{CHAT} line 42")),
            vec![anchor(CHAT, 42, 42)]
        );
    }

    #[test]
    fn binds_each_range_to_its_nearest_path() {
        let paths = index();
        let out = extract_query_paths(
            &format!("{CHAT} lines 10-20 and src/lib/task-runner-manager.ts lines 30-40"),
            &paths,
            8,
        );
        assert_eq!(
            out.line_anchors,
            vec![
                anchor(CHAT, 10, 20),
                anchor("src/lib/task-runner-manager.ts", 30, 40)
            ]
        );
        assert_eq!(out.stripped_query, "and");
    }

    #[test]
    fn leaves_line_numbers_alone_without_one_resolved_file() {
        let paths = index();
        let no_path = extract_query_paths("flushQueue lines 900-1003", &paths, 8);
        assert!(no_path.line_anchors.is_empty());
        assert_eq!(no_path.stripped_query, "flushQueue lines 900-1003");
        // A bare number with no line context is not a line number either.
        let prose = extract_query_paths(&format!("{CHAT} retries 3 times"), &paths, 8);
        assert!(prose.line_anchors.is_empty());
        assert_eq!(prose.stripped_query, "retries 3 times");
        // `generic-modal.tsx` pins two files; a line number means nothing across both.
        let two_files = extract_query_paths("generic-modal.tsx:40", &paths, 8);
        assert_eq!(two_files.pinned_files.len(), 2);
        assert!(two_files.line_anchors.is_empty());
    }

    #[test]
    fn rejects_line_numbers_no_file_has_and_dedupes_repeats() {
        let paths = index();
        let anchors = |query: &str| extract_query_paths(query, &paths, 8).line_anchors;
        assert!(anchors(&format!("{CHAT}:0")).is_empty());
        assert!(anchors(&format!("{CHAT} line 1000001")).is_empty());
        assert!(anchors(&format!("{CHAT} line 99999999999999999999999")).is_empty());
        assert_eq!(
            anchors(&format!("{CHAT}:7 and {CHAT} line 7")),
            vec![anchor(CHAT, 7, 7)]
        );
    }

    const REGISTRY: &str = "src/editor/config/editorOptions.ts";
    const HELPER: &str = "src/workbench/editor/editorOptions.ts";

    fn shared_index() -> Vec<String> {
        let mut paths = index();
        paths.extend([REGISTRY.to_string(), HELPER.to_string()]);
        paths
    }

    /// Path extraction with a `symbol_files` lookup over `defs`, recording every
    /// symbol it is asked about.
    fn narrowed(query: &str, defs: &[(&str, &[&str])]) -> (QueryPathExtraction, Vec<String>) {
        let asked = std::cell::RefCell::new(Vec::new());
        let lookup = |symbol: &str| -> Vec<String> {
            asked.borrow_mut().push(symbol.to_string());
            defs.iter()
                .find(|(name, _)| *name == symbol)
                .map(|(_, files)| files.iter().map(|f| f.to_string()).collect())
                .unwrap_or_default()
        };
        let out = extract_query_paths_with_probes(
            query,
            &PathTable::new(shared_index()),
            8,
            None,
            Some(&lookup),
        );
        (out, asked.into_inner())
    }

    fn set_aside(span: &str, files: &[&str]) -> QuerySetAsideMatch {
        QuerySetAsideMatch {
            span: span.to_string(),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    #[test]
    fn pins_only_the_match_defining_a_named_symbol_and_reports_the_rest() {
        let (out, asked) = narrowed(
            "editorOptions.ts clampedInt cursorStyleToString",
            &[
                ("clampedInt", &[REGISTRY]),
                ("cursorStyleToString", &[REGISTRY]),
            ],
        );
        assert_eq!(out.pinned_files, vec![REGISTRY]);
        assert_eq!(
            out.set_aside_matches,
            vec![set_aside("editorOptions.ts", &[HELPER])]
        );
        assert_eq!(out.stripped_query, "clampedInt cursorStyleToString");
        // The span itself is a file name, not a symbol to look up.
        assert_eq!(asked, vec!["clampedInt", "cursorStyleToString"]);
    }

    #[test]
    fn narrows_a_shared_kebab_stem_the_same_way() {
        let (out, _) = narrowed(
            "generic-modal GenericModalFooter",
            &[("GenericModalFooter", &["src/y/generic-modal.tsx"])],
        );
        assert_eq!(out.pinned_files, vec!["src/y/generic-modal.tsx"]);
        assert_eq!(
            out.set_aside_matches,
            vec![set_aside("generic-modal", &["src/x/generic-modal.tsx"])]
        );
    }

    #[test]
    fn pins_every_match_when_no_match_or_every_match_defines_a_named_symbol() {
        let (none, asked) = narrowed(
            "editorOptions.ts clampedInt",
            &[("clampedInt", &["src/lib/chat-manager.ts"])],
        );
        assert_eq!(none.pinned_files, vec![REGISTRY, HELPER]);
        assert!(none.set_aside_matches.is_empty());
        // Consulted and found nothing — not skipped.
        assert_eq!(asked, vec!["clampedInt"]);

        let (both, _) = narrowed(
            "editorOptions.ts EditorOptions",
            &[("EditorOptions", &[HELPER, REGISTRY])],
        );
        assert_eq!(both.pinned_files, vec![REGISTRY, HELPER]);
        assert!(both.set_aside_matches.is_empty());
    }

    #[test]
    fn a_bare_english_word_does_not_pick_a_file() {
        // `options` and `close` are words as much as names: a file defining one
        // says nothing about which same-named file the agent meant.
        let defs: &[(&str, &[&str])] = &[
            ("options", &[HELPER]),
            ("close", &["src/x/generic-modal.tsx"]),
        ];
        let (words, asked) = narrowed("editorOptions.ts options", defs);
        assert_eq!(words.pinned_files, vec![REGISTRY, HELPER]);
        assert!(asked.is_empty());
        let (kebab, asked) = narrowed("generic-modal close behavior", defs);
        assert_eq!(
            kebab.pinned_files,
            vec!["src/x/generic-modal.tsx", "src/y/generic-modal.tsx"]
        );
        assert!(asked.is_empty());
    }

    #[test]
    fn looks_a_qualified_token_up_as_written_and_reads_a_call_as_its_name() {
        let (out, asked) = narrowed(
            "editorOptions.ts EditorIntOption.clampedInt `cursorStyleFromString()`",
            &[
                ("EditorIntOption.clampedInt", &[REGISTRY]),
                ("cursorStyleFromString", &[REGISTRY]),
            ],
        );
        assert_eq!(out.pinned_files, vec![REGISTRY]);
        assert_eq!(
            asked,
            vec!["EditorIntOption.clampedInt", "cursorStyleFromString"]
        );
    }

    #[test]
    fn resolves_a_basename_shared_past_the_ambiguity_budget_when_it_narrows() {
        let (out, _) = narrowed(
            "user-profile UserProfileCard",
            &[("UserProfileCard", &["src/c/user-profile.tsx"])],
        );
        assert_eq!(out.pinned_files, vec!["src/c/user-profile.tsx"]);
        assert_eq!(
            out.set_aside_matches,
            vec![set_aside(
                "user-profile",
                &[
                    "src/a/user-profile.tsx",
                    "src/b/user-profile.tsx",
                    "src/d/user-profile.tsx"
                ]
            )]
        );

        let (dotted, _) = narrowed(
            "+page.svelte ChatScroller",
            &[(
                "ChatScroller",
                &["src/routes/(protected)/chat-window/+page.svelte"],
            )],
        );
        assert_eq!(
            dotted.pinned_files,
            vec!["src/routes/(protected)/chat-window/+page.svelte"]
        );
        assert!(dotted.unresolved_path_spans.is_empty());
    }

    #[test]
    fn keeps_an_over_budget_span_ambiguous_when_the_symbols_do_not_narrow_it() {
        let defs: &[(&str, &[&str])] = &[(
            "PageHeader",
            &[
                "src/routes/m/projects/[id]/runs/[runId]/+page.svelte",
                "src/routes/m/projects/[id]/chat/[scope]/+page.svelte",
                "src/routes/m/projects/[id]/+page.svelte",
                "src/routes/(protected)/chat-window/+page.svelte",
            ],
        )];
        let (out, _) = narrowed("why do all +page.svelte PageHeader files flash", defs);
        assert!(out.pinned_files.is_empty());
        assert_eq!(out.unresolved_path_spans, vec!["+page.svelte"]);
        assert!(out.set_aside_matches.is_empty());

        let (kebab, _) = narrowed("refactor the user-profile rendering", defs);
        assert!(kebab.pinned_files.is_empty());
        assert_eq!(kebab.stripped_query, "refactor the user-profile rendering");
    }

    #[test]
    fn binds_a_line_anchor_once_the_span_narrows_to_one_file() {
        let (out, _) = narrowed(
            "editorOptions.ts:1291 clampedInt",
            &[("clampedInt", &[REGISTRY])],
        );
        assert_eq!(out.pinned_files, vec![REGISTRY]);
        assert_eq!(out.line_anchors, vec![anchor(REGISTRY, 1291, 1291)]);
    }

    #[test]
    fn does_not_report_a_file_the_query_also_names_by_its_full_path() {
        let (out, _) = narrowed(
            &format!("editorOptions.ts clampedInt {HELPER}"),
            &[("clampedInt", &[REGISTRY])],
        );
        assert_eq!(out.pinned_files, vec![REGISTRY, HELPER]);
        assert!(out.set_aside_matches.is_empty());
    }

    #[test]
    fn never_looks_anything_up_for_a_span_that_matches_one_file() {
        let (out, asked) = narrowed(
            "chat-manager.ts ChatManager",
            &[("ChatManager", &["src/lib/chat-manager.ts"])],
        );
        assert_eq!(out.pinned_files, vec!["src/lib/chat-manager.ts"]);
        assert!(asked.is_empty());
    }

    /// `src/a\u{000A}b.ts` is how text output prints `src/a<LF>b.ts`; with
    /// its `\` read as a separator it names `src/a/u{000A}b.ts`.
    const PRINTED: &str = "src/a\\u{000A}b.ts";
    const REAL: &str = "src/a\nb.ts";
    const OTHER: &str = "src/a/u{000A}b.ts";

    fn paths(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    #[test]
    fn a_printed_path_pins_each_file_its_readings_name() {
        let query = format!("{PRINTED}:1-3 alpha");
        let alone = extract_query_paths(&query, &paths(&[REAL, "src/c.ts"]), 8);
        assert_eq!(alone.pinned_files, [REAL]);
        assert_eq!(alone.line_anchors, [anchor(REAL, 1, 3)]);
        assert_eq!(alone.stripped_query, "alpha");
        let separated = extract_query_paths(&query, &paths(&[OTHER]), 8);
        assert_eq!(separated.pinned_files, [OTHER]);
        let both = extract_query_paths(&query, &paths(&[OTHER, REAL]), 8);
        assert_eq!(both.pinned_files, [REAL, OTHER]);
        assert!(both.line_anchors.is_empty(), "{:?}", both.line_anchors);
        // A printed path that names no file stays a span, its escapes read.
        let nowhere = extract_query_paths("see src/zz\\u{000A}q.ts", &paths(&[REAL]), 8);
        assert!(nowhere.pinned_files.is_empty());
        assert_eq!(nowhere.unresolved_path_spans, ["src/zz\nq.ts"]);
    }

    #[test]
    fn a_printed_path_is_ambiguous_when_its_readings_together_are() {
        // The separator reading of the basename ends four paths.
        let printed = "a\\u{000A}b.ts";
        let mut index = paths(&[REAL]);
        index.extend(["w", "x", "y", "z"].map(|dir| format!("{dir}/a/u{{000A}}b.ts")));
        let over = extract_query_paths(printed, &index, 8);
        assert!(over.pinned_files.is_empty(), "{:?}", over.pinned_files);
        assert_eq!(over.unresolved_path_spans, ["a\nb.ts"]);
        // Two files each reading, four together: past the budget of three.
        let index = paths(&[
            "p/a\nb.ts",
            "q/a\nb.ts",
            "w/a/u{000A}b.ts",
            "x/a/u{000A}b.ts",
        ]);
        let together = extract_query_paths(printed, &index, 8);
        assert!(
            together.pinned_files.is_empty(),
            "{:?}",
            together.pinned_files
        );
        let index = paths(&["p/a\nb.ts", "w/a/u{000A}b.ts", "x/a/u{000A}b.ts"]);
        let within = extract_query_paths(printed, &index, 8);
        let expected = ["p/a\nb.ts", "w/a/u{000A}b.ts", "x/a/u{000A}b.ts"];
        assert_eq!(within.pinned_files, expected);
    }

    /// Whether the follow-up a cut note on lines `start..=end` of `path`
    /// names, the path as text output writes it, reads back against
    /// `indexed`.
    fn reads_back(indexed: &[&str], path: &str, start: usize, end: usize) -> bool {
        let query = format!(
            "{}:{start}-{end}",
            codegraph_core::display::escape_name(path)
        );
        query_reads_back(&query, &PathTable::new(paths(indexed)), 8, path, start, end)
    }

    #[test]
    fn a_follow_up_reads_back_only_as_its_one_file_and_span() {
        assert!(reads_back(&["src/a.ts"], "src/a.ts", 5, 9));
        assert!(reads_back(&["src/a.ts", "lib/a.ts"], "src/a.ts", 5, 9));
        // Spelled alike but for case: the later path answers both spellings.
        assert!(!reads_back(&["src/A.ts", "src/a.ts"], "src/A.ts", 5, 9));
        assert!(reads_back(&["src/A.ts", "src/a.ts"], "src/a.ts", 5, 9));
        // No query word under four characters is read as a path.
        assert!(!reads_back(&["a.c"], "a.c", 5, 9));
        assert!(reads_back(&["ab.c"], "ab.c", 5, 9));
        // An opening quote is stripped and the rest matched as a suffix.
        assert!(reads_back(&["'q/a.ts"], "'q/a.ts", 5, 9));
        assert!(!reads_back(&["'q/a.ts", "src/a.ts"], "'q/a.ts", 5, 9));
        // Whitespace text output escapes reads back; the rest splits the
        // query, and a word left over is searched too.
        assert!(reads_back(&["src/a\tb.ts"], "src/a\tb.ts", 5, 9));
        assert!(reads_back(
            &["src/a\u{2028}b.ts"],
            "src/a\u{2028}b.ts",
            5,
            9
        ));
        for path in [
            "src/a b.ts",
            "src/a\u{00A0}b.ts",
            "src/a\u{3000}b.ts",
            "my dir/a.ts",
        ] {
            assert!(!reads_back(&[path], path, 5, 9), "{path:?}");
        }
        // A line number past any file's is no line reference.
        assert!(!reads_back(&["src/a.ts"], "src/a.ts", 5, 1_000_001));
        // A root file with neither a dot nor a kebab name is no path; a
        // kebab one reads back through its stem.
        assert!(!reads_back(&["Makefile"], "Makefile", 5, 9));
        assert!(reads_back(&["pre-commit"], "pre-commit", 5, 9));
    }
}
