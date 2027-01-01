//! C++ data members read from a class's own lines, wherever the class is
//! declared (upstream #2533 `cppCallersMember`, `cppDataMemberIn`).
//!
//! A receiver the calling function does not declare is a data member of the
//! function's class: C++ looks a name up in the function, then in its class
//! and the classes it derives from, before anything outside. The class is
//! read wherever it is declared: rocksdb's `DBImpl` is declared in
//! `db_impl.h`, its methods defined in `db_impl_write.cc` and more
//! ([`cpp_callers_member`]). Data members are not indexed, so a class's own
//! lines are read ([`member_lines`]): those outside the functions and classes
//! nested in it, and outside parentheses, where a method the class declares
//! writes its parameters ([`data_member_in`]).
//!
//! Cost: a class declaration's own lines are read once a pass, in one sweep
//! of its span, the nested spans merged first; a member's type is then one
//! pass over those lines per name asked, kept for the pass by the
//! declaration and the name. A caller's member is kept by the caller and the
//! name; its walk visits each class of the hierarchy once, at most four bases
//! deep.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use codegraph_core::types::{Node, NodeKind};

use crate::cpp_receivers::{CppWrittenType, cpp_literals_blanked};
use crate::cpp_supertypes::CppNameSite;
use crate::cpp_type_aliases::{is_c_family, is_class_kind, template_parameters_around};
use crate::name_matcher::{Memo, memo_or};
use crate::source_facts::SourceFacts;
use crate::types::{RefView, ResolutionContext};

/// How many bases deep a member is looked for.
const MAX_BASE_DEPTH: u32 = 4;

/// One of a class declaration's own lines: its 0-based index, its code
/// (literals and block comments blanked, a `//` comment dropped), and how
/// many parentheses are open where it starts, counted from the declaration's
/// start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberLine {
    pub index: usize,
    pub code: String,
    pub depth: i64,
    /// The byte the declaration starts at on its first line, 0 on the others.
    pub from: usize,
    /// The line above, inside the declaration, when it is a type written
    /// alone (`std::vector<std::pair<A*, B>>` above `pairs_;`): its code and
    /// the parentheses open where it starts. A declaration whose name alone
    /// reads nothing is read with it (upstream `cppDataMemberIn`).
    pub above: Option<(String, i64, usize)>,
}

/// The kept answers of this module for one resolution pass.
#[derive(Default)]
pub(crate) struct CppMemberTables {
    /// [`member_lines`] by the declaration's id.
    lines: Memo<String, Arc<Vec<MemberLine>>>,
    /// [`data_member_in`] by the declaration's id and the member.
    members: Memo<(String, String), CallersMember>,
    /// [`cpp_callers_member`] by the caller's id and the name.
    callers: Memo<(String, String), CallersMember>,
    /// The include graph, for the declarations a caller's file includes.
    includers: Mutex<crate::cpp_includers::CppIncluders>,
}

impl std::fmt::Debug for CppMemberTables {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CppMemberTables").finish_non_exhaustive()
    }
}

/// What the data member lookup of a caller's class found for a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallersMember {
    /// The member's type, as written in its class.
    Found(CppWrittenType),
    /// The classes the caller may be in declare it with different types:
    /// which one is meant is not told.
    Ambiguous,
    /// No class around the caller declares it.
    None,
}

/// Whether `node` is a C or C++ function or method.
fn is_cpp_function_node(node: &Node) -> bool {
    matches!(node.kind, NodeKind::Method | NodeKind::Function) && is_c_family(node)
}

fn end_line(node: &Node) -> i64 {
    if node.end_line != 0 {
        node.end_line
    } else {
        node.start_line
    }
}

/// Is the C or C++ node `node`, in the file whose facts are `facts`, an
/// anonymous union or struct, with no name and no declarator, whose members
/// are those of the class it is declared in (upstream #2731
/// `isCppAnonymousMembers`)? C++ looks them up as that class's own:
/// protobuf's generated messages hold their fields in `union { Impl_ _impl_;
/// };`. Not one with a declarator, `union { … } u;`, whose members are `u`'s,
/// nor a specialization the index keeps as `<anonymous>`, whose head names
/// its template.
pub(crate) fn is_anonymous_members(node: &Node, facts: &SourceFacts) -> bool {
    if node.name != "<anonymous>" || !matches!(node.kind, NodeKind::Union | NodeKind::Struct) {
        return false;
    }
    let (Ok(first), Ok(last)) = (
        usize::try_from(node.start_line - 1),
        usize::try_from(end_line(node) - 1),
    ) else {
        return false;
    };
    if last >= facts.line_count() {
        return false;
    }
    let head = facts.line(first);
    let head = head
        .get(
            usize::try_from(node.start_column)
                .unwrap_or(0)
                .min(head.len())..,
        )
        .unwrap_or_default();
    static HEAD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static FOOT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let opens = HEAD.get_or_init(|| regex::Regex::new(r"^\s*(?:union|struct)\s*\{").expect("head"));
    let closes = FOOT.get_or_init(|| regex::Regex::new(r"\}\s*;\s*(?://.*)?$").expect("foot"));
    opens.is_match(head) && closes.is_match(facts.line(last))
}

/// The own lines of the C/C++ class declaration `declaration`, whose file's
/// facts are `facts` and nodes `in_file`, as [`data_member_in`] reads them:
/// every line of its span outside the functions and classes nested in it
/// (upstream #2533 `cppNestedSpans`), not an anonymous union's or struct's,
/// whose members are the class's own ([`is_anonymous_members`], #2731),
/// with the parentheses open where each
/// begins (`cppClassParenDepths`), counted over the text with its literals
/// and block comments blanked. A `// …` line has no code. The head, up to
/// the body's `{`, is none of them: upstream reads it too, as though
/// `class Iterator {` declared a member `Iterator`, which no call can reach,
/// and a sync would then take every file mentioning the class's name for one
/// of its members. Shared with the sync's member rows, which read a class's
/// lines by this one reading.
pub fn member_lines_in(
    declaration: &Node,
    facts: &SourceFacts,
    in_file: &[Arc<Node>],
) -> Vec<MemberLine> {
    let start = declaration.start_line.max(1);
    let end = end_line(declaration).min(facts.line_count() as i64);
    if start > end {
        return Vec::new();
    }
    crate::cpp_member_rows::count_steps(in_file.len());
    let mut nested: Vec<(i64, i64)> = in_file
        .iter()
        .filter(|node| {
            node.id != declaration.id
                && node.start_line >= declaration.start_line
                && end_line(node) <= end
                && (is_cpp_function_node(node)
                    || (is_class_kind(node.kind) && !is_anonymous_members(node, facts)))
        })
        .map(|node| (node.start_line, end_line(node)))
        .collect();
    nested.sort_unstable();
    let non_code = facts.cpp_non_code();
    let mut lines = Vec::new();
    let mut depth = 0i64;
    let mut next_nested = 0usize;
    let mut covered_to = i64::MIN;
    // The line above's code, the parentheses open where it starts and the
    // byte the declaration starts at on it.
    let mut previous: Option<(String, i64, usize)> = None;
    // The parentheses open in the head, while it lasts.
    let mut head = Some(0i64);
    for line in start..=end {
        let index = usize::try_from(line - 1).unwrap_or(0);
        crate::cpp_member_rows::count_steps(1 + facts.line(index).len());
        let mut blanked = cpp_literals_blanked(facts.line(index), index, &non_code);
        let mut from = if line == declaration.start_line {
            usize::try_from(declaration.start_column)
                .unwrap_or(0)
                .min(blanked.len())
        } else {
            0
        };
        if let Some(open) = head.as_mut() {
            let bytes = blanked.as_bytes();
            let mut body = None;
            let mut at = from;
            while at < bytes.len() {
                match bytes[at] {
                    b'/' if bytes.get(at + 1) == Some(&b'/') => break,
                    b'(' => *open += 1,
                    b')' => *open -= 1,
                    b'{' if *open <= 0 => {
                        body = Some(at + 1);
                        break;
                    }
                    _ => {}
                }
                at += 1;
            }
            let Some(body) = body else {
                continue;
            };
            head = None;
            // (Blanked in place, so the line keeps its columns.)
            blanked = std::borrow::Cow::Owned(format!("{}{}", " ".repeat(body), &blanked[body..]));
            from = body;
        }
        let line_depth = depth;
        // The parentheses open past this line, a `//` comment ending it.
        let bytes = blanked.as_bytes();
        let mut at = from;
        while at < bytes.len() {
            match bytes[at] {
                b'/' if bytes.get(at + 1) == Some(&b'/') => break,
                b'(' => depth += 1,
                b')' if depth > 0 => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        let code = crate::name_matcher::cpp_code_of(&blanked);
        let above = previous
            .take()
            .filter(|(code, _, _)| crate::name_matcher::is_cpp_type_line(code));
        previous = Some((code.clone().unwrap_or_default(), line_depth, from));
        while next_nested < nested.len() && nested[next_nested].0 <= line {
            covered_to = covered_to.max(nested[next_nested].1);
            next_nested += 1;
        }
        if line <= covered_to {
            continue;
        }
        let Some(code) = code else {
            continue;
        };
        lines.push(MemberLine {
            index,
            code,
            depth: line_depth,
            from,
            above,
        });
    }
    lines
}

/// [`member_lines_in`] of `declaration`, kept for the pass.
pub(crate) fn member_lines(
    declaration: &Node,
    context: &dyn ResolutionContext,
) -> Arc<Vec<MemberLine>> {
    let tables = context.name_matcher_tables();
    memo_or(&tables.cpp_members().lines, declaration.id.clone(), || {
        let Some(facts) = context.source_facts(&declaration.file_path) else {
            return Arc::new(Vec::new());
        };
        Arc::new(member_lines_in(
            declaration,
            &facts,
            &context.get_nodes_in_file_shared(&declaration.file_path),
        ))
    })
}

/// The type the C++ class declaration `declaration` declares its data
/// member `name` with, as written, in the class's scope (upstream #2533
/// `cppDataMemberIn`): `std::vector<SubcompactionState>` for rocksdb's
/// `CompactionState::sub_compact_states`. Read from the declaration's own
/// lines ([`member_lines`]): a declarator inside parentheses is a parameter
/// of a method the class declares, which has no node of its own (rocksdb's
/// `DB` declares `CreateColumnFamilies(const
/// std::vector<ColumnFamilyDescriptor>& column_families, …)`), and a name an
/// argument list follows is a method. [`CallersMember::None`] when none of
/// them declares it (a base class may). C++ lets a class declare a data
/// member once, so a name its lines declare twice is declared in the
/// branches of an `#if`, of which a build reads one, and which one the
/// index does not tell: [`CallersMember::Ambiguous`] when their types
/// differ, the first one when they agree. Upstream takes the first, which
/// in `#if defined(OPT) … #else … #endif` is the build that sets a switch
/// rather than the default one (KEEP-RUST). Kept for the pass.
pub(crate) fn data_member_in(
    declaration: &Node,
    name: &str,
    context: &dyn ResolutionContext,
) -> CallersMember {
    if !is_c_family(declaration) || !is_class_kind(declaration.kind) {
        return CallersMember::None;
    }
    let tables = context.name_matcher_tables();
    memo_or(
        &tables.cpp_members().members,
        (declaration.id.clone(), name.to_string()),
        || read_data_member(declaration, name, context),
    )
}

fn read_data_member(
    declaration: &Node,
    name: &str,
    context: &dyn ResolutionContext,
) -> CallersMember {
    use crate::name_matcher::{
        declarator_terminator_ok, may_declare_cpp_receiver, normalize_cpp_type_name, regex_escape,
        writes_word,
    };
    let lines = member_lines(declaration, context);
    let escaped = regex_escape(name);
    let unicode: std::cell::OnceCell<Arc<regex::Regex>> = std::cell::OnceCell::new();
    let ascii: std::cell::OnceCell<Arc<regex::Regex>> = std::cell::OnceCell::new();
    // `(type, match start)` of a declaration of `name` the code `code`
    // reads, `None` when it reads none or only a method's.
    let declared_in = |code: &str| -> Option<(String, usize)> {
        if !may_declare_cpp_receiver(code, name) && !code.contains(',') {
            return None;
        }
        let pattern = if code.is_ascii() {
            ascii.get_or_init(|| crate::cpp_receivers::kept_declarator(&escaped, true, context))
        } else {
            unicode.get_or_init(|| crate::cpp_receivers::kept_declarator(&escaped, false, context))
        };
        match crate::name_matcher::cpp_declarator_match(pattern, code) {
            // A name an argument list follows is a method.
            Some((_, _, end))
                if declarator_terminator_ok(code, end)
                    && code[end..].trim_start().starts_with('(') =>
            {
                None
            }
            Some((declared, start, end)) if declarator_terminator_ok(code, end) => {
                Some((declared, start))
            }
            _ => crate::cpp_receivers::cpp_listed_declarator(code, name)
                .map(|declared| (declared, 0)),
        }
    };
    // The first declaration, and the type every one of them is read as.
    let mut first: Option<(CppWrittenType, String)> = None;
    for line in lines.iter() {
        if line.depth < 0 || !writes_word(&line.code, name) {
            continue;
        }
        // The line the declaration's code starts on: the one above, for a
        // type written there and nothing else.
        let mut code = std::borrow::Cow::Borrowed(line.code.as_str());
        let (mut depth, mut from) = (line.depth, line.from);
        let mut declared = declared_in(&code);
        if declared.is_none()
            && let Some((above, above_depth, above_from)) = &line.above
        {
            code = std::borrow::Cow::Owned(format!("{above} {}", line.code));
            depth = *above_depth;
            from = *above_from;
            declared = declared_in(&code);
        }
        let Some((declared, start)) = declared else {
            continue;
        };
        // A declarator inside parentheses is a method's parameter.
        for byte in code.as_bytes()[from.min(start)..start].iter() {
            match byte {
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
        }
        if depth > 0 {
            continue;
        }
        let Some(normalized) =
            normalize_cpp_type_name(&declared).filter(|normalized| normalized != "auto")
        else {
            continue;
        };
        match &first {
            Some((_, read)) if *read != normalized => return CallersMember::Ambiguous,
            Some(_) => {}
            None => {
                first = Some((
                    CppWrittenType {
                        via_macro: false,
                        text: declared,
                        site: CppNameSite {
                            scope: declaration.qualified_name.clone(),
                            file: declaration.file_path.clone(),
                            line: line.index as i64 + 1,
                            parameters: template_parameters_around(declaration, context),
                            self_id: None,
                        },
                    },
                    normalized,
                ));
            }
        }
    }
    first.map_or(CallersMember::None, |(found, _)| {
        CallersMember::Found(found)
    })
}

/// The methods the class line `line` declares by name, as C++ reads a
/// member declaration (`Engine* Make();`, `virtual Engine* Make() = 0;`,
/// `static Iter* Begin() const;`): each ASCII name outside parentheses that
/// an argument list follows, after a type (a name, `*`, `&` or a template's
/// `>`, not `->`), so not a call in an initializer (`int n_ = Count();`) nor
/// a macro written alone (`DISALLOW_COPY(Holder)`). A method defined in the
/// class is a node, whose lines are none of the class's. Linear in the line.
pub fn methods_declared_on(line: &MemberLine) -> Vec<&str> {
    let bytes = line.code.as_bytes();
    let mut out: Vec<&str> = Vec::new();
    let mut depth = line.depth;
    // The last byte before `at` that is no white space, outside a name.
    let mut before: Option<usize> = None;
    let mut at = line.from.min(bytes.len());
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'_' || byte.is_ascii_alphabetic() {
            let start = at;
            while at < bytes.len() && (bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
                at += 1;
            }
            let mut next = at;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            let after_type = before.is_some_and(|at| {
                let byte = bytes[at];
                byte == b'_'
                    || byte.is_ascii_alphanumeric()
                    || byte == b'*'
                    || byte == b'&'
                    || (byte == b'>' && (at == 0 || bytes[at - 1] != b'-'))
            });
            if depth <= 0 && after_type && bytes.get(next) == Some(&b'(') {
                let name = &line.code[start..at];
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            before = Some(at - 1);
            continue;
        }
        if byte.is_ascii_digit() {
            // (A number is no name; its digits are read past.)
            while at < bytes.len() && (bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
                at += 1;
            }
            before = Some(at - 1);
            continue;
        }
        match byte {
            b'/' if bytes.get(at + 1) == Some(&b'/') => break,
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if !byte.is_ascii_whitespace() {
            before = Some(at);
        }
        at += 1;
    }
    out
}

/// Whether the C++ class `class`, in one of its declarations' own lines, or
/// a class it derives from through their base edges, four bases deep,
/// declares a method `name` ([`methods_declared_on`]): C++ finds it before
/// any function of that name around the class, whether or not the index
/// holds a node of it.
pub(crate) fn cpp_class_declares_method(
    class: &str,
    name: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let mut seen = HashSet::new();
    let mut queue = vec![(class.to_string(), 0u32)];
    while let Some((qualified, depth)) = queue.pop() {
        if !seen.insert(qualified.clone()) {
            continue;
        }
        for declaration in class_declarations(&qualified, context) {
            if member_lines(&declaration, context).iter().any(|line| {
                crate::name_matcher::writes_word(&line.code, name)
                    && methods_declared_on(line).contains(&name)
            }) {
                return true;
            }
            if depth < MAX_BASE_DEPTH && context.reads_supertype_nodes() {
                for base in context.get_supertype_nodes(&declaration.id) {
                    if is_class_kind(base.kind) {
                        queue.push((base.qualified_name.clone(), depth + 1));
                    }
                }
            }
        }
    }
    false
}

/// The C and C++ class, struct and union declarations of `qualified`.
pub(crate) fn class_declarations(
    qualified: &str,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let mut found: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(qualified)
        .into_iter()
        .filter(|node| is_class_kind(node.kind) && is_c_family(node))
        .collect();
    found.sort_by(|a, b| {
        (&a.file_path, a.start_line, a.start_column, &a.id).cmp(&(
            &b.file_path,
            b.start_line,
            b.start_column,
            &b.id,
        ))
    });
    found
}

fn holds(outer: &Node, inner: &Node) -> bool {
    outer.file_path == inner.file_path
        && outer.start_line <= inner.start_line
        && end_line(outer) >= end_line(inner)
}

/// The declarations of the class `qualified` a caller's name lookup reads
/// (upstream #2533 `cppScopeDeclarations`): several classes can share a
/// qualified name, another translation unit's local fixture or helper, so
/// only the declaration holding the code, else those in the caller's file,
/// else those its file includes, else all of them.
fn scope_declarations(
    qualified: &str,
    caller: &Node,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let declarations = class_declarations(qualified, context);
    let holding: Vec<Arc<Node>> = declarations
        .iter()
        .filter(|declaration| holds(declaration, caller))
        .cloned()
        .collect();
    if !holding.is_empty() {
        return holding;
    }
    let local: Vec<Arc<Node>> = declarations
        .iter()
        .filter(|declaration| declaration.file_path == caller.file_path)
        .cloned()
        .collect();
    if !local.is_empty() || declarations.len() < 2 {
        return if local.is_empty() {
            declarations
        } else {
            local
        };
    }
    let tables = context.name_matcher_tables();
    let mut includers = tables
        .cpp_members()
        .includers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let included: Vec<Arc<Node>> = declarations
        .iter()
        .filter(|declaration| {
            includers
                .includers(&declaration.file_path, context)
                .contains(&caller.file_path)
        })
        .cloned()
        .collect();
    if included.is_empty() {
        declarations
    } else {
        included
    }
}

/// The fixture class of a gtest `TEST_F(Fixture, Name)` or `TEST_P(Fixture,
/// Name)` body, which the index holds as a function named `TEST_F` (upstream
/// #2533 `cppTestFixture`): the body is a method of a class gtest derives
/// from `Fixture`. `None` for any other function, and for a fixture C++
/// lookup doesn't find.
pub(crate) fn cpp_test_fixture(
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    if caller.kind != NodeKind::Function || !matches!(caller.name.as_str(), "TEST_F" | "TEST_P") {
        return None;
    }
    let facts = context.source_facts(&caller.file_path)?;
    let first = usize::try_from(caller.start_line - 1).ok()?;
    if first >= facts.line_count() {
        return None;
    }
    let head = facts.join_lines(first, (first + 2).min(facts.line_count()), " ");
    static FIXTURE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let fixture = FIXTURE.get_or_init(|| {
        regex::Regex::new(
            r"\bTEST_[FP]\s*\(\s*((?:::\s*)?[A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*)\s*,",
        )
        .expect("test fixture")
    });
    let written: String = fixture
        .captures(&head)?
        .get(1)?
        .as_str()
        .split_whitespace()
        .collect();
    let site = CppNameSite {
        scope: crate::cpp_type_aliases::parent_scope(&caller.qualified_name).to_string(),
        file: caller.file_path.clone(),
        line: caller.start_line,
        parameters: Arc::default(),
        self_id: None,
    };
    match crate::cpp_receivers::class_written(&written, &site, reference, context) {
        crate::cpp_supertypes::CppWrittenClass::Found { node, exact: true }
            if is_class_kind(node.kind) =>
        {
            Some(node.qualified_name.clone())
        }
        _ => None,
    }
}

/// The owners the C++ class declaration `declaration`'s using-declarations
/// of `name` bring it in from (upstream `cppUsingDeclares`): `Base` of
/// `using Base<T>::mutex_;`, `T` of `using T::motor;`, read from the class's
/// own lines, each by its last name. Empty when the class writes none.
fn using_owners(declaration: &Node, name: &str, context: &dyn ResolutionContext) -> Vec<String> {
    member_lines(declaration, context)
        .iter()
        .filter_map(|line| {
            let code = line.code.trim();
            let rest = code.strip_prefix("using")?;
            let path = rest
                .trim()
                .strip_suffix(';')
                .map(str::trim)
                .filter(|path| !path.starts_with("namespace"))?;
            let path: String = path.split_whitespace().collect();
            let (qualifier, member) = path.rsplit_once("::")?;
            (member == name).then(|| {
                crate::name_matcher::cpp_last_segment(
                    &crate::cpp_type_aliases::strip_template_arguments(qualifier),
                )
                .to_string()
            })
        })
        .collect()
}

/// Whether `base`, a base of the C++ class declaration `declaration`,
/// depends on the template parameters of `declaration` or a class around it
/// (upstream #2533 `isCppDependentBase`): `template <class T> class Foo :
/// public Base<T>`. A bare name is not looked up in such a base.
fn is_dependent_base(declaration: &Node, base: &Node, context: &dyn ResolutionContext) -> bool {
    let parameters = template_parameters_around(declaration, context);
    if parameters.is_empty() {
        return false;
    }
    let specifiers = crate::cpp_receivers::cpp_base_specifiers(declaration, context);
    let Some(specifier) = specifiers.iter().find(|specifier| {
        crate::name_matcher::cpp_last_segment(
            crate::cpp_type_aliases::strip_template_arguments(specifier).trim(),
        ) == base.name
    }) else {
        return false;
    };
    crate::cpp_chains::words_of(specifier).any(|word| parameters.contains(word))
}

/// The data member `name` of a class, in one of its declarations
/// `declarations` or else in a class it derives from through their base
/// edges (upstream #2533 `cppInheritedDataMember`), not through a base that
/// depends on the class's template parameters unless the class brings the
/// name in with a using-declaration (#2628). A class whose own lines write a
/// using-declaration of the name reads it from the bases that declaration
/// names alone, a dependent one too, and none when it names no base the
/// index holds ([`CallersMember::Ambiguous`]); otherwise from every base the
/// lookup reads, and found through two of them the name is ambiguous in
/// C++, whatever its types, a base two of them share included (no virtual
/// base is told apart): [`CallersMember::Ambiguous`], whatever order the
/// bases are written in. Declarations that disagree on the member's type
/// make it [`CallersMember::Ambiguous`] too, whether they declare it
/// themselves or inherit it: each declaration's bases are walked on their
/// own, each base on its own path (`seen`, the classes on the way to it,
/// with it), and the members found through them must agree. Upstream takes the first declaration's
/// (`cppInheritedDataMember`), which the order of the files decides when the
/// caller's file includes none of them, and the first base's (KEEP-RUST).
pub(crate) fn inherited_data_member(
    declarations: &[Arc<Node>],
    name: &str,
    context: &dyn ResolutionContext,
    depth: u32,
    seen: &HashSet<String>,
) -> CallersMember {
    let mut own: Option<CppWrittenType> = None;
    for declaration in declarations {
        match data_member_in(declaration, name, context) {
            CallersMember::Found(member) => match &own {
                Some(found) if found.text != member.text => return CallersMember::Ambiguous,
                Some(_) => {}
                None => own = Some(member),
            },
            CallersMember::Ambiguous => return CallersMember::Ambiguous,
            CallersMember::None => {}
        }
    }
    if let Some(found) = own {
        return CallersMember::Found(found);
    }
    if depth >= MAX_BASE_DEPTH || !context.reads_supertype_nodes() {
        return CallersMember::None;
    }
    let mut inherited: Option<CppWrittenType> = None;
    for declaration in declarations {
        let owners = using_owners(declaration, name, context);
        let parameters = if owners.is_empty() {
            Default::default()
        } else {
            template_parameters_around(declaration, context)
        };
        let mut found = CallersMember::None;
        let mut named_a_base = false;
        let mut direct: HashSet<String> = HashSet::new();
        for base in context.get_supertype_nodes(&declaration.id) {
            if !is_class_kind(base.kind)
                || seen.contains(&base.qualified_name)
                || !direct.insert(base.qualified_name.clone())
            {
                continue;
            }
            if owners.is_empty() {
                if is_dependent_base(declaration, &base, context) {
                    continue;
                }
            } else if owners
                .iter()
                .any(|owner| *owner == base.name || parameters.contains(owner))
            {
                named_a_base = true;
            } else {
                continue;
            }
            // The path to this base alone: a base another base derives from
            // too is found again through it.
            let mut path = seen.clone();
            path.insert(base.qualified_name.clone());
            match inherited_data_member(&[Arc::clone(&base)], name, context, depth + 1, &path) {
                CallersMember::None => {}
                CallersMember::Ambiguous => return CallersMember::Ambiguous,
                CallersMember::Found(member) => {
                    if matches!(found, CallersMember::Found(_)) {
                        return CallersMember::Ambiguous;
                    }
                    found = CallersMember::Found(member);
                }
            }
        }
        if !owners.is_empty() && !named_a_base {
            return CallersMember::Ambiguous;
        }
        match found {
            CallersMember::Found(member) => match &inherited {
                Some(first) if first.text != member.text => return CallersMember::Ambiguous,
                Some(_) => {}
                None => inherited = Some(member),
            },
            CallersMember::Ambiguous => return CallersMember::Ambiguous,
            CallersMember::None => {}
        }
    }
    inherited.map_or(CallersMember::None, CallersMember::Found)
}

/// The type a data member `name` of the C++ class the calling function
/// `caller` belongs to has, as written in the class (upstream #2533
/// `cppCallersMember`): its own, else one of a class it derives from. The
/// class is read wherever it is declared; a gtest `TEST_F` body is a method
/// of a class derived from its fixture. Kept for the pass.
pub(crate) fn cpp_callers_member(
    name: &str,
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CallersMember {
    let tables = context.name_matcher_tables();
    memo_or(
        &tables.cpp_members().callers,
        (caller.id.clone(), name.to_string()),
        || {
            let owner = crate::cpp_receivers::cpp_member_owner(caller, context)
                .or_else(|| cpp_test_fixture(caller, reference, context));
            let Some(owner) = owner else {
                return CallersMember::None;
            };
            let declarations = scope_declarations(&owner, caller, context);
            let seen = HashSet::from([owner]);
            inherited_data_member(&declarations, name, context, 0, &seen)
        },
    )
}

/// How many lines a member chain is read over.
const CHAIN_LINES: usize = 4;

/// The member chain the C++ call `reference` is made on, with whether the
/// operator after it is `->`: `options.cf_paths` and `.` for
/// `options.cf_paths.emplace_back(…)`, `props->rep.db_id` for
/// `props->rep.db_id.size()` (upstream #2626 `cppMemberChainReceiver`).
/// This port's extractor records such a call by its last member and the
/// method (`db_id.size`, KNOWN_DIFFS "Nested receivers"), so the chain is
/// read where the call is written, from its column, over at most
/// [`CHAIN_LINES`] lines of code: `this` or a name, then `.` or `->` and a
/// name, at least twice, the last of them the recorded member, then the
/// method with an argument list after it. `None` for any other call, a
/// receiver of one name among them.
pub(crate) fn cpp_member_chain_receiver(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<(String, bool)> {
    let (member, method) = reference.reference_name.rsplit_once('.')?;
    if !is_ascii_name(member) || !is_ascii_name(method) {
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
        let blanked = cpp_literals_blanked(facts.line(index), index, &non_code);
        let code = crate::name_matcher::cpp_code_of(&blanked).unwrap_or_default();
        if index == first {
            let column = usize::try_from(reference.column).ok()?;
            text.push_str(code.get(column..)?);
        } else {
            text.push(' ');
            text.push_str(&code);
        }
    }
    member_chain_in(&text, member, method)
}

fn is_ascii_name(text: &str) -> bool {
    let bytes = text.as_bytes();
    !bytes.is_empty()
        && (bytes[0] == b'_' || bytes[0].is_ascii_alphabetic())
        && bytes
            .iter()
            .all(|&b| b == b'_' || b.is_ascii_alphanumeric())
}

/// [`cpp_member_chain_receiver`] of the code `text`, which the chain starts.
fn member_chain_in(text: &str, member: &str, method: &str) -> Option<(String, bool)> {
    let bytes = text.as_bytes();
    let skip = |mut at: usize| {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        at
    };
    let name_at = |at: usize| -> Option<usize> {
        let first = *bytes.get(at)?;
        if !(first == b'_' || first.is_ascii_alphabetic()) {
            return None;
        }
        let mut end = at + 1;
        while end < bytes.len() && (bytes[end] == b'_' || bytes[end].is_ascii_alphanumeric()) {
            end += 1;
        }
        Some(end)
    };
    let mut at = skip(0);
    let mut last = (at, name_at(at)?);
    at = last.1;
    let mut segments = 1usize;
    loop {
        let op_at = skip(at);
        let (arrow, op_end) = match bytes.get(op_at) {
            Some(b'.') => (false, op_at + 1),
            Some(b'-') if bytes.get(op_at + 1) == Some(&b'>') => (true, op_at + 2),
            _ => return None,
        };
        let mut next = skip(op_end);
        if bytes[next..].starts_with(b"template")
            && !bytes
                .get(next + 8)
                .is_some_and(|&b| b == b'_' || b.is_ascii_alphanumeric())
        {
            next = skip(next + 8);
        }
        let end = name_at(next)?;
        let name = &text[next..end];
        if name == method
            && segments >= 2
            && &text[last.0..last.1] == member
            && crate::cpp_chains::argument_list_follows(bytes, end)
        {
            return Some((text[..op_at].trim_end().to_string(), arrow));
        }
        last = (next, end);
        at = end;
        segments += 1;
    }
}

/// A C++ call on a data member reached through a member chain
/// ([`cpp_member_chain_receiver`]) calls a member of the class that member's
/// type names, looked up as C++ looks it up where the type is written
/// (upstream #2626, #2627 `matchCppMemberChainCall`). By the member's name
/// the call went to whichever class had a method of that name: rocksdb's
/// `thread->rnd.Next()` on a `Random rnd` reached `ArenaWrappedDBIter::Next`,
/// and `options.cf_paths.emplace_back(…)` on a `std::vector<DbPath>`
/// `autovector::emplace_back`. The operator is read where it is written, so
/// `.` calls a member of `std::vector<T>` itself, and `->` on a
/// `std::unique_ptr<T>` one of `T`.
///  - [`CppTypedCall::Call`]: the method of that class, or of a class it
///    derives from; of the class's own overloads, the one the call's
///    argument count fits, when one alone does.
///  - [`CppTypedCall::NoEdge`]: no project method is called: a library type,
///    one under a namespace the project declares nothing in, a template
///    parameter's type the calling function writes, or a class that surely
///    lacks the method.
///  - [`CppTypedCall::AsBefore`] for any other call, or a member whose type
///    can't be read or placed.
pub(crate) fn match_cpp_member_chain_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> crate::cpp_receivers::CppTypedCall {
    use crate::cpp_receivers::CppTypedCall;
    let Some((expression, arrow)) = cpp_member_chain_receiver(reference, context) else {
        return CppTypedCall::AsBefore;
    };
    let Some(object) =
        crate::cpp_receivers::cpp_member_object(&expression, arrow, reference, context, 0)
    else {
        return CppTypedCall::AsBefore;
    };
    if crate::cpp_type_aliases::is_cpp_pointer_type(&object.text) {
        return CppTypedCall::AsBefore;
    }
    if crate::name_matcher::is_cpp_library_type(&object.text, context) {
        return CppTypedCall::NoEdge;
    }
    let class =
        match crate::cpp_receivers::class_written(&object.text, &object.site, reference, context) {
            crate::cpp_supertypes::CppWrittenClass::NotFound => {
                return if crate::cpp_chains::is_cpp_outside_qualified_type(
                    &object.text,
                    &object.site,
                    context,
                ) {
                    CppTypedCall::NoEdge
                } else {
                    CppTypedCall::AsBefore
                };
            }
            // (A template parameter another template writes is what the call's
            // specialization makes it.)
            crate::cpp_supertypes::CppWrittenClass::NoClass => {
                let callers = context
                    .get_node_by_id_shared(&reference.from_node_id)
                    .is_some_and(|caller| caller.qualified_name == object.site.scope);
                return if crate::cpp_receivers::is_cpp_template_parameter_type(&object) && !callers
                {
                    CppTypedCall::AsBefore
                } else {
                    CppTypedCall::NoEdge
                };
            }
            crate::cpp_supertypes::CppWrittenClass::Found { node, exact: true }
                if is_class_kind(node.kind) =>
            {
                node
            }
            crate::cpp_supertypes::CppWrittenClass::Found { .. } => return CppTypedCall::AsBefore,
        };
    let method = reference
        .reference_name
        .rsplit_once('.')
        .map_or(reference.reference_name.as_str(), |(_, method)| method);
    if let Some(target) = chain_method(&class, method, reference, context) {
        return CppTypedCall::Call(crate::types::ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.9,
            crate::types::ResolvedBy::InstanceMethod,
        ));
    }
    if crate::cpp_receivers::cpp_lacks_method(&class, context) {
        CppTypedCall::NoEdge
    } else {
        CppTypedCall::AsBefore
    }
}

/// The method `name` of the C++ class `class` a member chain's call
/// reaches: of the class's own overloads, the one the call's argument count
/// fits when one alone does, else as
/// [`crate::cpp_receivers::cpp_method_of`] finds it (its own, else the
/// nearest one a class it derives from has).
fn chain_method(
    class: &Node,
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let mut own: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(&format!("{}::{name}", class.qualified_name))
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Method
                && crate::name_matcher::same_language_family(node.language, reference.language)
        })
        .collect();
    if own.len() > 1 {
        own.sort_by(|a, b| {
            (&a.file_path, a.start_line, &a.id).cmp(&(&b.file_path, b.start_line, &b.id))
        });
        if let Some(chosen) =
            crate::overloads::cpp_overload_by_arity(&own, name, reference, context)
        {
            return Some(chosen);
        }
    }
    crate::cpp_receivers::cpp_method_of(class, name, reference, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_chain_is_read_up_to_the_recorded_member() {
        assert_eq!(
            member_chain_in(
                "options.cf_paths.emplace_back(1);",
                "cf_paths",
                "emplace_back"
            ),
            Some(("options.cf_paths".to_string(), false))
        );
        assert_eq!(
            member_chain_in("props->rep.db_id.size();", "db_id", "size"),
            Some(("props->rep.db_id".to_string(), false))
        );
        assert_eq!(
            member_chain_in("state.engine->Run();", "engine", "Run"),
            Some(("state.engine".to_string(), true))
        );
        assert_eq!(
            member_chain_in("this->keys_.clear();", "keys_", "clear"),
            Some(("this->keys_".to_string(), false))
        );
        assert_eq!(
            member_chain_in("h.table.template Put<int>(1, 2);", "table", "Put"),
            Some(("h.table".to_string(), false))
        );
    }

    fn declared(code: &str, depth: i64) -> Vec<String> {
        let line = MemberLine {
            index: 0,
            code: code.to_string(),
            depth,
            from: 0,
            above: None,
        };
        methods_declared_on(&line)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn a_class_line_declares_the_methods_an_argument_list_follows_after_a_type() {
        assert_eq!(declared("  Engine* Make();", 0), ["Make"]);
        assert_eq!(declared("  virtual Engine* Make() = 0;", 0), ["Make"]);
        assert_eq!(declared("  static Iter* Begin() const;", 0), ["Begin"]);
        assert_eq!(
            declared("  std::unique_ptr<Engine> Make(int n);", 0),
            ["Make"]
        );
        assert_eq!(
            declared("  Engine& Get(); void Put(int v);", 0),
            ["Get", "Put"]
        );
        // A call in an initializer, a macro written alone and a parameter
        // list are none.
        assert!(declared("  int n_ = Count();", 0).is_empty());
        assert!(declared("  DISALLOW_COPY(Holder)", 0).is_empty());
        assert!(declared("  Engine* e_{Make()};", 0).is_empty());
        assert!(declared("  int x = p->Make();", 0).is_empty());
        assert!(declared("      Engine* Make(),", 1).is_empty());
        assert!(declared("  // Engine* Make();", 0).is_empty());
    }

    #[test]
    fn what_no_member_chain_is() {
        // One name is a receiver the extractor records whole.
        assert_eq!(member_chain_in("keys_.clear();", "keys_", "clear"), None);
        // A call inside the chain.
        assert_eq!(member_chain_in("a.b().c.m();", "c", "m"), None);
        // Another member than the recorded one before the method.
        assert_eq!(member_chain_in("a.b.m();", "x", "m"), None);
        // No argument list.
        assert_eq!(member_chain_in("a.b.m;", "b", "m"), None);
    }
}
