//! Static source guard (all platforms): every git the shipped crates start
//! comes from `codegraph_watch::git_command`.
//!
//! A repository's own configuration can name programs for git to run (an
//! fsmonitor hook, an upload-pack program for a lazy fetch, a pager);
//! `git_command` turns them off, keeps git from prompting and from writing
//! optional locks, and closes its stdin. A `Command::new(` in code (not in a
//! comment or a string) whose line names `"git"` or `git_program` outside a
//! comment bypasses that, so this test reads the source, as
//! `console_window_guard.rs` does: each such line must lie in
//! `git_command` in `codegraph-watch/src/git.rs`, or carry a
//! `git-hardening-guard:` comment within the two lines above it saying why.
//! Test code is skipped item by item: an item under `#[cfg(test)]` or
//! `#[cfg(all(test, …))]` is left out up to its closing brace, its `;`, or
//! the `,` that ends a field, variant, parameter or match arm, never past the
//! end of the block it sits in, and the scan goes on after it. An item under
//! `#[cfg(any(test, …))]` ships wherever its other condition holds, so it is
//! scanned.

use std::fs;
use std::path::{Path, PathBuf};

/// The crates whose code ships in the `codegraph` binary.
const GUARDED_CRATES: &[&str] = &[
    "codegraph-watch",
    "codegraph-daemon",
    "codegraph-mcp",
    "codegraph-ui",
    "codegraph-store",
    "codegraph-resolve",
    "codegraph-graph",
    "codegraph-extract",
    "codegraph-core",
    "codegraph-cli",
];

/// The one file allowed to start git, and the function in it that does.
const BUILDER_FILE: &str = "codegraph-watch/src/git.rs";
const BUILDER_FN: &str = "fn git_command(";

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// `source` with the contents of comments, string literals and character
/// literals blanked to spaces, line breaks kept, so braces, brackets and
/// semicolons count only where they are code.
fn code_only(source: &str) -> String {
    masked(source, false)
}

/// `source` with only its comments blanked to spaces, line breaks kept: the
/// code and its literals, where a `"git"` is.
fn without_comments(source: &str) -> String {
    masked(source, true)
}

/// `source` with comments blanked, and string and character literals too
/// unless `keep_literals`.
fn masked(source: &str, keep_literals: bool) -> String {
    let chars = source.chars().collect::<Vec<_>>();
    let mut out = String::with_capacity(source.len());
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let literal = |c: char| if keep_literals { c } else { blank(c) };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(chars[i]));
                    i += 1;
                }
            }
        } else if c == 'r' && matches!(next, Some('"' | '#')) && starts_a_literal(&chars, i) {
            // A raw string `r"…"` or `r#"…"#` (and `br…` or `cr…`, whose
            // prefix is code).
            let mut hashes = 0;
            let mut j = i + 1;
            while chars.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if chars.get(j) != Some(&'"') {
                out.push(c);
                i += 1;
                continue;
            }
            for &c in &chars[i..=j] {
                out.push(literal(c));
            }
            i = j + 1;
            while i < chars.len() {
                if chars[i] == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
                    for &c in &chars[i..=i + hashes] {
                        out.push(literal(c));
                    }
                    i += hashes + 1;
                    break;
                }
                out.push(literal(chars[i]));
                i += 1;
            }
        } else if c == '"' {
            out.push(literal(c));
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    out.push(literal('\\'));
                    i += 1;
                }
                if i < chars.len() {
                    out.push(literal(chars[i]));
                    i += 1;
                }
            }
            out.push(literal('"'));
            i += 1;
        } else if c == '\'' {
            // A character literal (`'x'`, `'\n'`, `'\u{1f}'`), not a lifetime.
            let end = if next == Some('\\') {
                (i + 3..chars.len()).find(|&j| chars[j] == '\'')
            } else if chars.get(i + 2) == Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            match end {
                Some(end) => {
                    for &c in &chars[i..=end] {
                        out.push(literal(c));
                    }
                    i = end + 1;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

/// Whether the `r` at `index` starts a raw string literal (`r"…"`, a raw
/// byte string `br"…"` or a raw C string `cr"…"`) rather than ending an
/// identifier.
fn starts_a_literal(chars: &[char], index: usize) -> bool {
    let word = |at: Option<usize>| {
        at.and_then(|at| chars.get(at))
            .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    };
    let before = index.checked_sub(1);
    !word(before)
        || (before.is_some_and(|at| matches!(chars[at], 'b' | 'c'))
            && !word(before.and_then(|at| at.checked_sub(1))))
}

/// Whether the trimmed line starts with an attribute that compiles what
/// follows only into tests: `#[cfg(test)]` or `#[cfg(all(test, …))]`. An
/// `any(test, …)` item also ships wherever its other condition holds.
fn is_test_attribute(trimmed: &str) -> bool {
    trimmed.starts_with("#[cfg(test)]")
        || trimmed
            .strip_prefix("#[cfg(all(test")
            .is_some_and(|rest| rest.trim_start().starts_with([',', ')']))
}

/// Whether the item whose code starts with `text` declares something (`fn`,
/// `impl`, `struct`, a `let` statement, …): a `,` before its first `{`
/// separates generics, where-clause bounds or a pattern's parts instead of
/// ending it. A field, variant, parameter or match arm cannot start with
/// these keywords.
fn is_declaration(text: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "async", "const", "enum", "extern", "fn", "impl", "let", "mod", "static", "struct",
        "trait", "type", "unsafe", "use",
    ];
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = text.trim_start();
    if let Some(after) = rest.strip_prefix("pub")
        && !after.starts_with(is_word)
    {
        rest = after.trim_start();
        if let Some(group) = rest.strip_prefix('(') {
            rest = group
                .split_once(')')
                .map_or("", |(_, tail)| tail)
                .trim_start();
        }
    }
    let word = rest.split(|c: char| !is_word(c)).next().unwrap_or_default();
    KEYWORDS.contains(&word)
}

/// The line after the last line of the item that starts on line `start` (of
/// `code`, as [`code_only`] leaves it), at column `column`. The item ends on
/// the line where its braces close again, where a `;` outside any bracket
/// ends it before a `{`, or, unless it is a declaration
/// ([`is_declaration`]), where a `,` outside any bracket does: a field, a
/// struct-literal field, an enum variant, a parameter or a match arm. A `}`,
/// `)` or `]` that would close the block the item sits in ends it before
/// that line.
fn item_end(code: &[&str], start: usize, column: usize) -> usize {
    let mut braces = 0usize;
    let mut brackets = 0usize;
    let mut opened = false;
    let first = code.get(start).and_then(|line| line.get(column..));
    let commas_end = !is_declaration(first.unwrap_or_default());
    for (index, line) in code.iter().enumerate().skip(start) {
        let text = if index == start {
            line.get(column..).unwrap_or_default()
        } else {
            line
        };
        for c in text.chars() {
            match c {
                '{' => {
                    braces += 1;
                    opened = true;
                }
                '}' if braces == 0 => return index,
                '}' => braces -= 1,
                '(' | '[' => brackets += 1,
                ')' | ']' if brackets == 0 => return index,
                ')' | ']' => brackets -= 1,
                ';' if !opened && braces == 0 && brackets == 0 => return index + 1,
                ',' if commas_end && !opened && braces == 0 && brackets == 0 => {
                    return index + 1;
                }
                _ => {}
            }
            if opened && braces == 0 {
                return index + 1;
            }
        }
    }
    code.len()
}

/// The lines (0-based, half-open ranges) of every item compiled only into
/// tests, each from its first attribute.
fn test_items(code: &[&str]) -> Vec<(usize, usize)> {
    let mut items = Vec::new();
    let mut index = 0;
    while index < code.len() {
        let trimmed = code[index].trim_start();
        if !is_test_attribute(trimmed) {
            index += 1;
            continue;
        }
        // The attribute ends at its closing `]`; the item follows on the same
        // line, or on the next line that is no attribute and not blank.
        let indent = code[index].len() - trimmed.len();
        let mut depth = 0usize;
        let mut close = trimmed.len();
        for (offset, c) in trimmed.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        close = offset + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let (start, column) = if trimmed[close..].trim().is_empty() {
            let mut next = index + 1;
            while next < code.len() && {
                let line = code[next].trim();
                line.is_empty() || line.starts_with("#[")
            } {
                next += 1;
            }
            (next, 0)
        } else {
            (index, indent + close)
        };
        if start >= code.len() {
            break;
        }
        // `end` is `index` when the item closes its block on the attribute's
        // own line: nothing is skipped.
        let end = item_end(code, start, column);
        items.push((index, end));
        index = end.max(index + 1);
    }
    items
}

/// The lines (half-open) of `fn git_command(` in `code`, the builder's body
/// included.
fn builder_lines(code: &[&str]) -> Option<(usize, usize)> {
    let start = code.iter().position(|line| line.contains(BUILDER_FN))?;
    Some((start, item_end(code, start, 0)))
}

/// Each line outside test code that starts git with a `Command::new(` other
/// than the builder's and says no `git-hardening-guard:` reason, as
/// `path:line`; and how many such starts there are in all.
fn unhardened_spawns(source: &str, label: &str) -> (Vec<String>, usize) {
    let masked = code_only(source);
    let code = masked.lines().collect::<Vec<_>>();
    let uncommented = without_comments(source);
    let named = uncommented.lines().collect::<Vec<_>>();
    let lines = source.lines().collect::<Vec<_>>();
    let skipped = test_items(&code);
    let builder = (label.replace('\\', "/") == BUILDER_FILE)
        .then(|| builder_lines(&code))
        .flatten();
    let mut unhardened = Vec::new();
    let mut seen = 0;
    for index in 0..lines.len() {
        // The start must be code, with comments and literals blanked; the
        // names must be code or a literal, with only comments blanked, since
        // `"git"` is itself a literal. Nothing is cut at a `//`, which may sit
        // in a string.
        let starts = code
            .get(index)
            .is_some_and(|code| code.contains("Command::new("));
        let names = named
            .get(index)
            .is_some_and(|line| line.contains("\"git\"") || line.contains("git_program"));
        if !(starts && names) {
            continue;
        }
        if skipped
            .iter()
            .any(|&(first, end)| (first..end).contains(&index))
        {
            continue;
        }
        seen += 1;
        let in_builder = builder.is_some_and(|(first, end)| (first..end).contains(&index));
        let justified = lines[index.saturating_sub(2)..index]
            .iter()
            .any(|above| above.contains("git-hardening-guard:"));
        if !in_builder && !justified {
            unhardened.push(format!("{label}:{}", index + 1));
        }
    }
    (unhardened, seen)
}

#[test]
fn every_shipped_git_comes_from_the_hardened_builder() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/ directory")
        .to_path_buf();
    let mut seen = 0;
    let mut unhardened = Vec::new();
    for name in GUARDED_CRATES {
        let mut sources = Vec::new();
        rust_sources(&crates.join(name).join("src"), &mut sources);
        sources.sort();
        for path in sources {
            let source = fs::read_to_string(&path).unwrap();
            let label = path
                .strip_prefix(&crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let (found, count) = unhardened_spawns(&source, &label);
            seen += count;
            unhardened.extend(found);
        }
    }
    assert!(seen > 0, "the guard found no git to check");
    assert!(
        unhardened.is_empty(),
        "these lines start git without `codegraph_watch::git_command`, so a \
         repository's fsmonitor hook or lazy fetch can run; build the command \
         with `git_command`, or add a `git-hardening-guard:` comment saying \
         why not:\n{}",
        unhardened.join("\n")
    );
}

#[test]
fn the_guard_skips_test_items_one_by_one() {
    let source = "\
#[cfg(test)]
mod t {
    const OPEN: &str = \"}\";
    fn f() { let _ = Command::new(\"git\"); }
}
fn g() {
    let _ = Command::new(\"git\");
}
#[cfg(test)]
pub(crate) static LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());
fn h() {
    let _ = Command::new(git_program());
}
#[cfg(all(test, unix))]
#[test]
fn t2(x: [u8; 4]) {
    let _ = Command::new(\"git\");
}
#[cfg(any(test, feature = \"x\"))] fn t3() { let _ = Command::new(\"git\"); }
fn k() {
    // git-hardening-guard: a test's own repository.
    let _ = Command::new(\"git\");
}
struct S {
    #[cfg(test)]
    field: u8,
}
fn after_field() {
    let _ = Command::new(\"git\");
}
#[cfg(all(testing, unix))]
fn t5() {
    let _ = Command::new(\"git\");
}
";
    let (found, seen) = unhardened_spawns(source, "x.rs");
    // `any(test, …)` also holds outside tests, and `testing` is another cfg:
    // `t3` and `t5` ship.
    assert_eq!(
        found,
        ["x.rs:7", "x.rs:12", "x.rs:19", "x.rs:29", "x.rs:33"]
    );
    assert_eq!(seen, 6);
}

/// A `//` inside a string literal (a URL) starts no comment: a git started
/// later on the same line is still listed. One named only in a comment
/// starts nothing.
#[test]
fn a_string_holding_two_slashes_hides_no_git_start() {
    let source = "\
fn f() {
    let _ = (\"https://example.invalid/r.git\", std::process::Command::new(\"git\"));
}
fn g() {
    // Command::new(\"git\") in a comment starts nothing.
    let _ = 1;
}
";
    let (found, seen) = unhardened_spawns(source, "x.rs");
    assert_eq!(found, ["x.rs:2"]);
    assert_eq!(seen, 1);
}

/// A line that starts another program and names `git_program` or `"git"`
/// only in its trailing comment starts no git. A name after a string holding
/// `//` is still code.
#[test]
fn a_name_only_in_a_trailing_comment_starts_no_git() {
    let source = "\
fn f() {
    let _ = std::process::Command::new(\"sh\"); // unlike git_program, sh is fine
}
fn g() {
    let _ = std::process::Command::new(\"cargo\"); // not \"git\"
}
fn h() {
    let _ = (\"https://example.invalid/a\", std::process::Command::new(git_program()));
}
";
    let (found, seen) = unhardened_spawns(source, "x.rs");
    assert_eq!(found, ["x.rs:8"]);
    assert_eq!(seen, 1);
}

/// A raw string ends at its first closing quote whatever its prefix, byte
/// (`br`) or C string (`cr`), and a backslash in it escapes nothing; a C
/// string `c"…"` escapes as a plain one does. A git started on the next line
/// is still listed.
#[test]
fn a_prefixed_string_ending_in_a_backslash_hides_no_git_start() {
    let cases = [
        ("a raw byte string", "br\"\\\""),
        ("a raw C string", "cr\"\\\""),
        ("a raw C string with hashes", "cr#\"\\\"#"),
        ("a C string", "c\"\\\\\""),
    ];
    let mut failures = Vec::new();
    for (label, literal) in cases {
        let source = format!(
            "fn f() {{\n    let _ = {literal};\n    let _ = std::process::Command::new(\"git\");\n}}\n"
        );
        let (found, seen) = unhardened_spawns(&source, "x.rs");
        if found != ["x.rs:3"] || seen != 1 {
            failures.push(format!("{label}: listed {found:?} of {seen}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A test-only field, struct-literal field, enum variant, parameter or match
/// arm ends at its `,`, or before the `}` or `)` of the block it sits in when
/// it is the last one: the skip never runs on into the shipped code after it.
/// A test-only `fn` still ends at its body's `}` though commas come first.
#[test]
fn a_test_field_variant_parameter_or_arm_ends_where_it_does() {
    let cases = [
        (
            "a struct-literal field",
            "\
fn build() -> S {
    S {
        a: 1,
        #[cfg(test)]
        gate: None,
    }
}
fn after() {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:9"],
        ),
        (
            "a field on the attribute's line",
            "\
struct S {
    #[cfg(test)] gate: Option<u8>,
}
fn after() {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:5"],
        ),
        (
            "an enum variant",
            "\
enum E {
    A,
    #[cfg(test)]
    B(u8),
}
fn after() {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:7"],
        ),
        (
            "a last field with no comma",
            "\
fn build() -> S {
    S {
        a: 1,
        #[cfg(test)]
        gate: None
    }
}
fn after() {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:9"],
        ),
        (
            "a last parameter with no comma",
            "\
fn f(
    a: u8,
    #[cfg(test)]
    b: u8
) {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:6"],
        ),
        (
            "a match arm",
            "\
fn f(x: u8) -> u8 {
    match x {
        #[cfg(test)]
        1 => 2,
        _ => {
            let _ = Command::new(\"git\");
            0
        }
    }
}
",
            vec!["x.rs:6"],
        ),
        (
            "a test fn with generics and a where clause",
            "\
#[cfg(test)]
pub(crate) fn helper<A, B>(a: A, b: B)
where
    A: Clone,
{
    let _ = Command::new(\"git\");
}
fn after() {
    let _ = Command::new(\"git\");
}
",
            vec!["x.rs:9"],
        ),
    ];
    let mut failures = Vec::new();
    for (label, source, expected) in cases {
        let (found, _) = unhardened_spawns(source, "x.rs");
        if found != expected {
            failures.push(format!("{label}: listed {found:?}, expected {expected:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_guard_allows_only_the_builder_in_git_rs() {
    let source = "\
pub fn git_command(dir: &Path) -> Command {
    let mut command = Command::new(git_program());
    command.current_dir(dir);
    command
}
fn other() {
    let _ = Command::new(\"git\");
}
";
    let (found, _) = unhardened_spawns(source, BUILDER_FILE);
    assert_eq!(found, [format!("{BUILDER_FILE}:7")]);
    let (found, _) = unhardened_spawns(source, "codegraph-ui/src/api/trails.rs");
    assert_eq!(
        found,
        [
            "codegraph-ui/src/api/trails.rs:2",
            "codegraph-ui/src/api/trails.rs:7"
        ]
    );
}

#[test]
fn code_only_blanks_strings_chars_and_comments() {
    let code = code_only(
        "let a = \"{\\\"}\"; // {\nlet b = '{'; let q = '\\''; let c: &'static str = r#\"}\"#; /* { */\n",
    );
    assert_eq!(code.matches(['{', '}']).count(), 0, "{code:?}");
    assert_eq!(code.lines().count(), 2);
    assert!(code.contains("'static"), "{code:?}");
}
