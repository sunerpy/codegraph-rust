//! C `#if` groups whose branches are no whole statements, opened up before
//! parsing (upstream `cbd9817f` `blankCUnbalancedConditionalBranches`).

use super::c_mask;

/// What one branch's code adds up to, over the lines it keeps: its first and
/// last lines of code, its net brace and parenthesis depths, and the lowest
/// brace depth any of its characters leaves (`i64::MAX` when none closes a
/// brace). Summaries join left to right, so a group closed inside a branch
/// counts as the one summary of what it left in place.
#[derive(Clone, Copy, Debug)]
struct Summary {
    first: Option<usize>,
    last: Option<usize>,
    depth: i64,
    parens: i64,
    lowest: i64,
}

impl Summary {
    const EMPTY: Self = Self {
        first: None,
        last: None,
        depth: 0,
        parens: 0,
        lowest: i64::MAX,
    };

    fn of_line(index: usize, code: &[u8]) -> Self {
        let mut summary = Self {
            first: Some(index),
            last: Some(index),
            ..Self::EMPTY
        };
        for &byte in code {
            match byte {
                b'{' => summary.depth += 1,
                b'}' => {
                    summary.depth -= 1;
                    summary.lowest = summary.lowest.min(summary.depth);
                }
                b'(' => summary.parens += 1,
                b')' => summary.parens -= 1,
                _ => {}
            }
        }
        summary
    }

    fn then(self, next: Self) -> Self {
        Self {
            first: self.first.or(next.first),
            last: next.last.or(self.last),
            depth: self.depth + next.depth,
            parens: self.parens + next.parens,
            lowest: self.lowest.min(self.depth.saturating_add(next.lowest)),
        }
    }
}

/// An open `#if`, `#ifdef` or `#ifndef` group.
struct Group {
    /// The line of each of its directives (`#if`, then each `#elif` and
    /// `#else`), and at its close its `#endif`.
    marks: Vec<usize>,
    /// Where each branch's summaries start in the summary stack.
    starts: Vec<usize>,
    /// `#if 0`.
    dead: bool,
    /// `#if 0` or `#if 1`.
    literal: bool,
    /// A feature test (`#ifdef X`, `#if defined(X)`, `#if X`), whose `#else`
    /// branch is the default build.
    positive: bool,
    /// The index into `marks` of its `#else`, if any.
    else_at: Option<usize>,
}

fn strip_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// JavaScript's `String.prototype.trim` over ASCII and the Unicode spaces
/// [`str::trim`] knows.
fn trim(line: &[u8]) -> &[u8] {
    if line.is_ascii() {
        return line.trim_ascii();
    }
    match std::str::from_utf8(line) {
        Ok(text) => text.trim().as_bytes(),
        Err(_) => line.trim_ascii(),
    }
}

/// `^[ \t]*#[ \t]*` then a word: the directive's name and what follows it.
fn directive(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut at = 0;
    while matches!(line.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    if line.get(at) != Some(&b'#') {
        return None;
    }
    at += 1;
    while matches!(line.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    let start = at;
    while line.get(at).copied().is_some_and(c_mask::is_word) {
        at += 1;
    }
    Some((&line[start..at], &line[at..]))
}

fn starts_with_word(text: &[u8], word: &[u8]) -> bool {
    text.starts_with(word) && !text.get(word.len()).copied().is_some_and(c_mask::is_word)
}

/// Whether a branch whose first and last lines of code are these shows one of
/// upstream's damaged shapes apart from its braces: it starts with `else`, or
/// is a fragment of an expression or a list (`|| (h4 == NULL)` inside an
/// `if (…)`, `isEmpty(s) ||` before the rest of the condition), or ends in a
/// bare `if (…)` header whose body comes after the `#endif`.
fn damaged_ends(first: &[u8], last: &[u8]) -> bool {
    if starts_with_word(first, b"else")
        || [&b"||"[..], b"&&", b",", b")", b":", b"?"]
            .iter()
            .any(|lead| first.starts_with(lead))
        || [&b"||"[..], b"&&", b",", b"(", b"?", b":"]
            .iter()
            .any(|tail| last.ends_with(tail))
    {
        return true;
    }
    // `^(else[ \t]+)?if[ \t]*\(` and `\)$`.
    let mut at = 0;
    if last.starts_with(b"else") {
        let mut blanks = 4;
        while matches!(last.get(blanks), Some(b' ' | b'\t')) {
            blanks += 1;
        }
        if blanks > 4 && last[blanks..].starts_with(b"if") {
            at = blanks;
        }
    }
    if !last[at..].starts_with(b"if") {
        return false;
    }
    let mut paren = at + 2;
    while matches!(last.get(paren), Some(b' ' | b'\t')) {
        paren += 1;
    }
    last.get(paren) == Some(&b'(') && last.ends_with(b")")
}

/// Open up a `#if … #elif … #else … #endif` group whose branches are not
/// self-contained statements. tree-sitter-c keeps every branch of a
/// conditional group and parses each as a run of block items, so a group is
/// harmless only when each branch is complete on its own. Three shapes in
/// real C are not, and each ends in a phantom K&R function named `if`, filed
/// inside the function around it: a branch that begins with `else`, a branch
/// that ends with a bare `if (…)` header whose body follows the `#endif`, and
/// a branch whose braces do not balance (a function head that differs per
/// build); a branch that is a fragment of an expression or a list is
/// another.
///
/// Such a group's directive lines (with their `\` continuations) become
/// spaces, line breaks kept. When every branch's braces and parentheses
/// balance, every branch stays, read in a row (`} else if (a) {…} else if (b)
/// {…}` is still C). Otherwise one branch stays as written and the others
/// become spaces: the `#else` of a feature test (`#ifdef X`, `#if
/// defined(X)`, `#if X`), the first branch of `#ifndef` or `#if !X`, the live
/// one of `#if 0` or `#if 1`. Groups close innermost first; a group inside a
/// branch that goes, goes with it. The code is read with comments and
/// literals masked ([`c_mask::comments_and_literals`]); a `\` splice is read
/// on the line as written.
///
/// This pass edits directive lines on purpose, so it runs after the
/// directive lines are restored.
///
/// Linear: each line is read once; a branch's code is summed from its lines'
/// summaries, and a closed group leaves one summary in their place, so each
/// summary is summed once for every group it is joined into before it is
/// replaced; each line is blanked at most once (`next_unblanked` skips the
/// blanked ones).
pub(crate) fn blank_c_unbalanced_conditional_branches(source: &str) -> String {
    if !has_if_directive(source.as_bytes()) {
        return source.to_string();
    }
    let bytes = source.as_bytes();
    let masked = c_mask::comments_and_literals(bytes);
    let mut line_starts = vec![0usize];
    line_starts.extend(
        bytes
            .iter()
            .enumerate()
            .filter(|&(_, &byte)| byte == b'\n')
            .map(|(at, _)| at + 1),
    );
    let line_count = line_starts.len();
    let line_range = |index: usize| {
        let end = line_starts
            .get(index + 1)
            .map_or(bytes.len(), |&next| next - 1);
        line_starts[index]..end
    };
    let mut out: Option<Vec<u8>> = None;
    // Each line's successor not yet blanked, found by path halving.
    let mut next_unblanked: Vec<usize> = (0..=line_count).collect();
    let find = |next: &mut Vec<usize>, mut at: usize| {
        while next[at] != at {
            c_mask::step(1);
            next[at] = next[next[at]];
            at = next[at];
        }
        at
    };
    let mut stack: Vec<Group> = Vec::new();
    let mut summaries: Vec<Summary> = Vec::new();
    let mut directive_line = vec![false; line_count];
    let mut continued = vec![false; line_count];
    let mut continuation = false;
    for index in 0..line_count {
        let raw = strip_cr(&bytes[line_range(index)]);
        let line = strip_cr(&masked[line_range(index)]);
        c_mask::step(1 + line.len());
        let is_directive = continuation || directive(line).is_some();
        directive_line[index] = is_directive;
        continued[index] = continuation;
        let was_continuation = continuation;
        // Read on the raw line: a `\` that ends a line splices it even inside
        // a comment (a comment over several lines of a `#define` body).
        continuation = is_directive && trim_end_js(raw).ends_with(b"\\");
        if !is_directive {
            if !stack.is_empty() {
                let code = trim(line);
                if !code.is_empty() {
                    summaries.push(Summary::of_line(index, code));
                }
            }
            continue;
        }
        if was_continuation {
            continue;
        }
        let Some((name, rest)) = directive(line) else {
            continue;
        };
        if let Some(kind) = [&b"ifndef"[..], b"ifdef", b"if"]
            .into_iter()
            .find(|kind| name == *kind)
        {
            // `(.*)$`: `.` takes no `\r`, U+2028 or U+2029.
            if rest.contains(&b'\r')
                || rest
                    .windows(3)
                    .any(|w| w == "\u{2028}".as_bytes() || w == "\u{2029}".as_bytes())
            {
                continue;
            }
            let condition = trim(rest);
            let starts_digit = |digit: u8| {
                condition.first() == Some(&digit)
                    && !condition.get(1).copied().is_some_and(c_mask::is_word)
            };
            let dead = kind == b"if" && starts_digit(b'0');
            let live = kind == b"if" && starts_digit(b'1');
            let positive = kind == b"ifdef"
                || (kind == b"if" && !dead && !live && condition.first() != Some(&b'!'));
            stack.push(Group {
                marks: vec![index],
                starts: vec![summaries.len()],
                dead,
                literal: dead || live,
                positive,
                else_at: None,
            });
            continue;
        }
        let Some(top) = stack.last_mut() else {
            continue;
        };
        if name == b"elif" || name == b"else" {
            if name == b"else" {
                top.else_at = Some(top.marks.len());
            }
            top.marks.push(index);
            top.starts.push(summaries.len());
            continue;
        }
        if name != b"endif" {
            continue;
        }
        let mut group = stack.pop().expect("an open group");
        group.marks.push(index);
        group.starts.push(summaries.len());
        let branches = group.marks.len() - 1;
        let branch = |b: usize| {
            summaries[group.starts[b]..group.starts[b + 1]].iter().fold(
                Summary::EMPTY,
                |sum, &next| {
                    c_mask::step(1);
                    sum.then(next)
                },
            )
        };
        let whole = summaries[group.starts[0]..]
            .iter()
            .fold(Summary::EMPTY, |sum, &next| sum.then(next));
        // Which branch survives: never `#if 0`'s; for a feature test with an
        // `#else`, the `#else` branch (the build without the feature defines
        // jq's `main`, not `umain`); otherwise the first.
        let keep = if group.dead {
            1
        } else {
            match group.else_at {
                Some(at) if group.positive && at > 0 => at,
                _ => 0,
            }
        };
        let mut left = whole;
        if keep < branches {
            let mut damaged = false;
            let mut balanced = true;
            for b in 0..branches {
                let sum = branch(b);
                let (Some(first), Some(last)) = (sum.first, sum.last) else {
                    continue;
                };
                if sum.depth != 0 || sum.parens != 0 {
                    balanced = false;
                }
                let code = |at: usize| trim(strip_cr(&masked[line_range(at)]));
                damaged |=
                    sum.depth != 0 || sum.lowest < 0 || damaged_ends(code(first), code(last));
            }
            if damaged {
                let keep_all = balanced && !group.literal;
                let out = out.get_or_insert_with(|| bytes.to_vec());
                for b in 0..branches {
                    let (from, to) = (group.marks[b], group.marks[b + 1]);
                    let mut at = from;
                    while at < to && (at == from || continued[at]) {
                        c_mask::blank(out, line_range(at));
                        next_unblanked[at] = at + 1;
                        at += 1;
                    }
                    if b == keep || keep_all {
                        continue;
                    }
                    let mut at = find(&mut next_unblanked, from + 1);
                    while at < to {
                        c_mask::blank(out, line_range(at));
                        next_unblanked[at] = at + 1;
                        at = find(&mut next_unblanked, at + 1);
                    }
                }
                c_mask::blank(out, line_range(index));
                next_unblanked[index] = index + 1;
                if !keep_all {
                    left = branch(keep);
                }
            }
        }
        summaries.truncate(group.starts[0]);
        if left.first.is_some() {
            summaries.push(left);
        }
    }
    match out {
        Some(out) => String::from_utf8(out).unwrap_or_else(|_| source.to_string()),
        None => source.to_string(),
    }
}

/// Whether `source` holds a `#` followed, past blanks, by `if`: without one
/// no group opens, so the pass has nothing to read.
fn has_if_directive(source: &[u8]) -> bool {
    let mut from = 0;
    while let Some(offset) = source[from..].iter().position(|&byte| byte == b'#') {
        let mut at = from + offset + 1;
        while matches!(source.get(at), Some(b' ' | b'\t')) {
            at += 1;
        }
        if source[at..].starts_with(b"if") {
            return true;
        }
        from = at;
    }
    false
}

/// `\\\s*$` over a line already stripped of its `\r`: the line without its
/// trailing JavaScript whitespace.
fn trim_end_js(line: &[u8]) -> &[u8] {
    let mut end = line.len();
    while end > 0 && matches!(line[end - 1], b' ' | b'\t' | b'\r' | b'\n' | 0x0b | 0x0c) {
        end -= 1;
    }
    &line[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Upstream's `blankCUnbalancedConditionalBranches` as it is written,
    /// each group's branches read again from the lines as they stand when it
    /// closes: the reference the summaries are checked against.
    fn reference(source: &str) -> String {
        if !source.contains('#') {
            return source.to_string();
        }
        let mut lines: Vec<Vec<u8>> = source.split('\n').map(|l| l.as_bytes().to_vec()).collect();
        let mut masked: Vec<Vec<u8>> = c_mask::comments_and_literals(source.as_bytes())
            .split(|&b| b == b'\n')
            .map(<[u8]>::to_vec)
            .collect();
        let blank = |line: &mut Vec<u8>| {
            for byte in line.iter_mut() {
                if *byte != b'\r' {
                    *byte = b' ';
                }
            }
        };
        struct Open {
            marks: Vec<usize>,
            dead: bool,
            literal: bool,
            positive: bool,
            else_at: Option<usize>,
        }
        let mut stack: Vec<Open> = Vec::new();
        let mut directive_line = vec![false; lines.len()];
        let mut continued = vec![false; lines.len()];
        let mut continuation = false;
        let mut changed = false;
        for i in 0..lines.len() {
            let line = strip_cr(&masked[i]).to_vec();
            let is_directive = continuation || directive(&line).is_some();
            directive_line[i] = is_directive;
            continued[i] = continuation;
            let was = continuation;
            continuation = is_directive && trim_end_js(strip_cr(&lines[i])).ends_with(b"\\");
            if !is_directive || was {
                continue;
            }
            let Some((name, rest)) = directive(&line) else {
                continue;
            };
            if name == b"if" || name == b"ifdef" || name == b"ifndef" {
                if rest.contains(&b'\r') {
                    continue;
                }
                let cond = trim(rest);
                let digit = |d: u8| {
                    cond.first() == Some(&d) && !cond.get(1).copied().is_some_and(c_mask::is_word)
                };
                let dead = name == b"if" && digit(b'0');
                let live = name == b"if" && digit(b'1');
                let positive = name == b"ifdef"
                    || (name == b"if" && !dead && !live && cond.first() != Some(&b'!'));
                stack.push(Open {
                    marks: vec![i],
                    dead,
                    literal: dead || live,
                    positive,
                    else_at: None,
                });
                continue;
            }
            let Some(top) = stack.last_mut() else {
                continue;
            };
            if name == b"elif" || name == b"else" {
                if name == b"else" {
                    top.else_at = Some(top.marks.len());
                }
                top.marks.push(i);
                continue;
            }
            if name != b"endif" {
                continue;
            }
            let mut top = stack.pop().unwrap();
            top.marks.push(i);
            let keep = if top.dead {
                1
            } else {
                match top.else_at {
                    Some(at) if top.positive && at > 0 => at,
                    _ => 0,
                }
            };
            if keep >= top.marks.len() - 1 {
                continue;
            }
            let mut damaged = false;
            let mut balanced = true;
            for b in 0..top.marks.len() - 1 {
                let body: Vec<Vec<u8>> = (top.marks[b] + 1..top.marks[b + 1])
                    .filter(|&k| !directive_line[k])
                    .map(|k| trim(strip_cr(&masked[k])).to_vec())
                    .filter(|c| !c.is_empty())
                    .collect();
                if body.is_empty() {
                    continue;
                }
                let (mut depth, mut parens, mut dips) = (0i64, 0i64, false);
                for line in &body {
                    for &ch in line {
                        depth += i64::from(ch == b'{') - i64::from(ch == b'}');
                        parens += i64::from(ch == b'(') - i64::from(ch == b')');
                        dips |= depth < 0;
                    }
                }
                if depth != 0 || parens != 0 {
                    balanced = false;
                }
                damaged |= depth != 0 || dips || damaged_ends(&body[0], &body[body.len() - 1]);
            }
            if !damaged {
                continue;
            }
            let keep_all = balanced && !top.literal;
            for b in 0..top.marks.len() - 1 {
                let (from, to) = (top.marks[b], top.marks[b + 1]);
                let mut k = from;
                while k < to && (k == from || continued[k]) {
                    blank(&mut lines[k]);
                    blank(&mut masked[k]);
                    k += 1;
                }
                if b == keep || keep_all {
                    continue;
                }
                for k in from + 1..to {
                    blank(&mut lines[k]);
                    blank(&mut masked[k]);
                }
            }
            blank(&mut lines[i]);
            blank(&mut masked[i]);
            changed = true;
        }
        if !changed {
            return source.to_string();
        }
        String::from_utf8(lines.join(&b'\n')).unwrap()
    }

    /// The pass gives the reference's answer for every text of up to ten
    /// lines drawn from directives, branch shapes, comments and splices.
    #[test]
    fn opens_groups_as_upstreams_reading_does() {
        let pieces = [
            "#if X",
            "#ifdef Y",
            "#ifndef Z",
            "#if 0",
            "#if 1",
            "#if !W",
            "#else",
            "#elif V",
            "#elifdef U",
            "#endif",
            "  } else if (a) {",
            "  else {",
            "  x();",
            "  {",
            "  }",
            "  || b",
            "  if (c)",
            "",
            "/* {",
            "} */",
            "#define D \\",
            "  q {",
            "int f(void) {",
            "#if A /* {",
            "#if B\r",
            "  g(",
            "  );",
        ];
        // A fixed linear congruential sequence, so every run reads the same
        // texts.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = |bound: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % bound
        };
        for _ in 0..20_000 {
            let count = 1 + next(10);
            let text: Vec<&str> = (0..count).map(|_| pieces[next(pieces.len())]).collect();
            let source = text.join("\n");
            assert_eq!(
                blank_c_unbalanced_conditional_branches(&source),
                reference(&source),
                "{source:?}"
            );
        }
    }

    /// A group inside a branch a group around it drops goes with it; a
    /// group never closed, an `#endif` closing nothing and `#elifdef` change
    /// nothing.
    #[test]
    fn nested_and_unmatched_directives() {
        let nested = "void f(int a) {\n#ifdef OUTER\n  if (a) {\n#ifdef INNER\n  } else if (a > 1) {\n#endif\n#else\n  if (!a) {\n#endif\n    a--;\n  }\n}\n";
        let out = blank_c_unbalanced_conditional_branches(nested);
        assert_eq!(out, reference(nested));
        assert!(
            out.contains("  if (!a) {") && !out.contains("OUTER") && !out.contains("INNER"),
            "{out:?}"
        );
        for unchanged in [
            "#ifdef X\n  } else {\n",
            "#endif\nint a;\n",
            "#ifdef X\n  else {\n#elifdef Y\n  }\n",
        ] {
            assert_eq!(
                blank_c_unbalanced_conditional_branches(unchanged),
                unchanged,
                "{unchanged:?}"
            );
        }
    }

    /// Thousands of nested groups, each opened up, take steps in proportion
    /// to the text: a branch's code is summed from its lines once, and a
    /// line is blanked once.
    #[test]
    fn takes_steps_in_proportion_to_the_text() {
        for depth in [10usize, 1_000, 4_000] {
            let mut source = String::from("void f(int a) {\n  if (a) {\n    a();\n  }\n");
            for level in 0..depth {
                source.push_str(&format!(
                    "#ifdef L{level}\n  else if (a == {level}) {{\n    b();\n  }}\n"
                ));
            }
            for _ in 0..depth {
                source.push_str("#else\n  else {\n    c();\n  }\n#endif\n");
            }
            source.push_str("}\n");
            c_mask::take_steps();
            let out = blank_c_unbalanced_conditional_branches(&source);
            let steps = c_mask::take_steps();
            assert_eq!(out.len(), source.len());
            assert!(
                steps <= 16 * source.len() + 64,
                "{steps} steps for {} bytes at depth {depth}",
                source.len()
            );
            if depth == 10 {
                assert_eq!(out, reference(&source));
            }
        }
    }
}
