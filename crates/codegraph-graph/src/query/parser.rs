use std::ops::Range;

use codegraph_core::types::{Language, NodeKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedQuery {
    pub text: String,
    pub kinds: Vec<NodeKind>,
    pub languages: Vec<Language>,
    pub path_filters: Vec<String>,
    pub name_filters: Vec<String>,
}

fn node_kind_from_str(value: &str) -> Option<NodeKind> {
    NodeKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == value)
}

fn language_from_str(value: &str) -> Option<Language> {
    Language::ALL
        .into_iter()
        .find(|language| language.as_str() == value)
}

fn unquote(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// The byte ranges of `raw`'s words: runs of non-whitespace, in which a `"`
/// runs to the next `"` across whitespace (to the end when there is none).
fn word_spans(raw: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut at = 0;
    while let Some(c) = raw[at..].chars().next() {
        if c.is_whitespace() {
            at += c.len_utf8();
            continue;
        }
        let start = at;
        while let Some(c) = raw[at..].chars().next() {
            if c.is_whitespace() {
                break;
            }
            if c == '"' {
                at = raw[at + 1..]
                    .find('"')
                    .map_or(raw.len(), |close| at + 1 + close + 1);
                continue;
            }
            at += c.len_utf8();
        }
        spans.push(start..at);
    }
    spans
}

/// What a filter word filters by.
enum Filter {
    Kind(NodeKind),
    Language(Language),
    Path(String),
    Name(String),
}

/// `word`'s filter, when it is a filter word: `kind:` with a node kind,
/// `lang:` or `language:` with a language (any case), or `path:` or `name:`
/// with a value, quoted or not.
fn filter_of(word: &str) -> Option<Filter> {
    let colon = word
        .find(':')
        .filter(|&colon| colon > 0 && colon != word.len() - 1)?;
    let value = unquote(&word[colon + 1..]);
    if value.is_empty() {
        return None;
    }
    match word[..colon].to_lowercase().as_str() {
        "kind" => node_kind_from_str(value).map(Filter::Kind),
        "lang" | "language" => language_from_str(&value.to_lowercase()).map(Filter::Language),
        "path" => Some(Filter::Path(value.to_string())),
        "name" => Some(Filter::Name(value.to_string())),
        _ => None,
    }
}

/// The byte ranges of `raw`'s filter words, in order: the words
/// [`parse_query`] reads as a `kind:`, `lang:`/`language:`, `path:` or
/// `name:` filter rather than as text.
pub fn filter_word_spans(raw: &str) -> Vec<Range<usize>> {
    word_spans(raw)
        .into_iter()
        .filter(|span| filter_of(&raw[span.clone()]).is_some())
        .collect()
}

pub fn parse_query(raw: &str) -> ParsedQuery {
    let mut out = ParsedQuery::default();
    let mut text_parts: Vec<&str> = Vec::new();
    for span in word_spans(raw) {
        let word = &raw[span];
        match filter_of(word) {
            Some(Filter::Kind(kind)) => out.kinds.push(kind),
            Some(Filter::Language(language)) => out.languages.push(language),
            Some(Filter::Path(path)) => out.path_filters.push(path),
            Some(Filter::Name(name)) => out.name_filters.push(name),
            None => text_parts.push(word),
        }
    }
    out.text = text_parts.join(" ").trim().to_string();
    out
}

pub fn bounded_edit_distance(a: &str, b: &str, max_dist: usize) -> usize {
    if a == b {
        return 0;
    }
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let al = a.len();
    let bl = b.len();
    if al.abs_diff(bl) > max_dist {
        return max_dist + 1;
    }
    if al == 0 {
        return bl;
    }
    if bl == 0 {
        return al;
    }

    let mut prev: Vec<usize> = (0..=bl).collect();
    let mut cur: Vec<usize> = vec![0; bl + 1];

    for i in 1..=al {
        cur[0] = i;
        let mut row_min = cur[0];
        for j in 1..=bl {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let insertion = cur[j - 1] + 1;
            let deletion = prev[j] + 1;
            let substitution = prev[j - 1] + cost;
            cur[j] = insertion.min(deletion).min(substitution);
            if cur[j] < row_min {
                row_min = cur[j];
            }
        }
        if row_min > max_dist {
            return max_dist + 1;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[bl]
}
