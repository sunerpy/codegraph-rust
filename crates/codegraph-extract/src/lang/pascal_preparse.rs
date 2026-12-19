//! Offset-keeping source fixes the Pascal grammar needs before it parses a
//! Delphi unit (upstream `pascal-preparse.ts` @461a5d87: #2778, #2781). Each
//! one blanks syntax tree-sitter-pascal has no rule for with spaces. Every
//! byte keeps its offset and every line break stays, so node lines and
//! columns, and the text the walker reads, stay where they are.
//!
//! - An attribute on a routine parameter, before or after its modifier:
//!   `const [ref] AValue: Integer`, `[ref] const Source: TVarData`,
//!   `[MVCFromQueryString('q', '')] Q: string`. The grammar's parameter rule
//!   takes no attribute, so the parse fell apart at the `[` and every member
//!   declared after it in the class was lost. A signature still shows the
//!   attribute: Pascal signatures read the source as written.
//! - The inline variable of a `for … in` loop (Delphi 10.3): `for var lItem in
//!   AList do`, `for var lHandle: THandle in lHandles do`. The grammar's for-in
//!   rule takes a plain variable, so the whole loop became an error.
//!
//! KEEP-RUST: the scan reads bytes where upstream reads UTF-16 code units,
//! so its length limits count bytes; a byte at or above 0x80 reads as a
//! letter, as a non-ASCII code unit does upstream. Keywords compare in ASCII
//! case only. Every read is counted against a budget in proportion to the
//! text ([`budget_for`]): a text whose fixes would take longer is parsed as
//! written.

use std::sync::OnceLock;

use regex::Regex;

/// A scan ran past its budget: the text is parsed as written.
struct OverBudget;

type Scan<T> = Result<T, OverBudget>;

/// The steps a text of `len` bytes may take: a fixed amount and a number per
/// byte. Every loop of the pass counts what it reads, so the pass is linear
/// in the text whatever it holds.
fn budget_for(len: usize) -> usize {
    len.saturating_mul(64).saturating_add(1 << 16)
}

/// An attribute group longer than this is not one.
const MAX_ATTRIBUTE_LENGTH: usize = 2000;
/// A for-in loop variable's type longer than this is not one.
const MAX_LOOP_TYPE_LENGTH: usize = 500;
const MODIFIERS: &[&str] = &["const", "var", "out", "constref"];
const ROUTINE_KEYWORDS: &[&str] = &[
    "procedure",
    "function",
    "constructor",
    "destructor",
    "operator",
];
/// Words that end a for-in variable's type without an `in`.
const NOT_A_FOR_IN: &[&str] = &["do", "to", "downto", "begin", "end"];
/// Whether `word` is one of `set`, ASCII case aside.
fn is_one_of(word: &[u8], set: &[&str]) -> bool {
    !word.is_empty()
        && set
            .iter()
            .any(|item| word.eq_ignore_ascii_case(item.as_bytes()))
}

fn is_word(word: &[u8], keyword: &str) -> bool {
    word.eq_ignore_ascii_case(keyword.as_bytes())
}

/// Identifier characters, `&` (Delphi's keyword escape) and any byte of a
/// non-ASCII character.
fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c == b'&' || c >= 0x80
}

fn is_ident_part(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r')
}

struct Pass<'a> {
    s: &'a [u8],
    budget: usize,
}

impl<'a> Pass<'a> {
    /// Spend `n` steps.
    fn spend(&mut self, n: usize) -> Scan<()> {
        crate::lang::c_mask::step(n);
        self.budget = self.budget.checked_sub(n).ok_or(OverBudget)?;
        Ok(())
    }

    fn at(&self, i: usize) -> u8 {
        self.s.get(i).copied().unwrap_or(0)
    }

    fn len(&self) -> usize {
        self.s.len()
    }

    fn word(&self, from: usize, to: usize) -> &'a [u8] {
        &self.s[from..to]
    }

    fn word_end(&mut self, mut i: usize) -> Scan<usize> {
        while i < self.len() && is_ident_part(self.s[i]) {
            self.spend(1)?;
            i += 1;
        }
        Ok(i)
    }

    /// The index of `needle` from `from`, or `None`.
    fn find(&mut self, from: usize, needle: &[u8]) -> Scan<Option<usize>> {
        let mut i = from;
        while i + needle.len() <= self.len() {
            self.spend(1)?;
            if self.s[i..].starts_with(needle) {
                return Ok(Some(i));
            }
            i += 1;
        }
        Ok(None)
    }

    /// The index after the comment or string that starts at `i`, or `None`
    /// when none does. Pascal comments are `{…}` (compiler directives
    /// included), `(*…*)` and `//…`; a string is `'…'` with `''` for a quote
    /// and ends at its line's end when unterminated.
    fn comment_or_string_end(&mut self, i: usize) -> Scan<Option<usize>> {
        let c = self.at(i);
        let n = self.len();
        if c == b'{' {
            return Ok(Some(self.find(i + 1, b"}")?.map_or(n, |e| e + 1)));
        }
        if c == b'(' && self.at(i + 1) == b'*' {
            return Ok(Some(self.find(i + 2, b"*)")?.map_or(n, |e| e + 2)));
        }
        if c == b'/' && self.at(i + 1) == b'/' {
            return Ok(Some(self.find(i + 2, b"\n")?.unwrap_or(n)));
        }
        if c == b'\'' {
            let mut j = i + 1;
            while j < n {
                self.spend(1)?;
                let d = self.s[j];
                if d == b'\'' {
                    if self.at(j + 1) != b'\'' {
                        return Ok(Some(j + 1));
                    }
                    j += 2;
                    continue;
                }
                if d == b'\n' {
                    return Ok(Some(j));
                }
                j += 1;
            }
            return Ok(Some(j.min(n)));
        }
        Ok(None)
    }

    fn is_comment_start(&self, i: usize) -> bool {
        let c = self.at(i);
        c == b'{' || (c == b'(' && self.at(i + 1) == b'*') || (c == b'/' && self.at(i + 1) == b'/')
    }

    /// The index of the first character from `i` that is neither white space
    /// nor in a comment.
    fn skip_trivia(&mut self, mut i: usize) -> Scan<usize> {
        while i < self.len() {
            self.spend(1)?;
            if is_space(self.s[i]) {
                i += 1;
            } else if self.is_comment_start(i) {
                i = self.comment_or_string_end(i)?.unwrap_or(i + 1);
            } else {
                break;
            }
        }
        Ok(i)
    }

    /// The index after the `]` closing the attribute group whose `[` is at
    /// `i`, or `None` when the group doesn't close the way an attribute does.
    fn attribute_end(&mut self, i: usize) -> Scan<Option<usize>> {
        let limit = self.len().min(i + MAX_ATTRIBUTE_LENGTH);
        let mut depth: i64 = 0;
        let mut j = i;
        while j < limit {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(j)? {
                j = k;
                continue;
            }
            match self.s[j] {
                b'[' | b'(' => depth += 1,
                c @ (b']' | b')') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok((c == b']').then_some(j + 1));
                    }
                }
                b';' => return Ok(None),
                _ => {}
            }
            j += 1;
        }
        Ok(None)
    }

    /// The index after a routine's name (`Name`, `TFoo.Bar`, `TFoo<T>.Bar<U>`)
    /// read from `i`, or `i` itself (trivia skipped) when no name starts
    /// there.
    fn routine_name_end(&mut self, mut i: usize) -> Scan<usize> {
        loop {
            i = self.skip_trivia(i)?;
            if !is_ident_start(self.at(i)) {
                return Ok(i);
            }
            i = self.word_end(i + 1)?;
            let mut j = self.skip_trivia(i)?;
            if self.at(j) == b'<' {
                let mut depth = 0;
                while j < self.len() {
                    self.spend(1)?;
                    match self.s[j] {
                        b'<' => depth += 1,
                        b'>' => {
                            depth -= 1;
                            if depth == 0 {
                                j += 1;
                                break;
                            }
                        }
                        b';' | b'(' | b')' | b'\n' => return Ok(i),
                        _ => {}
                    }
                    j += 1;
                }
                i = j;
                j = self.skip_trivia(i)?;
            }
            if self.at(j) != b'.' {
                return Ok(i);
            }
            i = j + 1;
        }
    }

    /// Walk the parameter list whose `(` is at `open`, pushing the range of
    /// each attribute group a parameter starts with onto `ranges`. Returns
    /// the index after the list's `)`.
    fn scan_parameter_list(
        &mut self,
        open: usize,
        ranges: &mut Vec<(usize, usize)>,
    ) -> Scan<usize> {
        let mut depth: i64 = 0;
        let mut i = open;
        let mut at_parameter_start = false;
        while i < self.len() {
            self.spend(1)?;
            if at_parameter_start {
                at_parameter_start = false;
                loop {
                    i = self.skip_trivia(i)?;
                    let c = self.at(i);
                    if c == b'[' {
                        let Some(end) = self.attribute_end(i)? else {
                            break;
                        };
                        ranges.push((i, end));
                        i = end;
                    } else if is_ident_start(c) {
                        let e = self.word_end(i + 1)?;
                        if !is_one_of(self.word(i, e), MODIFIERS) {
                            break;
                        }
                        i = e;
                    } else {
                        break;
                    }
                }
                continue;
            }
            if let Some(k) = self.comment_or_string_end(i)? {
                i = k;
                continue;
            }
            match self.s[i] {
                b'(' | b'[' => {
                    depth += 1;
                    if depth == 1 {
                        at_parameter_start = true;
                    }
                }
                b')' | b']' => {
                    depth -= 1;
                    if depth <= 0 {
                        return Ok(i + 1);
                    }
                }
                b';' if depth == 1 => at_parameter_start = true,
                _ => {}
            }
            i += 1;
        }
        Ok(i)
    }

    /// The word starting at `i`, or an empty slice when none starts there.
    fn word_at(&mut self, i: usize) -> Scan<&'a [u8]> {
        if !is_ident_start(self.at(i)) {
            return Ok(&[]);
        }
        let e = self.word_end(i + 1)?;
        Ok(self.word(i, e))
    }

    /// After a `for` keyword ending at `for_end`, recognize `var Name in` or
    /// `var Name: Type in` and push the `var` range and the `: Type` range.
    /// Returns the index to resume scanning from.
    fn scan_for_in_variable(
        &mut self,
        for_end: usize,
        ranges: &mut Vec<(usize, usize)>,
    ) -> Scan<usize> {
        let var_start = self.skip_trivia(for_end)?;
        if !is_word(self.word_at(var_start)?, "var") {
            return Ok(for_end);
        }
        let var_end = var_start + 3;
        let name_start = self.skip_trivia(var_end)?;
        if !is_ident_start(self.at(name_start)) {
            return Ok(for_end);
        }
        let name_end = self.word_end(name_start + 1)?;
        let mut i = self.skip_trivia(name_end)?;
        let mut type_start = None;
        if self.at(i) == b':' && self.at(i + 1) != b'=' {
            type_start = Some(i);
            let limit = self.len().min(i + MAX_LOOP_TYPE_LENGTH);
            let mut depth: i64 = 0;
            i += 1;
            loop {
                self.spend(1)?;
                if i >= limit {
                    return Ok(for_end);
                }
                if let Some(k) = self.comment_or_string_end(i)? {
                    i = k;
                    continue;
                }
                let c = self.s[i];
                match c {
                    b'<' | b'(' | b'[' => depth += 1,
                    b'>' | b')' | b']' => {
                        depth -= 1;
                        if depth < 0 {
                            return Ok(for_end);
                        }
                    }
                    b';' | b'=' => return Ok(for_end),
                    _ if is_ident_start(c) => {
                        let word = self.word_at(i)?;
                        if depth == 0 && is_word(word, "in") {
                            break;
                        }
                        if is_one_of(word, NOT_A_FOR_IN) {
                            return Ok(for_end);
                        }
                        i = self.word_end(i + 1)?;
                        continue;
                    }
                    _ => {}
                }
                i += 1;
            }
        }
        if !is_word(self.word_at(i)?, "in") {
            return Ok(for_end);
        }
        ranges.push((var_start, var_end));
        if let Some(type_start) = type_start {
            ranges.push((type_start, i));
        }
        Ok(i)
    }

    /// The start of the `class` word before index `i`, past white space.
    fn class_before(&mut self, i: usize) -> Scan<Option<usize>> {
        let mut j = i;
        while j > 0 && is_space(self.s[j - 1]) {
            self.spend(1)?;
            j -= 1;
        }
        if j < 5 {
            return Ok(None);
        }
        let w = j - 5;
        Ok(
            (is_word(self.word(w, j), "class") && (w == 0 || !is_ident_part(self.s[w - 1])))
                .then_some(w),
        )
    }

    /// The edits the text needs (upstream `preParsePascal`'s scan).
    #[allow(clippy::type_complexity)]
    fn edits(&mut self) -> Scan<(Vec<(usize, usize)>, Vec<(usize, usize, &'static str)>)> {
        let n = self.len();
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let words: Vec<(usize, usize, &'static str)> = Vec::new();
        let mut i = 0;
        while i < n {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                i = k;
                continue;
            }
            let c = self.s[i];
            if is_ident_start(c) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                let routine = is_one_of(word, ROUTINE_KEYWORDS)
                    && (!is_word(word, "operator") || self.class_before(i)?.is_some());
                if routine {
                    let name_end = self.routine_name_end(e)?;
                    let open = self.skip_trivia(name_end)?;
                    i = if self.at(open) == b'(' {
                        self.scan_parameter_list(open, &mut ranges)?
                    } else {
                        e
                    };
                    continue;
                } else if is_word(word, "for") {
                    i = self.scan_for_in_variable(e, &mut ranges)?;
                    continue;
                }
                i = e;
            } else if c.is_ascii_digit() {
                i = self.word_end(i + 1)?;
            } else {
                i += 1;
            }
        }
        Ok((ranges, words))
    }
}

/// `s` with every range blanked to spaces (line breaks kept) and every word
/// written over its span (upstream `applyEdits`): edits apply in order of
/// their start, a word before a range that starts where it does.
fn apply_edits(
    s: &[u8],
    ranges: &[(usize, usize)],
    words: &[(usize, usize, &'static str)],
) -> Vec<u8> {
    let mut edits: Vec<(usize, usize, &'static str)> = words.to_vec();
    edits.extend(ranges.iter().map(|&(from, to)| (from, to, "")));
    edits.sort_by_key(|&(start, _, _)| start);
    let mut out = s.to_vec();
    let mut last = 0usize;
    for (start, to, word) in edits {
        let to = to.min(out.len());
        let from = start.max(last);
        if to <= from {
            continue;
        }
        let written = if from == start && word.len() <= to - from {
            word.as_bytes()
        } else {
            &[]
        };
        out[from..from + written.len()].copy_from_slice(written);
        for byte in &mut out[from + written.len()..to] {
            crate::lang::c_mask::step(1);
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
        last = to;
    }
    out
}

/// Whether a text can hold anything to fix at all: an attribute or a `for
/// var` loop.
fn may_need_fixes(source: &str) -> bool {
    static MAY: OnceLock<Regex> = OnceLock::new();
    MAY.get_or_init(|| Regex::new(r"(?i)\[|\bfor\s+var\b").expect("pascal pre-parse signal"))
        .is_match(source)
}

/// Blank what the Pascal grammar can't parse (see the module comment). The
/// source comes back unchanged when there is nothing to blank, and when the
/// pass would run past its budget ([`budget_for`]).
pub(crate) fn pre_parse_pascal(source: &str) -> String {
    if !may_need_fixes(source) {
        return source.to_string();
    }
    let mut pass = Pass {
        s: source.as_bytes(),
        budget: budget_for(source.len()),
    };
    let Ok((ranges, words)) = pass.edits() else {
        return source.to_string();
    };
    if ranges.is_empty() && words.is_empty() {
        return source.to_string();
    }
    String::from_utf8(apply_edits(source.as_bytes(), &ranges, &words))
        .unwrap_or_else(|_| source.to_string())
}
