//! The glob of `affected --filter`, which names the files that count as tests
//! (upstream `60b0d7a9`, #3029).
//!
//! It is matched against the whole stored path, which always uses `/`:
//!
//! - A pattern without a `/` (`*_test.go`, `test_*.py`) matches the file name
//!   at any depth.
//! - One with a `/` (`e2e/*.spec.ts`, `tests/**/*.py`) matches from any folder
//!   boundary, as if it began with `**/`: `e2e/*.spec.ts` matches
//!   `apps/web/e2e/login.spec.ts` and not `xe2e/login.spec.ts`.
//! - A leading `/` or `./` anchors it at the project root.
//! - A trailing `/` (`tests/`) takes everything under that folder.
//!
//! `*` and `?` stay inside one folder, `**` crosses any number of folders, none
//! included, and a name that starts with a dot is matched like any other. A
//! `\` reads as `/`, the Windows separator, so `tests\*.py` is `tests/*.py` on
//! every platform: a stored path never holds a `\`, and the glob has no escape
//! character (`[*]` matches a literal `*`). A `[` that no `]` closes is
//! literal.
//!
//! Brackets and braces are read two ways, and a file matches when either
//! reading does: as glob syntax, `[abc]` a class and `{a,b}` alternatives, and
//! as the characters themselves, as picomatch also reads `[abc]`. So
//! `src/routes/[slug]/` names SvelteKit's `[slug]` folder, and a stored path
//! is its own filter. A glob with a brace that has no pair, an inverted range
//! (`[z-a]`) or braces nested too deeply to compile has the literal reading
//! only; picomatch does not stop on those either.
//!
//! The filter is read the way every path argument is ([`path_readings`]): with
//! its escapes of control characters decoded, and, when it holds any, also as
//! written, where each escape's `\` is a separator and its braces are literal,
//! so `src/a\u{000A}b.ts` also reads `src/a/u{000A}b.ts`. A file counts as a
//! test when any reading matches it.
//!
//! The filter is not trimmed. One that starts or ends with a CR or an LF is an
//! error: such a line break is all but always left over from a line read out
//! of a file, as `"$(cat file)"` keeps the CR of a CRLF line, while one inside
//! the glob names one in a stored name.

use std::borrow::Cow;

use anyhow::{Result, anyhow};
use codegraph_core::display::{escape_name, path_readings, unescape_name};
use globset::{GlobBuilder, GlobSet};

/// The length of an escape of a control character, `\u{XXXX}`.
const ESCAPE_LEN: usize = 8;

/// The line breaks a filter may not start or end with.
const LINE_BREAKS: [char; 2] = ['\r', '\n'];

/// A compiled `--filter`.
pub(crate) struct AffectedFilter {
    readings: Vec<Reading>,
}

/// One reading of the filter, compiled.
struct Reading {
    /// The glob as glob syntax, when it compiles, and with its brackets and
    /// braces literal; a file matches when either matches.
    globs: Vec<GlobSet>,
    /// The glob holds no `/`, so it is matched against the file name alone.
    file_name_only: bool,
}

impl AffectedFilter {
    /// Compile `filter`. One that starts or ends with a line break, or a glob
    /// too long to compile even with its brackets and braces literal, is an
    /// error that names it.
    pub(crate) fn parse(filter: &str) -> Result<Self> {
        let invalid =
            |why: &str| anyhow!("invalid --filter glob \"{}\": {why}", escape_name(filter));
        if filter.starts_with(LINE_BREAKS) || filter.ends_with(LINE_BREAKS) {
            return Err(invalid(
                "it starts or ends with a line break (CR or LF), such as the CR a line read from a file with CRLF line endings keeps",
            ));
        }
        let readings = path_readings(filter)
            .map(|reading| Reading::parse(&reading))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| invalid("too long to compile"))?;
        Ok(Self { readings })
    }

    /// Whether the stored path `file` counts as a test.
    pub(crate) fn matches(&self, file: &str) -> bool {
        self.readings.iter().any(|reading| reading.matches(file))
    }
}

impl Reading {
    /// `reading` compiled, or `None` when its literal glob does not compile.
    fn parse(reading: &str) -> Option<Self> {
        let glob = to_glob(reading, Brackets::Syntax);
        let literal = to_glob(reading, Brackets::Literal);
        let file_name_only = !glob.contains('/');
        let mut globs = Vec::with_capacity(2);
        if literal != glob {
            // A brace without its pair, an inverted range or braces nested too
            // deeply leave the literal glob alone.
            globs.extend(compile(glob).ok());
        }
        globs.push(compile(literal).ok()?);
        Some(Self {
            globs,
            file_name_only,
        })
    }

    fn matches(&self, file: &str) -> bool {
        let name = if self.file_name_only {
            file.rsplit('/').next().unwrap_or(file)
        } else {
            file
        };
        self.globs.iter().any(|glob| glob.is_match(name))
    }
}

/// `glob` shaped by the four rules of the module docs and compiled. A set
/// reports a regex that does not compile as an error, where the matcher of a
/// single glob panics.
fn compile(mut glob: String) -> Result<GlobSet, globset::Error> {
    if glob.ends_with('/') {
        glob.push_str("**");
    }
    if glob.contains('/') {
        glob = match glob.strip_prefix("./").or_else(|| glob.strip_prefix('/')) {
            Some(rooted) => rooted.trim_start_matches('/').to_string(),
            None if glob.starts_with("**/") => glob,
            None => format!("**/{glob}"),
        };
    }
    let glob = GlobBuilder::new(&glob)
        .literal_separator(true)
        .backslash_escape(false)
        .allow_unclosed_class(true)
        .build()?;
    GlobSet::new([glob])
}

/// How [`to_glob`] writes the brackets and braces of a reading.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Brackets {
    /// As glob syntax: `[abc]` a class, `{a,b}` alternatives.
    Syntax,
    /// As the characters themselves, each a class of one: `[[]`, `[]]`,
    /// `[{]`, `[}]`.
    Literal,
}

/// `reading` as a glob, with each `\` read as `/` and its brackets and braces
/// written as `brackets` says. An escape of a control character left in a
/// reading taken as written ([`escape_name`]) spells the name segment
/// `u{XXXX}`, so it becomes `/u[{]XXXX[}]`, whose braces are not a group of
/// alternatives.
fn to_glob(reading: &str, brackets: Brackets) -> String {
    let mut glob = String::with_capacity(reading.len());
    let mut rest = reading;
    while let Some(c) = rest.chars().next() {
        let mut len = c.len_utf8();
        match c {
            '\\' => {
                let escape = rest
                    .get(..ESCAPE_LEN)
                    .filter(|candidate| matches!(unescape_name(candidate), Cow::Owned(_)));
                if let Some(escape) = escape {
                    glob.push_str("/u[{]");
                    glob.push_str(&escape[3..7]);
                    glob.push_str("[}]");
                    len = ESCAPE_LEN;
                } else {
                    glob.push('/');
                }
            }
            '[' | ']' | '{' | '}' if brackets == Brackets::Literal => {
                glob.push('[');
                glob.push(c);
                glob.push(']');
            }
            c => glob.push(c),
        }
        rest = &rest[len..];
    }
    glob
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(filter: &str, file: &str) -> bool {
        AffectedFilter::parse(filter)
            .unwrap_or_else(|error| panic!("{filter}: {error}"))
            .matches(file)
    }

    #[test]
    fn a_pattern_without_a_slash_matches_the_file_name_at_any_depth() {
        assert!(matches("test_*.py", "test_a.py"));
        assert!(matches("test_*.py", "tests/unit/test_a.py"));
        assert!(!matches("test_*.py", "tests/unit/a_test.py"));
        // The whole name: no `.bak` file, nor a name the glob only starts.
        assert!(!matches("*.py", "tests/a.py.bak"));
        assert!(matches("*.py", "tests/.hidden.py"));
    }

    #[test]
    fn a_slash_pattern_matches_from_any_folder_boundary() {
        assert!(matches("e2e/*.spec.ts", "e2e/login.spec.ts"));
        assert!(matches("e2e/*.spec.ts", "apps/web/e2e/login.spec.ts"));
        assert!(!matches("e2e/*.spec.ts", "xe2e/login.spec.ts"));
        assert!(!matches("e2e/*.spec.ts", "e2e/flows/login.spec.ts"));
        assert!(matches("**/e2e/*.spec.ts", "apps/e2e/login.spec.ts"));
    }

    #[test]
    fn double_star_crosses_folders_and_matches_none() {
        assert!(matches("tests/**/*.py", "tests/a.py"));
        assert!(matches("tests/**/*.py", "tests/unit/deep/a.py"));
        assert!(matches("tests/**/*.py", "other/tests/a.py"));
        assert!(!matches("tests/*.py", "tests/unit/a.py"));
    }

    #[test]
    fn a_leading_slash_or_dot_slash_anchors_at_the_root() {
        for filter in [
            "/tests/*.py",
            "./tests/*.py",
            ".//tests/*.py",
            "//tests/*.py",
        ] {
            assert!(matches(filter, "tests/a.py"), "{filter}");
            assert!(!matches(filter, "other/tests/a.py"), "{filter}");
        }
        assert!(matches("/tests/**/*.py", "tests/unit/a.py"));
    }

    #[test]
    fn a_trailing_slash_takes_the_whole_folder() {
        assert!(matches("tests/", "tests/a.py"));
        assert!(matches("tests/", "other/tests/unit/a.py"));
        assert!(!matches("tests/", "tests.py"));
        assert!(!matches("tests/", "contests/a.py"));
        assert!(matches("/tests/", "tests/unit/a.py"));
        assert!(!matches("/tests/", "other/tests/a.py"));
    }

    #[test]
    fn a_backslash_reads_as_a_slash() {
        assert!(matches(r"tests\*.py", "other/tests/a.py"));
        assert!(!matches(r"tests\*.py", "tests/unit/a.py"));
        assert!(matches(r".\tests\*.py", "tests/a.py"));
        assert!(!matches(r".\tests\*.py", "other/tests/a.py"));
        assert!(matches(r"tests\", "tests/unit/a.py"));
        // No escape character: a class matches a literal metacharacter.
        assert!(matches("a[*].py", "a*.py"));
        assert!(!matches("a[*].py", "ab.py"));
    }

    #[test]
    fn an_unclosed_bracket_is_literal() {
        assert!(matches("src/c\u{1b}[2Jd.ts", "src/c\u{1b}[2Jd.ts"));
        assert!(matches("[draft", "notes/[draft"));
    }

    #[test]
    fn an_escaped_control_character_reads_both_ways() {
        let filter = r"src/a\u{000A}b.ts";
        assert!(matches(filter, "src/a\nb.ts"));
        assert!(matches(filter, "src/a/u{000A}b.ts"));
        assert!(!matches(filter, "src/a/u000Ab.ts"));
        // An escape of a character text output does not escape is no escape.
        assert!(matches(r"src/a\u{0041}b.ts", "src/a/u0041b.ts"));
    }

    #[test]
    fn brackets_and_braces_also_match_themselves() {
        assert!(matches("src/[id].ts", "src/[id].ts"));
        assert!(matches("src/[id].ts", "src/i.ts"));
        assert!(!matches("src/[id].ts", "src/[i].ts"));
        assert!(matches("src/[a-c].ts", "src/[a-c].ts"));
        assert!(matches("src/[a-c].ts", "src/b.ts"));
        assert!(matches("src/{a,b}.ts", "src/b.ts"));
        assert!(matches("src/{a,b}.ts", "src/{a,b}.ts"));
        assert!(!matches("src/{a,b}.ts", "src/{a}.ts"));
        assert!(matches("src/{id}.ts", "src/{id}.ts"));
        // A name without a `/`, at any depth; `*` and `?` stay wildcards.
        assert!(matches("[draft]*.md", "notes/[draft] one.md"));
        assert!(matches("{id}?.ts", "src/{id}1.ts"));
        // A `]` alone.
        assert!(matches("src/a]b.ts", "src/a]b.ts"));
    }

    #[test]
    fn a_wildcard_between_brackets_or_braces_is_literal_in_their_literal_reading() {
        let cases = [
            // `[*]` is the class of a `*`, or the name `[*]` itself.
            ("a[*].py", "a*.py", true),
            ("a[*].py", "a[*].py", true),
            ("a[*].py", "a[b].py", false),
            ("a[*].py", "a[].py", false),
            ("src/[?].ts", "src/?.ts", true),
            ("src/[?].ts", "src/[x].ts", false),
            ("pages/[*]/*.test.tsx", "pages/*/a.test.tsx", true),
            ("pages/[*]/*.test.tsx", "pages/[id]/a.test.tsx", false),
            ("pages/[*]/*.test.tsx", "pages/[...slug]/a.test.tsx", false),
            // A `]` first in a class is a member: the class ends at the next.
            ("a[]*].py", "a[]x].py", false),
            // The alternatives, or the name itself, with its commas and the
            // braces and brackets nested in it.
            ("{a*,b}", "axyz", true),
            ("{a*,b}", "{a*,b}", true),
            ("{a*,b}", "{axyz,b}", false),
            ("{a*,b}", "{a,b}", false),
            ("{a,{b*,c}}", "{a,{bxyz,c}}", false),
            ("{[*],x}", "{[ab],x}", false),
            // After a `[` or `{` that nothing closes every character is
            // literal, and the braces of an escape read as written close no
            // `[`.
            ("tests/{x*", "tests/{x*", true),
            ("tests/{x*", "tests/{xyz", false),
            (r"src/[a\u{000A}b.ts", "src/[a\nb.ts", true),
            (r"src/[a\u{000A}b.ts", "src/a000A}b.ts", false),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .filter(|(filter, file, expected)| matches(filter, file) != *expected)
            .collect();
        assert!(wrong.is_empty(), "(filter, file, expected): {wrong:?}");
    }

    #[test]
    fn a_glob_that_does_not_parse_or_compile_reads_literally() {
        for (filter, file) in [
            ("tests/{a,b", "tests/{a,b"),
            ("tests/a}", "tests/a}"),
            ("tests/[z-a].py", "tests/[z-a].py"),
            ("a{b.ts", "src/a{b.ts"),
            ("src/[z-a]*.ts", "src/[z-a]x.ts"),
        ] {
            assert!(matches(filter, file), "{filter} must match {file}");
        }
        assert!(!matches("tests/[z-a].py", "tests/z.py"));
        // Nested past the depth a regex compiles to.
        let deep = format!("{}a{}", "{".repeat(300), "}".repeat(300));
        assert!(matches(&deep, &deep));
    }

    #[test]
    fn a_glob_too_long_to_compile_names_itself() {
        let filter = format!("\u{1b}{}", "?".repeat(TOO_LONG));
        let error = AffectedFilter::parse(&filter)
            .err()
            .expect("a glob too long to compile");
        let message = error.to_string();
        let head: String = message.chars().take(60).collect();
        let tail: String = message
            .chars()
            .skip(message.chars().count().saturating_sub(60))
            .collect();
        assert!(
            message.starts_with("invalid --filter glob \"\\u{001B}???"),
            "{head}"
        );
        assert!(message.ends_with("?\": too long to compile"), "{tail}");
    }

    #[test]
    fn a_line_break_at_either_end_is_an_error_naming_it() {
        for (filter, shown) in [
            ("tests/\r", "tests/\\u{000D}"),
            ("tests/\r\n", "tests/\\u{000D}\\u{000A}"),
            ("\ntests/", "\\u{000A}tests/"),
            ("a\u{1b}b\n", "a\\u{001B}b\\u{000A}"),
        ] {
            let error = AffectedFilter::parse(filter)
                .err()
                .unwrap_or_else(|| panic!("{filter:?} parsed"));
            let message = error.to_string();
            assert!(
                message.starts_with(&format!("invalid --filter glob \"{shown}\": ")),
                "{message}"
            );
            assert!(message.contains("line break"), "{message}");
        }
    }

    #[test]
    fn a_line_break_inside_the_glob_is_kept() {
        assert!(matches("src/a\nb.ts", "src/a\nb.ts"));
        assert!(matches("a\r*.ts", "src/a\rb.ts"));
    }

    /// About twice as many `?` as one glob compiles to: each is a state of
    /// the regex, whose size is capped.
    const TOO_LONG: usize = 300_000;
}
