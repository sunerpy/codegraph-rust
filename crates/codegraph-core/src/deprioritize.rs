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
/// parse gets. globset 0.4.20 builds the regex of a glob by recursion, one
/// level per level of braces, and a rule nested thousands of levels deep
/// overflows the stack of the thread that loads the rules before the regex
/// parser can refuse the pattern: a stack overflow ends the process, and no
/// panic handler catches it. That parser refuses a pattern nested more than 250
/// deep, counting each group, alternation, concatenation, repetition and class
/// on the way in. A level of braces that holds one element is one group, so
/// such braces compile up to this depth, with room left for what the innermost
/// level holds. A level that also holds a comma or a second element counts
/// twice, and three times with both, so such braces compile only up to about
/// 124 levels, or 83 with both; deeper, the set of each glob fails to build,
/// and only that glob is skipped. A rule nests braces two or three deep.
/// `affected --filter` stops at the same depth: when one of the two values
/// changes, the other changes with it.
const MAX_BRACE_DEPTH: usize = 200;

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

    /// Compile an ordered rule stream. Blank or invalid rules are ignored.
    #[must_use]
    pub fn from_patterns(patterns: impl IntoIterator<Item = String>) -> Self {
        let rules = patterns
            .into_iter()
            .filter_map(|pattern| compile_rule(&pattern))
            .collect();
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

fn compile_rule(raw: &str) -> Option<Rule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (deprioritize, body) = match trimmed.strip_prefix('!') {
        Some(body) => (false, body.trim()),
        None => (true, trimmed),
    };
    if body.is_empty() {
        return None;
    }

    let normalized = normalize_pattern(body);
    if normalized.is_empty() {
        return None;
    }
    // The globs derived below add no braces, so one count covers them all.
    if brace_depth(&normalized) > MAX_BRACE_DEPTH {
        let error = format!("braces nested more than {MAX_BRACE_DEPTH} deep");
        tracing::warn!(
            target: "codegraph_core::deprioritize",
            pattern = %raw,
            %error,
            "ignoring invalid deprioritize glob"
        );
        return None;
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
            Err(error) => {
                tracing::warn!(
                    target: "codegraph_core::deprioritize",
                    pattern = %raw,
                    %error,
                    "ignoring invalid deprioritize glob"
                );
            }
        }
    }
    (!matchers.is_empty()).then_some(Rule {
        matchers,
        deprioritize,
    })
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

/// How deep the braces of `glob` nest, read the way globset reads a glob, so
/// that the count is never less than the depth globset recurses to: a class
/// runs from its `[` to the `]` that closes it ([`class_end`]) and the braces
/// in it are members, nesting nothing; outside classes each `{` goes a level
/// deeper and a `}` closes the innermost open level. A `[` that no `]`
/// closes, which globset refuses, reads as a character, and so does every
/// `[` after it, as no `]` is left to close one.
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

    /// The depth is read the way globset reads a glob, never less than the
    /// depth it recurses to: a `}` in a class closes no level, a `]` right
    /// after `[`, `[!` or `[^` is a member rather than the class's end, and a
    /// `[` that no `]` closes is a character.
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
    /// and so is every rule after it.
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
    }

    /// The events `body` logs at WARN or above, one formatted line each.
    fn logged_warnings<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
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
        let value = tracing::subscriber::with_default(subscriber, body);
        let text = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        (value, text.lines().map(str::to_owned).collect())
    }

    /// A rule left out for its length is logged with its length and the
    /// first 80 characters of its text, before its braces are counted. The
    /// rules left out once the rules reach 65,536 bytes in total are logged
    /// once, with how many they are.
    #[test]
    fn rules_left_out_for_their_length_are_logged() {
        // 4,097 bytes, and braces nested 201 deep.
        let long_and_deep = format!(
            "{}{}a{}",
            "é".repeat(1847),
            "{".repeat(201),
            "}".repeat(201)
        );
        let (kept, warnings) = logged_warnings(|| matcher(&[&long_and_deep]));
        assert!(kept.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        let warning = &warnings[0];
        assert!(
            warning.contains("rule longer than 4096 bytes (4097 bytes)"),
            "{warning}"
        );
        assert!(
            warning.contains("codegraph_core::deprioritize")
                && warning.contains("ignoring invalid deprioritize glob"),
            "{warning}"
        );
        let quoted = format!("{}…", "é".repeat(80));
        assert!(
            warning.contains(&quoted),
            "the warning quotes the first 80 characters: {warning}"
        );
        assert!(!warning.contains(&"é".repeat(81)), "and no more: {warning}");

        let rules = rules_of_4096_bytes(17);
        let mut patterns: Vec<&str> = rules.iter().map(String::as_str).collect();
        patterns.push("vendor/**");
        let (_, warnings) = logged_warnings(|| matcher(&patterns));
        assert_eq!(warnings.len(), 1, "{warnings:#?}");
        let warning = &warnings[0];
        assert!(
            warning.contains(
                "deprioritize rules longer than 65536 bytes in total; 2 more rules skipped"
            ),
            "{warning}"
        );
        assert!(
            warning.contains("codegraph_core::deprioritize")
                && warning.contains("ignoring invalid deprioritize glob"),
            "{warning}"
        );
    }
}
