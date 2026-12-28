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
    members: Memo<(String, String), Option<CppWrittenType>>,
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

/// The own lines of the C/C++ class declaration `declaration`, whose file's
/// facts are `facts` and nodes `in_file`, as [`data_member_in`] reads them:
/// every line of its span outside the functions and classes nested in it
/// (upstream #2533 `cppNestedSpans`), with the parentheses open where each
/// begins (`cppClassParenDepths`), counted over the text with its literals
/// and block comments blanked. A `// …` line has no code. Shared with the
/// sync's member rows, which read a class's lines by this one reading.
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
    let mut nested: Vec<(i64, i64)> = in_file
        .iter()
        .filter(|node| {
            node.id != declaration.id
                && node.start_line >= declaration.start_line
                && end_line(node) <= end
                && (is_cpp_function_node(node) || is_class_kind(node.kind))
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
    for line in start..=end {
        let index = usize::try_from(line - 1).unwrap_or(0);
        let blanked = cpp_literals_blanked(facts.line(index), index, &non_code);
        let from = if line == declaration.start_line {
            usize::try_from(declaration.start_column)
                .unwrap_or(0)
                .min(blanked.len())
        } else {
            0
        };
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
/// lines ([`member_lines`]), the first one declaring it: a declarator inside
/// parentheses is a parameter of a method the class declares, which has no
/// node of its own (rocksdb's `DB` declares `CreateColumnFamilies(const
/// std::vector<ColumnFamilyDescriptor>& column_families, …)`), and a name an
/// argument list follows is a method. `None` when none of them declares it
/// (a base class may). Kept for the pass.
pub(crate) fn data_member_in(
    declaration: &Node,
    name: &str,
    context: &dyn ResolutionContext,
) -> Option<CppWrittenType> {
    if !is_c_family(declaration) || !is_class_kind(declaration.kind) {
        return None;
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
) -> Option<CppWrittenType> {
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
        if normalize_cpp_type_name(&declared).is_some_and(|normalized| normalized != "auto") {
            return Some(CppWrittenType {
                text: declared,
                site: CppNameSite {
                    scope: declaration.qualified_name.clone(),
                    file: declaration.file_path.clone(),
                    line: line.index as i64 + 1,
                    parameters: template_parameters_around(declaration, context),
                    self_id: None,
                },
            });
        }
    }
    None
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
/// depends on the class's template parameters. Declarations that disagree on
/// the member's type make it [`CallersMember::Ambiguous`].
pub(crate) fn inherited_data_member(
    declarations: &[Arc<Node>],
    name: &str,
    context: &dyn ResolutionContext,
    depth: u32,
    seen: &mut HashSet<String>,
) -> CallersMember {
    let mut own: Option<CppWrittenType> = None;
    for declaration in declarations {
        if let Some(member) = data_member_in(declaration, name, context) {
            match &own {
                Some(found) if found.text != member.text => return CallersMember::Ambiguous,
                Some(_) => {}
                None => own = Some(member),
            }
        }
    }
    if let Some(found) = own {
        return CallersMember::Found(found);
    }
    if depth >= MAX_BASE_DEPTH || !context.reads_supertype_nodes() {
        return CallersMember::None;
    }
    for declaration in declarations {
        for base in context.get_supertype_nodes(&declaration.id) {
            if !is_class_kind(base.kind)
                || seen.contains(&base.qualified_name)
                || is_dependent_base(declaration, &base, context)
            {
                continue;
            }
            seen.insert(base.qualified_name.clone());
            match inherited_data_member(&[Arc::clone(&base)], name, context, depth + 1, seen) {
                CallersMember::None => {}
                found => return found,
            }
        }
    }
    CallersMember::None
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
            let mut seen = HashSet::from([owner]);
            inherited_data_member(&declarations, name, context, 0, &mut seen)
        },
    )
}
