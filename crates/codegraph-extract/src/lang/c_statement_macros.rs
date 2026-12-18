//! C macro calls in statement position: an iterator macro followed by its
//! block (upstream #1346 `blankCStatementMacroCalls`), a block macro in
//! capitals (`cbd9817f`), and the macro's name kept as a statement where one
//! can stand (#3172 `cStatementLines`).

use super::c_mask;

/// Words that lead a control statement, never a macro.
const C_STMT_MACRO_KEYWORDS: [&str; 8] = [
    "if", "while", "for", "switch", "return", "do", "else", "sizeof",
];

/// How many lines after its head a wrapped macro call may close on.
const CONTINUATION_LINES: usize = 5;

/// What an open brace holds, for [`c_statement_lines`]; a `(` or `[` is held
/// as its offset.
const C_BLOCK: isize = -1;
const C_OTHER_BRACES: isize = -2;

/// Can a statement follow this code byte, inside a block? (After `)`, a
/// macro written without its `;`.)
fn statement_follows(byte: Option<u8>) -> bool {
    matches!(byte, Some(b';' | b'{' | b'}' | b':' | b')'))
}

/// Whether `window` ends in `if`, `for`, `while` or `switch` and blanks,
/// the word at a boundary (upstream `\b(?:if|for|while|switch)\s*$`).
fn ends_in_control_word(window: &[u8]) -> bool {
    let mut end = window.len();
    while end > 0 && matches!(window[end - 1], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        end -= 1;
    }
    [&b"if"[..], b"for", b"while", b"switch"]
        .iter()
        .any(|word| {
            window[..end].ends_with(word)
                && (end == word.len() || !c_mask::is_word(window[end - word.len() - 1]))
        })
}

/// Whether `window` ends in `else` or `do` at a boundary (upstream
/// `(?:^|\W)(?:else|do)$`).
fn ends_in_else_or_do(window: &[u8]) -> bool {
    [&b"else"[..], b"do"].iter().any(|word| {
        window.ends_with(word)
            && (window.len() == word.len()
                || !c_mask::is_word(window[window.len() - word.len() - 1]))
    })
}

/// Which lines of a C file start a statement of a function body, given the
/// file's code ([`c_mask::code`]: directives and comments are spaces)
/// (upstream `cStatementLines`). A brace opens a block after a function or
/// control head, or where a statement could start inside another block;
/// `= {`, `struct s {` and `enum {` hold no statements, and neither do
/// parentheses. A line that is the body of an `if`, a `for`, an `else` or the
/// like is left out: a `;` there would end the body, and leave the `else` or
/// `while` after the block with nothing to belong to.
///
/// Linear: each byte is read once, the two look-backs read at most ten and
/// five bytes, and each bracket is pushed and popped once.
fn c_statement_lines(code: &[u8]) -> Vec<bool> {
    let mut statements = Vec::new();
    let mut open: Vec<isize> = Vec::new();
    let mut line = 0usize;
    let mut at_line_start = true;
    let mut prev: Option<usize> = None;
    // Whether the `)` at `prev` closes a control head, whose body comes next.
    let mut after_control_head = false;
    let byte_at = |at: Option<usize>| at.map(|at| code[at]);
    for (index, &byte) in code.iter().enumerate() {
        c_mask::step(1);
        if byte == b'\n' {
            line += 1;
            at_line_start = true;
            continue;
        }
        if matches!(byte, b' ' | b'\t' | b'\r') {
            continue;
        }
        let top = open.last().copied();
        if at_line_start {
            at_line_start = false;
            if statements.len() <= line {
                statements.resize(line + 1, false);
            }
            statements[line] =
                top == Some(C_BLOCK) && !after_control_head && statement_follows(byte_at(prev));
        }
        after_control_head = false;
        match byte {
            b'(' | b'[' => open.push(index as isize),
            b')' | b']' => {
                if let Some(top) = top.filter(|&top| top >= 0) {
                    open.pop();
                    let top = top as usize;
                    after_control_head = ends_in_control_word(&code[top.saturating_sub(10)..top]);
                }
            }
            b'{' => {
                let previous = byte_at(prev);
                let opens_block = previous == Some(b'(')
                    || (previous == Some(b')') && top.is_none())
                    || (top == Some(C_BLOCK)
                        && (statement_follows(previous)
                            || prev.is_some_and(|prev| {
                                ends_in_else_or_do(&code[prev.saturating_sub(4)..=prev])
                            })));
                open.push(if opens_block { C_BLOCK } else { C_OTHER_BRACES });
            }
            b'}' => {
                while let Some(popped) = open.pop() {
                    if popped < 0 {
                        break;
                    }
                }
            }
            _ => {}
        }
        prev = Some(index);
    }
    statements
}

/// Where [`scan_close`] stopped.
enum Close {
    /// At the `)` that closes the call.
    At(usize),
    /// At the line's end, this many parentheses still open.
    Open(usize),
    /// At a `;`, `{` or `}` of a continuation line.
    Bail,
}

/// Read `line` from `from` for the `)` that closes a call, `depth`
/// parentheses already open (string and character literals skipped). A
/// `;`, `{` or `}` stops a continuation line's read (`bail_on_terminators`).
fn scan_close(line: &[u8], from: usize, mut depth: usize, bail_on_terminators: bool) -> Close {
    let mut at = from;
    while at < line.len() {
        c_mask::step(1);
        let byte = line[at];
        if byte == b'"' || byte == b'\'' {
            at += 1;
            while at < line.len() && line[at] != byte {
                c_mask::step(1);
                if line[at] == b'\\' {
                    at += 1;
                }
                at += 1;
            }
            at += 1;
            continue;
        }
        if bail_on_terminators && matches!(byte, b';' | b'{' | b'}') {
            return Close::Bail;
        }
        if byte == b'(' {
            depth += 1;
        } else if byte == b')' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Close::At(at);
            }
        }
        at += 1;
    }
    Close::Open(depth)
}

/// Blank a C macro call in statement position: an iterator macro followed
/// by its block — `ql_foreach(iter, &arena->tcache_ql, link) { … }`
/// (jemalloc), `list_for_each_entry(pos, head, member) { … }` (the Linux
/// kernel) — or an all-caps block macro, `ATOMIC_BLOCK(NVIC_PRIO_MAX) {`
/// (betaflight). A call followed by a brace block is no C statement, so
/// tree-sitter-c recovers at every use, often by reading `name(args) { … }`
/// as a K&R function nested in the one around it. Blanking the call leaves
/// the block as a bare compound statement.
///
/// A statement of a function body keeps the macro's name, as `name;`
/// ([`c_statement_lines`]): the function still uses the macro (`TEST_CONTEXT("…")
/// {` in redis, `XXH_ASSERT(c)` in xxhash, which writes no `;`), and that is
/// how a change to the macro reaches it. Anywhere else (an initializer, a
/// struct body, another macro's arguments, the body of a control statement)
/// a `;` would be the error the blank avoids, so the whole call goes.
///
/// Matched tightly (C only): the call is indented (a column-0 `name(args) {`
/// is an implicit-int function definition); its name is lowercase or all
/// capitals, never a control keyword, and never PascalCase (a constructor,
/// if the file is C++); its parentheses close on its line, or within five
/// lines with no `;`, `{` or `}` on the way (string literals skipped); after
/// them comes `{`, or the line ends and the next line of code starts with a
/// letter, `_` or `{`.
///
/// A blank whose bytes hold a character other than ASCII before code on the
/// same line is not made: spaces would move that code's UTF-16 column.
///
/// Linear: each line is matched once, and a head's scan reads its own line
/// and at most five more, then the blank lines up to the next line of code,
/// so each line is read by at most six heads' scans; the statement lines are
/// read once per file, and each blanked byte is written once.
pub(crate) fn blank_c_statement_macro_calls(source: &str) -> String {
    c_mask::with_raw_strings_masked(source, blank_statement_macro_calls)
}

/// The name and `(` of a statement macro's head on `line` (upstream
/// `^[ \t]+([a-z_][a-z0-9_]*|[A-Z_][A-Z0-9_]*)[ \t]*\(`): indentation, a
/// name all lowercase or all capitals (digits and `_` aside, never starting
/// with a digit), blanks, then `(`. The name is the whole word, since a
/// shorter prefix of it is followed by a word character, not a blank or `(`.
fn statement_head(line: &[u8]) -> Option<(std::ops::Range<usize>, usize)> {
    let mut at = 0;
    while matches!(line.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    let start = at;
    if at == 0
        || !line
            .get(at)
            .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_')
    {
        return None;
    }
    while line.get(at).copied().is_some_and(c_mask::is_word) {
        at += 1;
    }
    let name = &line[start..at];
    let lower = !name.iter().any(u8::is_ascii_uppercase);
    let upper = !name.iter().any(u8::is_ascii_lowercase);
    if !(lower || upper) {
        return None;
    }
    let mut open = at;
    while matches!(line.get(open), Some(b' ' | b'\t')) {
        open += 1;
    }
    (line.get(open) == Some(&b'(')).then_some((start..at, open))
}

fn blank_statement_macro_calls(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut line_starts = vec![0usize];
    line_starts.extend(
        bytes
            .iter()
            .enumerate()
            .filter(|&(_, &byte)| byte == b'\n')
            .map(|(at, _)| at + 1),
    );
    let line_range = |index: usize| {
        let end = line_starts
            .get(index + 1)
            .map_or(bytes.len(), |&next| next - 1);
        line_starts[index]..end
    };
    let line_count = line_starts.len();
    let line_text = |index: usize| &source[line_range(index)];
    let content = |index: usize| {
        str::trim(
            line_text(index)
                .strip_suffix('\r')
                .unwrap_or(line_text(index)),
        )
    };
    let mut out: Option<Vec<u8>> = None;
    let mut statement_lines: Option<Vec<bool>> = None;
    let mut index = 0usize;
    while index < line_count {
        c_mask::step(1);
        let line = line_text(index);
        let Some((name, open)) = statement_head(line.as_bytes()) else {
            index += 1;
            continue;
        };
        if C_STMT_MACRO_KEYWORDS.contains(&&line[name.clone()]) {
            index += 1;
            continue;
        }
        let line_bytes = line.as_bytes();
        let (close, end_line) = match scan_close(line_bytes, open, 0, false) {
            Close::At(close) => (close, index),
            Close::Bail => unreachable!("the head line does not bail"),
            Close::Open(depth) => {
                // A wrapped head (`hlist_for_each_entry_rcu(p, head, hlist,\n\t\t
                // lockdep_is_held(&kprobe_mutex)) {`): a `;` on the head line,
                // or a `;` or a brace on the way, is a real statement.
                if line_bytes.contains(&b';') {
                    index += 1;
                    continue;
                }
                let mut depth = depth;
                let mut closed = None;
                for next in index + 1..=(index + CONTINUATION_LINES).min(line_count - 1) {
                    match scan_close(line_text(next).as_bytes(), 0, depth, true) {
                        Close::At(close) => {
                            closed = Some((close, next));
                            break;
                        }
                        Close::Open(left) => depth = left,
                        Close::Bail => break,
                    }
                }
                let Some(closed) = closed else {
                    index += 1;
                    continue;
                };
                closed
            }
        };
        let end_text = line_text(end_line);
        let after = str::trim(
            end_text[close + 1..]
                .strip_suffix('\r')
                .unwrap_or(&end_text[close + 1..]),
        );
        if after.is_empty() {
            // The brace on the next line (`ql_foreach(…)\n{`), or a
            // brace-less one-statement body (`for_each_subsys(ss, i)\n\tstmt;`).
            // An operator, string or `;` there is an expression going on.
            let mut next = end_line + 1;
            while next < line_count && content(next).is_empty() {
                c_mask::step(1);
                next += 1;
            }
            if next >= line_count {
                index += 1;
                continue;
            }
            let first = content(next).bytes().next();
            if !first
                .is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, b'_' | b'{'))
            {
                index += 1;
                continue;
            }
        } else if after != "{" {
            index += 1;
            continue;
        }
        let ident_start = name.start;
        // The only blanked bytes code can follow on their line are the
        // call's last line's: spaces for a character other than ASCII there
        // would move the `{`'s UTF-16 column.
        let last_blank = if end_line == index {
            line_starts[index] + ident_start..line_starts[index] + close + 1
        } else {
            line_starts[end_line]..line_starts[end_line] + close + 1
        };
        if !after.is_empty() && !bytes[last_blank].is_ascii() {
            index += 1;
            continue;
        }
        let statements =
            statement_lines.get_or_insert_with(|| c_statement_lines(&c_mask::code(bytes)));
        let kept: &[u8] = if statements.get(index).copied().unwrap_or(false) {
            &bytes[line_starts[index] + name.start..line_starts[index] + name.end]
        } else {
            b""
        };
        let kept = if kept.is_empty() {
            Vec::new()
        } else {
            let mut kept = kept.to_vec();
            kept.push(b';');
            kept
        };
        let out = out.get_or_insert_with(|| bytes.to_vec());
        let start = line_starts[index] + ident_start;
        let head_end = if end_line == index {
            line_starts[index] + close + 1
        } else {
            line_range(index).end
        };
        c_mask::blank(out, start..head_end);
        out[start..start + kept.len()].copy_from_slice(&kept);
        if end_line != index {
            for middle in index + 1..end_line {
                c_mask::blank(out, line_range(middle));
            }
            c_mask::blank(
                out,
                line_starts[end_line]..line_starts[end_line] + close + 1,
            );
            // The blanked span can hold no other head.
            index = end_line;
        }
        index += 1;
    }
    match out {
        Some(out) => String::from_utf8(out).unwrap_or_else(|_| source.to_string()),
        None => source.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream c-statement-macro-names: every line and column kept, a
    /// CRLF line end too, and the name kept where a statement stands.
    #[test]
    fn keeps_every_line_and_column_and_a_crlf_line_end() {
        let source =
            "void f(void) {\r\n    EACH(1) {\r\n    }\r\n    ASSERT(2)\r\n    g();\r\n}\r\n";
        assert_eq!(
            blank_c_statement_macro_calls(source),
            "void f(void) {\r\n    EACH;   {\r\n    }\r\n    ASSERT;  \r\n    g();\r\n}\r\n"
        );
    }

    /// Upstream cpp-raw-string-preparse-1505's C iterator case: a raw string
    /// argument's text is no code, and the call around it goes whole but its
    /// name.
    #[test]
    fn a_raw_string_argument_balances_the_call() {
        let annotation = "for_each_item(R\"TAG(\" ) unbalanced ( \" \\\nUE_DEPRECATED(\n)TAG\")";
        let head = "void iterate() {\n  ";
        let tail = " {\n    visit();\n  }\n}\n";
        let kept = "for_each_item;";
        let blanked: String = annotation[kept.len()..]
            .chars()
            .map(|c| if c == '\n' || c == '\r' { c } else { ' ' })
            .collect();
        assert_eq!(
            blank_c_statement_macro_calls(&format!("{head}{annotation}{tail}")),
            format!("{head}{kept}{blanked}{tail}")
        );
    }

    /// Which lines start a statement of a function body: after `{`, `;`,
    /// `}`, a label's `:` or a macro's `)`, in a block, not as a control
    /// statement's body, not in an initializer, a struct or parentheses.
    #[test]
    fn statement_lines_follow_blocks_and_skip_bodies_initializers_and_lists() {
        let code = "void f(void) {\n  a();\n  if (x)\n    b();\n  else\n    c();\n  int t[] = {\n    1,\n  };\n  g(\n    2);\nout:\n  d();\n  M(x)\n  e();\n}\nstruct s {\n  int y;\n};\n";
        let lines = c_statement_lines(code.as_bytes());
        let starts: Vec<usize> = (0..lines.len()).filter(|&i| lines[i]).collect();
        assert_eq!(starts, [1, 2, 4, 6, 9, 11, 12, 13, 14, 15], "{lines:?}");
    }

    /// Upstream extraction.test.ts (#1346, as #3172 left it): an indented
    /// iterator macro goes with its arguments, its name kept as a
    /// statement, and keeps its block; a real call, a column-0 K&R
    /// definition and a control statement stay; a wrapped head goes over its
    /// lines, and a wrapped real call or condition stays.
    #[test]
    fn blanks_indented_iterator_macros_and_keeps_the_block() {
        let src = "static void walk(struct list *head) {\n\tlist_for_each_entry(pos, head, member) {\n\t\tuse(pos);\n\t}\n}\n";
        let out = blank_c_statement_macro_calls(src);
        assert_eq!(out.len(), src.len());
        assert!(out.contains("list_for_each_entry;"), "{out:?}");
        assert!(!out.contains("head, member"), "{out:?}");
        assert!(out.contains("use(pos);"), "{out:?}");
        for untouched in [
            "void f(void) {\n\tdo_thing(a, b);\n}\n",
            "main(argc, argv)\n{\n\treturn 0;\n}\n",
            "void g(int x) {\n\twhile (x) {\n\t\tx--;\n\t}\n}\n",
            "void f(void) {\n\tdo_thing(a,\n\t\t b);\n}\n",
            "void g(int a) {\n\tif (check(a,\n\t\t  a)) {\n\t\tuse(a);\n\t}\n}\n",
            "void h(void) {\n\tForEach(x) {\n\t\tuse(x);\n\t}\n}\n",
        ] {
            assert_eq!(blank_c_statement_macro_calls(untouched), untouched);
        }
        let wrapped = "static void walk(void *head) {\n\thlist_for_each_entry_rcu(p, head, hlist,\n\t\t\t\t lockdep_is_held(&kprobe_mutex)) {\n\t\tuse(p);\n\t}\n}\n";
        let out = blank_c_statement_macro_calls(wrapped);
        assert_eq!(out.len(), wrapped.len());
        assert!(
            out.contains("hlist_for_each_entry_rcu;") && !out.contains("lockdep_is_held"),
            "{out:?}"
        );
        assert!(out.contains("use(p);"), "{out:?}");
    }

    /// A block macro in capitals goes as an iterator macro does
    /// (`cbd9817f`), its name kept; PascalCase stays.
    #[test]
    fn blanks_a_block_macro_in_capitals() {
        let src = "static bool markBusy(void)\n{\n    ATOMIC_BLOCK(NVIC_PRIO_MAX) {\n        busy = true;\n    }\n    return true;\n}\n";
        let out = blank_c_statement_macro_calls(src);
        assert_eq!(out.len(), src.len());
        assert!(
            out.contains("ATOMIC_BLOCK;") && !out.contains("NVIC_PRIO_MAX"),
            "{out:?}"
        );
        assert!(out.contains("        busy = true;"), "{out:?}");
    }

    /// The head matcher answers as upstream's pattern does.
    #[test]
    fn statement_head_reads_as_upstreams_pattern() {
        let pattern = regex::Regex::new(r"^[ \t]+([a-z_][a-z0-9_]*|[A-Z_][A-Z0-9_]*)[ \t]*\(")
            .expect("pattern");
        let heads = ["", " ", "\t", "  "];
        let names = [
            "foo", "FOO", "Foo", "_foo", "_FOO", "_Foo", "f9", "F_9", "_", "fooBar", "9a", "a$",
        ];
        let tails = ["(", " (", "\t(", "  x(", "", ";", "_("];
        for head in heads {
            for name in names {
                for tail in tails {
                    let line = format!("{head}{name}{tail}");
                    let want = pattern.captures(&line).map(|c| {
                        let name = c.get(1).expect("name");
                        (name.range(), c.get(0).expect("head").end() - 1)
                    });
                    assert_eq!(statement_head(line.as_bytes()), want, "{line:?}");
                }
            }
        }
    }

    /// A text of heads whose calls never close reads each line at most six
    /// times, however many heads there are.
    #[test]
    fn takes_steps_in_proportion_to_the_text() {
        for unit in [
            "\tfoo(a,\n",
            "\tbar(x)\n\n\n",
            "\tEACH(x) {\n\t\ty();\n\t}\n",
        ] {
            let source = format!("void f(void) {{\n{}}}\n", unit.repeat(3_000));
            c_mask::take_steps();
            let out = blank_c_statement_macro_calls(&source);
            let steps = c_mask::take_steps();
            assert_eq!(out.len(), source.len());
            assert!(
                steps <= 16 * source.len() + 64,
                "{steps} steps for {} bytes",
                source.len()
            );
        }
    }
}
