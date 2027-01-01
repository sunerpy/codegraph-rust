//! Ranking-only project path de-prioritization.
//!
//! `codegraph.json` and `[indexing].deprioritize` describe source that must stay
//! indexed and directly retrievable while losing search/explore ranking ties to
//! first-party code. Matching a rule never changes files, nodes, edges, node
//! ids, or extraction goldens.

use std::path::Path;

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

use crate::{IndexPaths, config::Config};

/// How deep the braces of a rule may nest for it to be handed to globset. A
/// rule nested deeper is skipped whole, with the warning a rule that does not
/// parse gets. globset 0.4.22 refuses alternatives nested deeper, which keeps
/// its recursive compiling of them off the stack's limit, so deeper braces
/// are not handed to it. Within that depth the regex parser can still refuse
/// the regex they compile to: it refuses one nested more than 250 deep,
/// counting each group, alternation, concatenation, repetition and class on
/// the way in. A level of braces that holds one element, or a comma, is at
/// most two of those, so such braces compile up to this depth; a level that
/// holds a comma and a second element counts three times, so such braces
/// compile only up to 83 levels; deeper, the set of each glob fails to build,
/// and only that glob is skipped. A rule nests braces two or three deep.
/// `affected --filter` stops at the same depth: when one of the two values
/// changes, the other changes with it.
const MAX_BRACE_DEPTH: usize = 100;

/// How long a rule may be, in bytes once normalized, for it to be handed to
/// globset. A longer rule is skipped whole, with the warning a rule that does
/// not parse gets, before its braces are counted. This and [`MAX_RULES_LEN`]
/// bound the memory compiling the rules takes that grows with their length.
/// Each glob of a rule is compiled into a set of its own, and a set matches a
/// literal path followed by `/**`, or `**/` followed by a literal path with a
/// `/` in it, with an Aho-Corasick automaton of the literal. For a set of one
/// glob that automaton is a DFA with a state per byte of the literal and, in
/// every state, a transition of four bytes for each class of bytes the literal
/// tells apart, rounded up to a power of two: up to 1 KiB per byte of a
/// literal of varied characters, with no limit of its own. A rule a few MiB
/// long took GBs to load; one of this length takes at most about 4 MiB. The
/// regex of a glob grows with its length as well, by less.
const MAX_RULE_LEN: usize = 4096;

/// How long, in bytes once normalized, the rules one load keeps may be in
/// total, the `codegraph.json` rules first and then the `config.toml` ones.
/// The rule that would take them past it is skipped, and so is every rule
/// after it, with one warning for them all, so what a load keeps depends only
/// on the order of its rules. The rules are loaded again for every `codegraph
/// search` and every MCP tool call. A rule builds at most one Aho-Corasick
/// automaton, so one load holds at most about 64 MiB of them. Of the rules of
/// `?` and `*` measured that fill this, 1,024 rules of 64 `*` took the most
/// to compile, about 70 MiB.
const MAX_RULES_LEN: usize = 65_536;

/// How many rules one load keeps. Once that many are kept, the next rule
/// within the length limit is skipped, and so is every rule after it, with
/// one warning for them all, as for [`MAX_RULES_LEN`]. This bounds the memory
/// compiling the rules takes that grows with their number rather than their
/// length: each glob compiled into a regex takes about 10 KB however short it
/// is, and a rule stands for up to three globs. 65,536 rules of `*`, within
/// both length limits, took nearly 2 GB to load; 1,024 take about 30 MiB of
/// regexes.
///
/// The three limits bound only the memory compiling the rules takes, not
/// what ranking with them takes: each glob globset matches with a regex has
/// a lazy DFA cache of its own, which globset lets grow to 10 MiB and which
/// fills as the glob matches the paths ranked.
const MAX_RULES: usize = 1024;

/// How many characters of a rule too long to keep its warning quotes.
const QUOTED_CHARS: usize = 80;

/// Ordered, immutable last-match-wins matcher for project-relative paths.
#[derive(Debug, Clone, Default)]
pub struct DeprioritizeMatcher {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone)]
struct Rule {
    /// One set per glob the rule stands for, each holding only that glob.
    matchers: Vec<GlobSet>,
    deprioritize: bool,
}

impl DeprioritizeMatcher {
    /// Load one project's ranking rules.
    ///
    /// The tolerant JSON compatibility source runs first. TOML then appends its
    /// rules and therefore has the final say under last-match-wins semantics.
    #[must_use]
    pub fn load_for_paths(paths: &IndexPaths, config: &Config) -> Self {
        let mut patterns = load_json_patterns(&paths.extension_config());
        patterns.extend(config.indexing.deprioritize.iter().cloned());
        Self::from_patterns(patterns)
    }

    /// Compile an ordered rule stream. Blank rules are ignored, with no
    /// warning. A rule longer than [`MAX_RULE_LEN`] bytes or with braces nested
    /// deeper than [`MAX_BRACE_DEPTH`] is skipped, and so is each glob that
    /// globset cannot build; each gets a warning of its own that says why. The
    /// first rule that would take the rules kept past [`MAX_RULES`] rules or
    /// [`MAX_RULES_LEN`] bytes in total stops the load: it and every rule after
    /// it are skipped, with one warning for them all.
    #[must_use]
    pub fn from_patterns(patterns: impl IntoIterator<Item = String>) -> Self {
        Self::compile(patterns, |skipped| skipped.log())
    }

    /// Compile an ordered rule stream as [`Self::from_patterns`] does, but
    /// hand `report` what `from_patterns` warns about, in order, instead of
    /// logging it: each rule or glob skipped on its own, then the rules a
    /// limit cuts off, in one report for them all. Blank rules get no report,
    /// as they get no warning.
    fn compile(
        patterns: impl IntoIterator<Item = String>,
        mut report: impl FnMut(Skipped),
    ) -> Self {
        let mut rules = Vec::new();
        let mut kept = Kept::default();
        // The limit the load stopped at, and how many rules it left out: the
        // first that would pass the limit and every rule after it.
        let mut cut_off: Option<(Limit, usize)> = None;
        for pattern in patterns {
            if let Some((_, skipped)) = &mut cut_off {
                *skipped += 1;
                continue;
            }
            match compile_rule(&pattern, &mut kept, &mut report) {
                Ok(Some(rule)) => rules.push(rule),
                Ok(None) => {}
                Err(limit) => cut_off = Some((limit, 1)),
            }
        }
        if let Some((limit, skipped)) = cut_off {
            let error = match limit {
                Limit::Count => format!(
                    "more than {MAX_RULES} deprioritize rules; {skipped} more rules skipped"
                ),
                Limit::Total => format!(
                    "deprioritize rules longer than {MAX_RULES_LEN} bytes in total; \
                     {skipped} more rules skipped"
                ),
            };
            report(Skipped {
                pattern: None,
                error,
            });
        }
        Self { rules }
    }

    /// Whether `path` is de-prioritized after applying every matching rule.
    #[must_use]
    pub fn is_match(&self, path: &str) -> bool {
        let normalized = normalize_path(path);
        let mut deprioritized = false;
        for rule in &self.rules {
            if rule
                .matchers
                .iter()
                .any(|matcher| matcher.is_match(&normalized))
            {
                deprioritized = rule.deprioritize;
            }
        }
        deprioritized
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }
}

fn load_json_patterns(path: &Path) -> Vec<String> {
    let Ok(contents) =
        crate::source_file::read_regular_to_string(path, crate::source_file::CONFIG_READ_LIMIT)
    else {
        return Vec::new();
    };
    let parsed: serde_json::Value = match serde_json::from_str(&contents) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(
                target: "codegraph_core::deprioritize",
                path = %path.display(),
                %error,
                "ignoring malformed codegraph.json ranking config"
            );
            return Vec::new();
        }
    };
    let Some(raw) = parsed.get("deprioritize") else {
        return Vec::new();
    };
    let Some(entries) = raw.as_array() else {
        tracing::warn!(
            target: "codegraph_core::deprioritize",
            path = %path.display(),
            "ignoring codegraph.json deprioritize: expected an array"
        );
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let Some(pattern) = entry.as_str() else {
                tracing::warn!(
                    target: "codegraph_core::deprioritize",
                    path = %path.display(),
                    "ignoring non-string codegraph.json deprioritize rule"
                );
                return None;
            };
            let trimmed = pattern.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
        .collect()
}

/// The rules one load has kept so far: how many they are and how many bytes
/// they take once normalized.
#[derive(Default)]
struct Kept {
    rules: usize,
    len: usize,
}

/// The limit a rule would take the rules one load keeps past.
enum Limit {
    /// [`MAX_RULES`] rules are kept already.
    Count,
    /// The rule would take them past [`MAX_RULES_LEN`] bytes in total.
    Total,
}

/// What a load leaves out and why, as its warning gives it: a rule, or a
/// glob of a rule, skipped on its own, or the rules a limit cuts off.
#[derive(Debug, PartialEq, Eq)]
struct Skipped {
    /// The rule as written, or its start when it is too long to keep
    /// ([`quote_start`]); `None` for the rules a limit cuts off.
    pattern: Option<String>,
    /// Why it is left out.
    error: String,
}

impl Skipped {
    /// Log the warning for it.
    fn log(&self) {
        let error = &self.error;
        match &self.pattern {
            Some(pattern) => tracing::warn!(
                target: "codegraph_core::deprioritize",
                %pattern,
                %error,
                "ignoring invalid deprioritize glob"
            ),
            None => tracing::warn!(
                target: "codegraph_core::deprioritize",
                %error,
                "ignoring invalid deprioritize glob"
            ),
        }
    }
}

/// Compile one rule. `kept` holds the rules kept before it, and grows by
/// this rule when it is kept; what is skipped of it goes to `report`.
fn compile_rule(
    raw: &str,
    kept: &mut Kept,
    report: &mut impl FnMut(Skipped),
) -> Result<Option<Rule>, Limit> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let (deprioritize, body) = match trimmed.strip_prefix('!') {
        Some(body) => (false, body.trim()),
        None => (true, trimmed),
    };
    if body.is_empty() {
        return Ok(None);
    }

    let normalized = normalize_pattern(body);
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.len() > MAX_RULE_LEN {
        report(Skipped {
            pattern: Some(quote_start(raw)),
            error: format!(
                "rule longer than {MAX_RULE_LEN} bytes ({} bytes)",
                normalized.len()
            ),
        });
        return Ok(None);
    }
    if kept.rules >= MAX_RULES {
        return Err(Limit::Count);
    }
    if kept.len + normalized.len() > MAX_RULES_LEN {
        return Err(Limit::Total);
    }
    // The globs derived below add no braces, so one count covers them all.
    if brace_depth(&normalized) > MAX_BRACE_DEPTH {
        report(Skipped {
            pattern: Some(raw.to_owned()),
            error: format!("braces nested more than {MAX_BRACE_DEPTH} deep"),
        });
        return Ok(None);
    }
    let mut globs = vec![normalized.clone()];

    // Gitignore-style bare patterns match a path component at any depth.
    if !normalized.contains('/') {
        globs.push(format!("**/{normalized}"));
        globs.push(format!("**/{normalized}/**"));
    } else if !has_glob_meta(&normalized) {
        // A literal directory pattern also covers its descendants.
        globs.push(format!("{normalized}/**"));
    }

    let mut matchers = Vec::new();
    for glob in globs {
        // A set holding only this glob matches what the glob's own matcher
        // matches, for these options and the stored paths a rule is asked
        // about. It reports a regex that does not compile, such as one nested
        // too deeply for the regex parser or over the size limit, as an
        // error, where `Glob::compile_matcher` panics.
        let set = GlobBuilder::new(&glob)
            .literal_separator(true)
            .backslash_escape(false)
            .build()
            .and_then(|glob| GlobSetBuilder::new().add(glob).build());
        match set {
            Ok(set) => matchers.push(set),
            Err(error) => report(Skipped {
                pattern: Some(raw.to_owned()),
                error: error.to_string(),
            }),
        }
    }
    if matchers.is_empty() {
        return Ok(None);
    }
    kept.rules += 1;
    kept.len += normalized.len();
    Ok(Some(Rule {
        matchers,
        deprioritize,
    }))
}

/// The first [`QUOTED_CHARS`] characters of `rule`, with `…` after them when
/// it has more.
fn quote_start(rule: &str) -> String {
    match rule.char_indices().nth(QUOTED_CHARS) {
        Some((end, _)) => format!("{}…", &rule[..end]),
        None => rule.to_owned(),
    }
}

fn normalize_pattern(pattern: &str) -> String {
    let trailing_slash = pattern.trim().ends_with(['/', '\\']);
    let mut normalized = normalize_path(pattern);
    if trailing_slash {
        normalized.push_str("/**");
    }
    normalized
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.trim().replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    normalized = normalized.trim_start_matches('/').to_string();
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    normalized.trim_end_matches('/').to_string()
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern
        .bytes()
        .any(|byte| matches!(byte, b'*' | b'?' | b'[' | b'{'))
}

/// How deep the braces of `glob` nest, read the way globset 0.4.20 reads a
/// glob: a class runs from its `[` to the `]` that closes it ([`class_end`])
/// and the braces in it are members, nesting nothing; outside classes each
/// `{` goes a level deeper and a `}` closes the innermost open level. A `[`
/// that no `]` closes, which globset refuses, reads as a character, and so
/// does every `[` after it, as no `]` is left to close one. Read so, the count
/// is never less than the depth globset 0.4.20 recurses to. globset 0.4.22
/// reads a POSIX class (`[[:digit:]]`) to another `]`, so for a rule that
/// holds one the count may be less; globset's own refusal of alternatives
/// nested more than 100 deep bounds its recursion then.
fn brace_depth(glob: &str) -> usize {
    // Every character this looks at is ASCII, which is never a byte of
    // another character in UTF-8.
    let bytes = glob.as_bytes();
    let (mut open, mut deepest) = (0usize, 0usize);
    let mut unclosed_class = false;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'[' if !unclosed_class => match class_end(bytes, at) {
                Some(end) => {
                    at = end + 1;
                    continue;
                }
                None => unclosed_class = true,
            },
            b'{' => {
                open += 1;
                deepest = deepest.max(open);
            }
            b'}' => open = open.saturating_sub(1),
            _ => {}
        }
        at += 1;
    }
    deepest
}

/// Where the class that the `[` at `open` opens closes, read as globset
/// reads a class: at the first `]` after it, but for one right after the
/// `[`, or after its `!` or `^`, which is a member.
fn class_end(glob: &[u8], open: usize) -> Option<usize> {
    let mut first = open + 1;
    if matches!(glob.get(first), Some(b'!' | b'^')) {
        first += 1;
    }
    if glob.get(first) == Some(&b']') {
        first += 1;
    }
    glob.get(first..)?
        .iter()
        .position(|&byte| byte == b']')
        .map(|offset| first + offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(patterns: &[&str]) -> DeprioritizeMatcher {
        DeprioritizeMatcher::from_patterns(patterns.iter().map(|p| (*p).to_string()))
    }

    /// The matcher `patterns` compile to, and what the load leaves out, as
    /// its warnings would give it.
    fn compiled(patterns: &[&str]) -> (DeprioritizeMatcher, Vec<Skipped>) {
        let mut skipped = Vec::new();
        let matcher =
            DeprioritizeMatcher::compile(patterns.iter().map(|p| (*p).to_string()), |skip| {
                skipped.push(skip)
            });
        (matcher, skipped)
    }

    #[test]
    fn ordered_rules_are_last_match_wins() {
        let matcher = matcher(&[
            "vendor/**",
            "!vendor/first-party/**",
            "vendor/first-party/generated/**",
        ]);
        assert!(matcher.is_match("vendor/sdk/client.rs"));
        assert!(!matcher.is_match("vendor/first-party/api.rs"));
        assert!(matcher.is_match("vendor/first-party/generated/api.rs"));
    }

    #[test]
    fn bare_and_windows_patterns_match_components() {
        let matcher = matcher(&["fixtures", "generated/**"]);
        assert!(matcher.is_match(r"crates\demo\fixtures\sample.rs"));
        assert!(matcher.is_match("generated/schema.rs"));
        assert!(!matcher.is_match("src/generated_helper.rs"));
    }

    #[test]
    fn blanks_and_invalid_globs_are_ignored() {
        let matcher = matcher(&["", "   ", "["]);
        assert!(matcher.is_empty());
    }

    /// A rule's `*`, `?` and classes stop at `/`: a negated class (`[!x]`)
    /// and a range across `/` (`[+-0]`) match no `/`. A POSIX class
    /// (`[[:digit:]]`) is the characters it names.
    #[test]
    fn a_class_in_a_rule_and_the_path_separator() {
        let classes = matcher(&["gen[!x]out/**", "src/a[+-0]b.rs", "v[[:digit:]].rs"]);
        assert!(classes.is_match("gen-out/api.rs"));
        assert!(!classes.is_match("gen/out/api.rs"));
        assert!(classes.is_match("src/a.b.rs"));
        assert!(!classes.is_match("src/a/b.rs"));
        assert!(classes.is_match("v1.rs"));
        assert!(!classes.is_match("vd].rs"));
        let stars = matcher(&["gen?out/**", "src/a*b.rs"]);
        assert!(stars.is_match("gen-out/api.rs"));
        assert!(!stars.is_match("gen/out/api.rs"));
        assert!(!stars.is_match("src/a/b.rs"));
    }

    #[test]
    fn json_rules_run_before_authoritative_toml_rules() {
        let root = std::env::temp_dir().join(format!(
            "codegraph-deprioritize-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = IndexPaths::resolve(&root, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::write(
            paths.extension_config(),
            r#"{"deprioritize":["vendor/**","!vendor/keep/**",42,""]}"#,
        )
        .unwrap();
        let mut config = Config::default();
        config.indexing.deprioritize = vec!["vendor/keep/**".to_string()];

        let matcher = DeprioritizeMatcher::load_for_paths(&paths, &config);
        assert!(matcher.is_match("vendor/sdk/a.rs"));
        assert!(
            matcher.is_match("vendor/keep/a.rs"),
            "later TOML rule must override JSON negation"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A `codegraph.json` that is a FIFO reads as absent, without waiting for a
    /// writer: the TOML rules still apply.
    #[cfg(unix)]
    #[test]
    fn a_fifo_codegraph_json_is_absent_without_blocking() {
        let root = std::env::temp_dir().join(format!(
            "codegraph-deprioritize-fifo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let paths = IndexPaths::resolve(&root, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        let fifo = paths.extension_config();
        crate::test_fifo::make_fifo(&fifo);
        let mut config = Config::default();
        config.indexing.deprioritize = vec!["vendor/**".to_string()];

        let matcher = crate::test_fifo::returns_without_blocking(
            "DeprioritizeMatcher::load_for_paths",
            &fifo,
            move || DeprioritizeMatcher::load_for_paths(&paths, &config),
        );
        assert!(matcher.is_match("vendor/sdk/a.rs"));
        assert!(!matcher.is_match("src/a.rs"));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// A rule that parses as a glob but whose regex globset cannot compile,
    /// here braces nested 90 deep that hold two elements and a comma on every
    /// level, is ignored, and the rules around it still apply.
    #[test]
    fn a_rule_globset_cannot_compile_is_ignored_and_the_rest_apply() {
        let uncompilable = format!("{}a{}", "{a,b".repeat(90), "}".repeat(90));
        assert!(matcher(&[&uncompilable]).is_empty());

        let matcher = matcher(&["vendor/**", &uncompilable, "!vendor/keep/**"]);
        assert!(matcher.is_match("vendor/sdk/a.rs"));
        assert!(!matcher.is_match("vendor/keep/a.rs"));
        // The rule would match `a` if it compiled.
        assert!(!matcher.is_match("a"));
    }

    /// A rule whose braces nest more than [`MAX_BRACE_DEPTH`] deep is skipped
    /// whole, never handed to globset. The depth is how deep braces nest, not
    /// how many there are, and braces in a class are members of it.
    #[test]
    fn a_rule_with_braces_nested_too_deep_is_ignored() {
        let nested = |depth: usize| format!("{}a{}", "{".repeat(depth), "}".repeat(depth));
        assert!(matcher(&[&nested(MAX_BRACE_DEPTH)]).is_match("a"));

        let too_deep = matcher(&[&nested(MAX_BRACE_DEPTH + 1)]);
        assert!(
            too_deep.is_empty(),
            "a rule nested {} deep is skipped whole",
            MAX_BRACE_DEPTH + 1
        );
        assert!(!too_deep.is_match("a"));

        assert!(
            matcher(&[&"{a}".repeat(MAX_BRACE_DEPTH + 1)])
                .is_match(&"a".repeat(MAX_BRACE_DEPTH + 1))
        );
        let in_class = format!("[{}]{{a,b}}", "{".repeat(MAX_BRACE_DEPTH + 1));
        assert!(matcher(&[&in_class]).is_match("{a"));
    }

    /// The depth is read the way globset 0.4.20 reads a glob, never less than
    /// the depth that version recurses to: a `}` in a class closes no level,
    /// a `]` right after `[`, `[!` or `[^` is a member rather than the class's
    /// end, and a `[` that no `]` closes is a character. globset 0.4.22's
    /// POSIX classes may make the count less; its own limit of 100 nested
    /// alternatives bounds what it recurses to then.
    #[test]
    fn brace_depth_reads_classes_as_globset_does() {
        assert_eq!(brace_depth("a{b,{c,d}}"), 2);
        let closed_in_classes = format!("{}{}", "{[}]".repeat(3), "}".repeat(3));
        assert_eq!(brace_depth(&closed_in_classes), 3);
        assert_eq!(brace_depth("[]{]{a}"), 1);
        assert_eq!(brace_depth("[!]{]{a}"), 1);
        assert_eq!(brace_depth("[^]{]{a}"), 1);
        assert_eq!(brace_depth("{[{"), 2);
        assert_eq!(brace_depth("}}{a}"), 1);
    }

    /// `count` different rules of 4,096 bytes each.
    fn rules_of_4096_bytes(count: usize) -> Vec<String> {
        (0..count)
            .map(|n| format!("{n:02}/{}", "x".repeat(4093)))
            .collect()
    }

    /// A rule longer than 4,096 bytes is skipped whole, and the rules around
    /// it still apply. Rules of 4,096 bytes apply until they reach 65,536
    /// bytes in total: the rule that would take them past that is skipped,
    /// and so is every rule after it. A rule's length is that of its text
    /// once normalized, without the `!` of a negation, and only the rules
    /// kept count toward the total.
    #[test]
    fn a_rule_too_long_is_skipped_and_the_rest_apply() {
        let too_long = format!("a/{}", "x".repeat(4095));
        let around = matcher(&["vendor/**", &too_long, "!vendor/keep/**"]);
        assert!(around.is_match("vendor/sdk/a.rs"));
        assert!(!around.is_match("vendor/keep/a.rs"));
        assert!(
            !around.is_match(&format!("{too_long}/f.rs")),
            "a rule of 4,097 bytes is skipped"
        );

        let longest = format!("a/{}", "x".repeat(4094));
        assert!(matcher(&[&longest]).is_match(&format!("{longest}/f.rs")));

        let rules = rules_of_4096_bytes(17);
        let mut patterns: Vec<&str> = rules.iter().map(String::as_str).collect();
        patterns.push("vendor/**");
        let full = matcher(&patterns);
        for (n, rule) in rules[..16].iter().enumerate() {
            assert!(
                full.is_match(&format!("{rule}/f.rs")),
                "rule {n}: sixteen rules of 4,096 bytes all apply"
            );
        }
        assert!(
            !full.is_match(&format!("{}/f.rs", rules[16])),
            "the seventeenth rule of 4,096 bytes is skipped"
        );
        assert!(
            !full.is_match("vendor/sdk/a.rs"),
            "a rule after the seventeenth is skipped too"
        );

        // 4,097 bytes as written, 4,096 after its `!`.
        let negated = format!("vendor/{}", "x".repeat(4089));
        let cleared = matcher(&["vendor/**", &format!("!{negated}")]);
        assert!(cleared.is_match("vendor/sdk/a.rs"));
        assert!(
            !cleared.is_match(&format!("{negated}/f.rs")),
            "a negation of 4,096 bytes after its `!` applies"
        );

        // A rule too long, one nested too deep and one globset cannot
        // compile are skipped and take nothing of the total.
        let skipped = [
            format!("a/{}", "x".repeat(4998)),
            format!("{}a{}", "{".repeat(201), "}".repeat(201)),
            format!("{}a{}", "{a,b".repeat(90), "}".repeat(90)),
        ];
        let rules = rules_of_4096_bytes(16);
        let patterns: Vec<&str> = skipped.iter().chain(&rules).map(String::as_str).collect();
        let (after_skipped, left_out) = compiled(&patterns);
        for (n, rule) in rules.iter().enumerate() {
            assert!(
                after_skipped.is_match(&format!("{rule}/f.rs")),
                "rule {n}: sixteen rules of 4,096 bytes after three skipped rules all apply"
            );
        }
        assert!(
            !left_out.iter().any(|skip| skip.error.contains("in total")),
            "the skipped rules take nothing of the total: {left_out:#?}"
        );
    }

    /// A rule left out for its length is reported with its length and the
    /// first 80 characters of its text, before its braces are counted. The
    /// rules left out once the rules reach 65,536 bytes in total are reported
    /// once, with how many they are. That these are logged as reported,
    /// under this module's target and with its message, is checked by
    /// `the_rules_a_load_leaves_out_are_logged`.
    #[test]
    fn rules_left_out_for_their_length_are_logged() {
        // 4,097 bytes, and braces nested 201 deep.
        let long_and_deep = format!(
            "{}{}a{}",
            "é".repeat(1847),
            "{".repeat(201),
            "}".repeat(201)
        );
        let (kept, left_out) = compiled(&[&long_and_deep]);
        assert!(kept.is_empty());
        let quoted = format!("{}…", "é".repeat(80));
        assert_eq!(
            left_out,
            [Skipped {
                pattern: Some(quoted),
                error: "rule longer than 4096 bytes (4097 bytes)".to_owned(),
            }],
            "one warning, with the length, quoting the first 80 characters and no more"
        );

        let rules = rules_of_4096_bytes(17);
        let mut patterns: Vec<&str> = rules.iter().map(String::as_str).collect();
        patterns.push("vendor/**");
        let (_, left_out) = compiled(&patterns);
        assert_eq!(
            left_out,
            [Skipped {
                pattern: None,
                error: "deprioritize rules longer than 65536 bytes in total; 2 more rules skipped"
                    .to_owned(),
            }]
        );
    }

    /// A load keeps at most 1,024 rules. The rule that would be the 1,025th
    /// kept is skipped, and so is every rule after it, with one warning for
    /// them all that says how many they are. Only the rules kept count.
    #[test]
    fn rules_past_the_count_limit_are_skipped() {
        let rules: Vec<String> = (0..1025).map(|n| format!("d{n}/**")).collect();
        let patterns: Vec<&str> = rules.iter().map(String::as_str).collect();
        let applies =
            |matcher: &DeprioritizeMatcher, n: usize| matcher.is_match(&format!("d{n}/f.rs"));

        let (kept, left_out) = compiled(&patterns[..1024]);
        assert!(left_out.is_empty(), "{left_out:#?}");
        for n in 0..1024 {
            assert!(applies(&kept, n), "rule {n}: 1,024 rules all apply");
        }

        let (past, left_out) = compiled(&patterns);
        for n in 0..1024 {
            assert!(applies(&past, n), "rule {n}: the first 1,024 rules apply");
        }
        assert!(
            !applies(&past, 1024),
            "the 1,025th rule is skipped, with a warning: {left_out:#?}"
        );
        assert_eq!(
            left_out,
            [Skipped {
                pattern: None,
                error: "more than 1024 deprioritize rules; 1 more rules skipped".to_owned(),
            }]
        );

        // The rules after the 1,025th are skipped too, and counted.
        let mut longer = patterns.clone();
        longer.push("!d0/**");
        let (after, left_out) = compiled(&longer);
        assert!(
            applies(&after, 0),
            "a rule after the 1,025th is skipped too"
        );
        assert_eq!(
            left_out,
            [Skipped {
                pattern: None,
                error: "more than 1024 deprioritize rules; 2 more rules skipped".to_owned(),
            }]
        );

        // A rule too long, one nested too deep and one globset cannot
        // compile are skipped and not counted.
        let skipped = [
            format!("a/{}", "x".repeat(4998)),
            format!("{}a{}", "{".repeat(201), "}".repeat(201)),
            format!("{}a{}", "{a,b".repeat(90), "}".repeat(90)),
        ];
        let after_skipped: Vec<&str> = skipped
            .iter()
            .map(String::as_str)
            .chain(patterns[..1024].iter().copied())
            .collect();
        let (kept, left_out) = compiled(&after_skipped);
        for n in 0..1024 {
            assert!(
                applies(&kept, n),
                "rule {n}: 1,024 rules after three skipped rules all apply"
            );
        }
        assert!(
            !left_out
                .iter()
                .any(|skip| skip.error.contains("more than 1024 deprioritize rules")),
            "the skipped rules are not counted: {left_out:#?}"
        );
    }

    /// The loads `the_rules_a_load_leaves_out_are_logged` logs: the first
    /// leaves out a rule globset cannot parse, one nested too deep, one too
    /// long and the rule past the count limit, the second the rules past the
    /// total.
    fn loads_to_log() -> [Vec<String>; 2] {
        let mut first = vec![
            "[".to_owned(),
            format!("{}a{}", "{".repeat(201), "}".repeat(201)),
            format!(
                "{}{}a{}",
                "é".repeat(1847),
                "{".repeat(201),
                "}".repeat(201)
            ),
        ];
        first.extend((0..1025).map(|n| format!("d{n}/**")));
        let mut second = rules_of_4096_bytes(17);
        second.push("vendor/**".to_owned());
        [first, second]
    }

    /// `from_patterns` logs what its load leaves out as `compile` reports
    /// it, in order: a warning for each rule or glob skipped on its own, with
    /// the rule as its `pattern`, and one for the rules a limit cuts off,
    /// without one; each at WARN, under this module's target, with the same
    /// message and the reason as its `error`.
    ///
    /// A child process that runs only this test logs the loads to a global
    /// subscriber and prints what it captured. In a process that runs other
    /// tests, a capture scoped to one thread can miss the events: tracing
    /// remembers for each callsite, for every thread at once, whether any
    /// subscriber wants its events, and a test that first reaches a callsite
    /// on a thread with no subscriber, while the capture's is the only one,
    /// can leave it remembered as wanted by none.
    #[test]
    fn the_rules_a_load_leaves_out_are_logged() {
        const CHILD: &str = "CODEGRAPH_TEST_DEPRIORITIZE_LOG_CHILD";
        let loads = loads_to_log();
        if std::env::var_os(CHILD).is_some() {
            #[derive(Clone, Default)]
            struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
            impl std::io::Write for Sink {
                fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                    self.0.lock().unwrap().extend_from_slice(bytes);
                    Ok(bytes.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
            let sink = Sink::default();
            let writer = sink.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::WARN)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("this child process sets the only subscriber");
            for (n, load) in loads.iter().enumerate() {
                let _ = DeprioritizeMatcher::from_patterns(load.iter().cloned());
                let logged = std::mem::take(&mut *sink.0.lock().unwrap());
                for line in String::from_utf8(logged).unwrap().lines() {
                    eprintln!("load {n} logged: {line}");
                }
            }
            return;
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("deprioritize::tests::the_rules_a_load_leaves_out_are_logged")
            .arg("--nocapture")
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "child failed\nstdout:\n{}\nstderr:\n{stderr}",
            String::from_utf8_lossy(&output.stdout)
        );
        for (n, load) in loads.iter().enumerate() {
            let prefix = format!("load {n} logged: ");
            let logged: Vec<&str> = stderr
                .lines()
                .filter_map(|line| line.strip_prefix(prefix.as_str()))
                .collect();
            let patterns: Vec<&str> = load.iter().map(String::as_str).collect();
            let (_, left_out) = compiled(&patterns);
            assert_eq!(
                logged.len(),
                left_out.len(),
                "load {n}: a warning for each entry\n{logged:#?}\n{left_out:#?}"
            );
            for (line, skip) in logged.iter().zip(&left_out) {
                assert!(
                    line.contains(
                        " WARN codegraph_core::deprioritize: ignoring invalid deprioritize glob "
                    ),
                    "{line}"
                );
                let fields = match &skip.pattern {
                    Some(pattern) => format!(" glob pattern={pattern} error={}", skip.error),
                    None => format!(" glob error={}", skip.error),
                };
                assert!(line.ends_with(&fields), "{fields:?} ends {line:?}");
            }
        }
    }
}
