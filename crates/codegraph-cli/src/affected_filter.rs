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
//! `*` and `?` stay inside one folder. A `**` that is a whole folder name
//! crosses any number of folders, none included, and one beside other
//! characters, as in `tests/**.py`, is a `*`. A name that starts with a dot is
//! matched like any other. A `\` reads as `/`, the Windows separator, so
//! `tests\*.py` is `tests/*.py` on every platform: a stored path never holds a
//! `\`, and the glob has no escape character (`[*]` matches a literal `*`). A
//! `[` that no `]` closes is literal.
//!
//! Brackets and braces are read two ways, and a file matches when either
//! reading does: as glob syntax, `[abc]` a class, `[!abc]` or `[^abc]` one of
//! every other character but `/`, which it keeps inside one folder as `?`
//! is, and `{a,b}` alternatives; and as the characters themselves, as
//! picomatch also reads `[abc]`. Read as the
//! characters themselves, everything from a `[` or `{` to the `]` or `}` that
//! closes it is literal, a `*` or `?` inside included, and so is everything
//! after a `[` or `{` that nothing closes. So `src/routes/[slug]/` names
//! SvelteKit's `[slug]` folder, `[*]` a `*` or the name `[*]` itself, and a
//! stored path is its own filter. A glob with a brace that has no pair, an
//! inverted range (`[z-a]`) or braces nested too deeply to compile
//! ([`MAX_BRACE_DEPTH`]) has the literal reading only; picomatch does not stop
//! on those either.
//!
//! The filter is read the way every path argument is ([`path_readings`]): with
//! its escapes of control characters decoded, and, when it holds any, also as
//! written, where each escape's `\` is a separator and its braces are literal,
//! so `src/a\u{000A}b.ts` also reads `src/a/u{000A}b.ts`. A file counts as a
//! test when any reading matches it.
//!
//! The filter is not trimmed. One that ends with a CR or an LF is an error:
//! such a line break is all but always left over from a line read out of a
//! file, as `"$(cat file)"` keeps the CR of a CRLF line, and no stored name
//! ends with one, since a file whose name does is never indexed. A line break
//! anywhere else names one in a stored name, which can even start with one.

use std::borrow::Cow;

use anyhow::{Result, anyhow};
use codegraph_core::display::{escape_name, path_readings, unescape_name};
use globset::{GlobBuilder, GlobSet};

/// The length of an escape of a control character, `\u{XXXX}`.
const ESCAPE_LEN: usize = 8;

/// The line breaks a filter may not end with.
const LINE_BREAKS: [char; 2] = ['\r', '\n'];

/// How deep braces may nest for a reading to be compiled as glob syntax as
/// well as literally: globset refuses alternatives nested deeper, which keeps
/// its recursive compiling of them off the stack's limit, so deeper braces
/// are not handed to it. Within that depth the regex parser can still refuse
/// the regex they compile to: it refuses one nested more than 250 deep,
/// counting each group, alternation, concatenation, repetition and class on
/// the way in. A level of braces that holds one element, or a comma, is at
/// most two of those, so such braces compile up to this depth; a level that
/// holds a comma and a second element counts three times, so such braces
/// compile only up to 83 levels. Deeper, the reading keeps its literal glob
/// only, as any reading whose syntax does not compile does. A glob nests
/// braces two or three deep.
const MAX_BRACE_DEPTH: usize = 100;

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
    /// Compile `filter`. One that ends with a line break, or a glob too long
    /// to compile even with its brackets and braces literal, is an error that
    /// names it.
    pub(crate) fn parse(filter: &str) -> Result<Self> {
        let invalid =
            |why: &str| anyhow!("invalid --filter glob \"{}\": {why}", escape_name(filter));
        if filter.ends_with(LINE_BREAKS) {
            return Err(invalid(
                "it ends with a line break (CR or LF), such as the CR a line read from a file with CRLF line endings keeps",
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
        let glob = Glob::read(reading);
        let literal = glob.literal();
        let mut globs = Vec::with_capacity(2);
        if glob.brace_depth <= MAX_BRACE_DEPTH
            && let Some(syntax) = glob.syntax()
            && syntax != literal
        {
            // A brace without its pair, an inverted range or braces nested
            // too deeply for the regex parser leave the literal glob alone.
            globs.extend(compile(syntax, glob.has_slash).ok());
        }
        globs.push(compile(literal, glob.has_slash).ok()?);
        Some(Self {
            globs,
            file_name_only: !glob.has_slash,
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

/// `glob` shaped by the four rules of the module docs and compiled;
/// `has_slash` says whether the reading it was written from holds a `/`. A
/// set reports a regex that does not compile as an error, where the matcher
/// of a single glob panics.
fn compile(mut glob: String, has_slash: bool) -> Result<GlobSet, globset::Error> {
    if glob.ends_with('/') {
        glob.push_str("**");
    }
    if has_slash {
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

/// A character of a reading.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GlobChar {
    /// A character as the reading holds it, a `\` read as `/`.
    Char(char),
    /// A brace of an escape of a control character left in a reading taken
    /// as written ([`escape_name`]). The escape spells the name segment
    /// `u{XXXX}`, so its braces are never glob syntax.
    Brace(char),
}

impl GlobChar {
    fn char(self) -> char {
        match self {
            Self::Char(c) | Self::Brace(c) => c,
        }
    }
}

/// One reading as a glob: its characters, and the classes and pairs of braces
/// that glob syntax makes of them, found the way globset parses a glob.
struct Glob {
    chars: Vec<GlobChar>,
    /// For each `[` that opens a class and each `{` that opens a pair of
    /// braces, the index of the `]` or `}` that closes it.
    closes: Vec<Option<usize>>,
    /// The first `[` that no `]` closes.
    unclosed_class: Option<usize>,
    /// The first `[` or `{` that nothing closes.
    unclosed: Option<usize>,
    /// How deep the braces nest, outside classes.
    brace_depth: usize,
    /// Whether the reading holds a `/`, so it is matched against the whole
    /// path.
    has_slash: bool,
}

impl Glob {
    fn read(reading: &str) -> Self {
        let chars = glob_chars(reading);
        let mut closes = vec![None; chars.len()];
        let mut open_braces = Vec::new();
        let mut brace_depth = 0;
        let mut unclosed_class = None;
        let mut at = 0;
        while at < chars.len() {
            match chars[at] {
                // As in globset, no class opens after one that no `]` closes:
                // no `]` is left to close it.
                GlobChar::Char('[') if unclosed_class.is_none() => match class_end(&chars, at) {
                    Some(end) => {
                        closes[at] = Some(end);
                        // A brace in a class is one of its members.
                        at = end + 1;
                        continue;
                    }
                    None => unclosed_class = Some(at),
                },
                GlobChar::Char('{') => {
                    open_braces.push(at);
                    brace_depth = brace_depth.max(open_braces.len());
                }
                GlobChar::Char('}') => {
                    if let Some(open) = open_braces.pop() {
                        closes[open] = Some(at);
                    }
                }
                _ => {}
            }
            at += 1;
        }
        let unclosed = unclosed_class
            .into_iter()
            .chain(open_braces.first().copied())
            .min();
        let has_slash = chars.contains(&GlobChar::Char('/'));
        Self {
            chars,
            closes,
            unclosed_class,
            unclosed,
            brace_depth,
            has_slash,
        }
    }

    /// The glob as glob syntax, with the braces of an escape literal and each
    /// negated class leaving out a `/` too, or `None` when globset would not
    /// read it as [`Glob::read`] did: the `]` of an escape's literal brace,
    /// `[{]` or `[}]`, would close a `[` that nothing else closes.
    fn syntax(&self) -> Option<String> {
        if let Some(open) = self.unclosed_class
            && self.chars[open..]
                .iter()
                .any(|c| matches!(c, GlobChar::Brace(_)))
        {
            return None;
        }
        let mut glob = String::with_capacity(self.chars.len());
        let mut at = 0;
        while at < self.chars.len() {
            if let (GlobChar::Char('['), Some(end)) = (self.chars[at], self.closes[at]) {
                push_class(&mut glob, &self.chars[at..=end]);
                at = end + 1;
                continue;
            }
            match self.chars[at] {
                GlobChar::Brace(c) => push_literal(&mut glob, c),
                GlobChar::Char(c) => glob.push(c),
            }
            at += 1;
        }
        Some(glob)
    }

    /// The glob with its brackets and braces read as the characters
    /// themselves: everything from a `[` or `{` to the `]` or `}` that closes
    /// it is literal, and so is everything after a `[` or `{` that nothing
    /// closes. Elsewhere `*` and `?` stay wildcards.
    fn literal(&self) -> String {
        let mut glob = String::with_capacity(self.chars.len() * 3);
        let mut group_end = None;
        for (at, c) in self.chars.iter().enumerate() {
            if group_end.is_none_or(|end| at > end) {
                group_end = self.closes[at];
            }
            let literal = group_end.is_some_and(|end| at <= end)
                || self.unclosed.is_some_and(|open| at >= open);
            match c.char() {
                c @ ('[' | ']' | '{' | '}') => push_literal(&mut glob, c),
                c @ ('*' | '?') if literal => push_literal(&mut glob, c),
                c => glob.push(c),
            }
        }
        glob
    }
}

/// A character globset reads as glob syntax, written as a class of one,
/// which it reads as the character itself.
fn push_literal(glob: &mut String, c: char) {
    glob.push('[');
    glob.push(c);
    glob.push(']');
}

/// `class`, from its `[` to its `]`, as globset reads it, with an escape's
/// braces in it members as any character is. A negated one is written anew
/// with a `/` among its members: like `?`, it then stays inside one folder,
/// as picomatch's `[^...]` does, whichever class globset makes of it (with
/// the separator literal, globset leaves `/` out of every class itself). One
/// whose range is inverted is left as it is, for globset to report.
fn push_class(glob: &mut String, class: &[GlobChar]) {
    let negated = matches!(class.get(1), Some(GlobChar::Char('!' | '^')));
    let members = &class[1 + usize::from(negated)..class.len() - 1];
    match negated.then(|| class_ranges(members)).flatten() {
        Some(ranges) => push_negated_with_slash(glob, ranges),
        None => glob.extend(class.iter().map(|c| c.char())),
    }
}

/// The members of a class as globset reads them, as ranges: a `]` or a `-`
/// first is itself, a `-` last is itself, and a `-` between two characters
/// makes a range, which a further `-` and character extend. `None` for a
/// range whose end comes before its start, which globset reports.
fn class_ranges(members: &[GlobChar]) -> Option<Vec<(char, char)>> {
    let mut ranges: Vec<(char, char)> = Vec::with_capacity(members.len());
    let mut in_range = false;
    for (index, member) in members.iter().enumerate() {
        let c = member.char();
        if index == 0 && matches!(c, ']' | '-') {
            ranges.push((c, c));
        } else if in_range {
            // A range follows a member: the first one is always pushed.
            let range = ranges.last_mut()?;
            range.1 = c;
            if range.1 < range.0 {
                return None;
            }
            in_range = false;
        } else if c == '-' {
            in_range = true;
        } else {
            ranges.push((c, c));
        }
    }
    if in_range {
        ranges.push(('-', '-'));
    }
    Some(ranges)
}

/// The negated class of `ranges` and `/`, written so that globset reads
/// exactly those members: each range as globset read it, with a `]` taken
/// out of it and written first and a `-` taken out and written last, where
/// globset reads each as itself. globset matches a class against one byte
/// and writes each end of a range as its UTF-8 bytes, so the ranges are
/// neither sorted nor merged: a range merged from characters that are not
/// ASCII would leave out other bytes than they do. Taking a `-` or a `]` out
/// of a range leaves out the same bytes, since a range that holds one starts
/// at an ASCII character, and so does each of its pieces.
fn push_negated_with_slash(glob: &mut String, ranges: Vec<(char, char)>) {
    let ranges: Vec<(u32, u32)> = ranges
        .into_iter()
        .map(|(start, end)| (u32::from(start), u32::from(end)))
        .chain([(u32::from('/'), u32::from('/'))])
        .collect();
    let (dash, close) = (u32::from('-'), u32::from(']'));
    let (mut has_dash, mut has_close) = (false, false);
    let mut pieces = Vec::with_capacity(ranges.len() + 2);
    for (mut start, end) in ranges {
        for special in [dash, close] {
            if start <= special && special <= end {
                if start < special {
                    pieces.push((start, special - 1));
                }
                has_dash |= special == dash;
                has_close |= special == close;
                start = special + 1;
            }
        }
        if start <= end {
            pieces.push((start, end));
        }
    }
    let member = |code: u32| char::from_u32(code).expect("a member of the class is a char");
    glob.push_str("[!");
    if has_close {
        glob.push(']');
    }
    for (start, end) in pieces {
        glob.push(member(start));
        if end > start {
            glob.push('-');
            glob.push(member(end));
        }
    }
    if has_dash {
        glob.push('-');
    }
    glob.push(']');
}

/// The characters of `reading`, with each `\` read as `/`. An escape of a
/// control character left in a reading taken as written ([`escape_name`])
/// spells the name segment `u{XXXX}`, so it becomes `/u{XXXX}` with braces
/// that are no glob syntax.
fn glob_chars(reading: &str) -> Vec<GlobChar> {
    let mut chars = Vec::with_capacity(reading.len());
    let mut rest = reading;
    while let Some(c) = rest.chars().next() {
        let mut len = c.len_utf8();
        if c == '\\' {
            chars.push(GlobChar::Char('/'));
            let escape = rest
                .get(..ESCAPE_LEN)
                .filter(|candidate| matches!(unescape_name(candidate), Cow::Owned(_)));
            if let Some(escape) = escape {
                chars.push(GlobChar::Char('u'));
                chars.push(GlobChar::Brace('{'));
                chars.extend(escape[3..7].chars().map(GlobChar::Char));
                chars.push(GlobChar::Brace('}'));
                len = ESCAPE_LEN;
            }
        } else {
            chars.push(GlobChar::Char(c));
        }
        rest = &rest[len..];
    }
    chars
}

/// Where the class that the `[` at `open` opens closes, read as globset
/// reads a class: at the first `]` after it, but for one right after the `[`,
/// or after its `!` or `^`, which is a member.
fn class_end(chars: &[GlobChar], open: usize) -> Option<usize> {
    let mut first = open + 1;
    if matches!(chars.get(first), Some(GlobChar::Char('!' | '^'))) {
        first += 1;
    }
    if chars.get(first) == Some(&GlobChar::Char(']')) {
        first += 1;
    }
    let after = chars.get(first..)?;
    after
        .iter()
        .position(|c| *c == GlobChar::Char(']'))
        .map(|offset| first + offset)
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
        // A glob with a `/` read literally matches from any folder boundary
        // too, not only from the root.
        assert!(matches("routes/{id}/x.ts", "apps/web/src/routes/{id}/x.ts"));
        assert!(matches(
            "routes/[slug]/*.ts",
            "apps/web/src/routes/[slug]/x.ts"
        ));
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
            // The literal part starts at a `[` that nothing closes as it
            // does at a `{`, and at the first of two `{` that nothing
            // closes; a group nested in another ends no literal part, which
            // runs to the outer group's end.
            ("src/a[b*}", "src/a[bxyz}", false),
            ("src/{a*,{b", "src/{axyz,{b", false),
            ("src/{a,{b},c*}", "src/{a,{b},cxyz}", false),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .filter(|(filter, file, expected)| matches(filter, file) != *expected)
            .collect();
        assert!(wrong.is_empty(), "(filter, file, expected): {wrong:?}");
    }

    #[test]
    fn a_negated_class_matches_no_slash() {
        let cases = [
            ("lib/src[!x]a.ts", "lib/src/a.ts", false),
            ("lib/src[^x]a.ts", "lib/src/a.ts", false),
            ("lib/src[!x]a.ts", "lib/srcya.ts", true),
            ("lib/src[!x]a.ts", "lib/srcxa.ts", false),
            ("src/tests[!_]*/a.py", "src/tests/x/a.py", false),
            ("src/tests[!_]*/a.py", "src/testsX/a.py", true),
            ("src/e2e[^_]*/", "src/e2e/flows/a.ts", false),
            // An inverted range still leaves the literal reading alone.
            ("d/x[!z-a]y", "d/x[!z-a]y", true),
            ("d/x[!z-a]y", "d/xby", false),
            ("d/x[!z-a]y", "d/x1y", false),
            // A class read as written holds an escape's braces as members:
            // their `]` closes nothing.
            (r"src/[x\u{000A}].ts", "src/\n.ts", true),
            (r"src/[x\u{000A}].ts", "src/x000A}].ts", false),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .filter(|(filter, file, expected)| matches(filter, file) != *expected)
            .collect();
        assert!(wrong.is_empty(), "(filter, file, expected): {wrong:?}");
    }

    /// A class that is not negated is handed to globset as written, which
    /// leaves `/` out of it, a range across one (`[+-0]`) included, and reads
    /// a POSIX class in it (`[[:digit:]]`) as the characters it names.
    #[test]
    fn a_class_that_is_not_negated_is_globsets_reading() {
        let cases = [
            ("src/a[+-0]b.ts", "src/a.b.ts", true),
            ("src/a[+-0]b.ts", "src/a/b.ts", false),
            ("src/a[/]b.ts", "src/a/b.ts", false),
            ("src/v[[:digit:]].ts", "src/v1.ts", true),
            ("src/v[[:digit:]].ts", "src/vd].ts", false),
        ];
        let wrong: Vec<_> = cases
            .iter()
            .filter(|(filter, file, expected)| matches(filter, file) != *expected)
            .collect();
        assert!(wrong.is_empty(), "(filter, file, expected): {wrong:?}");
    }

    /// A negated class keeps the members globset reads in it, a `]` first or
    /// a `-` at either end included, and leaves out a `/` as well.
    #[test]
    fn a_negated_class_keeps_its_members_and_leaves_out_the_slash() {
        let mut wrong = Vec::new();
        for class in [
            "[!x]", "[!a-]", "[!-]", "[!]]", "[^-]", "[!]-a]", "[!]-]", "[!]a-]", "[^]a]",
            "[!--0]", "[!+--]", "[!a-c-e]", "[!!]", "[^^]", "[!.-0]", "[!/]", "[![]", "[!{},]",
            "[!*?]", "[!-a]", "[^-_]",
        ] {
            let glob = format!("d/x{class}y");
            let globset = GlobBuilder::new(&glob)
                .literal_separator(true)
                .backslash_escape(false)
                .build()
                .unwrap_or_else(|error| panic!("{glob}: {error}"))
                .compile_matcher();
            let filter = AffectedFilter::parse(&glob).unwrap_or_else(|error| panic!("{error}"));
            // No stored path holds a `\`, and on Windows globset reads one in
            // a path as `/`.
            let characters = (' '..='~').filter(|c| *c != '\\');
            for c in characters.chain(['\t', '\n', 'é']) {
                let file = format!("d/x{c}y");
                let expected = c != '/' && globset.is_match(&file);
                if filter.matches(&file) != expected {
                    wrong.push((class, c, expected));
                }
            }
        }
        assert!(wrong.is_empty(), "(class, character, expected): {wrong:?}");
    }

    /// A negated class leaves out every byte that globset's own reading of
    /// it leaves out, and `/` as well. globset matches a class against one
    /// byte and writes each end of a range as its UTF-8 bytes, so the bytes
    /// a class leaves out hang on how its members are written: consecutive
    /// characters that are not ASCII, a range across a `-` or a `]`, a `]`
    /// first and a `-` at either end. Every byte is asked at the class's
    /// place, in a path that need not be UTF-8.
    #[cfg(unix)]
    #[test]
    fn a_negated_class_leaves_out_the_bytes_of_its_own_reading_and_the_slash() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;

        let mut wrong = Vec::new();
        for class in [
            "[^аб]",
            "[!èé]",
            "[^éê]",
            "[!αβ]",
            "[^一丁]",
            "[!😀😁]",
            "[^\u{7f}\u{80}]",
            "[!ÿĀ]",
            "[^а-ӿҀ]",
            "[!бва]",
            "[!+-0]",
            "[^Z-a]",
            "[!!-é]",
            "[^,-~]",
            "[!]é]",
            "[^]-a]",
            "[!]-]",
            "[!-é]",
            "[^é-]",
            "[!-аб-]",
            "[!a-]",
            "[^-]",
            "[!]]",
            "[!--0]",
            "[!+--]",
            "[!a-c-e]",
        ] {
            let glob = format!("d/x{class}y");
            let read = Glob::read(&glob);
            let written = read.syntax().expect("a glob without an escape");
            let compiled = |glob: &str| {
                compile(glob.to_string(), read.has_slash)
                    .unwrap_or_else(|error| panic!("{glob}: {error}"))
            };
            let (own, new) = (compiled(&glob), compiled(&written));
            for byte in 0..=u8::MAX {
                let file = [b'd', b'/', b'x', byte, b'y'];
                let file = Path::new(OsStr::from_bytes(&file));
                let expected = byte != b'/' && own.is_match(file);
                if new.is_match(file) != expected {
                    wrong.push((class, written.clone(), byte, expected));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "(class, written, byte, expected): {wrong:?}"
        );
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

    /// Braces of one element per level nested 100 deep are still
    /// alternatives; one level more and the glob is not compiled as glob
    /// syntax at all, only read literally. Braces whose levels each hold a
    /// comma and a second element stop compiling sooner, at 83 levels, as
    /// `MAX_BRACE_DEPTH` says.
    #[test]
    fn braces_nested_more_than_100_deep_read_literally_only() {
        let nested = |depth: usize| format!("{}a{}", "{".repeat(depth), "}".repeat(depth));
        assert!(matches(&nested(100), "a"));
        assert!(matches(&nested(100), &nested(100)));
        assert!(!matches(&nested(101), "a"));
        assert!(matches(&nested(101), &nested(101)));
        let with_commas = |depth: usize| format!("{}a{}", "{a,".repeat(depth), "}".repeat(depth));
        assert!(matches(&with_commas(100), "a"));
        assert!(!matches(&with_commas(101), "a"));
        let crowded = |depth: usize| format!("{}a{}", "{a,b".repeat(depth), "}".repeat(depth));
        assert!(matches(&crowded(83), "a"));
        assert!(!matches(&crowded(84), "a"));
        // The depth is how deep braces nest, not how many there are.
        assert!(matches(&"{a}".repeat(201), &"a".repeat(201)));
        // Braces in a class are members, and nest nothing.
        let in_class = format!("[{}]{{a,b}}", "{".repeat(201));
        assert!(matches(&in_class, "{a"));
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
    fn a_line_break_at_the_end_is_an_error_naming_it() {
        for (filter, shown) in [
            ("tests/\r", "tests/\\u{000D}"),
            ("tests/\r\n", "tests/\\u{000D}\\u{000A}"),
            ("a\u{1b}b\n", "a\\u{001B}b\\u{000A}"),
        ] {
            let error = AffectedFilter::parse(filter)
                .err()
                .unwrap_or_else(|| panic!("{filter:?} parsed"));
            let message = error.to_string();
            assert!(
                message.starts_with(&format!(
                    "invalid --filter glob \"{shown}\": it ends with a line break (CR or LF), "
                )),
                "{message}"
            );
        }
    }

    #[test]
    fn a_line_break_inside_the_glob_is_kept() {
        assert!(matches("src/a\nb.ts", "src/a\nb.ts"));
        assert!(matches("a\r*.ts", "src/a\rb.ts"));
    }

    /// A stored name can start with a line break, so a glob that does names
    /// it.
    #[test]
    fn a_line_break_at_the_start_is_part_of_the_glob() {
        assert!(matches("\ntests/", "\ntests/a.py"));
        assert!(!matches("\ntests/", "tests/a.py"));
        assert!(matches("\r*.ts", "src/\ra.ts"));
    }

    /// About twice as many `?` as one glob compiles to: each is a state of
    /// the regex, whose size is capped.
    const TOO_LONG: usize = 300_000;
}
