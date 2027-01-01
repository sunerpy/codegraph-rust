//! C++ receiver typing from what a declaration writes (upstream #2439,
//! #2440, #2492, #2493, #2530).
//!
//! [`infer_cpp_receiver_type`](crate::name_matcher) reads a receiver's
//! declaration back from the call. This module holds what it reads besides
//! the plain declarator:
//!  - a range-based `for`, whose variable has the type the loop writes, in the
//!    loop's body only ([`cpp_range_for_declaration`],
//!    [`cpp_for_body_encloses`]);
//!  - a `std::unique_ptr`, `std::shared_ptr` or `std::optional`, whose `->`
//!    reaches the class it holds, looked up as C++ looks a name up where the
//!    call is written ([`match_cpp_held_type_call`], through
//!    [`cpp_class_written`]), with the method its own or one it inherits
//!    through its base edges ([`cpp_method_of`]);
//!  - a pointer, value or reference the calling function or its class
//!    declares, called with the operator it takes, whose class is the one
//!    C++ name lookup finds for the declared type, not a namesake; a class
//!    with no such method gets no edge when every base on the way is known
//!    ([`match_cpp_declared_type_call`], [`cpp_bases_known`]);
//!  - an `auto` range-for, whose variable has the element type of the range
//!    it iterates, read from where the range's type is written
//!    ([`cpp_auto_loop_element`]): a container's first template argument, or
//!    what a project class's `begin()` returns, dereferenced.
//!
//! Cost: every reader here is linear in the text it is handed. The range-for
//! header is read once per line the receiver scan already visits, and the
//! body check walks the lines from the loop to the call at most once, which
//! the scan back from the call has already paid for. A class lookup and a
//! method walk are kept for the pass ([`CppReceiverTables`]), keyed by
//! everything they read, and a class lookup reads a file's `using`s by an
//! index of them read once a pass (`CppUsingsRead`): the nearby ones that
//! bring in the name's first segment and the directives it can find
//! something through, not every directive the file writes; the walk visits each class of the hierarchy once,
//! at most four bases deep. The element of an `auto` loop reads an
//! expression at most four levels deep (each a scan back from where it is
//! written), follows at most four aliases and two nested iterators, and is
//! kept for the pass by the loop and the depth it is read at; a class's data
//! member is read once per pass from the class's own lines, past the
//! functions and classes nested in it in one sweep.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;

use crate::cpp_supertypes::{
    CppNameSite, CppUsing, CppUsingsRead, CppWrittenClass, cpp_class_written, usings_before,
};
use crate::cpp_type_aliases::{
    CppAliased, cpp_template_arguments, cpp_type_segments, is_c_family, is_class_kind,
    is_cpp_pointer_type, resolve_cpp_aliased_type, template_parameters_around,
};
use crate::name_matcher::{
    Memo, is_cpp_library_type, memo_or, prefer_call_site_file, same_language_family,
};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// How many bases deep [`cpp_method_of`] looks for an inherited method.
const MAX_BASE_DEPTH: u32 = 4;

/// How many aliases a written type is followed through, and how deep an
/// expression is read.
const MAX_HOPS: u32 = 4;

/// A class lookup's key: everything [`cpp_class_written`] reads.
type ClassKey = (String, CppNameSite, usize, String);

/// The C++ receiver lookups of one resolution pass (upstream #3181's
/// question asked once). The nodes and the base edges don't change during a
/// pass, so neither does an answer.
#[derive(Debug, Default)]
pub(crate) struct CppReceiverTables {
    /// [`cpp_class_written`] by the written name, the site (without its line,
    /// for which the `using`s before it stand) and the calling file.
    classes: Memo<ClassKey, CppWrittenClass>,
    /// The `using`s [`cpp_class_written`] reads, by the site's file.
    usings: Memo<String, Arc<CppUsingsRead>>,
    /// [`cpp_method_of`] by the class's qualified name, the method's name,
    /// the calling file and its language.
    methods: Memo<(String, String, String, Language), Option<Arc<Node>>>,
    /// [`cpp_auto_loop_element`] by the calling node, its file, the loop's
    /// line and colon, and the depth it is read at.
    loop_elements: Memo<(String, String, usize, usize, u32), Option<CppWrittenType>>,
    /// [`cpp_base_specifiers`] by the class declaration's id.
    base_specifiers: Memo<String, Arc<Vec<String>>>,
    /// [`crate::cpp_chains::cpp_auto_local_type`] by the calling node, its
    /// file, the declaration's line and the local's name: the answers worked
    /// out without meeting a local still being worked out on the way, or
    /// the bound of how many locals one reads through, each with how many it
    /// read through.
    pub(crate) auto_locals:
        Memo<crate::cpp_chains::AutoLocalKey, crate::cpp_chains::AutoLocalAnswer>,
    /// [`crate::cpp_chains::cpp_project_scope_names`], read once a pass.
    pub(crate) scope_names: OnceLock<Arc<HashSet<String>>>,
    /// The declarator patterns last compiled for a receiver name, ASCII or
    /// Unicode, the latest first ([`kept_declarator`]).
    declarators: std::sync::Mutex<Vec<KeptDeclarator>>,
}

/// How many compiled declarator patterns a pass keeps, the latest used: one
/// takes about 60 KB and 0.6 ms to compile, and the calls on one receiver
/// name come together. Kept patterns hold their search caches for every
/// thread that used them, which a full index's peak memory pays for (eight
/// took 3 to 4 MB more on a leveldb index at 32 threads).
const DECLARATOR_PATTERNS_KEPT: usize = 4;

/// The declarator pattern for the receiver `escaped` (a regex-escaped name):
/// [`crate::name_matcher::build_ascii_declarator_regex`] for an ASCII line,
/// else [`crate::name_matcher::build_declarator_regex`], one of the last
/// few the pass compiled when it has it. A pattern depends on the name
/// alone, so keeping it changes no answer; compiled for every member call,
/// the patterns made most of a sync's resolution.
pub(crate) fn kept_declarator(
    escaped: &str,
    ascii: bool,
    context: &dyn ResolutionContext,
) -> Arc<Regex> {
    let tables = context.name_matcher_tables();
    let kept = &tables.cpp_receivers().declarators;
    let hit = |kept: &mut Vec<KeptDeclarator>| {
        let at = kept
            .iter()
            .position(|(key, _)| key.0 == ascii && key.1 == escaped)?;
        let found = kept.remove(at);
        let pattern = Arc::clone(&found.1);
        kept.insert(0, found);
        Some(pattern)
    };
    if let Some(pattern) = hit(&mut kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner())) {
        return pattern;
    }
    let pattern = Arc::new(if ascii {
        crate::name_matcher::build_ascii_declarator_regex(escaped)
    } else {
        crate::name_matcher::build_declarator_regex(escaped)
    });
    let mut kept = kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(found) = hit(&mut kept) {
        return found;
    }
    kept.insert(0, ((ascii, escaped.to_string()), Arc::clone(&pattern)));
    kept.truncate(DECLARATOR_PATTERNS_KEPT);
    pattern
}

/// A kept declarator pattern: `(ASCII, the escaped receiver)` and the
/// pattern.
type KeptDeclarator = ((bool, String), Arc<Regex>);

/// The `using`s of `file` as [`cpp_class_written`] reads them, read once a
/// pass.
pub(crate) fn usings_read(file: &str, context: &dyn ResolutionContext) -> Arc<CppUsingsRead> {
    let tables = context.name_matcher_tables();
    memo_or(&tables.cpp_receivers().usings, file.to_string(), || {
        Arc::new(CppUsingsRead::read(file, context))
    })
}

/// [`cpp_class_written`], kept for the pass.
pub(crate) fn class_written(
    written: &str,
    site: &CppNameSite,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppWrittenClass {
    let tables = context.name_matcher_tables();
    let mut keyed = site.clone();
    keyed.line = 0;
    let key = (
        written.to_string(),
        keyed,
        usings_before(site, context),
        reference.file_path.clone(),
    );
    memo_or(&tables.cpp_receivers().classes, key, || {
        cpp_class_written(written, site, reference, context)
    })
}

/// The column ranges a C or C++ file's raw string literals and block
/// comments take on each line, their quotes, delimiters and comment markers
/// included (upstream #2531 `cppRawStringLines`, #2552 `cppNonCodeLines`):
/// text that can span lines and hold anything, declarations included. upb's
/// generator writes `upb_MiniTableField field = $field_init$;` inside a raw
/// string, above calls on its own `upb::FieldDefPtr field` parameter. Found
/// by reading the file once as the compiler does: comments, ordinary string
/// and character literals, and raw strings with their delimiters. An
/// ordinary string can't span lines, so its contents are blanked on the line
/// being read ([`cpp_literals_blanked`]). A line inside a block comment is no
/// code whatever it starts with, and a line outside one is code even when it
/// starts with `*` (`*out = value;`).
///
/// Linear in the file: each byte is read once, a raw string's delimiter is
/// looked for in the 17 bytes after its quote, and every search for a
/// closing mark moves the read past what it searched.
#[derive(Debug, Default)]
pub(crate) struct CppNonCode {
    /// `(0-based line, start byte, end byte)`, in order.
    ranges: Vec<(usize, usize, usize)>,
}

/// Is `byte` one of upstream's word characters, `[A-Za-z0-9_$]`?
fn is_literal_word_byte(byte: u8) -> bool {
    is_word_byte(byte) || byte == b'$'
}

impl CppNonCode {
    /// The ranges of `source`.
    pub(crate) fn read(source: &str) -> Self {
        let text = source.as_bytes();
        let mut ranges = Vec::new();
        if !(source.contains("R\"") || source.contains("/*")) {
            return Self { ranges };
        }
        let n = text.len();
        let mut line = 0usize;
        let mut column = 0usize;
        let mut i = 0usize;
        // Mark `text[from..to]`, which may span lines, from the byte at line
        // `line`, column `column`.
        let mark = |ranges: &mut Vec<(usize, usize, usize)>,
                    from: usize,
                    to: usize,
                    line: usize,
                    column: usize| {
            let (mut l, mut start, mut c) = (line, column, column);
            for &byte in &text[from..to.min(n)] {
                if byte == b'\n' {
                    if c > start {
                        ranges.push((l, start, c));
                    }
                    l += 1;
                    start = 0;
                    c = 0;
                } else {
                    c += 1;
                }
            }
            if c > start {
                ranges.push((l, start, c));
            }
        };
        while i < n {
            let c = text[i];
            let next = text.get(i + 1).copied();
            let to = if c == b'/' && next == Some(b'/') {
                memchr_from(text, b'\n', i).unwrap_or(n)
            } else if c == b'/' && next == Some(b'*') {
                let end = find_from(text, b"*/", i + 2).map_or(n, |end| end + 2);
                mark(&mut ranges, i, end, line, column);
                end
            } else if c == b'"' {
                match raw_string_delimiter(text, i) {
                    Some((open, delimiter)) => {
                        let mut close = Vec::with_capacity(delimiter.len() + 2);
                        close.push(b')');
                        close.extend_from_slice(delimiter);
                        close.push(b'"');
                        let end =
                            find_from(text, &close, open + 1).map_or(n, |at| at + close.len());
                        mark(&mut ranges, i, end, line, column);
                        end
                    }
                    None => literal_end(text, i),
                }
            } else if c == b'\'' && !(i > 0 && is_literal_word_byte(text[i - 1])) {
                // A character literal (`'"'`); after a digit it is a digit
                // separator (`1'000`).
                literal_end(text, i)
            } else {
                i + 1
            };
            // Advance to `to`, keeping the line and column.
            for &byte in &text[i..to.min(n)] {
                if byte == b'\n' {
                    line += 1;
                    column = 0;
                } else {
                    column += 1;
                }
            }
            i = to.max(i + 1);
        }
        Self { ranges }
    }

    /// The ranges on 0-based line `line`.
    fn on_line(&self, line: usize) -> &[(usize, usize, usize)] {
        let start = self.ranges.partition_point(|&(l, _, _)| l < line);
        let end = self.ranges.partition_point(|&(l, _, _)| l <= line);
        &self.ranges[start..end]
    }
}

/// The first `byte` at or past `from`.
fn memchr_from(text: &[u8], byte: u8, from: usize) -> Option<usize> {
    text.get(from..)?
        .iter()
        .position(|&b| b == byte)
        .map(|at| from + at)
}

/// The first `needle` at or past `from`.
fn find_from(text: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > text.len() {
        return None;
    }
    text[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|at| from + at)
}

/// The `(` and the delimiter of a raw string whose quote is `text[quote]`:
/// `R"`, `u8R"`, `uR"`, `UR"` or `LR"`, not part of a longer name, the
/// delimiter at most 16 bytes of no white space, parenthesis or backslash.
fn raw_string_delimiter(text: &[u8], quote: usize) -> Option<(usize, &[u8])> {
    if quote == 0 || text[quote - 1] != b'R' {
        return None;
    }
    let prefix = if quote >= 3 && &text[quote - 3..quote - 1] == b"u8" {
        3
    } else if quote >= 2 && matches!(text[quote - 2], b'u' | b'U' | b'L') {
        2
    } else {
        1
    };
    if quote > prefix && is_literal_word_byte(text[quote - prefix - 1]) {
        return None;
    }
    let window = text.get(quote + 1..(quote + 18).min(text.len()))?;
    let open = quote + 1 + window.iter().position(|&b| b == b'(')?;
    let delimiter = &text[quote + 1..open];
    (delimiter.len() <= 16
        && delimiter
            .iter()
            .all(|&b| !b.is_ascii_whitespace() && !matches!(b, b'(' | b')' | b'\\')))
    .then_some((open, delimiter))
}

/// Past the ordinary string or character literal whose quote is
/// `text[quote]`: its closing quote, or the end of its line.
fn literal_end(text: &[u8], quote: usize) -> usize {
    let mark = text[quote];
    let mut k = quote + 1;
    while k < text.len() && text[k] != mark && text[k] != b'\n' {
        k += if text[k] == b'\\' { 2 } else { 1 };
    }
    if text.get(k) == Some(&mark) {
        k + 1
    } else {
        k.min(text.len())
    }
}

/// Line `line` (0-based) of a C or C++ file, `text`, with the contents of its
/// string and character literals blanked, raw strings included, byte columns
/// kept (upstream #2531 `cppLiteralsBlanked`). A comment's quotes are no
/// string's, and a character literal holding a quote (`'"'`) or a digit
/// separator (`1'000`) hides nothing after it. Only ASCII bytes delimit what
/// is blanked, so every multi-byte character is blanked whole or kept.
pub(crate) fn cpp_literals_blanked<'t>(
    text: &'t str,
    line: usize,
    non_code: &CppNonCode,
) -> std::borrow::Cow<'t, str> {
    let raw = non_code.on_line(line);
    let has_quotes = text.contains(['"', '\'']);
    if raw.is_empty() && !has_quotes {
        return std::borrow::Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    for &(_, start, end) in raw {
        for byte in out.iter_mut().take(end.min(bytes.len())).skip(start) {
            *byte = b' ';
        }
    }
    if has_quotes {
        // The ranges are in order and `k` only grows, so one pointer walks
        // them: linear in the line.
        let mut next_raw = 0usize;
        let mut k = 0usize;
        while k < bytes.len() {
            while next_raw < raw.len() && raw[next_raw].2 <= k {
                next_raw += 1;
            }
            if let Some(&(_, start, end)) = raw.get(next_raw)
                && k >= start
            {
                k = end;
                continue;
            }
            let c = bytes[k];
            if c == b'/' && bytes.get(k + 1) == Some(&b'/') {
                break;
            }
            if c == b'/' && bytes.get(k + 1) == Some(&b'*') {
                // A comment's quotes are no string's.
                match find_from(bytes, b"*/", k + 2) {
                    Some(close) => {
                        k = close + 2;
                        continue;
                    }
                    None => break,
                }
            }
            if c != b'"' && !(c == b'\'' && !(k > 0 && is_literal_word_byte(bytes[k - 1]))) {
                k += 1;
                continue;
            }
            let mut end = k + 1;
            while end < bytes.len() && bytes[end] != c {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            for byte in out.iter_mut().take(end.min(bytes.len())).skip(k + 1) {
                *byte = b' ';
            }
            k = end + 1;
        }
    }
    match String::from_utf8(out) {
        Ok(blanked) => std::borrow::Cow::Owned(blanked),
        Err(_) => std::borrow::Cow::Borrowed(text),
    }
}

/// What a range-based `for` declares its variable with: `for
/// (ConformanceTestSuite *suite : suites)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CppRangeFor {
    /// The type the declaration ends with, as the declarator pattern reads a
    /// type (`ConformanceTestSuite *`, `Engine&`, `garage::parts::Part*`).
    pub(crate) type_text: String,
    /// The byte column of the header's `(`.
    pub(crate) paren: usize,
    /// The byte column just past the declaration's `:`.
    pub(crate) colon: usize,
}

/// Is `byte` one of a JavaScript `\w`'s?
fn is_word_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

/// The type a range-based `for` on `line` (comments blanked) declares
/// `receiver` with (upstream #2439 `cppRangeForDeclaration`, whose pattern is
/// `\bfor\s*\(([^;=(){}?."']*?)\b([A-Za-z_]\w*)\s*:(?!:)`): the first name
/// of a `for (` header followed by a single `:`, not `::`, before any
/// character no declaration holds (an initializer, a call, a member access,
/// a literal). The declarator pattern never reads one, since a loop's name is
/// followed by its `:`; nor is a bit-field's `unsigned car : 1;` one.
///
/// Linear in the line: each `for (` header is read once, up to its first
/// such character or its declaration.
pub(crate) fn cpp_range_for_declaration(line: &str, receiver: &str) -> Option<CppRangeFor> {
    if !line.contains("for") || receiver.is_empty() {
        return None;
    }
    let bytes = line.as_bytes();
    let mut from = 0usize;
    while let Some(found) = line.get(from..).and_then(|rest| rest.find("for")) {
        let at = from + found;
        from = at + 3;
        if at > 0 && is_word_byte(bytes[at - 1]) {
            continue;
        }
        let mut open = at + 3;
        while open < bytes.len() && bytes[open].is_ascii_whitespace() {
            open += 1;
        }
        if bytes.get(open) != Some(&b'(') {
            continue;
        }
        let Some((name, colon)) = first_single_colon_name(bytes, open + 1) else {
            continue;
        };
        // The next match starts past this one's `:`.
        from = colon;
        if &line[name.0..name.1] != receiver {
            continue;
        }
        let head = &line[open + 1..name.0];
        let type_text = declared_type_tail(head)?;
        return Some(CppRangeFor {
            type_text,
            paren: open,
            colon,
        });
    }
    None
}

/// The first identifier at or past `start` followed by white space and a
/// single `:`, with the byte span of the name and the column past the `:`;
/// `None` once a character no declaration holds comes first.
fn first_single_colon_name(bytes: &[u8], start: usize) -> Option<((usize, usize), usize)> {
    let mut at = start;
    while at < bytes.len() {
        let byte = bytes[at];
        if matches!(
            byte,
            b';' | b'=' | b'(' | b')' | b'{' | b'}' | b'?' | b'.' | b'"' | b'\''
        ) {
            return None;
        }
        let starts_word = (byte == b'_' || byte.is_ascii_alphabetic())
            && (at == start || !is_word_byte(bytes[at - 1]));
        if !starts_word {
            at += 1;
            continue;
        }
        let mut end = at + 1;
        while end < bytes.len() && is_word_byte(bytes[end]) {
            end += 1;
        }
        let mut colon = end;
        while colon < bytes.len() && bytes[colon].is_ascii_whitespace() {
            colon += 1;
        }
        if bytes.get(colon) == Some(&b':') && bytes.get(colon + 1) != Some(&b':') {
            return Some(((at, end), colon + 1));
        }
        at = end;
    }
    None
}

/// The type a declaration's text ends with, as the declarator pattern reads
/// a type (upstream `CPP_DECLARED_TYPE_TAIL`).
fn declared_type_tail(head: &str) -> Option<String> {
    static TAIL: OnceLock<Regex> = OnceLock::new();
    let tail = TAIL.get_or_init(|| {
        // The declarator pattern's type (upstream #2536 `CPP_DECLARATOR_TYPE`),
        // qualifiers and annotations included, at the end of the text.
        let cv = r"(?-u:\b)(?:const|volatile|__restrict__|__restrict)(?-u:\b)";
        let annotation = r"(?-u:\b)(?:absl_nonnull|absl_nullable|absl_nullability_unknown|_Nonnull|_Nullable|_Null_unspecified|[A-Z][A-Z0-9]*_[A-Z0-9_]*)(?-u:\b)";
        let space = r"[\t\n\x0B\x0C\r ]";
        // Paired template arguments (upstream #2553 `CPP_TEMPLATE_ARGUMENTS`).
        let free = r"[^<>;=(){}]";
        let arguments = format!(
            r"<(?:{free}|<(?:{free}|<{free}*>)*>)*>(?:{space}*::{space}*[A-Za-z_][0-9A-Za-z_:]*)?"
        );
        Regex::new(&format!(
            r"([A-Za-z_][0-9A-Za-z_:]*(?:{space}*{arguments})?(?:{space}*(?:{cv}|[*&]+(?:{space}*{annotation})*))*){space}*$"
        ))
        .expect("declared type tail")
    });
    // Lists nested past the pattern's three levels are paired by hand.
    let read = crate::name_matcher::cpp_deep_template_arguments_blanked(head);
    tail.captures(&read)
        .and_then(|caps| caps.get(1))
        .map(|found| crate::name_matcher::cpp_declarator_type(&head[found.range()]))
}

/// Words a C++ declaration may open with before its type.
const CPP_DECL_SPECIFIERS: &[&str] = &[
    "static",
    "extern",
    "inline",
    "constexpr",
    "constinit",
    "thread_local",
    "register",
    "mutable",
    "const",
    "volatile",
    "typename",
    "struct",
    "class",
    "union",
    "enum",
];

/// Words that never are the type a declaration of variables opens with:
/// the scan's non-type words and these.
const CPP_NOT_A_DECLARED_TYPE: &[&str] = &[
    "typedef",
    "using",
    "namespace",
    "template",
    "friend",
    "operator",
    "public",
    "private",
    "protected",
    "virtual",
    "explicit",
    "static_assert",
    "asm",
    "try",
    "catch",
    "this",
    "true",
    "false",
    "nullptr",
];

/// The built-in types, which no listed name is.
const CPP_BUILT_IN_TYPES: &[&str] = &[
    "auto", "void", "bool", "char", "wchar_t", "char8_t", "char16_t", "char32_t", "short", "int",
    "long", "signed", "unsigned", "float", "double",
];

fn is_not_a_declared_type(word: &str) -> bool {
    CPP_NOT_A_DECLARED_TYPE.contains(&word) || crate::name_matcher::is_cpp_non_type_token(word)
}

/// Nor a declared variable's name: those, the specifiers and the built-in
/// types (`const Message& message, int, int)` ends a parameter list).
fn is_not_a_declared_name(word: &str) -> bool {
    is_not_a_declared_type(word)
        || CPP_DECL_SPECIFIERS.contains(&word)
        || CPP_BUILT_IN_TYPES.contains(&word)
}

/// The ASCII identifier at `code[i]`.
fn word_at(code: &[u8], i: usize) -> Option<&str> {
    let first = *code.get(i)?;
    if !(first == b'_' || first.is_ascii_alphabetic()) {
        return None;
    }
    let mut end = i + 1;
    while end < code.len() && is_word_byte(code[end]) {
        end += 1;
    }
    std::str::from_utf8(&code[i..end]).ok()
}

/// Past the white space at `code[i]`.
fn skip_space(code: &[u8], mut i: usize) -> usize {
    while i < code.len() && code[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Does a string or character literal open at `code[i]`?
fn opens_literal(code: &[u8], i: usize) -> bool {
    code[i] == b'"' || (code[i] == b'\'' && !(i > 0 && code[i - 1].is_ascii_digit()))
}

/// Past the bracket that closes the `(`, `[` or `{` at `code[i]`, over what
/// is nested or quoted inside: the line's length when the line ends first,
/// `None` when a bracket closes out of turn.
fn past_brackets(code: &[u8], mut i: usize) -> Option<usize> {
    let mut closers: Vec<u8> = Vec::new();
    while i < code.len() {
        match code[i] {
            b'(' => closers.push(b')'),
            b'[' => closers.push(b']'),
            b'{' => closers.push(b'}'),
            c @ (b')' | b']' | b'}') => {
                if closers.pop() != Some(c) {
                    return None;
                }
                if closers.is_empty() {
                    return Some(i + 1);
                }
            }
            _ if opens_literal(code, i) => i = cpp_literal_end(code, i),
            _ => {}
        }
        i += 1;
    }
    Some(code.len())
}

/// Where the initializer starting at `code[i]` ends: at the first `,`, `;`
/// or closing bracket outside its own brackets, or the line's end; `None`
/// when its brackets don't match. A `<` is no bracket here (`a < b`).
fn past_initializer(code: &[u8], mut i: usize) -> Option<usize> {
    while i < code.len() {
        match code[i] {
            b',' | b';' | b')' | b']' | b'}' => return Some(i),
            b'(' | b'[' | b'{' => i = past_brackets(code, i)?,
            _ if opens_literal(code, i) => i = cpp_literal_end(code, i) + 1,
            _ => i += 1,
        }
    }
    Some(i)
}

/// Past the template argument list opening at `code[i]` (`<`), or `None`
/// when it doesn't close on the line.
fn past_template_arguments(code: &[u8], mut i: usize) -> Option<usize> {
    let (mut angles, mut parens) = (0usize, 0usize);
    while i < code.len() {
        match code[i] {
            b'(' => parens += 1,
            b')' => parens = parens.checked_sub(1)?,
            _ if parens > 0 => {}
            b'<' => angles += 1,
            b'>' => {
                angles = angles.checked_sub(1)?;
                if angles == 0 {
                    return Some(i + 1);
                }
            }
            b';' | b'{' | b'}' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Past the type a C++ declaration opens with at `code[i]`
/// (`ns::Table<int, Box<int>>`, `::Foo`).
fn past_declared_type(code: &[u8], mut i: usize) -> Option<usize> {
    if code[i..].starts_with(b"::") {
        i = skip_space(code, i + 2);
    }
    let mut segment = 0usize;
    loop {
        let mut word = word_at(code, i)?;
        // `typename Traits<T>::template Rebind<U>`
        if word == "template" && segment > 0 {
            i = skip_space(code, i + word.len());
            word = word_at(code, i)?;
        }
        if is_not_a_declared_type(word) {
            return None;
        }
        i += word.len();
        let mut next = skip_space(code, i);
        if code.get(next) == Some(&b'<') {
            i = past_template_arguments(code, next)?;
            next = skip_space(code, i);
        }
        if !code[next..].starts_with(b"::") {
            return Some(i);
        }
        i = skip_space(code, next + 2);
        segment += 1;
    }
}

fn is_cv_word(word: &str) -> bool {
    matches!(word, "const" | "volatile" | "__restrict__" | "__restrict")
}

fn is_annotation_word(word: &str) -> bool {
    matches!(
        word,
        "absl_nonnull"
            | "absl_nullable"
            | "absl_nullability_unknown"
            | "_Nonnull"
            | "_Nullable"
            | "_Null_unspecified"
    ) || {
        let bytes = word.as_bytes();
        bytes.first().is_some_and(u8::is_ascii_uppercase)
            && bytes
                .iter()
                .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            && bytes[1..].contains(&b'_')
    }
}

/// Past an ALL-CAPS annotation macro's call at `code[i]` (`GUARDED_BY(mu_)`).
fn past_trailing_annotation(code: &[u8], i: usize) -> Option<usize> {
    let word = word_at(code, i)?;
    if !is_annotation_word(word) || word.starts_with('_') || word.starts_with("absl") {
        return None;
    }
    let open = skip_space(code, i + word.len());
    if code.get(open) != Some(&b'(') {
        return None;
    }
    let close = code[open + 1..]
        .iter()
        .position(|&b| b == b')' || b == b'(')?;
    (code[open + 1 + close] == b')').then_some(open + close + 2)
}

/// A name a C++ declaration lists after its first: its name, the type the
/// declaration opens with plus this name's own `*`s and `&`s.
#[derive(Debug, PartialEq, Eq)]
struct ListedName<'c> {
    name: &'c str,
    type_text: String,
}

/// The names after the first that the C++ declaration starting at
/// `code[start]` lists, or `None` when no declaration starts there
/// (upstream #2698 `cppDeclaratorsAfterFirst`). In a `for`, `if` or `switch`
/// header a `)` may end it; one that runs on past the line ends with it. A
/// declarator's `*`s and `&`s are its own, and so are the cv-qualifiers and
/// annotations the declarator pattern reads past. Linear in the text.
fn declarators_after_first<'c>(
    line: &'c str,
    start: usize,
    in_header: bool,
) -> Option<Vec<ListedName<'c>>> {
    let code = line.as_bytes();
    let mut i = skip_space(code, start);
    while let Some(word) = word_at(code, i).filter(|word| CPP_DECL_SPECIFIERS.contains(word)) {
        i = skip_space(code, i + word.len());
    }
    let type_at = i;
    i = past_declared_type(code, i)?;
    let type_text = &line[type_at..i];
    let mut listed = Vec::new();
    let mut first = true;
    loop {
        let mut pointer = String::new();
        i = skip_space(code, i);
        loop {
            if let Some(&c @ (b'*' | b'&')) = code.get(i) {
                pointer.push(c as char);
                i = skip_space(code, i + 1);
                continue;
            }
            let Some(word) = word_at(code, i) else {
                break;
            };
            // An annotation after a `*` or `&` is one only when the name
            // still follows it.
            let after = skip_space(code, i + word.len());
            let still_named =
                matches!(code.get(after), Some(b'*' | b'&')) || word_at(code, after).is_some();
            if !is_cv_word(word)
                && !(!pointer.is_empty() && is_annotation_word(word) && still_named)
            {
                break;
            }
            i = skip_space(code, i + word.len());
        }
        // `Foo a,` with the rest of the list on the next line.
        if i >= code.len() && !first && pointer.is_empty() {
            return Some(listed);
        }
        let name = word_at(code, i)?;
        if is_not_a_declared_name(name) {
            return None;
        }
        i = skip_space(code, i + name.len());
        // `Foo Bar::baz` defines a member of Bar.
        if code[i..].starts_with(b"::") {
            return None;
        }
        while let Some(past) = past_trailing_annotation(code, i) {
            i = skip_space(code, past);
        }
        if !first {
            listed.push(ListedName {
                name,
                type_text: format!("{type_text}{pointer}"),
            });
        }
        while code.get(i) == Some(&b'[') {
            i = skip_space(code, past_brackets(code, i)?);
        }
        match code.get(i) {
            Some(b'(' | b'{') => i = past_brackets(code, i)?,
            Some(b'=') if code.get(i + 1) != Some(&b'=') => i = past_initializer(code, i + 1)?,
            _ => {}
        }
        i = skip_space(code, i);
        if i >= code.len() || code[i] == b';' || (in_header && code[i] == b')') {
            return Some(listed);
        }
        if code[i] != b',' {
            return None;
        }
        i += 1;
        first = false;
    }
}

/// How many places a declaration may start at are tried on one line.
const LISTED_STARTS: usize = 64;

/// Could `line` list `receiver` after a comma (upstream #2698
/// `buildListedDeclaratorRegex`'s `,(?:\s|[*&]|cv|annotation)*\bname\b`)?
fn may_list_receiver(line: &str, receiver: &str) -> bool {
    if !line.contains(',') {
        return false;
    }
    let bytes = line.as_bytes();
    crate::name_matcher::word_occurrences(line, receiver).any(|at| {
        let mut cursor = at;
        loop {
            while cursor > 0
                && (bytes[cursor - 1].is_ascii_whitespace()
                    || matches!(bytes[cursor - 1], b'*' | b'&'))
            {
                cursor -= 1;
            }
            if cursor > 0 && bytes[cursor - 1] == b',' {
                return true;
            }
            let mut word = cursor;
            while word > 0 && is_word_byte(bytes[word - 1]) {
                word -= 1;
            }
            if word == cursor {
                return false;
            }
            let text = &line[word..cursor];
            if !(is_cv_word(text) || is_annotation_word(text)) {
                return false;
            }
            cursor = word;
        }
    })
}

/// The type the declaration on the code `line` gives `receiver` when the
/// name follows another in the declaration's list (upstream #2698
/// `matchCppListedDeclarator`): `ByteBuffer symbols_found, strings_found;`,
/// `Foo* a = nullptr, *b;`, `Bar a{1}, b(2);`. The type is the one the
/// declaration opens with plus this name's own `*`s and `&`s, since `Foo *a,
/// b;` declares one pointer. A comma in template arguments, in a call's or
/// a constructor's arguments, or in an expression lists no name. A
/// declaration opens the line, follows a statement or a brace, or opens a
/// `for`, `if` or `switch` header. At most [`LISTED_STARTS`] places are
/// tried, each read in time linear in the line.
pub(crate) fn cpp_listed_declarator(line: &str, receiver: &str) -> Option<String> {
    if !may_list_receiver(line, receiver) {
        return None;
    }
    let code = line.as_bytes();
    let mut tried = 0usize;
    for start in std::iter::once(None).chain((0..code.len()).map(Some)) {
        let header = match start {
            None => false,
            Some(at) => {
                let c = code[at];
                let header = c == b'(' && {
                    let before = line[..at].trim_end();
                    let word_start = before
                        .bytes()
                        .rposition(|b| !is_word_byte(b))
                        .map_or(0, |p| p + 1);
                    matches!(&before[word_start..], "for" | "if" | "switch")
                };
                if !matches!(c, b';' | b'{' | b'}') && !header {
                    continue;
                }
                header
            }
        };
        tried += 1;
        if tried > LISTED_STARTS {
            return None;
        }
        let from = start.map_or(0, |at| at + 1);
        if let Some(named) = declarators_after_first(line, from, header)
            .and_then(|names| names.into_iter().find(|listed| listed.name == receiver))
        {
            return Some(named.type_text);
        }
    }
    None
}

/// How many lines above a declaration whose type began earlier are read.
pub(crate) const BEGUN_ABOVE_LINES: usize = 6;

/// How the scan of [`crate::name_matcher::cpp_type_began_above`] reads a
/// text's `<` and `>` from its start: the most `>`s that, past the `<`s
/// before them, close none (`deficit`: a scan starting `depth` `<`s deep
/// meets a `>` closing none when `deficit > depth`, so the text alone has
/// one when `deficit > 0`), and the `<`s it leaves open net of its `>`s
/// (`open`). A text joined of others reads as they do in turn
/// ([`cpp_angles_left_open`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CppAngles {
    pub(crate) deficit: usize,
    pub(crate) open: isize,
}

impl CppAngles {
    pub(crate) fn of(text: &str) -> Self {
        let (mut excess, mut deficit) = (0isize, 0usize);
        for byte in text.bytes() {
            match byte {
                b'<' => excess -= 1,
                b'>' => {
                    excess += 1;
                    deficit = deficit.max(usize::try_from(excess).unwrap_or(0));
                }
                _ => {}
            }
        }
        Self {
            deficit,
            open: -excess,
        }
    }
}

/// The `<`s that texts read in turn from the first (lines joined by a
/// space) leave open, `None` when one of them meets a `>` closing none:
/// [`crate::name_matcher::cpp_type_began_above`] of the joined text and a
/// text after it, of `after` angles, is `None` or `after.deficit` past it.
pub(crate) fn cpp_angles_left_open<'a>(
    texts: impl IntoIterator<Item = &'a CppAngles>,
) -> Option<usize> {
    let mut depth = 0usize;
    for angles in texts {
        if angles.deficit > depth {
            return None;
        }
        // Never below zero: the text closes at most `deficit` of them.
        depth = depth.saturating_add_signed(angles.open);
    }
    Some(depth)
}

/// The type a declaration of `receiver` on the code `line` (the file's
/// `index`th) declares when its type is written on lines above, read with
/// them (upstream #2555 `cppDeclarationBegunAbove`):
///  - the end of a type begun above, its text before the name closing a `<`
///    an earlier line opened (protobuf's `const
///    google::protobuf::internal::ExtensionIdentifier<` above `FeatureSet,
///    TypeTraitsT, field_type, is_packed>& extension) const {`): lines are
///    joined, up to six, until the brackets pair;
///  - a type alone on the line above, the name starting this one (rocksdb's
///    `std::unordered_map<std::string, std::shared_ptr<const
///    TableProperties>>` above `props;`).
///
/// `code_at` gives a line as code, `read` the type a declarator reads of a
/// text. `None` when the line needs no line above, or the lines read
/// together declare no type there. At most six lines are read and joined:
/// the text before the name and each line above are read for their
/// brackets once ([`CppAngles`]), and the lines are joined once, where the
/// brackets pair.
pub(crate) fn cpp_declaration_begun_above(
    index: usize,
    line: &str,
    receiver: &str,
    code_at: &dyn Fn(usize) -> String,
    read: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if index == 0 {
        return None;
    }
    let bytes = line.as_bytes();
    let at = crate::name_matcher::word_occurrences(line, receiver).next()?;
    let head = &line[..at];
    if bytes[..at]
        .iter()
        .all(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'*' | b'&'))
    {
        let above = code_at(index - 1);
        return crate::name_matcher::is_cpp_type_line(&above)
            .then(|| read(&format!("{above} {line}")))
            .flatten();
    }
    // Only such a line can need the lines above (its head has a `>` closing
    // no `<`, `cpp_type_began_above`): every other line naming the receiver
    // is spared joining them.
    let head = CppAngles::of(head);
    if head.deficit == 0 {
        return None;
    }
    // The lines read so far, nearest first. The joining stops at the first
    // line whose text, read on through the lines below it to the head,
    // meets no `>` closing none.
    let mut above: Vec<(String, CppAngles)> = Vec::new();
    for j in (index.saturating_sub(BEGUN_ABOVE_LINES)..index).rev() {
        let code = code_at(j);
        let angles = CppAngles::of(&code);
        above.push((code, angles));
        if cpp_angles_left_open(above.iter().rev().map(|(_, angles)| angles))
            .is_some_and(|open| head.deficit <= open)
        {
            let mut text = String::with_capacity(
                above.iter().map(|(code, _)| code.len() + 1).sum::<usize>() + line.len(),
            );
            for (code, _) in above.iter().rev() {
                text.push_str(code);
                text.push(' ');
            }
            text.push_str(line);
            return read(&text);
        }
    }
    None
}

/// Does `line` (code) end a declaration of `receiver` begun on an earlier
/// line: a templated type whose `>`s outnumber its `<`s before the name
/// (upstream #2553 `cppEndsDeclarationBegunAbove`)? rocksdb's
/// `std::unique_ptr<BlobContents>>>& blob_reqs` under `autovector<std::pair<
/// BlobReadRequest*,`: the declarator reads no type there, since its template
/// arguments pair their brackets. (`this->blob_reqs` and `in >> blob_reqs`
/// declare nothing.) Read by hand, linear in the line for each place it
/// writes the name.
pub(crate) fn cpp_ends_declaration_begun_above(line: &str, receiver: &str) -> bool {
    if receiver.is_empty() || !line.contains('>') {
        return false;
    }
    let bytes = line.as_bytes();
    let mut from = 0usize;
    while let Some(found) = line.get(from..).and_then(|rest| rest.find(receiver)) {
        let at = from + found;
        from = at + receiver.len();
        let ends_word = bytes
            .get(at + receiver.len())
            .is_none_or(|&byte| !is_word_byte(byte));
        if (at > 0 && is_word_byte(bytes[at - 1])) || !ends_word {
            continue;
        }
        // Back over what may stand between the type and the name: white
        // space, `*`, `&`, `const`, `volatile`.
        let mut cursor = at;
        loop {
            while cursor > 0
                && (bytes[cursor - 1].is_ascii_whitespace()
                    || matches!(bytes[cursor - 1], b'*' | b'&'))
            {
                cursor -= 1;
            }
            let word = line[..cursor]
                .rsplit(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
                .next()
                .unwrap_or("");
            if matches!(word, "const" | "volatile")
                && (cursor == word.len() || !is_word_byte(bytes[cursor - word.len() - 1]))
            {
                cursor -= word.len();
                continue;
            }
            break;
        }
        if cursor == 0 || bytes[cursor - 1] != b'>' {
            continue;
        }
        // The text the type may span: back to a character no declaration's
        // template arguments hold.
        let mut start = cursor - 1;
        while start > 0 && !matches!(bytes[start - 1], b';' | b'=' | b'(' | b')' | b'{' | b'}') {
            start -= 1;
        }
        // Its leftmost name followed by `<`, not after a word or `::`.
        let mut k = start;
        while k < cursor {
            let begins = (bytes[k] == b'_' || bytes[k].is_ascii_alphabetic())
                && (k == 0 || !(is_word_byte(bytes[k - 1]) || bytes[k - 1] == b':'));
            if !begins {
                k += 1;
                continue;
            }
            let mut end = k + 1;
            while end < cursor && (is_word_byte(bytes[end]) || bytes[end] == b':') {
                end += 1;
            }
            let mut open = end;
            while open < cursor && bytes[open].is_ascii_whitespace() {
                open += 1;
            }
            if open + 1 < cursor && bytes[open] == b'<' {
                return crate::name_matcher::cpp_type_began_above(&line[k..cursor]);
            }
            k = end;
        }
    }
    false
}

/// Where the C or C++ string or character literal opening at `bytes[start]`
/// closes, or the line's end (upstream `cppLiteralEnd`).
fn cpp_literal_end(bytes: &[u8], start: usize) -> usize {
    let quote = bytes[start];
    let mut at = start + 1;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            at += 2;
            continue;
        }
        if bytes[at] == quote {
            return at;
        }
        at += 1;
    }
    bytes.len()
}

/// Where a `for` header and body stand in the text read so far.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForPhase {
    Before,
    Header,
    Gap,
    Block,
    Statement,
}

/// Is byte column `use_column` of line `use_line` inside the body of the
/// `for` whose header opens at `lines[line][paren]` (upstream #2439
/// `cppForBodyEncloses`)? A range-based for's variable is in scope there and
/// nowhere else: after the loop, or in a later function, the same name is
/// some other variable. The body runs to the `}` closing a braced body, or
/// to the end of its one statement: the first `;` or closing `}` at its own
/// depth, so an `else` after it is not counted. Comments and literals are
/// skipped, and a `for` inside one (commented-out code, a code generator's
/// template) has no body.
///
/// Linear in the text from the loop to the call, read once.
pub(crate) fn cpp_for_body_encloses(
    lines: &[&str],
    line: usize,
    paren: usize,
    use_line: usize,
    use_column: usize,
) -> bool {
    let mut phase = ForPhase::Before;
    let mut depth = 0i64;
    let mut comment = false;
    let last = use_line.min(lines.len().saturating_sub(1));
    for (index, text) in lines.iter().enumerate().take(last + 1).skip(line) {
        let bytes = text.as_bytes();
        let end = if index == use_line {
            use_column.min(bytes.len())
        } else {
            bytes.len()
        };
        let mut c = 0usize;
        while c < end {
            let ch = bytes[c];
            if comment {
                if ch == b'*' && bytes.get(c + 1) == Some(&b'/') {
                    comment = false;
                    c += 1;
                }
                c += 1;
                continue;
            }
            if ch == b'/' && bytes.get(c + 1) == Some(&b'/') {
                break;
            }
            if ch == b'/' && bytes.get(c + 1) == Some(&b'*') {
                comment = true;
                c += 2;
                continue;
            }
            // (A `'` after a digit separates digits: `1'000'000`.)
            if ch == b'"' || (ch == b'\'' && !(c > 0 && bytes[c - 1].is_ascii_digit())) {
                c = cpp_literal_end(bytes, c) + 1;
                continue;
            }
            match phase {
                ForPhase::Before => {
                    if index == line && c == paren {
                        phase = ForPhase::Header;
                        depth = 1;
                    }
                    c += 1;
                    continue;
                }
                ForPhase::Header => {
                    if ch == b'(' {
                        depth += 1;
                    } else if ch == b')' {
                        depth -= 1;
                        if depth == 0 {
                            phase = ForPhase::Gap;
                        }
                    }
                    c += 1;
                    continue;
                }
                ForPhase::Gap => {
                    let (white, width) = if ch.is_ascii() {
                        (ch.is_ascii_whitespace(), 1)
                    } else {
                        let decoded = text.get(c..).and_then(|rest| rest.chars().next());
                        (
                            decoded.is_some_and(char::is_whitespace),
                            decoded.map_or(1, char::len_utf8),
                        )
                    };
                    if white {
                        c += width;
                        continue;
                    }
                    phase = if ch == b'{' {
                        ForPhase::Block
                    } else {
                        ForPhase::Statement
                    };
                }
                ForPhase::Block | ForPhase::Statement => {}
            }
            match ch {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' => depth -= 1,
                b'}' => {
                    depth -= 1;
                    if depth <= 0 {
                        return false;
                    }
                }
                b';' if depth <= 0 && phase == ForPhase::Statement => return false,
                _ => {}
            }
            c += 1;
        }
    }
    !matches!(phase, ForPhase::Before | ForPhase::Header)
}

/// Standard-library types whose `->` reaches the value they hold.
const CPP_STD_HOLDERS: &[&str] = &["unique_ptr", "shared_ptr", "optional"];

/// The type a standard smart pointer or optional written as `raw` holds
/// (`Iterator` for `std::unique_ptr<Iterator>`), or `None`.
pub(crate) fn cpp_std_held_type(raw: &str) -> Option<String> {
    let holder = cpp_type_segments(raw)?;
    if holder.len() != 2 || holder[0] != "std" || !CPP_STD_HOLDERS.contains(&holder[1].as_str()) {
        return None;
    }
    cpp_template_arguments(raw)?.into_iter().next()
}

/// Where a type the calling function writes is looked up from: the function
/// itself, so a class local to it is found first.
pub(crate) fn cpp_call_site(
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppNameSite {
    CppNameSite {
        scope: if caller.kind == NodeKind::File {
            String::new()
        } else {
            caller.qualified_name.clone()
        },
        file: reference.file_path.clone(),
        line: reference.line,
        parameters: template_parameters_around(caller, context),
        self_id: None,
    }
}

/// What a typed C++ call settles: an edge, no edge, or nothing, so the call
/// goes on to the strategies after it.
#[derive(Debug)]
pub(crate) enum CppTypedCall {
    Call(ResolvedRef),
    NoEdge,
    AsBefore,
}

/// A `->` call on a C++ receiver declared as a standard smart pointer or
/// optional (`std::unique_ptr<Iterator> iter; iter->Valid()`) calls a member
/// of the type it holds (upstream #2440 `matchCppHeldTypeCall`). That type is
/// looked up as C++ looks it up where the call is written
/// ([`cpp_class_written`]): looking it up by its last name finds namesakes,
/// as rocksdb's nested `MemTableRep::Iterator` is to the `Iterator` the call
/// means, which inherits `Valid` from `IteratorBase`.
///  - [`CppTypedCall::Call`]: the member of the class it names, or of a class
///    that class derives from.
///  - [`CppTypedCall::NoEdge`]: no project method is called: the type is a
///    template parameter's, a library type (`std::unique_ptr<std::deque<…>>`)
///    or an alias of one, or a class that surely lacks the method
///    ([`cpp_lacks_method`]: not when a class template's specialization or a
///    base the index doesn't link may declare it; upstream #2530).
///  - [`CppTypedCall::AsBefore`]: `raw` declares no such holder, or the type
///    it holds is none the project declares (a generated message, a class
///    the index doesn't name).
pub(crate) fn match_cpp_held_type_call(
    raw: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppTypedCall {
    let Some(held) = cpp_std_held_type(raw) else {
        return CppTypedCall::AsBefore;
    };
    if !is_cpp_library_type(raw, context) {
        return CppTypedCall::AsBefore;
    }
    let Some(caller) = context.get_node_by_id_shared(&reference.from_node_id) else {
        return CppTypedCall::AsBefore;
    };
    if is_cpp_pointer_type(&held) {
        return CppTypedCall::AsBefore;
    }
    if is_cpp_library_type(&held, context) {
        return CppTypedCall::NoEdge;
    }
    let site = cpp_call_site(&caller, reference, context);
    let (node, exact) = match class_written(&held, &site, reference, context) {
        CppWrittenClass::NotFound => return CppTypedCall::AsBefore,
        // A template parameter's type (`std::unique_ptr<T>`, `typename
        // T::Iter`) names no particular class.
        CppWrittenClass::NoClass => return CppTypedCall::NoEdge,
        CppWrittenClass::Found { node, exact } => (node, exact),
    };
    if !is_class_kind(node.kind) {
        // An alias that leads to none of the project's classes. When it
        // names a library type (`using VectorWalPtr = std::vector<…>;`) or a
        // template parameter's, nothing of the project's is called.
        // Otherwise it may be one each `#if` arm declares differently
        // (rocksdb's `port::Thread`) or name a class the index keeps under
        // another namespace: no telling.
        return match resolve_cpp_aliased_type(&held, reference, context) {
            CppAliased::Unreadable => CppTypedCall::NoEdge,
            CppAliased::Followed(aliased)
                if is_cpp_library_type(&aliased.target.join("::"), context) =>
            {
                CppTypedCall::NoEdge
            }
            _ => CppTypedCall::AsBefore,
        };
    }
    if let Some(method) = cpp_method_of(&node, method_name, reference, context) {
        return CppTypedCall::Call(ResolvedRef::new(
            reference.clone(),
            method.id.clone(),
            if exact { 0.9 } else { 0.85 },
            ResolvedBy::InstanceMethod,
        ));
    }
    if cpp_lacks_method(&node, context) {
        CppTypedCall::NoEdge
    } else {
        CppTypedCall::AsBefore
    }
}

/// A C++ member call on a receiver the calling function or its class
/// declares (`Iterator* iter; iter->Valid()`, `const Slice& key;
/// key.size()`), with the operator that declaration takes (`->` on a
/// pointer, `.` on a value or reference), calls a member of the class the
/// declared type names, looked up as for a smart pointer's held type; a type
/// named through an alias is the class the alias names (upstream #2493
/// `matchCppDeclaredTypeCall`). The type's last name alone finds namesakes:
/// rocksdb's `Iterator* iter; iter->Valid()` reached
/// `MemTableRep::Iterator::Valid`, while the `Iterator` the code means
/// inherits `Valid` from `IteratorBase`.
///  - [`CppTypedCall::Call`]: the member of that class, or of a class it
///    derives from.
///  - [`CppTypedCall::NoEdge`]: that class surely has no such method
///    ([`cpp_lacks_method`]): protobuf's descriptor accessors aren't indexed,
///    and `field->full_name()` reached unrelated classes' by the method's
///    name.
///  - [`CppTypedCall::AsBefore`]: the declaration may be another variable's
///    (read from elsewhere, past one of the receiver the scan couldn't read,
///    or not taking that operator), or the lookup doesn't place the type: a
///    library type, a template parameter's, an alias of a type outside the
///    project, a name nothing the file sees declares, or one only the class
///    of that name the file can see shares.
pub(crate) fn match_cpp_declared_type_call(
    receiver: &str,
    method_name: &str,
    declaration: &crate::name_matcher::CppReceiverDeclaration,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppTypedCall {
    if !declaration.callers || declaration.shadowed || declaration.raw.is_empty() {
        return CppTypedCall::AsBefore;
    }
    let operator = if declaration.pointer { "->" } else { "." };
    if crate::name_matcher::cpp_member_operator(receiver, reference, context) != Some(operator) {
        return CppTypedCall::AsBefore;
    }
    // A type from outside the project with a lowercase name calls that
    // type's own member, through `.` or a raw pointer's `->` (upstream
    // #2413, applied before any lookup by the type's last name since #2532):
    // leveldb's `std::string data_; data_.data()` went to `Slice::data`, and
    // fmt declares an `ostream` of its own with a `flush`. (Not so for `->`
    // on a value, a smart pointer, optional or iterator handing the call to
    // its element type, which the operator check above leaves be.)
    if !declaration.aliased && is_cpp_library_type(&declaration.raw, context) {
        return CppTypedCall::NoEdge;
    }
    let Some(caller) = context.get_node_by_id_shared(&reference.from_node_id) else {
        return CppTypedCall::AsBefore;
    };
    // An alias was followed from the calling function, through typedefs of
    // its own the index doesn't hold: the class it names, by its qualified
    // name.
    let aliased_class = declaration
        .alias
        .as_ref()
        .and_then(|alias| crate::cpp_type_aliases::cpp_aliased_class(alias, context));
    if declaration.aliased && aliased_class.is_none() {
        return CppTypedCall::AsBefore;
    }
    // An `auto` variable's type is looked up where it is written: where its
    // range's type or its initializer's function is declared.
    let site = declaration.declared.as_ref().map_or_else(
        || cpp_call_site(&caller, reference, context),
        |declared| declared.site.clone(),
    );
    let written = aliased_class
        .as_ref()
        .map_or_else(|| declaration.raw.clone(), |class| format!("::{class}"));
    let class = match class_written(&written, &site, reference, context) {
        CppWrittenClass::Found { node, exact: true } if is_class_kind(node.kind) => node,
        // `absl::Status status; status.ok()` reached `upb::Status::ok`: a
        // type under a namespace the project declares nothing in is from
        // outside it (upstream #2532).
        CppWrittenClass::NotFound
            if aliased_class.is_none()
                && crate::cpp_chains::is_cpp_outside_qualified_type(
                    &declaration.raw,
                    &site,
                    context,
                ) =>
        {
            return CppTypedCall::NoEdge;
        }
        _ => return CppTypedCall::AsBefore,
    };
    if let Some(method) = cpp_method_of(&class, method_name, reference, context) {
        return CppTypedCall::Call(ResolvedRef::new(
            reference.clone(),
            method.id.clone(),
            0.9,
            ResolvedBy::InstanceMethod,
        ));
    }
    if cpp_lacks_method(&class, context) {
        CppTypedCall::NoEdge
    } else {
        CppTypedCall::AsBefore
    }
}

/// Whether a C++ class with no method of a name, its own or one it inherits
/// through its base edges, surely has none (upstream #2530
/// `cppLacksMethod`): it is no class template, whose specializations may
/// declare members the template doesn't, and every base on the way is one
/// the walk follows ([`cpp_bases_known`]). The held types and the declared
/// types share this one verdict.
pub(crate) fn cpp_lacks_method(class: &Node, context: &dyn ResolutionContext) -> bool {
    template_parameters_around(class, context).is_empty() && cpp_bases_known(class, context)
}

/// The base specifiers a C or C++ class declaration writes (`public
/// Base<T>`, `private Mixin`), read from its own head, at most twelve lines;
/// none for a forward declaration (upstream `cppBaseSpecifiers`). Kept for
/// the pass.
pub(crate) fn cpp_base_specifiers(
    declaration: &Node,
    context: &dyn ResolutionContext,
) -> Arc<Vec<String>> {
    let tables = context.name_matcher_tables();
    memo_or(
        &tables.cpp_receivers().base_specifiers,
        declaration.id.clone(),
        || Arc::new(base_specifiers(declaration, context)),
    )
}

fn base_specifiers(declaration: &Node, context: &dyn ResolutionContext) -> Vec<String> {
    let Some(facts) = context.source_facts(&declaration.file_path) else {
        return Vec::new();
    };
    base_specifiers_in(declaration, &facts)
}

/// [`cpp_base_specifiers`] of `declaration`, whose file's facts are
/// `facts`: shared with the sync's member rows.
pub(crate) fn base_specifiers_in(
    declaration: &Node,
    facts: &crate::source_facts::SourceFacts,
) -> Vec<String> {
    let Ok(first) = usize::try_from(declaration.start_line - 1) else {
        return Vec::new();
    };
    if first >= facts.line_count() {
        return Vec::new();
    }
    let last = (first + 12).min(facts.line_count());
    let non_code = facts.cpp_non_code();
    let text = (first..last)
        .map(|index| {
            // Block comments and literals blanked first (upstream #2552).
            let blanked = cpp_literals_blanked(facts.line(index), index, &non_code);
            let line = if index == first {
                from_column(&blanked, declaration.start_column)
            } else {
                &blanked
            };
            crate::name_matcher::cpp_code_of(line).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let Some(brace) = text.find('{') else {
        return Vec::new();
    };
    let head = &text[..brace];
    if head.contains(';') {
        return Vec::new();
    }
    let bytes = head.as_bytes();
    let Some(colon) = (0..bytes.len()).find(|&at| {
        bytes[at] == b':' && (at == 0 || bytes[at - 1] != b':') && bytes.get(at + 1) != Some(&b':')
    }) else {
        return Vec::new();
    };
    static ACCESS: OnceLock<Regex> = OnceLock::new();
    let access = ACCESS.get_or_init(|| {
        Regex::new(r"\b(?:public|protected|private|virtual)\b").expect("access specifier")
    });
    crate::cpp_namespaces::split_cpp_top_level(&head[colon + 1..])
        .iter()
        .map(|specifier| access.replace_all(specifier, " ").trim().to_string())
        .collect()
}

/// Whether every base C++ class `class` writes, and every base of those, is
/// one [`cpp_method_of`] walks (a base edge to a class) or a library type
/// such as `std::runtime_error`, which declares no project method (upstream
/// #2493 `cppBasesKnown`). A base the index doesn't link may declare any
/// method: protobuf's `FlatAllocator` derives from a `decltype(…)` that names
/// `FlatAllocatorImpl`. Visits each class once, four bases deep.
pub(crate) fn cpp_bases_known(class: &Node, context: &dyn ResolutionContext) -> bool {
    bases_known(&class.qualified_name, context, 0, &mut HashSet::new())
}

fn bases_known(
    class: &str,
    context: &dyn ResolutionContext,
    depth: u32,
    seen: &mut HashSet<String>,
) -> bool {
    if !seen.insert(class.to_string()) {
        return true;
    }
    if !context.reads_supertype_nodes() {
        return false;
    }
    for declaration in context.get_nodes_by_qualified_name_shared(class) {
        if !is_c_family(&declaration) || !is_class_kind(declaration.kind) {
            continue;
        }
        let bases = context.get_supertype_nodes(&declaration.id);
        let written = cpp_base_specifiers(&declaration, context)
            .iter()
            .filter(|specifier| !is_cpp_library_type(specifier, context))
            .count();
        // (The method walk looks no deeper than this.)
        let unknown = if depth >= MAX_BASE_DEPTH {
            bases.len() + written > 0
        } else {
            written > bases.len()
        };
        if unknown {
            return false;
        }
        for base in bases {
            if !is_class_kind(base.kind)
                || !bases_known(&base.qualified_name, context, depth + 1, seen)
            {
                return false;
            }
        }
    }
    true
}

/// C++ class `class`'s method `name`: its own, else the nearest one of a
/// class it derives from, through the base edges every declaration of
/// `class` has (upstream #2440 `cppMethodOf`). Kept for the pass.
pub(crate) fn cpp_method_of(
    class: &Node,
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let tables = context.name_matcher_tables();
    let key = (
        class.qualified_name.clone(),
        name.to_string(),
        reference.file_path.clone(),
        reference.language,
    );
    memo_or(&tables.cpp_receivers().methods, key, || {
        method_of(
            &class.qualified_name,
            name,
            reference,
            context,
            0,
            &mut HashSet::new(),
        )
    })
}

/// [`cpp_method_of`] from `depth` bases down, past the classes in `seen`.
fn method_of(
    class: &str,
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
    seen: &mut HashSet<String>,
) -> Option<Arc<Node>> {
    let want = format!("{class}::{name}");
    let own: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&want)
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Method && same_language_family(node.language, reference.language)
        })
        .collect();
    if let Some(first) = prefer_call_site_file(own, &reference.file_path)
        .into_iter()
        .next()
    {
        return Some(first);
    }
    seen.insert(class.to_string());
    if depth >= MAX_BASE_DEPTH || !context.reads_supertype_nodes() {
        return None;
    }
    for declaration in context.get_nodes_by_qualified_name_shared(class) {
        if !is_c_family(&declaration) || !is_class_kind(declaration.kind) {
            continue;
        }
        for base in context.get_supertype_nodes(&declaration.id) {
            if !is_class_kind(base.kind) || seen.contains(&base.qualified_name) {
                continue;
            }
            if let Some(inherited) = method_of(
                &base.qualified_name,
                name,
                reference,
                context,
                depth + 1,
                seen,
            ) {
                return Some(inherited);
            }
        }
    }
    None
}

/// A C++ type as written (`const autovector<ColumnFamilyData*>&`), with the
/// site the names in it are looked up from ([`cpp_class_written`]): the
/// scope, file and line it is written at, and the template parameters in
/// scope there (upstream #2492 `CppWrittenType`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CppWrittenType {
    /// A method expansion supplied a return type in this receiver chain.
    pub(crate) via_macro: bool,
    pub(crate) text: String,
    pub(crate) site: CppNameSite,
}

impl CppWrittenType {
    fn with_text(&self, text: impl Into<String>) -> Self {
        Self {
            via_macro: self.via_macro,
            text: text.into(),
            site: self.site.clone(),
        }
    }
}

/// The standard library's and abseil's containers whose elements are their
/// first template argument. A map's elements are key and value pairs, whose
/// `first` and `second` are no receiver of a call this resolves.
const CPP_LIBRARY_SEQUENCES: &[&str] = &[
    "vector",
    "list",
    "forward_list",
    "deque",
    "set",
    "multiset",
    "unordered_set",
    "unordered_multiset",
    "array",
    "span",
    "initializer_list",
    "Span",
    "InlinedVector",
    "FixedArray",
    "flat_hash_set",
    "node_hash_set",
    "btree_set",
    "btree_multiset",
];

/// Widely used project containers of the same kind: protobuf's repeated
/// fields, rocksdb's `autovector`.
const CPP_PROJECT_SEQUENCES: &[&str] = &["RepeatedField", "RepeatedPtrField", "autovector"];

/// A written type without clang's and abseil's nullability annotations
/// (`const FieldDescriptor* absl_nonnull`), which are no part of its name.
fn cpp_without_nullability(text: &str) -> String {
    static NULLABILITY: OnceLock<Regex> = OnceLock::new();
    let nullability = NULLABILITY.get_or_init(|| {
        Regex::new(
            r"\b(?:absl_nonnull|absl_nullable|absl_nullability_unknown|_Nonnull|_Nullable|_Null_unspecified)\b",
        )
        .expect("nullability")
    });
    nullability
        .replace_all(text, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Is `node` a C or C++ function or method?
fn is_cpp_function_node(node: &Node) -> bool {
    matches!(node.kind, NodeKind::Method | NodeKind::Function) && is_c_family(node)
}

/// Where the `(` that the `)` at byte `close` of `text` closes opens.
pub(crate) fn cpp_opening_paren(text: &str, close: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (at, byte) in text.as_bytes()[..=close].iter().enumerate().rev() {
        match byte {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// `text` from byte `column`, floored to a character boundary.
fn from_column(text: &str, column: i64) -> &str {
    let mut at = usize::try_from(column).unwrap_or(0).min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    &text[at..]
}

/// Is `bytes[at..]` the C++ name `name` (an `operator…` written with or
/// without a space after `operator`), followed by white space and a `(`?
/// The byte past the name's end, then.
fn names_function_at(bytes: &[u8], at: usize, name: &str) -> Option<usize> {
    let name = name.as_bytes();
    let mut end = at;
    if let Some(rest) = name.strip_prefix(b"operator") {
        if !bytes[at..].starts_with(b"operator") {
            return None;
        }
        end += b"operator".len();
        while end < bytes.len() && bytes[end].is_ascii_whitespace() {
            end += 1;
        }
        if !bytes[end..].starts_with(rest) {
            return None;
        }
        end += rest.len();
    } else {
        if !bytes[at..].starts_with(name) {
            return None;
        }
        end += name.len();
    }
    let mut open = end;
    while open < bytes.len() && bytes[open].is_ascii_whitespace() {
        open += 1;
    }
    (bytes.get(open) == Some(&b'(')).then_some(end)
}

/// Where the chain of `Ident<args>::` qualifiers that ends right before byte
/// `at` of `bytes` begins (upstream's `(?:\b[A-Za-z_]\w*\s*(?:<[^<>;{}]*>)?
/// \s*::\s*)*` before a function's name), read backwards.
fn qualifier_chain_start(bytes: &[u8], at: usize) -> usize {
    let mut start = at;
    loop {
        let mut cursor = start;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
            return start;
        }
        cursor -= 2;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor > 0 && bytes[cursor - 1] == b'>' {
            let mut open = cursor - 1;
            loop {
                if open == 0 {
                    return start;
                }
                open -= 1;
                match bytes[open] {
                    b'<' => break,
                    b'>' | b';' | b'{' | b'}' => return start,
                    _ => {}
                }
            }
            cursor = open;
            while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
                cursor -= 1;
            }
        }
        let mut word = cursor;
        while word > 0 && is_word_byte(bytes[word - 1]) {
            word -= 1;
        }
        if word == cursor || bytes[word].is_ascii_digit() {
            return start;
        }
        start = word;
    }
}

/// A macro-defined method's source spells the invocation. Its signature
/// stores the expanded head (#2605). The only other C++ callable signatures
/// are constructors' parenthesized parameter lists, which may also contain `::`.
pub(crate) fn macro_method_head(node: &Node) -> Option<&str> {
    if node.language != Language::Cpp || node.kind != NodeKind::Method {
        return None;
    }
    node.signature
        .as_deref()
        .filter(|head| !head.starts_with('(') && head.contains("::"))
}

/// Explicit template arguments on a generated method's owner and on the
/// method itself. Both are absent from the stored qualified name.
#[derive(PartialEq, Eq)]
struct Specialization {
    owner: Option<Vec<String>>,
    method: Option<Vec<String>>,
}

fn specialization(text: &str, name: &str) -> Option<Specialization> {
    for (at, _) in text.match_indices(name) {
        if at > 0 && is_word_byte(text.as_bytes()[at - 1]) {
            continue;
        }
        let after = text[at + name.len()..].trim_start();
        let (method, rest) = if after.starts_with('<') {
            let end = past_template_arguments(after.as_bytes(), 0)?;
            (
                cpp_template_arguments(&after[..end]),
                after[end..].trim_start(),
            )
        } else {
            (None, after)
        };
        if !rest.starts_with('(') {
            continue;
        }
        let owner = text[..at]
            .trim_end()
            .strip_suffix("::")
            .and_then(|base| split_trailing_template_arguments(base).1)
            .and_then(cpp_template_arguments);
        return Some(Specialization { owner, method });
    }
    None
}

/// A qualified or typed call can select a family of generated explicit
/// specializations. Keep the actual arguments local to this reference:
/// cpp_method_of's cache key identifies the family, not the call site.
/// An unbound argument `T` does not choose the first concrete specialization.
pub(crate) fn specialized_macro_target(
    target: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    fn explicit(node: &Node) -> Option<&str> {
        macro_method_head(node)?
            .strip_prefix("template")?
            .trim_start()
            .strip_prefix('<')?
            .trim_start()
            .strip_prefix('>')
    }
    if reference.language != Language::Cpp || explicit(target).is_none() {
        return Some(target.id.clone());
    }
    let facts = context.source_facts(&reference.file_path)?;
    let first = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let column = usize::try_from(reference.column).ok()?;
    let mut text = String::new();
    for index in first..(first + 4).min(facts.line_count()) {
        let line = facts.raw_line(index)?;
        let from = if first == index { column } else { 0 };
        if let Some(code) = crate::name_matcher::cpp_code_of(line.get(from..)?) {
            text.push_str(&code);
            text.push(' ');
        }
    }
    let args = specialization(&text, &target.name)?;
    if args.owner.is_none() && args.method.is_none() {
        return None;
    }
    // A template parameter may itself be called int32_t. Matching text
    // alone is insufficient in that scope, even for a nested argument.
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    let parameters = template_parameters_around(&caller, context);
    if !parameters.is_empty()
        && args
            .owner
            .iter()
            .chain(&args.method)
            .flatten()
            .flat_map(|arg| crate::cpp_chains::words_of(arg))
            .any(|word| parameters.contains(word))
    {
        return None;
    }
    let mut matches = context
        .get_nodes_by_qualified_name_shared(&target.qualified_name)
        .into_iter()
        .filter(|method| {
            explicit(method)
                .and_then(|head| specialization(head, &target.name))
                .as_ref()
                == Some(&args)
        });
    let chosen = matches.next()?;
    matches.next().is_none().then(|| chosen.id.clone())
}

/// The only expansion an otherwise bare method name can reach comes
/// from the caller's class or a base. The extractor also records a bare
/// name when it drops a complex receiver, as in `(*other)->type()`.
/// Require the call itself at the source column, optionally through `this`.
pub(crate) fn macro_method_on_self(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    if reference.language != Language::Cpp || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    let owner = cpp_member_owner(&caller, context)?;
    let facts = context.source_facts(&reference.file_path)?;
    let line = facts.raw_line(usize::try_from(reference.line).ok()?.checked_sub(1)?)?;
    let call = line.get(usize::try_from(reference.column).ok()?..)?;
    let callee = call
        .strip_prefix("this")
        .and_then(|rest| rest.trim_start().strip_prefix("->"))
        .map_or(call, str::trim_start);
    let name = &reference.reference_name;
    let after = callee.strip_prefix(name.as_str())?.trim_start();
    if !after.starts_with(['(', '<']) {
        return None;
    }
    let class = context
        .get_nodes_by_qualified_name_shared(&owner)
        .into_iter()
        .find(|n| is_class_kind(n.kind) && is_c_family(n))?;
    let method = cpp_method_of(&class, name, reference, context)?;
    Some(method.qualified_name.clone())
}

/// The return type of a C or C++ function, as its declaration writes it
/// (upstream #2492 `cppWrittenReturnType`): `std::vector<const
/// FieldDescriptor*>` for `std::vector<const FieldDescriptor*>
/// FieldNumberOrder(…)` (the index keeps only `vector`). `None` for none that
/// can be read: a constructor, `void`, `auto` or `decltype(…)`. Reads the
/// declaration's first three lines or a macro's expanded head.
pub(crate) fn cpp_written_return_type(
    function: &Node,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let facts = context.source_facts(&function.file_path)?;
    written_return_type_in(function, &facts)
}

/// [`cpp_written_return_type`] of `function`, whose file's facts are
/// `facts`: what the sync's C/C++ lanes record of it.
pub(crate) fn written_return_type_in(
    function: &Node,
    facts: &crate::source_facts::SourceFacts,
) -> Option<String> {
    let joined;
    let head = if let Some(head) = macro_method_head(function) {
        head
    } else {
        let first = usize::try_from(function.start_line - 1).ok()?;
        if first >= facts.line_count() {
            return None;
        }
        let last = (first + 3).min(facts.line_count());
        joined = facts.join_lines(first, last, " ");
        from_column(&joined, function.start_column)
    };
    let bytes = head.as_bytes();
    // The leftmost name, with the qualifiers written before it, a call
    // follows: what precedes is the return type.
    let mut prefix_end: Option<usize> = None;
    let needle = if function.name.starts_with("operator") {
        "operator"
    } else {
        function.name.as_str()
    };
    if needle.is_empty() {
        return None;
    }
    for (at, _) in head.match_indices(needle) {
        if at > 0 && is_word_byte(bytes[at - 1]) {
            continue;
        }
        if names_function_at(bytes, at, &function.name).is_none() {
            continue;
        }
        let start = qualifier_chain_start(bytes, at);
        prefix_end = Some(prefix_end.map_or(start, |end: usize| end.min(start)));
    }
    let mut written = &head[..prefix_end?];
    if written.trim_start().starts_with("template")
        && let Some(open) = written.find('<')
    {
        let mut depth = 0usize;
        let mut end = None;
        for (at, c) in written[open..].char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + at);
                        break;
                    }
                }
                _ => {}
            }
        }
        written = &written[end? + 1..];
    }
    static ATTRIBUTE: OnceLock<Regex> = OnceLock::new();
    static SPECIFIER: OnceLock<Regex> = OnceLock::new();
    static MACRO: OnceLock<Regex> = OnceLock::new();
    let attribute = ATTRIBUTE.get_or_init(|| Regex::new(r"\[\[[^\]]*\]\]").expect("attribute"));
    let specifier = SPECIFIER.get_or_init(|| {
        Regex::new(r"\b(?:inline|static|virtual|constexpr|consteval|explicit|friend|extern)\b")
            .expect("specifier")
    });
    // A leading macro: `PROTOBUF_EXPORT`, `ABSL_MUST_USE_RESULT`.
    let leading_macro = MACRO.get_or_init(|| {
        Regex::new(r"^\s*(?:[A-Z][A-Z0-9]*_[A-Z0-9_]*(?:\([^()]*\))?\s+)+").expect("macro")
    });
    // A trailing one (upstream #2532): `T* PROTOBUF_NONNULL`.
    static TRAILING: OnceLock<Regex> = OnceLock::new();
    let trailing_macro = TRAILING.get_or_init(|| {
        Regex::new(r"(?:\s+[A-Z][A-Z0-9]*_[A-Z0-9_]*(?:\([^()]*\))?)+\s*$").expect("trailing macro")
    });
    let written = attribute.replace_all(written, " ");
    let written = specifier.replace_all(&written, " ");
    let written = leading_macro.replace(&written, "");
    let written = trailing_macro.replace(&written, "");
    let written = cpp_without_nullability(&written);
    if written.is_empty() || written == "void" || written == "auto" || written.contains("decltype")
    {
        return None;
    }
    Some(written)
}

/// The names of the template parameters a C++ function template's own
/// `template <…>` header declares, in order, without their defaults (upstream
/// #2556 `cppOwnTemplateParameters`): `Type` for protobuf's `template
/// <typename Type> const Type& GetRaw(…)`. A template's node starts at its
/// declaration, so the header is the code right before it, at most three
/// lines up. Empty for a function that is no template.
pub(crate) fn cpp_own_template_parameters(
    function: &Node,
    context: &dyn ResolutionContext,
) -> Vec<String> {
    context
        .source_facts(&function.file_path)
        .map_or_else(Vec::new, |facts| {
            own_template_parameters_in(function, &facts)
        })
}

/// [`cpp_own_template_parameters`] of `function`, whose file's facts are
/// `facts`.
pub(crate) fn own_template_parameters_in(
    function: &Node,
    facts: &crate::source_facts::SourceFacts,
) -> Vec<String> {
    let raw = crate::cpp_type_aliases::text_before(
        facts,
        function.start_line,
        function.start_column,
        "\n",
    );
    let before: String = raw
        .split('\n')
        .map(|line| crate::name_matcher::cpp_code_of(line).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ");
    let before = before.trim_end();
    if !before.ends_with('>') {
        return Vec::new();
    }
    let mut depth = 0usize;
    for (at, byte) in before.bytes().enumerate().rev() {
        match byte {
            b'>' => depth += 1,
            b'<' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let head = before[..at].trim_end();
                    let is_template = head.strip_suffix("template").is_some_and(|rest| {
                        !rest
                            .bytes()
                            .next_back()
                            .is_some_and(|b| b == b'_' || b.is_ascii_alphanumeric())
                    });
                    if !is_template {
                        return Vec::new();
                    }
                    return crate::cpp_type_aliases::split_top_level(
                        &before[at + 1..before.len() - 1],
                    )
                    .into_iter()
                    .map(|parameter| {
                        let declared = parameter.split('=').next().unwrap_or_default().trim_end();
                        let bytes = declared.as_bytes();
                        let mut start = bytes.len();
                        while start > 0
                            && (bytes[start - 1] == b'_'
                                || bytes[start - 1].is_ascii_alphanumeric())
                        {
                            start -= 1;
                        }
                        let name = &declared[start..];
                        if name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()) {
                            name.to_string()
                        } else {
                            String::new()
                        }
                    })
                    .collect();
                }
            }
            _ => {}
        }
    }
    Vec::new()
}

/// What a call of the C++ member template whose overloads are `templates`,
/// with the explicit template arguments `arguments` (`<…>` as written),
/// returns when every overload is declared to return the same one of its own
/// template parameters, perhaps const, a pointer or a reference: that
/// argument so qualified, as written at the call (`site`; upstream #2556
/// `cppMemberTemplateReturn`). protobuf's `template <typename Type> const
/// Type& GetRaw(…)` called as `reflection->GetRaw<RepeatedPtrField<int>>(…)`
/// returns a `const RepeatedPtrField<int>&`, rocksdb's `T* GetOptions()`
/// called as `GetOptions<BlockBasedTableOptions>()` a
/// `BlockBasedTableOptions*`. `None` otherwise: then the return type is read
/// as written. The overloads are read in [`in_reading_order`].
pub(crate) fn cpp_member_template_return(
    templates: &[Arc<Node>],
    arguments: &str,
    site: &CppWrittenType,
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    static NOISE: OnceLock<Regex> = OnceLock::new();
    let noise = NOISE.get_or_init(|| Regex::new(r"\b(?:const|volatile)\b|[*&]").expect("noise"));
    // `(index, written, parameter)` of the first overload read.
    let mut slot: Option<(usize, String, String)> = None;
    for function in in_reading_order(templates) {
        let Some(written) = cpp_written_return_type(function, context) else {
            continue;
        };
        let parameter = noise.replace_all(&written, " ").trim().to_string();
        let index = (!parameter.is_empty())
            .then(|| {
                cpp_own_template_parameters(function, context)
                    .iter()
                    .position(|own| *own == parameter)
            })
            .flatten()?;
        match &slot {
            Some((seen, _, _)) if *seen != index => return None,
            Some(_) => {}
            None => slot = Some((index, written, parameter)),
        }
    }
    let (index, written, parameter) = slot?;
    let inner = arguments.strip_prefix('<')?.strip_suffix('>')?;
    let argument = crate::cpp_type_aliases::split_top_level(inner)
        .get(index)
        .map(|argument| argument.trim().to_string())
        .filter(|argument| !argument.is_empty())?;
    let pattern = Regex::new(&format!(r"\b{}\b", regex::escape(&parameter))).ok()?;
    Some(site.with_text(pattern.replace(&written, argument.as_str()).into_owned()))
}

/// `callee` and the template argument list it ends with (`<…>`, paired),
/// when it ends with one: `(reflection->GetRaw, <RepeatedPtrField<int>>)`.
fn split_trailing_template_arguments(callee: &str) -> (&str, Option<&str>) {
    let trimmed = callee.trim_end();
    if !trimmed.ends_with('>') {
        return (callee, None);
    }
    let mut depth = 0usize;
    for (at, byte) in trimmed.bytes().enumerate().rev() {
        match byte {
            b'>' => depth += 1,
            b'<' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (trimmed[..at].trim_end(), Some(&trimmed[at..]));
                }
            }
            b'(' | b')' | b';' | b'{' | b'}' => return (callee, None),
            _ => {}
        }
    }
    (callee, None)
}

/// `functions` in the order a return type is read from them: by file,
/// line, column and id, so the answer is the same whatever order the store
/// hands the nodes out in.
fn in_reading_order(functions: &[Arc<Node>]) -> Vec<&Arc<Node>> {
    let mut ordered: Vec<&Arc<Node>> = functions.iter().collect();
    ordered.sort_by(|a, b| {
        (&a.file_path, a.start_line, a.start_column, &a.id).cmp(&(
            &b.file_path,
            b.start_line,
            b.start_column,
            &b.id,
        ))
    });
    ordered
}

/// What `function` returns, as written where it is declared, with that
/// place as the site its names are looked up from.
fn cpp_return_type_at(function: &Node, context: &dyn ResolutionContext) -> Option<CppWrittenType> {
    let text = cpp_written_return_type(function, context)?;
    Some(CppWrittenType {
        via_macro: macro_method_head(function).is_some(),
        text,
        site: CppNameSite {
            scope: crate::cpp_type_aliases::parent_scope(&function.qualified_name).to_string(),
            file: function.file_path.clone(),
            line: function.start_line,
            parameters: template_parameters_around(function, context),
            self_id: None,
        },
    })
}

/// What one of `functions` (overloads, a declaration and its definition)
/// returns, as written where it is declared: the first readable one in
/// [`in_reading_order`].
fn cpp_return_type_of(
    functions: &[Arc<Node>],
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    in_reading_order(functions)
        .into_iter()
        .find_map(|function| cpp_return_type_at(function, context))
}

/// A written return type with its cv-qualifiers, references and white space
/// left out: two overloads that return `const Foo&` and `Foo&` agree, ones
/// that return `Widget*` and `Gadget*` do not.
fn return_type_key(text: &str) -> String {
    static CV: OnceLock<Regex> = OnceLock::new();
    let cv = CV.get_or_init(|| Regex::new(r"\b(?:const|volatile)\b|&").expect("cv"));
    cv.replace_all(text, " ").split_whitespace().collect()
}

/// [`cpp_return_type_of`] of a call: what `functions` return when every
/// readable one agrees ([`return_type_key`]), the first of them in
/// [`in_reading_order`]; `None` when overloads return different types, of
/// which the call's arguments pick one this does not read.
pub(crate) fn cpp_agreed_return_type_of(
    functions: &[Arc<Node>],
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    let mut agreed: Option<(CppWrittenType, String)> = None;
    for function in in_reading_order(functions) {
        let Some(written) = cpp_return_type_at(function, context) else {
            continue;
        };
        let key = return_type_key(&written.text);
        match &agreed {
            None => agreed = Some((written, key)),
            Some((_, seen)) if *seen != key => return None,
            Some(_) => {}
        }
    }
    agreed.map(|(written, _)| written)
}

/// The C++ class `class`'s methods named `name`: its own declarations and
/// definitions, else the nearest one a class it derives from has.
pub(crate) fn cpp_methods_of(
    class: &Node,
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let own: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&format!("{}::{name}", class.qualified_name))
        .into_iter()
        .filter(|node| is_cpp_function_node(node))
        .collect();
    if !own.is_empty() {
        return own;
    }
    cpp_method_of(class, name, reference, context)
        .into_iter()
        .collect()
}

/// `written` once the aliases it is written with are followed, each in its
/// own scope, with what they name as written: rocksdb's `const BlobFiles&`
/// is `std::vector<std::shared_ptr<BlobFileMetaData>>`. `None` when an alias
/// on the way can't be read, or the chain is longer than [`MAX_HOPS`].
pub(crate) fn cpp_follow_written_aliases(
    written: &CppWrittenType,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    let mut current = written.clone();
    for _ in 0..MAX_HOPS {
        let scopes = crate::cpp_type_aliases::scopes_within(&current.site.scope);
        match crate::cpp_type_aliases::cpp_aliased_type_written(
            &current.text,
            &scopes,
            reference,
            context,
        ) {
            crate::cpp_type_aliases::CppAliasText::NotAnAlias => return Some(current),
            crate::cpp_type_aliases::CppAliasText::Unreadable => return None,
            crate::cpp_type_aliases::CppAliasText::Written { text, alias } => {
                let text = if is_cpp_pointer_type(&current.text) {
                    format!("{text}*")
                } else {
                    text
                };
                current = CppWrittenType {
                    via_macro: current.via_macro,
                    text,
                    site: CppNameSite {
                        scope: crate::cpp_type_aliases::parent_scope(&alias.qualified_name)
                            .to_string(),
                        file: alias.file_path.clone(),
                        line: alias.start_line,
                        parameters: template_parameters_around(&alias, context),
                        self_id: None,
                    },
                };
            }
        }
    }
    None
}

/// Is the type `written` names a template parameter's, which a template
/// argument decides?
pub(crate) fn is_cpp_template_parameter_type(written: &CppWrittenType) -> bool {
    cpp_type_segments(&written.text)
        .and_then(|segments| segments.into_iter().next())
        .is_some_and(|head| written.site.parameters.contains(&head))
}

/// The project class `written` names, looked up as C++ looks it up where it
/// is written.
pub(crate) fn cpp_written_class(
    written: &CppWrittenType,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    match class_written(&written.text, &written.site, reference, context) {
        CppWrittenClass::Found { node, .. } if is_class_kind(node.kind) => Some(node),
        _ => None,
    }
}

/// The type `*x` has when `x` has the type `written`: what a pointer points
/// at, or what a standard smart pointer or optional holds. `None` for any
/// other type.
pub(crate) fn cpp_pointee(written: &CppWrittenType) -> Option<CppWrittenType> {
    let text = written.text.trim_end().trim_end_matches('&').trim();
    let mut depth = 0i64;
    for (at, c) in text.char_indices().rev() {
        match c {
            '>' => depth += 1,
            '<' => depth -= 1,
            '*' if depth == 0 => return Some(written.with_text(text[..at].trim())),
            _ => {}
        }
    }
    cpp_std_held_type(text).map(|held| written.with_text(held))
}

/// The element type of a range of the type `written`, as written: a
/// container's first template argument (`autovector<ColumnFamilyData*>`), or,
/// for one of the project's classes, what its `begin()` returns dereferenced
/// (rocksdb's `ColumnFamilySet`, whose iterator's `operator*` returns a
/// `ColumnFamilyData*`). `None` when that can't be read.
fn cpp_range_element_of(
    written: &CppWrittenType,
    reference: &RefView,
    context: &dyn ResolutionContext,
    hops: u32,
) -> Option<CppWrittenType> {
    let range = cpp_follow_written_aliases(written, reference, context)?;
    if is_cpp_pointer_type(&range.text) || hops > 2 {
        return None;
    }
    let segments = cpp_type_segments(&range.text)?;
    let last = segments.last()?.as_str();
    let library = CPP_LIBRARY_SEQUENCES.contains(&last);
    if library || CPP_PROJECT_SEQUENCES.contains(&last) {
        // A project type of a standard container's name, written without
        // `std::` or `absl::`, is that type, not the container.
        if library
            && segments[0] != "std"
            && segments[0] != "absl"
            && !crate::name_matcher::cpp_types_named(last, context).is_empty()
        {
            return None;
        }
        let element = cpp_template_arguments(&range.text)?.into_iter().next()?;
        return Some(range.with_text(cpp_without_nullability(&element)));
    }
    let class = cpp_written_class(&range, reference, context)?;
    let begin = cpp_return_type_of(
        &cpp_methods_of(&class, "begin", reference, context),
        context,
    )?;
    cpp_iterator_element(&begin, reference, context, hops)
}

/// What dereferencing an iterator of the type `written` gives, as written.
fn cpp_iterator_element(
    written: &CppWrittenType,
    reference: &RefView,
    context: &dyn ResolutionContext,
    hops: u32,
) -> Option<CppWrittenType> {
    let iterator = cpp_follow_written_aliases(written, reference, context)?;
    if is_cpp_pointer_type(&iterator.text) {
        return cpp_pointee(&iterator);
    }
    // `std::vector<Foo*>::const_iterator`: the container's element.
    static NESTED: OnceLock<Regex> = OnceLock::new();
    static NOISE: OnceLock<Regex> = OnceLock::new();
    let nested = NESTED.get_or_init(|| {
        Regex::new(r"^(.*>)\s*::\s*(?:const_)?(?:reverse_)?iterator\s*$").expect("nested iterator")
    });
    let noise = NOISE.get_or_init(|| Regex::new(r"\b(?:typename|const)\b|&").expect("noise"));
    let plain = noise.replace_all(&iterator.text, " ");
    if let Some(container) = nested.captures(plain.trim()).and_then(|caps| caps.get(1)) {
        return cpp_range_element_of(
            &iterator.with_text(container.as_str()),
            reference,
            context,
            hops + 1,
        );
    }
    let class = cpp_written_class(&iterator, reference, context)?;
    let star = cpp_return_type_of(
        &cpp_methods_of(&class, "operator*", reference, context),
        context,
    )?;
    let text = star
        .text
        .trim_end()
        .trim_end_matches('&')
        .trim()
        .to_string();
    Some(star.with_text(text))
}

/// The type of the object `x.m` or `x->m` (`arrow`) names a member of, given
/// `x`'s text: `x`'s own type for `.`, what it points at or holds for `->`.
pub(crate) fn cpp_member_object(
    object: &str,
    arrow: bool,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
) -> Option<CppWrittenType> {
    let written = cpp_expression_type(object, reference, context, depth + 1)?;
    let followed = cpp_follow_written_aliases(&written, reference, context)?;
    if arrow {
        cpp_pointee(&followed)
    } else if is_cpp_pointer_type(&followed.text) {
        None
    } else {
        Some(followed)
    }
}

/// `text` split as `object . member` or `object -> member` at its last member
/// access, the member a plain name.
pub(crate) fn split_member_access(text: &str) -> Option<(&str, bool, &str)> {
    let trimmed = text.trim_end();
    let bytes = trimmed.as_bytes();
    let mut start = bytes.len();
    while start > 0 && is_word_byte(bytes[start - 1]) {
        start -= 1;
    }
    if start == bytes.len() || bytes[start].is_ascii_digit() {
        return None;
    }
    let member = &trimmed[start..];
    let before = trimmed[..start].trim_end();
    let (object, arrow) = if let Some(object) = before.strip_suffix("->") {
        (object, true)
    } else {
        (before.strip_suffix('.')?, false)
    };
    let object = object.trim_end();
    (!object.is_empty()).then_some((object, arrow, member))
}

/// The qualified name of the class whose scope a C++ caller's body is in
/// (upstream #2479 `cppMemberOwner`): a member function's, defined in the
/// class or out of line (`void Api::InternalSwap(…) {…}`), or a class's
/// own, for code in its body. A function node counts only when its
/// definition is written `Class::name(…)`. `None` for a free function, and
/// for one defined through a namespace.
pub(crate) fn cpp_member_owner(caller: &Node, context: &dyn ResolutionContext) -> Option<String> {
    if is_class_kind(caller.kind) {
        return Some(caller.qualified_name.clone());
    }
    if !matches!(caller.kind, NodeKind::Method | NodeKind::Function) {
        return None;
    }
    let (owner, _) = caller.qualified_name.rsplit_once("::")?;
    if owner.is_empty() {
        return None;
    }
    if caller.kind == NodeKind::Function && !defines_member_out_of_line(caller, owner, context) {
        return None;
    }
    let declares = |qualified: &str| {
        context
            .get_nodes_by_qualified_name_shared(qualified)
            .iter()
            .any(|node| is_class_kind(node.kind) && is_c_family(node))
    };
    if declares(owner) {
        return Some(owner.to_string());
    }
    // A class declared in another and defined elsewhere, which the index has
    // no node for: protobuf's `Any::_Internal`, declared in `Any`.
    let (outer, _) = owner.rsplit_once("::")?;
    (!outer.is_empty() && declares(outer)).then(|| owner.to_string())
}

/// Does the head of the function `caller` write `Class<…>::~?name(`, with
/// `Class` the last segment of `owner` (upstream's
/// `\bCls\s*(?:<[^<>;{}]*>\s*)?::\s*~?fn\s*\(`)?
fn defines_member_out_of_line(caller: &Node, owner: &str, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(&caller.file_path) else {
        return false;
    };
    let Ok(first) = usize::try_from(caller.start_line - 1) else {
        return false;
    };
    if first >= facts.line_count() {
        return false;
    }
    let head = facts.join_lines(first, (first + 3).min(facts.line_count()), " ");
    let bytes = head.as_bytes();
    let class = owner.rsplit("::").next().unwrap_or(owner);
    if caller.name.is_empty() {
        return false;
    }
    for (at, _) in head.match_indices(caller.name.as_str()) {
        if names_function_at(bytes, at, &caller.name).is_none() {
            continue;
        }
        let mut cursor = at;
        if cursor > 0 && bytes[cursor - 1] == b'~' {
            cursor -= 1;
        }
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor < 2 || &bytes[cursor - 2..cursor] != b"::" {
            continue;
        }
        cursor -= 2;
        while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
            cursor -= 1;
        }
        if cursor > 0 && bytes[cursor - 1] == b'>' {
            let mut open = cursor - 1;
            let mut closed = false;
            while open > 0 {
                open -= 1;
                match bytes[open] {
                    b'<' => {
                        closed = true;
                        break;
                    }
                    b'>' | b';' | b'{' | b'}' => break,
                    _ => {}
                }
            }
            if !closed {
                continue;
            }
            cursor = open;
            while cursor > 0 && bytes[cursor - 1].is_ascii_whitespace() {
                cursor -= 1;
            }
        }
        let Some(start) = cursor.checked_sub(class.len()) else {
            continue;
        };
        if head.get(start..cursor) == Some(class) && (start == 0 || !is_word_byte(bytes[start - 1]))
        {
            return true;
        }
    }
    false
}

/// The type of a C++ expression as written where it is declared, for the
/// ranges of `auto` loops and the initializers of `auto` locals (upstream
/// #2492, #2532 `cppExpressionType`): a variable, parameter or member the
/// calling function or its class declares; `*x`; `this`; a call to a
/// function or method whose declaration writes its return type
/// (`FieldNumberOrder(desc)`, `vstorage->GetBlobFiles()`, a bare
/// `NewIterator()` of the caller's class), when its overloads agree
/// ([`cpp_agreed_return_type_of`]); and what a construction (`new Foo(…)`,
/// `Foo(…)`, `std::make_unique<Foo>(…)`) or a cast (`static_cast<Foo*>(…)`,
/// `std::unique_ptr<Foo>(…)`) makes. `None` for anything else, or a name
/// declared only outside the caller. Each level reads at most one
/// declaration; [`MAX_HOPS`] levels at most.
pub(crate) fn cpp_expression_type(
    expression: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
) -> Option<CppWrittenType> {
    if depth > MAX_HOPS {
        return None;
    }
    let mut text = expression.trim();
    while text.starts_with('(')
        && text.ends_with(')')
        && cpp_opening_paren(text, text.len() - 1) == Some(0)
    {
        text = text[1..text.len() - 1].trim();
    }
    if let Some(pointer) = text.strip_prefix('*') {
        let pointer = cpp_expression_type(pointer, reference, context, depth + 1)?;
        let followed = cpp_follow_written_aliases(&pointer, reference, context)?;
        return cpp_pointee(&followed);
    }
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    // What the calling function writes is looked up from inside it.
    let callers = CppWrittenType {
        via_macro: false,
        text: String::new(),
        site: CppNameSite {
            scope: caller.qualified_name.clone(),
            file: reference.file_path.clone(),
            line: reference.line,
            parameters: template_parameters_around(&caller, context),
            self_id: None,
        },
    };
    if text == "this" {
        // (A gtest `TEST_F` body's object is of a class derived from its
        // fixture; upstream #2533.)
        return cpp_member_owner(&caller, context)
            .or_else(|| crate::cpp_members::cpp_test_fixture(&caller, reference, context))
            .map(|owner| callers.with_text(format!("{owner}*")));
    }
    if let Some(name) = plain_name(text) {
        let mut declaration = crate::name_matcher::CppReceiverDeclaration::default();
        crate::name_matcher::infer_cpp_receiver_type(
            name,
            reference,
            context,
            depth + 1,
            Some(&mut declaration),
        );
        if let Some(declared) = declaration.declared {
            return Some(declared);
        }
        // `const auto& blob_files = vstorage->GetBlobFiles();`: what its
        // initializer is.
        if let Some((line, column, initializer)) = &declaration.initializer
            && crate::name_matcher::is_cpp_callers_declaration(
                &reference.file_path,
                *line,
                reference,
                context,
            )
        {
            let mut at = reference.clone();
            at.line = *line;
            at.column = *column;
            return cpp_expression_type(initializer, &at, context, depth + 1);
        }
        // (A data member of the caller's class has its type as `declared`,
        // upstream #2533.)
        return (!declaration.raw.is_empty() && declaration.callers && !declaration.shadowed)
            .then(|| callers.with_text(declaration.raw.clone()));
    }
    // `new Foo(…)`: a pointer to what it constructs.
    if let Some(created) = crate::cpp_chains::cpp_created_type(text) {
        return Some(callers.with_text(format!("{created}*")));
    }
    if !text.ends_with(')') {
        // `compact_->sub_compact_states`: a data member of the object's
        // class, read from the class C++ lookup found (upstream #2627): two
        // files may each declare a class of that qualified name for
        // themselves; or of a class it derives from (#2628): rocksdb's
        // `Options` declares none of its own, and inherits `table_factory`,
        // `statistics` and the rest from `DBOptions` and
        // `ColumnFamilyOptions`.
        let (object, arrow, member) = split_member_access(text)?;
        let object = cpp_member_object(object, arrow, reference, context, depth)?;
        let class = cpp_written_class(&object, reference, context)?;
        let seen = HashSet::from([class.qualified_name.clone()]);
        return match crate::cpp_members::inherited_data_member(&[class], member, context, 0, &seen)
        {
            crate::cpp_members::CallersMember::Found(found) => Some(found),
            _ => None,
        };
    }
    let open = cpp_opening_paren(text, text.len() - 1)?;
    let callee = text[..open].trim();
    if callee.is_empty() {
        return None;
    }
    // `static_cast<Foo*>(…)`: the type it casts to.
    if let Some(cast) = crate::cpp_chains::cpp_cast_target(callee) {
        return Some(callers.with_text(cast));
    }
    // `std::make_unique<Foo>(…)`: the smart pointer it makes.
    if let Some(made) = crate::cpp_chains::cpp_made_holder(callee) {
        return Some(callers.with_text(made));
    }
    // `std::unique_ptr<Iterator>(…)`: the holder it makes.
    if cpp_std_held_type(callee).is_some() {
        return Some(callers.with_text(callee));
    }
    // `recv.method(…)`, `recv->method(…)`, `recv->method<T>(…)`: the method
    // of the receiver's class.
    let (member_callee, arguments) = split_trailing_template_arguments(callee);
    if let Some((object, arrow, member)) = split_member_access(member_callee) {
        let object = cpp_member_object(object, arrow, reference, context, depth)?;
        let class = cpp_written_class(&object, reference, context)?;
        let methods = cpp_methods_of(&class, member, reference, context);
        let on_object = |mut result: CppWrittenType| {
            // field(i)->containing_oneof()->DebugString(...): the
            // intermediate method may itself be an ordinary definition.
            result.via_macro |= object.via_macro;
            result
        };
        let Some(arguments) = arguments else {
            return cpp_agreed_return_type_of(&methods, context).map(on_object);
        };
        // Explicit template arguments call a template, never an overload
        // that is none (upstream #2556).
        let templates: Vec<Arc<Node>> = methods
            .into_iter()
            .filter(|function| !cpp_own_template_parameters(function, context).is_empty())
            .collect();
        return cpp_member_template_return(&templates, arguments, &callers, context)
            .or_else(|| cpp_agreed_return_type_of(&templates, context))
            .map(on_object);
    }
    // `f(…)`, `ns::f(…)`, `Class::f(…)`, `f<T>(…)`: looked up from the
    // caller outwards.
    let spelled: String = crate::cpp_type_aliases::strip_template_arguments(callee)
        .split_whitespace()
        .collect();
    if !is_qualified_name(&spelled) {
        return None;
    }
    // `NewIterator(…)` in a method: its class's own or inherited method
    // first, then a function a using-declaration before the call brings in
    // ([`cpp_bare_call_hidden`]).
    if !spelled.contains("::") {
        match bare_call_in_scope(&spelled, &caller, reference, context) {
            BareCall::Functions(functions) => {
                return cpp_agreed_return_type_of(&functions, context);
            }
            BareCall::Hidden => return None,
            BareCall::Around => {}
        }
    }
    for scope in crate::cpp_type_aliases::scopes_within(crate::cpp_type_aliases::parent_scope(
        &caller.qualified_name,
    )) {
        let qualified = if scope.is_empty() {
            spelled.clone()
        } else {
            format!("{scope}::{spelled}")
        };
        let functions: Vec<Arc<Node>> = context
            .get_nodes_by_qualified_name_shared(&qualified)
            .into_iter()
            .filter(|node| is_cpp_function_node(node))
            .collect();
        if !functions.is_empty() {
            return cpp_agreed_return_type_of(&functions, context);
        }
    }
    // `Foo(…)`, `Foo<int>(…)`: what it constructs, when C++ lookup finds the
    // class.
    match class_written(callee, &callers.site, reference, context) {
        CppWrittenClass::Found { node, exact: true } if is_class_kind(node.kind) => {
            Some(callers.with_text(callee))
        }
        _ => None,
    }
}

/// What C++ finds first for a bare call `spelled(…)` made from `caller`,
/// before the functions of the namespaces around it.
enum BareCall {
    /// The functions a using-declaration of the calling block names, the
    /// caller's class's own or inherited methods of the name, or a
    /// namespace's functions of the name with those its using-declarations
    /// name.
    Functions(Vec<Arc<Node>>),
    /// One of those whose return type is not read: a method the class (or a
    /// base) only declares, which no node holds, a using-declaration's
    /// function the index holds no node of, one of the caller's class body,
    /// or one whose scope can't be told ([`place_usings`]).
    Hidden,
    /// Neither: the namespaces around the caller are looked in.
    Around,
}

/// [`BareCall`] for `spelled` called from `caller` on `reference`'s line,
/// as C++ looks an unqualified name up: the blocks around the call, then the
/// caller's class, then each namespace around the caller, innermost first,
/// a namespace's functions of the name and those its using-declarations
/// before the call name (in any block of it) one overload set. A file with
/// no using-declaration of the name before the call is read as before: its
/// class, then the namespaces' functions alone ([`BareCall::Around`]).
fn bare_call_in_scope(
    spelled: &str,
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> BareCall {
    let usings = usings_read(&reference.file_path, context);
    let declared = usings.declarations_before(spelled, reference.line);
    let placed = if declared.is_empty() {
        PlacedUsings::default()
    } else {
        match place_usings(&declared, caller, reference, context) {
            Some(placed) => placed,
            None => return BareCall::Hidden,
        }
    };
    let caller_scopes = crate::cpp_type_aliases::scopes_within(
        crate::cpp_type_aliases::parent_scope(&caller.qualified_name),
    );
    // `{ using other::Make; Make(); }`: the block's, which hides the rest.
    if !placed.block.is_empty() {
        let mut functions = Vec::new();
        for using in &placed.block {
            match using_functions(using, &caller_scopes, context) {
                Some(found) => functions.extend(found),
                None => return BareCall::Hidden,
            }
        }
        return BareCall::Functions(overload_set(functions));
    }
    let owner = cpp_member_owner(caller, context)
        .or_else(|| crate::cpp_members::cpp_test_fixture(caller, reference, context));
    if let Some(owner) = owner.as_deref() {
        if let Some(class) = context
            .get_nodes_by_qualified_name_shared(owner)
            .into_iter()
            .find(|node| is_class_kind(node.kind) && is_c_family(node))
        {
            let own = cpp_methods_of(&class, spelled, reference, context);
            if !own.is_empty() {
                return BareCall::Functions(own);
            }
        }
        if crate::cpp_members::cpp_class_declares_method(owner, spelled, context) {
            return BareCall::Hidden;
        }
    }
    if placed.namespaces.is_empty() {
        return BareCall::Around;
    }
    // `using other::Make;` in a namespace around the caller: one overload
    // set with that namespace's own `Make`, its path looked up from there
    // outwards (from the global scope alone for `::other`).
    for scope in &caller_scopes {
        let qualified = if scope.is_empty() {
            spelled.to_string()
        } else {
            format!("{scope}::{spelled}")
        };
        let mut functions: Vec<Arc<Node>> = context
            .get_nodes_by_qualified_name_shared(&qualified)
            .into_iter()
            .filter(|node| is_cpp_function_node(node))
            .collect();
        for (path, using) in &placed.namespaces {
            if path != scope {
                continue;
            }
            match using_functions(
                using,
                &crate::cpp_type_aliases::scopes_within(scope),
                context,
            ) {
                Some(found) => functions.extend(found),
                None => return BareCall::Hidden,
            }
        }
        if !functions.is_empty() {
            return BareCall::Functions(overload_set(functions));
        }
    }
    BareCall::Around
}

/// The using-declarations of a bare call's name before it that C++ reads
/// there ([`place_usings`]).
#[derive(Default)]
struct PlacedUsings<'u> {
    /// Those of the innermost block around the call that has any.
    block: Vec<&'u CppUsing>,
    /// Those written in a namespace (the file's own scope too), each with
    /// the namespace's path.
    namespaces: Vec<(String, &'u CppUsing)>,
}

/// Where each of `declared` (using-declarations before the call) is written,
/// read from the file's braces ([`crate::cpp_scopes`]): one in a block
/// around the call or in a namespace is read; one in a block or a class body
/// that has ended, or a class body around no call, is not. `None`, which
/// types no call, when one is written in the caller's class body (it brings
/// in a member, which this reading does not follow), when the file's braces
/// do not pair, a using's own line does not tell its scope, it sits in an
/// unnamed or inline namespace or under other namespace macros than the
/// call, or the call's own namespace is none of those its caller's name
/// is in.
fn place_usings<'u>(
    declared: &[&'u CppUsing],
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<PlacedUsings<'u>> {
    use crate::cpp_scopes::{CppScopeKind, word_places};
    let facts = context.source_facts(&reference.file_path)?;
    let scopes = facts.cpp_scopes();
    if !scopes.paired() {
        return None;
    }
    let line = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let column = usize::try_from(reference.column).ok()?;
    let call = scopes.innermost((line, column));
    let around_call = scopes.around(call);
    let tables = context.cpp_namespace_tables();
    let call_prefix = tables.macro_prefix(&reference.file_path, reference.line, context);
    let mut placed = PlacedUsings::default();
    let mut nearest_block: Option<usize> = None;
    for &using in declared {
        let index = usize::try_from(using.line).ok()?.checked_sub(1)?;
        let mut held = word_places(&facts, index, "using")
            .into_iter()
            .map(|place| scopes.innermost(place));
        let scope = held.next()?;
        if held.any(|other| other != scope) {
            return None;
        }
        match scope.map(|at| scopes.kind(at)) {
            Some(CppScopeKind::Block) => {
                let Some(depth) = around_call.iter().position(|&at| Some(at) == scope) else {
                    continue;
                };
                match nearest_block {
                    Some(nearest) if depth > nearest => {}
                    Some(nearest) if depth == nearest => placed.block.push(using),
                    _ => {
                        nearest_block = Some(depth);
                        placed.block = vec![using];
                    }
                }
            }
            Some(CppScopeKind::Class) => {
                if scope.is_some_and(|at| around_call.contains(&at)) {
                    return None;
                }
            }
            _ => {
                let path = scopes.namespace_path(scope)?;
                if tables.macro_prefix(&reference.file_path, using.line, context) != call_prefix {
                    return None;
                }
                placed.namespaces.push((path, using));
            }
        }
    }
    if !placed.namespaces.is_empty() {
        let call_path = scopes.namespace_path(call)?;
        if !crate::cpp_type_aliases::scopes_within(crate::cpp_type_aliases::parent_scope(
            &caller.qualified_name,
        ))
        .contains(&call_path)
        {
            return None;
        }
    }
    Some(placed)
}

/// The functions the using-declaration `using` names, its path looked up
/// from each of `scopes` in turn (from the global scope alone for
/// `::other`); `None` when the index holds none.
fn using_functions(
    using: &CppUsing,
    scopes: &[String],
    context: &dyn ResolutionContext,
) -> Option<Vec<Arc<Node>>> {
    let (path, scopes) = match using.path.strip_prefix("::") {
        Some(global) => (global.to_string(), vec![String::new()]),
        None => (using.path.clone(), scopes.to_vec()),
    };
    for scope in scopes {
        let qualified = if scope.is_empty() {
            path.clone()
        } else {
            format!("{scope}::{path}")
        };
        let functions: Vec<Arc<Node>> = context
            .get_nodes_by_qualified_name_shared(&qualified)
            .into_iter()
            .filter(|node| is_cpp_function_node(node))
            .collect();
        if !functions.is_empty() {
            return Some(functions);
        }
    }
    None
}

/// `functions` once each, in a fixed order.
fn overload_set(mut functions: Vec<Arc<Node>>) -> Vec<Arc<Node>> {
    functions.sort_by(|a, b| a.id.cmp(&b.id));
    functions.dedup_by(|a, b| a.id == b.id);
    functions
}

/// Whether the `auto` initializer `init`, a bare call (`Make()`, `Make<T>(x)`)
/// made from `reference`'s calling node, calls what C++ finds before the
/// namespaces around the caller but whose return type is not read
/// ([`BareCall::Hidden`]): no function of its name elsewhere stands for it.
pub(crate) fn cpp_bare_call_hidden(
    init: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let mut text = init.trim();
    while text.starts_with('(')
        && text.ends_with(')')
        && cpp_opening_paren(text, text.len() - 1) == Some(0)
    {
        text = text[1..text.len() - 1].trim();
    }
    if !text.ends_with(')') {
        return false;
    }
    let Some(open) = cpp_opening_paren(text, text.len() - 1) else {
        return false;
    };
    let spelled: String = crate::cpp_type_aliases::strip_template_arguments(text[..open].trim())
        .split_whitespace()
        .collect();
    if !is_identifier(&spelled) {
        return false;
    }
    let Some(caller) = context.get_node_by_id_shared(&reference.from_node_id) else {
        return false;
    };
    matches!(
        bare_call_in_scope(&spelled, &caller, reference, context),
        BareCall::Hidden
    )
}

/// `x` or `this->x`, the name `x`.
fn plain_name(text: &str) -> Option<&str> {
    let name = text
        .strip_prefix("this")
        .and_then(|rest| rest.trim_start().strip_prefix("->"))
        .map_or(text, str::trim_start);
    is_identifier(name).then_some(name)
}

fn is_identifier(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && (bytes[0] == b'_' || bytes[0].is_ascii_alphabetic())
        && bytes.iter().all(|&byte| is_word_byte(byte))
}

/// `a::b::c` with no white space.
fn is_qualified_name(text: &str) -> bool {
    text.split("::").all(is_identifier)
}

/// The range a range-based for iterates, as written (`*versions_->
/// GetColumnFamilySet()`), from the declaration's `:` at byte `column` of
/// `lines[line]` to the header's closing `)`, comments blanked (upstream
/// #2492 `cppRangeExpression`). `None` when the header runs on past four
/// lines or holds a literal.
fn cpp_range_expression(lines: &[&str], line: usize, column: usize) -> Option<String> {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let block = BLOCK.get_or_init(|| Regex::new(r"/\*.*?\*/").expect("block comment"));
    let mut depth = 1usize;
    let mut text = String::new();
    for (index, raw) in lines.iter().enumerate().skip(line).take(4) {
        // Comments are blanked byte for byte, so the colon's column stays.
        let mut code = block
            .replace_all(raw, |found: &regex::Captures<'_>| {
                " ".repeat(found[0].len())
            })
            .into_owned();
        if let Some(comment) = code.find("//") {
            code.truncate(comment);
        }
        let from = if index == line {
            column.min(code.len())
        } else {
            0
        };
        let rest = code.get(from..)?;
        for c in rest.chars() {
            match c {
                '"' | '\'' => return None,
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        let range = text.trim();
                        return (!range.is_empty()).then(|| range.to_string());
                    }
                }
                _ => {}
            }
            text.push(c);
        }
        text.push(' ');
    }
    None
}

/// The element type of the range the `auto` range-for on `lines[line]`
/// iterates, as written where the range's type is declared: what the loop's
/// variable is (upstream #2492 `cppAutoLoopElement`). `for (auto cfd :
/// cfds)` over a parameter `const autovector<ColumnFamilyData*>& cfds`
/// gives `ColumnFamilyData*`. `None` when it can't be read reliably: then
/// the loop's variable is as unknown as an `auto` local whose initializer
/// can't be read. Kept for the pass by the loop and the depth.
pub(crate) fn cpp_auto_loop_element(
    lines: &[&str],
    line: usize,
    colon: usize,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
) -> Option<CppWrittenType> {
    let tables = context.name_matcher_tables();
    let key = (
        reference.from_node_id.clone(),
        reference.file_path.clone(),
        line,
        colon,
        depth,
    );
    memo_or(&tables.cpp_receivers().loop_elements, key, || {
        let range = cpp_range_expression(lines, line, colon)?;
        let mut at = reference.clone();
        at.line = line as i64 + 1;
        at.column = i64::try_from(colon).unwrap_or(0);
        let written = cpp_expression_type(&range, &at, context, depth)?;
        let element = cpp_range_element_of(&written, &at, context, 0)?;
        let followed = cpp_follow_written_aliases(&element, &at, context)?;
        (!is_cpp_template_parameter_type(&followed)).then_some(followed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_callee_s_trailing_template_arguments_are_split_off_paired() {
        assert_eq!(
            split_trailing_template_arguments("reflection->GetRaw<RepeatedPtrField<int>>"),
            ("reflection->GetRaw", Some("<RepeatedPtrField<int>>"))
        );
        assert_eq!(
            split_trailing_template_arguments("store->Get<Widget, Gadget>"),
            ("store->Get", Some("<Widget, Gadget>"))
        );
        assert_eq!(
            split_trailing_template_arguments("store->Find"),
            ("store->Find", None)
        );
        // A `>` closing none, or one past a call, is no argument list.
        assert_eq!(split_trailing_template_arguments("a->b>"), ("a->b>", None));
        assert_eq!(split_trailing_template_arguments("f(x)->g<T(int)>").1, None);
    }

    #[test]
    fn return_types_agree_past_cv_and_references_only() {
        assert_eq!(return_type_key("const Foo&"), return_type_key("Foo &"));
        assert_eq!(return_type_key("const T*"), return_type_key("T*"));
        assert_ne!(return_type_key("Widget*"), return_type_key("Gadget*"));
        assert_ne!(return_type_key("Foo*"), return_type_key("Foo"));
    }

    fn declares(line: &str, receiver: &str) -> Option<(String, usize, usize)> {
        cpp_range_for_declaration(line, receiver)
            .map(|found| (found.type_text, found.paren, found.colon))
    }

    #[test]
    fn a_range_for_header_declares_its_variable() {
        assert_eq!(
            declares("  for (ConformanceTestSuite *suite : suites) {", "suite"),
            Some(("ConformanceTestSuite *".to_string(), 6, 36))
        );
        assert_eq!(
            declares("for (const Engine& e : engines) e.Start();", "e"),
            Some(("Engine&".to_string(), 4, 22))
        );
        assert_eq!(
            declares("  for (::garage::parts::Part* p : list) p->Fit();", "p"),
            Some(("garage::parts::Part*".to_string(), 6, 33))
        );
        assert_eq!(
            declares("  for (Engine* first :", "first"),
            Some(("Engine*".to_string(), 6, 22))
        );
        assert_eq!(
            declares("for (auto& x : xs)", "x").map(|found| found.0),
            Some("auto&".to_string())
        );
    }

    #[test]
    fn a_declared_type_pairs_template_arguments_of_any_depth() {
        let four = "std::map<int, std::vector<std::pair<int, std::set<Foo>>>>";
        assert_eq!(
            declares(&format!("for (const {four}& m : all) m.size();"), "m").map(|found| found.0),
            Some(format!("{four}&"))
        );
        let sixty = format!("{}Foo{}", "Box<".repeat(60), ">".repeat(60));
        assert_eq!(
            declares(&format!("for ({sixty}* b : boxes)"), "b").map(|found| found.0),
            Some(format!("{sixty}*"))
        );
        // A type line above a name, four lists deep, and one whose brackets
        // don't pair.
        assert!(crate::name_matcher::is_cpp_type_line(&format!(
            "  const {four}&"
        )));
        assert!(crate::name_matcher::is_cpp_type_line(&format!(
            "  {sixty}*"
        )));
        assert!(!crate::name_matcher::is_cpp_type_line(
            "  std::map<int, std::vector<std::pair<int, std::set<Foo>>>>>"
        ));
        assert!(!crate::name_matcher::is_cpp_type_line("  a < b > c"));
    }

    #[test]
    fn what_declares_no_loop_variable() {
        // The scope operator, a bit-field, another loop's name, a member access
        // or an initializer before the colon.
        assert_eq!(
            declares("  for (parts::Part* part : list) parts->Start();", "parts"),
            None
        );
        assert_eq!(declares("  unsigned car : 1;", "car"), None);
        assert_eq!(declares("for (int i = 0; i < n; ++i)", "i"), None);
        assert_eq!(declares("for (a.b x : xs)", "x"), None);
        assert_eq!(declares("format(x : y)", "x"), None);
        assert_eq!(declares("for (x::y : z)", "x"), None);
        // A second loop on the line declares the receiver.
        assert_eq!(
            declares("for (A* a : as) for (B* b : bs) b->f();", "b").map(|found| found.0),
            Some("B*".to_string())
        );
    }

    #[test]
    fn non_ascii_text_keeps_byte_columns() {
        // `é` is two bytes: the columns count bytes, and nothing slices inside it.
        let line = "/* é */ for (Engine* é_engine : engines) {";
        let found = cpp_range_for_declaration(line, "é_engine");
        assert_eq!(found, None, "a non-ASCII name is no ASCII identifier");
        let line = "/* é */ for (Engine* engine : engines) {";
        let found = cpp_range_for_declaration(line, "engine").expect("declared");
        assert_eq!(&line[found.paren..=found.paren], "(");
        assert_eq!(&line[found.colon - 1..found.colon], ":");
    }

    #[test]
    fn a_loop_body_ends_at_its_brace_or_its_statement() {
        let lines = [
            "void Drive() {",
            "  for (Engine* engine : engines) {",
            "    engine->Start();",
            "  }",
            "  engine->Start();",
            "  for (Engine* engine : engines) engine->Start();",
            "  engine->Start();",
            "}",
        ];
        assert!(cpp_for_body_encloses(&lines, 1, 6, 2, 4));
        assert!(!cpp_for_body_encloses(&lines, 1, 6, 4, 2));
        assert!(cpp_for_body_encloses(&lines, 5, 6, 5, 33));
        assert!(!cpp_for_body_encloses(&lines, 5, 6, 6, 2));
        // Inside the header itself, the call is in no body.
        assert!(!cpp_for_body_encloses(&lines, 1, 6, 1, 10));
    }

    #[test]
    fn braces_in_comments_and_literals_do_not_end_a_body() {
        let lines = [
            "  for (Engine* e : engines) {",
            "    // A comment's } is not the loop's.",
            "    const char* close = \"}\";",
            "    /* nor is } this one",
            "       } or this */",
            "    char brace = '}';",
            "    int n = 1'000;",
            "    e->Start();",
            "  }",
        ];
        assert!(cpp_for_body_encloses(&lines, 0, 6, 7, 4));
    }

    #[test]
    fn a_for_inside_a_literal_or_comment_has_no_body() {
        let lines = [
            "  std::string code = \"for (Engine* car : engines) {\";",
            "  car->Start();",
        ];
        let paren = lines[0].find('(').expect("paren");
        assert!(!cpp_for_body_encloses(&lines, 0, paren, 1, 2));
        let lines = ["  /* for (Engine* car : engines) { */ car->Start();"];
        let paren = lines[0].find('(').expect("paren");
        let call = lines[0].find("car->").expect("call");
        assert!(!cpp_for_body_encloses(&lines, 0, paren, 0, call));
    }

    #[test]
    fn a_column_past_the_line_or_inside_a_character_is_clamped() {
        let lines = ["for (A* é : xs) {", "  é->f();"];
        // A column inside `é`'s two bytes, and one past the line, read no
        // slice and keep the body open.
        assert!(cpp_for_body_encloses(&lines, 0, 4, 1, 3));
        assert!(cpp_for_body_encloses(&lines, 0, 4, 1, 100));
    }

    #[test]
    fn a_range_expression_runs_from_the_colon_to_the_header_close() {
        let lines = ["  for (auto cfd : *versions_->GetColumnFamilySet()) {"];
        let colon = lines[0].find(':').expect("colon") + 1;
        assert_eq!(
            cpp_range_expression(&lines, 0, colon).as_deref(),
            Some("*versions_->GetColumnFamilySet()")
        );
        // Over two lines, a comment blanked in place, and a literal refused.
        let lines = ["for (auto x : /* é */ Items(", "     a)) {"];
        let colon = lines[0].find(':').expect("colon") + 1;
        assert_eq!(
            cpp_range_expression(&lines, 0, colon).as_deref(),
            Some("Items(      a)")
        );
        let lines = ["for (auto x : Named(\"x\")) {"];
        let colon = lines[0].find(':').expect("colon") + 1;
        assert_eq!(cpp_range_expression(&lines, 0, colon), None);
        // A header that never closes within four lines.
        let lines = ["for (auto x : f(", "a,", "b,", "c,", "d)) {"];
        assert_eq!(cpp_range_expression(&lines, 0, 13), None);
    }

    #[test]
    fn a_member_access_splits_at_its_last_operator() {
        assert_eq!(
            split_member_access("compact_->sub_compact_states"),
            Some(("compact_", true, "sub_compact_states"))
        );
        assert_eq!(split_member_access("a.b.c"), Some(("a.b", false, "c")));
        assert_eq!(split_member_access("x"), None);
        assert_eq!(split_member_access("a.3"), None);
        assert_eq!(split_member_access("é.x"), Some(("é", false, "x")));
    }

    #[test]
    fn a_function_name_takes_the_qualifiers_written_before_it() {
        let head = "std::vector<int> ns::Holder<T>::Items(int a) const {";
        let at = head.find("Items").expect("name");
        assert_eq!(
            names_function_at(head.as_bytes(), at, "Items"),
            Some(at + 5)
        );
        assert_eq!(
            &head[..qualifier_chain_start(head.as_bytes(), at)],
            "std::vector<int> "
        );
        let head = "Foo& operator *() {";
        let at = head.find("operator").expect("operator");
        assert!(names_function_at(head.as_bytes(), at, "operator*").is_some());
        assert_eq!(names_function_at(b"Items x(", 0, "Items"), None);
    }

    #[test]
    fn a_pointee_is_what_a_pointer_or_holder_points_at() {
        let site = CppNameSite {
            scope: String::new(),
            file: "a.cc".to_string(),
            line: 1,
            parameters: Arc::default(),
            self_id: None,
        };
        let written = |text: &str| CppWrittenType {
            via_macro: false,
            text: text.to_string(),
            site: site.clone(),
        };
        assert_eq!(
            cpp_pointee(&written("Foo*")).map(|t| t.text),
            Some("Foo".to_string())
        );
        assert_eq!(
            cpp_pointee(&written("std::map<int, Bar*>*&")).map(|t| t.text),
            Some("std::map<int, Bar*>".to_string())
        );
        assert_eq!(
            cpp_pointee(&written("std::unique_ptr<Baz>")).map(|t| t.text),
            Some("Baz".to_string())
        );
        assert_eq!(cpp_pointee(&written("Value")), None);
        assert_eq!(
            cpp_without_nullability("const FieldDescriptor* const absl_nonnull"),
            "const FieldDescriptor* const"
        );
    }

    /// Each line of `source` as the receiver scan reads it.
    fn blanked_lines(source: &str) -> Vec<String> {
        let non_code = CppNonCode::read(source);
        source
            .split('\n')
            .map(|line| line.trim_end_matches('\r'))
            .enumerate()
            .map(|(index, line)| cpp_literals_blanked(line, index, &non_code).into_owned())
            .collect()
    }

    #[test]
    fn a_raw_string_is_blanked_across_lines_with_its_delimiters() {
        // From its opening quote through the closing one: the prefix stays.
        let source =
            "Emit(R\"cc(\n  Foo field = $1;\n  // \"a quote\" and ) here\n)cc\"); field.x();\n";
        assert_eq!(
            blanked_lines(source),
            [
                "Emit(R    ",
                "                 ",
                "                         ",
                "    ); field.x();",
                "",
            ]
        );
    }

    #[test]
    fn literals_keep_their_quotes_and_every_byte_column() {
        let lines = blanked_lines(
            "Log(\"x WriteBatch handler;\"); handler->Run();\r\nchar q = '\"'; int n = 1'000; Runner* r;\n",
        );
        assert_eq!(lines[0], "Log(\"                     \"); handler->Run();");
        assert_eq!(lines[1], "char q = ' '; int n = 1'000; Runner* r;");
        // A multi-byte character in a literal is blanked byte for byte.
        let lines = blanked_lines("s = \"é\"; Foo* x;\n");
        assert_eq!(lines[0], "s = \"  \"; Foo* x;");
        assert_eq!(lines[0].len(), "s = \"é\"; Foo* x;".len());
    }

    #[test]
    fn a_comment_holding_a_raw_string_prefix_hides_nothing() {
        let lines =
            blanked_lines("/* R\"( not a raw string */ Runner* runner = Make();\nrunner->Run();\n");
        assert_eq!(
            lines[0],
            "                           Runner* runner = Make();"
        );
        assert_eq!(lines[1], "runner->Run();");
        // `uR"` and `u8R"` open raw strings; `FooR"` does not.
        assert_eq!(blanked_lines("a = u8R\"(x)\"; b;\n")[0], "a = u8R     ; b;");
        assert_eq!(
            blanked_lines("a = FooR\"(x)\"; b;\n")[0],
            "a = FooR\"   \"; b;"
        );
    }

    #[test]
    fn an_unclosed_raw_string_runs_to_the_end_of_the_file() {
        let lines = blanked_lines("a = R\"x(\nFoo* f;\n");
        assert_eq!(lines, ["a = R   ", "       ", ""]);
        // A delimiter longer than 16 bytes, or holding a space, is none.
        let long = "a = R\"abcdefghijklmnopq(x)abcdefghijklmnopq\"; b;\n";
        assert_eq!(
            blanked_lines(long)[0],
            "a = R\"                                     \"; b;"
        );
    }

    #[test]
    fn a_block_comment_is_blanked_across_lines_and_a_star_line_outside_is_code() {
        let lines = blanked_lines(
            "/**\n * Widget* widget;\n */\nconst auto& el =\n    *reinterpret_cast<Foo*>(h);\nint x; /* Bar* y; */ Baz* z;\n",
        );
        assert_eq!(lines[0], "   ");
        assert_eq!(lines[1], "                  ");
        assert_eq!(lines[2], "   ");
        assert_eq!(lines[4], "    *reinterpret_cast<Foo*>(h);");
        assert_eq!(lines[5], "int x;               Baz* z;");
    }

    #[test]
    fn a_line_ending_a_declaration_begun_above_declares_its_name() {
        assert!(cpp_ends_declaration_begun_above(
            "                         CachableEntry<BlobContents>>>& blob_reqs) {",
            "blob_reqs"
        ));
        assert!(cpp_ends_declaration_begun_above(
            "    std::unique_ptr<Blob>>> const& reqs,",
            "reqs"
        ));
        assert!(!cpp_ends_declaration_begun_above(
            "  this->blob_reqs.size();",
            "blob_reqs"
        ));
        assert!(!cpp_ends_declaration_begun_above(
            "  in >> blob_reqs;",
            "blob_reqs"
        ));
        assert!(!cpp_ends_declaration_begun_above(
            "  std::vector<int> reqs;",
            "reqs"
        ));
        assert!(!cpp_ends_declaration_begun_above("  é<a>> reqs;", "reqs"));
    }

    #[test]
    fn a_later_name_in_a_list_has_the_declarations_type() {
        let listed = |line: &str, name: &str| cpp_listed_declarator(line, name);
        assert_eq!(
            listed(
                "  ByteBuffer symbols_found, strings_found;",
                "strings_found"
            )
            .as_deref(),
            Some("ByteBuffer")
        );
        assert_eq!(
            listed("Foo* a = nullptr, *b;", "b").as_deref(),
            Some("Foo*")
        );
        assert_eq!(listed("Foo *a, b;", "b").as_deref(), Some("Foo"));
        assert_eq!(listed("Bar a{1}, b(2);", "b").as_deref(), Some("Bar"));
        assert_eq!(
            listed("std::string *out, text;", "text").as_deref(),
            Some("std::string")
        );
        assert_eq!(
            listed("std::string text, *out;", "out").as_deref(),
            Some("std::string*")
        );
        assert_eq!(
            listed("Table *index_, *data_ GUARDED_BY(mu_);", "data_").as_deref(),
            Some("Table*")
        );
        assert_eq!(
            listed(
                "for (Iter it = a.begin(), end = a.end(); it != end; ++it)",
                "end"
            )
            .as_deref(),
            Some("Iter")
        );
        assert_eq!(
            listed("  std::function<void()> done, failed;", "failed").as_deref(),
            Some("std::function<void()>")
        );
        // A comma in template arguments, arguments or an expression lists no
        // name; the first name is the declarator pattern's.
        assert_eq!(listed("std::map<K, V> m;", "V"), None);
        assert_eq!(listed("Writer w(log, table, 3);", "table"), None);
        assert_eq!(listed("x = f(a, b);", "b"), None);
        assert_eq!(listed("ByteBuffer a, b;", "a"), None);
        assert_eq!(listed("return a, b;", "b"), None);
        assert_eq!(listed("Foo a, Bar::b;", "b"), None);
        assert_eq!(listed("é a, b;", "b"), None);
    }

    #[test]
    fn a_line_tries_a_bounded_number_of_starts() {
        // Each `;` is a place a declaration may start: past the budget the
        // line lists no name, so a line costs at most that many reads.
        let line = format!("{} Foo a, b;", "x;".repeat(LISTED_STARTS + 1));
        assert_eq!(cpp_listed_declarator(&line, "b"), None);
        let line = format!("{} Foo a, b;", "x;".repeat(LISTED_STARTS - 2));
        assert_eq!(cpp_listed_declarator(&line, "b").as_deref(), Some("Foo"));
    }

    /// [`cpp_declaration_begun_above`] as it read before each text was read
    /// for its brackets once: the lines above and the text before the name
    /// joined again, and read whole, at each line.
    fn begun_above_joining_at_each_line(
        index: usize,
        line: &str,
        receiver: &str,
        code_at: &dyn Fn(usize) -> String,
        read: &dyn Fn(&str) -> Option<String>,
    ) -> Option<String> {
        if index == 0 {
            return None;
        }
        let bytes = line.as_bytes();
        let at = crate::name_matcher::word_occurrences(line, receiver).next()?;
        let head = &line[..at];
        if bytes[..at]
            .iter()
            .all(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'*' | b'&'))
        {
            let above = code_at(index - 1);
            return crate::name_matcher::is_cpp_type_line(&above)
                .then(|| read(&format!("{above} {line}")))
                .flatten();
        }
        if !crate::name_matcher::cpp_type_began_above(head) {
            return None;
        }
        let mut text = line.to_string();
        let mut before = head.to_string();
        for j in (index.saturating_sub(BEGUN_ABOVE_LINES)..index).rev() {
            let above = code_at(j);
            text = format!("{above} {text}");
            before = format!("{above} {before}");
            if !crate::name_matcher::cpp_type_began_above(&before) {
                return read(&text);
            }
        }
        None
    }

    /// Random lines of declarations begun above (xorshift from a fixed
    /// seed, so a run is the same everywhere): brackets that open and close
    /// across lines, `->`s and `>>`s, qualifiers, names next to word
    /// characters outside ASCII, and the white space, `*` and `&` a name may
    /// start a line after.
    struct BegunAboveTexts(u64);

    impl BegunAboveTexts {
        const ATOMS: [&'static str; 44] = [
            "std::unique_ptr<",
            "std::map<int, ",
            "Box<",
            "ns::inner::",
            "::",
            "Iterator",
            "it",
            "v1",
            "v12",
            "q",
            "->",
            ">",
            ">>",
            "> ",
            "<",
            "<<",
            "*",
            "&",
            " ",
            "  ",
            "\t",
            "\u{b}",
            ",",
            ";",
            "=",
            "(",
            ")",
            "{",
            "}",
            "const ",
            "\n",
            "\n",
            "\n",
            "\n  ",
            "é",
            "内",
            " é",
            "\u{a0}",
            "\u{3000}",
            "_x",
            "1",
            "x1",
            "it,",
            "Iterator> it",
        ];

        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn lines(&mut self) -> Vec<String> {
            let len = 1 + usize::try_from(self.next()).unwrap_or(0) % 40;
            let mut text = String::new();
            for _ in 0..len {
                let at = usize::try_from(self.next()).unwrap_or(0) % Self::ATOMS.len();
                text.push_str(Self::ATOMS[at]);
            }
            text.split('\n').map(str::to_string).collect()
        }
    }

    /// The receivers a line's differential reads: each run of word
    /// characters and each ASCII identifier it writes, and some it may not.
    fn begun_above_receivers(line: &str) -> Vec<String> {
        let mut receivers: Vec<String> = ["", "it", "v1", "é", "a b", "->", "it it", "x"]
            .iter()
            .map(|receiver| (*receiver).to_string())
            .collect();
        receivers.extend(
            line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .chain(line.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')))
                .filter(|word| !word.is_empty())
                .map(str::to_string),
        );
        receivers.sort();
        receivers.dedup();
        receivers
    }

    /// Cases per differential test of the begun-above reading.
    const BEGUN_ABOVE_CASES: usize = 100_000;

    #[test]
    fn a_declaration_begun_above_reads_as_when_it_joined_its_lines_at_each_one() {
        let mut texts = BegunAboveTexts(0x9e37_79b9_7f4a_7c15);
        let (mut joined, mut unread) = (0usize, 0usize);
        for _ in 0..BEGUN_ABOVE_CASES {
            let lines = texts.lines();
            let code_at = |j: usize| lines[j].clone();
            // A reader that reads some texts as no type: the scan stops at
            // the same line either way.
            let read = |text: &str| (!text.contains('é')).then(|| text.to_string());
            for (index, line) in lines.iter().enumerate() {
                for receiver in begun_above_receivers(line) {
                    let now = cpp_declaration_begun_above(index, line, &receiver, &code_at, &read);
                    let before =
                        begun_above_joining_at_each_line(index, line, &receiver, &code_at, &read);
                    assert_eq!(now, before, "{lines:?} line {index} {receiver:?}");
                    match now {
                        Some(_) => joined += 1,
                        None => unread += 1,
                    }
                }
            }
        }
        assert!(
            joined > 10_000 && unread > 10_000,
            "{joined} joined, {unread} not"
        );
    }

    #[test]
    fn a_line_s_receivers_read_at_once_join_what_each_joins_alone() {
        let mut texts = BegunAboveTexts(0x6a09_e667_f3bc_c908);
        let mut backs = [0usize; BEGUN_ABOVE_LINES];
        for _ in 0..BEGUN_ABOVE_CASES {
            let lines = texts.lines();
            for (index, line) in lines.iter().enumerate() {
                let at_once = crate::name_matcher::CppDeclarationsBegunAbove::new(&lines, index);
                for receiver in begun_above_receivers(line) {
                    let first = at_once.first_line(&receiver);
                    let alone = crate::name_matcher::cpp_declaration_text_begun_above(
                        &lines, index, &receiver,
                    );
                    assert_eq!(
                        first.map(|first| at_once.text(first)),
                        alone,
                        "{lines:?} line {index} {receiver:?}"
                    );
                    if let Some(first) = first {
                        backs[index - 1 - first] += 1;
                    }
                }
            }
        }
        // Each of the six lines above is where some joining stops.
        assert!(backs.iter().all(|&back| back > 0), "{backs:?}");
    }
}
