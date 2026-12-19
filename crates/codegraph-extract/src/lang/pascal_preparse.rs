//! Offset-keeping source fixes the Pascal grammar needs before it parses a
//! Delphi unit (upstream `pascal-preparse.ts` @461a5d87: #2778, #2781,
//! #2816). Each one blanks syntax tree-sitter-pascal has no rule for with
//! spaces, or writes a word it knows in its place. Every byte keeps its
//! offset and every line break stays, so node lines and columns, and the
//! text the walker reads, stay where they are.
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
//! - A property override, which names an inherited property without its type:
//!   `property OwnsObjects;`, `property Cursor default crIBeam;`. It declares
//!   nothing new to index.
//! - A conditional right after a routine's header that holds no whole bodies:
//!   `procedure KeyUp; {$IFDEF LINUX} var Code: Byte; {$ENDIF}`. Its
//!   directives are blanked, which leaves its branches as plain code, the way
//!   the grammar reads a conditional anywhere else.
//! - A branch holding only a `begin` that another branch of its conditional
//!   opens too; an assembler version of a body beside a Pascal one, which is
//!   blanked whole.
//! - A field, variable or typed constant of an anonymous record type: the
//!   `record` (or the `packed` before it) is written over by `string` and the
//!   fields are blanked, so the declaration keeps its name.
//! - A re-raise, `raise` with no exception: blanked, or written over by `;`
//!   right before an `end`.
//! - A label that ends its block, right before `end`, `until`, `except` or
//!   `finally` (`quit: end;`).
//! - Alternative statements where the grammar takes one (`OP_X: {$IFDEF U} …
//!   {$ELSE} … {$ENDIF}`): the directives become `begin`, `;` and `end`.
//!
//! KEEP-RUST: the scan reads bytes where upstream reads UTF-16 code units,
//! so its length limits count bytes; a byte at or above 0x80 reads as a
//! letter, as a non-ASCII code unit does upstream. Keywords compare in ASCII
//! case only. Every read is counted against a budget in proportion to the
//! text ([`budget_for`]): a text whose fixes would take longer (deep
//! conditional nests, thousands of records that never close) is parsed as
//! written.

use std::collections::HashMap;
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
/// A property override longer than this, up to its `;`, is not one.
const MAX_OVERRIDE_LENGTH: usize = 500;
/// A routine header's rest after its parameters, or a hint after it, longer
/// than this is not one.
const MAX_HEADER_PART_LENGTH: usize = 500;
/// An anonymous record longer than this, `record` to `end`, is left alone.
const MAX_RECORD_LENGTH: usize = 20000;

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
/// The hints a routine's header can carry after its `;`.
const ROUTINE_HINTS: &[&str] = &[
    "static",
    "virtual",
    "dynamic",
    "abstract",
    "override",
    "overload",
    "reintroduce",
    "inline",
    "stdcall",
    "cdecl",
    "pascal",
    "register",
    "safecall",
    "assembler",
    "noreturn",
    "local",
    "far",
    "near",
    "default",
    "nodefault",
    "deprecated",
    "experimental",
    "message",
    "platform",
    "unimplemented",
    "cppdecl",
    "cvar",
    "mwpascal",
    "nostackframe",
    "interrupt",
    "iocheck",
    "hardfloat",
    "softfloat",
    "ms_abi_default",
    "ms_abi_cdecl",
    "saveregisters",
    "sysv_abi_default",
    "sysv_abi_cdecl",
    "vectorcall",
    "varargs",
    "winapi",
    "public",
    "export",
    "alias",
    "dispid",
];
/// Words that end a block's statements.
const LABEL_ENDS: &[&str] = &["end", "until", "except", "finally"];
/// Words that open a block an `end` closes.
const BLOCK_OPENERS: &[&str] = &["begin", "asm", "try", "case", "record"];
/// Words an anonymous record's fields can't hold.
const NOT_IN_RECORD_FIELDS: &[&str] = &[
    "begin",
    "class",
    "object",
    "interface",
    "implementation",
    "procedure",
    "function",
    "constructor",
    "destructor",
    "property",
    "type",
    "var",
    "const",
    "private",
    "protected",
    "public",
    "published",
    "strict",
];
/// Words that start a statement.
const STATEMENT_KEYWORDS: &[&str] = &[
    "begin",
    "if",
    "while",
    "for",
    "repeat",
    "case",
    "try",
    "with",
    "raise",
    "inherited",
    "goto",
    "asm",
];
/// Words a type can start with.
const TYPE_KEYWORDS: &[&str] = &[
    "procedure",
    "function",
    "reference",
    "class",
    "record",
    "object",
    "interface",
    "array",
    "set",
    "file",
    "packed",
    "string",
    "type",
    "const",
    "var",
    "out",
];
/// Words a statement can't end with.
const STATEMENT_CONTINUES: &[&str] = &[
    "then", "do", "else", "of", "and", "or", "xor", "not", "div", "mod", "shl", "shr", "in", "is",
    "as", "to", "downto", "until", "goto", "on",
];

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

/// A conditional compiler directive group, from its `{$IF…}`,
/// `{$IFDEF…}`, `{$IFNDEF…}` or `{$IFOPT…}` to its `{$ENDIF}` or
/// `{$IFEND}`. `bounds` holds the `[start, end)` offsets of the group's own
/// directives in order, so branch `b` runs from `bounds[2b + 1]` to
/// `bounds[2b + 2]`; `nested[b]` says whether another group sits in it.
struct ConditionalGroup {
    bounds: Vec<usize>,
    nested: Vec<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Conditional {
    None,
    Open,
    Else,
    Close,
}

/// The last token a scan read: a word (its range), a string, a number, or
/// one other character.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    None,
    Word(usize, usize),
    Quote,
    Number,
    Char(u8),
    Assign,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    None,
    Statements,
    StatementsSemi,
    Empty,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    None,
    Statement,
    Call,
    Name,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Opener {
    Begin,
    Asm,
    Other,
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

    /// The index after the last character before `i` that is neither white
    /// space nor in a `{…}` or `(*…*)` comment.
    fn token_end_before(&mut self, mut i: usize) -> Scan<usize> {
        loop {
            while i > 0 && is_space(self.s[i - 1]) {
                self.spend(1)?;
                i -= 1;
            }
            if i > 0 && self.s[i - 1] == b'}' {
                match self.rfind(i.saturating_sub(1), b"{")? {
                    Some(open) => i = open,
                    None => return Ok(i),
                }
            } else if i > 1 && self.s[i - 1] == b')' && self.s[i - 2] == b'*' {
                match self.rfind(i - 1, b"(*")? {
                    Some(open) => i = open,
                    None => return Ok(i),
                }
            } else {
                return Ok(i);
            }
        }
    }

    /// The start of the last `needle` that ends at or before `before`.
    fn rfind(&mut self, before: usize, needle: &[u8]) -> Scan<Option<usize>> {
        let mut end = before.min(self.len());
        while end >= needle.len() {
            self.spend(1)?;
            if self.s[..end].ends_with(needle) {
                return Ok(Some(end - needle.len()));
            }
            end -= 1;
        }
        Ok(None)
    }

    /// The start of the identifier that ends at `i`, or `None`.
    fn word_start_before(&mut self, i: usize) -> Scan<Option<usize>> {
        let mut k = i;
        while k > 0 && is_ident_part(self.s[k - 1]) {
            self.spend(1)?;
            k -= 1;
        }
        if k == i {
            return Ok(None);
        }
        if k > 0 && self.s[k - 1] == b'&' {
            k -= 1;
        }
        Ok(is_ident_start(self.at(k)).then_some(k))
    }

    /// The index after the first `;` from `i` outside parentheses and
    /// brackets, or `None` when none comes within `max` bytes.
    fn semicolon_end(&mut self, mut i: usize, max: usize) -> Scan<Option<usize>> {
        let limit = self.len().min(i.saturating_add(max));
        let mut depth: i64 = 0;
        while i < limit {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                i = k;
                continue;
            }
            match self.s[i] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b';' if depth <= 0 => return Ok(Some(i + 1)),
                _ => {}
            }
            i += 1;
        }
        Ok(None)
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

    /// After a `property` keyword from `start` to `property_end`, recognize a
    /// property override (a name with no `:` or index list after it) and
    /// push its range, keyword (or the `class` before it) to `;`.
    fn scan_property_override(
        &mut self,
        start: usize,
        property_end: usize,
        ranges: &mut Vec<(usize, usize)>,
    ) -> Scan<usize> {
        let name_start = self.skip_trivia(property_end)?;
        if !is_ident_start(self.at(name_start)) {
            return Ok(property_end);
        }
        let name_end = self.word_end(name_start + 1)?;
        let i = self.skip_trivia(name_end)?;
        if matches!(self.at(i), b':' | b'[') {
            return Ok(property_end);
        }
        let Some(end) = self.semicolon_end(i, MAX_OVERRIDE_LENGTH)? else {
            return Ok(property_end);
        };
        let class_start = self.class_before(start)?;
        ranges.push((class_start.unwrap_or(start), end));
        Ok(end)
    }

    /// What the `{$…}` directive at `i` does to a conditional.
    fn conditional_kind(&mut self, i: usize) -> Scan<Conditional> {
        let mut j = i + 2;
        while j < self.len() && self.s[j].is_ascii_alphabetic() {
            self.spend(1)?;
            j += 1;
        }
        let word = self.word(i + 2, j);
        Ok(if is_one_of(word, &["if", "ifdef", "ifndef", "ifopt"]) {
            Conditional::Open
        } else if is_one_of(word, &["else", "elseif"]) {
            Conditional::Else
        } else if is_one_of(word, &["endif", "ifend"]) {
            Conditional::Close
        } else {
            Conditional::None
        })
    }

    /// Every closed conditional group, innermost first. Directives in strings
    /// and comments don't count, nor do `(*$…*)` ones.
    fn conditional_groups(&mut self) -> Scan<Vec<ConditionalGroup>> {
        let mut groups = Vec::new();
        let mut open: Vec<ConditionalGroup> = Vec::new();
        let mut i = 0;
        while i < self.len() {
            self.spend(1)?;
            let c = self.s[i];
            let k = if matches!(c, b'{' | b'\'' | b'(' | b'/') {
                self.comment_or_string_end(i)?
            } else {
                None
            };
            let Some(k) = k else {
                i += 1;
                continue;
            };
            if c == b'{' && self.at(i + 1) == b'$' {
                match self.conditional_kind(i)? {
                    Conditional::Open => {
                        if let Some(top) = open.last_mut()
                            && let Some(last) = top.nested.last_mut()
                        {
                            *last = true;
                        }
                        open.push(ConditionalGroup {
                            bounds: vec![i, k],
                            nested: vec![false],
                        });
                    }
                    Conditional::Else => {
                        if let Some(top) = open.last_mut() {
                            top.bounds.extend([i, k]);
                            top.nested.push(false);
                        }
                    }
                    Conditional::Close => {
                        if let Some(mut top) = open.pop() {
                            top.bounds.extend([i, k]);
                            groups.push(top);
                        }
                    }
                    Conditional::None => {}
                }
            }
            i = k;
        }
        Ok(groups)
    }

    /// Whether the code from `from` to `to` is a routine's locals and body:
    /// it ends with the `end;` of a block that no routine declared in it
    /// owns.
    fn holds_body(&mut self, from: usize, to: usize) -> Scan<bool> {
        let mut blocks: Vec<&'a [u8]> = Vec::new();
        let mut pending = 0usize;
        let mut own = false;
        let mut last = Token::None;
        let mut before_last = Token::None;
        let mut i = from;
        while i < to {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                if self.s[i] == b'\'' {
                    before_last = last;
                    last = Token::Quote;
                }
                i = k;
                continue;
            }
            let c = self.s[i];
            if is_ident_start(c) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                if blocks.is_empty() {
                    if is_one_of(word, ROUTINE_KEYWORDS)
                        && matches!(last, Token::None | Token::Char(b';'))
                    {
                        pending += 1;
                    } else if is_one_of(word, &["forward", "external"]) && pending > 0 {
                        pending -= 1;
                    }
                }
                if is_word(word, "end") {
                    if blocks.pop().is_none() {
                        return Ok(true);
                    }
                } else if is_word(word, "begin") || is_word(word, "asm") {
                    if blocks.is_empty() {
                        own = pending == 0;
                        if !own {
                            pending -= 1;
                        }
                    }
                    blocks.push(word);
                } else if is_word(word, "try")
                    || is_word(word, "record")
                    || (is_word(word, "case")
                        && !blocks.last().is_some_and(|top| is_word(top, "record")))
                {
                    blocks.push(word);
                }
                before_last = last;
                last = Token::Word(i, e);
                i = e;
                continue;
            }
            if !is_space(c) {
                before_last = last;
                last = Token::Char(c);
            }
            i += 1;
        }
        let before_last_end = match before_last {
            Token::Word(from, to) => is_word(self.word(from, to), "end"),
            _ => false,
        };
        Ok(blocks.is_empty() && own && before_last_end && last == Token::Char(b';'))
    }

    /// Whether the code from `from` to `to` holds a `begin` or an `asm`.
    fn holds_block(&mut self, from: usize, to: usize) -> Scan<bool> {
        let mut i = from;
        while i < to {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                i = k;
                continue;
            }
            if is_ident_start(self.s[i]) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                if is_word(word, "begin") || is_word(word, "asm") {
                    return Ok(true);
                }
                i = e;
                continue;
            }
            i += 1;
        }
        Ok(false)
    }

    /// The index of the first character from `i` that is neither white space
    /// nor in a comment, stopping at a conditional group's opening directive.
    fn skip_trivia_to_group(
        &mut self,
        mut i: usize,
        group_at: &HashMap<usize, usize>,
    ) -> Scan<usize> {
        while i < self.len() {
            self.spend(1)?;
            if is_space(self.s[i]) {
                i += 1;
            } else if self.is_comment_start(i) && !group_at.contains_key(&i) {
                i = self.comment_or_string_end(i)?.unwrap_or(i + 1);
            } else {
                break;
            }
        }
        Ok(i)
    }

    /// From `i`, the index after a routine header's `;`, blank the directives
    /// of each conditional that follows the header, past the hints it
    /// carries, unless every branch of the conditional holds a whole body.
    fn blank_conditionals_after_header(
        &mut self,
        mut i: usize,
        groups: &[ConditionalGroup],
        group_at: &HashMap<usize, usize>,
        ranges: &mut Vec<(usize, usize)>,
    ) -> Scan<()> {
        loop {
            self.spend(1)?;
            i = self.skip_trivia_to_group(i, group_at)?;
            if let Some(&index) = group_at.get(&i) {
                let bounds = &groups[index].bounds;
                let mut bodies = true;
                let mut b = 1;
                while b < bounds.len() - 1 && bodies {
                    bodies = self.holds_body(bounds[b], bounds[b + 1])?;
                    b += 2;
                }
                if bodies {
                    return Ok(());
                }
                for pair in bounds.chunks(2) {
                    ranges.push((pair[0], pair[1]));
                }
                i = if self.holds_block(bounds[1], bounds[bounds.len() - 2])? {
                    bounds[bounds.len() - 1]
                } else {
                    bounds[1]
                };
                continue;
            }
            let word = self.word_at(i)?;
            if !is_one_of(word, ROUTINE_HINTS) {
                return Ok(());
            }
            match self.semicolon_end(i, MAX_HEADER_PART_LENGTH)? {
                Some(end) => i = end,
                None => return Ok(()),
            }
        }
    }

    /// The blocks the code from `from` to `to` leaves open, in order, or
    /// `None` when it closes a block it didn't open.
    fn open_blocks(&mut self, from: usize, to: usize) -> Scan<Option<Vec<(usize, Opener)>>> {
        let mut open = Vec::new();
        let mut i = from;
        while i < to {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                i = k;
                continue;
            }
            if is_ident_start(self.s[i]) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                if is_word(word, "end") {
                    if open.pop().is_none() {
                        return Ok(None);
                    }
                } else if is_one_of(word, BLOCK_OPENERS) {
                    let kind = if is_word(word, "begin") {
                        Opener::Begin
                    } else if is_word(word, "asm") {
                        Opener::Asm
                    } else {
                        Opener::Other
                    };
                    open.push((i, kind));
                }
                i = e;
                continue;
            }
            i += 1;
        }
        Ok(Some(open))
    }

    /// In every conditional holding no conditional of its own whose branches
    /// each leave blocks open: when they all leave the same number of
    /// `begin`s open, blank the `begin`s each branch after the first leaves
    /// open; when each opens one body, some with `asm` and some with `begin`,
    /// blank each assembler branch whole.
    fn blank_duplicate_begins(
        &mut self,
        groups: &[ConditionalGroup],
        ranges: &mut Vec<(usize, usize)>,
    ) -> Scan<()> {
        for group in groups {
            let (bounds, nested) = (&group.bounds, &group.nested);
            if nested.len() < 2 || nested.contains(&true) {
                continue;
            }
            let mut open: Vec<Vec<(usize, Opener)>> = Vec::new();
            for b in 0..nested.len() {
                match self.open_blocks(bounds[2 * b + 1], bounds[2 * b + 2])? {
                    Some(blocks) if !blocks.is_empty() => open.push(blocks),
                    _ => break,
                }
            }
            if open.len() < nested.len() {
                continue;
            }
            let kinds = |kind: Opener| {
                open.iter()
                    .filter(|blocks| blocks.iter().all(|&(_, k)| k == kind))
                    .count()
            };
            let (begins, asms) = (kinds(Opener::Begin), kinds(Opener::Asm));
            if begins == open.len() && open.iter().all(|blocks| blocks.len() == open[0].len()) {
                for blocks in &open[1..] {
                    for &(at, _) in blocks {
                        ranges.push((at, at + 5));
                    }
                }
            } else if open.iter().all(|blocks| blocks.len() == 1)
                && asms > 0
                && begins > 0
                && begins + asms == open.len()
            {
                let mut kept = false;
                for (b, blocks) in open.iter().enumerate() {
                    let (at, kind) = blocks[0];
                    if kind == Opener::Asm {
                        ranges.push((bounds[2 * b + 1], bounds[2 * b + 2]));
                    } else if kept {
                        ranges.push((at, at + 5));
                    } else {
                        kept = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether the code from `from` to `to`, a conditional's branch, holds
    /// whole statements (upstream `statementsShape`).
    fn statements_shape(&mut self, from: usize, to: usize, bare: bool) -> Scan<Shape> {
        let mut blocks: Vec<bool> = Vec::new();
        let mut depth: i64 = 0;
        let mut heads: i64 = 0;
        let mut tokens = 0usize;
        let mut start = Start::None;
        let mut name = 0u8;
        let mut last = Token::None;
        let mut i = from;
        while i < to {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                if self.s[i] == b'\'' {
                    tokens += 1;
                    name = 0;
                    last = Token::Quote;
                }
                i = k;
                continue;
            }
            let c = self.s[i];
            if is_space(c) {
                i += 1;
                continue;
            }
            tokens += 1;
            if is_ident_start(c) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                if is_one_of(word, &["begin", "try", "case", "asm"]) {
                    blocks.push(false);
                } else if is_word(word, "repeat") {
                    blocks.push(true);
                } else if is_word(word, "end") {
                    if blocks.pop() != Some(false) {
                        return Ok(Shape::None);
                    }
                } else if is_word(word, "until") {
                    if blocks.pop() != Some(true) {
                        return Ok(Shape::None);
                    }
                } else if is_one_of(word, &["if", "while", "for", "with", "on"]) {
                    heads += 1;
                } else if is_word(word, "then") || is_word(word, "do") {
                    heads -= 1;
                }
                if tokens == 1 {
                    if is_one_of(word, STATEMENT_KEYWORDS) {
                        start = Start::Statement;
                    } else if !is_one_of(word, TYPE_KEYWORDS)
                        && !is_one_of(word, STATEMENT_CONTINUES)
                        && !is_word(word, "end")
                    {
                        name = 1;
                    }
                } else {
                    name = if name == 2 { 1 } else { 0 };
                }
                last = Token::Word(i, e);
                i = e;
                continue;
            }
            if c.is_ascii_digit() {
                name = 0;
                last = Token::Number;
                i = self.word_end(i + 1)?;
                continue;
            }
            if c == b':' && self.at(i + 1) == b'=' {
                if depth == 0 && start != Start::Call {
                    start = Start::Statement;
                }
                name = 0;
                last = Token::Assign;
                i += 2;
                continue;
            }
            match c {
                b'(' | b'[' => {
                    if c == b'(' && name == 1 && start == Start::None {
                        start = Start::Call;
                    }
                    depth += 1;
                }
                b')' | b']' => {
                    depth -= 1;
                    if depth < 0 {
                        return Ok(Shape::None);
                    }
                }
                b';' if name == 1 && start == Start::None => start = Start::Name,
                _ => {}
            }
            name = if c == b'.' && name == 1 { 2 } else { 0 };
            last = Token::Char(c);
            i += 1;
        }
        if tokens == 0 {
            return Ok(Shape::Empty);
        }
        if depth != 0 || !blocks.is_empty() || heads != 0 {
            return Ok(Shape::None);
        }
        if name == 1 && start == Start::None {
            start = Start::Name;
        }
        if start == Start::None || (start == Start::Name && !bare) {
            return Ok(Shape::None);
        }
        let ends = match last {
            Token::Char(b';' | b')' | b']' | b'^') | Token::Quote | Token::Number => true,
            Token::Word(from, to) => !is_one_of(self.word(from, to), STATEMENT_CONTINUES),
            _ => false,
        };
        if !ends {
            return Ok(Shape::None);
        }
        Ok(if last == Token::Char(b';') {
            Shape::StatementsSemi
        } else {
            Shape::Statements
        })
    }

    /// Whether `[at, at + length)` holds no line break.
    fn on_one_line(&self, at: usize, length: usize) -> bool {
        (at..at + length).all(|i| !matches!(self.at(i), b'\n' | b'\r'))
    }

    /// Read as one statement each conditional whose branches are
    /// alternative statements where the grammar takes just one (upstream
    /// `wrapAlternativeStatements`).
    fn wrap_alternative_statements(
        &mut self,
        groups: &[ConditionalGroup],
        label: &HashMap<usize, bool>,
        blanked: &Covered,
        words: &mut Vec<(usize, usize, &'static str)>,
    ) -> Scan<()> {
        for group in groups {
            let (bounds, nested) = (&group.bounds, &group.nested);
            let Some(&after_label) = label.get(&bounds[0]) else {
                continue;
            };
            if nested.len() < 2 || nested.contains(&true) {
                continue;
            }
            let mut filled = 0;
            let mut semi = false;
            let mut breaks = after_label;
            let mut ok = true;
            for b in 0..nested.len() {
                if !ok {
                    break;
                }
                let shape =
                    self.statements_shape(bounds[2 * b + 1], bounds[2 * b + 2], !after_label)?;
                if shape == Shape::Empty {
                    continue;
                }
                if shape == Shape::None {
                    ok = false;
                }
                if filled > 0 && !semi {
                    breaks = true;
                }
                filled += 1;
                semi = shape == Shape::StatementsSemi;
            }
            if !ok || filled < 2 || !breaks || !self.on_one_line(bounds[0], 5) {
                continue;
            }
            self.spend(bounds.len())?;
            if bounds
                .chunks(2)
                .any(|pair| blanked.overlaps(pair[0], pair[1]))
            {
                continue;
            }
            words.push((bounds[0], bounds[1], "begin"));
            let mut d = 2;
            while d < bounds.len() - 2 {
                words.push((bounds[d], bounds[d + 1], ";"));
                d += 2;
            }
            words.push((
                bounds[bounds.len() - 2],
                bounds[bounds.len() - 1],
                if semi { "end;" } else { "end" },
            ));
        }
        Ok(())
    }

    /// The kind of statement position the token from `at` to `end` makes for
    /// what follows it: `Some(true)` for a case label's `:`, `Some(false)`
    /// for `then`, `else` or `do`.
    fn statement_position(&self, at: usize, end: usize) -> Option<bool> {
        let word = self.word(at, end);
        if word == b":" {
            return Some(true);
        }
        is_one_of(word, &["then", "else", "do"]).then_some(false)
    }

    /// The start of the declaration that the `record` keyword at `i` gives
    /// an anonymous type to, or `None` for a named record type and anything
    /// else (upstream `anonymousRecordDeclStart`).
    fn anonymous_record_decl_start(&mut self, i: usize) -> Scan<Option<usize>> {
        let mut j = self.token_end_before(i)?;
        let mut w = self.word_start_before(j)?;
        if let Some(at) = w
            && is_word(self.word_at(at)?, "packed")
        {
            j = self.token_end_before(at)?;
            w = self.word_start_before(j)?;
        }
        let mut array = false;
        if let Some(at) = w
            && is_word(self.word_at(at)?, "of")
        {
            j = self.token_end_before(at)?;
            if j > 0 && self.s[j - 1] == b']' {
                let Some(open) = self.rfind(j - 1, b"[")? else {
                    return Ok(None);
                };
                j = self.token_end_before(open)?;
            }
            w = self.word_start_before(j)?;
            let Some(at) = w.filter(|&at| is_word(self.word(at, j), "array")) else {
                return Ok(None);
            };
            j = self.token_end_before(at)?;
            w = self.word_start_before(j)?;
            if let Some(at) = w
                && is_word(self.word_at(at)?, "packed")
            {
                j = self.token_end_before(at)?;
            }
            array = true;
        }
        if j == 0 {
            return Ok(None);
        }
        let c = self.s[j - 1];
        if c != b':' && !(c == b'=' && array) {
            return Ok(None);
        }
        let before = self.token_end_before(j - 1)?;
        let Some(mut start) = self.word_start_before(before)? else {
            return Ok(None);
        };
        if c == b'=' {
            return Ok(Some(start));
        }
        loop {
            let k = self.token_end_before(start)?;
            if k == 0 || self.s[k - 1] != b',' {
                return Ok(Some(start));
            }
            let before = self.token_end_before(k - 1)?;
            match self.word_start_before(before)? {
                Some(name) => start = name,
                None => return Ok(None),
            }
        }
    }

    /// The index after the `end` closing a record whose fields start at `i`,
    /// or `None` when they hold what a record's fields can't.
    fn record_end(&mut self, mut i: usize) -> Scan<Option<usize>> {
        let limit = self.len().min(i + MAX_RECORD_LENGTH);
        let mut depth = 1usize;
        let mut brackets: i64 = 0;
        let mut prev = Token::None;
        while i < limit {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                if self.s[i] == b'\'' {
                    prev = Token::Quote;
                }
                i = k;
                continue;
            }
            let c = self.s[i];
            if is_ident_start(c) {
                let e = self.word_end(i + 1)?;
                let word = self.word(i, e);
                if brackets == 0 {
                    if is_word(word, "end") {
                        depth -= 1;
                        if depth == 0 {
                            return Ok(Some(e));
                        }
                    } else if is_word(word, "record") {
                        depth += 1;
                    } else if is_one_of(word, NOT_IN_RECORD_FIELDS) {
                        let typed = match prev {
                            Token::Char(b':') => true,
                            Token::Word(from, to) => {
                                let prev_word = self.word(from, to);
                                is_word(prev_word, "of") || is_word(prev_word, "to")
                            }
                            _ => false,
                        };
                        if !typed {
                            return Ok(None);
                        }
                    }
                }
                prev = Token::Word(i, e);
                i = e;
                continue;
            }
            match c {
                b'(' | b'[' => brackets += 1,
                b')' | b']' => brackets -= 1,
                b'=' if brackets == 0 => return Ok(None),
                _ => {}
            }
            if !is_space(c) {
                prev = Token::Char(c);
            }
            i += 1;
        }
        Ok(None)
    }

    /// At a `record` keyword from `start` to `end`, recognize the declaration
    /// of a field, variable or typed constant of an anonymous record type:
    /// the `record` (or the `packed` before it) is written over by `string`
    /// and the fields after it are blanked through its `end`.
    fn scan_anonymous_record(
        &mut self,
        start: usize,
        end: usize,
        ranges: &mut Vec<(usize, usize)>,
        words: &mut Vec<(usize, usize, &'static str)>,
    ) -> Scan<usize> {
        if self.anonymous_record_decl_start(start)?.is_none() {
            return Ok(end);
        }
        let first_at = self.skip_trivia(end)?;
        let first = self.word_at(first_at)?;
        if first.is_empty() || is_one_of(first, NOT_IN_RECORD_FIELDS) {
            return Ok(end);
        }
        let Some(close) = self.record_end(end)? else {
            return Ok(end);
        };
        let next = self.skip_trivia(close)?;
        let c = self.at(next);
        let last = is_word(self.word_at(next)?, "end");
        if c != b';' && c != b'=' && c != b')' && !last {
            return Ok(end);
        }
        let before = self.token_end_before(start)?;
        let packed = self.word_start_before(before)?;
        let at = match packed {
            Some(packed) if is_word(self.word_at(packed)?, "packed") => packed,
            _ => start,
        };
        words.push((at, at + 6, "string"));
        if last {
            ranges.push((at + 6, close - 3));
            words.push((close - 3, close, ";"));
        } else {
            ranges.push((at + 6, close));
        }
        Ok(close)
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
        let directives = self.s.windows(2).any(|pair| pair == b"{$");
        self.spend(n)?;
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut words: Vec<(usize, usize, &'static str)> = Vec::new();
        let groups = if directives {
            self.conditional_groups()?
        } else {
            Vec::new()
        };
        let mut group_at: HashMap<usize, usize> = HashMap::new();
        for (index, group) in groups.iter().enumerate() {
            group_at.insert(group.bounds[0], index);
        }
        // Each conditional's opening directive that comes where one
        // statement goes: whether a case label is before it.
        let mut label: HashMap<usize, bool> = HashMap::new();
        // The last token read; `None` right after a declaration the scan read
        // past.
        let mut last: Option<(usize, usize)> = None;
        let mut i = 0;
        while i < n {
            self.spend(1)?;
            if let Some(k) = self.comment_or_string_end(i)? {
                if self.s[i] == b'\'' {
                    last = Some((i, k));
                } else if let Some((at, end)) = last
                    && self.at(i + 1) == b'$'
                    && group_at.contains_key(&i)
                    && let Some(position) = self.statement_position(at, end)
                {
                    label.insert(i, position);
                }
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
                    let next = if self.at(open) == b'(' {
                        self.scan_parameter_list(open, &mut ranges)?
                    } else {
                        e
                    };
                    if !group_at.is_empty()
                        && let Some(header_end) =
                            self.semicolon_end(next, MAX_HEADER_PART_LENGTH)?
                    {
                        self.blank_conditionals_after_header(
                            header_end,
                            &groups,
                            &group_at,
                            &mut ranges,
                        )?;
                    }
                    i = next;
                    last = None;
                    continue;
                } else if is_word(word, "property") {
                    i = self.scan_property_override(i, e, &mut ranges)?;
                    last = None;
                    continue;
                } else if is_word(word, "record") {
                    i = self.scan_anonymous_record(i, e, &mut ranges, &mut words)?;
                    last = None;
                    continue;
                } else if is_word(word, "for") {
                    i = self.scan_for_in_variable(e, &mut ranges)?;
                    last = None;
                    continue;
                } else if is_word(word, "raise") {
                    // A re-raise: blanked, or an empty statement where one
                    // must end a list (`else raise end`).
                    let next = self.skip_trivia(e)?;
                    let after = self.word_at(next)?;
                    if self.at(next) == b';' || is_word(after, "else") {
                        ranges.push((i, e));
                    } else if is_one_of(after, LABEL_ENDS) {
                        words.push((i, e, ";"));
                    }
                } else {
                    let mut colon = e;
                    while matches!(self.at(colon), b' ' | b'\t') {
                        self.spend(1)?;
                        colon += 1;
                    }
                    // A label ending its block (`quit: end;`), not an
                    // assembler one (`@z:`).
                    if self.at(colon) == b':'
                        && self.at(colon + 1) != b'='
                        && !(i > 0 && self.s[i - 1] == b'@')
                    {
                        let next = self.skip_trivia(colon + 1)?;
                        if is_one_of(self.word_at(next)?, LABEL_ENDS) {
                            ranges.push((i, colon + 1));
                        }
                    }
                }
                last = Some((i, e));
                i = e;
            } else if c.is_ascii_digit() {
                let e = self.word_end(i + 1)?;
                last = Some((i, e));
                i = e;
            } else if is_space(c) {
                i += 1;
            } else {
                let e = if c == b':' && self.at(i + 1) == b'=' {
                    i + 2
                } else {
                    i + 1
                };
                last = Some((i, e));
                i = e;
            }
        }
        if !groups.is_empty() {
            self.blank_duplicate_begins(&groups, &mut ranges)?;
            if !label.is_empty() {
                let blanked = Covered::new(&ranges);
                self.spend(ranges.len())?;
                self.wrap_alternative_statements(&groups, &label, &blanked, &mut words)?;
            }
        }
        Ok((ranges, words))
    }
}

/// The ranges a pass blanks, merged, for telling in a logarithmic number of
/// steps whether one overlaps a span (upstream `overlapsRange` reads every
/// range for every directive).
struct Covered {
    spans: Vec<(usize, usize)>,
}

impl Covered {
    fn new(ranges: &[(usize, usize)]) -> Self {
        let mut sorted: Vec<(usize, usize)> =
            ranges.iter().copied().filter(|(a, b)| a < b).collect();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        Covered { spans }
    }

    /// Whether a span overlaps `[from, to)`.
    fn overlaps(&self, from: usize, to: usize) -> bool {
        let first_ending_after = self.spans.partition_point(|&(_, end)| end <= from);
        self.spans
            .get(first_ending_after)
            .is_some_and(|&(start, _)| start < to)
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

/// Whether a text can hold anything to fix at all: a directive, an
/// attribute, a `for var` loop, a property override, an anonymous record, a
/// re-raise or a label (only a `goto` needs one).
fn may_need_fixes(source: &str) -> bool {
    static MAY: OnceLock<Regex> = OnceLock::new();
    MAY.get_or_init(|| {
        Regex::new(r"(?i)\{\$|\[|\bfor\s+var\b|\bproperty\b|\brecord\b|\braise\b|\bgoto\b")
            .expect("pascal pre-parse signal")
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit holding one of each fix.
    const UNIT: &str = "unit U;\ninterface\ntype\n  TA = class(TBase)\n    procedure Run(const [ref] A: Integer);\n    property Foo;\n    fIn: record X: Integer; end;\n  end;\nimplementation\nprocedure TA.Run(const [ref] A: Integer);\n{$IFDEF X}\nvar B: Integer;\n{$ENDIF}\nbegin\n  for var I in L do Go(I);\n  try Work(1); except raise; end;\n  case A of 1: {$IFDEF U} Foo(1); {$ELSE} Bar(2); {$ENDIF} end;\nquit:\nend;\nend.\n";

    /// The steps the pass counts on `text`, and its output.
    fn run(text: &str) -> (usize, String) {
        crate::lang::c_mask::take_steps();
        let out = pre_parse_pascal(text);
        (crate::lang::c_mask::take_steps(), out)
    }

    fn line_breaks(text: &str) -> Vec<(usize, u8)> {
        text.bytes()
            .enumerate()
            .filter(|&(_, byte)| byte == b'\n' || byte == b'\r')
            .collect()
    }

    /// Each fix of a unit that holds them all applies, every byte keeping
    /// its offset and every line break its place.
    #[test]
    fn the_fixes_keep_every_offset_and_line_break() {
        let (_, out) = run(UNIT);
        assert_ne!(out, UNIT);
        assert_eq!(out.len(), UNIT.len());
        assert_eq!(line_breaks(&out), line_breaks(UNIT));
        assert!(out.contains("procedure Run(const       A: Integer);"));
        assert!(out.contains(&format!(
            "fIn: string{};",
            " ".repeat(" X: Integer; end".len())
        )));
        assert!(out.contains("for     I in L do"));
        assert!(!out.contains("property Foo;"));
        assert!(!out.contains("quit:"));
    }

    /// The shapes a Delphi unit holds at any size cost a few steps a byte:
    /// a pass that grew faster than the text fails here however loaded the
    /// machine is, and none of them runs into the budget, so each is fixed.
    #[test]
    fn the_pass_stays_linear_on_large_units() {
        let shapes: Vec<(&str, String)> = vec![
            ("units", UNIT.repeat(1000)),
            (
                "lone carriage returns",
                UNIT.replace('\n', "\r").repeat(500),
            ),
            (
                "line separators",
                UNIT.replace('\n', "\u{2028}").repeat(500),
            ),
            (
                "routines",
                "procedure A(const [ref] X: Integer); begin Go(1); end;\n".repeat(20000),
            ),
            (
                "a wide parameter list",
                format!(
                    "procedure A({}X: Integer);\n",
                    "const [ref] A: Integer; ".repeat(20000)
                ),
            ),
            (
                "conditionals after headers",
                "procedure A; {$IFDEF X} var B: Integer; {$ENDIF}\n".repeat(20000),
            ),
            (
                "alternative statements",
                "if A then {$IFDEF X} Go(1) {$ELSE} Stop(2) {$ENDIF} else Z(3);\n[x] [y] [z]\n"
                    .repeat(5000),
            ),
            (
                "for-in loops",
                "for var x: TPair<A,B<C>> in L do ".repeat(20000),
            ),
            (
                "property overrides",
                "property Foo default 1; ".repeat(40000),
            ),
            ("labels", "a: end; [x]\n".repeat(40000)),
            (
                "anonymous records",
                "  F: record X: Integer; end;\n".repeat(20000),
            ),
        ];
        for (name, text) in &shapes {
            let (steps, out) = run(text);
            assert!(
                steps <= 8 * text.len() + 4096,
                "{name}: {steps} steps for {} bytes",
                text.len()
            );
            assert_ne!(&out, text, "{name}");
            assert_eq!(out.len(), text.len(), "{name}");
            assert_eq!(line_breaks(&out), line_breaks(text), "{name}");
        }
    }

    /// Text whose fixes would cost more than the budget in proportion to its
    /// length (a header before a deep nest of conditionals, records that
    /// never close, `}` before `record` with no `{` anywhere) is parsed as
    /// written, after at most its budget's steps. A text with nothing to fix
    /// costs a scan.
    #[test]
    fn text_past_the_budget_is_parsed_as_written() {
        let nest = |depth: usize| {
            format!(
                "procedure A;\n{}var X: Integer;\n{}begin end;\n",
                "{$IFDEF A}\n".repeat(depth),
                "{$ENDIF}\n".repeat(depth)
            )
        };
        let shapes: Vec<(&str, String)> = vec![
            ("a deep nest", nest(2000)),
            ("records that never close", "a: record ".repeat(20000)),
            (
                "closing braces before records",
                format!("{}{}", "}".repeat(10), " } record".repeat(20000)),
            ),
        ];
        for (name, text) in &shapes {
            let (steps, out) = run(text);
            assert!(
                steps <= budget_for(text.len()) + text.len(),
                "{name}: {steps} steps for {} bytes",
                text.len()
            );
            assert_eq!(&out, text, "{name}");
        }
        // A shallow nest is fixed.
        let shallow = nest(3);
        assert_ne!(run(&shallow).1, shallow);
        // Long strings, comments and unclosed lists cost their scan.
        for text in [
            format!(
                "procedure A; begin S := '{}'; end;\n[x]",
                "x".repeat(400000)
            ),
            format!("{{ {} }}\n[x]\n", "x".repeat(400000)),
            format!("{}[x]", "procedure A(\n".repeat(20000)),
            format!("{}[x]", "procedure A<B<C<D<E<F<G;".repeat(20000)),
        ] {
            let (steps, _) = run(&text);
            assert!(steps <= 8 * text.len() + 4096, "{steps} for {}", text.len());
        }
    }

    /// A blanked range holding a character of several bytes keeps the
    /// text valid and its length: each byte becomes a space. Words and
    /// brackets next to such characters cut no character.
    #[test]
    fn non_ascii_text_is_blanked_byte_by_byte_and_never_cut() {
        let code = "procedure Ünit(const [Tag('é中😀')] X: Integer);\n  Data: record Name: string; // 名前\n  end;\nfor var é: TÜ in L do Go(é);\n";
        let (_, out) = run(code);
        assert_eq!(out.len(), code.len());
        assert!(out.contains("procedure Ünit(const "));
        assert!(!out.contains("Tag("));
        assert!(!out.contains("名前"));
        assert!(out.contains("Go(é)"));
        for text in [
            "é[ref]",
            "[é",
            "é{$IFDEF X}é{$ENDIF}é",
            "for var",
            "record é",
            "Ü: record",
            "property é",
            "raise é",
            "é: end",
            "procedure é(const [",
        ] {
            let out = pre_parse_pascal(text);
            assert_eq!(out.len(), text.len(), "{text}");
        }
    }
}
