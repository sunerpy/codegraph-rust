//! ASP.NET attribute routing: the routes a controller's actions serve, read
//! the way ASP.NET Core builds them (upstream
//! `resolution/frameworks/aspnet-routes.ts` at `461a5d87`, #3389).
//!
//! - A controller's templates are its own `[Route]` attributes, each one a
//!   template of its own, or else those of the nearest base class in its
//!   file that declares any. A base declared in another file is read by
//!   [`super::aspnet::AspnetResolver::post_extract`], from the route's
//!   qualified name ([`Inherit`]).
//! - An action's routes come from its `[HttpGet]` … `[HttpOptions]`,
//!   `[AcceptVerbs]` and `[Route]` attributes, in one attribute list or
//!   several: a verb attribute with a template is a route of its own; a
//!   `[Route]` takes the verbs of the attributes that name no template (any
//!   verb, `ANY`, when none does); verb attributes alone take the
//!   controller's template.
//! - An action template starting with `/` or `~/` stands alone; any other is
//!   joined to each of the controller's templates, and `[controller]`,
//!   `[action]` and `[area]` are replaced by the controller's name without
//!   its `Controller` suffix, the action's name (`[ActionName]`, or the
//!   method's without an `Async` suffix) and the controller's `[Area]`.
//! - Only a public method that is neither static, abstract nor generic is
//!   an action; a `[NonAction]` one serves nothing; a template that is no
//!   string literal (`[HttpGet(Routes.List)]`, a named `template:
//!   Routes.List` too) gives no route.
//! - An abstract class or an open generic one is no controller (ASP.NET
//!   Core's `ControllerFeatureProvider.IsController`): the controllers
//!   deriving from it serve its actions, each under its own name, which is
//!   not read here, so an action of it gives no route whose template reads
//!   `[controller]`, as a controller name that is no literal gives none.
//!
//! Read from the comment-stripped text with preprocessor lines blanked, byte
//! for byte, so an offset indexes the source; upstream measures in UTF-16
//! code units, and so do the windows and lengths here ([`OffsetText`]).
//!
//! Reading the text is linear in it, and making the routes linear in the
//! routes made. One pass reads the text, passing a literal, or a run of
//! `$` and `@` that opens none, whole ([`skip_literal`]; upstream rereads
//! such a run from each of its bytes); a char literal ends within
//! [`CHAR_LITERAL_BYTES`] (C#'s longest is `'\U0001F600'`; upstream reads
//! to the line's end, which is quadratic on a line of unclosed quotes), and
//! a raw literal's closing run is found in one scan. An attribute list is
//! read to its `]` once and its attributes' lines are counted on from one
//! to the next; past the `]`, what it decorates is looked for within
//! [`MEMBER_WINDOW`] code units (a class head, then its base list within as
//! many again), and past each word `class` within [`CLASS_WINDOW`] and
//! [`MEMBER_WINDOW`]. The class around an action comes from the pass's own
//! stack, the templates a class takes from the class that declares them,
//! shared rather than copied, and a class's controller name and `[Area]`
//! are read once for all its actions. An action keeps its template-less
//! verbs in a set its `[Route]`s share rather than copy, and each of its
//! selectors joins only the controller templates that give it a route: the
//! literal ones, one of them when the action's template stands alone (each
//! gives the same route), and under a controller name that is no literal
//! those reading no `[controller]`. So each template and selector it reads
//! gives a route. The routes can outnumber the text: each of a
//! controller's templates combines with each of an action's, as ASP.NET
//! Core serves every combination. The tests count the steps reading takes
//! (`step!`) rather than time it, and see only what counts.

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;

use super::js_scan::{JS_SPACE, is_js_space};
use super::offset_text::OffsetText;

/// How far past an attribute list's `]` what it decorates is read, and how
/// far past a class's name its base list, in UTF-16 code units (upstream's
/// `slice(i, i + 600)`).
pub(crate) const MEMBER_WINDOW: usize = 600;

/// How far from the word `class` its head is read, in UTF-16 code units
/// (upstream's `slice(i, i + 200)`).
const CLASS_WINDOW: usize = 200;

/// How far a word is read, in code units (upstream's `slice(i, i + 64)`).
const WORD_WINDOW: usize = 64;

/// The most bytes a char literal spans, quotes included: `'\U0001F600'` is
/// 12. A quote not closed within them opens no literal.
const CHAR_LITERAL_BYTES: usize = 16;

/// How many files a base class's template is looked for across, the
/// route's first base included (upstream's `depth < 4`).
pub(crate) const BASE_FILES: usize = 5;

#[cfg(test)]
thread_local! {
    /// The steps reading has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps of reading a source, in a test build only; other
/// builds compile nothing. A loop whose length the text bounds counts what
/// it reads (a byte, an attribute, a template, a verb copied, a route); a
/// read within a fixed window ([`MEMBER_WINDOW`], [`CLASS_WINDOW`]) counts
/// one; an attribute's newlines are counted through [`newlines`], and a
/// comparison of the verbs [`distinct_verbs`] keeps counts one ([`Kept`]).
/// The tests bound a source's steps by its bytes and routes, so a reading
/// whose counted steps grow faster than they do fails them however loaded
/// the machine is. Only what counts is seen: a loop or search that counts
/// nothing (a quadratic form written around these helpers) is not.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// A route an action serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AspnetRoute {
    /// Its verb, `ANY` for every verb.
    pub(crate) method: String,
    pub(crate) path: String,
    /// The 1-based line of the attribute that declares it.
    pub(crate) line: i64,
    /// The UTF-16 length of the `[…]` list that declares it.
    pub(crate) length: i64,
    /// The action's method name, which the route references.
    pub(crate) handler: String,
    /// Set when the controller declares no template of its own and derives
    /// from a class its file does not declare.
    pub(crate) inherit: Option<Inherit>,
}

/// What a route of a controller that takes its template from a base in
/// another file is made of: enough to name it again once that base's
/// template is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inherit {
    pub(crate) base: String,
    pub(crate) controller: String,
    pub(crate) action: String,
    pub(crate) template: Option<String>,
}

const VERB_ATTRIBUTES: [(&str, &str); 7] = [
    ("HttpGet", "GET"),
    ("HttpPost", "POST"),
    ("HttpPut", "PUT"),
    ("HttpPatch", "PATCH"),
    ("HttpDelete", "DELETE"),
    ("HttpHead", "HEAD"),
    ("HttpOptions", "OPTIONS"),
];

/// Words `class` is followed by in a generic constraint
/// (`where T : class where U : struct`), never a class's name.
const NOT_A_CLASS_NAME: [&str; 7] = [
    "where",
    "new",
    "struct",
    "class",
    "unmanaged",
    "notnull",
    "default",
];

/// The words a class head may write between `abstract` and `class`
/// (`abstract partial class`, `abstract record class`).
const CLASS_MODIFIERS: [&str; 13] = [
    "public",
    "internal",
    "private",
    "protected",
    "static",
    "sealed",
    "abstract",
    "partial",
    "unsafe",
    "new",
    "file",
    "readonly",
    "record",
];

/// A pattern ported from upstream: `{S}` is JavaScript's `\s`, `{W}` the
/// body of its `\w` (ASCII), `{D}` its `.`.
fn routes_regex(pattern: &str) -> Regex {
    Regex::new(
        &pattern
            .replace("{S}", JS_SPACE)
            .replace("{W}", "A-Za-z0-9_")
            .replace("{D}", r"[^\n\r\x{2028}\x{2029}]"),
    )
    .expect("aspnet route pattern")
}

macro_rules! patterns {
    ($($(#[$doc:meta])* $name:ident = $pattern:expr;)*) => {
        $(
            $(#[$doc])*
            fn $name() -> &'static Regex {
                static PATTERN: OnceLock<Regex> = OnceLock::new();
                PATTERN.get_or_init(|| routes_regex($pattern))
            }
        )*
    };
}

patterns! {
    /// Whether a file can hold an attribute route at all: a cheap gate
    /// before the scan.
    routing_attribute = r"\[{S}*(?:[A-Za-z_][{W}.]*\.)?(?:Http(?:Get|Post|Put|Patch|Delete|Head|Options)|Route|AcceptVerbs)(?-u:\b)";
    /// A class head after its attributes, or from the word `class`: its
    /// modifiers and name.
    class_head = r"^{S}*((?:(?:public|internal|private|protected|static|sealed|abstract|partial|unsafe|new|file|readonly){S}+)*)(?:record{S}+)?class{S}+([A-Za-z_][{W}]*)";
    /// A class's first base after its name: `<T>`, a primary constructor's
    /// `(…)`, then `: Base`.
    base_type = r"^{S}*(?:<[^{};]*?>)?{S}*(?:\([^)]*\))?{S}*:{S}*((?:global::)?[A-Za-z_][{W}.]*)";
    /// A method head: its modifiers, return type, name and type
    /// parameters, then `(`.
    method_head = r"^{S}*((?:(?:public|protected|internal|private|static|virtual|override|abstract|sealed|async|new|extern|unsafe|partial|required){S}+)*)[{W}<>,{S}\[\]?.():]+?{S}+([A-Za-z_][{W}]*){S}*(<[^<>(){};=]*(?:<[^<>(){};=]*>[^<>(){};=]*)*>{S}*)?\(";
    /// One attribute of a list: its dotted name, type arguments and
    /// argument list.
    attribute_head = r"^((?:[A-Za-z_][{W}]*{S}*\.{S}*)*[A-Za-z_][{W}]*){S}*(?:<[^<>()]*>)?{S}*(\(((?s:.)*)\))?{S}*$";
    /// A route token, its name in any case.
    route_token = r"(?i-u:\[(controller|action|area)\])";
}

/// One attribute of a `[…]` list.
#[derive(Debug, Clone)]
struct Attribute {
    /// Its last name segment without an `Attribute` suffix: `HttpGet`,
    /// `Route`.
    name: String,
    /// Positional arguments: a string literal's value, `None` for any other.
    positional: Vec<Option<String>>,
    /// Named arguments (`Name = …`, `template: …`) in order, a string
    /// literal's value or `None`; a later one of a name wins.
    named: Vec<(String, Option<String>)>,
    line: i64,
    /// The UTF-16 length of the list it is written in.
    length: i64,
}

impl Attribute {
    fn named(&self, key: &str) -> Option<&Option<String>> {
        self.named
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    fn has(&self, key: &str) -> bool {
        self.named(key).is_some()
    }

    /// The template it gives: `Some(Some(t))` for a literal, `Some(None)`
    /// for one that is none, `None` when it names no template.
    fn template(&self) -> Option<Option<String>> {
        if let Some(value) = self.named("template") {
            return Some(value.clone());
        }
        self.positional.first().cloned()
    }
}

/// A class with its attributes and first base.
#[derive(Debug)]
struct Class {
    name: String,
    /// The last segment of the first type its base list names; `None` when
    /// it names none (or an empty one).
    base: Option<String>,
    /// Whether its head says `abstract`.
    is_abstract: bool,
    /// Whether type parameters follow its name (`class CrudController<T>`).
    generic: bool,
    attributes: Vec<Attribute>,
}

/// An attributed public method declared directly in a class body (or at
/// the top level).
#[derive(Debug)]
struct Action {
    method: String,
    attributes: Vec<Attribute>,
    /// The innermost class around it.
    class: Option<usize>,
}

/// What a source declares that attribute routing reads.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    classes: Vec<Class>,
    actions: Vec<Action>,
    /// Each class name's first class.
    by_name: HashMap<String, usize>,
    /// Each class's own `[Route]` templates ([`own_templates`]).
    own: Vec<OwnTemplates>,
    /// Where each class's routes take their templates from
    /// ([`Scan::template_sources`]).
    sources: Vec<TemplateSource>,
}

/// The `[Route]` templates a class declares itself.
#[derive(Debug, Default)]
struct OwnTemplates {
    /// The ones that are string literals, in order.
    literal: Vec<String>,
    /// Those of them that read no `[controller]`, in order: the ones a
    /// route can join under a controller name that is no literal.
    without_controller: Vec<String>,
    /// Whether it declares any, literal or not.
    declared: bool,
}

/// Where a class's routes take their templates from: a class of its file
/// that declares some (itself or its nearest base that does), a base its
/// file does not declare, or nowhere. Each class names the class it shares
/// them with rather than holding a copy, so many classes deriving from one
/// with many templates cost one step each.
#[derive(Debug, Clone, Copy, Default)]
enum TemplateSource {
    #[default]
    Nowhere,
    /// The `[Route]`s of this class of the file.
    Declared(usize),
    /// The base that this class of the file names, which the file does not
    /// declare.
    Elsewhere(usize),
}

/// An open `{` on the scan's stack.
#[derive(Clone, Copy)]
enum Frame {
    /// A class body.
    Class,
    /// A namespace's, whose members are declarations as a class body's are.
    Namespace,
    /// Any other block.
    Block,
}

/// A class head read, waiting for its body's `{`.
struct Head {
    name: String,
    base: Option<String>,
    is_abstract: bool,
    generic: bool,
    attributes: Vec<Attribute>,
}

/// `safe` with every preprocessor line blanked byte for byte (upstream's
/// `/^[ \t]*#[^\n]*/gm`): a line start is the text's or one after `\n`,
/// `\r`, U+2028 or U+2029, and the blank runs to the next `\n`.
pub(crate) fn blank_directives(safe: &str) -> String {
    let bytes = safe.as_bytes();
    let n = bytes.len();
    let mut out = bytes.to_vec();
    let mut line_start = true;
    let mut i = 0;
    while i < n {
        step!(1);
        if line_start {
            let mut j = i;
            while j < n && matches!(bytes[j], b' ' | b'\t') {
                j += 1;
            }
            step!(j - i);
            if j < n && bytes[j] == b'#' {
                let end = bytes[j..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(n, |at| j + at);
                step!(end - j);
                out[i..end].fill(b' ');
                i = end;
                line_start = false;
                continue;
            }
        }
        let byte = bytes[i];
        line_start = byte == b'\n'
            || byte == b'\r'
            || (byte == 0xA9 || byte == 0xA8)
                && i >= 2
                && bytes[i - 2] == 0xE2
                && bytes[i - 1] == 0x80;
        i += 1;
    }
    // Only whole lines' bytes became spaces: still UTF-8.
    String::from_utf8(out).expect("blanked whole characters")
}

/// The offset just past the string or char literal that starts at `i` —
/// `"…"`, `@"…"`, `$"…"`, `$@"…"`, a raw `"""…"""`, `'x'` — or `i` when none
/// does (upstream `literalEnd`).
fn literal_end(s: &[u8], i: usize) -> usize {
    let n = s.len();
    let mut j = i;
    let mut verbatim = false;
    while j < n && (s[j] == b'$' || s[j] == b'@') {
        if s[j] == b'@' {
            verbatim = true;
        }
        j += 1;
    }
    step!(j - i);
    if j == i && s.get(i) == Some(&b'\'') {
        let mut k = i + 1;
        while k < n && s[k] != b'\'' && s[k] != b'\n' && k - i < CHAR_LITERAL_BYTES {
            step!(1);
            k += if s[k] == b'\\' { 2 } else { 1 };
        }
        return if k < n && s[k] == b'\'' && k - i < CHAR_LITERAL_BYTES {
            k + 1
        } else {
            i + 1
        };
    }
    if s.get(j) != Some(&b'"') {
        return i;
    }
    if s[j..].starts_with(b"\"\"\"") {
        let quotes = s[j..].iter().take_while(|&&byte| byte == b'"').count();
        step!(quotes);
        // The first run of as many quotes after the opening one.
        let mut run = 0;
        for (at, &byte) in s.iter().enumerate().skip(j + quotes) {
            step!(1);
            if byte == b'"' {
                run += 1;
                if run == quotes {
                    return at + 1;
                }
            } else {
                run = 0;
            }
        }
        return n;
    }
    let mut k = j + 1;
    while k < n {
        step!(1);
        let c = s[k];
        if verbatim {
            if c == b'"' {
                if s.get(k + 1) == Some(&b'"') {
                    k += 1;
                } else {
                    return k + 1;
                }
            }
        } else if c == b'\\' {
            k += 1;
        } else if c == b'"' {
            return k + 1;
        } else if c == b'\n' {
            return k;
        }
        k += 1;
    }
    n
}

/// Where a scan at `i` goes on from: past the literal that starts there
/// ([`literal_end`]), past the whole run of `$` and `@` that starts there
/// when it opens none (`@class`, `$$$`: no bracket, comma, word or literal
/// a scan looks for is in it), or `i`. Upstream looks at such a run again
/// from each of its bytes, quadratic in the run; each byte of it is looked
/// at once here.
fn skip_literal(s: &[u8], i: usize) -> usize {
    let end = literal_end(s, i);
    if end != i {
        return end;
    }
    let run = s[i..]
        .iter()
        .take_while(|&&byte| byte == b'$' || byte == b'@')
        .count();
    step!(run);
    i + run
}

/// `text` without JavaScript's leading and trailing white space (`trim`).
fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_space)
}

/// The value of a C# string literal written as `raw`, or `None` when `raw`
/// is no plain or verbatim literal (upstream `stringValue`).
fn string_value(raw: &str) -> Option<String> {
    let t = js_trim(raw);
    if let Some(inner) = t
        .strip_prefix("@\"")
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Some(inner.replace("\"\"", "\""));
    }
    let inner = t.strip_prefix('"')?.strip_suffix('"')?;
    let mut value = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' | '\n' => return None,
            '\\' => match chars.next() {
                // JavaScript's `.` is no line terminator.
                Some(next) if !matches!(next, '\n' | '\r' | '\u{2028}' | '\u{2029}') => {
                    value.push(next);
                }
                _ => return None,
            },
            _ => value.push(ch),
        }
    }
    Some(value)
}

/// The byte ranges of `text`'s top-level parts, each trimmed and none
/// empty: split at commas inside no bracket, parenthesis, brace or literal
/// (upstream `splitTopLevel`).
fn split_top_level(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i64;
    let mut start = 0;
    let mut i = 0;
    let push = |from: usize, to: usize, parts: &mut Vec<(usize, usize)>| {
        let piece = &text[from..to];
        let trimmed = js_trim(piece);
        if !trimmed.is_empty() {
            let lead = piece.len() - piece.trim_start_matches(is_js_space).len();
            parts.push((from + lead, from + lead + trimmed.len()));
        }
    };
    while i < bytes.len() {
        step!(1);
        let end = skip_literal(bytes, i);
        if end != i {
            i = end;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                push(start, i, &mut parts);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    push(start, bytes.len(), &mut parts);
    parts
}

/// The identifier `text` starts with (ASCII, as JavaScript's `\w`) and the
/// offset past it.
fn identifier_at(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let first = *bytes.get(at)?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let len = bytes[at..]
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
        .count();
    Some(at + len)
}

/// The offset past JavaScript white space from `at`.
fn skip_space(text: &str, at: usize) -> usize {
    at + (text.len() - at - text[at..].trim_start_matches(is_js_space).len())
}

/// A named argument's name and the offset of its value: `Name = …`
/// (`=` before no `=` or `>`) or `template: …` (`:` before no `:`).
fn named_argument(arg: &str) -> Option<(&str, usize)> {
    let end = identifier_at(arg, 0)?;
    let at = skip_space(arg, end);
    let bytes = arg.as_bytes();
    let next = bytes.get(at + 1).copied();
    let assigned = match bytes.get(at) {
        Some(b'=') => !matches!(next, Some(b'=' | b'>')),
        Some(b':') => next != Some(b':'),
        _ => false,
    };
    assigned.then(|| (&arg[..end], skip_space(arg, at + 1)))
}

/// The attributes of one `[…]` list, `inside` its text between the
/// brackets as upstream's stripped text holds it, `first_line` the line of
/// its `[` and `length` its UTF-16 length (upstream `parseSection`). Each
/// attribute's line is counted on from the one before it: the parts come
/// in order, so the list's newlines are counted once.
fn parse_section(inside: &str, first_line: i64, length: i64) -> Vec<Attribute> {
    // An attribute target (`[return: Foo]`, `[method: Foo]`) is no
    // attribute.
    let lead = skip_space(inside, 0);
    let body_start = identifier_at(inside, lead)
        .map(|end| skip_space(inside, end))
        .filter(|&at| {
            inside.as_bytes().get(at) == Some(&b':') && inside.as_bytes().get(at + 1) != Some(&b':')
        })
        .map_or(0, |at| at + 1);
    let body = &inside[body_start..];
    let mut out = Vec::new();
    // The line of `inside[..counted]`'s end.
    let mut counted = 0;
    let mut line = first_line;
    for (start, end) in split_top_level(body) {
        let part = &body[start..end];
        step!(part.len());
        let Some(head) = attribute_head().captures(part) else {
            continue;
        };
        let written: String = head[1].chars().filter(|&ch| !is_js_space(ch)).collect();
        let last = written.rsplit('.').next().unwrap_or(&written);
        let name = match last.strip_suffix("Attribute") {
            Some(stem) if !stem.is_empty() => stem.to_string(),
            _ => last.to_string(),
        };
        let mut positional = Vec::new();
        let mut named = Vec::new();
        if let Some(args) = head.get(3) {
            let args = args.as_str();
            for (from, to) in split_top_level(args) {
                let arg = &args[from..to];
                match named_argument(arg) {
                    Some((key, value)) => {
                        named.push((key.to_string(), string_value(&arg[value..])))
                    }
                    None => positional.push(string_value(arg)),
                }
            }
        }
        let at = body_start + start;
        line += newlines(&inside.as_bytes()[counted..at]);
        counted = at;
        out.push(Attribute {
            name,
            positional,
            named,
            line,
            length,
        });
    }
    out
}

/// The newlines in `bytes`, a step each byte ([`step!`]): counting an
/// attribute's line from its list's start rather than from the attribute
/// before reads the list again for each attribute, which the tests see.
fn newlines(bytes: &[u8]) -> i64 {
    step!(bytes.len());
    bytes.iter().filter(|&&byte| byte == b'\n').count() as i64
}

/// The offset `units` UTF-16 code units of the source past `at`, or the
/// text's end ([`OffsetText::offset_after_units`]); an ASCII stretch is
/// one unit a byte, which a word-at-a-time check finds without counting.
fn window_end(text: &OffsetText<'_>, at: usize, units: usize) -> usize {
    let bound = (at + units).min(text.content.len());
    if text.content.as_bytes()[at..bound].is_ascii() {
        bound
    } else {
        text.offset_after_units(at, units)
    }
}

/// A class head at `at` in the scan text, with no attributes yet, and the
/// offset past its name; `abstract_before` tells whether the words before
/// `at` say `abstract` (a head read from the word `class`).
fn read_class_head(
    text: &OffsetText<'_>,
    at: usize,
    window: usize,
    abstract_before: bool,
) -> Option<(Head, usize)> {
    step!(1);
    let scan = text.safe.as_str();
    let end = window_end(text, at, window);
    let head = class_head().captures(&scan[at..end])?;
    let name = head[2].to_string();
    let is_abstract = abstract_before || head[1].split(is_js_space).any(|word| word == "abstract");
    let past = at + head.get(0).expect("whole match").end();
    let rest_end = window_end(text, past, MEMBER_WINDOW);
    let rest = &scan[past..rest_end];
    let generic = rest.trim_start_matches(is_js_space).starts_with('<');
    let list = rest.find(['{', ';']).map_or(rest, |brace| &rest[..brace]);
    let base = base_type()
        .captures(list)
        .and_then(|found| found[1].rsplit(['.', ':']).next().map(str::to_string))
        .filter(|base| !base.is_empty());
    Some((
        Head {
            name,
            base,
            is_abstract,
            generic,
            attributes: Vec::new(),
        },
        past,
    ))
}

/// Whether a method head ([`method_head`]) is an action's, as ASP.NET
/// Core's `DefaultApplicationModelProvider.IsAction` reads a method: public,
/// and neither static, abstract nor generic.
fn is_action(method: &regex::Captures<'_>) -> bool {
    let mut public = false;
    for word in method[1].split(is_js_space) {
        match word {
            "public" => public = true,
            "static" | "abstract" => return false,
            _ => {}
        }
    }
    public && method.get(3).is_none()
}

/// One pass over a C# source: every class with its attributes and first
/// base, and every public method declared directly in a class body (or at
/// the top level) with the attributes written on it (upstream
/// `scanDeclarations`). `text` is the source with comments stripped and
/// preprocessor lines blanked ([`blank_directives`]).
pub(crate) fn scan_declarations(text: &OffsetText<'_>) -> Scan {
    let scan = text.safe.as_str();
    let s = scan.as_bytes();
    let n = s.len();
    let mut out = Scan::default();
    let mut stack: Vec<(Frame, Option<usize>)> = Vec::new();
    let mut namespace_head = false;
    let mut pending: Vec<Attribute> = Vec::new();
    let mut head: Option<Head> = None;
    // The last non-space byte before the current one; 0 for none.
    let mut prev: u8 = 0;
    // Whether the words since the last other byte say `abstract` and are
    // all a class head's modifiers.
    let mut abstract_words = false;
    let innermost = |stack: &[(Frame, Option<usize>)]| stack.last().and_then(|(_, class)| *class);
    let in_class_body = |stack: &[(Frame, Option<usize>)]| {
        matches!(
            stack.last(),
            None | Some((Frame::Class | Frame::Namespace, _))
        )
    };
    let mut i = 0;
    while i < n {
        step!(1);
        let end = skip_literal(s, i);
        if end != i {
            prev = b'"';
            abstract_words = false;
            i = end;
            continue;
        }
        let c = s[i];
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
            continue;
        }
        if c == b'['
            && matches!(prev, 0 | b';' | b'{' | b'}' | b']')
            && in_class_body(&stack)
            && head.is_none()
        {
            // An attribute list: read to its `]`.
            let mut depth = 0i64;
            let mut j = i;
            while j < n {
                step!(1);
                let e = skip_literal(s, j);
                if e != j {
                    j = e;
                    continue;
                }
                if s[j] == b'[' {
                    depth += 1;
                } else if s[j] == b']' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if j >= n {
                break;
            }
            pending.extend(parse_section(
                &text.upstream(i + 1, j),
                text.line_at(i),
                text.units(i, j + 1),
            ));
            prev = b']';
            i = j + 1;
            abstract_words = false;
            // What the attributes are on: a class, a method, or something
            // else.
            if let Some((mut class, past)) = read_class_head(text, i, MEMBER_WINDOW, false) {
                class.attributes = std::mem::take(&mut pending);
                head = Some(class);
                i = past;
                prev = b'w';
                continue;
            }
            let next = skip_space(scan, i);
            step!(next - i);
            if s.get(next) == Some(&b'[') && text.units(i, next) < MEMBER_WINDOW as i64 {
                continue;
            }
            step!(1);
            let window = window_end(text, i, MEMBER_WINDOW);
            if let Some(method) = method_head().captures(&scan[i..window])
                && is_action(&method)
            {
                out.actions.push(Action {
                    method: method[2].to_string(),
                    attributes: std::mem::take(&mut pending),
                    class: innermost(&stack),
                });
            }
            pending.clear();
            continue;
        }
        if (c.is_ascii_alphabetic() || c == b'_')
            && !(i > 0
                && (s[i - 1].is_ascii_alphanumeric() || s[i - 1] == b'_' || s[i - 1] == b'$'))
        {
            let len = s[i..]
                .iter()
                .take(WORD_WINDOW)
                .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
                .count();
            let word = &scan[i..i + len];
            if word == "namespace" {
                namespace_head = true;
            }
            if word == "class"
                && head.is_none()
                && let Some((class, past)) = read_class_head(text, i, CLASS_WINDOW, abstract_words)
                && !NOT_A_CLASS_NAME.contains(&class.name.as_str())
            {
                head = Some(class);
                abstract_words = false;
                i = past;
                prev = b'w';
                continue;
            }
            abstract_words =
                word == "abstract" || (abstract_words && CLASS_MODIFIERS.contains(&word));
            pending.clear();
            prev = b'w';
            i += len;
            continue;
        }
        match c {
            b'{' => {
                if let Some(Head {
                    name,
                    base,
                    is_abstract,
                    generic,
                    attributes,
                }) = head.take()
                {
                    let index = out.classes.len();
                    out.by_name.entry(name.clone()).or_insert(index);
                    out.classes.push(Class {
                        name,
                        base,
                        is_abstract,
                        generic,
                        attributes,
                    });
                    stack.push((Frame::Class, Some(index)));
                } else {
                    let frame = if namespace_head {
                        Frame::Namespace
                    } else {
                        Frame::Block
                    };
                    stack.push((frame, innermost(&stack)));
                }
                namespace_head = false;
            }
            b'}' => {
                stack.pop();
            }
            b';' => {
                // `record class X(int A);`: no body. `namespace X;`: the
                // file is its body.
                head = None;
                namespace_head = false;
            }
            _ => {}
        }
        if c != b']' {
            pending.clear();
        }
        abstract_words = false;
        prev = c;
        i += 1;
    }
    out.own = out.classes.iter().map(own_templates).collect();
    out.sources = out.template_sources();
    out
}

impl Scan {
    /// Where every class's routes take their templates from (upstream
    /// `classTemplates`), each class's answer computed once: a walk along
    /// its file's bases ends at a class with templates, one with no base, a
    /// base the file does not declare, or a cycle, and every class on the
    /// walk shares its end.
    fn template_sources(&self) -> Vec<TemplateSource> {
        let mut memo: Vec<Option<TemplateSource>> = vec![None; self.classes.len()];
        let mut on_path = vec![false; self.classes.len()];
        for start in 0..self.classes.len() {
            if memo[start].is_some() {
                continue;
            }
            let mut path = Vec::new();
            let mut current = start;
            let answer = loop {
                step!(1);
                if let Some(done) = memo[current] {
                    break done;
                }
                if on_path[current] {
                    break TemplateSource::Nowhere;
                }
                on_path[current] = true;
                path.push(current);
                if self.own[current].declared {
                    break TemplateSource::Declared(current);
                }
                let Some(base) = &self.classes[current].base else {
                    break TemplateSource::Nowhere;
                };
                match self.by_name.get(base) {
                    Some(&next) => current = next,
                    None => break TemplateSource::Elsewhere(current),
                }
            };
            for at in path {
                step!(1);
                on_path[at] = false;
                memo[at] = Some(answer);
            }
        }
        memo.into_iter().map(Option::unwrap_or_default).collect()
    }

    /// The templates a class's routes start from (`None` when none
    /// applies) and the base declared elsewhere they would come from.
    fn templates_of(&self, class: usize) -> (Option<&OwnTemplates>, Option<&String>) {
        match self.sources[class] {
            TemplateSource::Nowhere => (None, None),
            TemplateSource::Declared(at) => (Some(&self.own[at]), None),
            TemplateSource::Elsewhere(at) => (None, self.classes[at].base.as_ref()),
        }
    }

    /// The `[Route]` templates the class `name` passes to its subclasses —
    /// its own, or its nearest base's in this file, literals only — and the
    /// base declared elsewhere it would take them from (upstream
    /// `aspnetDeclaredTemplates`); `None` when the file declares no class
    /// of that name.
    pub(crate) fn declared_templates(&self, name: &str) -> Option<(Vec<String>, Option<String>)> {
        let (own, elsewhere) = self.templates_of(*self.by_name.get(name)?);
        let literal = own.map_or(&[][..], |own| &own.literal);
        step!(literal.len());
        Some((literal.to_vec(), elsewhere.cloned()))
    }
}

/// The `[Route]` templates a class declares itself; a template that is no
/// literal (or a `[Route]` with none) is declared but gives none.
fn own_templates(class: &Class) -> OwnTemplates {
    step!(class.attributes.len());
    let mut own = OwnTemplates::default();
    for attribute in class
        .attributes
        .iter()
        .filter(|attribute| attribute.name == "Route")
    {
        own.declared = true;
        if let Some(template) = attribute.template().flatten() {
            if !reads_controller(&template) {
                own.without_controller.push(template.clone());
            }
            own.literal.push(template);
        }
    }
    own
}

/// A selector ASP.NET Core makes of an action's attributes: its verbs and
/// template (`None`: the controller's; `Some(None)`: one that is no
/// literal, which gives no route), and the line and length of the
/// attribute it comes from.
struct Selector {
    /// Its own verbs, or `None` for the action's template-less ones
    /// ([`Selectors::silent`]), which its `[Route]`s share rather than copy.
    verbs: Option<Vec<String>>,
    template: Option<Option<String>>,
    line: i64,
    length: i64,
}

/// An action's selectors and the verbs of its attributes that name no
/// template (`ANY` when none does).
struct Selectors {
    silent: Vec<String>,
    list: Vec<Selector>,
}

impl Selectors {
    /// The verbs `selector` serves.
    fn verbs<'a>(&'a self, selector: &'a Selector) -> &'a [String] {
        selector.verbs.as_deref().unwrap_or(&self.silent)
    }
}

/// The selectors of an action's attributes (upstream `selectorsOf`, after
/// ASP.NET Core's `DefaultApplicationModelProvider.CreateSelectors`).
fn selectors_of(attributes: &[Attribute]) -> Selectors {
    struct Provider<'a> {
        http: bool,
        verbs: Vec<String>,
        template: Option<Option<String>>,
        silent: bool,
        attribute: &'a Attribute,
    }
    let mut providers = Vec::new();
    for attribute in attributes {
        step!(1);
        let silent_when = |template: &Option<Option<String>>| {
            template.is_none() && !attribute.has("Name") && !attribute.has("Order")
        };
        if let Some((_, verb)) = VERB_ATTRIBUTES
            .iter()
            .find(|(name, _)| *name == attribute.name)
        {
            let template = attribute.template();
            providers.push(Provider {
                http: true,
                verbs: vec![verb.to_string()],
                silent: silent_when(&template),
                template,
                attribute,
            });
        } else if attribute.name == "AcceptVerbs" {
            step!(attribute.positional.len());
            let verbs = attribute
                .positional
                .iter()
                .flatten()
                .filter(|verb| !verb.is_empty())
                .map(|verb| verb.to_uppercase())
                .collect();
            let template = attribute.named("Route").cloned();
            providers.push(Provider {
                http: true,
                verbs,
                silent: silent_when(&template),
                template,
                attribute,
            });
        } else if attribute.name == "Route" {
            providers.push(Provider {
                http: false,
                verbs: Vec::new(),
                template: attribute.template(),
                silent: false,
                attribute,
            });
        }
    }
    let silent_verbs = distinct_verbs(
        providers
            .iter()
            .filter(|provider| provider.silent)
            .flat_map(|provider| provider.verbs.iter().map(String::as_str)),
    );
    let any = |verbs: Vec<String>| {
        if verbs.is_empty() {
            vec!["ANY".to_string()]
        } else {
            verbs
        }
    };
    let mut list = Vec::new();
    // A template that is no literal gives no route: no selector (it still
    // keeps the template-less verbs from the controller's template below).
    // A `[Route]`'s selector serves the template-less verbs, shared.
    for provider in providers
        .iter()
        .filter(|provider| !provider.silent && !matches!(provider.template, Some(None)))
    {
        let verbs = provider.http.then(|| any(provider.verbs.clone()));
        step!(1 + verbs.as_ref().map_or(0, Vec::len));
        list.push(Selector {
            verbs,
            template: provider.template.clone(),
            line: provider.attribute.line,
            length: provider.attribute.length,
        });
    }
    // Verb attributes with no template take the controller's, unless a
    // `[Route]` took them.
    if let Some(first) = providers.iter().find(|provider| provider.silent)
        && providers
            .iter()
            .filter(|provider| !provider.silent)
            .all(|provider| provider.http)
    {
        list.push(Selector {
            verbs: None,
            template: None,
            line: first.attribute.line,
            length: first.attribute.length,
        });
    }
    Selectors {
        silent: any(silent_verbs),
        list,
    }
}

/// A verb [`distinct_verbs`] keeps. Comparing two is a step ([`step!`]),
/// so a search of the kept verbs (`Vec::contains`, quadratic in them) is
/// seen by the tests.
#[derive(Clone, Copy)]
struct Kept<'a>(&'a str);

impl PartialEq for Kept<'_> {
    fn eq(&self, other: &Self) -> bool {
        step!(1);
        self.0 == other.0
    }
}

/// `verbs` in order, each once: a step each verb, its first time looked up
/// in a set.
fn distinct_verbs<'a>(verbs: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut kept: Vec<Kept<'a>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for verb in verbs {
        step!(1);
        if seen.insert(verb) {
            kept.push(Kept(verb));
        }
    }
    kept.into_iter().map(|verb| verb.0.to_string()).collect()
}

/// `text` without its leading and trailing `/`s.
fn trim_slashes(text: &str) -> &str {
    text.trim_matches('/')
}

/// The path an action template and a controller template make (upstream
/// `aspnetRoutePath`): the action's alone when it starts with `/` or `~/`,
/// else the two joined with one `/` ([`route_template`]), then the route
/// tokens replaced; always one leading `/`, no trailing one.
pub(crate) fn route_path(
    controller_template: Option<&str>,
    action_template: Option<&str>,
    controller: &str,
    action: &str,
    area: Option<&str>,
) -> String {
    replace_tokens(
        &route_template(controller_template, action_template),
        controller,
        action,
        area,
    )
}

/// The template an action template and a controller template make, its
/// tokens not yet replaced: the action's alone when it starts with `/` or
/// `~/`, else the two joined with one `/`.
fn route_template(controller_template: Option<&str>, action_template: Option<&str>) -> String {
    if is_absolute(action_template) {
        let t = action_template.unwrap_or_default();
        t.strip_prefix('~').unwrap_or(t).to_string()
    } else {
        let prefix = controller_template.unwrap_or_default();
        let prefix = prefix.strip_prefix('~').unwrap_or(prefix);
        [
            trim_slashes(prefix),
            trim_slashes(action_template.unwrap_or_default()),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
    }
}

/// Whether an action template stands alone: it starts with `/` or `~/`.
fn is_absolute(action_template: Option<&str>) -> bool {
    action_template.is_some_and(|t| t.starts_with('/') || t.starts_with("~/"))
}

/// Whether `template` holds a `[controller]` token, in any case.
fn reads_controller(template: &str) -> bool {
    route_token()
        .captures_iter(template)
        .any(|token| token[1].eq_ignore_ascii_case("controller"))
}

/// `template` with its route tokens replaced, one leading `/` and no
/// trailing one.
fn replace_tokens(template: &str, controller: &str, action: &str, area: Option<&str>) -> String {
    let replaced = route_token().replace_all(template, |token: &regex::Captures<'_>| {
        match token[1].to_ascii_lowercase().as_str() {
            "controller" => controller.to_string(),
            "action" => action.to_string(),
            _ => area.map_or_else(|| token[0].to_string(), str::to_string),
        }
    });
    format!("/{}", trim_slashes(&replaced))
}

/// A controller's name as `[controller]` reads it from its class name:
/// without a `Controller` suffix, which ASP.NET Core matches in any case
/// (`OrdinalIgnoreCase`).
fn controller_name(class: &str) -> &str {
    const SUFFIX: &str = "Controller";
    match class.len().checked_sub(SUFFIX.len()) {
        Some(at)
            if at > 0 && class.is_char_boundary(at) && class[at..].eq_ignore_ascii_case(SUFFIX) =>
        {
            &class[..at]
        }
        _ => class,
    }
}

/// A controller's name as `[controller]` reads it: its own
/// `[ControllerName]`'s literal (Asp.Versioning's attribute, which sets
/// ASP.NET Core's `ControllerModel.ControllerName` and is not inherited:
/// a base's does not name a subclass), else its class name
/// ([`controller_name`]); `None` when its `[ControllerName]` names no
/// literal, or when the class is abstract or generic, which ASP.NET Core
/// makes no controller of (`ControllerFeatureProvider.IsController`): each
/// controller deriving from it serves its actions under its own name.
fn controller_of(class: &Class) -> Option<String> {
    step!(class.attributes.len());
    if class.is_abstract || class.generic {
        return None;
    }
    match class
        .attributes
        .iter()
        .find(|attribute| attribute.name == "ControllerName")
    {
        Some(attribute) => attribute.positional.first().cloned().flatten(),
        None => Some(controller_name(&class.name).to_string()),
    }
}

/// A controller's `[Area]`: its literal, `None` when it names none.
fn area_of(class: &Class) -> Option<String> {
    step!(class.attributes.len());
    class
        .attributes
        .iter()
        .find(|attribute| attribute.name == "Area")
        .and_then(|attribute| attribute.positional.first().cloned().flatten())
}

/// An action's name as `[action]` reads it from its method: without an
/// `Async` suffix.
fn action_name(method: &str) -> &str {
    match method.strip_suffix("Async") {
        Some(stem) if !stem.is_empty() => stem,
        _ => method,
    }
}

/// Whether `part` (a controller name, action or verb) fits in an inherited
/// route's qualified name, which puts a `:` between them and ends at a line
/// terminator: one holding either names no route, since post-extraction
/// could not read it back.
pub(crate) fn fits_inherited_name(part: &str) -> bool {
    !part.contains([':', '\n', '\r', '\u{2028}', '\u{2029}'])
}

/// The routes ASP.NET attribute routing gives the actions of a C# source
/// (upstream `aspnetAttributeRoutes`), `text` the source and its
/// comment-stripped text. A route of a controller that takes its template
/// from a base in another file is named with no area, as post-extraction
/// names it once that base is read, so the name its own file gives it is
/// the one post-extraction gives back when the base goes.
pub(crate) fn attribute_routes(text: &OffsetText<'_>) -> Vec<AspnetRoute> {
    step!(text.safe.len());
    if !routing_attribute().is_match(&text.safe) {
        return Vec::new();
    }
    let blanked = OffsetText::new(text.content, blank_directives(&text.safe));
    let scan = scan_declarations(&blanked);
    // Each class's controller name and `[Area]`, read once for all its
    // actions.
    let controllers: Vec<(Option<String>, Option<String>)> = scan
        .classes
        .iter()
        .map(|class| (controller_of(class), area_of(class)))
        .collect();
    let mut routes = Vec::new();
    for action in &scan.actions {
        // Its `[NonAction]` and `[ActionName]`.
        step!(1 + action.attributes.len());
        if action
            .attributes
            .iter()
            .any(|attribute| attribute.name == "NonAction")
        {
            continue;
        }
        let selectors = selectors_of(&action.attributes);
        if selectors.list.is_empty() {
            continue;
        }
        let (controller, class_area) = action.class.map_or((Some(""), None), |at| {
            (controllers[at].0.as_deref(), controllers[at].1.as_deref())
        });
        let action_name = action
            .attributes
            .iter()
            .find(|attribute| attribute.name == "ActionName")
            .and_then(|attribute| attribute.positional.first().cloned().flatten())
            .unwrap_or_else(|| action_name(&action.method).to_string());
        let (own, inherit_from) = action
            .class
            .map_or((None, None), |at| scan.templates_of(at));
        // A name its qualified name cannot hold names no route.
        if inherit_from.is_some()
            && (!fits_inherited_name(&action_name)
                || controller.is_some_and(|name| !fits_inherited_name(name)))
        {
            continue;
        }
        let area = if inherit_from.is_some() {
            None
        } else {
            class_area
        };
        for selector in &selectors.list {
            step!(1);
            let action_template = match &selector.template {
                Some(None) => continue,
                Some(Some(template)) => Some(template.clone()),
                None => None,
            };
            let absolute = is_absolute(action_template.as_deref());
            // A name that is no literal names no route that reads it, nor
            // one a base's template, read later, may join.
            if controller.is_none()
                && (action_template.as_deref().is_some_and(reads_controller)
                    || (inherit_from.is_some() && !absolute))
            {
                continue;
            }
            // The controller templates this selector joins, literals only
            // (one that is no literal gives no route): one when the
            // action's stands alone, as each gives the same route; under a
            // name that is no literal, those reading no `[controller]`;
            // `None` once when none applies.
            let joined: &[String] = match own {
                None => &[],
                Some(own) if absolute => &own.literal[..own.literal.len().min(1)],
                Some(own) if controller.is_none() => &own.without_controller,
                Some(own) => &own.literal,
            };
            let none = own.is_none().then_some(None);
            for controller_template in joined.iter().map(|t| Some(t.as_str())).chain(none) {
                step!(1);
                let template = route_template(controller_template, action_template.as_deref());
                // The rule the selector and templates above already pass
                // over: a name that is no literal names no route reading it.
                let may_read = reads_controller(&template) || (inherit_from.is_some() && !absolute);
                let Some(controller) = controller.or_else(|| (!may_read).then_some("")) else {
                    continue;
                };
                let path = replace_tokens(&template, controller, &action_name, area);
                for method in selectors.verbs(selector) {
                    step!(1);
                    if inherit_from.is_some() && !fits_inherited_name(method) {
                        continue;
                    }
                    routes.push(AspnetRoute {
                        method: method.clone(),
                        path: path.clone(),
                        line: selector.line,
                        length: selector.length,
                        handler: action.method.clone(),
                        inherit: inherit_from.map(|base| Inherit {
                            base: base.clone(),
                            controller: controller.to_string(),
                            action: action_name.clone(),
                            template: action_template.clone(),
                        }),
                    });
                }
            }
        }
    }
    routes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_paths_join_trim_and_replace_tokens() {
        let path =
            |ct: Option<&str>, at: Option<&str>| route_path(ct, at, "Users", "List", Some("Admin"));
        assert_eq!(path(None, None), "/");
        assert_eq!(path(Some("/api//"), Some("x//")), "/api/x");
        assert_eq!(path(Some("api"), Some("//x/")), "/x");
        assert_eq!(path(Some("~/api"), Some("x")), "/api/x");
        assert_eq!(path(Some("api"), Some("/x")), "/x");
        assert_eq!(path(Some("api"), Some("~/x")), "/x");
        // `~` without a slash is part of the template.
        assert_eq!(path(Some("api"), Some("~x")), "/api/~x");
        assert_eq!(
            path(Some("[Area]/[CONTROLLER]"), Some("[action]/[other]")),
            "/Admin/Users/List/[other]"
        );
        assert_eq!(
            route_path(Some("[area]/[controller]"), None, "Users", "List", None),
            "/[area]/Users"
        );
    }

    /// The method's `(` is the window's last code unit at 599 past the
    /// `]`, out of it at 600.
    #[test]
    fn a_method_head_ends_within_600_code_units_of_its_attributes() {
        let routes_at = |spaces: usize| {
            let src = format!(
                "[HttpGet]\n{}public IActionResult X() => Ok();\n",
                " ".repeat(spaces)
            );
            attribute_routes(&OffsetText::csharp(&src)).len()
        };
        assert_eq!(routes_at(576), 1);
        assert_eq!(routes_at(577), 0);
    }

    #[test]
    fn names_drop_their_suffixes_only_after_a_stem() {
        assert_eq!(controller_name("UsersController"), "Users");
        assert_eq!(controller_name("Controller"), "Controller");
        assert_eq!(action_name("ListAsync"), "List");
        assert_eq!(action_name("Async"), "Async");
    }

    #[test]
    fn literals_end_where_csharp_ends_them() {
        let end = |s: &str| literal_end(s.as_bytes(), 0);
        assert_eq!(end("\"a\\\"b\" x"), 6);
        assert_eq!(end("@\"a\"\"b\" x"), 7);
        assert_eq!(end("$@\"a\" x"), 5);
        assert_eq!(end("\"\"\"a\"\"b\"\"\" x"), 10);
        assert_eq!(end("\"\"\"\"a\"\"\" x\"\"\"\" y"), 14);
        assert_eq!(end("\"open\nnext"), 5);
        assert_eq!(end("'x' y"), 3);
        assert_eq!(end("'\\'' y"), 4);
        assert_eq!(end("'\\U0001F600' y"), 12);
        // A quote closed past C#'s longest char literal opens none.
        assert_eq!(end("'abcdefghijklmnopq' y"), 1);
        assert_eq!(end("'open\n'"), 1);
        assert_eq!(end("x"), 0);
        assert_eq!(end("@x"), 0);
    }

    /// The most steps ([`step!`]) reading a source may take for each of its
    /// bytes and of the routes it gives.
    const STEPS_PER_UNIT: usize = 16;

    /// The steps reading `src` takes and the routes it gives.
    fn steps_and_routes(src: &str) -> (usize, Vec<AspnetRoute>) {
        STEPS.with(|steps| steps.set(0));
        let routes = attribute_routes(&OffsetText::csharp(src));
        (STEPS.with(std::cell::Cell::get), routes)
    }

    /// Asserts that reading `shape(n)` and `shape(2 * n)` takes at least
    /// one step and at most [`STEPS_PER_UNIT`] for each byte and route, and
    /// that the steps grow as the bytes and routes do (a quarter more for
    /// what does not grow with `n`); counted steps that are quadratic grow
    /// about four times over, and a read that counts nothing is not seen
    /// ([`step!`]). `check` reads each size's routes.
    fn assert_linear(
        what: &str,
        n: usize,
        shape: impl Fn(usize) -> String,
        check: impl Fn(usize, &[AspnetRoute]),
    ) {
        let measure = |size: usize| {
            let src = shape(size);
            let (steps, routes) = steps_and_routes(&src);
            check(size, &routes);
            let units = src.len() + routes.len();
            assert!(
                (units..=STEPS_PER_UNIT * units).contains(&steps),
                "{what} at {size}: {steps} steps for {units} bytes and routes"
            );
            (steps as u128, units as u128)
        };
        let (small_steps, small_units) = measure(n);
        let (big_steps, big_units) = measure(2 * n);
        assert!(
            4 * big_steps * small_units <= 5 * small_steps * big_units,
            "{what}: {small_steps} steps for {small_units} bytes and routes, {big_steps} for {big_units}"
        );
    }

    /// The paths of `routes`.
    fn paths(routes: &[AspnetRoute]) -> Vec<&str> {
        routes.iter().map(|route| route.path.as_str()).collect()
    }

    /// The paths of `routes`, with their lines.
    fn lines_and_paths(routes: &[AspnetRoute]) -> Vec<(i64, &str)> {
        routes
            .iter()
            .map(|route| (route.line, route.path.as_str()))
            .collect()
    }

    /// A line of `'\` repeated: reading each quote to the line's end is
    /// quadratic in the line.
    #[test]
    fn a_line_of_unclosed_quotes_is_read_in_linear_time() {
        assert_linear(
            "unclosed quotes",
            2_000,
            |n| {
                format!(
                    "public class AController\n{{\n{};\n    [HttpGet(\"x\")]\n    public IActionResult X() => Ok();\n}}\n",
                    "'\\".repeat(n)
                )
            },
            |_, routes| assert_eq!(routes.len(), 1),
        );
    }

    /// One list of `3n` attributes, the route its last: counting each
    /// attribute's line from the list's start is quadratic in the list;
    /// counting on from the attribute before, linear.
    #[test]
    fn a_list_of_many_attributes_is_read_in_linear_time() {
        assert_linear(
            "attributes",
            1_000,
            |n| {
                let many = "A, ".repeat(n);
                format!(
                    "[Route(\"api\")]\npublic class AController\n{{\n    [{many}\n{many}\n{many}HttpGet(\"x\")]\n    public IActionResult X() => Ok();\n}}\n"
                )
            },
            // The route's line is its attribute's, two lines into the list.
            |_, routes| assert_eq!(lines_and_paths(routes), [(6, "/api/x")]),
        );
    }

    /// A run of `$` or `@` that opens no literal: reading the run again
    /// from each of its bytes is quadratic in it; passing it once, linear.
    /// The scan meets a run in a class body; an attribute list's read to
    /// its `]` and both of its splits meet one in an argument.
    #[test]
    fn a_run_of_literal_prefixes_is_read_in_linear_time() {
        for prefix in ["$", "@"] {
            assert_linear(
                &format!("{prefix} in a class body"),
                4_000,
                |n| {
                    format!(
                        "[Route(\"api\")]\npublic class AController\n{{\n    int x = 1 {};\n    [HttpGet(\"x\")]\n    public IActionResult X() => Ok();\n}}\n",
                        prefix.repeat(n)
                    )
                },
                |_, routes| assert_eq!(lines_and_paths(routes), [(5, "/api/x")]),
            );
            assert_linear(
                &format!("{prefix} in an argument"),
                4_000,
                |n| {
                    format!(
                        "[Route(\"api\")]\npublic class AController\n{{\n    [HttpGet(\"x\"), A({})]\n    public IActionResult X() => Ok();\n}}\n",
                        prefix.repeat(n)
                    )
                },
                |_, routes| assert_eq!(lines_and_paths(routes), [(4, "/api/x")]),
            );
        }
    }

    /// `n` classes derive from one with `n / 10` templates: each sharing
    /// the base's templates is linear; each copying them, quadratic.
    #[test]
    fn classes_deriving_from_one_with_many_templates_are_read_in_linear_time() {
        assert_linear(
            "fan-in",
            10_000,
            |n| {
                let templates: String = (0..n / 10)
                    .map(|at| format!("[Route(\"r{at}\")]\n"))
                    .collect();
                let classes: String = (0..n)
                    .map(|at| format!("public class D{at} : R {{ }}\n"))
                    .collect();
                format!(
                    "{templates}public class R : ControllerBase {{ }}\n{classes}[Route(\"own\")]\npublic class LastController : R\n{{\n    [HttpGet(\"x\")]\n    public IActionResult X() => Ok();\n}}\n"
                )
            },
            |_, routes| assert_eq!(paths(routes), ["/own/x"]),
        );
    }

    /// `n` verbs that name no template take the controller's: each looked
    /// for among the ones before is quadratic in them.
    #[test]
    fn many_verbs_with_no_template_are_read_in_linear_time() {
        let verbs = |n: usize| (0..n).map(|at| format!("\"V{at}\"")).collect::<Vec<_>>();
        let check = |n: usize, routes: &[AspnetRoute]| {
            assert_eq!(routes.len(), n);
            assert!(paths(routes).iter().all(|path| *path == "/api"));
        };
        assert_linear(
            "one attribute",
            5_000,
            |n| {
                format!(
                    "[Route(\"api\")]\npublic class AController\n{{\n    [AcceptVerbs({})]\n    public IActionResult X() => Ok();\n}}\n",
                    verbs(n).join(", ")
                )
            },
            check,
        );
        assert_linear(
            "an attribute each",
            5_000,
            |n| {
                let each: String = verbs(n)
                    .iter()
                    .map(|verb| format!("[AcceptVerbs({verb})]"))
                    .collect();
                format!(
                    "[Route(\"api\")]\npublic class AController\n{{\n    {each}\n    public IActionResult X() => Ok();\n}}\n"
                )
            },
            check,
        );
    }

    /// `n` actions of a controller with `2n / 3` templates that are no
    /// literal and one that is: each action reading every template is
    /// quadratic for `n` routes.
    #[test]
    fn templates_that_are_no_literal_are_passed_over_in_linear_time() {
        assert_linear(
            "templates",
            3_000,
            |n| {
                let templates: String = (0..2 * n / 3)
                    .map(|at| format!("[Route(R.T{at})]\n"))
                    .collect();
                let actions: String = (0..n)
                    .map(|at| format!("    [HttpGet]\n    public IActionResult A{at}() => Ok();\n"))
                    .collect();
                format!(
                    "{templates}[Route(\"api\")]\npublic class AController : ControllerBase\n{{\n{actions}}}\n"
                )
            },
            |n, routes| {
                assert_eq!(routes.len(), n);
                assert!(paths(routes).iter().all(|path| *path == "/api"));
            },
        );
    }

    /// `n` actions of a controller with `n` attributes: each action reading
    /// them for its controller's name and `[Area]` is quadratic.
    #[test]
    fn a_controllers_attributes_are_read_once_for_all_its_actions() {
        assert_linear(
            "class attributes",
            3_000,
            |n| {
                let attributes = "[Obsolete]\n".repeat(n);
                let actions: String = (0..n)
                    .map(|at| format!("    [HttpGet]\n    public IActionResult A{at}() => Ok();\n"))
                    .collect();
                format!(
                    "{attributes}[Area(\"Admin\")]\n[Route(\"[area]/[controller]\")]\npublic class AController : ControllerBase\n{{\n{actions}}}\n"
                )
            },
            |n, routes| {
                assert_eq!(routes.len(), n);
                assert!(paths(routes).iter().all(|path| *path == "/Admin/A"));
            },
        );
    }

    /// A controller name that is no literal with `n / 2` templates reading
    /// `[controller]` and one that reads none: each of `n` actions passing
    /// over the ones reading it is quadratic for `n` routes.
    #[test]
    fn templates_reading_a_controller_name_that_is_no_literal_are_passed_over_in_linear_time() {
        assert_linear(
            "templates reading the name",
            3_000,
            |n| {
                let templates: String = (0..n / 2)
                    .map(|at| format!("[Route(\"[controller]/r{at}\")]\n"))
                    .collect();
                let actions: String = (0..n)
                    .map(|at| format!("    [HttpGet]\n    public IActionResult A{at}() => Ok();\n"))
                    .collect();
                format!(
                    "[ControllerName(Names.A)]\n{templates}[Route(\"api\")]\npublic class AController : ControllerBase\n{{\n{actions}}}\n"
                )
            },
            |n, routes| {
                assert_eq!(routes.len(), n);
                assert!(paths(routes).iter().all(|path| *path == "/api"));
            },
        );
    }

    /// `n` actions whose templates read a controller name that is no
    /// literal, of a controller with `n / 2` templates: no route, and each
    /// action joining every template before dropping its route is
    /// quadratic.
    #[test]
    fn an_action_template_reading_a_controller_name_that_is_no_literal_joins_nothing() {
        assert_linear(
            "action templates reading the name",
            3_000,
            |n| {
                let templates: String = (0..n / 2)
                    .map(|at| format!("[Route(\"r{at}\")]\n"))
                    .collect();
                let actions: String = (0..n)
                    .map(|at| {
                        format!(
                            "    [HttpGet(\"[controller]/a{at}\")]\n    public IActionResult A{at}() => Ok();\n"
                        )
                    })
                    .collect();
                format!(
                    "[ControllerName(Names.A)]\n{templates}public class AController : ControllerBase\n{{\n{actions}}}\n"
                )
            },
            |_, routes| assert_eq!(routes.len(), 0),
        );
    }

    /// `n` actions whose templates stand alone, of a controller with `n / 2`
    /// templates: each route is the action's alone, so it is made once
    /// rather than once for each of the controller's templates.
    #[test]
    fn a_template_standing_alone_gives_its_route_once() {
        assert_linear(
            "standing alone",
            3_000,
            |n| {
                let templates: String = (0..n / 2)
                    .map(|at| format!("[Route(\"c{at}\")]\n"))
                    .collect();
                let actions: String = (0..n)
                    .map(|at| {
                        format!(
                            "    [HttpGet(\"/a{at}\")]\n    public IActionResult A{at}() => Ok();\n"
                        )
                    })
                    .collect();
                format!("{templates}public class AController : ControllerBase\n{{\n{actions}}}\n")
            },
            |n, routes| {
                assert_eq!(routes.len(), n);
                let expected: Vec<String> = (0..n).map(|at| format!("/a{at}")).collect();
                assert_eq!(paths(routes), expected);
            },
        );
    }

    /// `n` `[Route]`s and `n` template-less verbs on an action of a
    /// controller whose only template is no literal: no route, and each
    /// `[Route]` copying the verbs is quadratic.
    #[test]
    fn routes_and_verbs_that_give_no_route_are_read_in_linear_time() {
        assert_linear(
            "routes and verbs",
            2_000,
            |n| {
                let routes: String = (0..n).map(|at| format!("[Route(\"r{at}\")]")).collect();
                let verbs: String = (0..n)
                    .map(|at| format!("[AcceptVerbs(\"V{at}\")]"))
                    .collect();
                format!(
                    "[Route(R.T)]\npublic class AController : ControllerBase\n{{\n    {routes}{verbs}\n    public IActionResult X() => Ok();\n}}\n"
                )
            },
            |_, routes| assert_eq!(routes.len(), 0),
        );
    }

    /// A template that is no literal makes no selector: an action's
    /// selectors, each serving its template-less verbs, are only the ones
    /// that give routes, however many `[Route]`s name no literal.
    #[test]
    fn a_template_that_is_no_literal_makes_no_selector() {
        let routes: Vec<String> = (0..100).map(|at| format!("Route(R.T{at})")).collect();
        let verbs: Vec<String> = (0..100)
            .map(|at| format!("AcceptVerbs(\"V{at}\")"))
            .collect();
        let list = format!(
            "{}, {}, HttpPost(Routes.X), Route(\"x\")",
            routes.join(", "),
            verbs.join(", ")
        );
        let selectors = selectors_of(&parse_section(&list, 1, 1));
        let read: Vec<(usize, Option<Option<String>>)> = selectors
            .list
            .iter()
            .map(|selector| (selectors.verbs(selector).len(), selector.template.clone()))
            .collect();
        assert_eq!(read, [(100, Some(Some("x".to_string())))]);
    }

    #[test]
    fn preprocessor_lines_are_blanked_after_every_line_terminator() {
        let blanked = blank_directives("a\n  #if X\nb\r#region\u{2028}c\n\u{2029}\t#endif\n#");
        let spaces = |count: usize| " ".repeat(count);
        assert_eq!(
            blanked,
            format!(
                "a\n{}\nb\r{}\n\u{2029}{}\n ",
                spaces(7),
                spaces(11),
                spaces(7)
            )
        );
        assert_eq!(blank_directives("a # b\n"), "a # b\n");
    }

    #[test]
    fn string_values_are_plain_or_verbatim_literals() {
        assert_eq!(string_value(" \"a\\/b\" "), Some("a/b".to_string()));
        assert_eq!(string_value("@\"a\"\"b\""), Some("a\"b".to_string()));
        assert_eq!(string_value("\u{feff}\"x\""), Some("x".to_string()));
        assert_eq!(string_value("\u{85}\"x\""), None);
        assert_eq!(string_value("$\"x\""), None);
        assert_eq!(string_value("Routes.List"), None);
        assert_eq!(string_value("\"a\"b\""), None);
    }

    #[test]
    fn a_section_reads_targets_qualified_names_and_named_arguments() {
        let attributes = parse_section(
            "method: Microsoft.AspNetCore.Mvc.HttpGetAttribute(template: \"a\", Name = \"n\"),\n Route(\"b\", Order = 1), Obsolete",
            3,
            9,
        );
        let read: Vec<String> = attributes
            .into_iter()
            .map(|a| format!("{} {} {:?} {:?}", a.name, a.line, a.positional, a.named))
            .collect();
        assert_eq!(
            read,
            [
                r#"HttpGet 3 [] [("template", Some("a")), ("Name", Some("n"))]"#,
                r#"Route 4 [Some("b")] [("Order", None)]"#,
                "Obsolete 4 [] []",
            ]
        );
    }
}
