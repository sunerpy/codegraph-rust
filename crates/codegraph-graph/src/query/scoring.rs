use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use codegraph_core::types::NodeKind;
use regex::Regex;

pub fn normalize_name_token(raw: &str) -> String {
    raw.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// A Han, Hiragana, Katakana or Hangul character: scripts that write a word
/// in one or two characters and put no space between words. By script
/// extension, so the marks they share, like Japanese's prolonged sound mark
/// `ー` and the iteration mark `々`, count with the word they sit in
/// (upstream `CJK_CHAR`, `src/search/query-utils.ts` @ `461a5d87`).
static CJK_CHAR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"[\p{Script_Extensions=Han}\p{Script_Extensions=Hiragana}\p{Script_Extensions=Katakana}\p{Script_Extensions=Hangul}]",
    )
    .expect("CJK character class")
});
static LETTER_OR_DIGIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}]").expect("letter or digit class"));
static COMBINING_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\p{M}").expect("combining mark class"));
/// A name in any script, plain or joined by `.` or `::` (upstream
/// `isQueryNameToken`'s pattern).
static QUERY_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{L}\p{Nl}_$][\p{L}\p{N}\p{M}_$]*(?:(?:::|\.)[\p{L}\p{N}\p{M}_$]+)*$")
        .expect("query name pattern")
});
static WORD_RUN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{N}\p{M}]+").expect("word run pattern"));

fn char_is(class: &Regex, c: char) -> bool {
    class.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Does `text` hold a Han, kana or Hangul character?
pub fn has_cjk(text: &str) -> bool {
    CJK_CHAR.is_match(text)
}

/// `text` cut where a Han, kana or Hangul letter meets a letter or digit of
/// another script: `NavMeshAgent类型` → `NavMeshAgent`, `类型` (upstream
/// `splitAtCjkSwitches`, #1262). Chinese and Japanese put no space between
/// a name and the words around it, so the script switch is the only
/// boundary such a query has. Any other character, like `.`, `::` or `_`,
/// ends a run without a cut, so `寻路服务.计算路径` stays whole. Text without
/// Han, kana or Hangul comes back as it is.
pub fn split_at_cjk_switches(text: &str) -> Vec<&str> {
    if !has_cjk(text) {
        return vec![text];
    }
    let mut parts = Vec::new();
    let mut start = 0;
    let mut prev_cjk: Option<bool> = None;
    for (at, c) in text.char_indices() {
        if char_is(&LETTER_OR_DIGIT, c) {
            let cjk = char_is(&CJK_CHAR, c);
            if prev_cjk.is_some_and(|prev| prev != cjk) {
                parts.push(&text[start..at]);
                start = at;
            }
            prev_cjk = Some(cjk);
        } else if !char_is(&COMBINING_MARK, c) {
            prev_cjk = None;
        }
    }
    parts.push(&text[start..]);
    parts.retain(|part| !part.is_empty());
    parts
}

/// Is `word` long enough to search for? Two characters in Han, kana or
/// Hangul, where one or two make a word (`入口`, `寻路`, `로그`); three
/// UTF-16 code units in any other script, so short words like English `is`
/// or Russian `на` stay out (upstream `meetsQueryWordFloor`).
pub fn meets_query_word_floor(word: &str) -> bool {
    if has_cjk(word) {
        word.chars().count() >= 2
    } else {
        word.encode_utf16().count() >= 3
    }
}

/// Is `token` written like a name, in any script: `Session.request`,
/// `pkg::run`, `로그인`, `寻路服务`, `寻路服务.计算路径`, `état` (upstream
/// `isQueryNameToken`, #516, #1262)? It meets the word floor, so two
/// characters do in Han, kana or Hangul and three elsewhere. An ASCII token
/// reads as the ASCII-only test it replaces read it.
pub fn is_query_name_token(token: &str) -> bool {
    meets_query_word_floor(token) && QUERY_NAME.is_match(token)
}

/// `text` with every word that has a non-ASCII letter but no Han, kana or
/// Hangul blanked to spaces, for the patterns that only know ASCII letters:
/// their `\b` reads `é` as a gap, so `état` gave `tat`. Such words are taken
/// whole elsewhere. Han, kana and Hangul stay, as no ASCII pattern matches
/// inside them and their edge rightly ends the ASCII name beside them
/// (`NavMeshAgent类型`; upstream `blankNonAsciiWords`).
pub fn blank_non_ascii_words(text: &str) -> Cow<'_, str> {
    if text.is_ascii() {
        return Cow::Borrowed(text);
    }
    WORD_RUN.replace_all(text, |run: &regex::Captures<'_>| {
        split_at_cjk_switches(&run[0])
            .into_iter()
            .map(|part| {
                if !part.is_ascii() && !has_cjk(part) {
                    " ".repeat(part.encode_utf16().count())
                } else {
                    part.to_string()
                }
            })
            .collect::<String>()
    })
}

/// Minimum length for a scoring token (#1372).
///
/// An ASCII word shorter than three characters carries no retrieval signal
/// ("of", "is", "at"), which is why the floor exists. An unsegmented script
/// packs a whole word into two characters — `模块` IS "module" — so a token
/// holding any non-ASCII character is admitted at two. ASCII tokens keep the
/// original three-character floor byte-for-byte.
fn meets_min_token_len(token: &str) -> bool {
    let len = token.chars().count();
    if len >= 3 {
        return true;
    }
    len >= 2 && !token.is_ascii()
}

pub const STOP_WORDS: &[&str] = &[
    "the",
    "a",
    "an",
    "and",
    "or",
    "but",
    "in",
    "on",
    "at",
    "to",
    "for",
    "of",
    "with",
    "by",
    "from",
    "is",
    "it",
    "that",
    "this",
    "are",
    "was",
    "be",
    "has",
    "had",
    "have",
    "do",
    "does",
    "did",
    "will",
    "would",
    "could",
    "should",
    "may",
    "might",
    "can",
    "shall",
    "not",
    "no",
    "all",
    "each",
    "every",
    "how",
    "what",
    "where",
    "when",
    "who",
    "which",
    "why",
    "i",
    "me",
    "my",
    "we",
    "our",
    "you",
    "your",
    "he",
    "she",
    "they",
    "show",
    "give",
    "tell",
    "been",
    "done",
    "made",
    "used",
    "using",
    "work",
    "works",
    "found",
    "also",
    "into",
    "then",
    "than",
    "just",
    "more",
    "some",
    "such",
    "over",
    "only",
    "out",
    "its",
    "so",
    "up",
    "as",
    "if",
    "look",
    "need",
    "needs",
    "want",
    "happen",
    "happens",
    "affect",
    "affected",
    "break",
    "breaks",
    "failing",
    "implemented",
    "implement",
    "code",
    "file",
    "files",
    "function",
    "method",
    "class",
    "type",
    "fix",
    "bug",
    "called",
];

fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.contains(&word)
}

pub fn get_stem_variants(term: &str) -> Vec<String> {
    let mut variants: Vec<String> = Vec::new();
    let push = |variants: &mut Vec<String>, value: String| {
        if !variants.contains(&value) {
            variants.push(value);
        }
    };
    let t = term.to_lowercase();
    let chars: Vec<char> = t.chars().collect();
    let len = chars.len();
    let slice = |from: usize, to: usize| -> String { chars[from..to].iter().collect() };

    if t.ends_with("ing") && len > 5 {
        let base = slice(0, len - 3);
        push(&mut variants, base.clone());
        push(&mut variants, format!("{base}e"));
        let base_chars: Vec<char> = base.chars().collect();
        if base_chars.len() >= 2
            && base_chars[base_chars.len() - 1] == base_chars[base_chars.len() - 2]
        {
            push(
                &mut variants,
                base_chars[..base_chars.len() - 1].iter().collect(),
            );
        }
    }

    if (t.ends_with("tion") || t.ends_with("sion")) && len > 5 {
        push(&mut variants, slice(0, len - 3));
    }

    if t.ends_with("ment") && len > 6 {
        push(&mut variants, slice(0, len - 4));
    }

    if t.ends_with("ies") && len > 4 {
        push(&mut variants, format!("{}y", slice(0, len - 3)));
    } else if t.ends_with("es") && len > 4 {
        push(&mut variants, slice(0, len - 2));
    } else if t.ends_with('s') && !t.ends_with("ss") && len > 4 {
        push(&mut variants, slice(0, len - 1));
    }

    if t.ends_with("ed") && !t.ends_with("eed") && len > 4 {
        push(&mut variants, slice(0, len - 1));
        push(&mut variants, slice(0, len - 2));
        if t.ends_with("ied") && len > 5 {
            push(&mut variants, format!("{}y", slice(0, len - 3)));
        }
    }

    if t.ends_with("er") && len > 4 {
        let base = slice(0, len - 2);
        push(&mut variants, base.clone());
        push(&mut variants, format!("{base}e"));
        let base_chars: Vec<char> = base.chars().collect();
        if base_chars.len() >= 2
            && base_chars[base_chars.len() - 1] == base_chars[base_chars.len() - 2]
        {
            push(
                &mut variants,
                base_chars[..base_chars.len() - 1].iter().collect(),
            );
        }
    }

    variants
        .into_iter()
        .filter(|v| v.chars().count() >= 3 && v != &t)
        .collect()
}

fn insert_camel_boundaries(query: &str) -> String {
    let chars: Vec<char> = query.chars().collect();
    let mut out = String::new();
    for i in 0..chars.len() {
        let c = chars[i];
        if i > 0 {
            let prev = chars[i - 1];
            let lower_to_upper = prev.is_ascii_lowercase() && c.is_ascii_uppercase();
            let acronym_boundary = prev.is_ascii_uppercase()
                && c.is_ascii_uppercase()
                && i + 1 < chars.len()
                && chars[i + 1].is_ascii_lowercase();
            if lower_to_upper || acronym_boundary {
                out.push(' ');
            }
        }
        out.push(c);
    }
    out
}

fn find_compound_identifiers(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    let n = chars.len();
    let is_word = |c: char| c.is_ascii_alphanumeric();
    let mut results = Vec::new();
    let mut i = 0usize;
    while i < n {
        let at_boundary = i == 0 || !is_word(chars[i - 1]);
        if at_boundary && chars[i].is_ascii_alphabetic() {
            let start = i;
            let mut j = i;
            while j < n && is_word(chars[j]) {
                j += 1;
            }
            let ends_at_boundary = j >= n || !is_word(chars[j]);
            if ends_at_boundary {
                let word: String = chars[start..j].iter().collect();
                if is_compound_word(&word) && word.chars().count() >= 3 {
                    results.push(word.to_lowercase());
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    results
}

fn is_compound_word(word: &str) -> bool {
    let wc: Vec<char> = word.chars().collect();
    let n = wc.len();
    if n == 0 || !wc[0].is_ascii_alphabetic() {
        return false;
    }
    if wc[0].is_ascii_lowercase() {
        let mut k = 1usize;
        while k < n {
            if wc[k].is_ascii_uppercase() {
                let mut m = k + 1;
                let mut count = 0usize;
                while m < n && wc[m].is_ascii_lowercase() {
                    m += 1;
                    count += 1;
                }
                if count >= 1 {
                    return true;
                }
                k = m;
            } else {
                k += 1;
            }
        }
        false
    } else {
        let mut idx = 1usize;
        while idx < n && wc[idx].is_ascii_lowercase() {
            idx += 1;
        }
        if idx == 1 {
            return false;
        }
        idx < n && wc[idx].is_ascii_uppercase()
    }
}

fn find_snake_identifiers(query: &str) -> Vec<String> {
    let chars: Vec<char> = query.chars().collect();
    let n = chars.len();
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut results = Vec::new();
    let mut i = 0usize;
    while i < n {
        let at_boundary = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        if at_boundary && chars[i].is_ascii_alphabetic() {
            let start = i;
            let mut j = i;
            while j < n && is_word(chars[j]) {
                j += 1;
            }
            let word: String = chars[start..j].iter().collect();
            let wc: Vec<char> = word.chars().collect();
            if wc.contains(&'_')
                && wc[0] != '_'
                && wc[wc.len() - 1] != '_'
                && word.chars().count() >= 3
            {
                results.push(word.to_lowercase());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    results
}

pub fn extract_search_terms(query: &str, include_stems: bool) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let add = |tokens: &mut Vec<String>, seen: &mut HashSet<String>, value: String| {
        if seen.insert(value.clone()) {
            tokens.push(value);
        }
    };

    for compound in find_compound_identifiers(query) {
        add(&mut tokens, &mut seen, compound);
    }
    for snake in find_snake_identifiers(query) {
        add(&mut tokens, &mut seen, snake);
    }

    let camel_split = insert_camel_boundaries(query);
    let normalised: String = camel_split
        .chars()
        .map(|c| if c == '_' || c == '.' { ' ' } else { c })
        .collect();

    for word in normalised.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let lower = word.to_lowercase();
        if !meets_min_token_len(&lower) {
            continue;
        }
        if is_stop_word(&lower) {
            continue;
        }
        add(&mut tokens, &mut seen, lower);
    }

    if include_stems {
        let mut stems: Vec<String> = Vec::new();
        let mut stem_seen: HashSet<String> = HashSet::new();
        for token in &tokens {
            for variant in get_stem_variants(token) {
                if !seen.contains(&variant)
                    && !is_stop_word(&variant)
                    && stem_seen.insert(variant.clone())
                {
                    stems.push(variant);
                }
            }
        }
        for stem in stems {
            add(&mut tokens, &mut seen, stem);
        }
    }

    tokens
}

fn basename(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

fn dirname(path: &str) -> String {
    let normalized = path.trim_end_matches(['/', '\\']);
    match normalized.rfind(['/', '\\']) {
        Some(idx) => {
            if idx == 0 {
                "/".to_string()
            } else {
                normalized[..idx].to_string()
            }
        }
        None => ".".to_string(),
    }
}

pub fn score_path_relevance(
    file_path: &str,
    query: &str,
    project_name_tokens: &HashSet<String>,
    is_deprioritized: bool,
) -> f64 {
    let path_lower = file_path.to_lowercase();
    let file_name = basename(file_path).to_lowercase();
    let dir_name = dirname(file_path).to_lowercase();
    let mut score = 0.0f64;

    let all_words: Vec<&str> = query.split_whitespace().filter(|w| !w.is_empty()).collect();
    if all_words.is_empty() {
        return 0.0;
    }

    let filtered: Vec<&str> = if !project_name_tokens.is_empty() {
        all_words
            .iter()
            .copied()
            .filter(|w| !project_name_tokens.contains(&normalize_name_token(w)))
            .collect()
    } else {
        all_words.clone()
    };
    let scored = if filtered.is_empty() {
        all_words
    } else {
        filtered
    };

    for word in scored {
        let subtokens = extract_search_terms(word, false);
        if subtokens.is_empty() {
            continue;
        }
        if subtokens.iter().any(|t| file_name.contains(t.as_str())) {
            score += 10.0;
        }
        if subtokens.iter().any(|t| dir_name.contains(t.as_str())) {
            score += 5.0;
        } else if subtokens.iter().any(|t| path_lower.contains(t.as_str())) {
            score += 3.0;
        }
    }

    let query_lower = query.to_lowercase();
    let is_test_query = query_lower.contains("test") || query_lower.contains("spec");
    // A configured peripheral path stays penalized even for a test-oriented
    // query. A path that is both test-like and configured is docked once.
    if (!is_test_query && is_test_file(file_path)) || is_deprioritized {
        score -= 15.0;
    }

    score
}

const NON_PRODUCTION_DIRS: &[&str] = &[
    "integration",
    "sample",
    "samples",
    "example",
    "examples",
    "fixture",
    "fixtures",
    "benchmark",
    "benchmarks",
    "demo",
    "demos",
];

/// A non-production folder in the project layout: only the part of the path
/// above its first `/src/` counts, never the package path below it, so
/// `core/data/src/main/kotlin/com/google/samples/apps/…` is a Google sample by
/// name and production code by layout (upstream `950686de`).
fn matches_non_production_dir(lower_path: &str) -> bool {
    let scope = match lower_path.find("/src/") {
        Some(at) => &lower_path[..=at],
        None if lower_path.starts_with("src/") => "",
        None => lower_path,
    };
    NON_PRODUCTION_DIRS
        .iter()
        .any(|dir| scope.contains(&format!("/{dir}/")) || scope.starts_with(&format!("{dir}/")))
}

/// Whether a path looks like test or other non-production code (examples,
/// samples, fixtures, benchmarks, demos in the layout above `src/`) — upstream
/// `isTestFile`, the wide reading ranking uses.
pub fn is_test_file(file_path: &str) -> bool {
    is_test_path(file_path) || matches_non_production_dir(&file_path.to_lowercase())
}

/// Whether a path names a TEST suite — upstream `isTestPath`, the narrow half of
/// [`is_test_file`]: the file-name and directory conventions test suites and
/// test-support modules use, and nothing else (an example or a fixture is not a
/// test). The resolver's test-suite rule reads the same predicate.
pub fn is_test_path(file_path: &str) -> bool {
    codegraph_core::file_class::is_test_path(file_path)
}

pub fn name_match_bonus(node_name: &str, query: &str) -> f64 {
    let name_lower = node_name.to_lowercase();

    let camel = insert_camel_boundaries(query);
    let raw_terms: Vec<String> = camel
        .split(|c: char| c.is_whitespace() || c == '_' || c == '.' || c == '-')
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 2)
        .collect();

    let query_tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .filter(|t| t.chars().count() >= 2)
        .collect();

    let query_lower: String = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_lowercase();

    if name_lower == query_lower {
        return 80.0;
    }

    if query_tokens.len() > 1 && query_tokens.iter().any(|t| t == &name_lower) {
        return 60.0;
    }

    if name_lower.starts_with(&query_lower) && !query_lower.is_empty() {
        let ratio = query_lower.chars().count() as f64 / name_lower.chars().count() as f64;
        return (10.0 + 30.0 * ratio).round();
    }

    if raw_terms.len() > 1 {
        let all_match = raw_terms.iter().all(|t| name_lower.contains(t.as_str()));
        if all_match {
            return 15.0;
        }
    }

    if !query_lower.is_empty() && name_lower.contains(&query_lower) {
        return 10.0;
    }

    0.0
}

/// Whether `node_name` equals the WHOLE `query`, compared case-insensitively.
///
/// Used as a sort key, not a score: the search pass groups exact whole-name
/// matches ahead of every non-exact row while leaving scores untouched, so a
/// precise symbol cannot be out-ranked by a longer partial match that happens to
/// earn more from [`kind_bonus`] or [`score_path_relevance`]. Whitespace is
/// significant — a multi-word query never equals a whitespace-free name.
pub fn is_exact_name_match(node_name: &str, query: &str) -> bool {
    node_name.to_lowercase() == query.to_lowercase()
}

pub fn kind_bonus(kind: NodeKind) -> f64 {
    match kind {
        NodeKind::Function => 10.0,
        NodeKind::Method => 10.0,
        NodeKind::Class => 8.0,
        NodeKind::Interface => 9.0,
        NodeKind::TypeAlias => 6.0,
        NodeKind::Struct => 6.0,
        NodeKind::Union => 6.0,
        NodeKind::Trait => 9.0,
        NodeKind::Enum => 5.0,
        NodeKind::Component => 8.0,
        NodeKind::Route => 9.0,
        NodeKind::Module => 4.0,
        NodeKind::Property => 3.0,
        NodeKind::Field => 3.0,
        NodeKind::Variable => 2.0,
        NodeKind::Constant => 3.0,
        NodeKind::Import => 1.0,
        NodeKind::Export => 1.0,
        NodeKind::Parameter => 0.0,
        NodeKind::Namespace => 4.0,
        NodeKind::File => 0.0,
        NodeKind::Protocol => 9.0,
        NodeKind::EnumMember => 3.0,
    }
}

/// Split an identifier into its lowercase word segments (#1319).
///
/// Non-alphanumerics separate runs (`user_profile_id`, `order-state`,
/// `file.name`); inside a run, a lowercase/digit→uppercase transition is a
/// camelCase hump (`orderState` → order|state) and an uppercase followed by
/// uppercase+lowercase closes an acronym (`HTMLParser` → html|parser). Digits
/// stay glued to their word (`getInfoV2` → get|info|v2).
pub fn identifier_segments(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for run in raw.split(|c: char| !c.is_alphanumeric()) {
        if run.is_empty() {
            continue;
        }
        let chars: Vec<char> = run.chars().collect();
        let mut current = String::new();
        for i in 0..chars.len() {
            if i > 0 {
                let prev = chars[i - 1];
                let cur = chars[i];
                let hump = (prev.is_lowercase() || prev.is_numeric()) && cur.is_uppercase();
                let acronym = prev.is_uppercase()
                    && cur.is_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_lowercase());
                if (hump || acronym) && !current.is_empty() {
                    out.push(std::mem::take(&mut current).to_lowercase());
                }
            }
            current.push(chars[i]);
        }
        if !current.is_empty() {
            out.push(current.to_lowercase());
        }
    }
    out
}

/// Whether a query token names a MULTI-SEGMENT field (#1319): `userProfileId`,
/// `user_profile_id`, `ProfileInfo` — but not a bare word like `profile`, which
/// must keep its natural-language stop-word guard.
pub fn is_multi_segment_identifier(token: &str) -> bool {
    identifier_segments(token).len() >= 2
}

/// Whether `name`'s segments CONTAIN the query's segment run contiguously
/// (#1319) — the hump-boundary filter that separates a real definer
/// (`getProfileInfoV2` for `profileInfo`) from an incidental namesake
/// (`xxprofileinfoxx`, one unsegmented word).
pub fn name_segments_contain_run(name: &str, query: &str) -> bool {
    let want = identifier_segments(query);
    if want.is_empty() {
        return false;
    }
    let have = identifier_segments(name);
    have.windows(want.len()).any(|w| w == want.as_slice())
}

/// Whether a query token reads as a name the user chose rather than a plain
/// word: an underscore or a digit, an uppercase letter after the first, or
/// a Han, kana or Hangul character, as such a name has no case or underscore
/// to show it is one (upstream `isDistinctiveIdentifier`, #516, #1262).
pub fn is_distinctive_identifier(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    if has_cjk(token) {
        return true;
    }
    if token.chars().any(|c| c == '_' || c.is_ascii_digit()) {
        return true;
    }
    token.chars().skip(1).any(|c| c.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream `__tests__/ui-entrypoints-api.test.ts` "keeps the suites and
    /// drops the examples": the narrow predicate a "Tests" heading gathers by.
    #[test]
    fn keeps_the_suites_and_drops_the_examples() {
        for suite in [
            "foo_test.go",
            "src/foo.test.ts",
            "src/__tests__/foo.ts",
            "test/foo.rb",
            "src/FooTest.java",
            "app/src/jvmTest/Bar.kt",
        ] {
            assert!(is_test_path(suite), "{suite}");
            assert!(is_test_file(suite), "{suite}");
        }
        for other in ["examples/demo.ts", "benchmarks/run.ts", "fixtures/a.ts"] {
            assert!(is_test_file(other), "{other}");
            assert!(!is_test_path(other), "{other}");
        }
    }

    fn tokens(strs: &[&str]) -> HashSet<String> {
        strs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn normalize_name_token_lowercases_and_strips_non_alnum() {
        assert_eq!(normalize_name_token("My-App_2!"), "myapp2");
        assert_eq!(normalize_name_token(""), "");
        assert_eq!(normalize_name_token("...--"), "");
    }

    #[test]
    fn stem_variants_ing_drops_suffix_adds_e_and_dedup() {
        // "running" > 5, ends ing → base "runn", "runne", plus doubled-consonant "run".
        let v = get_stem_variants("running");
        assert!(v.contains(&"runn".to_string()));
        assert!(v.contains(&"runne".to_string()));
        assert!(v.contains(&"run".to_string()));
        // never returns the original term
        assert!(!v.contains(&"running".to_string()));
    }

    #[test]
    fn stem_variants_tion_sion_ment_and_plurals() {
        assert!(get_stem_variants("creation").contains(&"creat".to_string()));
        assert!(get_stem_variants("decision").contains(&"decis".to_string()));
        assert!(get_stem_variants("agreement").contains(&"agree".to_string()));
        // ies → y
        assert!(get_stem_variants("queries").contains(&"query".to_string()));
        // es → drop
        assert!(get_stem_variants("boxes").contains(&"box".to_string()));
        // trailing s (not ss) → drop
        assert!(get_stem_variants("tokens").contains(&"token".to_string()));
        // ss is NOT stripped
        assert!(!get_stem_variants("class").contains(&"clas".to_string()));
    }

    #[test]
    fn stem_variants_ed_and_ied_and_er() {
        // ed (not eed): drops 1 and 2 → "walke"/"walk"
        let ed = get_stem_variants("walked");
        assert!(ed.contains(&"walk".to_string()));
        // ied → y
        assert!(get_stem_variants("copied").contains(&"copy".to_string()));
        // er variants: "parser" → "pars"/"parse"
        let er = get_stem_variants("parser");
        assert!(er.contains(&"parse".to_string()));
        // doubled-consonant "er": "runner" → "run"
        assert!(get_stem_variants("runner").contains(&"run".to_string()));
        // "eed" excluded
        assert!(!get_stem_variants("feed").contains(&"fe".to_string()));
    }

    #[test]
    fn stem_variants_too_short_returns_empty() {
        assert!(get_stem_variants("ing").is_empty());
        assert!(get_stem_variants("er").is_empty());
    }

    #[test]
    fn extract_search_terms_splits_camel_snake_and_compound() {
        // camelCase → get + user + data (compound "getUserData" too)
        let t = extract_search_terms("getUserData", false);
        assert!(t.contains(&"getuserdata".to_string()));
        assert!(t.contains(&"user".to_string()));
        assert!(t.contains(&"data".to_string()));
    }

    #[test]
    fn extract_search_terms_snake_case_identifier() {
        let t = extract_search_terms("parse_query_string", false);
        assert!(t.contains(&"parse_query_string".to_string()));
        assert!(t.contains(&"parse".to_string()));
        assert!(t.contains(&"query".to_string()));
        assert!(t.contains(&"string".to_string()));
    }

    #[test]
    fn extract_search_terms_drops_stop_words_and_short_tokens() {
        // "the" and "of" are stop words; "at" is < 3 chars.
        let t = extract_search_terms("the size of at", false);
        assert!(!t.contains(&"the".to_string()));
        assert!(!t.contains(&"of".to_string()));
        assert!(!t.contains(&"at".to_string()));
        assert!(t.contains(&"size".to_string()));
    }

    #[test]
    fn extract_search_terms_acronym_boundary_split() {
        // "HTTPServer" → acronym boundary before "Server".
        let t = extract_search_terms("HTTPServer", false);
        assert!(t.contains(&"http".to_string()));
        assert!(t.contains(&"server".to_string()));
    }

    #[test]
    fn extract_search_terms_with_stems_adds_variants() {
        let with = extract_search_terms("running", true);
        let without = extract_search_terms("running", false);
        assert!(with.len() >= without.len());
        assert!(with.contains(&"run".to_string()));
    }

    #[test]
    fn extract_search_terms_empty_query_is_empty() {
        assert!(extract_search_terms("", false).is_empty());
        assert!(extract_search_terms("   ", false).is_empty());
    }

    #[test]
    fn score_path_relevance_filename_beats_dir_beats_path() {
        let empty = HashSet::new();
        // token in filename → +10
        let fname = score_path_relevance("src/auth/login.ts", "login", &empty, false);
        // token in dir → +5
        let dir = score_path_relevance("src/login/handler.ts", "login", &empty, false);
        assert!(
            fname > dir,
            "filename hit outranks dir hit: {fname} vs {dir}"
        );
        assert!(dir > 0.0);
    }

    #[test]
    fn score_path_relevance_path_only_hit_scores_three() {
        let empty = HashSet::new();
        // "widget" appears only deep in the path segment, not filename/immediate dir.
        let score = score_path_relevance("app/widget/nested/main.ts", "widget", &empty, false);
        assert!(score >= 3.0);
    }

    #[test]
    fn score_path_relevance_empty_query_is_zero() {
        let empty = HashSet::new();
        assert_eq!(score_path_relevance("src/a.ts", "", &empty, false), 0.0);
        assert_eq!(score_path_relevance("src/a.ts", "   ", &empty, false), 0.0);
    }

    #[test]
    fn score_path_relevance_test_file_penalized_unless_test_query() {
        let empty = HashSet::new();
        // Non-test query on a test file → -15 penalty pushes it negative.
        let penalized = score_path_relevance("src/tests/foo.rs", "foo", &empty, false);
        assert!(penalized < 10.0, "test file penalized: {penalized}");
        // Test query on a test file → no penalty.
        let ok = score_path_relevance("src/tests/foo.rs", "test foo", &empty, false);
        assert!(ok >= penalized);
        let configured = score_path_relevance("src/tests/foo.rs", "test foo", &empty, true);
        assert_eq!(configured, ok - 15.0);
    }

    #[test]
    fn score_path_relevance_project_tokens_filtered_out() {
        // If every query word is a project token, fall back to all_words.
        let project = tokens(&["myproj"]);
        let s = score_path_relevance("src/myproj/login.ts", "myproj login", &project, false);
        assert!(s > 0.0);
    }

    #[test]
    fn is_test_file_prefix_and_separator_and_camel() {
        assert!(is_test_file("test_foo.py"));
        assert!(is_test_file("foo_test.go"));
        assert!(is_test_file("foo.test.ts"));
        assert!(is_test_file("foo-spec.js"));
        assert!(is_test_file("FooTest.java"));
        assert!(is_test_file("FooSpec.scala"));
        assert!(is_test_file("MyTestCase.cs"));
        // Google's C++ unittests (upstream #2434); a bare `unittest.go` is code.
        assert!(is_test_path("src/stack_unittest.cc"));
        assert!(is_test_path("src/stack_unittests.cc"));
        assert!(!is_test_path("cmd/promtool/unittest.go"));
    }

    #[test]
    fn is_test_file_directory_markers() {
        assert!(is_test_file("src/tests/mod.rs"));
        assert!(is_test_file("a/__tests__/b.ts"));
        assert!(is_test_file("spec/foo.rb"));
        assert!(is_test_file("app/UnitTests/Thing.cs"));
        assert!(is_test_file("examples/demo.rs"));
        assert!(is_test_file("fixtures/data.json"));
    }

    /// Upstream `__tests__/is-test-file.test.ts` (origin/main), case for case.
    #[test]
    fn is_test_file_reads_paths_as_upstream_does() {
        // Test-support modules and doubles by directory name (`950686de`).
        for path in [
            "core/data-test/src/main/kotlin/com/example/FakeUserDataRepository.kt",
            "core/datastore-test/src/main/kotlin/com/example/InMemoryDataStore.kt",
            "core/testing/src/main/kotlin/com/example/TestUserDataRepository.kt",
            "pkg/testdata/fixture.go",
            "src/__mocks__/api.ts",
            "internal/testutil/helpers.go",
        ] {
            assert!(is_test_file(path), "{path}");
        }
        // Only the project layout above `src/` decides; the package path below
        // it never does…
        for path in [
            "core/data/src/main/kotlin/com/google/samples/apps/nowinandroid/core/data/SyncUtilities.kt",
            "feature/foryou/impl/src/main/kotlin/com/google/samples/apps/ForYouViewModel.kt",
            "src/samples/demo.ts",
        ] {
            assert!(!is_test_file(path), "{path}");
        }
        // …while a real examples folder in the layout still counts.
        for path in [
            "examples/basic/src/index.ts",
            "packages/x/examples/basic.ts",
            "benchmarks/run.py",
        ] {
            assert!(is_test_file(path), "{path}");
        }
        // Kotlin test files and source sets; Swift test files; the older
        // conventions.
        for path in [
            "okhttp/src/jvmTest/kotlin/okhttp3/CallTest.kt",
            "okhttp/src/commonTest/kotlin/okhttp3/CompressionInterceptorTest.kt",
            "app/src/androidTest/java/com/example/FooTest.kt",
            "module/src/integrationTest/kotlin/BarSpec.kt",
            "Tests/SessionTests.swift",
            "Sources/FooTest.swift",
            "foo/test_bar.py",
            "pkg/bar_test.go",
            "src/foo.test.ts",
            "src/foo.spec.ts",
            "com/example/FooTest.java",
            "com/example/FooTestCase.java",
            "project/__tests__/foo.ts",
            "project/tests/foo.rb",
        ] {
            assert!(is_test_file(path), "{path}");
        }
        // Google's unittest-named files are suites in both readings.
        for path in [
            "src/google/protobuf/wire_format_unittest.cc",
            "src/google/protobuf/wire_format_unittest.h",
            "src/compiler/register-allocator-unittest.cpp",
            "lib/parser.unittest.js",
            "tools/run_all_unittests.cc",
            "build/android/pylib/device_unittest.py",
        ] {
            assert!(is_test_path(path), "{path}");
            assert!(is_test_file(path), "{path}");
        }
        // A file merely named unittest is not one.
        assert!(!is_test_path("cmd/promtool/unittest.go"));
        assert!(!is_test_path("Lib/unittest/case.py"));
        assert!(!is_test_file("cmd/promtool/unittest.go"));
        // Production files that merely contain a lowercase "test", and
        // ordinary production source.
        for path in [
            "src/latest/loader.kt",
            "lib/manifest.kt",
            "okhttp/src/jvmMain/kotlin/okhttp3/internal/connection/RealCall.kt",
            "src/contestEntry.ts",
            "pkg/greatest.go",
            "src/flask/app.py",
            "src/vs/workbench/api/common/extensionHostMain.ts",
            "okhttp/src/commonJvmAndroid/kotlin/okhttp3/OkHttpClient.kt",
        ] {
            assert!(!is_test_file(path), "{path}");
        }
    }

    /// An `e2e/` tree is a test suite (upstream `b1f40c57`), as it is to the
    /// resolver: both read [`codegraph_core::file_class::is_test_path`].
    #[test]
    fn an_e2e_tree_is_a_test_suite() {
        assert!(is_test_path("e2e/helpers/login.ts"));
        assert!(is_test_path("apps/web/e2e/fixtures.ts"));
        assert!(!is_test_path("src/route2e2e.ts"));
    }

    #[test]
    fn is_test_file_production_is_false() {
        assert!(!is_test_file("src/main.rs"));
        assert!(!is_test_file("lib/handler.ts"));
        // "attest" contains "test" but is neither prefix nor separator-suffixed.
        assert!(!is_test_file("src/attestation.rs"));
    }

    #[test]
    fn name_match_bonus_exact_and_multiword_and_prefix() {
        // exact (whitespace stripped) → 80
        assert_eq!(name_match_bonus("getUser", "get user"), 80.0);
        // multiword query, one token equals name → 60
        assert_eq!(name_match_bonus("login", "the login flow"), 60.0);
        // prefix match → 10 + 30*ratio
        let pref = name_match_bonus("authenticate", "auth");
        assert!(pref > 10.0 && pref < 40.0);
    }

    #[test]
    fn name_match_bonus_all_terms_contained_and_substring_and_none() {
        // multi-term all contained (not exact/prefix) → 15
        assert_eq!(name_match_bonus("userProfileCard", "profile card"), 15.0);
        // plain substring → 10
        assert_eq!(name_match_bonus("handleLoginRequest", "login"), 10.0);
        // no match → 0
        assert_eq!(name_match_bonus("foo", "zzz"), 0.0);
    }

    #[test]
    fn exact_name_match_is_full_string_and_case_insensitive() {
        assert!(is_exact_name_match("LongSymbol", "longsymbol"));
        assert!(is_exact_name_match("Long Symbol", "LONG SYMBOL"));
        assert!(!is_exact_name_match("LongerSymbol", "longsymbol"));
    }

    #[test]
    fn kind_bonus_covers_every_variant() {
        for kind in NodeKind::ALL {
            let b = kind_bonus(kind);
            assert!((0.0..=10.0).contains(&b), "{kind:?} bonus in range");
        }
        assert_eq!(kind_bonus(NodeKind::Function), 10.0);
        assert_eq!(kind_bonus(NodeKind::File), 0.0);
        assert_eq!(kind_bonus(NodeKind::Interface), 9.0);
    }

    #[test]
    fn identifier_segments_splits_humps_snake_and_acronyms() {
        assert_eq!(
            identifier_segments("userProfileId"),
            ["user", "profile", "id"]
        );
        assert_eq!(
            identifier_segments("user_profile_id"),
            ["user", "profile", "id"]
        );
        assert_eq!(identifier_segments("order-state"), ["order", "state"]);
        assert_eq!(identifier_segments("HTMLParser"), ["html", "parser"]);
        assert_eq!(identifier_segments("getInfoV2"), ["get", "info", "v2"]);
        assert_eq!(identifier_segments("plain"), ["plain"]);
        assert!(identifier_segments("").is_empty());
        assert!(identifier_segments("__").is_empty());
    }

    #[test]
    fn is_multi_segment_identifier_only_for_multi_segment_tokens() {
        assert!(is_multi_segment_identifier("userProfileId"));
        assert!(is_multi_segment_identifier("user_profile_id"));
        assert!(is_multi_segment_identifier("ProfileInfo"));
        assert!(!is_multi_segment_identifier("profile"));
        assert!(!is_multi_segment_identifier("PROFILE"));
        assert!(!is_multi_segment_identifier(""));
    }

    #[test]
    fn name_segments_contain_run_requires_a_segment_boundary() {
        // A real definer: the query's segment run appears contiguously.
        assert!(name_segments_contain_run("getProfileInfoV2", "profileInfo"));
        assert!(name_segments_contain_run(
            "getProfileInfoV2",
            "profile_info"
        ));
        assert!(name_segments_contain_run(
            "updateUserProfileIdMapping",
            "userProfileId"
        ));
        assert!(name_segments_contain_run("load_order_state", "orderState"));
        // An incidental namesake: the lowercase run is there, the boundary is not.
        assert!(!name_segments_contain_run("xxprofileinfoxx", "profileInfo"));
        assert!(!name_segments_contain_run(
            "xxuserprofileidxx",
            "userProfileId"
        ));
        // Non-contiguous segments are not a match either.
        assert!(!name_segments_contain_run(
            "profileOtherInfo",
            "profileInfo"
        ));
        assert!(!name_segments_contain_run("anything", ""));
    }

    #[test]
    fn is_distinctive_identifier_rules() {
        assert!(!is_distinctive_identifier(""));
        assert!(is_distinctive_identifier("snake_case"));
        assert!(is_distinctive_identifier("var2"));
        assert!(is_distinctive_identifier("camelCase"));
        // all-lowercase, no digit/underscore → not distinctive
        assert!(!is_distinctive_identifier("plain"));
        // leading uppercase only → not distinctive (skip(1) finds no upper)
        assert!(!is_distinctive_identifier("Plain"));
    }

    /// Upstream #516, #1262: a name in Han, kana or Hangul has no case or
    /// underscore to show it is one, so such a token counts as a name the
    /// user chose. Another script's word does not.
    #[test]
    fn a_cjk_name_is_distinctive() {
        for token in ["寻路服务", "ユーザー取得", "로그인", "入口"] {
            assert!(is_distinctive_identifier(token), "{token}");
        }
        assert!(!is_distinctive_identifier("état"));
        assert!(!is_distinctive_identifier("данные"));
    }
}
