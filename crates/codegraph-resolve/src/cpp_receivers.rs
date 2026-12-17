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
//!    through its base edges ([`cpp_method_of`]).
//!
//! Cost: every reader here is linear in the text it is handed. The range-for
//! header is read once per line the receiver scan already visits, and the
//! body check walks the lines from the loop to the call at most once, which
//! the scan back from the call has already paid for. A class lookup and a
//! method walk are kept for the pass ([`CppReceiverTables`]), keyed by
//! everything they read; the walk visits each class of the hierarchy once,
//! at most four bases deep.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{Language, Node, NodeKind};
use regex::Regex;

use crate::cpp_supertypes::{CppNameSite, CppWrittenClass, cpp_class_written, usings_before};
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
    /// [`cpp_method_of`] by the class's qualified name, the method's name,
    /// the calling file and its language.
    methods: Memo<(String, String, String, Language), Option<Arc<Node>>>,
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
        Regex::new(
            r"([A-Za-z_][0-9A-Za-z_:]*(?:[\t\n\x0B\x0C\r ]*<[^;=(){}]+>)?(?:[\t\n\x0B\x0C\r ]*[*&]+)?)[\t\n\x0B\x0C\r ]*$",
        )
        .expect("declared type tail")
    });
    tail.captures(head)
        .and_then(|caps| caps.get(1))
        .map(|found| found.as_str().to_string())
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
///    or an alias of one, or a class that lacks the method (but a class
///    template's specialization may declare it, so not there).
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
    if template_parameters_around(&node, context).is_empty() {
        CppTypedCall::NoEdge
    } else {
        CppTypedCall::AsBefore
    }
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
