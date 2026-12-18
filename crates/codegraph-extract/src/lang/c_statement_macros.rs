//! C macro calls in statement position: an iterator macro followed by its
//! block (upstream #1346 `blankCStatementMacroCalls`) and a block macro in
//! capitals (`cbd9817f`).

use std::sync::OnceLock;

use regex::Regex;

use super::c_mask;

/// Words that lead a control statement, never a macro.
const C_STMT_MACRO_KEYWORDS: [&str; 8] = [
    "if", "while", "for", "switch", "return", "do", "else", "sizeof",
];

/// How many lines after its head a wrapped macro call may close on.
const CONTINUATION_LINES: usize = 5;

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
/// (betaflight). A call followed by a brace block
/// is no C statement, so tree-sitter-c recovers at every use, often by
/// reading `name(args) { … }` as a K&R function nested in the one around it.
/// Blanking the call leaves the block as a bare compound statement.
///
/// Matched tightly (C only): the call is indented (a column-0 `name(args) {`
/// is an implicit-int function definition); its name is lowercase or all
/// capitals, never a control keyword, and never PascalCase (a constructor,
/// if the file is C++); its parentheses close on its line, or within five lines with no `;`, `{` or
/// `}` on the way (string literals skipped); after them comes `{`, or the
/// line ends and the next line of code starts with a letter, `_` or `{`.
///
/// A blank whose bytes hold a character other than ASCII before code on the
/// same line is not made: spaces would move that code's UTF-16 column.
///
/// Linear: each line is matched once, and a head's scan reads its own line
/// and at most five more, then the blank lines up to the next line of code,
/// so each line is read by at most six heads' scans; each blanked byte is
/// written once.
pub(crate) fn blank_c_statement_macro_calls(source: &str) -> String {
    c_mask::with_raw_strings_masked(source, blank_statement_macro_calls)
}

fn blank_statement_macro_calls(source: &str) -> String {
    static HEAD: OnceLock<Regex> = OnceLock::new();
    let head = HEAD.get_or_init(|| {
        Regex::new(r"^[ \t]+([a-z_][a-z0-9_]*|[A-Z_][A-Z0-9_]*)[ \t]*\(")
            .expect("C statement macro head")
    });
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
    let mut index = 0usize;
    while index < line_count {
        c_mask::step(1);
        let line = line_text(index);
        let Some(found) = head.captures(line) else {
            index += 1;
            continue;
        };
        let name = found.get(1).expect("macro name");
        if C_STMT_MACRO_KEYWORDS.contains(&name.as_str()) {
            index += 1;
            continue;
        }
        let open = found.get(0).expect("head").end() - 1;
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
        let ident_start = name.start();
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
        let out = out.get_or_insert_with(|| bytes.to_vec());
        let start = line_starts[index] + ident_start;
        let head_end = if end_line == index {
            line_starts[index] + close + 1
        } else {
            line_range(index).end
        };
        c_mask::blank(out, start..head_end);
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

    /// Upstream extraction.test.ts (#1346): an indented iterator macro goes
    /// with its arguments and keeps its block; a real call, a column-0 K&R
    /// definition and a control statement stay; a wrapped head goes over its
    /// lines, and a wrapped real call or condition stays.
    #[test]
    fn blanks_indented_iterator_macros_and_keeps_the_block() {
        let src = "static void walk(struct list *head) {\n\tlist_for_each_entry(pos, head, member) {\n\t\tuse(pos);\n\t}\n}\n";
        let out = blank_c_statement_macro_calls(src);
        assert_eq!(out.len(), src.len());
        assert!(!out.contains("list_for_each_entry"), "{out:?}");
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
            !out.contains("hlist_for_each_entry_rcu") && !out.contains("lockdep_is_held"),
            "{out:?}"
        );
        assert!(out.contains("use(p);"), "{out:?}");
    }

    /// A block macro in capitals goes as an iterator macro does
    /// (`cbd9817f`); PascalCase stays.
    #[test]
    fn blanks_a_block_macro_in_capitals() {
        let src = "static bool markBusy(void)\n{\n    ATOMIC_BLOCK(NVIC_PRIO_MAX) {\n        busy = true;\n    }\n    return true;\n}\n";
        let out = blank_c_statement_macro_calls(src);
        assert_eq!(out.len(), src.len());
        assert!(
            !out.contains("ATOMIC_BLOCK") && !out.contains("NVIC_PRIO_MAX"),
            "{out:?}"
        );
        assert!(out.contains("        busy = true;"), "{out:?}");
    }

    /// A text of heads whose calls never close reads each line at most six
    /// times, however many heads there are.
    #[test]
    fn takes_steps_in_proportion_to_the_text() {
        for unit in [
            "\tfoo(a,\n",
            "\tbar(x)\n\n\n",
            "\teach(x) {\n\t\ty();\n\t}\n",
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
