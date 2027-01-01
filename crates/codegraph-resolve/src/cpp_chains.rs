//! C++ `auto` locals typed by their initializers, and calls chained on
//! another call's result (upstream #2532 `cppAutoLocalType`,
//! `matchCppChainOnWrittenType`).
//!
//! An `auto` local has the type its initializer has as written where that is
//! declared ([`cpp_auto_local_type`]): a cast or a smart pointer written out,
//! `new`, `std::make_unique` or a construction of a class, or what a function
//! or a method is declared to return, read by
//! [`crate::cpp_receivers::cpp_expression_type`]. A call chained on another
//! call's result (`f->item()->Touch()`) is read where it is written
//! ([`cpp_call_chain_receiver`]): the extractor records it by the method's
//! name alone, where upstream's encodes `f.item().Touch`. Its method is the
//! one of the class C++ lookup finds for the inner call's written return type
//! ([`match_cpp_chain_call`]). A type from outside the project gives no
//! project method: a library type, or one under a namespace the project
//! declares no type in ([`is_cpp_outside_qualified_type`]).
//!
//! Cost: an `auto` local's type is worked out once a pass for its
//! declaration, each level of its initializer one scan back from where it is
//! written, at most [`crate::cpp_receivers`]' four levels deep; a local whose
//! initializer reads another local works that one out first, through at most
//! [`MAX_AUTO_HOPS`] locals in all, so an answer costs a bounded stack and a
//! bounded number of initializers read, and a chain of `n` locals reads at
//! most that many initializers for each. A local met again while it is being
//! worked out (`auto x = x->next();`) is unknown there, an answer that met
//! one is not kept, and neither is one the bound cut: a kept answer records
//! how many locals it read through, and is the same whichever call asked for
//! it first. A chained call's receiver is read from at most four lines of
//! its text, each byte once. The project's scope names are read once a pass
//! from the type nodes.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{Language, NodeKind};
use regex::Regex;

use crate::cpp_receivers::{
    CppTypedCall, CppWrittenType, cpp_expression_type, cpp_follow_written_aliases,
    cpp_lacks_method, cpp_method_of, cpp_pointee, cpp_std_held_type,
    is_cpp_template_parameter_type,
};
use crate::cpp_supertypes::{CppNameSite, CppWrittenClass};
use crate::cpp_type_aliases::{cpp_type_segments, is_class_kind};
use crate::name_matcher::{INHERITED_MEMO_LIMIT, is_cpp_library_type};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// A key of [`cpp_auto_local_type`]: the calling node, its file, the
/// declaration's 1-based line and the local's name (which tell where on the
/// line its initializer is written).
pub(crate) type AutoLocalKey = (String, String, i64, String);

/// A kept answer of [`cpp_auto_local_type`].
#[derive(Debug, Clone)]
pub(crate) enum AutoLocalAnswer {
    /// The type, and how many `auto` locals working it out read through,
    /// its own included (`auto x1 = x0;` over `auto x0 = Node();` reads
    /// two).
    Read {
        value: Option<CppWrittenType>,
        hops: usize,
    },
    /// Working it out reads through more locals than this: what a cut by
    /// [`MAX_AUTO_HOPS`] told.
    Longer(usize),
}

/// How many `auto` locals one answer reads through at most, the one asked
/// about included. Past that the answer is unknown: a chain of locals each
/// read through the one before (`auto x1 = x0;`, `auto x2 = x1->Next();`, …)
/// otherwise reads one more initializer, a deeper stack and more of each for
/// every local, which a few thousand of them in one function overflow. No
/// chain in the corpora runs past three. Upstream has no bound (KEEP-RUST).
pub(crate) const MAX_AUTO_HOPS: usize = 8;

/// One `auto` local this thread is working out the type of, and the most
/// locals one of those its initializer read reads through.
struct OpenLocal {
    key: AutoLocalKey,
    below: usize,
}

/// The `auto` locals this thread is working out the types of, how many
/// times a lookup met one of them, and how many times [`MAX_AUTO_HOPS`] cut
/// one short.
#[derive(Default)]
struct OpenLocals {
    open: Vec<OpenLocal>,
    met: usize,
    cut: usize,
}

thread_local! {
    static OPEN_LOCALS: RefCell<OpenLocals> = RefCell::new(OpenLocals::default());
}

/// The type of the initializer `init` of the `auto` local `name` declared on
/// the 1-based line `at.0`, its initializer written from the byte `at.1`,
/// as written where it is declared: what the local is
/// (upstream #2532 `cppAutoLocalType`). `auto iter =
/// std::unique_ptr<Iterator>(…)` is a `std::unique_ptr<Iterator>`, and `auto
/// it = txn->GetIterator(…)` the `Iterator*` that `Transaction::GetIterator`
/// is declared to return; the index keeps only a return type's last name,
/// which a namesake shares. `None` when the type can't be read reliably, or
/// depends on a template parameter (what a template returns may be what its
/// arguments make it: protobuf's `DownCastMessage<T>` returns a `const T&`
/// or a `std::shared_ptr<T>` by its argument). Worked out once a pass, with
/// its own depth budget, whatever lookup first asks for it.
pub(crate) fn cpp_auto_local_type(
    init: &str,
    (line, column): (i64, i64),
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    let key: AutoLocalKey = (
        reference.from_node_id.clone(),
        reference.file_path.clone(),
        line,
        name.to_string(),
    );
    let tables = context.name_matcher_tables();
    bounded_auto_local(key, &tables.cpp_receivers().auto_locals, || {
        let mut at = reference.clone();
        at.line = line;
        at.column = column;
        cpp_expression_type(init, &at, context, 0)
            .and_then(|written| cpp_follow_written_aliases(&written, &at, context))
            .filter(|followed| !is_cpp_template_dependent_type(followed, context))
    })
}

/// [`cpp_auto_local_type`]'s answer for `key`, worked out by `compute` or
/// kept in `memo`, through at most [`MAX_AUTO_HOPS`] locals counted from
/// the one this thread's lookup first asked about. A local that would be the
/// bound's next, or one known to read through more locals than the bound
/// leaves it, is unknown there, and so is every answer that met such a cut
/// on its way. What a cut tells is kept ([`AutoLocalAnswer::Longer`]), and
/// what a full reading tells, with how many locals it read through, so each
/// local is worked out at most once for each of the bound's depths, however
/// often an initializer is read again past one that gave nothing. An answer
/// depends only on how many locals it reads through, so it comes out the
/// same whichever local was asked about first.
pub(crate) fn bounded_auto_local(
    key: AutoLocalKey,
    memo: &crate::name_matcher::Memo<AutoLocalKey, AutoLocalAnswer>,
    compute: impl FnOnce() -> Option<CppWrittenType>,
) -> Option<CppWrittenType> {
    let hit = memo
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned();
    // (Unknown while it is worked out, so an initializer naming its own
    // local ends.)
    let before = OPEN_LOCALS.with(|open| {
        let mut open = open.borrow_mut();
        // The locals this one's answer may still read through.
        let left = MAX_AUTO_HOPS.saturating_sub(open.open.len());
        match hit {
            Some(AutoLocalAnswer::Read { value, hops }) => {
                if hops > left {
                    open.cut += 1;
                    return Err(None);
                }
                if let Some(parent) = open.open.last_mut() {
                    parent.below = parent.below.max(hops);
                }
                return Err(value);
            }
            Some(AutoLocalAnswer::Longer(than)) if than >= left => {
                open.cut += 1;
                return Err(None);
            }
            _ => {}
        }
        if open.open.iter().any(|local| local.key == key) {
            open.met += 1;
            return Err(None);
        }
        if left == 0 {
            open.cut += 1;
            return Err(None);
        }
        open.open.push(OpenLocal {
            key: key.clone(),
            below: 0,
        });
        Ok((open.met, open.cut, left))
    });
    let (met_before, cut_before, left) = match before {
        Ok(counts) => counts,
        Err(answer) => return answer,
    };
    let value = compute();
    let (met, cut, hops) = OPEN_LOCALS.with(|open| {
        let mut open = open.borrow_mut();
        let own = open.open.pop().map_or(0, |local| local.below);
        let hops = own + 1;
        let cut = open.cut > cut_before;
        if !cut && let Some(parent) = open.open.last_mut() {
            parent.below = parent.below.max(hops);
        }
        (open.met > met_before, cut, hops)
    });
    if met {
        return if cut { None } else { value };
    }
    let mut kept = memo
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if kept.len() >= INHERITED_MEMO_LIMIT {
        kept.clear();
    }
    if cut {
        // It reads through more locals than it had left.
        let than = match kept.get(&key) {
            Some(AutoLocalAnswer::Longer(than)) => (*than).max(left),
            _ => left,
        };
        kept.insert(key, AutoLocalAnswer::Longer(than));
        return None;
    }
    kept.insert(
        key,
        AutoLocalAnswer::Read {
            value: value.clone(),
            hops,
        },
    );
    value
}

/// Is the C++ type `written` a template parameter's where it is written
/// (`T*`, `const T&`), or a library template of one (`std::shared_ptr<T>`,
/// `std::vector<T>`), whose members are the parameter's (upstream #2532
/// `isCppTemplateDependentType`)? A class template of the project's is that
/// class whatever its arguments: `std::unique_ptr<ExternalTableReaderBase<Mode>>`
/// holds an `ExternalTableReaderBase`.
pub(crate) fn is_cpp_template_dependent_type(
    written: &CppWrittenType,
    context: &dyn ResolutionContext,
) -> bool {
    if written.site.parameters.is_empty() {
        return false;
    }
    if is_cpp_template_parameter_type(written) {
        return true;
    }
    if let Some(held) = cpp_std_held_type(&written.text) {
        return is_cpp_template_dependent_type(
            &CppWrittenType {
                via_macro: written.via_macro,
                text: held,
                site: written.site.clone(),
            },
            context,
        );
    }
    // (A trait of one, `std::conditional_t<kIsMutable, …>`, too: it names
    // another type; upstream #2533.)
    (is_cpp_library_type(&written.text, context)
        || cpp_type_segments(&written.text)
            .and_then(|segments| segments.into_iter().next())
            .is_some_and(|head| head == "std"))
        && words_of(&written.text).any(|word| written.site.parameters.contains(word))
}

/// Each `[A-Za-z_][A-Za-z0-9_]*` word of `text`, matched as a JS
/// `/[A-Za-z_]\w*/g` matches, with no left boundary (`x1F` of `0x1F`).
pub(crate) fn words_of(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            if bytes[at] == b'_' || bytes[at].is_ascii_alphabetic() {
                let start = at;
                while at < bytes.len() && (bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
                    at += 1;
                }
                return Some(&text[start..at]);
            }
            at += 1;
        }
        None
    })
}

/// What `new Foo(…)` constructs, as written: `Foo` (upstream #2532).
pub(crate) fn cpp_created_type(text: &str) -> Option<String> {
    static NEW: OnceLock<Regex> = OnceLock::new();
    let created = NEW.get_or_init(|| {
        Regex::new(r"(?s)^new\s+((?:::\s*)?[A-Za-z_][\w:]*(?:\s*<[^;{}()]*>)?)\s*(?:[({\[].*)?$")
            .expect("new expression")
    });
    Some(created.captures(text)?.get(1)?.as_str().trim().to_string())
}

/// The type a `static_cast<Foo*>` (or `dynamic_cast`, `const_cast`,
/// `reinterpret_cast`) callee casts to: `Foo*`.
pub(crate) fn cpp_cast_target(callee: &str) -> Option<String> {
    static CAST: OnceLock<Regex> = OnceLock::new();
    let cast = CAST.get_or_init(|| {
        Regex::new(r"(?s)^(?:static|dynamic|const|reinterpret)_cast\s*<(.+)>$").expect("cast")
    });
    Some(cast.captures(callee)?.get(1)?.as_str().trim().to_string())
}

/// The smart pointer a `std::make_unique<Foo>` or `std::make_shared<Foo>`
/// callee (or abseil's) makes: `std::unique_ptr<Foo>`.
pub(crate) fn cpp_made_holder(callee: &str) -> Option<String> {
    static MADE: OnceLock<Regex> = OnceLock::new();
    let made = MADE.get_or_init(|| {
        Regex::new(r"(?s)^(?:::\s*)?(?:std|absl)\s*::\s*make_(unique|shared)\s*<(.+)>$")
            .expect("make holder")
    });
    let found = made.captures(callee)?;
    Some(format!(
        "std::{}_ptr<{}>",
        found.get(1)?.as_str(),
        found.get(2)?.as_str().trim()
    ))
}

/// Is the C++ type `raw`, which nothing the file sees declares, written under
/// a namespace the project declares no type in, `absl::Status`,
/// `grpc::ServerContext`, so that it is from outside the project (upstream
/// #2532 `isCppOutsideQualifiedType`)? Not when that first name is a
/// template parameter, a namespace alias, or a namespace a macro opens around
/// the site. A lowercase name, and anything of `std`, is
/// [`is_cpp_library_type`]'s to tell.
pub(crate) fn is_cpp_outside_qualified_type(
    raw: &str,
    site: &CppNameSite,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(segments) = cpp_type_segments(raw) else {
        return false;
    };
    if segments.len() < 2 {
        return false;
    }
    let head = segments[0].as_str();
    let last = &segments[segments.len() - 1];
    if head == "std" || !last.starts_with(|c: char| c.is_ascii_uppercase()) {
        return false;
    }
    if site.parameters.contains(head) {
        return false;
    }
    let tables = context.cpp_namespace_tables();
    if tables.namespace_alias(head, context).is_some()
        || tables
            .frames(&site.file, context)
            .iter()
            .any(|frame| frame.path.iter().any(|name| name == head))
    {
        return false;
    }
    !cpp_project_scope_names(context).contains(head)
}

/// Every name in the qualified names of the types the project's C and C++
/// code declares (a namespace, `google`, `ROCKSDB_NAMESPACE`, a class,
/// whatever a qualifier may start with from some scope) and in the
/// namespaces its macros open (`fmt` for `FMT_BEGIN_NAMESPACE`), which no
/// qualified name shows (upstream #2532 `cppProjectScopeNames`). Not those
/// of functions: protobuf's conversion operators read as methods named
/// `google::protobuf::absl::Cord`. Read once a pass.
pub(crate) fn cpp_project_scope_names(context: &dyn ResolutionContext) -> Arc<HashSet<String>> {
    let tables = context.name_matcher_tables();
    tables
        .cpp_receivers()
        .scope_names
        .get_or_init(|| {
            let mut names: HashSet<String> = context
                .cpp_namespace_tables()
                .macro_namespace_heads(context)
                .into_iter()
                .collect();
            for kind in [
                NodeKind::Class,
                NodeKind::Struct,
                NodeKind::Union,
                NodeKind::Enum,
                NodeKind::TypeAlias,
            ] {
                for node in context.get_nodes_by_kind_shared(kind) {
                    if !matches!(node.language, Language::C | Language::Cpp) {
                        continue;
                    }
                    for segment in node.qualified_name.split("::") {
                        if !segment.is_empty() && !names.contains(segment) {
                            names.insert(segment.to_string());
                        }
                    }
                }
            }
            Arc::new(names)
        })
        .clone()
}

/// How many lines a chained call's receiver is read over.
const CHAIN_LINES: usize = 4;

/// Masked source from the call's column, up to four lines.
fn cpp_call_chain_text(reference: &RefView, context: &dyn ResolutionContext) -> Option<String> {
    let method = reference.reference_name.as_str();
    if !is_plain_name(method) {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let first = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    if first >= facts.line_count() {
        return None;
    }
    let non_code = facts.cpp_non_code();
    let mut text = String::new();
    for index in first..(first + CHAIN_LINES).min(facts.line_count()) {
        let blanked =
            crate::cpp_receivers::cpp_literals_blanked(facts.line(index), index, &non_code);
        let code = crate::name_matcher::cpp_code_of(&blanked).unwrap_or_default();
        if index == first {
            let column = usize::try_from(reference.column).ok()?;
            text.push_str(code.get(column..)?);
        } else {
            text.push(' ');
            text.push_str(&code);
        }
    }
    Some(text)
}

/// The receiver of the C++ call `reference`, which the extractor records by
/// the method's name alone, when that receiver is another call's result:
/// `f->item()` for `f->item()->Touch()` (upstream records it as
/// `f.item().Touch`, #645). Read from the call's column, where the chain
/// starts, over at most [`CHAIN_LINES`] lines of code: a name (`this`, a
/// qualified name, template arguments) and then calls, subscripts and member
/// accesses, until `.` or `->` and the method's name with an argument list
/// after it, past a call; with whether that operator is `->`. `None` for any
/// other receiver, and when the chain calls the method's name so more than
/// once.
/// An argument list extending beyond the text gives no known arity.
fn cpp_call_chain_receiver<'s>(
    text: &'s str,
    method: &str,
) -> Option<(&'s str, bool, Option<&'s str>)> {
    let bytes = text.as_bytes();
    let mut at = skip_space(bytes, 0);
    // The chain's start: a name, perhaps qualified, with template arguments.
    if bytes[at..].starts_with(b"::") {
        at = skip_space(bytes, at + 2);
    }
    at = past_name(bytes, at)?;
    let mut called = false;
    let mut found = None;
    let mut arguments = None;
    loop {
        let next = skip_space(bytes, at);
        match bytes.get(next) {
            Some(b'<') if !called => {
                at = past_angles(bytes, next)?;
            }
            Some(b':') if bytes.get(next + 1) == Some(&b':') && !called => {
                at = past_name(bytes, skip_space(bytes, next + 2))?;
            }
            Some(b'(') => {
                let terminal = found.is_some_and(|(_, open)| open == next);
                let Some(past) = past_brackets(bytes, next) else {
                    if terminal {
                        break;
                    }
                    return None;
                };
                if terminal {
                    arguments = Some(&text[next + 1..past - 1]);
                }
                at = past;
                called = true;
            }
            Some(b'[') => {
                at = past_brackets(bytes, next)?;
                called = false;
            }
            Some(b'.') | Some(b'-') => {
                let op_end = if bytes[next] == b'.' {
                    next + 1
                } else if bytes.get(next + 1) == Some(&b'>') {
                    next + 2
                } else {
                    break;
                };
                let mut name_at = skip_space(bytes, op_end);
                if bytes[name_at..].starts_with(b"template")
                    && !bytes
                        .get(name_at + 8)
                        .is_some_and(|&b| b == b'_' || b.is_ascii_alphanumeric())
                {
                    name_at = skip_space(bytes, name_at + 8);
                }
                let name_end = past_name(bytes, name_at)?;
                if called
                    && &text[name_at..name_end] == method
                    && let Some(open) = argument_list_open(bytes, name_end)
                {
                    if found.is_some() {
                        return None;
                    }
                    found = Some((next, open));
                }
                at = name_end;
                called = false;
            }
            _ => break,
        }
    }
    let (end, _) = found?;
    let inner = text[..end].trim();
    (!inner.is_empty()).then_some((inner, bytes[end] == b'-', arguments))
}

fn is_plain_name(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && (bytes[0] == b'_' || bytes[0].is_ascii_alphabetic())
        && bytes
            .iter()
            .all(|&b| b == b'_' || b.is_ascii_alphanumeric())
}

fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

/// Past the `[A-Za-z_][A-Za-z0-9_]*` name at `bytes[at]`.
fn past_name(bytes: &[u8], at: usize) -> Option<usize> {
    let first = *bytes.get(at)?;
    if !(first == b'_' || first.is_ascii_alphabetic()) {
        return None;
    }
    let mut end = at + 1;
    while end < bytes.len() && (bytes[end] == b'_' || bytes[end].is_ascii_alphanumeric()) {
        end += 1;
    }
    Some(end)
}

/// Past the bracket closing the `(` or `[` at `bytes[at]`, brackets of each
/// kind paired; `None` when the text ends first or one closes out of turn.
fn past_brackets(bytes: &[u8], at: usize) -> Option<usize> {
    let mut closers: Vec<u8> = Vec::new();
    for (index, &byte) in bytes.iter().enumerate().skip(at) {
        match byte {
            b'(' => closers.push(b')'),
            b'[' => closers.push(b']'),
            b'{' => closers.push(b'}'),
            b')' | b']' | b'}' => {
                if closers.pop() != Some(byte) {
                    return None;
                }
                if closers.is_empty() {
                    return Some(index + 1);
                }
            }
            b';' => return None,
            _ => {}
        }
    }
    None
}

/// Past the template argument list opening at `bytes[at]` (`<`), its `<`s
/// and `>`s paired outside parentheses; `None` when a `;`, `{` or `}` comes
/// first.
fn past_angles(bytes: &[u8], at: usize) -> Option<usize> {
    let (mut angles, mut parens) = (0usize, 0usize);
    for (index, &byte) in bytes.iter().enumerate().skip(at) {
        match byte {
            b'(' => parens += 1,
            b')' => parens = parens.checked_sub(1)?,
            _ if parens > 0 => {}
            b'<' => angles += 1,
            b'>' => {
                angles = angles.checked_sub(1)?;
                if angles == 0 {
                    return Some(index + 1);
                }
            }
            b';' | b'{' | b'}' => return None,
            _ => {}
        }
    }
    None
}

/// Does an argument list follow byte `at`, past white space and template
/// arguments (upstream `cppArgumentListFollows`)?
pub(crate) fn argument_list_follows(bytes: &[u8], at: usize) -> bool {
    argument_list_open(bytes, at).is_some()
}

fn argument_list_open(bytes: &[u8], at: usize) -> Option<usize> {
    let mut next = skip_space(bytes, at);
    if bytes.get(next) == Some(&b'<') {
        next = skip_space(bytes, past_angles(bytes, next)?);
    }
    (bytes.get(next) == Some(&b'(')).then_some(next)
}

/// A C++ call chained on another call's result (`f->item()->Touch()`,
/// [`cpp_call_chain_receiver`]) calls a member of the class C++ lookup finds
/// for the inner call's written return type, where that type is written
/// (upstream #2532 `matchCppChainOnWrittenType`). By the type's last name,
/// protobuf's `generator_factory_->NewEnumGenerator(…)->Generate(…)` in the
/// Java generator reached `csharp::EnumGenerator`, and a call on an
/// `absl::Status` reached `upb::Status`. The operator before the method is
/// read where it is written, as a member chain's is
/// ([`crate::cpp_receivers::cpp_member_object`]): `.` calls a member of the
/// type itself (`MakeEngine().reset()` on a `std::unique_ptr<Engine>` is
/// the library's `reset`), `->` one of what a pointer or a smart pointer
/// points at. Upstream's extractor writes `->` as `.`, so it reads both as
/// one (KEEP-RUST).
///  - [`CppTypedCall::Call`]: the method of that class or of a class it
///    derives from, at 0.85.
///  - [`CppTypedCall::NoEdge`]: the type is from outside the project, or a
///    class that surely lacks the method.
///  - [`CppTypedCall::AsBefore`]: the receiver is no call, or its type can't
///    be read or placed: a raw pointer's `.`, or a value's `->`, which calls
///    its class's `operator->`, not read here.
pub(crate) fn match_cpp_chain_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppTypedCall {
    let Some(text) = cpp_call_chain_text(reference, context) else {
        return CppTypedCall::AsBefore;
    };
    let Some((inner, arrow, arguments)) = cpp_call_chain_receiver(&text, &reference.reference_name)
    else {
        return CppTypedCall::AsBefore;
    };
    let Some(followed) = cpp_expression_type(inner, reference, context, 1)
        .and_then(|written| cpp_follow_written_aliases(&written, reference, context))
        .filter(|followed| !is_cpp_template_dependent_type(followed, context))
    else {
        return CppTypedCall::AsBefore;
    };
    let object = if arrow {
        // `->` on a pointer or a smart pointer reaches what it points at.
        match cpp_pointee(&followed) {
            Some(pointee) => pointee,
            None => return CppTypedCall::AsBefore,
        }
    } else if crate::cpp_type_aliases::is_cpp_pointer_type(&followed.text) {
        return CppTypedCall::AsBefore;
    } else {
        followed
    };
    if arguments.is_none() && !object.via_macro {
        return CppTypedCall::AsBefore;
    }
    typed_call_on(&object, arguments, reference, context)
}

/// The call `reference` makes on an object of the written type `object`:
/// its class's method, no edge for a type from outside the project or a
/// class that surely lacks the method, or nothing told.
fn typed_call_on(
    object: &CppWrittenType,
    arguments: Option<&str>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppTypedCall {
    if is_cpp_library_type(&object.text, context) {
        return CppTypedCall::NoEdge;
    }
    let class =
        match crate::cpp_receivers::class_written(&object.text, &object.site, reference, context) {
            CppWrittenClass::Found { node, exact: true } if is_class_kind(node.kind) => node,
            CppWrittenClass::NotFound
                if is_cpp_outside_qualified_type(&object.text, &object.site, context) =>
            {
                return CppTypedCall::NoEdge;
            }
            _ => return CppTypedCall::AsBefore,
        };
    let method = crate::name_matcher::cpp_last_segment(&reference.reference_name);
    let method = method.rsplit('.').next().unwrap_or(method);
    if let Some(mut target) = cpp_method_of(&class, method, reference, context) {
        // Method lookup is shared across call sites. Only an expansion's
        // return chain needs this additional, per-call overload check.
        if object.via_macro && crate::cpp_receivers::macro_method_head(&target).is_none() {
            let Some(chosen) =
                crate::overloads::cpp_macro_chain_overload(target, arguments, context)
            else {
                return CppTypedCall::NoEdge;
            };
            target = chosen;
        }
        if arguments.is_none() {
            // A truncated chain without an overload set used to fall back.
            return CppTypedCall::AsBefore;
        }
        return CppTypedCall::Call(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.85,
            ResolvedBy::InstanceMethod,
        ));
    }
    if cpp_lacks_method(&class, context) {
        CppTypedCall::NoEdge
    } else {
        CppTypedCall::AsBefore
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chain_receiver_is_the_call_before_the_method() {
        let read = |text: &str, method: &str| {
            cpp_call_chain_receiver(text, method).map(|(name, arrow, _)| (name.to_string(), arrow))
        };
        let inner = |text: &str, arrow: bool| Some((text.to_string(), arrow));
        assert_eq!(
            read("f->item()->Touch(1);", "Touch"),
            inner("f->item()", true)
        );
        assert_eq!(
            read(
                "factory->last_reader()\n  ->SetPinnedData(1);",
                "SetPinnedData"
            ),
            inner("factory->last_reader()", true)
        );
        assert_eq!(
            read("Arena::Create<Foo>(a)->Add();", "Add"),
            inner("Arena::Create<Foo>(a)", true)
        );
        assert_eq!(read("a.b(1).c(2).d();", "d"), inner("a.b(1).c(2)", false));
        assert_eq!(
            read("r->template Get<T>()->Run();", "Run"),
            inner("r->template Get<T>()", true)
        );
        assert_eq!(
            read("MakeEngine().reset();", "reset"),
            inner("MakeEngine()", false)
        );
    }

    #[test]
    fn what_no_chain_receiver_is() {
        // A member, not a call.
        assert_eq!(cpp_call_chain_receiver("o.x.Touch();", "Touch"), None);
        // The inner call itself.
        assert_eq!(cpp_call_chain_receiver("f->item()->Touch();", "item"), None);
        // A parenthesized object is no call.
        assert_eq!(cpp_call_chain_receiver("(*it)->Visit();", "Visit"), None);
        // Called twice on call results: which one the reference is, is not told.
        assert_eq!(
            cpp_call_chain_receiver("f->get()->get()->get();", "get"),
            None
        );
        // No argument list after the name.
        assert_eq!(cpp_call_chain_receiver("f->item()->Touch;", "Touch"), None);
    }

    #[test]
    fn written_types_of_constructions_and_casts() {
        assert_eq!(cpp_created_type("new Bucket()").as_deref(), Some("Bucket"));
        assert_eq!(
            cpp_created_type("new ns::Box<int>{1}").as_deref(),
            Some("ns::Box<int>")
        );
        assert_eq!(cpp_created_type("newer()"), None);
        assert_eq!(
            cpp_cast_target("static_cast<InstrumentedMutex*>").as_deref(),
            Some("InstrumentedMutex*")
        );
        assert_eq!(cpp_cast_target("my_cast<Foo*>"), None);
        assert_eq!(
            cpp_made_holder("std::make_unique<Widget>").as_deref(),
            Some("std::unique_ptr<Widget>")
        );
        assert_eq!(
            cpp_made_holder("absl::make_shared < Foo >").as_deref(),
            Some("std::shared_ptr<Foo>")
        );
        assert_eq!(cpp_made_holder("make_unique<Widget>"), None);
    }

    /// The locals `0..n` of a chain, each read through the one before it,
    /// the first typed: what asking about each of them gives, in `order`,
    /// with how many initializers that read.
    fn chain_answers(n: usize, order: &[usize]) -> (Vec<bool>, usize) {
        fn ask(
            at: usize,
            memo: &crate::name_matcher::Memo<AutoLocalKey, AutoLocalAnswer>,
            steps: &std::cell::Cell<usize>,
        ) -> Option<CppWrittenType> {
            let key = (
                "f".to_string(),
                "a.cc".to_string(),
                at as i64 + 1,
                format!("x{at}"),
            );
            bounded_auto_local(key, memo, || {
                steps.set(steps.get() + 1);
                if at == 0 {
                    Some(CppWrittenType {
                        via_macro: false,
                        text: "Node".to_string(),
                        site: CppNameSite {
                            scope: String::new(),
                            file: "a.cc".to_string(),
                            line: 1,
                            parameters: Arc::default(),
                            self_id: None,
                        },
                    })
                } else {
                    ask(at - 1, memo, steps)
                }
            })
        }
        let memo = crate::name_matcher::Memo::default();
        let steps = std::cell::Cell::new(0);
        let mut typed = vec![false; n];
        for &at in order {
            typed[at] = ask(at, &memo, &steps).is_some();
        }
        (typed, steps.get())
    }

    #[test]
    fn a_chain_of_auto_locals_is_read_through_eight_of_them_whatever_is_asked_first() {
        let forward: Vec<usize> = (0..40).collect();
        let backward: Vec<usize> = (0..40).rev().collect();
        let (ahead, _) = chain_answers(40, &forward);
        let (behind, _) = chain_answers(40, &backward);
        assert_eq!(ahead, behind);
        let expected: Vec<bool> = (0..40).map(|at| at < MAX_AUTO_HOPS).collect();
        assert_eq!(ahead, expected);
    }

    #[test]
    fn a_chain_of_auto_locals_is_read_in_proportion_to_its_length() {
        for backward in [false, true] {
            let steps = |n: usize| {
                let order: Vec<usize> = if backward {
                    (0..n).rev().collect()
                } else {
                    (0..n).collect()
                };
                chain_answers(n, &order).1
            };
            let (half, whole) = (steps(2000), steps(4000));
            assert!(
                whole * 2 <= half * 5,
                "2000 locals read in {half} steps, 4000 in {whole}"
            );
        }
    }

    /// [`chain_answers`] with each local's initializer read again, as a
    /// fallback does, up to four times past one that gives nothing.
    fn reread_chain_steps(n: usize) -> usize {
        fn ask(
            at: usize,
            memo: &crate::name_matcher::Memo<AutoLocalKey, AutoLocalAnswer>,
            steps: &std::cell::Cell<usize>,
        ) -> Option<CppWrittenType> {
            let key = (
                "f".to_string(),
                "a.cc".to_string(),
                at as i64 + 1,
                format!("x{at}"),
            );
            bounded_auto_local(key, memo, || {
                steps.set(steps.get() + 1);
                if at == 0 {
                    return Some(CppWrittenType {
                        via_macro: false,
                        text: "Node".to_string(),
                        site: CppNameSite {
                            scope: String::new(),
                            file: "a.cc".to_string(),
                            line: 1,
                            parameters: Arc::default(),
                            self_id: None,
                        },
                    });
                }
                (1..=4.min(at)).find_map(|back| ask(at - back, memo, steps))
            })
        }
        let memo = crate::name_matcher::Memo::default();
        let steps = std::cell::Cell::new(0);
        for at in (0..n).rev() {
            ask(at, &memo, &steps);
        }
        steps.get()
    }

    #[test]
    fn a_cut_chain_is_read_once_for_each_depth_however_its_initializers_are_read_again() {
        let (half, whole) = (reread_chain_steps(1000), reread_chain_steps(2000));
        // At most once for each of the bound's depths, and the one cut.
        assert!(
            whole <= (MAX_AUTO_HOPS + 1) * 2000 && whole * 2 <= half * 5,
            "1000 locals read in {half} steps, 2000 in {whole}"
        );
    }

    #[test]
    fn ascii_words_start_at_any_letter() {
        let words: Vec<&str> = words_of("std::map<int, T2> 0x1F _a").collect();
        assert_eq!(words, ["std", "map", "int", "T2", "x1F", "_a"]);
    }
}
