//! Name matching for reference resolution.
//!
//! Ports `upstream resolution/name-matcher.ts`. Match semantics —
//! `lower(name)` case handling, candidate ranking, ambiguity behavior, and the
//! cross-language family gate — mirror the upstream exactly. Every strategy cites its
//! upstream source range.
//!
//! Java and C# ask whether a type around a reference derives from an owner's
//! name, all the way up (upstream #3188). A pass reads every type head of the
//! language once ([`AncestorIndex`]), and a name no head writes is answered
//! from it with one lookup. For any other name the reference site walks up
//! from the types around it, breadth first and each type once, only until a
//! type writing the name is found, and goes on from there for the site's next
//! name ([`AncestorWalk`]); the walk goes with the site, and nothing is kept
//! for a name or for a (name, type) pair. A written name's types are read once
//! a pass, when a walk first reaches a head writing it, split into the parts a
//! file can see them through, each part listed once and shared by every head
//! whose file sees it. So, for one pass and one language, with no depth limit:
//!
//! - time: at most the sum, over the sites, of the ancestors each site's walk
//!   reaches times the direct supertypes of each, plus reading the types of
//!   each written name a walk reaches and choosing each (file, written name)
//!   meaning it reaches once, a meaning choosing its parts by looking up the
//!   fewer of its file's kept keys and its name's part keys in the other (at
//!   most four for each type of the name), reading a file's keys (its package
//!   and imports) once, when a meaning of it is first chosen, and the part
//!   keys of every type of a written name with namesakes once, the first time
//!   a file's keys or a name's parts are needed;
//! - memory: the types and their heads' (file, written name) meanings, the
//!   types listed in the parts read (each type is in at most five parts of its
//!   own name: all of them, its package's, its own and its top-level owner's
//!   single-type import, its owner's on-demand import), the parts each meaning
//!   chose, the part keys of the types of the written names with namesakes,
//!   each once, and of each file read only its keys that are among them, by
//!   index, kept for the pass; and the walk of each site in progress (the
//!   types it reached, the names they write, the parts it read), dropped
//!   with the site.

use crate::frameworks::fabric::is_view_manager_node;
use crate::member_types::TYPE_ARGS;
use crate::object_literal::{LiteralLookup, object_literal_property, property_contains};
use crate::source_facts::{SourceFacts, TsFieldDeclaration};
use crate::strip_comments::{CommentLang, strip_comments_for_regex};
use crate::ts_typed_receivers::leading_dotted_identifier;
use crate::types::{
    RefView, ResolutionContext, ResolvedBy, ResolvedRef, declares_type_name, is_esm_language,
    node_is_eligible_target,
};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;
use std::borrow::Borrow;
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

#[cfg(feature = "test-hooks")]
thread_local! {
    /// The steps counted on this thread ([`step!`], [`take_steps`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps of the C/C++ line reading the sync's lane tests bound,
/// in a `test-hooks` build only; other builds compile nothing. A scan of a
/// text for a word ([`occurrences`]) counts the bytes it reads, as
/// [`CppDeclarationsBegunAbove::first_line`] scans a line for a receiver
/// that is no run of word characters.
macro_rules! step {
    ($n:expr) => {
        #[cfg(feature = "test-hooks")]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// The steps counted on this thread since the last call (`step!`), which
/// starts the count again: the sync's C/C++ lane tests add them to their own,
/// so the work the lane leaves to the resolver for each name counts too.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}

/// Ceiling on same-name candidates a proximity-SCORED strategy will rank
/// (`AMBIGUOUS_NAME_CEILING`, upstream name-matcher; override
/// `CODEGRAPH_AMBIGUOUS_NAME_CEILING`). Above it the scored strategies DECLINE
/// rather than degrade to O(K²). ONLY `match_fuzzy` and the multi-candidate
/// branch of `match_by_exact_name` consult it; edge-producing strategies are
/// never gated, so resolved golden edges are unchanged.
const AMBIGUOUS_NAME_CEILING: usize = 500;

pub(crate) fn ambiguous_name_ceiling() -> usize {
    static CEILING: OnceLock<usize> = OnceLock::new();
    *CEILING.get_or_init(|| {
        std::env::var("CODEGRAPH_AMBIGUOUS_NAME_CEILING")
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(AMBIGUOUS_NAME_CEILING)
    })
}

/// The nodes named `name` that name matching reads: every one but those a
/// native view manager's class mints, which no strategy offers or counts
/// ([`is_view_manager_node`], KEEP-RUST, W7-21). Every lookup the matcher
/// makes by name goes through this, [`nodes_with_qualified_name`] or
/// [`nodes_with_lower_name`]; each lookup by file reads only kinds or
/// languages such a node never has.
fn nodes_named<C: ResolutionContext + ?Sized>(context: &C, name: &str) -> Vec<Arc<Node>> {
    without_view_manager_nodes(context.get_nodes_by_name_shared(name))
}

/// [`nodes_named`] by qualified name.
fn nodes_with_qualified_name<C: ResolutionContext + ?Sized>(
    context: &C,
    qualified_name: &str,
) -> Vec<Arc<Node>> {
    without_view_manager_nodes(context.get_nodes_by_qualified_name_shared(qualified_name))
}

/// [`nodes_named`] by lowercase name.
fn nodes_with_lower_name<C: ResolutionContext + ?Sized>(
    context: &C,
    lower_name: &str,
) -> Vec<Arc<Node>> {
    without_view_manager_nodes(context.get_nodes_by_lower_name_shared(lower_name))
}

/// `nodes` without the ones a view manager's class mints.
fn without_view_manager_nodes(mut nodes: Vec<Arc<Node>>) -> Vec<Arc<Node>> {
    nodes.retain(|node| !is_view_manager_node(node));
    nodes
}

/// Try to resolve a path-like reference by matching the filename against file
/// nodes (`matchByFilePath`, `name-matcher.ts:14-77`).
pub fn match_by_file_path(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // Path-like (`a/b.liquid`) OR a bare filename ending in a short extension
    // (`Foo.h`). A bare ref WITHOUT an extension is a symbol, not a file
    // (name-matcher.ts:18-24).
    if !reference.reference_name.contains('/') && !has_short_extension(&reference.reference_name) {
        return None;
    }

    let file_name = reference.reference_name.rsplit('/').next()?;
    if file_name.is_empty() {
        return None;
    }

    let candidates = nodes_named(context, file_name);
    let file_nodes: Vec<Arc<Node>> = candidates
        .into_iter()
        .filter(|n| n.kind == NodeKind::File)
        .collect();
    if file_nodes.is_empty() {
        return None;
    }

    // Prefer exact path match on qualified_name (name-matcher.ts:37-45).
    if let Some(exact) = file_nodes.iter().find(|n| {
        n.qualified_name == reference.reference_name || n.file_path == reference.reference_name
    }) {
        return Some(ResolvedRef::new(
            reference.clone(),
            exact.id.clone(),
            0.95,
            ResolvedBy::FilePath,
        ));
    }

    // Suffix match, picking the closest file node (name-matcher.ts:54-64).
    let suffix_matches: Vec<&Node> = file_nodes
        .iter()
        .map(Arc::as_ref)
        .filter(|n| {
            n.qualified_name.ends_with(&reference.reference_name)
                || n.file_path.ends_with(&reference.reference_name)
        })
        .collect();
    if !suffix_matches.is_empty() {
        let chosen = pick_closest_file_node(&suffix_matches, reference);
        return Some(ResolvedRef::new(
            reference.clone(),
            chosen.id.clone(),
            0.85,
            ResolvedBy::FilePath,
        ));
    }

    // Single same-named file node, lower confidence (name-matcher.ts:67-74).
    if file_nodes.len() == 1 {
        return Some(ResolvedRef::new(
            reference.clone(),
            file_nodes[0].id.clone(),
            0.7,
            ResolvedBy::FilePath,
        ));
    }

    None
}

/// Matches `/\.[A-Za-z][A-Za-z0-9]{0,3}$/` (name-matcher.ts:22).
fn has_short_extension(name: &str) -> bool {
    let Some(dot) = name.rfind('.') else {
        return false;
    };
    let ext = &name[dot + 1..];
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > 4 {
        return false;
    }
    if !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    bytes[1..].iter().all(u8::is_ascii_alphanumeric)
}

/// Pick the file node closest to the referencing file (`pickClosestFileNode`,
/// `name-matcher.ts:86-106`).
fn pick_closest_file_node<'a>(candidates: &[&'a Node], reference: &RefView) -> &'a Node {
    let ref_dir = dir_of(&reference.file_path);
    let same_dir: Vec<&&Node> = candidates
        .iter()
        .filter(|c| dir_of(&c.file_path) == ref_dir)
        .collect();
    let pool: Vec<&Node> = if !same_dir.is_empty() {
        same_dir.into_iter().copied().collect()
    } else {
        candidates.to_vec()
    };

    let mut best = pool[0];
    let mut best_score = f64::NEG_INFINITY;
    for c in &pool {
        let score = compute_path_proximity(&reference.file_path, &c.file_path)
            + if same_language_family(c.language, reference.language) {
                5.0
            } else {
                0.0
            };
        if score > best_score {
            best_score = score;
            best = c;
        }
    }
    best
}

fn dir_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    }
}

/// Language families that share a type system / runtime (`LANGUAGE_FAMILY`,
/// upstream v1.6.1): C, C++, Objective-C and Swift interoperate natively; ArkTS
/// and the single-file-component languages are web.
fn language_family(lang: Language) -> Option<&'static str> {
    match lang {
        Language::Java | Language::Kotlin | Language::Scala => Some("jvm"),
        Language::Swift | Language::ObjC | Language::C | Language::Cpp => Some("native"),
        Language::TypeScript
        | Language::Tsx
        | Language::JavaScript
        | Language::Jsx
        | Language::ArkTs
        | Language::Svelte
        | Language::Vue
        | Language::Astro => Some("web"),
        Language::CSharp | Language::Razor => Some("dotnet"),
        Language::Cfml => Some("cfml"),
        _ => None,
    }
}

/// `sameLanguageFamily`.
pub fn same_language_family(a: Language, b: Language) -> bool {
    if a == b {
        return true;
    }
    match language_family(a) {
        Some(fa) => language_family(b) == Some(fa),
        None => false,
    }
}

/// Whether name matching ranks `a` and `b` as one language
/// (`sameRankingLanguage`, upstream #3052). C, C++ and Objective-C files share
/// one table of names: a C function is called by its bare name from C++ and
/// Objective-C alike, and a `.h` file is C, C++ or Objective-C only as far
/// as reading its text can tell. Every other language ranks as itself: its
/// files reach each other's names through imports, and a name-only pick
/// across TypeScript and TSX, or Java and Kotlin, went to a namesake in the
/// next file more often than to the one meant (upstream #1662). Swift stays
/// out, though its family is theirs.
fn same_ranking_language(a: Language, b: Language) -> bool {
    const C_LINKED: [Language; 3] = [Language::C, Language::Cpp, Language::ObjC];
    a == b || (C_LINKED.contains(&a) && C_LINKED.contains(&b))
}

/// The code family of `lang` (`CODE_FAMILY`): a multi-language family, or a
/// singleton for every other programming language. Config and markup formats
/// have none, so their transitions stay open.
fn code_family(lang: Language) -> Option<&'static str> {
    language_family(lang).or(match lang {
        Language::Python => Some("python"),
        Language::Go => Some("go"),
        Language::Rust => Some("rust"),
        Language::Php => Some("php"),
        Language::Ruby => Some("ruby"),
        Language::Dart => Some("dart"),
        Language::Lua | Language::Luau => Some("lua"),
        Language::R => Some("r"),
        Language::Erlang => Some("erlang"),
        Language::Pascal => Some("pascal"),
        Language::Solidity => Some("solidity"),
        Language::Nix => Some("nix"),
        _ => None,
    })
}

/// Whether a reference from `a` to `b` crosses between two code families
/// (`crossesCodeBoundary`).
pub fn crosses_code_boundary(a: Language, b: Language) -> bool {
    matches!((code_family(a), code_family(b)), (Some(fa), Some(fb)) if fa != fb)
}

/// Cross-family name matches need an actual ABI boundary (`hasBridgeEvidence`):
/// a native caller reaching a cgo `//export` or a Rust `pub extern "C" fn`, or
/// a Go `C.name` / Rust `extern "C" { fn name(…) }` caller reaching a C or C++
/// function. The evidence is scoped to the named free function.
fn has_bridge_evidence(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.reference_kind != EdgeKind::Calls || candidate.kind != NodeKind::Function {
        return false;
    }
    let name = regex::escape(&candidate.name);
    static CGO_IMPORT: OnceLock<Regex> = OnceLock::new();
    let cgo_import = || {
        CGO_IMPORT
            .get_or_init(|| Regex::new(r#"(?-u:\b)import\s+(?:\(\s*)?"C""#).expect("cgo import"))
    };
    if code_family(reference.language) == Some("native") {
        let Some(facts) = context.source_facts(&candidate.file_path) else {
            return false;
        };
        if candidate.language == Language::Go {
            let start = (candidate.start_line.max(2) - 2) as usize;
            let end =
                (candidate.end_line.max(candidate.start_line) as usize).min(facts.line_count());
            let declaration = if start < end {
                facts.join_lines(start, end, "\n")
            } else {
                String::new()
            };
            return cgo_import()
                .is_match(&strip_comments_for_regex(facts.source(), CommentLang::Go))
                && Regex::new(&format!(r"(?m)^//export {name}\r?\nfunc {name}\s*\("))
                    .is_ok_and(|export| export.is_match(&declaration));
        }
        if candidate.language == Language::Rust {
            let start = (candidate.start_line.max(1) - 1) as usize;
            let end =
                (candidate.end_line.max(candidate.start_line) as usize).min(facts.line_count());
            let declaration = if start < end {
                facts.join_lines(start, end, "\n")
            } else {
                String::new()
            };
            return Regex::new(&format!(
                r#"(?-u:\b)pub\s+extern\s+"C"\s+fn\s+{name}(?-u:\b)"#
            ))
            .is_ok_and(|export| {
                export.is_match(&strip_comments_for_regex(&declaration, CommentLang::Rust))
            });
        }
    }
    if matches!(candidate.language, Language::C | Language::Cpp) {
        let Some(facts) = context.source_facts(&reference.file_path) else {
            return false;
        };
        if reference.language == Language::Go {
            return cgo_import()
                .is_match(&strip_comments_for_regex(facts.source(), CommentLang::Go))
                && reference.reference_name == format!("C.{}", candidate.name);
        }
        if reference.language == Language::Rust {
            return Regex::new(&format!(
                r#"extern\s+"C"\s*\{{[^}}]*(?-u:\b)fn\s+{name}\s*\("#
            ))
            .is_ok_and(|block| {
                block.is_match(&strip_comments_for_regex(facts.source(), CommentLang::Rust))
            });
        }
    }
    false
}

/// Reject a chosen result that crosses a code-family boundary without bridge
/// evidence (`gateLanguageMatch`). It never shrinks a candidate pool or tries
/// a replacement, so no lone survivor is manufactured.
pub(crate) fn gate_language_match(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if crosses_code_boundary(reference.language, target.language)
        && !has_bridge_evidence(&target, reference, context)
    {
        return None;
    }
    // Rust-only (upstream has no Godot support): a scene, resource, or
    // project file's path references into scripts stay unresolved rows, which
    // impact/affected/audit consume path-keyed (F3). Name matching must not
    // turn them into edges through the open config→code transition.
    if reference.reference_kind == EdgeKind::References
        && matches!(
            reference.language,
            Language::GodotScene | Language::GodotResource | Language::GodotProject
        )
        && target.language != reference.language
    {
        return None;
    }
    Some(result)
}

/// Type/value references keep same-family eligibility in the candidate pool:
/// a native namesake must not hide the actual web type. Calls, imports and
/// inheritance are gated on the chosen result instead.
fn apply_language_gate<T: Borrow<Node>>(candidates: Vec<T>, reference: &RefView) -> Vec<T> {
    match reference.reference_kind {
        EdgeKind::References => candidates
            .into_iter()
            .filter(|c| same_language_family(c.borrow().language, reference.language))
            .collect(),
        _ => candidates,
    }
}

/// A function nested inside another FUNCTION is only callable from within its
/// container — Python, JS/TS and every closure language scope it lexically.
/// Resolving a bare name from elsewhere to a nested local fabricates an edge
/// scope already rules out: `join(...)` in one function must never bind to a
/// `join` defined inside a DIFFERENT function (`isLexicallyReachable`, #1230 /
/// upstream `c472cfb`).
///
/// A candidate that a same-file function/method ENCLOSES, found by walking out
/// through its `qualified_name` ([`lexical_scope_of`]), is kept only when the
/// ref originates inside that function's line range. A method of a top-level
/// class is unaffected, as are top-level symbols and C++ namespace-prefixed
/// names (the prefix has no node); a method of a class declared inside a
/// function is scoped by that function (upstream #2125).
pub(crate) fn is_lexically_reachable(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    is_reachable_within(candidate, reference, context, &CandidateReach::default())
}

/// What reaching a candidate by name depends on that no reference changes,
/// each read once it is needed (W5-08): a name's candidates keep it for the
/// pass ([`NameMatcherTables::named_candidates`]).
#[derive(Debug, Default)]
pub(crate) struct CandidateReach {
    /// [`candidate_scope`].
    scope: OnceLock<Option<(i64, i64)>>,
    /// The object literal a function is a member of.
    object_owner: OnceLock<Option<Arc<Node>>>,
}

/// [`is_lexically_reachable`] with what the candidate's own reach depends on
/// kept in `reach`: what is left depends on the reference.
fn is_reachable_within(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
    reach: &CandidateReach,
) -> bool {
    // An object literal's member is reached through its object (upstream
    // #2363): a bare `load()` or `setTimeout(load)` never means `App.load`,
    // whatever shares the name.
    if candidate.kind == NodeKind::Function
        && is_simple_js_identifier(&reference.reference_name)
        && let Some(owner) = reach
            .object_owner
            .get_or_init(|| crate::object_owners::object_literal_owner_of(candidate, context))
        && !crate::object_owners::is_member_reachable_through(owner, candidate, reference, context)
    {
        return false;
    }
    if crate::object_owners::is_unreachable_path_holder(candidate, reference) {
        return false;
    }
    reach
        .scope
        .get_or_init(|| candidate_scope(candidate, context))
        .is_none_or(|(start, end)| {
            reference.file_path == candidate.file_path
                && reference.line >= start
                && reference.line <= end
        })
}

/// The lines a candidate is in scope for, when it is local to them: what
/// reaching it by name depends on that no reference changes (W5-08), which
/// a name's candidates keep for the pass ([`NameMatcherTables`]).
fn candidate_scope(candidate: &Node, context: &dyn ResolutionContext) -> Option<(i64, i64)> {
    // An anonymous class's member, Java's `new Listener() { … }` or
    // Kotlin's `object : Listener { … }`, is named only inside the
    // declaration holding the class; its overrides are reached through the
    // type it implements (upstream #3051).
    if let Some(scope) = crate::jvm_supertypes::anonymous_member_scope(candidate, context) {
        return Some(scope);
    }
    // A `val` / `const` declared in a function body is that body's alone, and
    // a Scala `val` filed under its class but written in a block of the
    // class body that block's (upstream #2193).
    if matches!(candidate.kind, NodeKind::Variable | NodeKind::Constant)
        || (candidate.kind == NodeKind::Field && candidate.language == Language::Scala)
    {
        return local_declaration_scope(candidate, context);
    }
    // A function, or a type (`case class B()` in a test method), or a
    // method of such a type, declared inside a function is only in scope in
    // there (upstream #2123, #2125).
    if !matches!(
        candidate.kind,
        NodeKind::Function
            | NodeKind::Method
            | NodeKind::Class
            | NodeKind::Struct
            | NodeKind::Enum
            | NodeKind::Interface
            | NodeKind::Trait
            | NodeKind::TypeAlias
    ) {
        return None;
    }
    // C and C++ have no nested named functions: a function the graph shows
    // inside another is an extraction artifact (a macro whose designated
    // initializers derail tree-sitter-c error recovery), not a scope, so it
    // stays reachable (`NO_NESTED_FUNCTIONS`, upstream #1708).
    if matches!(candidate.language, Language::C | Language::Cpp) {
        return None;
    }
    // What a JVM field's or property's code declares is filed under it,
    // which no function encloses: its lines are the scope.
    lexical_scope_of(candidate, context).or_else(|| property_scope_of(candidate, context))
}

/// The lines a variable declaration is in scope for when it is local
/// (upstream #2193 `localDeclarationScope`): the innermost function or
/// method of its file whose lines hold its start, or, for a Scala `val` the
/// graph files under its class but written inside a block of the class body,
/// that block. `None` for a declaration at file, class or object level. C and
/// C++ nesting is not trusted (see [`is_lexically_reachable`]), and a Lua
/// global assigned inside a function is still global.
pub(crate) fn local_declaration_scope(
    candidate: &Node,
    context: &dyn ResolutionContext,
) -> Option<(i64, i64)> {
    if matches!(candidate.language, Language::C | Language::Cpp) {
        return None;
    }
    let compute = || {
        if matches!(candidate.language, Language::Lua | Language::Luau)
            && !is_lua_local(candidate, context)
        {
            return None;
        }
        let mut scope: Option<(i64, i64)> = None;
        for n in &context.file_callables(&candidate.file_path).in_file_order {
            if n.id == candidate.id {
                continue;
            }
            if n.start_line > candidate.start_line
                || n.end_line < candidate.start_line
                || n.start_line == n.end_line
            {
                continue;
            }
            if n.start_line == candidate.start_line && n.start_column >= candidate.start_column {
                continue;
            }
            if scope.is_none_or(|(start, end)| n.end_line - n.start_line < end - start) {
                scope = Some((n.start_line, n.end_line));
            }
        }
        if scope.is_none()
            && candidate.kind == NodeKind::Field
            && candidate.language == Language::Scala
        {
            scope = crate::scala_scope::scala_block_of(candidate, context);
        }
        scope
    };
    compute()
}

/// Whether a Lua declaration is a `local` one, read from its line (upstream
/// #2143 `isLuaLocal`, which #2193 reads).
pub(crate) fn is_lua_local(candidate: &Node, context: &dyn ResolutionContext) -> bool {
    if !matches!(
        candidate.kind,
        NodeKind::Variable | NodeKind::Constant | NodeKind::Function
    ) {
        return false;
    }
    let Some(facts) = context.source_facts(&candidate.file_path) else {
        return false;
    };
    let Some(index) = usize::try_from(candidate.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .filter(|&index| index < facts.line_count())
    else {
        return false;
    };
    facts
        .line(index)
        .trim_start()
        .strip_prefix("local")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
}

/// Whether a same-file function or method encloses `candidate`, found by
/// walking out through its qualified name ([`lexical_scope_of`]).
pub(crate) fn is_in_function_body(candidate: &Node, context: &dyn ResolutionContext) -> bool {
    lexical_scope_of(candidate, context).is_some()
}

/// The innermost function or method BODY that scopes a declaration, walking
/// out through its qualified name (`test_x::Request::User::has_perm` →
/// `test_x`, upstream #2125 `lexicalScopeOf`). A method directly on a class
/// is reachable through its instances, and an object-literal method a
/// function returns through the object: neither is scoped by the function it
/// sits in. Production contexts look the container up in the candidate's
/// own file ([`FileCallables`]), not through every node of its name
/// (W5-08).
fn lexical_scope_of(candidate: &Node, context: &dyn ResolutionContext) -> Option<(i64, i64)> {
    let own = candidate.qualified_name.as_str();
    let parent = own.rsplit_once("::").map_or("", |(parent, _)| parent);
    let mut qualified = own;
    let tables = context.name_matcher_tables();
    while let Some((up, _)) = qualified.rsplit_once("::") {
        qualified = up;
        // No function or method of the project bears the name: none of the
        // candidate's file does either (W5-08).
        if !tables.names_a_callable(qualified, || context.has_callable_named(qualified)) {
            continue;
        }
        let Some(container) = context.enclosing_function_lines(
            &candidate.file_path,
            qualified,
            candidate.start_line,
            candidate.end_line,
        ) else {
            continue;
        };
        if candidate.kind == NodeKind::Method && qualified == parent {
            return None;
        }
        return Some(container);
    }
    None
}

/// The lines of the innermost JVM property a declaration is filed under,
/// walking out through its qualified name as [`lexical_scope_of`] does
/// (`Holders::built` for `Holders::built::Local::Deep`): a Java field or
/// constant, or a Kotlin or Scala field, constant or variable, of the
/// candidate's own file whose lines hold it. The property's initializer (and
/// a Kotlin property's delegate and accessors) is walked from it, so what
/// that code declares is filed under it: a member of a Kotlin object
/// expression (no anonymous class is built for one), a function an accessor
/// declares, a class or record a lambda or block declares, an anonymous
/// class, and what those nest. Each is in scope in the property's lines
/// alone, never a bare name's guess from elsewhere.
///
/// The answer is kept for the pass by the candidate's id: a name heuristic
/// asks it of every candidate of a name for each reference of that name, and
/// the walk reads every node of each enclosing qualified name up to the
/// package.
fn property_scope_of(candidate: &Node, context: &dyn ResolutionContext) -> Option<(i64, i64)> {
    if !matches!(
        candidate.language,
        Language::Java | Language::Kotlin | Language::Scala
    ) {
        return None;
    }
    context
        .name_matcher_tables()
        .property_scope(&candidate.id, || {
            let mut qualified = candidate.qualified_name.as_str();
            while let Some((up, _)) = qualified.rsplit_once("::") {
                qualified = up;
                let around = context
                    .get_nodes_by_qualified_name_shared(qualified)
                    .iter()
                    .find(|property| {
                        property.file_path == candidate.file_path
                            && is_jvm_property(property)
                            && property.start_line <= candidate.start_line
                            && property.end_line >= candidate.end_line
                    })
                    .map(|property| (property.start_line, property.end_line));
                if around.is_some() {
                    return around;
                }
            }
            None
        })
}

/// Whether a node is a JVM declaration whose initializer the extractor walks
/// with it on the stack: a Java field or constant, a Kotlin or Scala field,
/// constant or variable.
fn is_jvm_property(node: &Node) -> bool {
    match node.language {
        Language::Java => matches!(node.kind, NodeKind::Field | NodeKind::Constant),
        Language::Kotlin | Language::Scala => matches!(
            node.kind,
            NodeKind::Field | NodeKind::Constant | NodeKind::Variable
        ),
        _ => false,
    }
}

/// The lines of the first function or method of `file_path` named
/// `qualified` whose lines hold `start..=end`, through the qualified-name
/// lookup: the default of [`ResolutionContext::enclosing_function_lines`],
/// which the per-file index of a production context must match.
pub(crate) fn enclosing_by_qualified_name<C: ResolutionContext + ?Sized>(
    context: &C,
    file_path: &str,
    qualified: &str,
    start: i64,
    end: i64,
) -> Option<(i64, i64)> {
    nodes_with_qualified_name(context, qualified)
        .into_iter()
        .find(|p| {
            p.file_path == file_path
                && matches!(p.kind, NodeKind::Function | NodeKind::Method)
                && p.start_line <= start
                && p.end_line >= end
        })
        .map(|p| (p.start_line, p.end_line))
}

/// The functions and methods of one file, read once per pass (W5-08), for
/// the two walks that read them:
/// - by qualified name, each name's in the order the qualified-name lookup
///   lists them ([`crate::context`]'s `order_candidates`: start line, start
///   column, id), as line ranges, so the first that encloses a declaration
///   is the one the lookup would find ([`lexical_scope_of`]);
/// - all of them by start line ([`local_declaration_scope`], whose answer
///   no order among the same line's functions changes).
#[derive(Debug, Default)]
pub struct FileCallables {
    in_file_order: Vec<Arc<Node>>,
    /// Built on first use.
    by_qualified_name: OnceLock<HashMap<String, Vec<(i64, i64)>>>,
}

impl FileCallables {
    /// The index of a file's functions and methods among `nodes`, which are
    /// by start line (the rest are skipped).
    pub fn of(nodes: &[Arc<Node>]) -> Self {
        Self {
            in_file_order: nodes
                .iter()
                .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
                .cloned()
                .collect(),
            ..Self::default()
        }
    }

    /// The lines of the first function or method named `qualified` whose
    /// lines hold `start..=end`.
    pub fn first_enclosing(&self, qualified: &str, start: i64, end: i64) -> Option<(i64, i64)> {
        self.by_qualified_name
            .get_or_init(|| {
                let mut found: HashMap<String, Vec<&Node>> = HashMap::new();
                for node in &self.in_file_order {
                    found
                        .entry(node.qualified_name.clone())
                        .or_default()
                        .push(node);
                }
                found
                    .into_iter()
                    .map(|(name, mut list)| {
                        list.sort_by(|a, b| {
                            a.start_line
                                .cmp(&b.start_line)
                                .then(a.start_column.cmp(&b.start_column))
                                .then(a.id.cmp(&b.id))
                        });
                        let ranges = list
                            .into_iter()
                            .map(|node| (node.start_line, node.end_line))
                            .collect();
                        (name, ranges)
                    })
                    .collect()
            })
            .get(qualified)?
            .iter()
            .find(|(from, to)| *from <= start && *to >= end)
            .copied()
    }
}

/// The methods of one file by owner (the segment of a method's qualified
/// name before its own) and name, each the first in the file's node order
/// ([`ResolutionContext::get_nodes_in_file_shared`]), read once per pass for
/// [`inherited_class_method`] (W5-08).
#[derive(Debug, Default)]
pub struct FileMethods {
    first: HashMap<(String, String), Arc<Node>>,
}

impl FileMethods {
    /// The methods among `nodes`, a file's nodes in its order.
    pub fn of(nodes: &[Arc<Node>]) -> Self {
        let mut first: HashMap<(String, String), Arc<Node>> = HashMap::new();
        for node in nodes.iter().filter(|node| node.kind == NodeKind::Method) {
            first
                .entry((
                    member_owner_name(&node.qualified_name).to_string(),
                    node.name.clone(),
                ))
                .or_insert_with(|| Arc::clone(node));
        }
        Self { first }
    }

    /// The file's first method named `name` of `owner`.
    pub fn method_of(&self, owner: &str, name: &str) -> Option<Arc<Node>> {
        self.first
            .get(&(owner.to_string(), name.to_string()))
            .cloned()
    }
}

/// One memo of [`NameMatcherTables`].
pub(crate) type Memo<K, V> = std::sync::RwLock<HashMap<K, V>>;

/// A name's candidates, each with its [`CandidateReach`].
type NamedCandidates = Vec<(Arc<Node>, CandidateReach)>;

/// The start and end lines of a file's functions and methods.
type FunctionSpans = Arc<Vec<(i64, i64)>>;

/// The name matcher's memos for one resolution pass (W5-08): what a call
/// through a class name inherits, by the reference's language, the class
/// name and the method name. The nodes do not change during a pass, so the
/// answer does not either.
#[derive(Debug, Default)]
pub struct NameMatcherTables {
    inherited: Memo<(Language, String, String), Option<Arc<Node>>>,
    /// The walks from the classes of a language and a name, as far as some
    /// method's search took them ([`SupertypeWalk`]).
    walks: Memo<(Language, String), Arc<Mutex<SupertypeWalk>>>,
    /// The candidates of a name with their reach ([`Self::named_candidates`]).
    named: Memo<String, Arc<NamedCandidates>>,
    /// Whether a function or method of the project has the qualified name.
    callable_names: Memo<String, bool>,
    /// The owner names of the project's methods of a name.
    method_owners: Memo<String, Arc<HashSet<String>>>,
    /// The files holding a method of a name.
    method_files: Memo<String, Arc<HashSet<String>>>,
    /// The object-literal holders (constants and variables) of a name, by
    /// the path each is reached by.
    holders: Memo<String, Arc<HoldersByPath>>,
    /// The declarations of a language and name that own methods.
    owners: Memo<(Language, String), Arc<Vec<Arc<Node>>>>,
    /// The lines of the JVM property each candidate is filed under, by the
    /// candidate's id ([`property_scope_of`]).
    property_scopes: Memo<String, Option<(i64, i64)>>,
    /// The Java ancestor memo ([`AncestorMemo`]).
    java_ancestors: AncestorMemo,
    /// What the receiver-word rule reads of a method's owner, by the owner's
    /// qualified name ([`crate::kotlin_scope::OwnerWords`]).
    owner_words: Memo<String, Arc<crate::kotlin_scope::OwnerWords>>,
    /// The start and end lines of a file's functions and methods of a
    /// language ([`enclosing_scope_start_line`]).
    function_spans: Memo<(Language, String), FunctionSpans>,
    /// The C++ data member lookups' memos ([`crate::cpp_members`]).
    cpp_members: crate::cpp_members::CppMemberTables,
    /// The supertypes a type's resolved edges lead to, by the type's id
    /// ([`crate::enclosing_members::Ancestry`]).
    ancestries: Memo<String, Arc<crate::enclosing_members::Ancestry>>,
    /// Whether a type's head names a supertype, by the type's id
    /// ([`crate::enclosing_members`]).
    declares_supertype: Memo<String, bool>,
    /// The C++ receiver lookups ([`crate::cpp_receivers::CppReceiverTables`]).
    cpp_receivers: crate::cpp_receivers::CppReceiverTables,
}

/// Constants and variables by the path each is reached by, each path's in
/// the name lookup's order.
pub(crate) type HoldersByPath = HashMap<String, Vec<Arc<Node>>>;

/// The most answers a memo of the pass keeps before starting over.
pub(crate) const INHERITED_MEMO_LIMIT: usize = 65_536;

/// A type declaration's head as the ancestor walks read it: the type's
/// qualified name and simple name, the scope its written names are read in
/// (a Java head's file; the same one for every C# head) and the supertype
/// names the head writes.
#[derive(Debug)]
pub(crate) struct TypeHead {
    pub(crate) qualified_name: String,
    pub(crate) name: String,
    pub(crate) scope: String,
    pub(crate) writes: Vec<String>,
}

/// The types of one simple name, as a head's scope narrows them
/// ([`AncestorSource::read_namesakes`]): every one, by qualified name, and
/// the parts a scope can see them through, by key. A name written in a head
/// means the types of the parts its scope sees ([`AncestorSource::read_scope`]),
/// or all of them when it sees none, as when the name has no parts.
#[derive(Debug, Default)]
pub(crate) struct Namesakes {
    pub(crate) all: Vec<String>,
    pub(crate) parts: HashMap<String, Vec<String>>,
}

/// What the ancestor walks read for one language.
pub(crate) trait AncestorSource {
    /// Every type declaration of the language, with what its head writes.
    fn read_heads(&self) -> Vec<TypeHead>;
    /// The types of the simple name `name` ([`Namesakes`]).
    fn read_namesakes(&self, name: &str) -> Namesakes;
    /// Each key of the parts a head of scope `scope` sees types through,
    /// handed to `each` in turn.
    fn read_scope(&self, scope: &str, each: &mut dyn FnMut(&str));
    /// Each key of the parts the types of qualified names `types`, whose
    /// heads are read in scope `scope`, are seen through among their
    /// namesakes (the keys of [`Namesakes::parts`]), handed to `each` in
    /// turn.
    fn read_part_keys(&self, scope: &str, types: &[&str], each: &mut dyn FnMut(&str));
}

/// One name's types by index: `parts[0]` all of them, then each part a
/// scope can see, by the index of its key ([`AncestorIndex::part_keys`]).
#[derive(Debug)]
struct NameParts {
    parts: Vec<Box<[u32]>>,
    keys: HashMap<u32, u32>,
}

/// A name written in heads of one scope: what it is, and, read when first
/// needed, which of the name's parts ([`NameParts`]) it means.
#[derive(Debug)]
struct Meaning {
    scope: u32,
    name: u32,
    parts: OnceLock<Box<[u32]>>,
}

/// One language's type heads for a pass, read once
/// ([`AncestorSource::read_heads`]): each type, by qualified name, with an
/// index, and the (scope, written name) meanings of its heads. Each written
/// name's types ([`NameParts`]) are read when a walk first reaches a head
/// writing the name, and each meaning's parts are chosen when a walk first
/// reaches the meaning; both are shared by every type that writes the name
/// in that scope, so a family of namesakes is listed once per part, not
/// once per type that names it. A meaning chooses its parts from its
/// scope's keys, read when a meaning of the scope is first chosen and kept
/// for the pass, by index, only as far as they are part keys: keys some
/// type of a written name with namesakes is seen through
/// ([`Self::part_keys`]), the only keys that can choose a part, read once
/// a pass the first time a scope's keys or a name's parts are. So a walk
/// reads no name it does not reach, each scope's keys are read at most
/// once a pass, and the pass holds of each scope read only the keys that
/// can choose a part.
#[derive(Debug, Default)]
pub(crate) struct AncestorIndex {
    ids: HashMap<String, u32>,
    /// The names some head writes, each with an index.
    names: HashMap<String, u32>,
    name_text: Vec<String>,
    scope_text: Vec<String>,
    /// Each type's meanings, by index into `meanings`, each once.
    heads: Vec<Box<[u32]>>,
    meanings: Vec<Meaning>,
    /// The types of the written names with namesakes (two or more
    /// declarations), by the scope of each declaration's head, each
    /// scope's in order: the types [`Self::part_keys`] reads the keys of.
    namesake_types: Box<[(u32, Box<[u32]>)]>,
    /// How many declarations [`Self::namesake_types`] lists, so many at
    /// least the part keys hold one key each for.
    namesake_count: usize,
    /// Every key a type of [`Self::namesake_types`] is seen through among
    /// its namesakes, each with an index, read once a pass when first
    /// needed.
    part_keys: OnceLock<HashMap<String, u32>>,
    /// Each scope's keys that are part keys, by index, sorted, read when a
    /// meaning of the scope is first chosen.
    scope_part_keys: Vec<OnceLock<Box<[u32]>>>,
    namesakes: Vec<OnceLock<NameParts>>,
    /// The keys looked up to choose the meanings' parts
    /// ([`Self::meaning_parts`]).
    #[cfg(test)]
    key_lookups: std::sync::atomic::AtomicUsize,
    /// The scope keys the index holds, and the most it held at once.
    #[cfg(test)]
    scope_keys: (
        std::sync::atomic::AtomicUsize,
        std::sync::atomic::AtomicUsize,
    ),
    /// How many times a scope's keys were read.
    #[cfg(test)]
    scope_reads: std::sync::atomic::AtomicUsize,
}

impl AncestorIndex {
    fn new(type_heads: Vec<TypeHead>) -> Self {
        let mut index = Self::default();
        // The written names first, in the order the heads write them, and
        // how many declarations each has.
        for head in &type_heads {
            for written in &head.writes {
                if !index.names.contains_key(written.as_str()) {
                    let name = u32::try_from(index.name_text.len()).expect("under 2^32 names");
                    index.names.insert(written.clone(), name);
                    index.name_text.push(written.clone());
                }
            }
        }
        let head_names: Vec<Option<u32>> = type_heads
            .iter()
            .map(|head| index.names.get(head.name.as_str()).copied())
            .collect();
        let mut declared = vec![0u32; index.name_text.len()];
        for &name in head_names.iter().flatten() {
            declared[name as usize] = declared[name as usize].saturating_add(1);
        }
        let mut scope_ids: HashMap<String, u32> = HashMap::new();
        let mut meaning_ids: HashMap<(u32, u32), u32> = HashMap::new();
        let mut heads: Vec<Vec<u32>> = Vec::new();
        let mut namesake_types: Vec<Vec<u32>> = Vec::new();
        let mut namesake_count = 0usize;
        // Heads come file by file, so a head's scope is most often the last one's.
        let mut last_scope: Option<u32> = None;
        for (head, name) in type_heads.into_iter().zip(head_names) {
            let at = match index.ids.get(&head.qualified_name) {
                Some(&at) => at,
                None => {
                    let at = u32::try_from(heads.len()).expect("under 2^32 types");
                    index.ids.insert(head.qualified_name, at);
                    heads.push(Vec::new());
                    at
                }
            };
            let has_namesakes = name.is_some_and(|name| declared[name as usize] >= 2);
            if head.writes.is_empty() && !has_namesakes {
                continue;
            }
            let scope = match last_scope {
                Some(last) if index.scope_text[last as usize] == head.scope => last,
                _ => *scope_ids.entry(head.scope).or_insert_with_key(|scope| {
                    index.scope_text.push(scope.clone());
                    namesake_types.push(Vec::new());
                    u32::try_from(index.scope_text.len() - 1).expect("under 2^32 scopes")
                }),
            };
            last_scope = Some(scope);
            if has_namesakes {
                namesake_types[scope as usize].push(at);
                namesake_count += 1;
            }
            for written in head.writes {
                let name = index.names[written.as_str()];
                let meaning = *meaning_ids.entry((scope, name)).or_insert_with(|| {
                    index.meanings.push(Meaning {
                        scope,
                        name,
                        parts: OnceLock::new(),
                    });
                    u32::try_from(index.meanings.len() - 1).expect("under 2^32 meanings")
                });
                let meanings = &mut heads[at as usize];
                if !meanings.contains(&meaning) {
                    meanings.push(meaning);
                }
            }
        }
        index.heads = heads.into_iter().map(Vec::into_boxed_slice).collect();
        index.namesake_types = namesake_types
            .into_iter()
            .zip(0u32..)
            .filter(|(types, _)| !types.is_empty())
            .map(|(mut types, scope)| {
                types.sort_unstable();
                types.dedup();
                (scope, types.into_boxed_slice())
            })
            .collect();
        index.namesake_count = namesake_count;
        index.scope_part_keys = (0..index.scope_text.len())
            .map(|_| OnceLock::new())
            .collect();
        index.namesakes = (0..index.name_text.len())
            .map(|_| OnceLock::new())
            .collect();
        index
    }

    fn type_count(&self) -> usize {
        self.heads.len()
    }

    /// The written name `name`'s types, read once a pass.
    fn namesakes(&self, name: u32, source: &impl AncestorSource) -> &NameParts {
        self.namesakes[name as usize].get_or_init(|| {
            let read = source.read_namesakes(&self.name_text[name as usize]);
            let by_index = |qualified: &[String]| -> Box<[u32]> {
                let mut types: Vec<u32> = qualified
                    .iter()
                    .filter_map(|qualified| self.ids.get(qualified).copied())
                    .collect();
                types.sort_unstable();
                types.dedup();
                types.into_boxed_slice()
            };
            let mut parts = vec![by_index(&read.all)];
            let mut keys = HashMap::with_capacity(read.parts.len());
            if !read.parts.is_empty() {
                let part_keys = self.part_keys(source);
                for (key, qualified) in read.parts {
                    let types = by_index(&qualified);
                    if types.is_empty() {
                        continue;
                    }
                    // A key no type of a written name with namesakes is
                    // seen through is no scope's either.
                    let Some(&key) = part_keys.get(&key) else {
                        continue;
                    };
                    keys.insert(key, u32::try_from(parts.len()).expect("under 2^32 parts"));
                    parts.push(types);
                }
            }
            NameParts { parts, keys }
        })
    }

    /// Every key a type of a written name with namesakes is seen through
    /// among them ([`AncestorSource::read_part_keys`]), each with an index:
    /// read once a pass, the first time a scope's keys or a name's parts
    /// are.
    fn part_keys(&self, source: &impl AncestorSource) -> &HashMap<String, u32> {
        self.part_keys.get_or_init(|| {
            let mut qualified: Vec<&str> = vec![""; self.heads.len()];
            for (name, &at) in &self.ids {
                qualified[at as usize] = name;
            }
            let mut keys: HashMap<String, u32> = HashMap::with_capacity(self.namesake_count);
            let mut types: Vec<&str> = Vec::new();
            for (scope, of_scope) in self.namesake_types.iter() {
                types.clear();
                types.extend(of_scope.iter().map(|&at| qualified[at as usize]));
                source.read_part_keys(&self.scope_text[*scope as usize], &types, &mut |key| {
                    if !keys.contains_key(key) {
                        let at = u32::try_from(keys.len()).expect("under 2^32 part keys");
                        keys.insert(key.to_string(), at);
                    }
                });
            }
            keys
        })
    }

    /// The keys of the scope `scope` that are part keys
    /// ([`Self::part_keys`]), by index, sorted: read once a pass, when a
    /// meaning of the scope is first chosen. Its other keys see no part.
    fn scope_keys(&self, scope: u32, source: &impl AncestorSource) -> &[u32] {
        self.scope_part_keys[scope as usize].get_or_init(|| {
            let part_keys = self.part_keys(source);
            let mut kept: Vec<u32> = Vec::new();
            source.read_scope(&self.scope_text[scope as usize], &mut |key| {
                if let Some(&at) = part_keys.get(key) {
                    kept.push(at);
                }
            });
            kept.sort_unstable();
            kept.dedup();
            self.count_scope_keys_built(kept.len());
            kept.into_boxed_slice()
        })
    }

    /// The parts of its name the meaning `at` means, chosen once: those its
    /// scope's keys see ([`Self::scope_keys`]), or all its name's types.
    fn meaning_parts(&self, at: u32, source: &impl AncestorSource) -> (&NameParts, &[u32]) {
        let meaning = &self.meanings[at as usize];
        let namesakes = self.namesakes(meaning.name, source);
        let parts = meaning.parts.get_or_init(|| {
            if namesakes.keys.is_empty() {
                Box::new([0])
            } else {
                self.parts_seen(namesakes, self.scope_keys(meaning.scope, source))
            }
        });
        (namesakes, parts)
    }

    /// The parts of `namesakes` the part keys `seen` (sorted) see, or all
    /// its types (part 0) when they see none, as when it has no parts. The
    /// fewer of the keys and the name's part keys are looked up in the
    /// other, so a file of many imports writing many names pays for neither
    /// product.
    fn parts_seen(&self, namesakes: &NameParts, seen: &[u32]) -> Box<[u32]> {
        if namesakes.keys.is_empty() {
            return Box::new([0]);
        }
        let mut parts: Vec<u32> = if seen.len() <= namesakes.keys.len() {
            seen.iter()
                .filter_map(|key| {
                    self.count_key_lookup();
                    namesakes.keys.get(key).copied()
                })
                .collect()
        } else {
            namesakes
                .keys
                .iter()
                .filter_map(|(key, &part)| {
                    self.count_key_lookup();
                    seen.binary_search(key).is_ok().then_some(part)
                })
                .collect()
        };
        if parts.is_empty() {
            parts.push(0);
        }
        parts.sort_unstable();
        parts.dedup();
        parts.into_boxed_slice()
    }

    #[cfg(test)]
    fn count_key_lookup(&self) {
        self.key_lookups
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(not(test))]
    fn count_key_lookup(&self) {}

    #[cfg(test)]
    fn count_scope_keys_built(&self, keys: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let held = self.scope_keys.0.fetch_add(keys, Relaxed) + keys;
        self.scope_keys.1.fetch_max(held, Relaxed);
        self.scope_reads.fetch_add(1, Relaxed);
    }

    #[cfg(not(test))]
    fn count_scope_keys_built(&self, _keys: usize) {}
}

/// A set of indexes below a known count: listed while small, then one bit
/// each.
#[derive(Debug)]
enum Marks {
    Few(Vec<u32>),
    Many(Box<[u64]>),
}

/// How many indexes [`Marks`] lists before it takes a bit for each.
const FEW_MARKS: usize = 32;

impl Marks {
    fn new() -> Self {
        Self::Few(Vec::new())
    }

    fn contains(&self, at: u32) -> bool {
        match self {
            Self::Few(marked) => marked.contains(&at),
            Self::Many(bits) => bits[at as usize / 64] & (1 << (at % 64)) != 0,
        }
    }

    /// Mark `at`, below `count`; whether it was new.
    fn insert(&mut self, at: u32, count: usize) -> bool {
        match self {
            Self::Few(marked) => {
                if marked.contains(&at) {
                    return false;
                }
                if marked.len() < FEW_MARKS {
                    marked.push(at);
                    return true;
                }
                let mut bits = vec![0u64; count.div_ceil(64)].into_boxed_slice();
                for &old in marked.iter() {
                    bits[old as usize / 64] |= 1 << (old % 64);
                }
                *self = Self::Many(bits);
                self.insert(at, count)
            }
            Self::Many(bits) => {
                let (word, bit) = (at as usize / 64, 1 << (at % 64));
                let fresh = bits[word] & bit == 0;
                bits[word] |= bit;
                fresh
            }
        }
    }
}

/// One reference site's walk up from the types around it
/// ([`AncestorMemo::walk`]): breadth first, each type once, the names each
/// type walked to writes kept as found. A question about a name walks on
/// only until a type writing it is found; the next question goes on from
/// there, and once nothing is left above, every answer is a lookup. The
/// walk is the site's own and goes when the site does.
#[derive(Debug)]
pub(crate) struct AncestorWalk {
    seen: Marks,
    found: Marks,
    /// The parts of more than one type read so far, by name and part.
    read: HashSet<u64>,
    /// The types walked to, in order; those from `next` on have not had
    /// their supertypes read.
    queue: Vec<u32>,
    next: usize,
}

impl AncestorWalk {
    fn visit(&mut self, index: &AncestorIndex, at: u32) {
        if !self.seen.insert(at, index.type_count()) {
            return;
        }
        self.queue.push(at);
        for &meaning in &index.heads[at as usize] {
            self.found
                .insert(index.meanings[meaning as usize].name, index.name_text.len());
        }
    }

    /// Whether a type walked to, the types the walk started from included,
    /// writes the name `name` as a supertype: whether their ancestors, all
    /// the way up, include it.
    pub(crate) fn reaches(
        &mut self,
        memo: &AncestorMemo,
        source: &impl AncestorSource,
        name: &str,
    ) -> bool {
        let index = memo.index(source);
        let Some(&target) = index.names.get(name) else {
            return false;
        };
        let mut steps = 0usize;
        let found = loop {
            if self.found.contains(target) {
                break true;
            }
            let Some(&below) = self.queue.get(self.next) else {
                break false;
            };
            self.next += 1;
            steps += 1;
            for &meaning in &index.heads[below as usize] {
                let (namesakes, parts) = index.meaning_parts(meaning, source);
                for &part in parts {
                    let types = &namesakes.parts[part as usize];
                    let key =
                        u64::from(index.meanings[meaning as usize].name) << 32 | u64::from(part);
                    if types.len() > 1 && !self.read.insert(key) {
                        continue;
                    }
                    steps += types.len();
                    for &above in types.iter() {
                        self.visit(index, above);
                    }
                }
            }
        };
        memo.count_steps(steps);
        found
    }
}

/// One language's ancestor memo for a pass: the type heads, read once
/// ([`AncestorIndex`]) and read without a lock after that. It keeps no
/// answers: each reference site walks up from the types around it
/// ([`AncestorMemo::walk`]) and drops its walk when it is done.
#[derive(Debug, Default)]
pub(crate) struct AncestorMemo {
    index: OnceLock<AncestorIndex>,
    /// The steps every walk of the pass took ([`AncestorWalk::reaches`]).
    #[cfg(test)]
    steps: std::sync::atomic::AtomicUsize,
}

impl AncestorMemo {
    /// The pass's type heads, read on the first question.
    fn index(&self, source: &impl AncestorSource) -> &AncestorIndex {
        self.index
            .get_or_init(|| AncestorIndex::new(source.read_heads()))
    }

    /// Whether some type head of the pass writes `name` as a supertype; when
    /// none does, no type's ancestors include it.
    pub(crate) fn is_written(&self, source: &impl AncestorSource, name: &str) -> bool {
        self.index(source).names.contains_key(name)
    }

    /// A walk up from the types of qualified names `starts`, with the names
    /// `instantiated` (what an anonymous class around a site instantiates)
    /// found from the start.
    pub(crate) fn walk<'q>(
        &self,
        source: &impl AncestorSource,
        starts: impl IntoIterator<Item = &'q str>,
        instantiated: impl IntoIterator<Item = &'q str>,
    ) -> AncestorWalk {
        let index = self.index(source);
        let mut walk = AncestorWalk {
            seen: Marks::new(),
            found: Marks::new(),
            read: HashSet::new(),
            queue: Vec::new(),
            next: 0,
        };
        for name in instantiated {
            if let Some(&name) = index.names.get(name) {
                walk.found.insert(name, index.name_text.len());
            }
        }
        for start in starts {
            if let Some(&at) = index.ids.get(start) {
                walk.visit(index, at);
            }
        }
        walk
    }

    #[cfg(test)]
    fn count_steps(&self, steps: usize) {
        self.steps
            .fetch_add(steps, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(not(test))]
    fn count_steps(&self, _steps: usize) {}

    /// The steps every walk of the pass took: a type whose supertypes were
    /// read, and each type a part it read listed.
    #[cfg(test)]
    pub(crate) fn steps(&self) -> usize {
        self.steps.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How many written names' types and how many meanings the pass has
    /// read.
    #[cfg(test)]
    pub(crate) fn entries(&self) -> (usize, usize) {
        self.index.get().map_or((0, 0), |index| {
            (
                index
                    .namesakes
                    .iter()
                    .filter(|namesakes| namesakes.get().is_some())
                    .count(),
                index
                    .meanings
                    .iter()
                    .filter(|meaning| meaning.parts.get().is_some())
                    .count(),
            )
        })
    }
}

/// Whether the ancestors of the type `start`, all the way up, include one
/// written `name` (upstream #3188 `javaAncestorNames` and
/// `csharpAncestorNames`, asked of one name): whether `start`'s own head
/// writes it, or the head of a type one of its ancestors' written names
/// means. One walk up from `start` ([`AncestorMemo::walk`]).
#[cfg(test)]
pub(crate) fn ancestors_include(
    memo: &AncestorMemo,
    source: &impl AncestorSource,
    start: &str,
    name: &str,
) -> bool {
    memo.walk(source, [start], []).reaches(memo, source, name)
}

/// [`memo_or`] for a memo keyed by a string, read without allocating.
fn memo_or_str<V: Clone>(memo: &Memo<String, V>, key: &str, compute: impl FnOnce() -> V) -> V {
    if let Some(hit) = memo
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
    {
        return hit.clone();
    }
    memo_or(memo, key.to_string(), compute)
}

/// Read a memo of [`NameMatcherTables`], or compute and keep the answer.
pub(crate) fn memo_or<K, V>(memo: &Memo<K, V>, key: K, compute: impl FnOnce() -> V) -> V
where
    K: std::hash::Hash + Eq,
    V: Clone,
{
    if let Some(hit) = memo
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
    {
        return hit.clone();
    }
    let value = compute();
    let mut memo = memo
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if memo.len() >= INHERITED_MEMO_LIMIT {
        memo.clear();
    }
    memo.insert(key, value.clone());
    value
}

impl NameMatcherTables {
    pub fn new() -> Self {
        Self::default()
    }

    /// The Java ancestor walk's memos for the pass.
    pub(crate) fn java_ancestors(&self) -> &AncestorMemo {
        &self.java_ancestors
    }

    /// The C++ receiver lookups' memos for the pass.
    pub(crate) fn cpp_receivers(&self) -> &crate::cpp_receivers::CppReceiverTables {
        &self.cpp_receivers
    }

    /// The C++ data member lookups' memos for the pass.
    pub(crate) fn cpp_members(&self) -> &crate::cpp_members::CppMemberTables {
        &self.cpp_members
    }

    /// [`inherited_class_method`] of the classes named `class` in
    /// `language` for `method`, computed once per pass.
    fn inherited_method(
        &self,
        language: Language,
        class: &str,
        method: &str,
        compute: impl FnOnce() -> Option<Arc<Node>>,
    ) -> Option<Arc<Node>> {
        memo_or(
            &self.inherited,
            (language, class.to_string(), method.to_string()),
            compute,
        )
    }

    /// The walk from the classes named `class` in `language`, started once
    /// per pass from `classes`.
    fn supertype_walk(
        &self,
        language: Language,
        class: &str,
        classes: impl FnOnce() -> Vec<Arc<Node>>,
    ) -> Arc<Mutex<SupertypeWalk>> {
        memo_or(&self.walks, (language, class.to_string()), || {
            Arc::new(Mutex::new(SupertypeWalk::new(classes())))
        })
    }

    /// Whether a function or method of the project has the qualified name
    /// `qualified`, computed once per pass.
    fn names_a_callable(&self, qualified: &str, compute: impl FnOnce() -> bool) -> bool {
        memo_or_str(&self.callable_names, qualified, compute)
    }

    /// The owner names (the segment before a method's own in its qualified
    /// name) of the project's methods named `name`, computed once per pass.
    fn method_owners(
        &self,
        name: &str,
        compute: impl FnOnce() -> HashSet<String>,
    ) -> Arc<HashSet<String>> {
        memo_or_str(&self.method_owners, name, || Arc::new(compute()))
    }

    /// The functions' and methods' spans `compute` reads of `file` in
    /// `language`, computed once per pass.
    fn function_spans(
        &self,
        language: Language,
        file: &str,
        compute: impl FnOnce() -> Vec<(i64, i64)>,
    ) -> FunctionSpans {
        memo_or(&self.function_spans, (language, file.to_string()), || {
            Arc::new(compute())
        })
    }

    /// What the receiver-word rule reads of the owner `owner_qualified`,
    /// computed once per pass.
    fn owner_words(&self, owner_qualified: &str) -> Arc<crate::kotlin_scope::OwnerWords> {
        memo_or_str(&self.owner_words, owner_qualified, || {
            Arc::new(crate::kotlin_scope::OwnerWords::of(owner_qualified))
        })
    }

    /// The files holding a method named `name`, computed once per pass.
    fn method_files(
        &self,
        name: &str,
        compute: impl FnOnce() -> HashSet<String>,
    ) -> Arc<HashSet<String>> {
        memo_or_str(&self.method_files, name, || Arc::new(compute()))
    }

    /// The constants and variables named `name` of an object-literal
    /// language by their paths, computed once per pass.
    pub(crate) fn object_holders(
        &self,
        name: &str,
        compute: impl FnOnce() -> HoldersByPath,
    ) -> Arc<HoldersByPath> {
        memo_or_str(&self.holders, name, || Arc::new(compute()))
    }

    /// The declarations named `name` in `language` that own methods, in the
    /// name lookup's order, computed once per pass.
    fn owners_named(
        &self,
        language: Language,
        name: &str,
        compute: impl FnOnce() -> Vec<Arc<Node>>,
    ) -> Arc<Vec<Arc<Node>>> {
        memo_or(&self.owners, (language, name.to_string()), || {
            Arc::new(compute())
        })
    }

    /// The supertypes the resolved edges of the type `id` lead to, read
    /// once per pass: the wiring references are persisted before the calls
    /// that read them are resolved, so they do not change while one is.
    pub(crate) fn ancestry(
        &self,
        id: &str,
        compute: impl FnOnce() -> crate::enclosing_members::Ancestry,
    ) -> Arc<crate::enclosing_members::Ancestry> {
        memo_or_str(&self.ancestries, id, || Arc::new(compute()))
    }

    /// Whether the head of the type `id` names a supertype, read once per
    /// pass.
    pub(crate) fn declares_supertype(&self, id: &str, compute: impl FnOnce() -> bool) -> bool {
        memo_or_str(&self.declares_supertype, id, compute)
    }

    /// The lines of the JVM property the node `id` is filed under, computed
    /// once per pass.
    fn property_scope(
        &self,
        id: &str,
        compute: impl FnOnce() -> Option<(i64, i64)>,
    ) -> Option<(i64, i64)> {
        memo_or_str(&self.property_scopes, id, compute)
    }

    /// The nodes named `name`, as `nodes` lists them, each with its
    /// [`CandidateReach`] once read: a pass reads every reference of a name
    /// against the same candidates (W5-08).
    fn named_candidates(
        &self,
        name: &str,
        nodes: impl FnOnce() -> Vec<Arc<Node>>,
    ) -> Arc<NamedCandidates> {
        memo_or_str(&self.named, name, || {
            Arc::new(
                nodes()
                    .into_iter()
                    .map(|node| (node, CandidateReach::default()))
                    .collect(),
            )
        })
    }
}

/// Languages whose calls are JS/TS calls (upstream `JS_FAMILY`): Vue, Svelte
/// and Astro components' scripts and template expressions included, so a
/// bare `t('key')` in a `.vue` file resolves lexically exactly as in a `.ts`
/// one (upstream #2128).
pub(crate) fn is_js_family(language: Language) -> bool {
    is_js_ts(language) || matches!(language, Language::Vue | Language::Svelte | Language::Astro)
}

/// The four script languages themselves (upstream `JS_TS`), for the rules
/// upstream keeps to them: `this.<field>` and `this.#field` calls and
/// call-result receivers.
pub(crate) fn is_js_ts(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript | Language::Tsx | Language::JavaScript | Language::Jsx
    )
}

/// Method names that require receiver evidence before a JS/TS call links to
/// project code (`JS_BUILTIN_METHODS`, upstream v1.6.1 #1987): Array / typed
/// array and collection, String, Promise, Function, EventTarget /
/// EventEmitter and iterator methods, and fetch's Response / Request / Blob
/// bodies (upstream #2177). Sorted for binary search.
const JS_BUILTIN_METHODS: [&str; 108] = [
    "add",
    "addEventListener",
    "addListener",
    "apply",
    "arrayBuffer",
    "at",
    "bind",
    "blob",
    "call",
    "catch",
    "charAt",
    "charCodeAt",
    "clear",
    "codePointAt",
    "concat",
    "copyWithin",
    "delete",
    "dispatchEvent",
    "drop",
    "emit",
    "endsWith",
    "entries",
    "eventNames",
    "every",
    "fill",
    "filter",
    "finally",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "forEach",
    "formData",
    "get",
    "getMaxListeners",
    "has",
    "includes",
    "indexOf",
    "join",
    "json",
    "keys",
    "lastIndexOf",
    "listenerCount",
    "listeners",
    "localeCompare",
    "map",
    "match",
    "matchAll",
    "next",
    "normalize",
    "off",
    "on",
    "once",
    "padEnd",
    "padStart",
    "pop",
    "prependListener",
    "prependOnceListener",
    "push",
    "rawListeners",
    "reduce",
    "reduceRight",
    "removeAllListeners",
    "removeEventListener",
    "removeListener",
    "repeat",
    "replace",
    "replaceAll",
    "return",
    "reverse",
    "search",
    "set",
    "setMaxListeners",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "split",
    "startsWith",
    "subarray",
    "substr",
    "substring",
    "take",
    "text",
    "then",
    "throw",
    "toArray",
    "toLocaleLowerCase",
    "toLocaleString",
    "toLocaleUpperCase",
    "toLowerCase",
    "toReversed",
    "toSorted",
    "toSpliced",
    "toString",
    "toUpperCase",
    "trim",
    "trimEnd",
    "trimLeft",
    "trimRight",
    "trimStart",
    "unshift",
    "valueOf",
    "values",
    "with",
];

fn is_js_builtin_method(name: &str) -> bool {
    JS_BUILTIN_METHODS.binary_search(&name).is_ok()
}

/// Languages whose file boundary follows ESM-style import/export semantics.
/// ArkTS participates in module visibility even though the narrower JS call
/// inference gates deliberately exclude it (upstream #1719).
pub(crate) fn is_esm_module_family(language: Language) -> bool {
    is_js_ts(language) || language == Language::ArkTs
}

/// A JS/TS/ArkTS file containing an import statement but no export is a sealed
/// module: none of its bindings can be named from another file. Classic scripts,
/// CommonJS modules, local export clauses, and ambient globals remain visible
/// (`isSealedModule`, upstream v1.6.1).
///
/// Cheapest disqualifiers first, as upstream orders them: an exported node
/// (answered without reading the file), then the raw text's `import` and
/// CommonJS markers, and only then the comment- and string-blanked view — a
/// template literal spelling `import fake from "fake"` is data, not an import.
/// The decision is memoised per file for the resolution pass.
fn is_sealed_js_module(file_path: &str, context: &dyn ResolutionContext) -> bool {
    if context.file_has_exported_node(file_path) {
        return false;
    }
    let Some(facts) = context.source_facts(file_path) else {
        return false;
    };
    facts.js_sealed_module(is_sealed_by_text)
}

/// The text half of [`is_sealed_js_module`]: an `import` statement and no
/// `export`, in a file with no CommonJS export.
pub(crate) fn is_sealed_by_text(facts: &crate::source_facts::SourceFacts) -> bool {
    let source = facts.source();
    if !source.contains("import") {
        return false;
    }
    // CommonJS assignments can execute inside template interpolations,
    // which the blanked view hides, so this exemption reads raw source.
    if cjs_export_marker().is_match(source) {
        return false;
    }
    facts.with_ts_blanked(|code| {
        js_import_marker().is_match(code) && !js_export_marker().is_match(code)
    })
}

/// A line-initial `import` statement (`HAS_IMPORT_STATEMENT`).
pub(crate) fn js_import_marker() -> &'static Regex {
    static HAS_IMPORT: OnceLock<Regex> = OnceLock::new();
    HAS_IMPORT.get_or_init(|| Regex::new(r#"(?m)^[ \t]*import[\s{*'"]"#).expect("js import marker"))
}

/// A line-initial `export` or `declare global` (`HAS_ESM_EXPORT`).
pub(crate) fn js_export_marker() -> &'static Regex {
    static HAS_EXPORT: OnceLock<Regex> = OnceLock::new();
    HAS_EXPORT.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*export[\s{*]|^[ \t]*declare\s+global(?-u:\b)")
            .expect("js export marker")
    })
}

/// `module.exports` or `exports.x` / `exports[…]` (`HAS_CJS_EXPORT`).
pub(crate) fn cjs_export_marker() -> &'static Regex {
    static HAS_CJS_EXPORT: OnceLock<Regex> = OnceLock::new();
    HAS_CJS_EXPORT.get_or_init(|| {
        Regex::new(r"(?-u:\b)module\.exports(?-u:\b)|(?-u:\b)exports\s*[.\[]")
            .expect("CommonJS export marker")
    })
}

/// Whether `candidate` is a top-level binding of an ES module that the module
/// does not export (upstream #2162 `isUnexportedModuleBinding`): declared
/// without `export` and absent from its `export { … }`, `export default x`
/// and `export default { … }` lists, so no other file can name it. The
/// sealed-module rule covers files that export nothing; this is the same
/// boundary per symbol. Classic scripts, CommonJS, `declare global` and
/// `.d.ts` files, members of a class or namespace (qualified names), and
/// anything not declared by a statement of its own (an object literal's
/// member, `proto.x = function x() {}`) are exempt.
fn is_unexported_module_binding(candidate: &Node, context: &dyn ResolutionContext) -> bool {
    if candidate.is_exported
        || !matches!(
            candidate.kind,
            NodeKind::Function
                | NodeKind::Variable
                | NodeKind::Constant
                | NodeKind::Class
                | NodeKind::Interface
                | NodeKind::TypeAlias
                | NodeKind::Enum
                | NodeKind::Component
        )
        || candidate.qualified_name.contains("::")
        || [".d.ts", ".d.cts", ".d.mts"]
            .iter()
            .any(|suffix| candidate.file_path.ends_with(suffix))
    {
        return false;
    }
    let Some(facts) = context.source_facts(&candidate.file_path) else {
        return false;
    };
    let Some(exported) = facts.js_module_exports(read_module_exports) else {
        return false;
    };
    if exported.contains(&candidate.name) {
        return false;
    }
    let Some(line) = usize::try_from(candidate.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .and_then(|index| facts.raw_line(index))
    else {
        return false;
    };
    static OWN_EXPORT: OnceLock<Regex> = OnceLock::new();
    static DECLARATION: OnceLock<Regex> = OnceLock::new();
    // Its own line says `export` (a node's flag can miss a form).
    if OWN_EXPORT
        .get_or_init(|| Regex::new(r"^\s*export(?-u:\b)").expect("export line"))
        .is_match(line)
    {
        return false;
    }
    // Only a declaration statement is a module binding: an object literal's
    // member (a zustand store action `setZipUri: (v) => set(…)`) is reached
    // through the object, and so is `proto.x = function x() {}`.
    DECLARATION
        .get_or_init(|| {
            Regex::new(
                r"^\s*(?:declare\s+)?(?:async\s+)?(?:function\*?|const|let|var|(?:abstract\s+)?class|interface|type|enum)\s",
            )
            .expect("declaration line")
        })
        .is_match(line)
}

/// The names an ES module's export lists name, or `None` for a file that is
/// no ES module (no `import` / `export`, CommonJS, or `declare global`).
pub(crate) fn read_module_exports(
    facts: &crate::source_facts::SourceFacts,
) -> Option<HashSet<String>> {
    facts.with_ts_blanked(|code| module_exports_in(facts.source(), code))
}

/// [`read_module_exports`] over the file's `source` and its blanked `code`.
fn module_exports_in(source: &str, code: &str) -> Option<HashSet<String>> {
    static EXPORT_LIST: OnceLock<Regex> = OnceLock::new();
    static EXPORT_DEFAULT_NAME: OnceLock<Regex> = OnceLock::new();
    static EXPORT_DEFAULT_OBJECT: OnceLock<Regex> = OnceLock::new();
    static DECLARE_GLOBAL: OnceLock<Regex> = OnceLock::new();
    static AS: OnceLock<Regex> = OnceLock::new();
    static IDENTIFIER: OnceLock<Regex> = OnceLock::new();
    let module = (js_import_marker().is_match(code) || js_export_marker().is_match(code))
        && !cjs_export_marker().is_match(source)
        && !DECLARE_GLOBAL
            .get_or_init(|| {
                Regex::new(r"(?-u:\b)declare\s+global(?-u:\b)").expect("declare global")
            })
            .is_match(code);
    if !module {
        return None;
    }
    let mut names = HashSet::new();
    let export_list = EXPORT_LIST.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*export\s+(?:type\s+)?\{([^}]*)\}").expect("export list")
    });
    let alias = AS.get_or_init(|| Regex::new(r"\s+as\s+").expect("export alias"));
    for captures in export_list.captures_iter(source) {
        for item in captures[1].split(',') {
            let item = item.trim();
            let item = item
                .strip_prefix("type")
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map_or(item, str::trim_start);
            let local = alias.split(item).next().unwrap_or(item).trim();
            if !local.is_empty() {
                names.insert(local.to_string());
            }
        }
    }
    let export_default_name = EXPORT_DEFAULT_NAME.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*export\s+(?:default|=)\s+([A-Za-z_$][0-9A-Za-z_$]*)\s*;?\s*$")
            .expect("export default name")
    });
    for captures in export_default_name.captures_iter(source) {
        names.insert(captures[1].to_string());
    }
    // `export default { getAdapter, adapters: known }` exposes its shorthand
    // and value names; so does a `return { getDefaultActivityRoute, … }` (a
    // composable hands the function out through its result, upstream #2163).
    let export_default_object = EXPORT_DEFAULT_OBJECT.get_or_init(|| {
        Regex::new(r"(?m)^[ \t]*export\s+default\s+\{([^}]*)\}|(?-u:\b)return\s*\{([^{}]*)\}")
            .expect("export default object")
    });
    let identifier = IDENTIFIER
        .get_or_init(|| Regex::new(r"^\s*([A-Za-z_$][0-9A-Za-z_$]*)\s*$").expect("identifier"));
    for captures in export_default_object.captures_iter(code) {
        let Some(items) = captures.get(1).or_else(|| captures.get(2)) else {
            continue;
        };
        for item in items.as_str().split(',') {
            let value = item.rsplit(':').next().unwrap_or(item);
            if let Some(id) = identifier.captures(value) {
                names.insert(id[1].to_string());
            }
        }
    }
    Some(names)
}

/// Post-pipeline visibility gate for JS/TS name targets (`isCrossFileReachable`,
/// upstream v1.6.1). Applying this after a strategy chooses its target avoids
/// promoting an unrelated runner-up.
pub(crate) fn is_js_name_target_visible(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.reference_kind == EdgeKind::Calls
        && is_esm_module_family(candidate.language)
        && matches!(candidate.kind, NodeKind::Constant | NodeKind::Variable)
        && is_json_require_signature(candidate.signature.as_deref().unwrap_or(""))
    {
        // `const data = require('./data.json')` names a JSON value; it is
        // never callable.
        return false;
    }
    candidate.file_path == reference.file_path
        || !is_esm_module_family(candidate.language)
        || !is_sealed_js_module(&candidate.file_path, context)
}

/// The name-match half of upstream's `isCrossFileReachable` (#2162): an ES
/// module's top-level binding it does not export is no other file's to
/// name. Import resolution still reaches it through what the module does
/// export (`UploadApi.localHelper()` through a default-exported object).
pub(crate) fn is_name_match_reachable(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    candidate.file_path == reference.file_path
        || !is_esm_module_family(candidate.language)
        || !is_unexported_module_binding(candidate, context)
}

/// `^=\s*require\s*\(\s*(['"])[^'"]+\.json\1\s*\)\s*;?\s*$` (upstream), with
/// the back-reference spelled out per quote.
fn is_json_require_signature(signature: &str) -> bool {
    static JSON_REQUIRE: OnceLock<[Regex; 2]> = OnceLock::new();
    JSON_REQUIRE
        .get_or_init(|| {
            [
                Regex::new(r#"^=\s*require\s*\(\s*'[^'"]+\.json'\s*\)\s*;?\s*$"#)
                    .expect("single-quoted JSON require"),
                Regex::new(r#"^=\s*require\s*\(\s*"[^'"]+\.json"\s*\)\s*;?\s*$"#)
                    .expect("double-quoted JSON require"),
            ]
        })
        .iter()
        .any(|pattern| pattern.is_match(signature))
}

/// Keywords after which a name starts an expression, so the call that follows
/// has no receiver (`BARE_CALL_KEYWORDS`, upstream v1.6.1; `go`/`defer` are the
/// Go statement forms, `do` a braceless `do` body's, upstream #2592).
const BARE_CALL_KEYWORDS: [&str; 19] = [
    "return",
    "await",
    "yield",
    "typeof",
    "void",
    "new",
    "else",
    "case",
    "throw",
    "in",
    "of",
    "instanceof",
    "go",
    "defer",
    // Go: `if T(x)`, `for range f()` (upstream #2408).
    "if",
    "switch",
    "for",
    "range",
    "do",
];

fn is_ascii_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

/// Whether a `calls` ref is RECEIVER-LESS — `serialize(x)`, not
/// `this.serialize(x)` / `obj.serialize(x)` (`isReceiverLessCall`, upstream
/// v1.6.1). The extractor emits `this.m()` and `pkg.F().M()` under the bare
/// member name, so the receiver is read back from the call site's own line:
/// the text at the ref's column must start with the name, be followed by a
/// call opener (`(`, `<`, or an optional call's `?.(`), and be preceded by
/// nothing, an operator/opener, or one of [`BARE_CALL_KEYWORDS`].
///
/// Unlike upstream, the opener may sit on a following line: JavaScript's
/// automatic semicolon insertion never splits `finish\n()`, so that is a real
/// bare call. (Go inserts a semicolon after a line-final identifier, so no Go
/// call takes that shape.)
///
/// In the JS family a `)` right before the name is a receiver's end only
/// where no statement's head closes there: `if (e.key === "Escape")
/// setOpen(false)`, `for (…) f()`, a head that wraps lines or holds a `)` in
/// a string, is followed by a bare call (upstream #2592). KEEP-RUST:
/// upstream reads every such `)` as a head's; Rust pairs it with its `(`
/// and reads a head only after `if`, `while`, `for` or `with`
/// ([`crate::js_call_scope::closes_statement_head`]).
fn is_receiver_less_call(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    if reference.reference_kind != EdgeKind::Calls || reference.reference_name.contains('.') {
        return false;
    }
    let Some(line_index) = (reference.line as usize).checked_sub(1) else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(line) = facts.raw_line(line_index) else {
        return false;
    };
    let name = reference.reference_name.as_str();
    let column = reference.column.max(0) as usize;
    if column > line.len() || !line.is_char_boundary(column) || !line[column..].starts_with(name) {
        return false;
    }
    let Some(line_start) = facts.lines().raw_line_start(line_index) else {
        return false;
    };
    let after =
        facts.source()[line_start + column + name.len()..].trim_start_matches(char::is_whitespace);
    // An optional call's `?.(` opens a call too (upstream #2240).
    let after = after
        .strip_prefix("?.")
        .map_or(after, |rest| rest.trim_start_matches(char::is_whitespace));
    if !after.starts_with('(')
        && !after.starts_with('<')
        && !(is_js_family(reference.language)
            && is_peeled_js_callee_tail(&line[column + name.len()..]))
    {
        return false;
    }
    let before = line[..column].trim_end_matches(char::is_whitespace);
    let Some(tail) = before.chars().next_back() else {
        return true;
    };
    if !(is_ascii_word_char(tail) || matches!(tail, '.' | '$' | ']' | ')')) {
        return true;
    }
    // Nor is a spread's or a rest's `...` a member access: `{...register(
    // 'email')}` calls `register` as bare as `register('email')` does
    // (upstream #3352).
    if before.ends_with("...") && is_js_family(reference.language) {
        return true;
    }
    if tail == ')'
        && is_js_family(reference.language)
        && crate::js_call_scope::scope_file(&reference.file_path, context).is_some_and(|file| {
            crate::js_call_scope::closes_statement_head(&file, line_start + before.len() - 1)
        })
    {
        return true;
    }
    let word_len = before
        .bytes()
        .rev()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count();
    BARE_CALL_KEYWORDS.contains(&&before[before.len() - word_len..])
}

/// Whether `rest`, the line after a JS/TS callee's name, goes on inside a
/// wrapper the extractor reads through, `fn!()`, `(fn)()`, `(fn as F)()` or
/// `(fn satisfies F)()`, whose reference sits at the name as a plain call's
/// does (upstream `JS_PEELED_CALLEE_TAIL`, #2742): `\s*[!)]`, or `as` or
/// `satisfies` as a word after whitespace.
fn is_peeled_js_callee_tail(rest: &str) -> bool {
    let trimmed = rest.trim_start_matches(char::is_whitespace);
    if trimmed.starts_with(['!', ')']) {
        return true;
    }
    trimmed.len() < rest.len()
        && ["as", "satisfies"].iter().any(|keyword| {
            trimmed.strip_prefix(keyword).is_some_and(|tail| {
                !tail.starts_with(|ch: char| is_ascii_word_char(ch) || ch == '$')
            })
        })
}

/// Whether the line of a bare reference shows no receiver before its name
/// (upstream `hasNoReceiverOnLine`, #2091): the name at the reference's
/// column, or ending there, else its first `name(` on the line, has no `.`
/// before it. A name not on its line at all is a link of a chain written
/// across lines. Read case-insensitively, as upstream reads it.
pub(crate) fn has_no_receiver_on_line(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(index) = usize::try_from(reference.line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return true;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return true;
    };
    let Some(line) = facts.raw_line(index) else {
        return true;
    };
    let lower = line.to_ascii_lowercase();
    let name = reference.reference_name.to_ascii_lowercase();
    let column = usize::try_from(reference.column).unwrap_or(0);
    let named_at = |start: usize| {
        lower
            .get(start..)
            .is_some_and(|rest| rest.starts_with(&name))
    };
    let start = if named_at(column) {
        Some(column)
    } else if column >= name.len() && named_at(column - name.len()) {
        Some(column - name.len())
    } else {
        first_call_of(&lower, &name)
    };
    let Some(start) = start else {
        return false;
    };
    !line[..start]
        .trim_end_matches(codegraph_core::generated_header::is_js_whitespace)
        .ends_with('.')
}

/// The offset of the first `name(` in `line` that no word character or `$`
/// precedes (upstream's `(?<![\w$])name\s*\(`).
fn first_call_of(line: &str, name: &str) -> Option<usize> {
    if name.is_empty() {
        return None;
    }
    line.char_indices().map(|(at, _)| at).find(|&at| {
        if !line[at..].starts_with(name) {
            return false;
        }
        let free = line[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !(is_ascii_word_char(before) || before == '$'));
        free && line[at + name.len()..]
            .trim_start_matches(codegraph_core::generated_header::is_js_whitespace)
            .starts_with('(')
    })
}

/// A receiver-less JS/TS call can never bind to a method (#1714).
pub(crate) fn is_bare_js_call(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    is_js_family(reference.language) && is_receiver_less_call(reference, context)
}

/// A receiver-less Go call — a func parameter, a local func value, a
/// package-level function — is never a method, in its own package or in one
/// the file does not import (#1857, upstream `isBareGoCall`).
fn is_bare_go_call(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    reference.language == Language::Go && is_receiver_less_call(reference, context)
}

/// Whether a Go reference's name is written bare, so that Go reads it from
/// the reference's own package (upstream `isGoBareName`, #2408): a type `Node`
/// (variadic `...Node` too), a composite literal `&Event{}`, a call
/// `Walk(v, n)` or a conversion `(*Block)(pb)`. Not `parser.Node` or
/// `...chunks.Meta`, written through an import, nor a name reached through a
/// value: `err[i].Error()`, a `.String()` chained onto the line above.
pub(crate) fn is_go_bare_name(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let name = reference.reference_name.as_str();
    if reference.language != Language::Go || !is_go_identifier(name) {
        return false;
    }
    if reference.reference_kind == EdgeKind::Calls && is_receiver_less_call(reference, context) {
        return true;
    }
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(line) = usize::try_from(reference.line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .and_then(|index| facts.raw_line(index))
    else {
        return false;
    };
    let column = usize::try_from(reference.column.max(0)).unwrap_or(0);
    let Some(rest) = line.get(column..) else {
        return false;
    };
    // A call's column is its expression's: only a conversion's parenthesized
    // type is still bare there.
    if reference.reference_kind == EdgeKind::Calls {
        let Some(inner) = rest.strip_prefix('(') else {
            return false;
        };
        let inner = inner.trim_start();
        let inner = inner.strip_prefix('*').unwrap_or(inner).trim_start();
        let Some(after) = inner.strip_prefix(name) else {
            return false;
        };
        return after
            .trim_start()
            .strip_prefix(')')
            .is_some_and(|after| after.trim_start().starts_with('('));
    }
    if rest.starts_with(name) {
        let before = line[..column].trim_end();
        return !before.ends_with('.') || before.ends_with("...");
    }
    // A name recorded away from its spelling (a route's handler, at the start
    // of its line): its spelling there, outside strings.
    let code = blank_go_strings(line);
    code.match_indices(name).any(|(at, _)| {
        let free = code[..at]
            .bytes()
            .next_back()
            .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.'));
        free && code[at + name.len()..]
            .bytes()
            .next()
            .is_none_or(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_'))
    })
}

fn is_go_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// `line` with the contents of its Go string literals blanked (upstream's
/// `/"(?:[^"\\]|\\.)*"|`[^`]*`/g` replaced by spaces).
fn blank_go_strings(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        match c {
            '"' => {
                let mut literal = String::from('"');
                let mut closed = false;
                while let Some((_, next)) = chars.next() {
                    literal.push(next);
                    if next == '\\' {
                        if let Some((_, escaped)) = chars.next() {
                            literal.push(escaped);
                        }
                    } else if next == '"' {
                        closed = true;
                        break;
                    }
                }
                if closed {
                    out.extend(std::iter::repeat_n(' ', literal.chars().count()));
                } else {
                    out.push_str(&literal);
                }
            }
            '`' => {
                let mut literal = String::from('`');
                let mut closed = false;
                for (_, next) in chars.by_ref() {
                    literal.push(next);
                    if next == '`' {
                        closed = true;
                        break;
                    }
                }
                if closed {
                    out.extend(std::iter::repeat_n(' ', literal.chars().count()));
                } else {
                    out.push_str(&literal);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Whether a receiver written as `Name` is a type in `language`'s conventions
/// (upstream #2166 `namesExternalType`). Not in Go (an exported package
/// variable is `FormPost`), nor C, C++ (CUDA and Metal included) or Rust
/// (their type paths use `::`); in Pascal every identifier is capitalized, so only Delphi's type
/// prefixes (`TFoo`, `EFoo`, `IFoo`) and `Exception` count.
fn names_external_type(receiver: &str, language: Language) -> bool {
    let mut bytes = receiver.bytes();
    if !bytes.next().is_some_and(|first| first.is_ascii_uppercase())
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return false;
    }
    if language == Language::Pascal {
        let prefixed = receiver.len() >= 2
            && matches!(receiver.as_bytes()[0], b'T' | b'E' | b'I')
            && receiver.as_bytes()[1].is_ascii_uppercase();
        return prefixed || receiver == "Exception";
    }
    // Rust: `Vec::new()`, `String::from(…)`, `Default::default()` — but
    // `Self::` is the impl's own type, and a SCREAMING_CASE receiver
    // (`REQ_ID.scope(…)`) a static (upstream #2177).
    if language == Language::Rust {
        return receiver != "Self" && receiver.bytes().any(|byte| byte.is_ascii_lowercase());
    }
    // CUDA and Metal sources are extracted as C++.
    !matches!(language, Language::Go | Language::C | Language::Cpp)
}

/// A class, struct, union or interface, or a Scala `object` (upstream
/// `isMethodOwnerKind`).
fn is_method_owner(node: &Node) -> bool {
    matches!(
        node.kind,
        NodeKind::Class | NodeKind::Struct | NodeKind::Union | NodeKind::Interface
    ) || crate::types::is_scala_singleton(node)
}

/// A type name that reads as a type (capitalized) yet names no class,
/// struct or interface of the reference's language family the project
/// declares: one from outside the project (upstream #2169).
fn is_undeclared_type_name(
    type_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    type_name.starts_with(|c: char| c.is_ascii_uppercase())
        && !nodes_named(context, type_name)
            .iter()
            .any(|n| is_method_owner(n) && same_language_family(n.language, reference.language))
}

/// Is `word` one of [`CPP_NON_TYPE_TOKENS`]?
pub(crate) fn is_cpp_non_type_token(word: &str) -> bool {
    CPP_NON_TYPE_TOKENS.contains(&word)
}

/// Words that end a C++ declarator scan without naming a type (upstream
/// `CPP_NON_TYPE_TOKENS`).
const CPP_NON_TYPE_TOKENS: &[&str] = &[
    "return",
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "default",
    "break",
    "continue",
    "goto",
    "throw",
    "new",
    "delete",
    "co_await",
    "co_yield",
    "co_return",
    "static_cast",
    "const_cast",
    "dynamic_cast",
    "reinterpret_cast",
    "sizeof",
    "alignof",
    "typeid",
    "and",
    "or",
    "not",
    "xor",
];

/// The type a C++ declared type names, as upstream's `normalizeCppTypeName`
/// reads it: [`normalize_cpp_type_name`]'s reading, its last `::` segment
/// kept (`const SkipList<Key, Comparator>&` → `SkipList`).
fn cpp_declared_type_name(declared: &str) -> Option<String> {
    normalize_cpp_type_name(declared)
        .map(|normalized| cpp_last_segment(&normalized).trim().to_string())
}

/// The simple name of the type a member belongs to: the last `::` / `.`
/// segment before the member's own (`THorseCore` of `THorseCore::Get`).
fn member_owner_name(qualified_name: &str) -> &str {
    let Some(cut) = qualified_name.rfind("::").filter(|&cut| cut > 0) else {
        return "";
    };
    qualified_name[..cut]
        .rsplit("::")
        .next()
        .and_then(|segment| segment.rsplit('.').next())
        .unwrap_or_default()
}

/// A method named `name` on a supertype of the walk's classes, nearest
/// first, at most five levels up (upstream #2180 `inheritedClassMethod`):
/// the first declaration the walk visits with such a method.
fn inherited_class_method(
    walk: &Mutex<SupertypeWalk>,
    name: &str,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    // Only a declaration some method of the name names as its owner can hold
    // it: the others' files are not read (W5-08).
    let owners = context.name_matcher_tables().method_owners(name, || {
        nodes_named(context, name)
            .iter()
            .filter(|node| node.kind == NodeKind::Method)
            .map(|node| member_owner_name(&node.qualified_name).to_string())
            .collect()
    });
    if owners.is_empty() {
        return None;
    }
    let mut walk = walk.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let method = |decl: &Arc<Node>| {
        if !owners.contains(decl.name.as_str()) {
            return None;
        }
        context
            .file_methods(&decl.file_path)
            .method_of(&decl.name, name)
    };
    if let Some(found) = walk.visited.iter().find_map(method) {
        return Some(found);
    }
    loop {
        let from = walk.visited.len();
        if !walk.step(context) {
            return None;
        }
        if let Some(found) = walk.visited[from..].iter().find_map(method) {
            return Some(found);
        }
    }
}

/// The walk of upstream #2180 from the classes of one language and name,
/// level by level up to five: each class's declared supertypes, each name's
/// declarations of the class's language that own methods, every declaration
/// once. The walk stops at the first declaration with the method it looks
/// for; the declarations it visits before that are the same, in the same
/// order, whatever the method, so the declarations visited so far serve
/// every method name's search, and a search that finds none there carries
/// the walk on, one class at a time, as far as it needs (W5-08).
#[derive(Debug)]
pub(crate) struct SupertypeWalk {
    /// The declarations visited so far, in the walk's order.
    visited: Vec<Arc<Node>>,
    seen: std::collections::HashSet<String>,
    /// The languages and supertype names the walk has taken the
    /// declarations of: every declaration of one met again is seen already.
    expanded: std::collections::HashSet<(Language, String)>,
    /// The level being expanded, the next of its classes, and the next level.
    frontier: Vec<Arc<Node>>,
    cursor: usize,
    next: Vec<Arc<Node>>,
    level: usize,
}

impl SupertypeWalk {
    fn new(classes: Vec<Arc<Node>>) -> Self {
        Self {
            visited: Vec::new(),
            seen: classes.iter().map(|class| class.id.clone()).collect(),
            expanded: std::collections::HashSet::new(),
            frontier: classes,
            cursor: 0,
            next: Vec::new(),
            level: 0,
        }
    }

    /// Expand the next class: its supertypes' declarations join the visited
    /// ones. `false` once the walk is done.
    fn step(&mut self, context: &dyn ResolutionContext) -> bool {
        let tables = context.name_matcher_tables();
        if self.cursor == self.frontier.len() {
            self.level += 1;
            self.frontier = std::mem::take(&mut self.next);
            self.cursor = 0;
        }
        if self.level >= 5 || self.frontier.is_empty() {
            return false;
        }
        let class = Arc::clone(&self.frontier[self.cursor]);
        self.cursor += 1;
        for supertype in crate::class_heads::declared_supertypes(&class, context) {
            // A name's declarations of the language, once taken, are all
            // seen: the name met again adds none.
            let key = (class.language, supertype);
            if self.expanded.contains(&key) {
                continue;
            }
            let supertype = &key.1;
            // The name's declarations of the class's language that own
            // methods, in the name lookup's order, read once per pass.
            let owners = tables.owners_named(class.language, supertype, || {
                nodes_named(context, supertype)
                    .into_iter()
                    .filter(|decl| decl.language == class.language && is_method_owner(decl))
                    .collect()
            });
            for decl in owners.iter() {
                if !self.seen.insert(decl.id.clone()) {
                    continue;
                }
                self.visited.push(Arc::clone(decl));
                self.next.push(Arc::clone(decl));
            }
            self.expanded.insert(key);
        }
        true
    }
}

/// A request handler the web framework dispatches to: a Django / DRF /
/// Flask view's `get` / `post` / …, a controller's `index` / `store` /
/// `update` / `destroy` (upstream #2175 `DISPATCHED_OWNER` /
/// `DISPATCHED_ACTIONS`). Nothing calls one through an instance by name.
fn is_dispatched_handler(method: &Node) -> bool {
    const ACTIONS: [&str; 17] = [
        "get",
        "post",
        "put",
        "patch",
        "delete",
        "head",
        "options",
        "index",
        "show",
        "store",
        "update",
        "destroy",
        "create",
        "edit",
        "list",
        "retrieve",
        "partial_update",
    ];
    const OWNERS: [&str; 6] = [
        "View",
        "ViewSet",
        "APIView",
        "Controller",
        "Endpoint",
        "ViewMixin",
    ];
    ACTIONS.contains(&method.name.as_str()) && {
        let owner = member_owner_name(&method.qualified_name);
        OWNERS.iter().any(|suffix| owner.ends_with(suffix))
    }
}

/// A test double's word: Fake…, Mock…, Mocked…, Stub…, Dummy…, Spy… (upstream
/// `TEST_DOUBLE_OWNER`, matched per split word).
fn is_test_double_word(word: &str) -> bool {
    ["fake", "mock", "mocked", "stub", "dummy", "spy"]
        .iter()
        .any(|double| word.eq_ignore_ascii_case(double))
}

/// The link of a dotted receiver its value is named after: the last, or for a
/// constant (`InitializationPhase.CONTROLLERS`) the type it belongs to
/// (upstream `receiverLink`).
fn receiver_link(receiver: &str) -> &str {
    let mut links = receiver.rsplit('.');
    let last = links.next().unwrap_or(receiver);
    let constant = last.len() >= 2
        && last.starts_with(|c: char| c.is_ascii_uppercase())
        && last
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    match links.next() {
        Some(owner) if constant => owner,
        _ => last,
    }
}

/// Methods of .NET's base types, collections, streams, strings, LINQ and
/// reflection (upstream #2171 `CSHARP_STD_METHODS`): names a project type
/// overrides or wraps, which a call through an untyped receiver means only
/// when the receiver is named after the owner.
const CSHARP_STD_METHODS: [&str; 108] = [
    "ToString",
    "Equals",
    "GetHashCode",
    "GetType",
    "CompareTo",
    "Add",
    "AddRange",
    "Remove",
    "RemoveAt",
    "RemoveAll",
    "Contains",
    "ContainsKey",
    "ContainsValue",
    "Clear",
    "Insert",
    "IndexOf",
    "CopyTo",
    "ToArray",
    "ToList",
    "ToDictionary",
    "GetEnumerator",
    "MoveNext",
    "Reset",
    "TryGetValue",
    "GetValueOrDefault",
    "TryAdd",
    "Write",
    "WriteLine",
    "WriteAsync",
    "WriteLineAsync",
    "Read",
    "ReadAsync",
    "ReadLine",
    "ReadToEnd",
    "Flush",
    "FlushAsync",
    "Close",
    "Dispose",
    "DisposeAsync",
    "Parse",
    "TryParse",
    "Format",
    "Join",
    "Split",
    "Replace",
    "Substring",
    "Trim",
    "TrimStart",
    "TrimEnd",
    "StartsWith",
    "EndsWith",
    "ToUpper",
    "ToLower",
    "ToUpperInvariant",
    "ToLowerInvariant",
    "Select",
    "Where",
    "First",
    "FirstOrDefault",
    "Single",
    "SingleOrDefault",
    "Last",
    "LastOrDefault",
    "Any",
    "All",
    "Count",
    "Sum",
    "Max",
    "Min",
    "OrderBy",
    "OrderByDescending",
    "GroupBy",
    "Skip",
    "Take",
    "Distinct",
    "Concat",
    "Cast",
    "OfType",
    "Aggregate",
    "Invoke",
    "DynamicInvoke",
    "GetMethod",
    "GetProperty",
    "GetField",
    "GetConstructor",
    "GetCustomAttributes",
    "GetGenericArguments",
    "MakeGenericType",
    "IsAssignableFrom",
    "ConfigureAwait",
    "Wait",
    "ContinueWith",
    "Append",
    "AppendLine",
    "Peek",
    "Push",
    "Pop",
    "Enqueue",
    "Dequeue",
    "HasFlag",
    "Find",
    "FindAll",
    "ForEach",
    "Sort",
    "Reverse",
    "Clone",
    "Seek",
    "SetLength",
];

/// The standard-library method names of a language whose untyped-receiver
/// guesses need the receiver to name the owner (upstream #2171
/// `stdMethodNames`, without Go's set, which W4-GO-03 brings).
fn is_std_method_name(language: Language, name: &str) -> bool {
    match language {
        Language::CSharp => CSHARP_STD_METHODS.contains(&name),
        Language::Rust => is_rust_std_method(name),
        Language::Kotlin => crate::kotlin_scope::is_kotlin_std_method(name),
        Language::Go => crate::go_calls::is_go_std_method(name),
        Language::Dart => crate::dart_scope::DART_STD_METHODS.contains(&name),
        _ => false,
    }
}

/// Whether a receiver is named after the owner of `method`, for a Dart
/// extension's member the type it is `on` (upstream #2207
/// `receiverNamesOwner`): getx's `ext.endsWith(".avi")` on a String shares a
/// word with `RxStringExt`, none with its `Rx<String>`.
fn receiver_names_owner(receiver: &str, method: &Node, context: &dyn ResolutionContext) -> bool {
    // A Go receiver must name the owner type itself, case and a trailing
    // number aside (`id` an `ID`, `urlsMap` a `URLsMap`): a shared word is
    // what every `err` has with an `…Err` type, every `ctx` with a `valCtx`
    // (upstream #2664).
    if method.language == Language::Go {
        let Some((owner_qualified, _)) = method.qualified_name.rsplit_once("::") else {
            return false;
        };
        let owner = context.name_matcher_tables().owner_words(owner_qualified);
        return crate::kotlin_scope::names_owner_type(receiver, &owner);
    }
    if let Some(qualified_name) = crate::dart_scope::dart_receiver_owner(method, context) {
        let on = Node {
            qualified_name,
            ..method.clone()
        };
        return crate::kotlin_scope::shares_receiver_word(receiver, &on);
    }
    // The owner's words, read once per pass: a standard name's call weighs
    // every method of the name.
    let Some((owner_qualified, _)) = method.qualified_name.rsplit_once("::") else {
        return false;
    };
    let owner = context.name_matcher_tables().owner_words(owner_qualified);
    crate::kotlin_scope::shares_owner_word(receiver, &owner)
}

/// A method of a test double (`MockedResponse`, `_FakeHTTPResponse`) the
/// receiver and the calling file never name (upstream #2197
/// `isUnnamedTestDouble`).
fn is_unnamed_test_double(
    method: &Node,
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let owner = member_owner_name(&method.qualified_name);
    if owner.is_empty()
        || !split_camel_case(owner)
            .iter()
            .any(|w| is_test_double_word(w))
    {
        return false;
    }
    if split_camel_case(receiver_link(receiver))
        .iter()
        .any(|w| is_test_double_word(w))
    {
        return false;
    }
    !context
        .read_file_shared(&reference.file_path)
        .is_some_and(|text| text.contains(owner))
}

/// Languages whose identifiers resolve regardless of case (upstream
/// `CASE_INSENSITIVE_LANGUAGES`: PHP, Pascal/Delphi, CFML; its COBOL and
/// VB.NET are languages this port does not extract).
pub const CASE_INSENSITIVE_LANGUAGES: [Language; 3] =
    [Language::Php, Language::Pascal, Language::Cfml];

/// Whether `language` is one of [`CASE_INSENSITIVE_LANGUAGES`].
pub(crate) fn is_case_insensitive_language(language: Language) -> bool {
    CASE_INSENSITIVE_LANGUAGES.contains(&language)
}

/// What only exists inside a type, reachable through a receiver alone
/// (upstream #2120 `TYPE_MEMBER_KINDS`).
fn is_type_member_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Method | NodeKind::Property | NodeKind::Field | NodeKind::EnumMember
    )
}

/// The first import binding the file declares under `name`.
fn import_binding_named(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<crate::types::ImportMapping> {
    context
        .get_import_mappings_shared(&reference.file_path, reference.language)
        .iter()
        .find(|mapping| mapping.local_name == name)
        .cloned()
}

/// Does the file bind `name` by importing it from outside the repository
/// (upstream #2120 `isOutOfRepoBinding`)? So does a barrel's `export { name }
/// from 'pkg'`: its `imports` reference names the package's export
/// (upstream #2685).
fn is_out_of_repo_binding(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let source = import_binding_named(name, reference, context)
        .map(|mapping| mapping.source)
        .or_else(|| {
            (reference.reference_kind == EdgeKind::Imports)
                .then(|| crate::import_resolver::re_export_source(name, reference, context))
                .flatten()
        });
    source.is_some_and(|source| {
        crate::import_resolver::is_out_of_repo_import(
            &source,
            &reference.file_path,
            reference.language,
            context,
        )
    })
}

/// Is the root of a member call's receiver (`z` in `z.string`, `ns` in
/// `ns.util.fn`) an import binding that is a module namespace, or one from
/// outside the repository (upstream #2120 `isImportedModuleReceiver`)?
fn is_imported_module_receiver(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let root = receiver.split('.').next().unwrap_or(receiver);
    import_binding_named(root, reference, context).is_some_and(|mapping| {
        mapping.is_namespace
            || crate::import_resolver::is_out_of_repo_import(
                &mapping.source,
                &reference.file_path,
                reference.language,
                context,
            )
    })
}

/// Is the root of a member call's receiver (`CameraManager` in
/// `CameraManager.x`) one of the file's imports where the call is written
/// (upstream #2134 `isImportBinding`)? A JS/TS parameter or local of that
/// name in scope there is the receiver instead: hono's `stream(c, async
/// (stream) => { stream.write(…) })` (upstream #3345).
pub(crate) fn is_import_binding(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let root = receiver.split('.').next().unwrap_or(receiver);
    import_binding_named(root, reference, context).is_some()
        && !(is_js_family(reference.language)
            && is_simple_js_identifier(root)
            && is_locally_bound_js_name(root, &reference.file_path, context)
            && crate::js_call_scope::binding_around_reference(root, reference, context, None))
}

/// Is a member call's receiver a plain name the file imports by name from a
/// project module, bound to a FUNCTION there, where the call is written
/// (upstream #3345 `isImportedFunctionReceiver`)? A member of a function
/// object is no method of any class: `(stream as any).onAbort()` is no
/// `StreamApi.onAbort`, whatever the one `onAbort` is. The import resolver
/// links `fn.call(…)` and `fn.apply(…)`.
fn is_imported_function_receiver(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if !is_simple_js_identifier(receiver) || !is_import_binding(receiver, reference, context) {
        return false;
    }
    let Some(binding) = import_binding_named(receiver, reference, context) else {
        return false;
    };
    if binding.is_namespace
        || binding.is_default
        || crate::import_resolver::is_out_of_repo_import(
            &binding.source,
            &reference.file_path,
            reference.language,
            context,
        )
    {
        return false;
    }
    let bound = RefView {
        reference_name: receiver.to_string(),
        ..reference.clone()
    };
    crate::import_resolver::resolve_via_import(&bound, context).is_some_and(|result| {
        context
            .get_node_by_id_shared(&result.target_node_id)
            .is_some_and(|target| target.kind == NodeKind::Function)
    })
}

/// A method a Vue Options API component declares for itself:
/// `index::handleLogin` in `index.vue` (upstream #2140).
fn is_vue_component_method(node: &Node) -> bool {
    if node.kind != NodeKind::Method || !node.file_path.ends_with(".vue") {
        return false;
    }
    let base = node.file_path.rsplit('/').next().unwrap_or(&node.file_path);
    let stem = base.strip_suffix(".vue").unwrap_or(base);
    node.qualified_name
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix("::"))
        .is_some_and(|name| name == node.name)
}

/// Whether `reference` is written as `this.<name>(` in the file that declares
/// `node`.
fn is_this_call_in_own_file(
    node: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if node.file_path != reference.file_path {
        return false;
    }
    let Some(line) = context
        .source_facts(&reference.file_path)
        .and_then(|facts| {
            usize::try_from(reference.line)
                .ok()
                .and_then(|line| line.checked_sub(1))
                .and_then(|index| facts.raw_line(index).map(str::to_string))
        })
    else {
        return false;
    };
    Regex::new(&format!(
        r"(?-u:\b)this\s*\??\.\s*{}\s*\(",
        regex::escape(&node.name)
    ))
    .is_ok_and(|pattern| pattern.is_match(&line))
}

/// A plain JS identifier, `/^[A-Za-z_$][\w$]*$/`.
pub(crate) fn is_simple_js_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, b'_' | b'$'))
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$'))
}

/// How a Rust `calls` ref recorded under a bare name was written (KEEP-RUST,
/// P15). The extractor keeps a receiver only for an identifier, `self`, one
/// `self.<field>` hop and a `path::call()` receiver; any other receiver —
/// `root().join(x)`, a deeper field chain, `vec![…]`, `?`, `.await`, indexing, a
/// chain broken across lines — leaves the bare method name, with the ref's
/// column at the start of the whole call expression. The source tells the two
/// apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RustCallShape {
    /// `join(x)`: neither receiver nor path, so a free function, never a method.
    Bare,
    /// `root().join(x)`: a method call whose receiver the extractor dropped.
    Method,
}

/// How far past the ref's column a dropped receiver's `.name(` is looked for.
const RUST_RECEIVER_WINDOW: usize = 4096;

/// The shape of a Rust `calls` ref whose name has neither `.` nor `::`, read from
/// its source: [`RustCallShape::Bare`] when the call expression starts with the
/// name and a `(` or `::<` follows, [`RustCallShape::Method`] when it starts with
/// something else and a `.name(` follows within [`RUST_RECEIVER_WINDOW`].
/// `None` — no source, a column off its line, neither pattern — keeps every
/// gate that reads the shape inert.
pub(crate) fn rust_call_shape(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<RustCallShape> {
    let name = reference.reference_name.as_str();
    if reference.language != Language::Rust
        || reference.reference_kind != EdgeKind::Calls
        || name.is_empty()
        || name.contains('.')
        || name.contains("::")
    {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let start = rust_ref_offset(reference, &facts)?;
    let rest = &facts.source()[start..];
    if let Some(after) = rest.strip_prefix(name) {
        if after.bytes().next().is_some_and(is_rust_ident_byte) {
            return None;
        }
        let after = after.trim_start();
        return (after.starts_with('(') || after.starts_with("::<")).then_some(RustCallShape::Bare);
    }
    let mut end = rest.len().min(RUST_RECEIVER_WINDOW);
    while !rest.is_char_boundary(end) {
        end -= 1;
    }
    rust_method_call_follows(&rest[..end], name).then_some(RustCallShape::Method)
}

/// The byte offset of `reference`'s column in its file, when the column lies on
/// its line at a char boundary.
fn rust_ref_offset(reference: &RefView, facts: &SourceFacts) -> Option<usize> {
    let line_index = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let line = facts.raw_line(line_index)?;
    let column = usize::try_from(reference.column).ok()?;
    if column > line.len() || !line.is_char_boundary(column) {
        return None;
    }
    Some(facts.lines().raw_line_start(line_index)? + column)
}

fn is_rust_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80
}

/// Whether `text` holds a method call of `name`: one `.`, the whole word
/// `name`, an optional `::<…>` turbofish, then `(`, with whitespace allowed
/// between the parts.
fn rust_method_call_follows(text: &str, name: &str) -> bool {
    text.match_indices(name).any(|(at, _)| {
        let bytes = text.as_bytes();
        let end = at + name.len();
        if bytes.get(end).is_some_and(|b| is_rust_ident_byte(*b)) {
            return false;
        }
        let before = text[..at].trim_end();
        if !before.ends_with('.') || before.ends_with("..") {
            return false;
        }
        let mut after = text[end..].trim_start();
        if let Some(generics) = after.strip_prefix("::<") {
            let mut depth = 1usize;
            let Some(close) = generics.bytes().position(|b| {
                match b {
                    b'<' => depth += 1,
                    b'>' => depth -= 1,
                    _ => {}
                }
                depth == 0
            }) else {
                return false;
            };
            after = generics[close + 1..].trim_start();
        }
        after.starts_with('(')
    })
}

/// Method names a Rust call whose receiver the extractor dropped may not bind
/// on the name alone (KEEP-RUST, P15 R3; the Rust analogue of upstream's
/// `JS_BUILTIN_METHODS`, #1987). Every entry is a stable (Rust 1.98) method,
/// callable with method syntax, of `Iterator` / `DoubleEndedIterator`,
/// `Option`, `Result`, slices, `Vec`, `VecDeque`, `str`, `String`, `char` / `u8`
/// ASCII, integers, `Duration` / `Instant`, the std maps and sets and `Entry`,
/// `Path` / `PathBuf` / `OsStr` / `DirEntry` / `OpenOptions`, `Mutex` / `RwLock`
/// / `OnceLock` / `Rc` / `Arc` / `Weak` / `RefCell` / `Cell` / atomics, the
/// `io` / `fmt` I/O traits, `process::Command` / `Child`, `mpsc`, or the
/// conversion and comparison traits — a curated subset, the ones commonly
/// reached through call chains. A unique project method that shares one of
/// these names is no evidence of the receiver's type: `root().join(name)` is
/// `Path::join`. Sorted for binary search; changing it is a resolution change.
const RUST_STD_METHODS: [&str; 309] = [
    "abs",
    "all",
    "ancestors",
    "and_then",
    "any",
    "append",
    "arg",
    "args",
    "as_bytes",
    "as_deref",
    "as_deref_mut",
    "as_micros",
    "as_millis",
    "as_mut",
    "as_nanos",
    "as_os_str",
    "as_ref",
    "as_secs",
    "as_secs_f64",
    "as_slice",
    "as_str",
    "back",
    "binary_search",
    "binary_search_by",
    "binary_search_by_key",
    "borrow",
    "borrow_mut",
    "by_ref",
    "bytes",
    "canonicalize",
    "capacity",
    "chain",
    "char_indices",
    "chars",
    "checked_add",
    "checked_sub",
    "chunks",
    "clamp",
    "clear",
    "clone",
    "clone_from",
    "cloned",
    "cmp",
    "collect",
    "compare_exchange",
    "components",
    "concat",
    "contains",
    "contains_key",
    "copied",
    "count",
    "current_dir",
    "cycle",
    "dedup",
    "dedup_by_key",
    "deref",
    "deref_mut",
    "difference",
    "display",
    "drain",
    "duration_since",
    "elapsed",
    "ends_with",
    "entry",
    "enumerate",
    "env",
    "env_remove",
    "eq",
    "eq_ignore_ascii_case",
    "err",
    "exists",
    "expect",
    "expect_err",
    "extend",
    "extend_from_slice",
    "extension",
    "failure",
    "fetch_add",
    "fetch_sub",
    "file_name",
    "file_stem",
    "file_type",
    "fill",
    "filter",
    "filter_map",
    "find",
    "find_map",
    "first",
    "flat_map",
    "flatten",
    "flush",
    "fmt",
    "fold",
    "for_each",
    "front",
    "fuse",
    "ge",
    "get",
    "get_mut",
    "get_or_init",
    "get_or_insert",
    "get_or_insert_with",
    "gt",
    "hash",
    "insert",
    "insert_str",
    "inspect",
    "inspect_err",
    "intersection",
    "into",
    "into_bytes",
    "into_inner",
    "into_iter",
    "into_keys",
    "into_os_string",
    "into_string",
    "into_values",
    "is_absolute",
    "is_alphabetic",
    "is_alphanumeric",
    "is_ascii",
    "is_ascii_alphabetic",
    "is_ascii_alphanumeric",
    "is_ascii_digit",
    "is_ascii_lowercase",
    "is_ascii_punctuation",
    "is_ascii_uppercase",
    "is_ascii_whitespace",
    "is_char_boundary",
    "is_dir",
    "is_empty",
    "is_err",
    "is_err_and",
    "is_file",
    "is_lowercase",
    "is_none",
    "is_none_or",
    "is_ok",
    "is_ok_and",
    "is_relative",
    "is_some",
    "is_some_and",
    "is_subset",
    "is_symlink",
    "is_uppercase",
    "is_whitespace",
    "iter",
    "iter_mut",
    "join",
    "keys",
    "kill",
    "kind",
    "last",
    "le",
    "len",
    "lines",
    "lock",
    "lt",
    "map",
    "map_err",
    "map_or",
    "map_or_else",
    "map_while",
    "match_indices",
    "matches",
    "max",
    "max_by",
    "max_by_key",
    "metadata",
    "min",
    "min_by",
    "min_by_key",
    "ne",
    "next",
    "nth",
    "ok",
    "ok_or",
    "ok_or_else",
    "open",
    "or_default",
    "or_else",
    "or_insert",
    "or_insert_with",
    "output",
    "parent",
    "parse",
    "partial_cmp",
    "partition",
    "path",
    "peek",
    "peekable",
    "pop",
    "pop_back",
    "pop_front",
    "position",
    "pow",
    "product",
    "push",
    "push_back",
    "push_front",
    "push_str",
    "read",
    "read_dir",
    "read_exact",
    "read_line",
    "read_link",
    "read_to_end",
    "read_to_string",
    "recv",
    "reduce",
    "remove",
    "repeat",
    "replace",
    "replacen",
    "reserve",
    "resize",
    "retain",
    "rev",
    "reverse",
    "rfind",
    "rposition",
    "rsplit",
    "rsplit_once",
    "rsplitn",
    "saturating_add",
    "saturating_sub",
    "scan",
    "seek",
    "send",
    "set",
    "set_extension",
    "skip",
    "skip_while",
    "sort",
    "sort_by",
    "sort_by_key",
    "sort_unstable",
    "sort_unstable_by",
    "sort_unstable_by_key",
    "spawn",
    "split",
    "split_at",
    "split_off",
    "split_once",
    "split_terminator",
    "split_whitespace",
    "splitn",
    "starts_with",
    "status",
    "stderr",
    "stdin",
    "stdout",
    "step_by",
    "strip_prefix",
    "strip_suffix",
    "success",
    "sum",
    "swap",
    "take",
    "take_while",
    "to_ascii_lowercase",
    "to_ascii_uppercase",
    "to_digit",
    "to_lowercase",
    "to_owned",
    "to_path_buf",
    "to_str",
    "to_string",
    "to_string_lossy",
    "to_uppercase",
    "to_vec",
    "transpose",
    "trim",
    "trim_end",
    "trim_end_matches",
    "trim_matches",
    "trim_start",
    "trim_start_matches",
    "truncate",
    "try_borrow",
    "try_borrow_mut",
    "try_fold",
    "try_for_each",
    "try_into",
    "try_lock",
    "try_read",
    "try_write",
    "union",
    "unwrap",
    "unwrap_err",
    "unwrap_or",
    "unwrap_or_default",
    "unwrap_or_else",
    "unzip",
    "upgrade",
    "values",
    "values_mut",
    "wait",
    "windows",
    "with_extension",
    "with_file_name",
    "wrapping_add",
    "wrapping_sub",
    "write",
    "write_all",
    "write_fmt",
    "write_str",
    "xor",
    "zip",
];

/// Whether `receiver` is a Rust module path, every segment lowercase
/// (upstream `/^[a-z_][\w]*(?:::[a-z_]\w*)*$/`): `task`, `io`, `std::io`.
fn is_rust_module_path(receiver: &str) -> bool {
    receiver.split("::").all(|segment| {
        let mut bytes = segment.bytes();
        bytes
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first == b'_')
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

fn is_rust_std_method(name: &str) -> bool {
    RUST_STD_METHODS.binary_search(&name).is_ok()
}

/// The prelude's enum variants. A bare one is `Option` / `Result`'s unless a
/// `use` in scope imports a project variant of that name (KEEP-RUST, P15 R4).
fn is_rust_prelude_variant(name: &str) -> bool {
    matches!(name, "Ok" | "Err" | "Some" | "None")
}

/// Whether a `use` visible at `reference`'s call site names its name or is a
/// glob. Unknown source counts as such a `use`, which keeps today's binding.
fn rust_variant_import_in_scope(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return true;
    };
    let Some(offset) = rust_ref_offset(reference, &facts) else {
        return true;
    };
    facts.rust_use_in_scope(offset, &reference.reference_name)
}

/// A Rust method call whose receiver the extractor dropped (KEEP-RUST, P15):
/// `root().join(x)`, or a chain broken across lines. The resolver sends it here
/// ahead of import resolution, and nowhere else. It never binds through a
/// `use`, takes no fuzzy guess, binds only a same-named method (R2), and never
/// one that shares a std method's name (R3); [`match_by_exact_name`] applies
/// both for this shape.
pub fn match_rust_lost_receiver_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    match_by_exact_name(reference, context)
}

/// Sticky binding patterns for one plain identifier
/// (`localBindingPatterns`, upstream v1.6.1), anchored at the offset they are
/// tried from. `\b`/`\w` are ASCII, as in upstream's JavaScript. The
/// `function`/`class` form is matched by hand in [`binds_at_sites`], and a
/// parameter list read by [`crate::js_call_scope::parameter_list_binds`].
struct LocalBindingPatterns {
    decl: Regex,
}

impl LocalBindingPatterns {
    fn new(name: &str) -> Option<Self> {
        let n = regex::escape(name);
        // `const { name } = require('./m')` / `= await import('./m')` binds an
        // IMPORT, not a shadow; the `value` group carries the initializer to
        // tell them apart. The name ends where no `[\w$]` follows (upstream #2732: a
        // `const syncState$` declares no `syncState`), which `regex` cannot
        // look ahead for: [`binds_at_sites`] reads the byte after the
        // `plain` or `inner` group.
        let decl = format!(
            r"^(?-u:\b)(?:const|let|var)\s+(?:(?P<plain>{n})|[{{\[](?P<inner>[^;=]*?(?-u:\b){n}[^;=]*?)[}}\]])\s*(?:=\s*(?P<value>[^;\n]*))?"
        );
        Some(Self {
            decl: Regex::new(&decl).ok()?,
        })
    }
}

/// Binding patterns by name — the same names recur file after file
/// (`LOCAL_BINDING_PATTERNS`). Compiled only for names whose binding a
/// cheap necessary-condition check could not already rule out, and capped
/// lower than upstream's 4096 because a compiled Rust regex is much larger.
fn local_binding_patterns(name: &str) -> Option<Arc<LocalBindingPatterns>> {
    const CAP: usize = 1024;
    type PatternCache = (
        HashMap<String, Option<Arc<LocalBindingPatterns>>>,
        std::collections::VecDeque<String>,
    );
    static CACHE: OnceLock<Mutex<PatternCache>> = OnceLock::new();
    let cache =
        CACHE.get_or_init(|| Mutex::new((HashMap::new(), std::collections::VecDeque::new())));
    if let Some(patterns) = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .0
        .get(name)
    {
        return patterns.clone();
    }
    let patterns = LocalBindingPatterns::new(name).map(Arc::new);
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (map, order) = &mut *guard;
    if !map.contains_key(name) {
        if map.len() >= CAP
            && let Some(oldest) = order.pop_front()
        {
            map.remove(&oldest);
        }
        map.insert(name.to_string(), patterns.clone());
        order.push_back(name.to_string());
    }
    patterns
}

fn is_import_binding_value(value: &str) -> bool {
    static IMPORT_BINDING_VALUE: OnceLock<Regex> = OnceLock::new();
    IMPORT_BINDING_VALUE
        .get_or_init(|| {
            Regex::new(r"^\s*(?:await\s+)?(?:require|import)\s*\(").expect("import binding value")
        })
        .is_match(value)
}

/// Whether a JS/TS file binds `name` itself — as a `const`/`let`/`var`/
/// `function`/`class` declaration (destructuring included) or as a parameter
/// of a function or arrow (`isLocallyBoundJsName`, upstream v1.6.1). Such a
/// binding shadows every same-named symbol in other files, so a bare call to
/// it has no cross-file candidate. Read from raw source, memoised per
/// file + name.
fn is_locally_bound_js_name(name: &str, file_path: &str, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(file_path) else {
        return false;
    };
    facts.js_local_binding(name, |facts| {
        let plain = !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$');
        if plain {
            binds_at_sites(facts, name)
        } else {
            binds_anywhere(facts.source(), name)
        }
    })
}

/// [`is_locally_bound_js_name`]'s patterns searched through the whole source
/// (`bindsAnywhere`), for names that are not plain identifiers.
fn binds_anywhere(source: &str, name: &str) -> bool {
    let n = regex::escape(name);
    let unanchored = |pattern: String| Regex::new(&pattern).ok();
    let decl = unanchored(format!(
        r"(?-u:\b)(?:const|let|var)\s+(?:{n}(?-u:\b)|[{{\[][^;=]*?(?-u:\b){n}(?-u:\b)[^;=]*?[}}\]])\s*(?:=\s*([^;\n]*))?"
    ));
    if let Some(decl) = decl
        && decl.captures_iter(source).any(|captures| {
            !is_import_binding_value(captures.get(1).map_or("", |value| value.as_str()))
        })
    {
        return true;
    }
    let function = unanchored(format!(r"(?-u:\b)(?:function|class)\s+{n}(?-u:\b)"));
    let param = unanchored(format!(
        r"\(\s*(?:(?:\.\.\.)?[0-9A-Za-z_$]+(?:\s*(?:\?\s*)?:[^,()]+|\s*=[^,()]+|\s*),\s*)*{n}(?-u:\b)(?:\s*\??\s*:[^,()]*)?(?:\s*=[^,()]*)?(?:\s*,\s*[^()]*)?\)\s*(?::[^=;{{]*)?(?:=>|\{{)"
    ));
    let arrow = unanchored(format!(r"(?:^|[^0-9A-Za-z_$.]){n}\s*=>"));
    [function, param, arrow]
        .into_iter()
        .flatten()
        .any(|pattern| pattern.is_match(source))
}

/// [`binds_anywhere`] for a plain identifier, tried only where a match can
/// start (`bindsAtSites`): a declaration at its keyword (in order, resuming
/// past each match as a global search does), a parameter at the `(` its list
/// opens with, read as a balanced group (upstream #2732), and `name =>` at
/// each arrow.
fn binds_at_sites(facts: &SourceFacts, name: &str) -> bool {
    let source = facts.source();
    let sites = facts.js_binding_sites();
    // Compile the name's patterns only once a site passes its cheap
    // necessary condition; most names never need them.
    let mut patterns: Option<Option<Arc<LocalBindingPatterns>>> = None;
    let mut patterns = || {
        patterns
            .get_or_insert_with(|| local_binding_patterns(name))
            .clone()
    };
    let mut from = 0;
    for &at in &sites.var_decls {
        if at < from {
            continue;
        }
        // Every decl match spells the name before the first `;` or `=`
        // after its keyword.
        let segment_end = source[at..]
            .find([';', '='])
            .map_or(source.len(), |offset| at + offset);
        if !source[at..segment_end].contains(name) {
            continue;
        }
        let Some(patterns) = patterns() else {
            return false;
        };
        let Some(captures) = patterns.decl.captures(&source[at..]) else {
            continue;
        };
        let rest = &source[at..];
        let whole_name = match (captures.name("plain"), captures.name("inner")) {
            (Some(plain), _) => !rest
                .as_bytes()
                .get(plain.end())
                .copied()
                .is_some_and(crate::js_call_scope::is_js_word_byte),
            (None, Some(inner)) => inner.as_str().match_indices(name).any(|(offset, _)| {
                let bytes = inner.as_str().as_bytes();
                !(offset > 0 && is_ascii_word_char(char::from(bytes[offset - 1])))
                    && !bytes
                        .get(offset + name.len())
                        .copied()
                        .is_some_and(crate::js_call_scope::is_js_word_byte)
            }),
            (None, None) => false,
        };
        if !whole_name {
            continue;
        }
        from = at + captures.get(0).map_or(0, |whole| whole.end());
        if !is_import_binding_value(captures.name("value").map_or("", |value| value.as_str())) {
            return true;
        }
    }
    // `\b(?:function|class)\s+name(?![\w$])` at each keyword site.
    let names_declaration = |at: usize| {
        let rest = &source[at..];
        let Some(keyword) = ["function", "class"]
            .into_iter()
            .find(|keyword| rest.starts_with(keyword))
        else {
            return false;
        };
        let after = &rest[keyword.len()..];
        let spelled = after.trim_start_matches(char::is_whitespace);
        // No `[\w$]` after the name (upstream #2732).
        spelled.len() < after.len()
            && spelled.starts_with(name)
            && !spelled.as_bytes()[name.len()..]
                .first()
                .copied()
                .is_some_and(crate::js_call_scope::is_js_word_byte)
    };
    if sites.fn_decls.iter().any(|&at| names_declaration(at)) {
        return true;
    }
    // A parameter: the list each occurrence of the name sits in, read back
    // over the balanced groups before it (upstream #2732
    // `enclosingOpenParen`), once per list.
    let mut tried = None;
    for (at, _) in source.match_indices(name) {
        if !crate::js_call_scope::is_whole_name_at(source, at, name)
            || !crate::js_call_scope::may_name_a_parameter(source, at, name)
        {
            continue;
        }
        let Some(open) = crate::js_call_scope::enclosing_open_paren(source, at) else {
            continue;
        };
        if tried == Some(open) {
            continue;
        }
        tried = Some(open);
        if crate::js_call_scope::parameter_list_binds(
            source,
            open,
            name,
            crate::js_call_scope::ReturnType::Loose,
        )
        .is_some()
        {
            return true;
        }
    }
    // `name =>`: the name ends where the whitespace before the arrow starts.
    sites.arrows.iter().any(|&arrow| {
        let end = source[..arrow].trim_end_matches(char::is_whitespace).len();
        let Some(start) = end.checked_sub(name.len()) else {
            return false;
        };
        source.is_char_boundary(start)
            && source[start..].starts_with(name)
            && !source[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| is_ascii_word_char(ch) || matches!(ch, '$' | '.'))
    })
}

/// The functions and methods of a calling file, as line spans, for a bare
/// call to a name the file imports from outside the repository: only a
/// declaration of the name nested in one of them can shadow the import
/// (upstream `428b3c48` `innerScopeShadows`). A top-level one is the
/// import's own binding (`request = require('supertest')`), not a shadow.
struct InnerScopes {
    spans: Vec<(String, i64, i64)>,
}

impl InnerScopes {
    fn of(reference: &RefView, context: &dyn ResolutionContext) -> Self {
        let spans = context
            .get_nodes_in_file_shared(&reference.file_path)
            .into_iter()
            .filter(|node| matches!(node.kind, NodeKind::Function | NodeKind::Method))
            .map(|node| (node.id.clone(), node.start_line, node.end_line))
            .collect();
        Self { spans }
    }

    /// Whether `node` is a declaration of the calling file that another of
    /// its functions holds.
    fn shadows(&self, node: &Node, reference: &RefView) -> bool {
        node.file_path == reference.file_path
            && self.spans.iter().any(|(id, start, end)| {
                *id != node.id
                    && *start <= node.start_line
                    && *end >= node.end_line
                    && (*start < node.start_line || *end > node.end_line)
            })
    }
}

/// Try to resolve a reference by exact name match (`matchByExactName`,
/// `name-matcher.ts:173-209`).
pub fn match_by_exact_name(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    match_by_exact_name_as(reference, context, None)
}

/// [`match_by_exact_name`] of a C# member named bare that was written after
/// `this.` or `base.` (`csharp_self`): the name is judged as a bare C#
/// name, and only a method of a type `csharp_self` admits answers it
/// ([`crate::csharp_calls::SelfCallOwners`]).
pub(crate) fn match_by_exact_name_as(
    reference: &RefView,
    context: &dyn ResolutionContext,
    csharp_self: Option<&crate::csharp_calls::SelfCallOwners>,
) -> Option<ResolvedRef> {
    let bare_js = is_bare_js_call(reference, context);
    let bare_php = crate::php_scope::is_bare_php_call(reference, context);
    let lua_bare = crate::lua_scope::is_lua_bare_call(reference);
    // A type, a value or an import the file binds from a package outside the
    // repository names nothing in it, whatever kind of reference it is
    // (upstream #2134).
    if !bare_js
        && is_js_family(reference.language)
        && reference.reference_kind != EdgeKind::Calls
        && is_simple_js_identifier(&reference.reference_name)
        && is_out_of_repo_binding(&reference.reference_name, reference, context)
    {
        return None;
    }
    // A bare call bound to a store action (#1862) resolves inside that store,
    // ahead of any same-named function.
    if bare_js
        && let Some(action) = crate::js_store::match_js_store_binding_call(reference, context)
    {
        return Some(action);
    }
    // A name destructured from a call's result is what the callee returns
    // under that key (upstream #2163).
    if bare_js
        && let Some(returned) =
            crate::destructured_calls::match_destructured_call_result(reference, context)
    {
        return Some(returned);
    }
    // `import { useQuery } from '@tanstack/react-query'`, a CommonJS
    // `require('supertest')`: the bare call means the package's, and no
    // other file's same-named symbol (upstream #2120). A declaration of the
    // name nested in a function of the calling file still shadows the
    // import, and the call is that declaration's where it is in scope
    // (upstream `428b3c48`;
    // [`crate::js_call_scope::declarations_in_scope`]).
    let out_of_repo_call =
        bare_js && is_out_of_repo_binding(&reference.reference_name, reference, context);
    // KEEP-RUST (P15): a bare-named Rust call's shape, read from its source. A
    // method call whose receiver the extractor dropped never binds a std
    // method's name (R3).
    let rust_shape = rust_call_shape(reference, context);
    if rust_shape == Some(RustCallShape::Method) && is_rust_std_method(&reference.reference_name) {
        return None;
    }
    let rust_bare = rust_shape == Some(RustCallShape::Bare);
    let rust_method = rust_shape == Some(RustCallShape::Method);
    // A bare Rust name reaches what is in scope (upstream #2124, #2214).
    let rust_scoped = crate::rust_scope::is_rust_bare_identifier(reference);
    let named = context
        .name_matcher_tables()
        .named_candidates(&reference.reference_name, || {
            nodes_named(context, &reference.reference_name)
        });
    let same_name = named.iter().map(|(node, _)| node);
    // `NAME(...)` where NAME is a function-like macro somewhere in the project
    // is an expansion or a call to a same-named function — never the macro
    // itself (#1839), and never a type that happens to share the name (#2070:
    // expat's `PREFIX(scanRef)(…)` bound an unrelated `struct PREFIX`). Neither
    // is a candidate at all, so neither makes the reference look ambiguous or
    // counts toward the same-name ceiling.
    let macro_call = reference.reference_kind == EdgeKind::Calls
        && matches!(reference.language, Language::C | Language::Cpp)
        && same_name
            .clone()
            .any(|n| crate::c_macro_visibility::is_define_constant(n));
    drop(same_name);
    let gated = reference.reference_kind == EdgeKind::References;
    let inner_shadows = out_of_repo_call.then(|| InnerScopes::of(reference, context));
    let own_macro = OnceCell::new();
    let reachable: Vec<Arc<Node>> = named
        .iter()
        // A macro can add scores of same-named methods. A weak name
        // match alone says nothing about their owners. Exclude them
        // before counting candidates or scoring their proximity.
        .filter(|(n, _)| {
            crate::cpp_receivers::macro_method_head(n).is_none()
                || own_macro
                    .get_or_init(|| crate::cpp_receivers::macro_method_on_self(reference, context))
                    .as_ref()
                    == Some(&n.qualified_name)
        })
        // The language gate ([`apply_language_gate`]).
        .filter(|(n, _)| !gated || same_language_family(n.language, reference.language))
        // An `import` node is a statement, not a definition: a reference never
        // binds one by name, its own or another file's, and an import named
        // like a definition never makes that definition look ambiguous
        // (upstream #965, `0a91d0f5`). Linking an import to what it names is
        // the import resolver's job.
        .filter(|(n, _)| n.kind != NodeKind::Import)
        // A route is named by the URL it serves, which no reference spells as
        // a name: a Django URL may read like one (`path('path', …)`,
        // `path('not_found', not_found)`), and a call, an import or the
        // route's own handler named alike means something else (KEEP-RUST,
        // W7-19b).
        .filter(|(n, _)| n.kind != NodeKind::Route)
        .filter(|(n, _)| !macro_call || matches!(n.kind, NodeKind::Function | NodeKind::Method))
        .filter(|(n, _)| {
            inner_shadows
                .as_ref()
                .is_none_or(|scopes| scopes.shadows(n, reference))
        })
        // Nested locals are only reachable from inside their container (#1230).
        .filter(|(n, reach)| is_reachable_within(n, reference, context, reach))
        .map(|(n, _)| Arc::clone(n))
        .collect();

    // A same-named non-type is not a supertype, and a type member is not
    // importable (#1537/#1536). Filtering BEFORE ranking — not just refusing the
    // winner afterwards — is what lets a legitimate supertype OUTRANK a
    // same-named enum member instead of the whole reference being dropped.
    let bare_go = is_bare_go_call(reference, context);
    // A plain R call is a function call, never an object's method (upstream
    // #2177).
    let bare_r = crate::r_scope::is_bare_r_call(reference, context);
    // A bare Dart call stays in the class hierarchy it is written in
    // (upstream #2145).
    let dart_bare = crate::dart_scope::is_dart_bare_call(reference, context);
    // A bare Solidity call stays in the `is` chain of the contract it is
    // written in (upstream #2178).
    let solidity_bare = crate::solidity_scope::is_receiver_less_solidity_call(reference, context);
    // A Dart type name — a declared type, a supertype, the `Color` of
    // `Color.red` — is in scope as a call is, or through its import prefix
    // (upstream #2386).
    let dart_type_ref = crate::dart_libraries::is_dart_type_ref(reference);
    let dart_prefix = if dart_type_ref {
        crate::dart_libraries::dart_import_prefix_of(reference, context)
    } else {
        None
    };
    // A Python call's shape at its column decides what it can mean (upstream
    // #2125): a bare call no method, a chained one a member of its last link.
    let python_shape = crate::python_values::python_call_shape(reference, context);
    // An Objective-C name in C call syntax calls a function, a block or a
    // function pointer, never a method or property; a message to `self` or
    // `super` reaches the sender's hierarchy, past the sender for `super`
    // (upstream #2150, #2179).
    let objc_shape = objc_call_shape(reference, context);
    let objc_c_call = objc_shape == Some(ObjcCallShape::CCall);
    let objc_send = objc_send_target(objc_shape);
    let objc_hierarchy = OnceCell::new();
    // A bare Java call reaches a method in scope (upstream #2126), and a bare
    // Java type name a type in reach (upstream #2236), both read once.
    let java_bare = crate::java_scope::is_java_bare_call(reference);
    let java_call_scope = OnceCell::new();
    let java_type_site = crate::java_scope::JavaTypeSite::new(reference);
    // A bare C# type name's nested candidates, judged from one site
    // (upstream #2220).
    let csharp_nested_site = crate::csharp_types::CsharpNestedSite::new(reference);
    // A bare Ruby call inside a class reaches its ancestry (upstream #2147),
    // a bare CFML call in a component its `extends` chain (#2148).
    let ruby_bare = crate::ruby_scope::is_ruby_bare_call(reference);
    let cfml_bare = crate::cfml_scope::is_cfml_bare_call(reference);
    // A Kotlin call reaches a top-level declaration only where it is visible
    // (upstream #2146), a bare one only a member in reach (#2172, #2206,
    // #2232), and a standard-library name on an untyped chain link only a
    // member its receiver names (#2168).
    let kotlin_call = crate::kotlin_scope::is_kotlin_call(reference);
    let kotlin_bare =
        kotlin_call && crate::kotlin_scope::is_receiver_less_kotlin_call(reference, context);
    let kotlin_site = crate::kotlin_scope::KotlinSite::new(reference);
    let kotlin_std_chain = crate::kotlin_scope::std_chain_receiver(reference, context);
    let scala_bare = crate::scala_scope::is_scala_bare_call(reference);
    let csharp_type_ref = crate::csharp_types::is_csharp_type_ref(reference, context);
    // A bare C# name whose line shows no receiver (upstream #2151), or one
    // written after `this.` or `base.`.
    let csharp_bare = crate::csharp_types::is_csharp_bare_name(reference)
        && (csharp_self.is_some() || has_no_receiver_on_line(reference, context));
    // How a bare-named Swift call is written decides what it can mean
    // (upstream #2170).
    let swift_shape = crate::swift_scope::swift_call_shape(reference, context);
    // How a bare-named Go call is written decides what it can mean (upstream
    // #2167, #2177).
    let go_shape = crate::go_calls::go_call_shape(reference, context);
    // A PHP call through `$this`, `self`, `static` or `parent` stays in the
    // class hierarchy (upstream #2142).
    let php_self = crate::php_scope::php_self_scope(reference, context);
    let candidates: Vec<Arc<Node>> = reachable
        .iter()
        .filter(|n| {
            python_shape.as_ref().is_none_or(|shape| {
                crate::python_values::fits_python_call_shape(n, shape, reference, context)
            })
        })
        .filter(|n| !(objc_c_call && crate::objc_scope::is_objc_member_kind(n.kind)))
        .filter(|n| {
            objc_send.is_none_or(|to_super| {
                crate::objc_scope::is_objc_self_send_target(
                    n,
                    reference,
                    objc_hierarchy
                        .get_or_init(|| crate::objc_scope::objc_hierarchy_at(reference, context))
                        .as_deref(),
                    to_super,
                )
            })
        })
        // A Kotlin object expression's `instantiates` names a supertype too:
        // okhttp's `object : CookieJar { … }` is no `OverrideParam.CookieJar`
        // entry (upstream #3051).
        .filter(|n| {
            let kind = if reference.language == Language::Kotlin
                && reference.reference_kind == EdgeKind::Instantiates
            {
                EdgeKind::Extends
            } else {
                reference.reference_kind
            };
            node_is_eligible_target(kind, n)
        })
        // A Scala type position (`Arbitrary[B]`) never names a method: an
        // `implicit def A: Order[A]` shares its name with half of cats' type
        // parameters (upstream #2123). Nor does a kind-projector placeholder
        // (`F[*]`, `G[?]`, upstream #2217).
        .filter(|n| {
            !(reference.language == Language::Scala
                && reference.reference_kind == EdgeKind::References
                && (reference
                    .reference_name
                    .starts_with(|c: char| c.is_ascii_uppercase())
                    || crate::scala_scope::is_symbolic_name(&reference.reference_name))
                && matches!(n.kind, NodeKind::Method | NodeKind::Function))
        })
        // A receiver-less JS/TS or Go call cannot reach a member of a type: a
        // method (#1714, #1857), nor a property, field or enum case (upstream
        // #2120: mocha's global `it(…)` bound an interface's `it` property). A
        // bare Rust call cannot reach a method (P15 R1).
        .filter(|n| !((bare_js || bare_go || bare_r) && is_type_member_kind(n.kind)))
        // A bare PHP call is a function call: nothing else is callable without
        // a receiver (upstream #2103).
        .filter(|n| !(bare_php && n.kind != NodeKind::Function))
        // Nor is a table's method (`function M.x`, `function M:x`) in Lua,
        // without its table (upstream #2202).
        .filter(|n| !(lua_bare && n.kind == NodeKind::Method))
        .filter(|n| {
            go_shape
                .as_ref()
                .is_none_or(|shape| crate::go_calls::is_go_call_target(n, shape))
        })
        // `$this->assertEquals()` in a test of a vendor base class is no
        // comparator's method (upstream #2142).
        .filter(|n| {
            php_self
                .as_ref()
                .is_none_or(|scope| n.kind == NodeKind::Method && scope.admits(n, context))
        })
        // A Vue component's own method is `this.m()` inside that component,
        // not `this.$refs['input'].click()` on an element another component
        // renders (upstream #2140).
        .filter(|n| {
            !(reference.reference_kind == EdgeKind::Calls
                && is_js_family(reference.language)
                && is_vue_component_method(n)
                && !is_this_call_in_own_file(n, reference, context))
        })
        .filter(|n| !(rust_bare && n.kind == NodeKind::Method))
        // A Rust method call whose receiver was dropped reaches only a method:
        // never a function, type, enum member or import (P15 R2).
        .filter(|n| !rust_method || n.kind == NodeKind::Method)
        // A bare `Ok` / `Err` / `Some` / `None` is the prelude's unless a `use`
        // in its scope imports a project variant of that name (P15 R4).
        .filter(|n| {
            !(rust_bare
                && n.kind == NodeKind::EnumMember
                && is_rust_prelude_variant(&reference.reference_name)
                && !rust_variant_import_in_scope(reference, context))
        })
        // Another file's item only through a `use` that binds it or a glob
        // over its module, a prelude name only through a project `use`, an
        // enum variant only through a `use` of it and its enum, a path's
        // name only in that path's module (upstream #2124, #2214).
        .filter(|n| !rust_scoped || crate::rust_scope::is_rust_name_in_scope(n, reference, context))
        // A name the file binds itself shadows every other file's symbol of
        // that name, so a bare call has no cross-file candidate.
        .filter(|n| {
            !(bare_js
                && n.file_path != reference.file_path
                && is_locally_bound_js_name(
                    &reference.reference_name,
                    &reference.file_path,
                    context,
                ))
        })
        // halo's tests' Mockito `verify(…)` is no `EmailVerificationService`
        // method (upstream #2126).
        .filter(|n| {
            !(java_bare
                && n.kind == NodeKind::Method
                && !java_call_scope
                    .get_or_init(|| crate::java_scope::JavaCallScope::of(reference, context))
                    .reaches(n, reference))
        })
        // rubocop's `format(…)`, Kernel's, is no LSP runtime's `format`: a
        // bare call in a class reaches only the class's ancestry (upstream
        // #2147).
        .filter(|n| {
            !(ruby_bare
                && n.kind == NodeKind::Method
                && !crate::ruby_scope::is_ruby_method_in_scope(n, reference, context))
        })
        // coldbox's `now()`, the built-in, is no date helper's `now`: a bare
        // call in a component reaches only its `extends` chain (upstream
        // #2148).
        .filter(|n| {
            !(cfml_bare
                && n.kind == NodeKind::Method
                && !crate::cfml_scope::is_cfml_method_in_scope(n, reference, context))
        })
        // OpenZeppelin's `_msgSender()` in a Context-derived Governor is
        // Context's, no ERC2771Context override: a bare Solidity call reaches
        // a function of the contract around it or of one it inherits
        // (upstream #2178).
        .filter(|n| {
            !(solidity_bare
                && !crate::solidity_scope::is_solidity_member_in_scope(n, reference, context))
        })
        // riverpod's tests' `test(…)`, package:test's function, is no
        // `ProviderContainer.test`: a bare Dart call reaches only a member of
        // the class it is written in, of what that class extends, mixes in or
        // implements, or of an extension on one of those (upstream #2145).
        .filter(|n| {
            !(dart_bare
                && crate::dart_scope::is_dart_type_member(n, context)
                && !crate::dart_scope::is_dart_method_in_scope(n, reference, context))
        })
        // A Dart constructor is reached through its class (`Foo.named(…)`,
        // `@Foo.named(…)`), never by its name alone: not a bare call, not the
        // last link of a chain, not an annotation (riverpod's 210 `@internal`
        // annotations went to its providers' `internal` constructors,
        // upstream #2380).
        .filter(|n| {
            !(reference.language == Language::Dart
                && crate::dart_members::is_dart_constructor(n, context))
        })
        // bloc's brick hook calls `info(…)` on mason's `Logger`, no enum
        // constant of bloc_lint's: a bare Dart call reaches a type's value
        // only from inside the type, as its methods (upstream #2386).
        .filter(|n| {
            !(dart_bare
                && crate::dart_libraries::is_dart_type_value(n)
                && !crate::dart_scope::is_dart_method_in_scope(n, reference, context))
        })
        // A receiver-less Dart name reaches only what its library declares or
        // imports, ahead of the ranking, so a visible namesake wins (upstream
        // #2386).
        .filter(|n| {
            !((dart_bare || dart_type_ref)
                && !crate::dart_libraries::is_dart_top_level_visible(
                    n,
                    reference,
                    context,
                    dart_prefix.as_deref(),
                ))
        })
        // Another library's private Dart names leave the candidates before
        // one is picked, so the library's own declaration wins where another
        // library's namesake would have ranked first and then been declined
        // (upstream #2832).
        .filter(|n| {
            !(reference.language == Language::Dart
                && crate::dart_libraries::is_dart_private_of_another_library(n, reference, context))
        })
        // Ahead of the ranking, so a visible namesake wins: retrofit's tests'
        // `new Builder()` is not a wire converter test's nested
        // `CrashingPhone.Builder` (upstream #2236).
        .filter(|n| java_type_site.visible(n, context))
        // A bare PHP class name, only its namespace's or the imported one, ahead
        // of the ranking: koel's `extends Request` under `use
        // App\Http\Requests\API\Request;` is that class, not the first `Request`
        // indexed (upstream #2235).
        .filter(|n| crate::php_scope::is_php_class_visible(n, reference, context))
        .filter(|n| {
            kotlin_std_chain
                .as_deref()
                .is_none_or(|receiver| crate::kotlin_scope::is_std_chain_target(n, receiver))
        })
        .filter(|n| {
            !kotlin_call || crate::kotlin_scope::is_kotlin_top_level_visible(n, reference, context)
        })
        .filter(|n| !kotlin_bare || kotlin_site.reaches(n, context))
        // A project's bitwise extension on a number type is never the
        // standard library's `x and 0xff` (upstream #2174).
        .filter(|n| !crate::kotlin_scope::is_kotlin_number_bitwise(n, reference))
        // A bare Scala name reaches only a member in reach (upstream #2160,
        // #2193, #2199).
        .filter(|n| {
            !scala_bare || crate::scala_scope::is_scala_member_in_scope(n, reference, context)
        })
        // A C# type position names a type, never a member sharing its name
        // (upstream #2121).
        .filter(|n| !csharp_type_ref || crate::csharp_types::can_name_in_type_position(n))
        // A bare C# name is a member of the types around it, of their bases
        // or of a static using's type (upstream #2151); one after `this.` or
        // `base.` is a method of the nearest type declaring it.
        .filter(|n| {
            !csharp_bare
                || match csharp_self {
                    Some(owners) => owners.admits(n, context),
                    None => crate::csharp_types::is_csharp_member_in_scope(n, reference, context),
                }
        })
        // A C# type name is a type its namespaces can see, and a nested one
        // only from inside its owner, ahead of the ranking, so a visible
        // namesake wins (upstream #2216, #2220).
        .filter(|n| {
            !crate::csharp_types::is_csharp_bare_type_candidate(n, reference)
                || (csharp_nested_site.reaches(n, context)
                    && (n.file_path == reference.file_path
                        || crate::csharp_types::is_csharp_type_visible(n, reference, context)))
        })
        // A Scala package object's member, only where it is in scope, ahead
        // of the ranking, so cats.laws' `Eq` can be the `cats` package
        // object's (upstream #2230).
        .filter(|n| {
            !(reference.language == Language::Scala
                && n.language == Language::Scala
                && n.file_path != reference.file_path
                && !crate::scala_scope::is_scala_package_object_member_visible(
                    n, reference, context,
                ))
        })
        // Charts' `min(a, b)` is no range type's `min` field, `super.init(…)`
        // no Objective-C demo's `init` (upstream #2170).
        .filter(|n| {
            swift_shape.as_ref().is_none_or(|shape| {
                crate::swift_scope::is_swift_call_target(n, shape, reference, context)
            })
        })
        .cloned()
        .collect();
    // A supertype a TS/JS module names bare without importing it is its own
    // declaration or a global one, never another module's or a namespace's,
    // ahead of the ranking, so a global `interface Window` in a `declare
    // global` still wins (upstream #2726).
    let candidates =
        crate::ts_global_scope::ts_global_type_candidates(reference, candidates, context);
    let candidates = if bare_js {
        // Of the calling file's declarations of the name, those whose block
        // holds the call (upstream #3352); of a package's name, those in
        // scope at all.
        crate::js_call_scope::declarations_in_scope(
            candidates,
            reference,
            context,
            out_of_repo_call,
        )
    } else if kotlin_bare {
        kotlin_site.lexical(candidates, context)
    } else if dart_bare {
        // Of those, the library's own (upstream #2386), then the nearest:
        // bloc's `emit(…)` in a `Cubit` is `BlocBase.emit`, not the
        // `Emittable` interface's (upstream #2145).
        crate::dart_scope::nearest_dart_members(
            crate::dart_libraries::prefer_own_dart_library(candidates, reference, context),
            reference,
            context,
        )
    } else if dart_type_ref && dart_prefix.is_none() {
        crate::dart_libraries::prefer_own_dart_library(candidates, reference, context)
    } else if swift_shape
        .as_ref()
        .is_some_and(|shape| shape.shape != crate::swift_scope::Shape::Chained)
    {
        crate::swift_scope::nearest_swift_members(candidates, reference, context)
    } else {
        candidates
    };

    if candidates.is_empty() {
        return None;
    }
    // A C# `this.` or `base.` call whose overload the declaring type and its
    // bases leave in doubt: the pick is ranked and scored among their
    // overloads, and a lone candidate is no proof of one.
    let csharp_doubt = csharp_self.and_then(crate::csharp_calls::SelfCallOwners::in_doubt);

    // The one candidate the scope filters leave is the match, counted after
    // them as upstream's `matchByExactName` counts it (`name-matcher.ts` at
    // `461a5d87`, 16107-16116): 0.9, or 0.5 in another language family (a
    // `.tsx` component calling the one `.ts` helper is not one, upstream
    // #3052). A lone survivor they cut out of several candidates, in another
    // language family, stays declined, though, when its language or the
    // reference's has no code family (KEEP-RUST, KNOWN_DIFFS #211, where
    // upstream gives 0.5): the language gate after the pipeline judges a
    // pair only when both have one, so a GDScript `extends Node` would bind a
    // Rust `struct Node` once its same-named enum member was filtered out.
    // Between two code families the 0.5 match is left to the gate, as
    // upstream's is, which keeps it across a bridge (an Objective-C call to
    // the Go function cgo exports to C).
    if let [candidate] = candidates.as_slice()
        && csharp_doubt.is_none()
    {
        let is_cross_language = !same_language_family(candidate.language, reference.language);
        if is_cross_language
            && reachable.len() > 1
            && (code_family(candidate.language).is_none()
                || code_family(reference.language).is_none())
        {
            return None;
        }
        return Some(ResolvedRef::new(
            reference.clone(),
            candidate.id.clone(),
            if is_cross_language { 0.5 } else { 0.9 },
            ResolvedBy::ExactMatch,
        ));
    }

    // A member of the caller's own class, of what it inherits or of a class
    // it is nested in is what the name means there, however far away it is
    // declared (upstream `25776014`, `name-matcher.ts` at `461a5d87`,
    // 16118-16136). The scope names the member, not the overload: when the
    // class declares the name more than once, the ranking below chooses
    // among those overloads only, so a sibling class's namesake stays out.
    let mut pool: &[Arc<Node>] = &candidates;
    let overloads: Vec<Arc<Node>>;
    if let Some(member) =
        crate::enclosing_members::match_enclosing_scope_member(reference, &candidates, context)
    {
        overloads = candidates
            .iter()
            .filter(|c| {
                c.qualified_name == member.qualified_name && c.file_path == member.file_path
            })
            .cloned()
            .collect();
        if overloads.len() <= 1 {
            return Some(ResolvedRef::new(
                reference.clone(),
                member.id.clone(),
                0.9,
                ResolvedBy::ExactMatch,
            ));
        }
        pool = &overloads;
    }

    // Multiple matches — narrow down (name-matcher.ts:194-206). Decline past the
    // ambiguity ceiling rather than proximity-rank a pathological candidate set.
    if pool.len() > ambiguous_name_ceiling() {
        return None;
    }
    let best = find_best_match(reference, pool)?;
    // The pick the call site's own file settles scores as a lone candidate
    // does (upstream `cde4cd74`). When every candidate is a copy of one
    // symbol and this is the caller's own, the name is not in doubt, only
    // which copy: above a proximity guess, below a settled pick (upstream
    // `81559dcc`). The copies are those `find_best_match` weighs, where a
    // namesake in another language never wins while one in the reference's
    // own exists; the caller's own copy being the caller is no evidence, as
    // for a same-file match. Any other pick scores by how near it is. A C#
    // `this.` or `base.` call whose overload is in doubt is scored among the
    // overloads of the declaring type and its bases, wherever they are
    // declared: its own file settles no pick, since the bases' overloads in
    // another file are candidates too.
    let weighed = csharp_doubt.unwrap_or(&candidates);
    let confidence = if csharp_doubt.is_none()
        && is_decisive_same_file_match(best, reference, weighed, context)
    {
        0.9
    } else if best.id != reference.from_node_id && is_closest_copy(best, reference, weighed) {
        0.8
    } else if compute_path_proximity(&reference.file_path, &best.file_path) >= 30.0 {
        0.7
    } else {
        0.4
    };
    Some(ResolvedRef::new(
        reference.clone(),
        best.id.clone(),
        confidence,
        ResolvedBy::ExactMatch,
    ))
}

/// Try to resolve by qualified name (`matchByQualifiedName`,
/// `name-matcher.ts:214-252`).
pub fn match_by_qualified_name(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if !reference.reference_name.contains("::") && !reference.reference_name.contains('.') {
        return None;
    }

    // A C or C++ name written from the global scope is the declaration of
    // exactly that name (upstream #2445); the partial match below would take
    // a namesake nested in another namespace or class.
    if matches!(reference.language, Language::C | Language::Cpp)
        && reference.reference_name.starts_with("::")
    {
        return crate::cpp_namespaces::match_cpp_global_name(reference, context);
    }

    let mut candidates = nodes_with_qualified_name(context, &reference.reference_name);
    candidates.retain(|node| !is_config_key_for_call(reference, node));
    // A C# `using X.Y;` names a namespace: one the project declares, else it
    // is the file's own (external) using, never another file's using of that
    // name (upstream #2220).
    if reference.language == Language::CSharp && reference.reference_kind == EdgeKind::Imports {
        let namespaces: Vec<Arc<Node>> = candidates
            .iter()
            .filter(|n| n.kind == NodeKind::Namespace)
            .cloned()
            .collect();
        candidates = if namespaces.is_empty() {
            candidates
                .into_iter()
                .filter(|n| n.kind != NodeKind::Import || n.file_path == reference.file_path)
                .collect()
        } else {
            prefer_call_site_file(namespaces, &reference.file_path)
                .into_iter()
                .take(1)
                .collect()
        };
    }
    if candidates.len() == 1 {
        return Some(ResolvedRef::new(
            reference.clone(),
            candidates[0].id.clone(),
            0.95,
            ResolvedBy::QualifiedName,
        ));
    }

    // Several symbols share this exact qualified name (an ODR clash / separate
    // translation units): prefer the call site's own file before the partial
    // fallback, else the first-indexed def wins (#1079).
    if candidates.len() > 1 {
        let ordered = prefer_call_site_file(candidates, &reference.file_path);
        if ordered[0].file_path == reference.file_path {
            return Some(ResolvedRef::new(
                reference.clone(),
                ordered[0].id.clone(),
                0.95,
                ResolvedBy::QualifiedName,
            ));
        }
    }

    // Erlang qualified refs carry arity when statically known
    // (`mod::function/2`). A missed exact lookup with an arity must never fall
    // through to a sibling arity. An arity-less dynamic MFA ref resolves only
    // when that module defines exactly one arity of the function.
    if reference.language == Language::Erlang && reference.reference_name.contains("::") {
        if split_erlang_arity(&reference.reference_name).is_some() {
            return None;
        }
        let base = reference.reference_name.rsplit("::").next()?;
        let prefix = format!("{}/", reference.reference_name);
        let arity_candidates: Vec<Arc<Node>> = nodes_named(context, base)
            .into_iter()
            .filter(|candidate| {
                candidate.language == Language::Erlang
                    && candidate.kind == NodeKind::Function
                    && candidate
                        .qualified_name
                        .strip_prefix(&prefix)
                        .is_some_and(is_erlang_arity_digits)
            })
            .collect();
        if arity_candidates.len() == 1 {
            return Some(ResolvedRef::new(
                reference.clone(),
                arity_candidates[0].id.clone(),
                0.85,
                ResolvedBy::QualifiedName,
            ));
        }
        return None;
    }

    // Partial qualified name match (name-matcher.ts:234-249), again preferring
    // the call site's own file among the candidates whose qualified name ends
    // with the reference (#1079).
    let parts: Vec<&str> = reference.reference_name.split([':', '.']).collect();
    if let Some(last_name) = parts.last().filter(|s| !s.is_empty()) {
        let partial: Vec<Arc<Node>> = nodes_named(context, last_name)
            .into_iter()
            .filter(|c| {
                !is_config_key_for_call(reference, c)
                    && c.qualified_name.ends_with(&reference.reference_name)
            })
            .collect();
        if !partial.is_empty() {
            let ordered = prefer_call_site_file(partial, &reference.file_path);
            return Some(ResolvedRef::new(
                reference.clone(),
                ordered[0].id.clone(),
                0.85,
                ResolvedBy::QualifiedName,
            ));
        }
    }

    None
}

/// A config key is no callee (upstream `keepForRef`, #1180): a `calls`
/// reference's qualified candidates leave out the YAML and Properties
/// constants of a Spring config file, whose qualified name is the dotted key,
/// so `service.process()` falls through to the method of that name.
fn is_config_key_for_call(reference: &RefView, node: &Node) -> bool {
    reference.reference_kind == EdgeKind::Calls
        && node.kind == NodeKind::Constant
        && matches!(node.language, Language::Yaml | Language::Properties)
}

/// Prefer the candidate(s) declared in the call site's own file, keeping the
/// rest in their original order (`preferCallSiteFile`, name-matcher.ts:#1079).
/// A same-file definition is the strongest language-agnostic signal for which
/// of several same-named symbols a call means; without it, resolution collapses
/// onto whichever was indexed first, so a call in `b/svc` wrongly targets
/// `a/svc`. No-op when there are <2 candidates or none share the call site's
/// file. The partition is STABLE (preserves within-group order), so edge output
/// stays deterministic.
pub(crate) fn prefer_call_site_file<T: Borrow<Node>>(
    nodes: Vec<T>,
    call_site_file: &str,
) -> Vec<T> {
    if nodes.len() < 2 {
        return nodes;
    }
    let mut same: Vec<T> = Vec::new();
    let mut other: Vec<T> = Vec::new();
    for n in nodes {
        if n.borrow().file_path == call_site_file {
            same.push(n);
        } else {
            other.push(n);
        }
    }
    if same.is_empty() {
        other
    } else {
        same.extend(other);
        same
    }
}

/// Languages whose object literals declare callable members (upstream
/// `OBJECT_LITERAL_LANGUAGES`): `export const api = { call() {…} }` used as a
/// namespace (#1573), including the script blocks of single-file components
/// (#2363).
pub(crate) fn is_object_literal_language(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
            | Language::Vue
            | Language::Svelte
            | Language::Astro
    )
}

pub(crate) fn range_within(inner: &Node, outer: &Node) -> bool {
    if inner.start_line < outer.start_line || inner.end_line > outer.end_line {
        return false;
    }
    if inner.start_line == outer.start_line && inner.start_column < outer.start_column {
        return false;
    }
    if inner.end_line == outer.end_line && inner.end_column > outer.end_column {
        return false;
    }
    true
}

pub(crate) fn same_range(left: &Node, right: &Node) -> bool {
    left.start_line == right.start_line
        && left.start_column == right.start_column
        && left.end_line == right.end_line
        && left.end_column == right.end_column
}

/// Resolve a direct callable/value member contained by a JS-family
/// object-literal constant or variable. Members nested inside another callable
/// body, outside the holder range, or ambiguous across distinct direct ranges
/// are deliberately rejected.
pub(crate) fn resolve_object_literal_member(
    container: &Node,
    member: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
) -> Option<ResolvedRef> {
    if !matches!(container.kind, NodeKind::Constant | NodeKind::Variable)
        || !is_object_literal_language(container.language)
        || !same_language_family(container.language, reference.language)
        || member.is_empty()
    {
        return None;
    }

    let callable = |node: &Node| matches!(node.kind, NodeKind::Function | NodeKind::Method);
    let accepts = |node: &Node| {
        callable(node)
            || (reference.reference_kind != EdgeKind::Calls
                && matches!(
                    node.kind,
                    NodeKind::Property | NodeKind::Variable | NodeKind::Constant
                ))
    };
    // Only the literal's own property that defines the member counts — the
    // last one wins — and an identifier-valued member is followed by
    // `resolve_object_literal_binding` instead (#1932).
    let property = match object_literal_property(container, member, context) {
        LiteralLookup::Absent => return None,
        LiteralLookup::Property(property) if property.binding.is_some() => return None,
        LiteralLookup::Property(property) => Some(property),
        LiteralLookup::Unknown => None,
    };
    let inside = context
        .get_nodes_in_file_shared(&container.file_path)
        .into_iter()
        .filter(|node| node.id != container.id && range_within(node, container))
        .collect::<Vec<_>>();
    let callable_bodies = inside
        .iter()
        .filter(|node| callable(node))
        .cloned()
        .collect::<Vec<_>>();
    let mut candidates = inside
        .into_iter()
        .filter(|node| node.name == member && accepts(node))
        .filter(|node| {
            property
                .as_ref()
                .is_none_or(|property| property_contains(property, container, node, context))
        })
        .filter(|candidate| {
            !callable_bodies.iter().any(|body| {
                body.id != candidate.id
                    && !same_range(body, candidate)
                    && range_within(candidate, body)
            })
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return None;
    }

    candidates.sort_by(|left, right| {
        let left_callable = !callable(left);
        let right_callable = !callable(right);
        left_callable
            .cmp(&right_callable)
            .then(left.start_line.cmp(&right.start_line))
            .then(left.start_column.cmp(&right.start_column))
            .then(left.id.cmp(&right.id))
    });
    let first = candidates.first()?;
    if candidates
        .iter()
        .skip(1)
        .any(|candidate| !same_range(candidate, first))
    {
        return None;
    }

    Some(ResolvedRef::new(
        reference.clone(),
        first.id.clone(),
        confidence,
        resolved_by,
    ))
}

/// Resolve a method on a type, walking supertypes (`resolveMethodOnType`,
/// `name-matcher.ts:254-331`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_method_on_type(
    type_name: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
    preferred_fqn: Option<&str>,
    depth: u32,
) -> Option<ResolvedRef> {
    method_on_type(
        type_name,
        method_name,
        reference,
        context,
        confidence,
        resolved_by,
        preferred_fqn,
        depth,
        Supertypes::Walk,
    )
}

/// [`resolve_method_on_type`] for a call through a value another TS/JS
/// module exports (`resolve_imported_instance_member`'s value), whose class
/// `preferred_fqn` names by the file declaring it: such a call walks no
/// supertype where the context reads the edges
/// ([`Supertypes::ImportedValue`]).
pub(crate) fn resolve_method_on_imported_value(
    type_name: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
    preferred_fqn: Option<&str>,
) -> Option<ResolvedRef> {
    method_on_type(
        type_name,
        method_name,
        reference,
        context,
        confidence,
        resolved_by,
        preferred_fqn,
        0,
        Supertypes::ImportedValue,
    )
}

/// Whether [`method_on_type`] may take the member from the type's
/// supertypes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Supertypes {
    /// When the type declares no such member, from its supertypes
    /// ([`resolve_method_on_type`]).
    Walk,
    /// The value comes from another module
    /// ([`resolve_method_on_imported_value`]): as [`Self::Walk`], except
    /// that a TS/JS-family call walks nothing where the context reads the
    /// supertype edges.
    ImportedValue,
    /// Only a member the type declares.
    Skip,
}

/// [`resolve_method_on_type`], walking the type's supertypes as
/// [`Supertypes`] says.
#[allow(clippy::too_many_arguments)]
fn method_on_type(
    type_name: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
    preferred_fqn: Option<&str>,
    depth: u32,
    supertypes: Supertypes,
) -> Option<ResolvedRef> {
    let method_candidates = nodes_named(context, method_name);
    let want = format!("{type_name}::{method_name}");
    let mut explicit_passed = false;
    let matches: Vec<Arc<Node>> = method_candidates
        .into_iter()
        .filter(|m| {
            // One language family shares one type system: a `.tsx` caller
            // reaches a `.ts` class's method (upstream #1862). A Dart named
            // constructor is reached through its class, never a value of it
            // ([`callable_on_a_value`]).
            if !(m.kind == NodeKind::Method
                && same_language_family(m.language, reference.language)
                && (m.qualified_name == want || m.qualified_name.ends_with(&format!("::{want}")))
                && callable_on_a_value(m, reference, context))
            {
                return false;
            }
            // A C# explicit interface implementation (`void IFoo.Stop()`)
            // is no member of its class by its name: the class's call or
            // method group reaches what its bases declare (KEEP-RUST).
            let explicit = m.language == Language::CSharp
                && crate::csharp_types::csharp_member_head(m, context).explicit;
            explicit_passed |= explicit;
            !explicit
        })
        .collect();

    // Go: only the declaring package's methods count, then what its
    // declaration embeds; `preferred_fqn` is that package's directory
    // (upstream #2323).
    if reference.language == Language::Go
        && let Some(pkg_dir) = preferred_fqn
        && let Some(scoped) = crate::go_packages::resolve_go_method_in_package(
            type_name,
            method_name,
            pkg_dir,
            &matches,
            reference,
            context,
            confidence,
            resolved_by,
            depth,
        )
    {
        return scoped;
    }

    if matches.is_empty() {
        // Conformance fallback via supertypes (name-matcher.ts:289-305).
        if supertypes != Supertypes::Skip && depth < 4 {
            // A TS/JS type the call's own file declares takes the member its
            // own supertypes declare before any type of the same name
            // elsewhere is asked; the walk by name then follows classes'
            // supertypes only (upstream #2726).
            let es = is_js_family(reference.language);
            // KEEP-RUST: a TS/JS walk (JavaScript, TypeScript, their JSX
            // forms and the components' scripts) is only for a type the
            // call's own file writes (a typed local, a field, a `new`
            // expression). A value imported from another module walks
            // nothing, whichever file its module's import of the class leads
            // to, the call's own included through a cycle: a sync that edits
            // only that module or what its import reaches would leave the
            // call as it was. Such a call says so itself
            // ([`Supertypes::ImportedValue`]); the file `preferred_fqn`
            // names does not decide, so a typed local may pass the file
            // declaring its class and keep its walk. An awaited value walks
            // nothing either when another module declares the awaited
            // function ([`Supertypes::Skip`]). Colby walks both.
            // A context that reads no edges walks by name as before.
            let edge_walk = depth == 0 && context.reads_supertype_nodes();
            if edge_walk && es && supertypes == Supertypes::ImportedValue {
                return None;
            }
            // A JavaScript or JSX walk climbs edges only.
            let js_walk =
                edge_walk && matches!(reference.language, Language::JavaScript | Language::Jsx);
            // From the declaration in the file `preferred_fqn` names, the
            // class the call's file imports, when it names one; else in the
            // call's own file (upstream `esInheritedMethod(…, preferredFqn ??
            // ref.filePath)`, #2641).
            if depth == 0
                && es
                && let Some(inherited) = es_inherited_method(
                    type_name,
                    method_name,
                    preferred_fqn.unwrap_or(&reference.file_path),
                    reference,
                    context,
                )
            {
                return Some(ResolvedRef::new(
                    reference.clone(),
                    inherited.id.clone(),
                    confidence,
                    resolved_by,
                ));
            }
            // From the one class the call can see: never the other classes of
            // a name it reached.
            if js_walk {
                return es_class_walk(type_name, method_name, reference, context).map(
                    |inherited| {
                        ResolvedRef::new(
                            reference.clone(),
                            inherited.id.clone(),
                            confidence,
                            resolved_by,
                        )
                    },
                );
            }
            // A Java or Kotlin supertype is asked by the chain of types that
            // names it first (`AssistantMessage::Builder`, not every
            // `Builder`), then by its name, for an edge that reached a
            // namesake (upstream #3051 `jvmSupertypeChains`).
            if !es
                && matches!(reference.language, Language::Java | Language::Kotlin)
                && context.reads_supertype_nodes()
            {
                let mut tried = HashSet::new();
                for (chain, name) in crate::jvm_supertypes::jvm_supertype_chains(
                    type_name,
                    reference.language,
                    context,
                ) {
                    let asked = if chain == name {
                        vec![chain]
                    } else {
                        vec![chain, name]
                    };
                    for supertype in asked {
                        if !tried.insert(supertype.clone()) {
                            continue;
                        }
                        if let Some(via) = resolve_method_on_type(
                            &supertype,
                            method_name,
                            reference,
                            context,
                            confidence,
                            resolved_by,
                            preferred_fqn,
                            depth + 1,
                        ) {
                            return Some(via);
                        }
                    }
                }
                return None;
            }
            let mut supertypes = if es {
                es_class_supertypes(type_name, reference.language, context)
            } else {
                context.get_supertypes(type_name, reference.language)
            };
            // Past a C# explicit implementation the class's base classes come
            // before the interfaces it lists, whose members are none of the
            // class's: `l.Stop()` on `Late : Zed, IFoo` is `Zed`'s.
            if explicit_passed && reference.language == Language::CSharp {
                supertypes.sort_by_key(|supertype| {
                    crate::csharp_calls::is_interface_only(supertype, context)
                });
            }
            for supertype in supertypes {
                if let Some(via) = resolve_method_on_type(
                    &supertype,
                    method_name,
                    reference,
                    context,
                    confidence,
                    resolved_by,
                    preferred_fqn,
                    depth + 1,
                ) {
                    return Some(via);
                }
            }
        }
        // A Dart extension's member: no declaration of the type has it, so an
        // extension `on` the type (or a supertype) supplies it — `s.shout()`
        // on an enum through `extension ShapeInfo on Shape` (upstream #2338).
        if reference.language == Language::Dart
            && depth == 0
            && let Some(member) = crate::dart_members::dart_extension_member_of(
                type_name,
                method_name,
                reference,
                context,
            )
        {
            return Some(ResolvedRef::new(
                reference.clone(),
                member.id.clone(),
                confidence,
                resolved_by,
            ));
        }
        return None;
    }

    // TS/JS and their components' scripts: `preferred_fqn` is the file
    // declaring the class the caller means (upstream #2641's branch as #2644
    // widens it to Vue, Svelte and Astro; OD-B57), so a value's file can name
    // which of several same-named classes it holds.
    let es_import = crate::import_resolver::is_esm_import_language(reference.language);
    if matches.len() > 1
        && es_import
        && let Some(file) = preferred_fqn
        && let Some(chosen) = matches.iter().find(|m| m.file_path == file)
    {
        return Some(ResolvedRef::new(
            reference.clone(),
            chosen.id.clone(),
            confidence,
            resolved_by,
        ));
    }

    if matches.len() > 1 && reference.language != Language::Go && !es_import {
        if let Some(fqn) = preferred_fqn {
            let ext = if reference.language == Language::Kotlin {
                ".kt"
            } else {
                ".java"
            };
            let fqn_path = format!("{}{}", fqn.replace('.', "/"), ext);
            if let Some(chosen) = matches.iter().find(|m| {
                let fp = m.file_path.replace('\\', "/");
                fp.ends_with(&fqn_path) || fp.ends_with(&format!("/{fqn_path}"))
            }) {
                return Some(ResolvedRef::new(
                    reference.clone(),
                    chosen.id.clone(),
                    confidence,
                    resolved_by,
                ));
            }
        }
    }

    // Language-agnostic ambiguity: several same-named methods survive (ODR clash
    // / separate translation units). Prefer the call site's own file (#1079).
    // Runs AFTER the preferred_fqn block, so Java/Kotlin import disambiguation
    // (#314), whose target is intentionally in another file, is unaffected.
    let ordered = prefer_call_site_file(matches, &reference.file_path);
    Some(ResolvedRef::new(
        reference.clone(),
        ordered[0].id.clone(),
        confidence,
        resolved_by,
    ))
}

/// The method `method_name` a TS/JS class or interface `type_name` declared
/// in `file` gets from its supertypes, through that declaration's own
/// `extends` and `implements` edges (upstream `esInheritedMethod`, #2726):
/// [`es_method_above`] from the declarations `file` holds. The walk by name
/// ([`es_class_supertypes`]) unions the supertypes of every type of the
/// name and looks the method up by its name again, so a supertype declared
/// in many files (vscode's `IDisposable`, in eleven) gave whichever came
/// first, another app's included. `None` when `file` declares no such type,
/// none of its supertypes has the member, or the context reads no edges.
fn es_inherited_method(
    type_name: &str,
    method_name: &str,
    file: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    if !context.reads_supertype_nodes() {
        return None;
    }
    es_method_above(
        &es_declarations_in(type_name, file, context),
        method_name,
        reference,
        context,
    )
}

/// The method `method_name` of the TS/JS class or interface `type_name`
/// that `file` declares: its own, else one its supertypes declare through
/// that declaration's own `extends` and `implements` edges
/// ([`es_method_above`]), else `None`, whatever other type of the name has
/// one. For a receiver whose type the port reads through the import (a
/// namespace's class, an alias, a default import, an element of a field, a
/// constructed object, one of a type's properties): it is that declaration
/// (B-TS3).
pub(crate) fn es_method_on_declaration(
    type_name: &str,
    method_name: &str,
    file: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
) -> Option<ResolvedRef> {
    let mut starts = es_declarations_in(type_name, file, context);
    // An imported default is a specific declaration. A namesake in a
    // nested scope cannot supply a method ahead of the default's bases.
    if file != reference.file_path
        && (starts.len() > 1
            || starts
                .first()
                .is_some_and(|n| n.qualified_name != type_name))
        && let Some(default) =
            crate::import_resolver::stated_default_of(file, reference.language, context)
        && default.file_path == file
        && default.name == type_name
    {
        starts.retain(|decl| decl.id == default.id);
    }
    let want = format!("{type_name}::{method_name}");
    let own = nodes_named(context, method_name).into_iter().find(|m| {
        m.kind == NodeKind::Method
            && m.file_path == file
            && same_language_family(m.language, reference.language)
            && (m.qualified_name == want || m.qualified_name.ends_with(&format!("::{want}")))
            && starts
                .iter()
                .any(|decl| m.start_line >= decl.start_line && m.end_line <= decl.end_line)
    });
    let method = own.or_else(|| es_method_above(&starts, method_name, reference, context))?;
    Some(ResolvedRef::new(
        reference.clone(),
        method.id.clone(),
        confidence,
        resolved_by,
    ))
}

/// The TS/JS classes and interfaces named `type_name` that `file` declares.
fn es_declarations_in(
    type_name: &str,
    file: &str,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    nodes_named(context, type_name)
        .into_iter()
        .filter(|n| n.file_path == file && matches!(n.kind, NodeKind::Class | NodeKind::Interface))
        .collect()
}

/// The method `method_name` the supertypes of the declarations `starts`
/// declare, through each declaration's own `extends` and `implements`
/// edges: the member a supertype's own declaration has, each supertype and
/// then its own supertypes, in the order the clauses write them, four
/// levels up. A supertype whose edges lead nowhere ends its branch; no
/// other type of its name is asked.
fn es_method_above(
    starts: &[Arc<Node>],
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    fn inherited(
        decl: &Node,
        depth: u32,
        want: &str,
        reference: &RefView,
        seen: &mut HashSet<String>,
        methods: &[Arc<Node>],
        context: &dyn ResolutionContext,
    ) -> Option<Arc<Node>> {
        for base in context.get_supertype_nodes(&decl.id) {
            if !seen.insert(base.id.clone()) {
                continue;
            }
            let qualified = format!("{}::{want}", base.name);
            let own = methods.iter().find(|m| {
                same_language_family(m.language, reference.language)
                    && (m.qualified_name == qualified
                        || m.qualified_name.ends_with(&format!("::{qualified}")))
                    && m.file_path == base.file_path
                    && m.start_line >= base.start_line
                    && m.end_line <= base.end_line
            });
            if let Some(own) = own {
                return Some(Arc::clone(own));
            }
            if depth < 3
                && let Some(above) =
                    inherited(&base, depth + 1, want, reference, seen, methods, context)
            {
                return Some(above);
            }
        }
        None
    }
    if starts.is_empty() {
        return None;
    }
    let methods: Vec<Arc<Node>> = nodes_named(context, method_name)
        .into_iter()
        .filter(|m| m.kind == NodeKind::Method)
        .collect();
    let mut seen: HashSet<String> = starts.iter().map(|decl| decl.id.clone()).collect();
    starts.iter().find_map(|decl| {
        inherited(
            decl,
            0,
            method_name,
            reference,
            &mut seen,
            &methods,
            context,
        )
    })
}

/// The method `method_name` a JavaScript or JSX value of the class
/// `type_name` gets from a base, when the call's own file, which names the
/// type, declares no class or interface of the name ([`es_inherited_method`]
/// walked one it declares already): the one class that file can see,
/// climbing each class's own `extends` edge ([`es_method_above`]). A file
/// that imports the name sees only the class the import binds, when that
/// class has the name and the call's language, whatever other classes the
/// project has of the name: a package's, one that doesn't resolve, or
/// another module's function is no class (upstream's
/// `tsOutsideTypeDeclaration` gate, for a package's). A file that declares
/// the name itself, as no class, sees none. A file that does neither sees
/// the one class of the name in the call's language. Upstream unions the
/// bases of every class of the name at each level (`esClassSupertypes`),
/// so a value of one `Widget` took another module's `Widget`'s base. A
/// class or interface the file declares, none visible, or more than one
/// walks nothing.
fn es_class_walk(
    type_name: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let file = reference.file_path.as_str();
    if !es_declarations_in(type_name, file, context).is_empty() {
        return None;
    }
    let language = reference.language;
    let classes = context
        .get_nodes_by_name_shared(type_name)
        .into_iter()
        .filter(|class| class.language == language && class.kind == NodeKind::Class);
    let start: Vec<Arc<Node>> =
        match imported_binding(type_name, file, language, reference, context) {
            Some(bound) => classes
                .filter(|class| bound.as_ref().is_some_and(|node| node.id == class.id))
                .collect(),
            None if declares_binding(type_name, file, context) => return None,
            None => {
                let classes: Vec<Arc<Node>> = classes.collect();
                if classes.len() != 1 {
                    return None;
                }
                classes
            }
        };
    es_method_above(&start, method_name, reference, context)
}

/// Whether `file_path` declares a value or type that is no class or
/// interface under the name `written` starts with (a function, a variable,
/// a constant, an enum or a type alias), as a JavaScript file's own
/// `function Widget() {}` does. A class or interface of the name ends
/// [`es_class_walk`] before it asks.
fn declares_binding(written: &str, file_path: &str, context: &dyn ResolutionContext) -> bool {
    let Some(binding) =
        leading_dotted_identifier(written.trim()).and_then(|name| name.split('.').next())
    else {
        return false;
    };
    context
        .get_nodes_by_name_shared(binding)
        .iter()
        .any(|node| {
            node.file_path == file_path
                && matches!(
                    node.kind,
                    NodeKind::Function
                        | NodeKind::Variable
                        | NodeKind::Constant
                        | NodeKind::Enum
                        | NodeKind::TypeAlias
                )
        })
}

/// The supertypes, by name, of the TS/JS classes named `type_name` (upstream
/// `esClassSupertypes`, #2726): the walk by name without an interface's
/// supertypes, which only [`es_inherited_method`] reads, from the
/// interface's own declaration. Through any interface of the name, a type
/// from a package or a global namespace (`NodeJS.ReadableStream`) reached
/// the supertypes of the project's own `ReadableStream`, and a type whose
/// import doesn't resolve those of whichever app declares one. A context
/// that reads no edges walks by name as before. A JavaScript or JSX walk
/// reads none of this: it climbs edges ([`es_class_walk`]).
fn es_class_supertypes(
    type_name: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Vec<String> {
    if !context.reads_supertype_nodes() {
        return context.get_supertypes(type_name, language);
    }
    let mut names = std::collections::BTreeSet::new();
    for class in context.get_nodes_by_name_shared(type_name) {
        if class.language != language || class.kind != NodeKind::Class {
            continue;
        }
        for supertype in context.get_supertype_nodes(&class.id) {
            if !supertype.name.is_empty() && supertype.name != type_name {
                names.insert(supertype.name.clone());
            }
        }
    }
    names.into_iter().collect()
}

/// The file declaring the type `file_path` imports under the name `written`
/// starts with (`Store`, `async.Delayer`), or `None` when that file imports
/// no such name or the import names a file or the file itself (upstream
/// `tsImportedTypeFile`, #2641, as #2644 asks it for an imported value's
/// file; OD-B57). The import is resolved as resolution resolves it, from
/// `file_path`. Upstream's merged-ambient exclusion is not ported: the port
/// has no ambient-module scan.
pub(crate) fn ts_imported_type_file(
    written: &str,
    file_path: &str,
    language: Language,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    use crate::ts_typed_receivers::TsImportBinding;
    match crate::ts_typed_receivers::ts_import_binding(
        written, file_path, language, reference, context,
    ) {
        TsImportBinding::Declared { file, .. } | TsImportBinding::Statement { file } => Some(file),
        TsImportBinding::Unbound | TsImportBinding::Outside => None,
    }
}

/// The node `file_path`'s import binds under the name `written` starts
/// with, resolved as resolution resolves it from `file_path`: `None` when
/// that file imports no such name, `Some(None)` when the import binds no
/// project node (a package's, or one that doesn't resolve).
fn imported_binding(
    written: &str,
    file_path: &str,
    language: Language,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<Arc<Node>>> {
    let name = leading_dotted_identifier(written.trim())?;
    let binding = name.split('.').next()?;
    if !context
        .get_import_mappings(file_path, language)
        .iter()
        .any(|mapping| mapping.local_name == binding)
    {
        return None;
    }
    let view = RefView {
        row_id: None,
        reference_name: name.to_string(),
        reference_kind: EdgeKind::References,
        file_path: file_path.to_string(),
        language,
        ..reference.clone()
    };
    Some(
        crate::import_resolver::resolve_via_import(&view, context)
            .and_then(|imported| context.get_node_by_id_shared(&imported.target_node_id)),
    )
}

/// Whether an Erlang reference is a macro use, `?NAME` or `?NAME(…)`: the
/// source at its byte column starts with `?` (OD-B58). A function or remote
/// call carries its arity or module in its name and is none.
fn is_erlang_macro_use(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    if reference.language != Language::Erlang
        || !matches!(
            reference.reference_kind,
            EdgeKind::Calls | EdgeKind::References
        )
        || reference.reference_name.contains(['/', ':'])
    {
        return false;
    }
    let (Ok(row), Ok(column)) = (
        usize::try_from(reference.line - 1),
        usize::try_from(reference.column),
    ) else {
        return false;
    };
    // The line through the file's line index, not a split from the top of
    // the file for every reference (W7-24 cost, OD-B73).
    context
        .source_facts(&reference.file_path)
        .is_some_and(|facts| {
            facts
                .raw_line(row)
                .and_then(|line| line.get(column..))
                .is_some_and(|rest| rest.starts_with('?'))
        })
}

/// Last `::`-separated segment of a C++ name (`cppLastSegment`,
/// `name-matcher.ts:572-575`).
pub(crate) fn cpp_last_segment(name: &str) -> &str {
    name.split("::")
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or(name)
}

/// Does the graph hold a class/struct/union named `name`'s last segment?
/// (`cppClassExists`, `name-matcher.ts:621-626`).
fn cpp_class_exists(name: &str, reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let last = cpp_last_segment(name);
    nodes_named(context, last).iter().any(|n| {
        matches!(n.kind, NodeKind::Class | NodeKind::Struct | NodeKind::Union)
            && n.language == reference.language
    })
}

/// Escape a receiver for embedding in a `Regex` (the JS
/// `/[.*+?^${}()|[\]\\]/g` set, `name-matcher.ts:523`).
pub(crate) fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(
            c,
            '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// cv-qualifiers and `__restrict`, before or after a declarator's `*` or
/// `&` (upstream #2536 `CPP_DECLARATOR_CV`): `Iterator* const iter`,
/// `Slice const& key`.
const CPP_DECLARATOR_CV: &str = r"(?:const|volatile|__restrict__|__restrict)";

/// What a pointer or reference declarator may carry after its `*` or `&`
/// (upstream #2536 `CPP_DECLARATOR_ANNOTATION`): clang's and abseil's
/// nullability annotations, and the ALL-CAPS macros the extractor blanks for
/// the parser (protobuf's `Arena* PROTOBUF_NULLABLE arena`).
const CPP_DECLARATOR_ANNOTATION: &str = r"(?:absl_nonnull|absl_nullable|absl_nullability_unknown|_Nonnull|_Nullable|_Null_unspecified|[A-Z][A-Z0-9]*_[A-Z0-9_]*)";

/// The declarator pattern's parts, spelled with `word` for `\w`, `space` for
/// `\s`, `boundary` for `\b` and `free` for a character of a template
/// argument list that opens or closes none (`[^<>;=(){}]`).
fn declarator_pattern(
    escaped_receiver: &str,
    word: &str,
    space: &str,
    boundary: &str,
    free: &str,
) -> String {
    let declared = declarator_type_pattern(word, space, boundary, free);
    // An annotation macro's call after a declared name: leveldb's
    // `VersionSet* const versions_ GUARDED_BY(mutex_);`.
    let trailing = format!(r"{boundary}[A-Z][A-Z0-9]*_[A-Z0-9_]*{space}*\([^()]*\)");
    format!(r"({declared}){space}*{boundary}{escaped_receiver}{boundary}(?:{space}*{trailing})*")
}

/// A declared type as the declarator pattern reads it, what it carries
/// included: `const FieldDescriptor* PROTOBUF_NULLABLE*` (upstream #2536
/// `CPP_DECLARATOR_TYPE`), spelled as [`declarator_pattern`] says.
fn declarator_type_pattern(word: &str, space: &str, boundary: &str, free: &str) -> String {
    let cv = format!("{boundary}{CPP_DECLARATOR_CV}{boundary}");
    let annotation = format!("{boundary}{CPP_DECLARATOR_ANNOTATION}{boundary}");
    // A template argument list, nested up to three deep, its `<`s and `>`s
    // paired (upstream #2553 `CPP_TEMPLATE_ARGUMENTS`): on a line declaring
    // `const std::vector<A*>& a, const std::vector<B>& b` the list read for
    // `b` is `<B>`.
    let arguments = format!("<(?:{free}|<(?:{free}|<{free}*>)*>)*>");
    // The class template a member type is written in (upstream #2573):
    // `SkipList<Key, Comparator>::Iterator iter` is SkipList's `Iterator`,
    // which read from its `Iterator` alone was the namespace's own.
    let member = format!(r"(?:{space}*::{space}*[A-Za-z_][{word}:]*)?");
    format!(
        r"[A-Za-z_][{word}:]*(?:{space}*{arguments}{member})?(?:{space}*(?:{cv}|[*&]+(?:{space}*{annotation})*))*"
    )
}

/// Is `line` (code) a declared type and nothing else, what may come before
/// a type included (upstream #2555 `CPP_TYPE_LINE`): `const std::map<int,
/// Foo*>&`?
pub(crate) fn is_cpp_type_line(line: &str) -> bool {
    static TYPE_LINE: OnceLock<Regex> = OnceLock::new();
    TYPE_LINE
        .get_or_init(|| {
            Regex::new(&format!(
                r"^\s*(?:(?:const|volatile|static|mutable|constexpr|inline)\s+)*{}\s*$",
                declarator_type_pattern(r"\w", r"\s", r"\b", r"[^<>;=(){}]")
            ))
            .expect("type line")
        })
        .is_match(&cpp_deep_template_arguments_blanked(line))
}

/// How many template argument lists inside one another the declarator
/// patterns pair (upstream #2553 `CPP_TEMPLATE_ARGUMENTS`).
const CPP_PATTERN_TEMPLATE_DEPTH: usize = 3;

/// `text` with the `<` and `>` of every template argument list nested
/// inside [`CPP_PATTERN_TEMPLATE_DEPTH`] others replaced by `#`, byte for
/// byte, so that a declarator pattern, which pairs three levels, pairs lists
/// of any depth (`std::map<int, std::vector<std::pair<int, std::set<Foo>>>>`),
/// and what it captures is cut from `text` at the same columns. Brackets pair
/// as the pattern pairs them: within a run of text holding none of
/// `;=(){}`, each `>` closes the latest `<` still open there, and a `<` that
/// no `>` closes, or a `>` that closes none, stays as it is, so a type whose
/// brackets don't pair reads as before. One pass over the bytes, the text
/// itself when no list nests that deep.
pub(crate) fn cpp_deep_template_arguments_blanked(text: &str) -> std::borrow::Cow<'_, str> {
    let bytes = text.as_bytes();
    if bytes.iter().filter(|&&byte| byte == b'<').count() <= CPP_PATTERN_TEMPLATE_DEPTH {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut paired = vec![false; bytes.len()];
    let mut open: Vec<usize> = Vec::new();
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'<' => open.push(at),
            b'>' => {
                if let Some(opened) = open.pop() {
                    paired[opened] = true;
                    paired[at] = true;
                }
            }
            b';' | b'=' | b'(' | b')' | b'{' | b'}' => open.clear(),
            _ => {}
        }
    }
    let mut out = bytes.to_vec();
    let mut depth = 0usize;
    let mut blanked = false;
    for (at, &byte) in bytes.iter().enumerate() {
        if !paired[at] {
            continue;
        }
        if byte == b'<' {
            depth += 1;
        }
        if depth > CPP_PATTERN_TEMPLATE_DEPTH {
            out[at] = b'#';
            blanked = true;
        }
        if byte == b'>' {
            depth -= 1;
        }
    }
    if !blanked {
        return std::borrow::Cow::Borrowed(text);
    }
    // Only ASCII bytes changed, to ASCII.
    String::from_utf8(out).map_or(std::borrow::Cow::Borrowed(text), std::borrow::Cow::Owned)
}

/// What the declarator `pattern` ([`build_declarator_regex`],
/// [`build_ascii_declarator_regex`]) reads on `line`, its template argument
/// lists paired at any depth ([`cpp_deep_template_arguments_blanked`]): the
/// declared type, cut from `line` without the annotations it reads past
/// ([`cpp_declarator_type`]), and the byte where the match ends.
/// [`cpp_declarator_captures`] with where the match starts: `(type, start,
/// end)`.
pub(crate) fn cpp_declarator_match(pattern: &Regex, line: &str) -> Option<(String, usize, usize)> {
    let read = cpp_deep_template_arguments_blanked(line);
    let caps = pattern.captures(&read)?;
    let whole = caps.get(0)?;
    let declared = caps.get(1).map_or("", |found| &line[found.range()]);
    Some((cpp_declarator_type(declared), whole.start(), whole.end()))
}

pub(crate) fn cpp_declarator_captures(pattern: &Regex, line: &str) -> Option<(String, usize)> {
    let read = cpp_deep_template_arguments_blanked(line);
    let caps = pattern.captures(&read)?;
    let whole = caps.get(0)?;
    let declared = caps.get(1).map_or("", |found| &line[found.range()]);
    Some((cpp_declarator_type(declared), whole.end()))
}

/// Declarator regex matching `Type recv`, `Type* recv`, `Type<X> recv`, etc.,
/// requiring a declarator terminator after the receiver (`buildDeclaratorRegex`,
/// `name-matcher.ts:506-510`). The terminator is matched manually (the regex
/// crate has no lookahead), so this captures up to and through the receiver
/// word and the annotation calls after it. Qualifiers and annotations around
/// the name are read past (upstream #2536), and [`cpp_declarator_type`]
/// drops the annotations from the type.
pub(crate) fn build_declarator_regex(escaped_receiver: &str) -> Regex {
    Regex::new(&declarator_pattern(
        escaped_receiver,
        r"\w",
        r"\s",
        r"\b",
        r"[^<>;=(){}]",
    ))
    .expect("declarator regex")
}

/// [`build_declarator_regex`]'s pattern spelled over ASCII, for a line of
/// ASCII text: there each class and word boundary matches exactly what the
/// Unicode one does, and none builds the UTF-8 automata a Unicode class
/// compiles to (`\w`, `\s`, a negated class), which made the pattern a
/// leveldb index compiled for most member calls cost most of its memory
/// over v0.54.0 at 32 threads (W4d end).
pub(crate) fn build_ascii_declarator_regex(escaped_receiver: &str) -> Regex {
    // `\s` is `[\x09-\x0D\x20]` on ASCII, `\w` `[0-9A-Za-z_]`, and
    // `[^<>;=(){}]` every other ASCII character.
    Regex::new(&declarator_pattern(
        escaped_receiver,
        "0-9A-Za-z_",
        r"[\x09-\x0D\x20]",
        r"(?-u:\b)",
        r"[\x00-\x27\x2A-\x3A\x3F-\x7A\x7C\x7E\x7F]",
    ))
    .expect("ASCII declarator regex")
}

/// A type the declarator pattern read, without the annotations it reads past
/// after a `*` or `&`, outside template arguments (upstream #2536
/// `cppDeclaratorType`): `Arena* PROTOBUF_NULLABLE` → `Arena*`. An ALL-CAPS
/// word stands for an annotation only there, so a type's own name stays
/// (`OS_HANDLE* const h`), and so do its cv-qualifiers, which what reads a
/// type reads past. A type with nothing to drop comes back as it is.
/// Linear in the text.
pub(crate) fn cpp_declarator_type(text: &str) -> String {
    static ANNOTATION: OnceLock<Regex> = OnceLock::new();
    let annotation = ANNOTATION.get_or_init(|| {
        Regex::new(&format!("^{CPP_DECLARATOR_ANNOTATION}$")).expect("declarator annotation")
    });
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut depth = 0i64;
    let mut after_pointer = false;
    let mut dropped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let starts_word = depth == 0
            && (bytes[i] == b'_' || bytes[i].is_ascii_alphabetic())
            && (i == 0 || !(is_regex_word_byte(bytes[i - 1]) || bytes[i - 1] == b':'));
        if starts_word {
            let mut end = i + 1;
            while end < bytes.len() && is_regex_word_byte(bytes[end]) {
                end += 1;
            }
            let word = &text[i..end];
            if after_pointer && annotation.is_match(word) {
                dropped = true;
            } else {
                out.push_str(word);
                after_pointer = false;
            }
            i = end;
            continue;
        }
        let c = text[i..].chars().next().unwrap_or(' ');
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            '*' | '&' if depth == 0 => after_pointer = true,
            _ if depth == 0 && !c.is_whitespace() => after_pointer = false,
            _ => {}
        }
        out.push(c);
        i += c.len_utf8();
    }
    if dropped {
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        text.to_string()
    }
}

/// Is `byte` an ASCII word character (`[0-9A-Za-z_]`)?
fn is_regex_word_byte(byte: u8) -> bool {
    byte == b'_' || byte.is_ascii_alphanumeric()
}

/// Whether `line` could match [`build_declarator_regex`]'s pattern for
/// `receiver`; never false where it does. The pattern writes the receiver as
/// a word right after a type, past whitespace, and a type ends in a word
/// character, `:`, `>`, `*` or `&`.
pub(crate) fn may_declare_cpp_receiver(line: &str, receiver: &str) -> bool {
    receiver.is_empty()
        || word_occurrences(line, receiver).any(|at| {
            line[..at]
                .trim_end()
                .chars()
                .next_back()
                .is_some_and(|c| is_regex_word_char(c) || matches!(c, ':' | '>' | '*' | '&'))
        })
}

/// Whether `line` could be one [`CppRebinding::rebinds`] reads for
/// `receiver`; never false where it is. A range-`for` writes `for` and the
/// receiver before a `:`, a structured binding `auto` and a `[`.
fn may_rebind_cpp_receiver(line: &str, receiver: &str) -> bool {
    receiver.is_empty()
        || (line.contains("for")
            && occurrences(line, receiver)
                .any(|at| line[at + receiver.len()..].trim_start().starts_with(':')))
        || (line.contains("auto") && line.contains('['))
}

/// Does a `>` in a declared C++ type close no `<` (upstream #2443
/// `cppTypeBeganAbove`)? Then the type began on an earlier line (rocksdb's
/// `std::unique_ptr<BlobContents>>>& blob_reqs` under
/// `autovector<std::pair<BlobRangeReadRequest*,`), or the text is an
/// expression (`i < a->b->c`).
pub(crate) fn cpp_type_began_above(type_name: &str) -> bool {
    let mut depth = 0usize;
    for c in type_name.chars() {
        match c {
            '<' => depth += 1,
            '>' => match depth.checked_sub(1) {
                Some(open) => depth = open,
                None => return true,
            },
            _ => {}
        }
    }
    false
}

/// A C++ declarator scan's captured type (`std::vector<Slice>*`,
/// `autovector<std::pair<int, FileMetaData*>>&`) as receiver inference reads
/// it (upstream `normalizeCppTypeName`, the shape after #2443): `&` / `*`,
/// cv-qualifiers, `typename` / `class` / `struct` and the template
/// arguments, nested ones with them, dropped (`Table<int, Box<int>>` →
/// `Table`, never `Table >`, which names no class). `None` when the text
/// names no type: what is left of a type begun on an earlier line names a
/// template argument's type, not the declared one, and `return x` /
/// `delete x` declare nothing. Upstream keeps only the last `::` segment; the
/// namespaces a declaration writes stay here (`port::Mutex`), as they always
/// have, and [`resolve_method_on_type`] matches the qualified tail. A capture
/// ending in `::` is the receiver's own qualifier, not a type: leveldb's
/// `leveldb::g_env = leveldb::Env::Default();` declares nothing, and the scan
/// goes on to `leveldb::Env* g_env` (upstream reads the type `leveldb` there;
/// this scan never has).
pub(crate) fn normalize_cpp_type_name(raw: &str) -> Option<String> {
    if cpp_type_began_above(raw) {
        return None;
    }
    let bare = crate::cpp_type_aliases::strip_template_arguments(&raw.replace(['&', '*'], " "));
    let normalized = bare
        .split_whitespace()
        .filter(|word| {
            !matches!(
                *word,
                "const"
                    | "volatile"
                    | "mutable"
                    | "typename"
                    | "class"
                    | "struct"
                    | "__restrict"
                    | "__restrict__"
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    let last = normalized.rsplit("::").next()?.trim();
    (!last.is_empty() && !CPP_NON_TYPE_TOKENS.contains(&last)).then_some(normalized)
}

/// A C++ source line as code, for reading declarations (upstream #2413
/// `cppCodeOf`, #2552): `None` for a `// …` line, else the line with its
/// comments blanked, columns kept. Receiver inference read leveldb's `// …
/// non-null imm_` as a declaration of `imm_` with the type `null`. A line
/// inside a block comment is blank by the time it gets here
/// ([`crate::cpp_receivers::cpp_literals_blanked`]): a line starting with
/// `*` is not one by that alone, as `*widget_;` continuing a declaration is
/// not.
pub(crate) fn cpp_code_of(line: &str) -> Option<String> {
    // A line without a `/` holds no comment: it is its own code.
    if !line.contains('/') {
        return Some(line.to_string());
    }
    static COMMENT_LINE: OnceLock<Regex> = OnceLock::new();
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    let comment_line = COMMENT_LINE.get_or_init(|| Regex::new(r"^\s*//").expect("comment line"));
    if comment_line.is_match(line) {
        return None;
    }
    let block = BLOCK.get_or_init(|| Regex::new(r"/\*.*?\*/").expect("block comment"));
    let mut code = block
        .replace_all(line, |found: &regex::Captures<'_>| {
            " ".repeat(found[0].len())
        })
        .into_owned();
    // A block comment opening here runs past the line.
    if let Some(open) = code.find("/*") {
        code.truncate(open);
    }
    if let Some(comment) = code.find("//") {
        code.truncate(comment);
    }
    Some(code)
}

/// Patterns for a line that declares a C++ receiver in a form the
/// declarator pattern doesn't read (upstream #2413 `cppRebindsReceiver`): a
/// range-`for` variable (`for (const Foo& x : xs)`) or a structured binding
/// (`auto [x, y] = …`).
struct CppRebinding {
    range_variable: Regex,
    binding: Regex,
}

impl CppRebinding {
    fn new(escaped_receiver: &str) -> Option<Self> {
        Some(Self {
            range_variable: Regex::new(&format!(r"\b{escaped_receiver}\s*:")).ok()?,
            binding: Regex::new(&format!(
                r"\bauto\s*&{{0,2}}\s*\[[^\]]*\b{escaped_receiver}\b[^\]]*\]"
            ))
            .ok()?,
        })
    }

    fn rebinds(&self, line: &str) -> bool {
        static FOR: OnceLock<Regex> = OnceLock::new();
        let range_for = FOR.get_or_init(|| Regex::new(r"\bfor\s*\(").expect("range for"));
        // `x :` after a `for (`, not `x::`.
        let in_range_for = range_for.find(line).is_some_and(|open| {
            let rest = &line[open.end()..];
            self.range_variable
                .find_iter(rest)
                .any(|variable| !rest[variable.end()..].starts_with(':'))
        });
        in_range_for || self.binding.is_match(line)
    }
}

/// The char following the receiver word must be a declarator terminator
/// (`;=,)[{(` or end-of-line) — mirrors the upstream lookahead `(?=[;=,)\[{(]|$)`
/// (`name-matcher.ts:508`), which the regex crate cannot express directly.
pub(crate) fn declarator_terminator_ok(line: &str, match_end: usize) -> bool {
    match line[match_end..].chars().find(|c| !c.is_whitespace()) {
        None => true,
        Some(c) => matches!(c, ';' | '=' | ',' | ')' | '[' | '{' | '('),
    }
}

/// The initializer of `auto receiver_name = …;` on `line`, when the line
/// holds it (upstream #2492 `cppAutoInitializer`).
fn cpp_auto_initializer(line: &str, receiver_name: &str) -> Option<String> {
    let escaped = regex_escape(receiver_name);
    let assign = Regex::new(&format!(r"\b{escaped}\b\s*=\s*([^;]+)")).ok()?;
    let init = assign.captures(line)?.get(1)?.as_str().trim();
    (!init.is_empty()).then(|| init.to_string())
}

/// The whole initializer of `auto receiver_name = …;`, which the code `line`
/// (`lines[index]`, before its comments and literals are blanked) begins:
/// read on to the `;` that ends it outside brackets, since `auto* op =
/// opts->merge_operator` may go on with `->CheckedCast<Foo>();` on the next
/// line (upstream #2532 `cppAutoInitializerStatement`). A macro body's line
/// ending in `\` splices the next (#2556). `None` when no `;` ends it within
/// four more lines. Linear in the lines read.
fn cpp_auto_initializer_statement(
    line: &str,
    lines: &[&str],
    index: usize,
    receiver_name: &str,
    non_code: &crate::cpp_receivers::CppNonCode,
) -> Option<String> {
    let start = cpp_auto_initializer_column(line, receiver_name)?;
    let spliced = |code: &str| -> String {
        let trimmed = code.trim_end();
        trimmed
            .strip_suffix('\\')
            .map_or_else(|| code.to_string(), |rest| format!("{rest} "))
    };
    let mut text = spliced(&line[start..]);
    let mut next = index + 1;
    loop {
        if let Some(end) = cpp_statement_end(&text) {
            let statement = text[..end].trim();
            return (!statement.is_empty()).then(|| statement.to_string());
        }
        if next >= lines.len() || next > index + 4 {
            return None;
        }
        let code = cpp_code_of(&crate::cpp_receivers::cpp_literals_blanked(
            lines[next],
            next,
            non_code,
        ))
        .unwrap_or_default();
        text.push(' ');
        text.push_str(&spliced(&code));
        next += 1;
    }
}

/// The byte of the code `line` the initializer of `auto receiver_name = …`
/// starts at, whose scopes a lookup from it reads (`} else { auto* e = …`).
fn cpp_auto_initializer_column(line: &str, receiver_name: &str) -> Option<usize> {
    word_occurrences(line, receiver_name).find_map(|at| {
        let rest = &line[at + receiver_name.len()..];
        let after = rest.trim_start();
        let assign = after.strip_prefix('=')?;
        (!assign.starts_with('=')).then(|| line.len() - assign.len())
    })
}

/// Where the statement `text` begins ends: its first `;` outside brackets.
fn cpp_statement_end(text: &str) -> Option<usize> {
    let mut depth = 0i64;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b';' if depth <= 0 => return Some(at),
            _ => {}
        }
    }
    None
}

/// Infer the type of an `auto`-declared local from its initializer `init` on
/// the declaration line (`inferCppAutoInitializerType`, `name-matcher.ts:675-695`).
fn infer_cpp_auto_initializer_type(
    init: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
) -> Option<String> {
    static NEW_RE: OnceLock<Regex> = OnceLock::new();
    let new_re = NEW_RE.get_or_init(|| Regex::new(r"^new\s+([A-Za-z_][\w:]*)").expect("new re"));
    if let Some(caps) = new_re.captures(init) {
        return Some(cpp_last_segment(caps.get(1)?.as_str()).to_string());
    }

    static CALL_RE: OnceLock<Regex> = OnceLock::new();
    let call_re = CALL_RE
        .get_or_init(|| Regex::new(r"^([A-Za-z_][\w:]*(?:\s*<[^>;]*>)?)\s*\(").expect("call re"));
    if let Some(caps) = call_re.captures(init) {
        let callee: String = caps.get(1)?.as_str().split_whitespace().collect();
        return resolve_cpp_call_result_type(&callee, reference, context, depth + 1);
    }
    None
}

/// Infer the class produced by a C++ call/construction expression, using return
/// types captured at extraction (`resolveCppCallResultType`,
/// `name-matcher.ts:638-668`). The caller still validates the outer method via
/// `resolve_method_on_type`, so a wrong guess stays silent.
fn resolve_cpp_call_result_type(
    inner: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
) -> Option<String> {
    if depth > 3 {
        return None;
    }
    let expr = inner.trim();

    static MAKE_RE: OnceLock<Regex> = OnceLock::new();
    let make_re = MAKE_RE.get_or_init(|| {
        Regex::new(r"(?:^|::)(?:make_unique|make_shared)\s*<\s*([A-Za-z_]\w*)").expect("make re")
    });
    if let Some(caps) = make_re.captures(expr) {
        return Some(caps.get(1)?.as_str().to_string());
    }

    // Single-level member call `recv.method` (name-matcher.ts:651-659).
    if let Some(dot_idx) = expr.rfind('.') {
        if dot_idx > 0 {
            let recv = &expr[..dot_idx];
            let method = &expr[dot_idx + 1..];
            if recv.contains('.') || recv.contains('(') || recv.contains("::") {
                return None;
            }
            let recv_type = infer_cpp_receiver_type(recv, reference, context, depth + 1, None)?;
            return lookup_callee_return_type(
                &format!("{recv_type}::{method}"),
                reference,
                context,
            );
        }
    }

    // Overloads, or namesakes in other scopes, recorded with different return
    // types give the call no type: which one it calls is not read here.
    if let Some(ret) = lookup_callee_return_type(expr, reference, context) {
        return cpp_callee_return_types_agree(expr, &ret, reference, context).then_some(ret);
    }

    // Direct construction — the callee itself names a class/struct.
    if cpp_class_exists(expr, reference, context) {
        return Some(cpp_last_segment(expr).to_string());
    }
    None
}

/// What C++ receiver inference made of a receiver's declared type (upstream
/// #2399 `CppReceiverDeclaration`).
#[derive(Debug, Default)]
pub(crate) struct CppReceiverDeclaration {
    /// The declared type is an alias, followed to the type it names or naming
    /// no particular class (a template parameter's type, `typename
    /// Traits::Field`, a `decltype(…)`).
    pub(crate) aliased: bool,
    /// The type as written in the declaration, read the way upstream's
    /// `normalizeCppTypeName` reads it, without following an alias (`Table`).
    pub(crate) written: String,
    /// The type is reached through a pointer (`Table* t`, `using Field =
    /// const FieldDescriptor*;`).
    pub(crate) pointer: bool,
    /// The type is one of the project's class templates, whose
    /// specializations may add members.
    pub(crate) class_template: bool,
    /// The declared type as written (`std::vector<Slice>*`).
    pub(crate) raw: String,
    /// The declaration is the calling function's own, or a member of its
    /// class ([`is_cpp_callers_declaration`]).
    pub(crate) callers: bool,
    /// On its way back to the declaration the scan passed one of the
    /// receiver it could not read a type from (`auto x = Make();`, `for
    /// (Foo& x : xs)`, `auto [x, y] = …`, the end of a declaration begun on an
    /// earlier line), so the declaration it found may be an earlier
    /// variable's.
    pub(crate) shadowed: bool,
    /// The call is inside a generic lambda binding this name with `auto`.
    generic_lambda: bool,
    /// The type a followed alias names, looked up from the calling function
    /// (its own typedefs included; upstream #2493).
    pub(crate) alias: Option<crate::cpp_type_aliases::CppAliasedType>,
    /// The receiver's type as written where it is declared, when its own
    /// declaration says `auto` (`raw` is its text): the element type of the
    /// range an `auto` range-for iterates (upstream #2492), or the type of an
    /// `auto` local's initializer, the `Iterator*` that
    /// `txn->GetIterator(…)` is declared to return (#2532).
    pub(crate) declared: Option<crate::cpp_receivers::CppWrittenType>,
    /// The receiver is a data member of the caller's class that the
    /// declarations the caller may be in declare with different types
    /// (upstream #2533's lookup, failing closed), or whose type the lookup
    /// does not place among several classes of its name; or an `auto` local
    /// whose bare initializer call C++ finds where no return type is read
    /// (`crate::cpp_receivers::cpp_bare_call_hidden`): no type, and no guess.
    pub(crate) ambiguous: bool,
    /// The first declaration the scan met is an `auto` local's, on this
    /// 1-based line, with this initializer written from this byte:
    /// `vstorage->GetBlobFiles()` in `const auto& blob_files =
    /// vstorage->GetBlobFiles();`.
    pub(crate) initializer: Option<(i64, i64, String)>,
}

/// The opening parenthesis of a lambda whose parameter named `receiver`
/// is declared with `auto`. Literals and comments are blanked already.
fn cpp_auto_lambda_parameter(line: &str, receiver: &str) -> Option<usize> {
    for (end, _) in line.match_indices(']') {
        let rest = line[end + 1..].trim_start();
        let Some(params) = rest.strip_prefix('(') else {
            continue;
        };
        let params = params.split([')', '(', '[', '{', ';']).next()?;
        if params.split(',').any(|param| {
            let mut words = crate::cpp_chains::words_of(param);
            words.any(|word| word == "auto") && words.last() == Some(receiver)
        }) {
            return Some(line.len() - rest.len());
        }
    }
    None
}

/// A declared C++ type as receiver inference reads it: as the declaration
/// wrote it, or, when it is an alias the caller's own declaration uses, the
/// type the alias names (`cpp_type_aliases`), `None` when that type can't be
/// known (upstream #2399 `cppDeclaredType`). An alias is never a class, so its
/// own name is never looked up as one: that is how protobuf's `Field f;
/// f->number()` (`using Field = const FieldDescriptor*;`) reached the
/// generated `Field` message's `number`.
fn cpp_declared_type(
    raw: &str,
    normalized: String,
    in_caller_scope: bool,
    reference: &RefView,
    context: &dyn ResolutionContext,
    found: Option<&mut CppReceiverDeclaration>,
) -> Option<String> {
    // A declaration read from elsewhere (an earlier function, another class)
    // may not be this receiver's, so it is taken as it was before aliases
    // were followed.
    if !in_caller_scope {
        return Some(normalized);
    }
    let aliased = crate::cpp_type_aliases::resolve_cpp_aliased_type(raw, reference, context);
    let followed = match &aliased {
        crate::cpp_type_aliases::CppAliased::NotAnAlias => return Some(normalized),
        crate::cpp_type_aliases::CppAliased::Unreadable => None,
        crate::cpp_type_aliases::CppAliased::Followed(followed) => Some(followed),
    };
    if let Some(found) = found {
        found.aliased = true;
        found.alias = followed.cloned();
        found.written = cpp_declared_type_name(raw).unwrap_or_default();
        found.pointer = followed.map_or_else(
            || crate::cpp_type_aliases::is_cpp_pointer_type(raw),
            |followed| followed.pointer,
        );
        found.class_template = followed.is_some_and(|followed| followed.class_template);
    }
    followed.map(crate::cpp_type_aliases::cpp_aliased_type_name)
}

/// Is line `line` of `file`, which declares a C++ receiver, the calling
/// function's own code, or a member declaration of the caller's class
/// (upstream #2399 `isCppCallersDeclaration`, #2413's shape)? Receiver
/// inference reads back to the top of the file and through the header, so a
/// declaration it finds elsewhere (an earlier function, another class in the
/// header, a class nested in the caller's: rocksdb's
/// `MultiScan::MultiScanIterator` has a `scan_opts_` of its own) may be
/// another variable of the same name. The scan has blanked comments.
pub(crate) fn is_cpp_callers_declaration(
    file: &str,
    line: i64,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(caller) = context.get_node_by_id_shared(&reference.from_node_id) else {
        return false;
    };
    if !matches!(caller.kind, NodeKind::Method | NodeKind::Function) {
        return false;
    }
    if file == reference.file_path && line >= caller.start_line && line <= reference.line {
        return true;
    }
    let Some((owner, _)) = caller.qualified_name.rsplit_once("::") else {
        return false;
    };
    let mut innermost: Option<Arc<Node>> = None;
    for class in context.get_nodes_in_file_shared(file) {
        if !matches!(
            class.kind,
            NodeKind::Class | NodeKind::Struct | NodeKind::Union
        ) {
            continue;
        }
        let end = if class.end_line != 0 {
            class.end_line
        } else {
            class.start_line
        };
        if line < class.start_line || line > end {
            continue;
        }
        if innermost
            .as_ref()
            .is_none_or(|inner| class.start_line >= inner.start_line)
        {
            innermost = Some(class);
        }
    }
    innermost.is_some_and(|class| class.qualified_name == owner)
}

/// The operator the C++ member call `reference` is written with (upstream
/// #2413 `cppMemberOperator`): `.` for `receiver.method(…)`, `->` through a
/// pointer, iterator or smart pointer, `None` when the source doesn't show
/// it.
pub(crate) fn cpp_member_operator(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<&'static str> {
    let facts = context.source_facts(&reference.file_path)?;
    let index = usize::try_from(reference.line - 1)
        .ok()
        .filter(|&index| index < facts.line_count())?;
    let mut rest = facts
        .line(index)
        .get(usize::try_from(reference.column).unwrap_or(0)..)
        .and_then(|at| at.strip_prefix(receiver))?;
    // `symbols_by_parent_` ending its line, `.insert(…)` starting the next.
    let mut next = index + 1;
    while rest.trim().is_empty() && next < facts.line_count().min(index + 1 + 3) {
        rest = facts.line(next);
        next += 1;
    }
    let rest = rest.trim_start();
    if rest.starts_with('.') {
        Some(".")
    } else if rest.starts_with("->") {
        Some("->")
    } else {
        None
    }
}

/// Is the C++ member call `reference` written `receiver.method(…)`, not
/// through `->` (upstream #2399 `isCppDotCall`)?
fn is_cpp_dot_call(receiver: &str, reference: &RefView, context: &dyn ResolutionContext) -> bool {
    cpp_member_operator(receiver, reference, context) == Some(".")
}

/// The C and C++ types the project declares under `name` (upstream #2413
/// `cppTypesNamed`).
pub(crate) fn cpp_types_named(name: &str, context: &dyn ResolutionContext) -> Vec<Arc<Node>> {
    nodes_named(context, name)
        .into_iter()
        .filter(|node| {
            matches!(node.language, Language::C | Language::Cpp)
                && matches!(
                    node.kind,
                    NodeKind::Class
                        | NodeKind::Struct
                        | NodeKind::Union
                        | NodeKind::Enum
                        | NodeKind::Interface
                        | NodeKind::TypeAlias
                )
        })
        .collect()
}

/// Is a C++ declared type, as written (`std::vector<Slice>*`, `const
/// absl::flat_hash_set<int>&`), one from outside the project with a
/// lowercase name, as the standard library's and abseil's are (upstream
/// #2413 `isCppLibraryType`)? [`is_undeclared_type_name`] takes the
/// capitalized ones. The name is qualified, by namespaces that are no
/// project type's (`Foo::kMask & key` reads like a declaration of `key`),
/// and the project declares no type of that name: in `std` itself for a
/// `std::` name (googletest's `testing::internal::string` is no
/// `std::string`), anywhere for any other, since a namespace a macro opens
/// (fmt's `FMT_BEGIN_NAMESPACE`) is in no qualified name. An unqualified
/// name is not known to be std's: fmt's `using namespace std;` is inside
/// `namespace adl { … }`, and its `basic_string_view` is fmt's own. Nor is a
/// type whose `>`s outnumber its `<`s, the end of a declaration begun on an
/// earlier line. A `_t` name has no members of its own: a scalar
/// (`std::size_t`, so the declaration is another variable's), a tag, or a
/// trait naming another type (rocksdb's `std::conditional_t<kIsDigested,
/// void*, Slice> dict`). So is a member of a template's specialization other
/// than an iterator: `std::vector<Slice>::value_type` is a `Slice`.
pub(crate) fn is_cpp_library_type(raw: &str, context: &dyn ResolutionContext) -> bool {
    if raw.matches('<').count() != raw.matches('>').count() {
        return false;
    }
    let Some(segments) = crate::cpp_type_aliases::cpp_type_segments(raw) else {
        return false;
    };
    let Some((name, qualifiers)) = segments.split_last().filter(|(_, rest)| !rest.is_empty())
    else {
        return false;
    };
    if !name.starts_with(|c: char| c.is_ascii_lowercase()) || name.ends_with("_t") {
        return false;
    }
    // A member of a template's specialization other than an iterator names
    // another type (upstream #2573): `std::vector<Slice>::value_type` is a
    // `Slice`.
    if !is_cpp_iterator_name(name) && is_cpp_specialization_member(raw) {
        return false;
    }
    if qualifiers
        .iter()
        .any(|qualifier| !cpp_types_named(qualifier, context).is_empty())
    {
        return false;
    }
    let declared = cpp_types_named(name, context);
    if qualifiers[0] != "std" {
        return declared.is_empty();
    }
    let spelled = segments.join("::");
    let tail = format!("::{spelled}");
    !declared
        .iter()
        .any(|node| node.qualified_name == spelled || node.qualified_name.ends_with(&tail))
}

/// A container's iterator type (upstream #2573 `CPP_ITERATOR_NAME`):
/// `iterator`, `const_reverse_iterator`, `local_iterator`.
fn is_cpp_iterator_name(name: &str) -> bool {
    let name = name.strip_prefix("const_").unwrap_or(name);
    let name = name
        .strip_prefix("reverse_")
        .or_else(|| name.strip_prefix("local_"))
        .unwrap_or(name);
    name == "iterator"
}

/// Is a C++ type written as a member of a template's specialization
/// (upstream #2573 `isCppSpecializationMember`): `std::vector<int>::iterator`,
/// `SkipList<Key, Comparator>::Iterator`?
fn is_cpp_specialization_member(raw: &str) -> bool {
    let mut depth = 0i64;
    for (at, c) in raw.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 && raw[at + 1..].trim_start().starts_with("::") {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Record the C++ declaration receiver inference settles on (upstream #2413
/// `noteCppDeclaration`).
fn note_cpp_declaration(found: Option<&mut CppReceiverDeclaration>, raw: &str, callers: bool) {
    if let Some(found) = found {
        found.raw = raw.to_string();
        found.callers = callers;
        found.pointer = crate::cpp_type_aliases::is_cpp_pointer_type(raw);
    }
}

/// Each line of a C or C++ `source` as code, as receiver inference reads a
/// line for a declaration ([`infer_cpp_receiver_type`]): split at `\n` with
/// a `\r` dropped from its end, its literals blanked
/// ([`crate::cpp_receivers::cpp_literals_blanked`], raw strings and block
/// comments over lines included) and its comments dropped
/// ([`cpp_code_of`]); `None` for a `// …` line. Shared with the sync's C/C++
/// lanes, whose own reading of a text's code is checked against it.
pub fn cpp_code_lines(source: &str) -> Vec<Option<String>> {
    let non_code = crate::cpp_receivers::CppNonCode::read(source);
    source
        .split('\n')
        .enumerate()
        .map(|(index, line)| {
            let line = line.trim_end_matches('\r');
            cpp_code_of(&crate::cpp_receivers::cpp_literals_blanked(
                line, index, &non_code,
            ))
        })
        .collect()
}

/// The type receiver inference reads a declaration of `receiver` with on
/// `line`, one line of C or C++ code ([`cpp_code_lines`]), before it looks
/// the type up ([`infer_cpp_receiver_type`]): the declarator pattern's type
/// or a later name's of a declaration's list, else a range-`for`
/// variable's, normalized ([`normalize_cpp_type_name`]: `auto` for an
/// `auto` one). `None` when the line declares no such receiver. Shared with
/// the sync's C/C++ lanes, whose own reading of declarations is checked
/// against it; the declarator patterns of the last receiver are kept per
/// thread.
pub fn cpp_declared_type_on_line(line: &str, receiver: &str) -> Option<String> {
    /// The receiver's name, then its ASCII and Unicode declarator patterns.
    type Kept = Option<(String, Arc<Regex>, Arc<Regex>)>;
    thread_local! {
        static PATTERNS: std::cell::RefCell<Kept> = const { std::cell::RefCell::new(None) };
    }
    if line.is_empty() || !writes_word(line, receiver) {
        return None;
    }
    let pattern = PATTERNS.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.as_ref().is_none_or(|(name, _, _)| name != receiver) {
            let escaped = regex_escape(receiver);
            *kept = Some((
                receiver.to_string(),
                Arc::new(build_ascii_declarator_regex(&escaped)),
                Arc::new(build_declarator_regex(&escaped)),
            ));
        }
        let (_, ascii, unicode) = kept.as_ref().expect("kept patterns");
        Arc::clone(if line.is_ascii() { ascii } else { unicode })
    });
    let declared = may_declare_cpp_receiver(line, receiver)
        .then(|| cpp_declarator_captures(&pattern, line))
        .flatten()
        .filter(|(_, end)| declarator_terminator_ok(line, *end))
        .map(|(declared, _)| declared)
        .or_else(|| crate::cpp_receivers::cpp_listed_declarator(line, receiver));
    match declared {
        Some(raw) => normalize_cpp_type_name(&raw),
        None => crate::cpp_receivers::cpp_range_for_declaration(line, receiver)
            .and_then(|variable| normalize_cpp_type_name(&variable.type_text)),
    }
}

/// The text receiver inference reads a declaration of `receiver` on line
/// `index` of `lines` with when its type is written on lines above
/// ([`crate::cpp_receivers::cpp_declaration_begun_above`], upstream #2555),
/// which its declarator then reads: the lines joined by a space, at most six
/// above, back to the line that pairs a `>` written before the name, or the
/// type line alone above a line the name starts. Each line is code as
/// [`cpp_code_lines`] reads it, a `// …` line empty. `None` when the scan
/// reads no line above for the receiver there. Read for every receiver of a
/// line at once by [`CppDeclarationsBegunAbove`], which the sync's C/C++
/// lanes use to read what the joined text writes.
pub fn cpp_declaration_text_begun_above(
    lines: &[String],
    index: usize,
    receiver: &str,
) -> Option<String> {
    let line = lines.get(index)?;
    let code_at = |j: usize| lines.get(j).cloned().unwrap_or_default();
    crate::cpp_receivers::cpp_declaration_begun_above(
        index,
        line,
        receiver,
        &code_at,
        &|text: &str| Some(text.to_string()),
    )
}

/// [`cpp_declaration_text_begun_above`] of line `index` of `lines` for
/// every receiver the line writes, the line and the lines above it read
/// once: a receiver of word characters then costs a lookup however long
/// the line (any other receiver a scan of the line for its first writing),
/// and the receivers whose declarations join the same lines share their
/// text ([`Self::first_line`], [`Self::text`]). It reads what that scan
/// reads: where the receiver is first written as a `\b`-bounded word,
/// whether only white space, `*` and `&` come before it (the line's first
/// byte that is none of them is past it; then a type line alone above
/// counts), and how many `>`s before it close no `<` (the places where the
/// line's `>`s first close one, two, … more than its `<`s open) against the
/// `<`s the lines above leave open ([`crate::cpp_receivers::CppAngles`]).
pub struct CppDeclarationsBegunAbove<'l> {
    lines: &'l [String],
    /// The line's index, when a line above it is there to read.
    index: Option<usize>,
    /// Where the line first writes each run of word characters.
    first: HashMap<&'l str, usize>,
    /// Where the line's `>`s first close one, two, … more than its `<`s
    /// before them open: a text of the line up to a place has as many `>`s
    /// closing none as these are before the place.
    closes: Vec<usize>,
    /// For the lines joined back to each line above, nearest first, the
    /// `<`s they leave open, `None` when they meet a `>` closing none (the
    /// joining reads on past that line whatever the receiver).
    left_open: Vec<Option<usize>>,
    /// Whether the line above is a type line alone.
    type_line_above: OnceCell<bool>,
    /// How many bytes start the line that are white space, `*` or `&`:
    /// only those come before a receiver written up to there.
    lead: usize,
}

impl<'l> CppDeclarationsBegunAbove<'l> {
    pub fn new(lines: &'l [String], index: usize) -> Self {
        let index = (index > 0 && index < lines.len()).then_some(index);
        let mut first = HashMap::new();
        let mut closes = Vec::new();
        let mut left_open = Vec::new();
        let mut lead = 0;
        if let Some(index) = index {
            let line = lines[index].as_str();
            lead = line
                .bytes()
                .position(|byte| !(byte.is_ascii_whitespace() || matches!(byte, b'*' | b'&')))
                .unwrap_or(line.len());
            let mut run: Option<usize> = None;
            for (at, c) in line.char_indices() {
                if is_regex_word_char(c) {
                    run.get_or_insert(at);
                } else if let Some(start) = run.take() {
                    first.entry(&line[start..at]).or_insert(start);
                }
            }
            if let Some(start) = run {
                first.entry(&line[start..]).or_insert(start);
            }
            let mut excess = 0isize;
            for (at, byte) in line.bytes().enumerate() {
                match byte {
                    b'<' => excess -= 1,
                    b'>' => {
                        excess += 1;
                        if usize::try_from(excess).is_ok_and(|excess| excess > closes.len()) {
                            closes.push(at);
                        }
                    }
                    _ => {}
                }
            }
            let above: Vec<crate::cpp_receivers::CppAngles> =
                (index.saturating_sub(crate::cpp_receivers::BEGUN_ABOVE_LINES)..index)
                    .rev()
                    .map(|j| crate::cpp_receivers::CppAngles::of(&lines[j]))
                    .collect();
            left_open = (0..above.len())
                .map(|back| crate::cpp_receivers::cpp_angles_left_open(above[..=back].iter().rev()))
                .collect();
        }
        Self {
            lines,
            index,
            first,
            closes,
            left_open,
            type_line_above: OnceCell::new(),
            lead,
        }
    }

    /// The first of the lines [`cpp_declaration_text_begun_above`] joins for
    /// a declaration of `receiver` (the line itself last), `None` when it
    /// joins none: a lookup of where the receiver is first written (a scan
    /// of the line for a receiver holding a character that is no word
    /// character), then reads of what [`Self::new`] read, wherever the
    /// receiver is.
    pub fn first_line(&self, receiver: &str) -> Option<usize> {
        let index = self.index?;
        let line = self.lines[index].as_str();
        let at = if receiver.chars().all(is_regex_word_char) {
            // Its first `\b`-bounded writing is the first run of word
            // characters that is the receiver.
            *self.first.get(receiver)?
        } else {
            word_occurrences(line, receiver).next()?
        };
        if at <= self.lead {
            let above = index - 1;
            let type_line = *self
                .type_line_above
                .get_or_init(|| is_cpp_type_line(&self.lines[above]));
            return type_line.then_some(above);
        }
        let deficit = self.closes.partition_point(|&close| close < at);
        if deficit == 0 {
            return None;
        }
        self.left_open
            .iter()
            .position(|open| open.is_some_and(|open| deficit <= open))
            .map(|back| index - 1 - back)
    }

    /// The text joined from line `first` ([`Self::first_line`]) to the line,
    /// a space between each two.
    pub fn text(&self, first: usize) -> String {
        self.index
            .and_then(|index| self.lines.get(first..=index))
            .map(|lines| lines.join(" "))
            .unwrap_or_default()
    }
}

/// Infer a C++ receiver's declared type by scanning the source backwards from
/// the call line for its declarator (`inferCppReceiverType`,
/// `name-matcher.ts:512-567`). Handles `Foo x;`, `auto x = Foo::make();`, and a
/// `.h/.hpp/.hxx` header fallback. Comments are no declarations (upstream
/// #2413). A declared type the caller's own code spells through an alias is
/// the type the alias names (upstream #2399), and `found` records what the
/// declaration said and whether a re-declaration the scan could not read
/// passed on the way.
pub(crate) fn infer_cpp_receiver_type(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    depth: u32,
    found: Option<&mut CppReceiverDeclaration>,
) -> Option<String> {
    // What the scan passes is recorded whether or not the caller asks for
    // it: an `auto` local's own type is read only when no declaration of
    // the name it could not read came first (upstream #2532).
    let mut own = CppReceiverDeclaration::default();
    let mut found = Some(found.unwrap_or(&mut own));
    let source = context.read_file(&reference.file_path)?;
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let call_line_index = ((reference.line - 1).max(0) as usize).min(lines.len() - 1);
    // Past the calling function's first line, C++ looks the name up among
    // the members of the function's class before anything outside it
    // (upstream #2533).
    let member_caller = context
        .get_node_by_id_shared(&reference.from_node_id)
        .filter(|caller| {
            caller.file_path == reference.file_path
                && matches!(caller.kind, NodeKind::Method | NodeKind::Function)
        });
    let mut member_looked = member_caller.is_none();
    let escaped = regex_escape(receiver_name);
    // The receiver's word is read without a pattern ([`writes_word`]), and
    // the declarator and rebinding patterns compile only once a line could
    // match them: compiled for every member call, the three made most of a
    // leveldb index. A pass keeps the declarator patterns it compiled last
    // ([`crate::cpp_receivers::kept_declarator`]).
    let declarator_regex: OnceCell<Arc<Regex>> = OnceCell::new();
    let ascii_declarator_regex: OnceCell<Arc<Regex>> = OnceCell::new();
    let declarator = |line: &str| -> &Regex {
        if line.is_ascii() {
            ascii_declarator_regex
                .get_or_init(|| crate::cpp_receivers::kept_declarator(&escaped, true, context))
        } else {
            declarator_regex
                .get_or_init(|| crate::cpp_receivers::kept_declarator(&escaped, false, context))
        }
    };
    // The pattern for a text, by its own reading: kept apart from the scan's
    // per-line `declarator` below.
    let declarator_for = &declarator;
    let mut rebinding: Option<Option<CppRebinding>> = None;
    // A declaration in a string literal is text (upstream #2531): protobuf's
    // upb generator writes `upb_MiniTableField field = $field_init$;` in the
    // raw string it emits, above calls on its own `upb::FieldDefPtr field`
    // parameter.
    let non_code = context
        .source_facts(&reference.file_path)
        .map(|facts| facts.cpp_non_code())
        .unwrap_or_default();

    for i in (0..=call_line_index).rev() {
        if !member_looked
            && let Some(caller) = &member_caller
            && (i as i64) < caller.start_line - 1
        {
            member_looked = true;
            if let Some(member) = cpp_member_receiver_type(
                receiver_name,
                caller,
                reference,
                context,
                found.as_deref_mut(),
            ) {
                return member;
            }
        }
        let text = lines[i];
        if text.is_empty() || !writes_word(text, receiver_name) {
            continue;
        }
        let Some(line) = cpp_code_of(&crate::cpp_receivers::cpp_literals_blanked(
            text, i, &non_code,
        )) else {
            continue;
        };
        if !writes_word(&line, receiver_name) {
            continue;
        }
        // A name a declaration lists after its first (upstream #2698): `ByteBuffer
        // symbols_found, strings_found;`.
        let declared = may_declare_cpp_receiver(&line, receiver_name)
            .then(|| cpp_declarator_captures(declarator(&line), &line))
            .flatten()
            .filter(|(_, end)| declarator_terminator_ok(&line, *end))
            .map(|(declared, _)| declared)
            .or_else(|| crate::cpp_receivers::cpp_listed_declarator(&line, receiver_name));
        if let Some(declared) = declared {
            let raw = declared.as_str();
            match normalize_cpp_type_name(raw) {
                Some(normalized) if normalized == "auto" => {
                    // `auto x = Foo::instance();` — recover the type from the
                    // initializer (call return type / construction).
                    let init = cpp_auto_initializer(&line, receiver_name);
                    let column = cpp_auto_initializer_column(&line, receiver_name)
                        .map_or(0, |at| i64::try_from(at).unwrap_or(0));
                    // The whole initializer, read on to its `;`.
                    let statement =
                        cpp_auto_initializer_statement(&line, &lines, i, receiver_name, &non_code);
                    if let Some(init) = &init
                        && let Some(found) = found.as_deref_mut()
                        && !found.shadowed
                        && found.initializer.is_none()
                    {
                        found.initializer = Some((
                            i as i64 + 1,
                            column,
                            statement.clone().unwrap_or_else(|| init.clone()),
                        ));
                    }
                    // The calling function's own local has the type its
                    // initializer has where that is written: `auto iter =
                    // std::unique_ptr<Iterator>(…)`, or the `Iterator*` that
                    // `txn->GetIterator(…)` is declared to return (upstream
                    // #2532).
                    let local = statement
                        .as_deref()
                        .filter(|_| found.as_deref().is_some_and(|found| !found.shadowed))
                        .filter(|_| {
                            is_cpp_callers_declaration(
                                &reference.file_path,
                                i as i64 + 1,
                                reference,
                                context,
                            )
                        })
                        .and_then(|statement| {
                            crate::cpp_chains::cpp_auto_local_type(
                                statement,
                                (i as i64 + 1, column),
                                receiver_name,
                                reference,
                                context,
                            )
                        });
                    if let Some(local) = local
                        && let Some(local_type) =
                            normalize_cpp_type_name(&local.text).filter(|n| n != "auto")
                    {
                        let text = local.text.clone();
                        note_cpp_declaration(found.as_deref_mut(), &text, true);
                        if let Some(found) = found.as_deref_mut() {
                            found.declared = Some(local);
                        }
                        return cpp_declared_type(
                            &text, local_type, true, reference, context, found,
                        );
                    }
                    // A bare call C++ finds in the caller's class, which only
                    // declares it, or through a using-declaration whose
                    // function no node holds, is no function of that name
                    // elsewhere: no type, and no guess.
                    if let Some(init) = init.as_deref()
                        && found.as_deref().is_some_and(|found| !found.shadowed)
                        && is_cpp_callers_declaration(
                            &reference.file_path,
                            i as i64 + 1,
                            reference,
                            context,
                        )
                    {
                        let mut at = reference.clone();
                        at.line = i as i64 + 1;
                        at.column = column;
                        if crate::cpp_receivers::cpp_bare_call_hidden(init, &at, context) {
                            if let Some(found) = found.as_deref_mut() {
                                found.ambiguous = true;
                            }
                            return None;
                        }
                    }
                    if let Some(init_type) = init.as_deref().and_then(|init| {
                        infer_cpp_auto_initializer_type(init, reference, context, depth)
                    }) {
                        return Some(init_type);
                    }
                    // No usable initializer on this line: keep scanning
                    // earlier ones, where what is declared is an earlier
                    // variable.
                    if let Some(found) = found.as_deref_mut() {
                        found.shadowed = true;
                        // The same block reader handles a lambda's
                        // parameters followed by its braced body, including
                        // references in a trailing return type.
                        if let Some(paren) = cpp_auto_lambda_parameter(&line, receiver_name) {
                            found.generic_lambda |= crate::cpp_receivers::cpp_for_body_encloses(
                                &lines,
                                i,
                                paren,
                                call_line_index,
                                usize::try_from(reference.column).unwrap_or(0),
                            );
                        }
                    }
                }
                Some(normalized) => {
                    let in_caller_scope = is_cpp_callers_declaration(
                        &reference.file_path,
                        i as i64 + 1,
                        reference,
                        context,
                    );
                    note_cpp_declaration(found.as_deref_mut(), raw, in_caller_scope);
                    return cpp_declared_type(
                        raw,
                        normalized,
                        in_caller_scope,
                        reference,
                        context,
                        found,
                    );
                }
                // The end of a declaration begun on an earlier line, maybe the
                // receiver's: one found further up may be another variable
                // (upstream #2443).
                None if cpp_type_began_above(raw) => {
                    if let Some(found) = found.as_deref_mut() {
                        found.shadowed = true;
                    }
                }
                None => {}
            }
        } else {
            // `for (ConformanceTestSuite *suite : suites)`, when the call is in
            // the loop's body (upstream #2439). A loop over `auto` elements has
            // the element type of its range, when that can be read (#2492);
            // when it can't, the scan goes on as for an `auto` local whose
            // initializer is unreadable.
            if let Some(loop_variable) =
                crate::cpp_receivers::cpp_range_for_declaration(&line, receiver_name)
                && crate::cpp_receivers::cpp_for_body_encloses(
                    &lines,
                    i,
                    loop_variable.paren,
                    call_line_index,
                    usize::try_from(reference.column).unwrap_or(0),
                )
            {
                let normalized = normalize_cpp_type_name(&loop_variable.type_text);
                if let Some(normalized) = normalized.clone().filter(|n| n != "auto") {
                    let in_caller_scope = is_cpp_callers_declaration(
                        &reference.file_path,
                        i as i64 + 1,
                        reference,
                        context,
                    );
                    note_cpp_declaration(
                        found.as_deref_mut(),
                        &loop_variable.type_text,
                        in_caller_scope,
                    );
                    return cpp_declared_type(
                        &loop_variable.type_text,
                        normalized,
                        in_caller_scope,
                        reference,
                        context,
                        found,
                    );
                }
                if normalized.as_deref() == Some("auto")
                    && let Some(element) = crate::cpp_receivers::cpp_auto_loop_element(
                        &lines,
                        i,
                        loop_variable.colon,
                        reference,
                        context,
                        depth,
                    )
                    && let Some(element_type) =
                        normalize_cpp_type_name(&element.text).filter(|n| n != "auto")
                {
                    let text = element.text.clone();
                    note_cpp_declaration(found.as_deref_mut(), &text, true);
                    if let Some(found) = found.as_deref_mut() {
                        found.declared = Some(element);
                    }
                    return cpp_declared_type(&text, element_type, true, reference, context, found);
                }
            }
            // A declaration begun on an earlier line, read with the lines it
            // began on (upstream #2555).
            let code_at = |j: usize| {
                cpp_code_of(&crate::cpp_receivers::cpp_literals_blanked(
                    lines[j], j, &non_code,
                ))
                .unwrap_or_default()
            };
            let read_declared = |text: &str| {
                if !may_declare_cpp_receiver(text, receiver_name) {
                    return None;
                }
                let (declared, end) = cpp_declarator_captures(declarator_for(text), text)?;
                declarator_terminator_ok(text, end).then_some(declared)
            };
            if let Some(begun) = crate::cpp_receivers::cpp_declaration_begun_above(
                i,
                &line,
                receiver_name,
                &code_at,
                &read_declared,
            ) && let Some(begun_type) =
                normalize_cpp_type_name(&begun).filter(|normalized| normalized != "auto")
            {
                let in_caller_scope = is_cpp_callers_declaration(
                    &reference.file_path,
                    i as i64 + 1,
                    reference,
                    context,
                );
                note_cpp_declaration(found.as_deref_mut(), &begun, in_caller_scope);
                return cpp_declared_type(
                    &begun,
                    begun_type,
                    in_caller_scope,
                    reference,
                    context,
                    found,
                );
            }
            // One those lines don't make readable is still maybe the
            // receiver's: one found further up may be another variable
            // (upstream #2553).
            if let Some(found) = found.as_deref_mut()
                && crate::cpp_receivers::cpp_ends_declaration_begun_above(&line, receiver_name)
            {
                found.shadowed = true;
            }
            if let Some(found) = found.as_deref_mut()
                && may_rebind_cpp_receiver(&line, receiver_name)
                && rebinding
                    .get_or_insert_with(|| CppRebinding::new(&escaped))
                    .as_ref()
                    .is_some_and(|rebinding| rebinding.rebinds(&line))
            {
                found.shadowed = true;
            }
        }
    }

    // (A function that starts on the file's first line.)
    if !member_looked
        && let Some(caller) = &member_caller
        && let Some(member) = cpp_member_receiver_type(
            receiver_name,
            caller,
            reference,
            context,
            found.as_deref_mut(),
        )
    {
        return member;
    }

    // Header fallback: `.h/.hpp/.hxx` sibling declaring the receiver, when
    // the index holds it: a file it does not hold comes and goes without a
    // sync to read it again (W7-27).
    static EXT_RE: OnceLock<Regex> = OnceLock::new();
    let ext_re = EXT_RE.get_or_init(|| Regex::new(r"(?i)\.(?:c|cc|cpp|cxx)$").expect("ext re"));
    let mut header_candidates: Vec<String> = Vec::new();
    for ext in [".h", ".hpp", ".hxx"] {
        let candidate = ext_re.replace(&reference.file_path, ext).to_string();
        if candidate != reference.file_path && !header_candidates.contains(&candidate) {
            header_candidates.push(candidate);
        }
    }
    for header_path in header_candidates {
        if !context.is_indexed_file(&header_path) {
            continue;
        }
        let Some(header_source) = context.read_file(&header_path) else {
            continue;
        };
        let header_non_code = context
            .source_facts(&header_path)
            .map(|facts| facts.cpp_non_code())
            .unwrap_or_default();
        for (i, text) in header_source
            .split('\n')
            .map(|l| l.trim_end_matches('\r'))
            .enumerate()
        {
            if !writes_word(text, receiver_name) {
                continue;
            }
            let Some(line) = cpp_code_of(&crate::cpp_receivers::cpp_literals_blanked(
                text,
                i,
                &header_non_code,
            )) else {
                continue;
            };
            let declared = may_declare_cpp_receiver(&line, receiver_name)
                .then(|| cpp_declarator_captures(declarator(&line), &line))
                .flatten()
                .filter(|(_, end)| declarator_terminator_ok(&line, *end))
                .map(|(declared, _)| declared)
                .or_else(|| crate::cpp_receivers::cpp_listed_declarator(&line, receiver_name));
            let Some(declared) = declared else {
                continue;
            };
            let raw = declared.as_str();
            if let Some(normalized) = normalize_cpp_type_name(raw).filter(|n| n != "auto") {
                let in_caller_scope =
                    is_cpp_callers_declaration(&header_path, i as i64 + 1, reference, context);
                note_cpp_declaration(found.as_deref_mut(), raw, in_caller_scope);
                return cpp_declared_type(
                    raw,
                    normalized,
                    in_caller_scope,
                    reference,
                    context,
                    found,
                );
            }
        }
    }
    None
}

/// The type of a C++ receiver the calling function doesn't declare, as a
/// data member of the function's class ([`crate::cpp_members::cpp_callers_member`],
/// upstream #2533 `cppMemberReceiverType`), recorded in `found` as a
/// declaration of the caller's, where the class writes it: `Some` of what
/// [`infer_cpp_receiver_type`] returns. `None` when it is no member, or the
/// scan passed a declaration of the name it couldn't read (`auto mutex_ =
/// Make();`), which is what the name means there; and when the member is of
/// a template parameter's type, or of an alias of one, which names no
/// particular class. A member type that C++ lookup from the member's class
/// does not place, while two or more C or C++ classes have its last name, is
/// one of them the lookup does not tell (a using in a header the class's
/// file includes, which the lookup does not read, may name either): no type,
/// and no guess by the name (`Some(None)`, with `found` ambiguous). With one
/// class of that name the call reaches it as before.
fn cpp_member_receiver_type(
    receiver_name: &str,
    caller: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
    found: Option<&mut CppReceiverDeclaration>,
) -> Option<Option<String>> {
    let found = found?;
    if found.shadowed {
        return None;
    }
    let member =
        match crate::cpp_members::cpp_callers_member(receiver_name, caller, reference, context) {
            crate::cpp_members::CallersMember::None => return None,
            crate::cpp_members::CallersMember::Ambiguous => {
                found.ambiguous = true;
                return Some(None);
            }
            crate::cpp_members::CallersMember::Found(member) => member,
        };
    let normalized = normalize_cpp_type_name(&member.text)?;
    let followed = crate::cpp_receivers::cpp_follow_written_aliases(&member, reference, context);
    if crate::cpp_chains::is_cpp_template_dependent_type(
        followed.as_ref().unwrap_or(&member),
        context,
    ) || matches!(
        crate::cpp_type_aliases::resolve_cpp_aliased_type(&member.text, reference, context),
        crate::cpp_type_aliases::CppAliased::Unreadable
    ) {
        return None;
    }
    let written = followed.as_ref().unwrap_or(&member);
    if !is_cpp_library_type(&written.text, context)
        && matches!(
            crate::cpp_receivers::class_written(&written.text, &written.site, reference, context),
            crate::cpp_supertypes::CppWrittenClass::NotFound
                | crate::cpp_supertypes::CppWrittenClass::Found { exact: false, .. }
        )
        && normalize_cpp_type_name(&written.text).is_some_and(|name| {
            cpp_types_named(&name, context)
                .iter()
                .filter(|node| crate::cpp_type_aliases::is_class_kind(node.kind))
                .count()
                >= 2
        })
    {
        found.ambiguous = true;
        return Some(None);
    }
    let text = member.text.clone();
    note_cpp_declaration(Some(&mut *found), &text, true);
    found.declared = Some(member);
    Some(cpp_declared_type(
        &text,
        normalized,
        true,
        reference,
        context,
        Some(found),
    ))
}

/// Infer a Java/Kotlin receiver's declared type from the field declaration in
/// the class enclosing the call site (`inferJavaFieldReceiverType`,
/// `name-matcher.ts:878-925`). Covers Spring `@Autowired`/`@Resource` field
/// injection where the field name doesn't match the type by convention.
fn infer_java_field_receiver_type(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let in_file = context.get_nodes_in_file_shared(&reference.file_path);
    if in_file.is_empty() {
        return None;
    }

    // Tightest class/interface enclosing the call line (latest start).
    let mut enclosing: Option<&Node> = None;
    for n in &in_file {
        if !matches!(n.kind, NodeKind::Class | NodeKind::Interface)
            || n.language != reference.language
        {
            continue;
        }
        let end = if n.end_line != 0 {
            n.end_line
        } else {
            n.start_line
        };
        if n.start_line <= reference.line && end >= reference.line {
            if enclosing.is_none_or(|e| n.start_line >= e.start_line) {
                enclosing = Some(n);
            }
        }
    }
    let enclosing = enclosing?;
    let enclosing_end = if enclosing.end_line != 0 {
        enclosing.end_line
    } else {
        enclosing.start_line
    };

    let field = in_file.iter().find(|n| {
        n.kind == NodeKind::Field
            && n.name == receiver_name
            && n.language == reference.language
            && n.start_line >= enclosing.start_line
            && (if n.end_line != 0 {
                n.end_line
            } else {
                n.start_line
            }) <= enclosing_end
    })?;
    let signature = field.signature.as_ref().filter(|s| !s.is_empty())?;

    // Signature shape "<TypeName> <fieldName>" (extractField): pull the type,
    // strip generics + dotted package + array/varargs markers.
    let before_name = &signature[..signature.rfind(&field.name)?];
    let type_raw = before_name.trim();
    if type_raw.is_empty() {
        return None;
    }
    static GENERICS_RE: OnceLock<Regex> = OnceLock::new();
    let generics_re = GENERICS_RE.get_or_init(|| Regex::new(r"<[^>]*>").expect("generics re"));
    let type_no_generics = generics_re.replace_all(type_raw, "");
    let type_no_array = type_no_generics
        .replace("[]", "")
        .replace("[ ]", "")
        .trim_end_matches("...")
        .trim()
        .to_string();
    let last_part = type_no_array
        .split(|c: char| c == '.' || c.is_whitespace())
        .rfind(|s| !s.is_empty())?;
    if !last_part.chars().next().is_some_and(|c| c.is_uppercase()) {
        return None;
    }
    Some(last_part.to_string())
}

/// Tokens a loose receiver pattern might capture that are never a user-defined
/// type (`NON_TYPE_RECEIVER_TOKENS`, name-matcher.ts:#1108).
fn is_non_type_receiver_token(seg: &str) -> bool {
    matches!(
        seg,
        "this"
            | "self"
            | "super"
            | "new"
            | "return"
            | "await"
            | "yield"
            | "typeof"
            | "null"
            | "nil"
            | "None"
            | "true"
            | "false"
            | "True"
            | "False"
            | "undefined"
    )
}

/// Normalize a captured type expression to a simple type name: drop generic
/// args and pointer/ref markers, take the last `.`/`::`-qualified segment, and
/// reject obvious non-types (`normalizeInferredTypeName`, name-matcher.ts:#1108).
pub(crate) fn normalize_inferred_type_name(raw: &str) -> Option<String> {
    static GENERICS: OnceLock<Regex> = OnceLock::new();
    let generics = GENERICS.get_or_init(|| Regex::new(r"<[^>]*>").expect("inferred generics re"));
    let cleaned = generics.replace_all(raw, "");
    let cleaned = cleaned.replace(['&', '*'], "");
    let seg = cleaned.split(['.', ':']).rfind(|s| !s.is_empty())?;
    if is_non_type_receiver_token(seg) {
        return None;
    }
    Some(seg.to_string())
}

/// How many receiver-type patterns Java has ([`java_receiver_pattern`]).
const JAVA_RECEIVER_PATTERNS: usize = 3;

/// Receiver-type patterns, each with the check its match needs.
type PatternSet = Vec<(Regex, PatternCheck)>;

/// Java's receiver-type pattern `index` for the escaped receiver `r`, in
/// [`local_receiver_type_patterns`]' order: an assignment of `new T`, a
/// typed declaration or parameter, an enhanced-for variable.
fn java_receiver_pattern(index: usize, r: &str) -> String {
    match index {
        0 => format!(r"\b{r}\b\s*=\s*new\s+([A-Za-z_][\w.]*)"),
        1 => format!(r"\b([A-Z][\w.]*)\s*{TYPE_ARGS}\s+{r}\b\s*[=;,)]"),
        _ => format!(r"\bfor\s*\(\s*(?:final\s+)?([A-Z][\w.]*)\s*{TYPE_ARGS}\s+{r}\s*:"),
    }
}

/// How many receiver-type patterns Swift has ([`local_receiver_type_patterns`]).
const SWIFT_RECEIVER_PATTERNS: usize = 3;

/// Swift's receiver-type pattern `index` for the escaped receiver `r`, with
/// the check its match needs, in [`local_receiver_type_patterns`]' order:
/// - `let lg = Logger(…)`, with type arguments too: `let p = Pool<String>(…)`
///   (upstream #2689);
/// - the same through `try` / `try!` / `try?` / `await` where the line
///   declares the local and no member follows the call: `let storage =
///   try! DiskStorage.Backend<String>(…)`. Not a bare assignment (`channel =
///   try ServerBootstrap(…)` goes on into `.bind(…)` below, a value of
///   another type), nor a constructor a member follows (`try!
///   Realm().write { … }` is what `write` returns);
/// - `let lg: Logger`, or a parameter.
fn swift_receiver_pattern(index: usize, r: &str) -> (String, PatternCheck) {
    match index {
        0 => (
            format!(r"\b{r}\b\s*=\s*([A-Z][\w.]*)\s*{TYPE_ARGS}\("),
            PatternCheck::None,
        ),
        1 => (
            format!(
                r"\b(?:let|var)\s+{r}\b\s*=\s*(?:try[!?]\s*|(?:try|await)\s+)+([A-Z][\w.]*)\s*{TYPE_ARGS}\("
            ),
            PatternCheck::SwiftUnchainedCall,
        ),
        _ => (format!(r"\b{r}\b\s*:\s*([A-Z][\w.]*)"), PatternCheck::None),
    }
}

/// Whether `line` could match Swift's receiver pattern `index` for
/// `receiver` (unescaped); never false where it does. Each pattern writes
/// the receiver, then past whitespace (`\s` is Unicode's White_Space, as
/// `trim_start` reads it) `=` and, past whitespace, an uppercase letter;
/// `=` and `try` or `await`, on a line that writes `let` or `var`; or `:`
/// and an uppercase letter. Compiled for every receiver, the three cost
/// most of a Swift sync's resolution; a line writes one of them at most.
fn swift_line_may_match(index: usize, line: &str, receiver: &str) -> bool {
    let after = |sign: char| {
        occurrences(line, receiver).filter_map(move |at| {
            line[at + receiver.len()..]
                .trim_start()
                .strip_prefix(sign)
                .map(str::trim_start)
        })
    };
    let uppercase = |rest: &str| rest.starts_with(|c: char| c.is_ascii_uppercase());
    match index {
        0 => line.contains('(') && after('=').any(uppercase),
        1 => {
            (line.contains("let") || line.contains("var"))
                && after('=').any(|rest| rest.starts_with("try") || rest.starts_with("await"))
        }
        _ => after(':').any(uppercase),
    }
}

/// Whether `line` could match Java's receiver pattern `index` for
/// `receiver` (unescaped); never false where it does. Each pattern writes
/// the receiver, then past whitespace (`\s` is Unicode's White_Space, as
/// `trim_start` reads it): `=` and `new`; `=`, `;`, `,` or `)`; `:` after a
/// `for`.
fn java_line_may_match(index: usize, line: &str, receiver: &str) -> bool {
    match index {
        0 => writes_assignment_of(line, receiver, "new"),
        1 => writes_before_terminator(line, receiver),
        _ => {
            line.contains("for")
                && occurrences(line, receiver)
                    .any(|at| line[at + receiver.len()..].trim_start().starts_with(':'))
        }
    }
}

/// How many receiver-type patterns C# has ([`local_receiver_type_patterns`]).
const CSHARP_RECEIVER_PATTERNS: usize = 3;

/// Whether [`csharp_receiver_capture`] answers for `receiver` as C#'s
/// compiled patterns do: an ASCII identifier, which the patterns write
/// literally and which starts and ends with a word character, short enough
/// that its patterns compile.
fn is_plain_csharp_receiver(receiver: &str) -> bool {
    !receiver.is_empty()
        && receiver.len() <= 128
        && receiver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// What C#'s receiver pattern `index` ([`local_receiver_type_patterns`])
/// captures in `line` for the plain receiver `receiver`
/// ([`is_plain_csharp_receiver`]), with no regex compiled for the receiver:
/// a compile costs milliseconds, and a sync that wakes references on a few
/// hundred receivers compiled one set per receiver. The receiver is matched
/// where it occurs and the parts around it by regexes compiled once:
///
/// - `\b{r}\b\s*=\s*new\s+([A-Za-z_][\w.]*)` starts at the receiver, so its
///   leftmost match is at the first occurrence with a word boundary before
///   it and the rest matching right after it;
/// - `\b([A-Z][\w.]*)\s*{TYPE_ARGS}\??\s+{r}\b\s*[=;,)]` and the `foreach`
///   form start before the receiver: of the occurrences the rest matches
///   right after, the leftmost match starts where the part before matches
///   leftmost, ending at the occurrence. The type the part captures is the
///   longest `[\w.]*` run from its start, as a shorter run leaves a word
///   character or `.` where whitespace must follow, so it is the same
///   whichever occurrence the start was found for.
fn csharp_receiver_capture<'l>(index: usize, line: &'l str, receiver: &str) -> Option<&'l str> {
    static BOUNDARY: OnceLock<Regex> = OnceLock::new();
    static NEW_REST: OnceLock<Regex> = OnceLock::new();
    static TYPED_HEAD: OnceLock<Regex> = OnceLock::new();
    static TYPED_REST: OnceLock<Regex> = OnceLock::new();
    static FOREACH_HEAD: OnceLock<Regex> = OnceLock::new();
    static FOREACH_REST: OnceLock<Regex> = OnceLock::new();
    let compiled = |cell: &'static OnceLock<Regex>, source: &dyn Fn() -> String| {
        cell.get_or_init(|| Regex::new(&source()).expect("C# receiver pattern part"))
    };
    // Whether `re` has a match starting exactly at `at` (a leftmost search
    // from `at` reports one there if there is one; look-behind reads the
    // text before `at`).
    let starts_at = |re: &Regex, at: usize| re.find_at(line, at).is_some_and(|m| m.start() == at);
    let occurrences = || occurrences(line, receiver).map(|at| (at, at + receiver.len()));
    // Of the occurrences whose rest matches right after them, the capture
    // of the leftmost match of `head` (anchored to end at the occurrence)
    // in the text before one.
    let leftmost_before = |head: &Regex, rest: &Regex| {
        let mut best: Option<(usize, &'l str)> = None;
        for (at, end) in occurrences() {
            if !starts_at(rest, end) {
                continue;
            }
            let Some(caps) = head.captures(&line[..at]) else {
                continue;
            };
            let (Some(whole), Some(m)) = (caps.get(0), caps.get(1)) else {
                continue;
            };
            if best.is_none_or(|(start, _)| whole.start() < start) {
                best = Some((whole.start(), m.as_str()));
            }
        }
        best.map(|(_, m)| m)
    };
    match index {
        0 => {
            let boundary = compiled(&BOUNDARY, &|| r"\b".to_string());
            let rest = compiled(&NEW_REST, &|| {
                r"\b\s*=\s*new\s+([A-Za-z_][\w.]*)".to_string()
            });
            occurrences().find_map(|(at, end)| {
                if !starts_at(boundary, at) {
                    return None;
                }
                let caps = rest.captures_at(line, end)?;
                (caps.get(0)?.start() == end)
                    .then(|| caps.get(1).map(|m| m.as_str()))
                    .flatten()
            })
        }
        1 => leftmost_before(
            compiled(&TYPED_HEAD, &|| {
                format!(r"\b([A-Z][\w.]*)\s*{TYPE_ARGS}\??\s+\z")
            }),
            compiled(&TYPED_REST, &|| r"\b\s*[=;,)]".to_string()),
        ),
        _ => leftmost_before(
            compiled(&FOREACH_HEAD, &|| {
                format!(r"\bforeach\s*\(\s*([A-Z][\w.]*)\s*{TYPE_ARGS}\??\s+\z")
            }),
            compiled(&FOREACH_REST, &|| r"\s+in\b".to_string()),
        ),
    }
}

/// The JavaScript family's receiver-type patterns past `\b{r}`.
const TS_RECEIVER_PATTERN_RESTS: [&str; 2] = [
    r"\b\s*=\s*new\s+([A-Za-z_$][\w.$]*)",
    r"\b\s*:\s*((?:[A-Z][\w.$]*|[a-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*\.[A-Z][\w$]*)(?:(?:\s*<[^;=(){}<>]*(?:<[^;=(){}<>]*>[^;=(){}<>]*)*>)?\s*\[[^\]]*\])?)",
];

/// Whether [`ts_receiver_capture`] answers as the patterns do: a short ASCII name.
fn is_plain_ts_receiver(receiver: &str) -> bool {
    !receiver.is_empty()
        && receiver.len() <= 128
        && receiver
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
}

/// The whole match and capture of receiver pattern `index` in `line`, with no
/// regex compiled per receiver (milliseconds each): the leftmost match is the
/// first occurrence with a word boundary before it and the rest right after.
fn ts_receiver_capture<'l>(
    index: usize,
    line: &'l str,
    receiver: &str,
) -> Option<(&'l str, &'l str)> {
    static BOUNDARY: OnceLock<Regex> = OnceLock::new();
    static RESTS: [OnceLock<Regex>; 2] = [OnceLock::new(), OnceLock::new()];
    let boundary = BOUNDARY.get_or_init(|| Regex::new(r"\b").expect("word boundary"));
    let rest = RESTS[index].get_or_init(|| {
        Regex::new(TS_RECEIVER_PATTERN_RESTS[index]).expect("TS receiver pattern part")
    });
    occurrences(line, receiver).find_map(|at| {
        if !boundary.find_at(line, at).is_some_and(|m| m.start() == at) {
            return None;
        }
        let end = at + receiver.len();
        let caps = rest.captures_at(line, end)?;
        let whole = caps.get(0).filter(|whole| whole.start() == end)?;
        Some((&line[at..whole.end()], caps.get(1)?.as_str()))
    })
}

/// Per-language patterns recovering a local variable's (or typed parameter's)
/// declared type from its declaration/initializer line. Each regex captures the
/// type in group 1; `r` is the already-escaped receiver name. Ordered
/// most-specific first. The type-annotation / typed-parameter forms (#1125) are
/// baked into the second pattern per language. Languages without a pattern set
/// (the C++ path uses its own dedicated inferrer) return an empty vector.
pub(crate) fn local_receiver_type_patterns(
    language: Language,
    r: &str,
) -> Vec<(Regex, PatternCheck)> {
    local_receiver_type_patterns_tagged(language, r)
}

/// What a receiver-type pattern needs checked beyond its regex, which the
/// `regex` crate cannot say: it has no look-around.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternCheck {
    /// Nothing beyond the match.
    None,
    /// The Lua/Luau `receiver: Type` ANNOTATION: `lg:Log()` is byte-identical
    /// to the Luau annotation `lg: Logger`, so the call form is rejected here
    /// (#1124).
    LuaAnnotation,
    /// A Python `name = Cls(…)` is a statement of its own: one whose line goes
    /// on to end in a comma is a keyword argument inside a call
    /// (`prefix=IPNetwork(…),`, upstream #2169 `(?![^\n]*,\s*$)`).
    PythonStatement,
    /// A Swift constructor call a local is declared through `try` or `await`
    /// with, its pattern ending at the call's `(`: no member follows it
    /// (upstream #2689 `SWIFT_UNCHAINED_CALL`, [`swift_call_unchained`]).
    SwiftUnchainedCall,
}

impl PatternCheck {
    /// Whether a match of the pattern in `text` (`whole`, with its type
    /// `capture`) passes.
    pub fn passes(self, text: &str, whole: regex::Match<'_>, capture: regex::Match<'_>) -> bool {
        match self {
            Self::None => true,
            Self::LuaAnnotation => !lua_annotation_is_method_call(text, capture.end()),
            Self::PythonStatement => {
                let rest = &text[whole.end()..];
                let line_end = rest.find('\n').unwrap_or(rest.len());
                !rest[..line_end]
                    .rfind(',')
                    .is_some_and(|comma| rest[comma + 1..].trim().is_empty())
            }
            Self::SwiftUnchainedCall => whole
                .end()
                .checked_sub(1)
                .and_then(|open| text.get(open..))
                .is_some_and(swift_call_unchained),
        }
    }
}

/// Whether the Swift call whose argument list `text` opens (at its `(`) has
/// no member after it (upstream #2689 `SWIFT_UNCHAINED_CALL`): the list
/// closes, with two levels of nested parentheses at most, and no `.` or `?.`
/// follows; or no `)` is written after the `(` at all, the arguments going
/// on below. One pass over `text`.
fn swift_call_unchained(text: &str) -> bool {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        match c {
            '(' => {
                depth += 1;
                if depth > 3 {
                    break;
                }
            }
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let rest = text[at + 1..].trim_start_matches(crate::dart_scope::is_js_space);
                    let rest = rest.strip_prefix('?').unwrap_or(rest);
                    return !rest.starts_with('.');
                }
            }
            _ => {}
        }
    }
    !text.contains(')')
}

/// The receiver-type patterns of `language`, each with the check its match
/// needs.
fn local_receiver_type_patterns_tagged(language: Language, r: &str) -> Vec<(Regex, PatternCheck)> {
    let build = |src: String| Regex::new(&src).ok().map(|re| (re, PatternCheck::None));
    let pats: Vec<String> = match language {
        // ArkTS reads as TypeScript (upstream `b635dd46` 9762, #1186).
        Language::TypeScript
        | Language::Tsx
        | Language::JavaScript
        | Language::Jsx
        // A type annotation names a type, or a namespace's member: `lib.Cache`
        // through `import * as lib` (G24; the call takes the class the
        // namespace's module declares, or nothing). A type followed by
        // brackets, after its type arguments, is captured whole (upstream
        // `TS_ANNOTATED_TYPE`, #2639), so a typed call can tell an array of
        // it (`items: Item[]`) from one of its properties (`Element["ids"]`).
        | Language::ArkTs => TS_RECEIVER_PATTERN_RESTS
            .iter()
            .map(|rest| format!(r"\b{r}{rest}"))
            .collect(),
        Language::Python => {
            let mut out = Vec::new();
            for (src, check) in [
                // group = VLANGroup.objects.create(…): a Django manager call
                // that returns one instance of the model, not `filter` / `all`
                // (a QuerySet; upstream #2175).
                (
                    format!(
                        r"(?:^|;)\s*{r}\s*=\s*([A-Z]\w*)\.objects\.(?:create|get|first|last|latest|earliest|get_by_natural_key)\s*\("
                    ),
                    PatternCheck::None,
                ),
                // lg = Logger(...), a statement of its own (upstream #2169).
                (
                    format!(r"(?:^|;)\s*{r}\s*=\s*([A-Z][\w.]*)\s*\("),
                    PatternCheck::PythonStatement,
                ),
                // Quoted forward references are ordinary Python annotations
                // (and the form produced by `from __future__ import
                // annotations`). Keep this stricter shape before the unquoted
                // annotation pattern so `obj: "pkg.Type"` recovers the same
                // receiver type as `obj: pkg.Type` (#1684).
                (
                    format!(r#"\b{r}\b\s*:\s*["']([A-Z][\w.]*)["']"#),
                    PatternCheck::None,
                ),
                (format!(r"\b{r}\b\s*:\s*([A-Z][\w.]*)"), PatternCheck::None),
            ] {
                if let Ok(re) = Regex::new(&src) {
                    out.push((re, check));
                }
            }
            return out;
        }
        // `FMResultSet *rs = …`, `NSString * _Nullable name;`, a block's
        // `^(FMResultSet *rs)`, never a function `Foo *rs(void)` (upstream's
        // `(?!\s*\()`, read here as the character after the name), and a
        // method parameter, `- (void)read:(nullable FMResultSet *)rs`
        // (upstream #2150).
        Language::ObjC => vec![
            format!(
                r"\b([A-Z]\w*)\s*(?:<[^<>;]*>\s*)?\*\s*(?:(?:_Nullable|_Nonnull|__strong|__weak|__unsafe_unretained|const)\s+)*{r}\b(?:\s*$|\s*[^\s(])"
            ),
            format!(
                r"\(\s*(?:(?:nullable|nonnull|__kindof)\s+)*([A-Z]\w*)\s*(?:<[^<>)]*>\s*)?\*[^)]*\)\s*{r}\b"
            ),
        ],
        // A generic or array type (`Pair<L, R> pair`, `String[] args`) and an
        // enhanced-for variable (upstream #2171).
        Language::Java => (0..JAVA_RECEIVER_PATTERNS)
            .map(|index| java_receiver_pattern(index, r))
            .collect(),
        Language::Kotlin => vec![
            format!(r"\b{r}\b\s*=\s*([A-Z][\w.]*)\s*\("),
            format!(r"\b{r}\b\s*:\s*([A-Z][\w.]*)"),
        ],
        // A generic, nullable or array type (`List<string> names`,
        // `JProperty? p`) and a `foreach` variable (upstream #2171).
        Language::CSharp => vec![
            format!(r"\b{r}\b\s*=\s*new\s+([A-Za-z_][\w.]*)"),
            format!(r"\b([A-Z][\w.]*)\s*{TYPE_ARGS}\??\s+{r}\b\s*[=;,)]"),
            format!(r"\bforeach\s*\(\s*([A-Z][\w.]*)\s*{TYPE_ARGS}\??\s+{r}\s+in\b"),
        ],
        Language::Swift => {
            return (0..SWIFT_RECEIVER_PATTERNS)
                .filter_map(|index| {
                    let (src, check) = swift_receiver_pattern(index, r);
                    Regex::new(&src).ok().map(|re| (re, check))
                })
                .collect();
        }
        // CFML (upstream #1155): `svc = new UserService()` / `new
        // path.to.UserService()` (the type is the last segment; the path
        // tells same-named components apart, `cfml_scope::typed_receiver_call`),
        // `createObject("component", "path.to.X")` and the one-argument
        // `createObject("path.to.X")`, a typed cfscript parameter
        // (`required UserService svc`; CFML's built-in types are lowercase by
        // convention), a `<cfargument>` and a component `property` (WireBox's
        // `inject` included), either attribute order. The scan reads raw
        // lines, so tag markup (`<cfset svc = new X()>`) matches too.
        Language::Cfml => vec![
            format!(r"\b{r}\b\s*=\s*new\s+([A-Za-z_][\w.]*)"),
            format!(
                r#"\b{r}\b\s*=\s*[Cc]reate[Oo]bject\s*\(\s*["']component["']\s*,\s*["']([\w.]+)["']"#
            ),
            format!(r#"\b{r}\b\s*=\s*[Cc]reate[Oo]bject\s*\(\s*["']([\w.]+)["']\s*\)"#),
            format!(r"\b([A-Z][\w.]*)\s+{r}\b\s*[=;,)]"),
            format!(
                r#"(?i)\bcfargument[^>\n]*\bname\s*=\s*["']{r}["'][^>\n]*\btype\s*=\s*["']([\w.]+)["']"#
            ),
            format!(
                r#"(?i)\bcfargument[^>\n]*\btype\s*=\s*["']([\w.]+)["'][^>\n]*\bname\s*=\s*["']{r}["']"#
            ),
            format!(
                r#"(?i)\b(?:cf)?property\b[^;\n]*\bname\s*=\s*["']{r}["'][^;\n]*\b(?:type|inject)\s*=\s*["']([\w.]+)["']"#
            ),
            format!(
                r#"(?i)\b(?:cf)?property\b[^;\n]*\b(?:type|inject)\s*=\s*["']([\w.]+)["'][^;\n]*\bname\s*=\s*["']{r}["']"#
            ),
        ],
        Language::Rust => vec![
            format!(r"\blet\s+(?:mut\s+)?{r}\b(?:\s*:[^=]+)?\s*=\s*&?(?:mut\s+)?([A-Z]\w*)"),
            format!(r"\b{r}\s*:\s*&?(?:mut\s+)?([A-Z]\w*)"),
        ],
        Language::Go => vec![
            format!(r"\b{r}\b\s*:=\s*&?([A-Za-z_][\w.]*)\s*\{{"),
            format!(r"\bvar\s+{r}\s+\*?([A-Za-z_][\w.]*)"),
            // A method receiver or parameter of an unexported type — `func (s
            // *server)`, `func (c *cache[T])`, `func handle(h *handler)`, a
            // line of a multi-line parameter list or `var (…)` block: a
            // lowercase type only where a parameter list puts it, after `(`,
            // `,` or nothing and before `,`, `)` or the line's end (upstream
            // #2323).
            format!(r"(?:^|[(,])\s*{r}\s+\*?([a-z_]\w*)\s*(?:\[[^\]]*\])?\s*(?:[,)]|$)"),
            format!(r"\b{r}\s+\*?([A-Z][\w.]*)"),
        ],
        Language::Ruby => vec![format!(r"\b{r}\b\s*=\s*([A-Z][\w:]*)\.new\b")],
        Language::Scala => vec![
            format!(r"\b{r}\b\s*=\s*(?:new\s+)?([A-Z][\w.]*)"),
            format!(r"\b{r}\b\s*:\s*([A-Z][\w.]*)"),
        ],
        Language::Dart => vec![
            format!(r"\b{r}\b\s*=\s*([A-Z][\w.]*)\s*\("),
            format!(r"\b([A-Z][\w.]*)\s+{r}\b\s*[=;,)]"),
        ],
        Language::Php => vec![
            format!(r"\$?{r}\b\s*=\s*new\s+([A-Za-z_\\][\w\\]*)"),
            format!(r"\b([A-Za-z_\\][\w\\]*)\s+&?\${r}\b"),
        ],
        Language::Lua | Language::Luau => {
            let mut out: Vec<(Regex, PatternCheck)> = Vec::new();
            for src in [
                format!(r"\b{r}\b\s*=\s*([A-Z]\w*)\.new\b"),
                format!(r"\b{r}\b\s*=\s*([A-Z]\w*)\s*\("),
            ] {
                if let Some(pattern) = build(src) {
                    out.push(pattern);
                }
            }
            if let Ok(re) = Regex::new(&format!(r"\b{r}\b\s*:\s*([A-Z][\w.]*)")) {
                out.push((re, PatternCheck::LuaAnnotation));
            }
            return out;
        }
        Language::R => vec![format!(r"\b{r}\b\s*(?:<-|<<-|=)\s*([A-Z][\w.]*)\$new\b")],
        Language::Pascal => vec![
            format!(r"\b{r}\b\s*:\s*([A-Z]\w*)"),
            format!(r"\b{r}\b\s*:=\s*([A-Z][\w.]*)\.Create\b"),
        ],
        _ => Vec::new(),
    };
    pats.into_iter().filter_map(build).collect()
}

/// 1-based start line of the tightest function/method enclosing the call
/// (`enclosingScopeStartLine`, name-matcher.ts:#1108). Bounds the backward scan
/// so a same-named variable in another function can't leak in.
pub(crate) fn enclosing_scope_start_line(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> i64 {
    // The file's function and method spans in the reference's language,
    // read once per pass: a sync's retried references sit in large files,
    // whose every node a scan per reference would walk.
    let spans = context.name_matcher_tables().function_spans(
        reference.language,
        &reference.file_path,
        || {
            context
                .get_nodes_in_file_shared(&reference.file_path)
                .iter()
                .filter(|n| {
                    matches!(n.kind, NodeKind::Function | NodeKind::Method)
                        && n.language == reference.language
                })
                .map(|n| (n.start_line, span_end_line(n)))
                .collect()
        },
    );
    let mut start = 1i64;
    for &(span_start, span_end) in spans.iter() {
        if span_start <= reference.line && span_end >= reference.line && span_start >= start {
            start = span_start;
        }
    }
    start
}

/// [`enclosing_scope_start_line`] of 1-based `line` among a file's `nodes`.
pub(crate) fn scope_start_line_in<'n>(
    nodes: impl IntoIterator<Item = &'n Node>,
    language: Language,
    line: i64,
) -> i64 {
    let mut start = 1i64;
    for n in nodes {
        if !matches!(n.kind, NodeKind::Function | NodeKind::Method) || n.language != language {
            continue;
        }
        let end = if n.end_line != 0 {
            n.end_line
        } else {
            n.start_line
        };
        if n.start_line <= line && end >= line && n.start_line >= start {
            start = n.start_line;
        }
    }
    start
}

/// Infer a receiver's type from its local declaration/initializer in the
/// enclosing function body (`inferLocalReceiverType`, name-matcher.ts:#1108).
/// Language-dispatched via `local_receiver_type_patterns`; returns `None` for
/// languages without patterns or when no declaration is found. Bounded to the
/// enclosing scope. The caller validates the method via `resolve_method_on_type`,
/// so a mis-inference produces no edge.
#[cfg(test)]
pub(crate) fn infer_local_receiver_type(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    infer_local_receiver_declaration(receiver_name, reference, context).map(|(name, _)| name)
}

/// [`infer_local_receiver_type`] with the type as the declaration writes it
/// beside its name (`a.UserService` beside `UserService`): a CFML component
/// path says which of several same-named components it is (W4-CF-02;
/// upstream keeps it as `decl.raw`, for Go).
pub(crate) fn infer_local_receiver_declaration(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<(String, String)> {
    // CFML scopes (upstream #1155): `variables.svc` / `this.svc` name a
    // component field whose assignment or `property` usually lives outside
    // the calling function (the init pseudo-constructor, WireBox injection),
    // and `local.svc` / `arguments.svc` a function local or argument. The
    // scope is stripped so the declarations match the bare name, and a
    // component field is looked for in the whole file: the nearest
    // declaration above the call still wins, then the rest of the file below.
    let (scan_receiver, component_scoped) = match cfml_scoped_receiver(receiver_name, reference) {
        Some((scope, member)) => (
            member,
            matches!(scope, CfmlScope::Variables | CfmlScope::This),
        ),
        None => (receiver_name, false),
    };
    // A language with no receiver patterns has no declaration to find.
    if !has_receiver_patterns(reference.language) {
        return None;
    }
    // A Go local bound from a type assertion has the asserted type, and a
    // parameter or local whose declaration in scope writes a type has that
    // one, ahead of the patterns below, which read neither and scan lines
    // with no block scope (upstream #2478, #2706). A type literal has no
    // type to give.
    if reference.language == Language::Go {
        let decl = crate::go_packages::go_receiver_decl(scan_receiver, reference, context);
        if decl.asserted.is_some()
            && let Some(written) = decl.raw
        {
            let name = normalize_inferred_type_name(&written).unwrap_or_else(|| written.clone());
            return Some((name, written));
        }
        if let Some(declared) = decl.declared {
            let named = declared?;
            let name = named.rsplit('.').next().unwrap_or(&named).to_string();
            return Some((name, named));
        }
    }
    // A Python module-level comprehension's target or lambda's parameter is
    // a name of its own: the declaration above is the module's.
    if reference.language == Language::Python
        && crate::python_globals::module_statement_binds_its_own(scan_receiver, reference, context)
    {
        return None;
    }
    let escaped = regex_escape(scan_receiver);
    // The scan compiles its patterns only once a line could match one
    // ([`line_may_declare`]): compiled for every member call, CFML's eight
    // made re-resolving a file of a few hundred calls take seconds, a PHP
    // pair costs a millisecond and a megabyte, and C#'s and Java's, with
    // their type arguments, three quarters of a Newtonsoft index.
    let compiled: OnceCell<Arc<Vec<(Regex, PatternCheck)>>> = OnceCell::new();
    let patterns = || {
        compiled.get_or_init(|| {
            context.compiled_patterns(
                &format!("receiver:{}:{escaped}", reference.language.as_str()),
                &|| local_receiver_type_patterns_tagged(reference.language, &escaped),
            )
        })
    };
    // Java's patterns compile one at a time, once a line could match that
    // one ([`java_line_may_match`]): a parameter list (`JsonWriter out,`)
    // needs only the second, and each costs about half a millisecond.
    let java_compiled: [OnceCell<Arc<PatternSet>>; JAVA_RECEIVER_PATTERNS] = Default::default();
    let java_pattern = |index: usize| {
        java_compiled[index].get_or_init(|| {
            context.compiled_patterns(&format!("receiver:java:{escaped}:{index}"), &|| {
                Regex::new(&java_receiver_pattern(index, &escaped))
                    .ok()
                    .map(|re| vec![(re, PatternCheck::None)])
                    .unwrap_or_default()
            })
        })
    };
    // Swift's the same way ([`swift_line_may_match`]).
    let swift_compiled: [OnceCell<Arc<PatternSet>>; SWIFT_RECEIVER_PATTERNS] = Default::default();
    let swift_pattern = |index: usize| {
        swift_compiled[index].get_or_init(|| {
            context.compiled_patterns(&format!("receiver:swift:{escaped}:{index}"), &|| {
                let (src, check) = swift_receiver_pattern(index, &escaped);
                Regex::new(&src)
                    .ok()
                    .map(|re| vec![(re, check)])
                    .unwrap_or_default()
            })
        })
    };
    // The file's lines, `split('\n')` with each `\r` trimmed, from its
    // cached facts rather than a copy split per call (W5-08).
    let facts = context.source_facts(&reference.file_path)?;
    let line_count = facts.lines().raw_line_count();
    let line = |index: usize| {
        facts
            .raw_line(index)
            .unwrap_or_default()
            .trim_end_matches('\r')
    };
    if line_count == 0 {
        return None;
    }
    let call_idx = ((reference.line - 1).max(0) as usize).min(line_count - 1);
    let start_idx = if component_scoped {
        0
    } else {
        (enclosing_scope_start_line(reference, context) - 1).max(0) as usize
    };
    let match_line = |line: &str| -> Option<(String, String)> {
        // A generated/minified line is not where a human declaration lives,
        // and regexing multi-KB text per ref is pure waste — skip it.
        if line.len() > 10_000 {
            return None;
        }
        if !line_may_declare(reference.language, line, scan_receiver) {
            return None;
        }
        let typed = |whole: &str, m: &str| {
            // A namespace's member as an annotation (`x: lib.Cache`, G24)
            // declares the receiver only where the import binds it to a
            // project declaration; else the line declares nothing and the
            // scan goes on above it (the file and the name alone decide).
            if crate::ts_typed_receivers::is_esm_family(reference.language)
                && is_namespace_member_annotation(whole, m)
                && !matches!(
                    crate::ts_typed_receivers::ts_import_binding(
                        m,
                        &reference.file_path,
                        reference.language,
                        reference,
                        context,
                    ),
                    crate::ts_typed_receivers::TsImportBinding::Declared { .. }
                )
            {
                return None;
            }
            normalize_inferred_type_name(m).map(|ty| (ty, m.to_string()))
        };
        let declared = |re: &Regex, check: PatternCheck| {
            let read = |caps: regex::Captures<'_>| {
                let (whole, m) = (caps.get(0)?, caps.get(1)?);
                if !check.passes(line, whole, m) {
                    return None;
                }
                typed(whole.as_str(), m.as_str())
            };
            // A Swift declaration a member call follows is no match, and
            // the pattern tries the line's next declaration, as upstream's
            // look-ahead does.
            if check == PatternCheck::SwiftUnchainedCall {
                return re.captures_iter(line).find_map(read);
            }
            read(re.captures(line)?)
        };
        // The JavaScript family's patterns, uncompiled ([`ts_receiver_capture`]).
        if crate::ts_typed_receivers::is_esm_family(reference.language)
            && is_plain_ts_receiver(scan_receiver)
        {
            return (0..TS_RECEIVER_PATTERN_RESTS.len()).find_map(|index| {
                let (whole, m) = ts_receiver_capture(index, line, scan_receiver)?;
                typed(whole, m)
            });
        }
        // C#'s patterns, in their order, without compiling them for the
        // receiver ([`csharp_receiver_capture`]).
        if reference.language == Language::CSharp && is_plain_csharp_receiver(scan_receiver) {
            return (0..CSHARP_RECEIVER_PATTERNS).find_map(|index| {
                let m = csharp_receiver_capture(index, line, scan_receiver)?;
                normalize_inferred_type_name(m).map(|ty| (ty, m.to_string()))
            });
        }
        if reference.language == Language::Swift {
            return (0..SWIFT_RECEIVER_PATTERNS)
                .filter(|&index| swift_line_may_match(index, line, scan_receiver))
                .find_map(|index| {
                    swift_pattern(index)
                        .iter()
                        .find_map(|(re, check)| declared(re, *check))
                });
        }
        if reference.language == Language::Java {
            return (0..JAVA_RECEIVER_PATTERNS)
                .filter(|&index| java_line_may_match(index, line, scan_receiver))
                .find_map(|index| {
                    java_pattern(index)
                        .iter()
                        .find_map(|(re, check)| declared(re, *check))
                });
        }
        patterns()
            .iter()
            .find_map(|(re, check)| declared(re, *check))
    };
    // The nearest declaration above the call, each line of the scope read
    // once per receiver however many calls ask (table 9.1 row 24).
    if !component_scoped {
        return facts.receiver_declaration(
            start_idx,
            reference.language,
            scan_receiver,
            call_idx,
            |i| match_line(line(i)),
        );
    }
    for i in (start_idx..=call_idx).rev() {
        if let Some(declared) = match_line(line(i)) {
            return Some(declared);
        }
    }
    for i in call_idx + 1..line_count {
        if let Some(declared) = match_line(line(i)) {
            return Some(declared);
        }
    }
    None
}

/// Whether `line` could match a lazily compiled receiver pattern of
/// `language` for `receiver`; never false where one does.
fn line_may_declare(language: Language, line: &str, receiver: &str) -> bool {
    match language {
        Language::Cfml => cfml_line_may_declare(line, receiver),
        // Both Objective-C forms write a `*` and the receiver.
        Language::ObjC => line.contains('*') && line.contains(receiver),
        // `$x = new T` writes the receiver, then past whitespace `=` and
        // `new`; `T $x` writes `$` and the receiver after whitespace (an `&`
        // between).
        Language::Php => {
            writes_assignment_of(line, receiver, "new") || writes_typed_variable(line, receiver)
        }
        // `x = Foo(` and `Foo x;` both write the receiver followed, past
        // whitespace, by `=`, `;`, `,` or `)`.
        Language::Dart => writes_before_terminator(line, receiver),
        // The same, and C#'s `foreach (T x in` the receiver, whitespace and
        // `in`.
        Language::CSharp => {
            writes_before_terminator(line, receiver) || writes_before_word(line, receiver, "in")
        }
        // The same, and Java's enhanced-for variable before `:`.
        Language::Java => {
            writes_before_terminator(line, receiver)
                || occurrences(line, receiver)
                    .any(|at| line[at + receiver.len()..].trim_start().starts_with(':'))
        }
        // `let conn = …` and `let conn: <any type> = …` (the annotation is
        // `[^=]+`, so `crate::db::Connection` too), and `conn: &mut T`: the
        // receiver followed, past whitespace, by `:` or `=`.
        Language::Rust => occurrences(line, receiver).any(|at| {
            line[at + receiver.len()..]
                .trim_start()
                .starts_with([':', '='])
        }),
        // `svc = new T` and `svc: T`: the receiver followed, past
        // whitespace, by `=` and `new`, or by `:` and an uppercase letter.
        Language::TypeScript
        | Language::Tsx
        | Language::JavaScript
        | Language::Jsx
        | Language::ArkTs => {
            writes_assignment_of(line, receiver, "new")
                || occurrences(line, receiver).any(|at| {
                    line[at + receiver.len()..]
                        .trim_start()
                        .strip_prefix(':')
                        .is_some_and(|annotation| {
                            let annotation = annotation.trim_start();
                            annotation.starts_with(|c: char| c.is_ascii_uppercase())
                                || starts_with_namespace_member(annotation)
                        })
                })
        }
        // Every other language's patterns write the receiver followed by
        // whitespace (Go's `r T`) or by `=`, `;`, `,`, `)`, `<` (R's `<-`) or
        // a `:` that a type annotation or `:=` follows: past whitespace an
        // uppercase letter, a quote, `&`, `mut` or `=` (so Lua's `svc:call()`
        // and an object literal's `svc: value` are no declaration).
        _ => occurrences(line, receiver).any(|at| {
            let rest = &line[at + receiver.len()..];
            if rest.starts_with(char::is_whitespace) {
                return true;
            }
            match rest.chars().next() {
                Some('=' | ';' | ',' | ')' | '<') => true,
                Some(':') => {
                    let annotation = rest[1..].trim_start();
                    annotation.starts_with(|c: char| c.is_ascii_uppercase())
                        || annotation.starts_with(['"', '\'', '&', '='])
                        || annotation.starts_with("mut")
                }
                _ => false,
            }
        }),
    }
}

/// Whether a TS annotation starts with a namespace's member, `lib.Cache`:
/// an identifier that starts lowercase and a `.` after it (the second
/// alternative of the annotation pattern, G24).
fn starts_with_namespace_member(annotation: &str) -> bool {
    let mut chars = annotation.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_' || c == '$')
        && annotation
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .is_some_and(|end| annotation[end..].starts_with('.'))
}

/// Whether [`local_receiver_type_patterns_tagged`] has patterns for
/// `language` (`receiver_patterns_cover_every_language_with_patterns` keeps
/// the two in step).
fn has_receiver_patterns(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
            | Language::Python
            | Language::ObjC
            | Language::Java
            | Language::Kotlin
            | Language::CSharp
            | Language::Swift
            | Language::Cfml
            | Language::Rust
            | Language::Go
            | Language::Ruby
            | Language::Scala
            | Language::Dart
            | Language::Php
            | Language::Lua
            | Language::Luau
            | Language::R
            | Language::Pascal
    )
}

/// Whether `line` writes `name`, whitespace and then the word `word`: what
/// `{name}\s+{word}\b` needs (never false where that matches).
fn writes_before_word(line: &str, name: &str, word: &str) -> bool {
    occurrences(line, name).any(|at| {
        let rest = &line[at + name.len()..];
        rest.starts_with(char::is_whitespace) && rest.trim_start().starts_with(word)
    })
}

/// Whether `line` writes `name` followed, past whitespace, by `=`, `;`, `,`
/// or `)`: what `{name}\b\s*[=;,)]` needs (never false where that matches).
fn writes_before_terminator(line: &str, name: &str) -> bool {
    occurrences(line, name).any(|at| {
        line[at + name.len()..]
            .trim_start()
            .starts_with(['=', ';', ',', ')'])
    })
}

/// The byte offsets where `needle` starts in `text`, overlapping ones
/// included (`aa` twice in `aaa`).
pub(crate) fn occurrences<'t>(text: &'t str, needle: &'t str) -> impl Iterator<Item = usize> + 't {
    let step = needle.chars().next().map_or(1, char::len_utf8);
    let mut from = 0;
    std::iter::from_fn(move || {
        if needle.is_empty() || from > text.len() {
            return None;
        }
        let found = text[from..].find(needle);
        step!(found.map_or(text.len() - from, |found| found + needle.len()));
        let at = from + found?;
        from = at + step;
        Some(at)
    })
}

/// Whether `c` is a word character as the `regex` crate's Unicode `\w` and
/// `\b` read one. Shared with the sync's C/C++ lanes, which split a text
/// into words by it.
pub fn is_regex_word_char(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    static WORD: OnceLock<Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| Regex::new(r"\A\w\z").expect("word character"));
    word.is_match(c.encode_utf8(&mut [0; 4]))
}

/// The byte offsets where `text` writes `word` with a word boundary, as the
/// `regex` crate's Unicode `\b` reads one, at both ends.
pub(crate) fn word_occurrences<'t>(
    text: &'t str,
    word: &'t str,
) -> impl Iterator<Item = usize> + 't {
    let boundary = move |at: usize| {
        text[..at]
            .chars()
            .next_back()
            .is_some_and(is_regex_word_char)
            != text[at..].chars().next().is_some_and(is_regex_word_char)
    };
    occurrences(text, word).filter(move |&at| boundary(at) && boundary(at + word.len()))
}

/// Whether `text` matches `\b{word}\b` for a literal `word`, read without
/// compiling the pattern.
pub fn writes_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        // `\b\b` is any boundary, which a word character makes.
        return text.chars().any(is_regex_word_char);
    }
    word_occurrences(text, word).next().is_some()
}

/// Whether `text` writes `name` followed, past whitespace, by `=` and then,
/// past whitespace, by `next`: what `{name}\b\s*=\s*{next}` needs (never
/// false where that matches).
fn writes_assignment_of(text: &str, name: &str, next: &str) -> bool {
    occurrences(text, name).any(|at| {
        text[at + name.len()..]
            .trim_start()
            .strip_prefix('=')
            .is_some_and(|rest| rest.trim_start().starts_with(next))
    })
}

/// Whether `text` writes `$name` after a word and whitespace, an optional
/// `&` between: what `[\w\\]\s+&?\$name` needs (never false where that
/// matches; any non-ASCII character counts as a word's).
fn writes_typed_variable(text: &str, name: &str) -> bool {
    let variable = format!("${name}");
    occurrences(text, &variable).any(|at| {
        let before = &text[..at];
        let before = before.strip_suffix('&').unwrap_or(before);
        before.ends_with(char::is_whitespace)
            && before
                .trim_end()
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '\\' || !c.is_ascii())
    })
}

/// Whether `line` could match a CFML receiver pattern for `receiver`
/// ([`local_receiver_type_patterns_tagged`]); never false where one does.
/// The `new`, `createObject` and typed-parameter forms all write the
/// receiver followed, past whitespace, by `=`, `;`, `,` or `)`; the
/// `<cfargument>` and `property` forms, which read the receiver in any case,
/// an `=` on a line naming `cfargument` or `property` (no letter of either
/// folds to a non-ASCII one, so ASCII lowercasing finds every case).
fn cfml_line_may_declare(line: &str, receiver: &str) -> bool {
    if line.contains('=') {
        let lower = line.to_ascii_lowercase();
        if lower.contains("cfargument") || lower.contains("property") {
            return true;
        }
    }
    receiver.is_empty() || writes_before_terminator(line, receiver)
}

/// The CFML scope a receiver is written through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CfmlScope {
    Variables,
    This,
    Local,
    Arguments,
}

/// A CFML receiver written through a scope (`variables.svc`,
/// `arguments.svc`; upstream's `/^(variables|this|local|arguments)\.(.+)$/i`):
/// the scope and the rest.
fn cfml_scoped_receiver<'r>(
    receiver: &'r str,
    reference: &RefView,
) -> Option<(CfmlScope, &'r str)> {
    if reference.language != Language::Cfml {
        return None;
    }
    let (scope, rest) = receiver.split_once('.')?;
    if rest.is_empty() {
        return None;
    }
    let scope = match scope.to_ascii_lowercase().as_str() {
        "variables" => CfmlScope::Variables,
        "this" => CfmlScope::This,
        "local" => CfmlScope::Local,
        "arguments" => CfmlScope::Arguments,
        _ => return None,
    };
    Some((scope, rest))
}

/// The C# keyword type (`string`, `int`, …) a local or parameter named
/// `receiver_name` is declared with between the enclosing scope's start and
/// the call, as [`infer_local_receiver_type`] scans (KEEP-RUST, W3-05c).
fn csharp_keyword_local_type(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    // The file's `split('\n')` segments, a `\r` before each newline dropped,
    // read through its line index rather than collected for each call.
    let facts = context.source_facts(&reference.file_path)?;
    let count = facts.lines().raw_line_count();
    let line = |i: usize| facts.raw_line(i).unwrap_or("").trim_end_matches('\r');
    let call_idx = ((reference.line - 1).max(0) as usize).min(count - 1);
    let start_idx = (enclosing_scope_start_line(reference, context) - 1).max(0) as usize;
    // The pattern writes the receiver followed, past whitespace, by `=`, `;`,
    // `,` or `)`: only such a line can match, and most calls have none.
    let mut candidates = (start_idx..=call_idx)
        .rev()
        .filter(|&i| line(i).len() <= 10_000 && writes_before_terminator(line(i), receiver_name))
        .peekable();
    candidates.peek()?;
    let pattern = context.compiled_regex(&format!(
        r"(?-u:\b)(string|object|int|long|short|byte|bool|char|double|float|decimal|uint|ulong|ushort|sbyte)\??\s+{}(?-u:\b)\s*[=;,)]",
        regex_escape(receiver_name)
    ))?;
    candidates.find_map(|i| pattern.captures(line(i)).map(|caps| caps[1].to_string()))
}

/// Span end of `node`, falling back to its start when `end_line` was not
/// recorded — the same convention [`enclosing_scope_start_line`] applies.
fn span_end_line(node: &Node) -> i64 {
    if node.end_line != 0 {
        node.end_line
    } else {
        node.start_line
    }
}

/// Second chance for a receiver that is a CLASS FIELD rather than a local
/// (#1566, ESM only).
///
/// [`enclosing_scope_start_line`] bounds the backward scan to the enclosing
/// FUNCTION or METHOD, so a field declared above a method is structurally
/// unreachable from a call inside it. This reads the field's OWN declaration
/// line instead: the tightest enclosing class-like node spanning the call, then
/// its `Property`/`Field` member of the receiver's name, then the existing
/// [`local_receiver_type_patterns`] applied to that single line.
///
/// Deliberately a bounded NODE lookup, not a widened scan window. The window
/// scan takes the nearest match ABOVE the call, so a class-wide window would
/// prefer a sibling method's `const conn = new Wrong()` over the field —
/// precisely the cross-method leak [`enclosing_scope_start_line`] exists to
/// prevent. Reading one line that lies outside every method body cannot leak.
///
/// Only ever turns inference `None` into `Some`: the caller reaches this after
/// the function-scope scan already declined, so no currently-succeeding
/// inference can change. The recovered type is still subject to
/// [`is_receiver_type_bound_at_call_site`], so an unbound one (a built-in
/// `Map`) is refused rather than resolved.
fn infer_class_field_receiver_type(
    receiver_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    if !is_esm_language(reference.language) {
        return None;
    }

    let in_file = context.get_nodes_in_file_shared(&reference.file_path);
    let enclosing = in_file
        .iter()
        .filter(|n| {
            matches!(
                n.kind,
                NodeKind::Class | NodeKind::Struct | NodeKind::Interface
            ) && n.language == reference.language
                && n.start_line <= reference.line
                && span_end_line(n) >= reference.line
        })
        .max_by_key(|n| n.start_line)?;

    let want = format!("{}::{}", enclosing.qualified_name, receiver_name);
    let field = in_file.iter().find(|n| {
        matches!(n.kind, NodeKind::Property | NodeKind::Field)
            && n.name == receiver_name
            && n.qualified_name == want
            && n.language == reference.language
    })?;
    // The answer reads the field's declaration line alone, so the file's
    // facts remember it per (class, field): the patterns compiled for the
    // receiver's name run once per field, not once per call (W7-24 cost,
    // OD-B73). Compiled only for a field the call's class declares: the
    // answer is the same, and most receivers are none (W5-08).
    let field_line = field.start_line;
    let language = reference.language;
    let facts = context.source_facts(&reference.file_path)?;
    facts.class_field_type(&enclosing.id, receiver_name, |facts| {
        let escaped = regex_escape(receiver_name);
        let patterns = local_receiver_type_patterns_tagged(language, &escaped);
        if patterns.is_empty() {
            return None;
        }
        let line = facts
            .raw_line((field_line - 1).max(0) as usize)?
            .trim_end_matches('\r');
        if line.len() > 10_000 {
            return None;
        }
        for (re, check) in &patterns {
            if let Some(caps) = re.captures(line) {
                if let (Some(whole), Some(m)) = (caps.get(0), caps.get(1)) {
                    if !check.passes(line, whole, m) {
                        continue;
                    }
                    // A namespace's member as a field's annotation (`x:
                    // lib.Cache`) is read only for a local or parameter, which
                    // keeps the namespace for the import (G24): the field's
                    // reading stays as it was, no type.
                    if is_namespace_member_annotation(whole.as_str(), m.as_str()) {
                        continue;
                    }
                    if let Some(ty) = normalize_inferred_type_name(m.as_str()) {
                        return Some(ty);
                    }
                }
            }
        }
        None
    })
}

/// Whether a TS receiver-pattern match is an annotation (`x: …`, not `x =
/// new …`) whose type starts lowercase: a namespace's member (`lib.Cache`).
pub(crate) fn is_namespace_member_annotation(whole: &str, capture: &str) -> bool {
    capture.starts_with(|c: char| !c.is_ascii_uppercase())
        && !whole.contains('=')
        && whole.contains(':')
}

/// Resolve a JS/TS `this.<field>.<method>()` exclusively through the field's
/// declaration on the enclosing class. Unproven/builtin/ambiguous types remain
/// unresolved rather than falling through to receiver-name heuristics. An ES
/// private field (`#items`) is a name of its own: it never reads a public
/// `items` declaration, nor the reverse (#1987).
fn match_ts_this_field_call(
    field: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    element: bool,
) -> Option<ResolvedRef> {
    if !is_ts_field_name(field) {
        return None;
    }
    let written = context.get_node_by_id_shared(&reference.from_node_id)?;
    // An arrow member of an object literal written in a method has that
    // method's `this` (upstream #2363).
    let caller = crate::object_owners::this_scope_caller(written, context);
    let (owner_qualified, _) = caller.qualified_name.rsplit_once("::")?;
    let owner_name = owner_qualified.rsplit("::").next()?;
    let owners = nodes_named(context, owner_name)
        .into_iter()
        .filter(|node| {
            node.file_path == reference.file_path
                && same_language_family(node.language, reference.language)
                && matches!(node.kind, NodeKind::Class | NodeKind::Component)
                && node.qualified_name == owner_qualified
        })
        .collect::<Vec<_>>();
    if owners.len() != 1 {
        return None;
    }
    let owner = &owners[0];
    let facts = context.source_facts(&owner.file_path)?;
    let declaration = facts.ts_field_declaration(&owner.id, field, |facts| {
        scan_ts_field_declaration(facts, owner, field, context)
    })?;
    // `this.<field>[k].<method>()` calls the element's type: what the field's
    // declaration writes for it, or nothing; a type parameter of the
    // declaring class names no type (`class Store<Item> { items: Item[] }`),
    // whatever project class shares its name (upstream `449eefa7`).
    let declaration = if element {
        let held = declaration
            .element
            .as_ref()
            .filter(|_| !declaration.value_type)
            .filter(|held| !crate::ts_typed_receivers::ts_type_parameter(owner, held, context))?;
        TsFieldDeclaration {
            value_type: false,
            type_name: held.clone(),
            array: false,
            element: None,
        }
    } else {
        declaration
    };

    if declaration.value_type {
        let value_name = declaration.type_name.rsplit('.').next().unwrap_or_default();
        let holders = prefer_call_site_file(nodes_named(context, value_name), &reference.file_path);
        for holder in holders.into_iter().filter(|node| {
            matches!(node.kind, NodeKind::Constant | NodeKind::Variable)
                && same_language_family(node.language, reference.language)
        }) {
            if let Some(resolved) = resolve_object_literal_member(
                &holder,
                method_name,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
            ) {
                return Some(resolved);
            }
        }
        return None;
    }

    let written_name = declaration.type_name.rsplit('.').next().unwrap_or_default();
    if !written_name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_uppercase())
    {
        return None;
    }
    // The class the call's file imports under the written type, under its
    // own name, is the field's (upstream #2641): the field is the calling
    // class's own, written in the call's file.
    use crate::ts_typed_receivers::TsImportBinding;
    let (type_name, imported) = match crate::ts_typed_receivers::ts_call_type_binding(
        &declaration.type_name,
        reference,
        context,
    ) {
        // An element's type, or one read through the import alone, is the
        // bound declaration (B-TS3).
        TsImportBinding::Declared { name, file }
            if element
                || crate::ts_typed_receivers::read_through_the_import(
                    &declaration.type_name,
                    &name,
                ) =>
        {
            return es_method_on_declaration(
                &name,
                method_name,
                &file,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
            );
        }
        TsImportBinding::Declared { name, file } => (name, Some(file)),
        TsImportBinding::Statement { .. } => return None,
        // An element's type from outside the project is no project class;
        // nor is one the file neither imports nor declares, under its head
        // or its last name, however many files declare one (#1566).
        TsImportBinding::Outside if element => return None,
        TsImportBinding::Unbound
            if element
                && !is_receiver_type_bound_at_call_site(
                    declaration.type_name.split('.').next().unwrap_or_default(),
                    reference,
                    context,
                )
                && !is_receiver_type_bound_at_call_site(written_name, reference, context) =>
        {
            return None;
        }
        TsImportBinding::Unbound | TsImportBinding::Outside => (written_name.to_string(), None),
    };
    resolve_method_on_type(
        &type_name,
        method_name,
        reference,
        context,
        0.85,
        ResolvedBy::InstanceMethod,
        imported.as_deref(),
        0,
    )
}

/// A public (`mailer`) or ES private (`#mailer`) class field name.
fn is_ts_field_name(field: &str) -> bool {
    match field.strip_prefix('#') {
        Some(private) => {
            !private.is_empty()
                && private
                    .chars()
                    .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '$'))
        }
        None => is_word(field),
    }
}

/// `this.#field.method` → (`#field`, `method`): upstream's
/// `/^this\.(#[\w$]+)\.(\w+)$/` (#1987).
fn split_private_this_field_call(name: &str) -> Option<(&str, &str)> {
    let (field, method) = name.strip_prefix("this.")?.split_once('.')?;
    (field.starts_with('#') && is_ts_field_name(field) && is_word(method))
        .then_some((field, method))
}

/// The first declaration of `field` on the enclosing class's own lines of the
/// comment-free source. Inside a method body only a `this.<field>` assignment
/// counts (`this.mailer = new Mailer()` in a constructor) — a method-local
/// parameter or variable of the same name is not the field — while a
/// constructor's parameter properties (`constructor(private mailer: Mailer)`)
/// read like class-level declarations.
pub(crate) fn scan_ts_field_declaration(
    facts: &SourceFacts,
    owner: &Node,
    field: &str,
    context: &dyn ResolutionContext,
) -> Option<TsFieldDeclaration> {
    let member_prefix = format!("{}::", owner.qualified_name);
    let owner_members = context
        .get_nodes_in_file_shared(&owner.file_path)
        .into_iter()
        .filter(|node| {
            matches!(node.kind, NodeKind::Method | NodeKind::Function)
                && node.qualified_name.starts_with(&member_prefix)
        })
        .collect::<Vec<_>>();
    let (code, lines) = facts.ts_comment_free();
    let start = owner.start_line.saturating_sub(1) as usize;
    let end = (owner.end_line.max(owner.start_line) as usize).min(lines.line_count());
    for index in start..end {
        let line = lines.line(code, index);
        // Every declaration pattern spells the field literally.
        if line.len() > 10_000 || !line.contains(field) {
            continue;
        }
        let source_line = (index + 1) as i64;
        let this_only = owner_members
            .iter()
            .find(|member| {
                source_line >= member.start_line
                    && source_line <= member.end_line.max(member.start_line)
            })
            .is_some_and(|member| {
                !(member.name == "constructor" && declares_parameter_property(line, field))
            });
        if let Some(mut declaration) = ts_field_on_line(line, field, this_only) {
            // A type that goes on below with `| Other[]` holds no one element
            // type (upstream `tsFieldRead`, `449eefa7`).
            if declaration.element.is_some() {
                let below = (index + 1..lines.line_count())
                    .map(|row| lines.line(code, row))
                    .take_while(|row| row.trim_start().starts_with(['|', '&']))
                    .collect::<Vec<_>>()
                    .join(" ");
                if crate::ts_typed_receivers::joins_another_type(&below) {
                    declaration.element = None;
                }
            }
            return Some(declaration);
        }
    }
    None
}

/// The declaration patterns, tried in order after a whole-token occurrence of
/// the field: `field: typeof Value` (the type OF a value — tried first, or the
/// declared-type pattern would capture the word `typeof`), a declared type
/// `field?: Mailer` (the capture stops at `<`, `[` or `|`, so a generic or
/// union yields its head), and an initializer `field = new Mailer()`.
fn ts_field_patterns() -> &'static [(Regex, bool); 3] {
    static PATTERNS: OnceLock<[(Regex, bool); 3]> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            (
                Regex::new(r"^\s*[?!]?\s*:\s*(?:readonly\s+)?typeof\s+([A-Za-z_$][\w.$]*)")
                    .expect("typeof field pattern"),
                true,
            ),
            (
                Regex::new(r"^\s*[?!]?\s*:\s*(?:readonly\s+)?([A-Za-z_$][\w.$]*)")
                    .expect("declared field pattern"),
                false,
            ),
            (
                Regex::new(r"^\s*=\s*new\s+([A-Za-z_$][\w.$]*)")
                    .expect("initialized field pattern"),
                false,
            ),
        ]
    })
}

/// The first declaration of `field` on one line, pattern by pattern as the
/// upstream field regexes would find it. The field must be a whole `[\w$#]`
/// token — the `(?<![\w$#])` lookbehind of upstream v1.6.1 — so a public
/// `items` never matches `#items` (#1987); with `this_only`, it must also be
/// written `this.<field>`. KEEP-RUST: a field ending in `$` (`users$`) is a
/// whole token too, where upstream's trailing `\b` rejects it.
fn ts_field_on_line(line: &str, field: &str, this_only: bool) -> Option<TsFieldDeclaration> {
    let is_token = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$' | '#');
    let ends = line
        .match_indices(field)
        .filter(|(at, _)| {
            let before = &line[..*at];
            !before.chars().next_back().is_some_and(is_token)
                && !line[at + field.len()..]
                    .chars()
                    .next()
                    .is_some_and(is_token)
                && (!this_only
                    || before
                        .strip_suffix("this.")
                        .is_some_and(|rest| !rest.chars().next_back().is_some_and(is_token)))
        })
        .map(|(at, _)| at + field.len())
        .collect::<Vec<_>>();
    ts_field_patterns()
        .iter()
        .find_map(|(pattern, value_type)| {
            ends.iter().find_map(|&end| {
                pattern
                    .captures(&line[end..])
                    .and_then(|captures| captures.get(1))
                    .map(|capture| {
                        let rest = &line[end + capture.end()..];
                        TsFieldDeclaration {
                            value_type: *value_type,
                            type_name: capture.as_str().to_string(),
                            array: !*value_type && crate::ts_typed_receivers::is_array_suffix(rest),
                            element: (!*value_type)
                                .then(|| {
                                    crate::ts_typed_receivers::field_element_type(
                                        capture.as_str(),
                                        rest,
                                    )
                                })
                                .flatten(),
                        }
                    })
            })
        })
}

/// Whether a constructor line declares `field` as a parameter property
/// (`private readonly mailer: Mailer`). A private name is never one.
fn declares_parameter_property(line: &str, field: &str) -> bool {
    static PARAMETER_PROPERTY: OnceLock<Regex> = OnceLock::new();
    PARAMETER_PROPERTY
        .get_or_init(|| {
            Regex::new(
                r"\b(?:public|protected|private|readonly)(?:\s+(?:public|protected|private|readonly))*\s+([\w$]+)",
            )
            .expect("parameter property pattern")
        })
        .captures_iter(line)
        .any(|captures| captures.get(1).is_some_and(|name| name.as_str() == field))
}

/// Is the inferred receiver type `type_name` BOUND at the call site (#1566)?
///
/// A built-in receiver (`new Map<string, string>()`) normalizes to a bare type
/// name that some unrelated project file may also declare. Resolving a method on
/// it then fabricates an edge — and does so through a SUCCESSFUL typed path when
/// that file happens to declare a same-named method, so refusing only after
/// typed resolution FAILS would miss the worst case.
///
/// Two indexed reads answer the question for the [`ESM_LANGUAGES`] family, where
/// cross-file visibility requires an explicit import:
/// 1. a same-file declaration that binds the name ([`declares_type_name`]), or
/// 2. an import mapping whose `local_name` is that name.
///
/// Reading the IMPORTING file's `local_name` means a barrel `export *` chain
/// needs no specifier resolution. Existence is deliberately NOT the test: a
/// project `class Map` in an unimported file exists and must still not hijack.
///
/// Known limit: a type made global by an ambient `.d.ts` declaration and used
/// without an import reads as unbound and is refused. That yields a MISSING
/// edge, not a false one.
///
/// [`ESM_LANGUAGES`]: crate::types::ESM_LANGUAGES
pub(crate) fn is_receiver_type_bound_at_call_site(
    type_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if context
        .get_nodes_in_file_shared(&reference.file_path)
        .iter()
        .any(|n| n.name == type_name && declares_type_name(n.kind))
    {
        return true;
    }
    context
        .get_import_mappings(&reference.file_path, reference.language)
        .iter()
        .any(|m| m.local_name == type_name)
}

/// True when a Lua/Luau `receiver:Capitalized` annotation match is really a
/// method call (`lg:Log()`, `lg:Log"s"`, `lg:Log{t}`, or a longer `lg:Log.More`
/// token the annotation regex stopped short of), which must NOT be read as a type
/// annotation (#1124). Reproduces upstream's `(?![\w.]|\s*[({"'\[])` look-ahead in
/// code, since the `regex` crate has no look-ahead. `capture_end` is the byte
/// offset just past the captured type on `line`.
fn lua_annotation_is_method_call(line: &str, capture_end: usize) -> bool {
    let rest = &line[capture_end..];
    if let Some(next) = rest.chars().next() {
        if next.is_alphanumeric() || next == '_' || next == '.' {
            return true;
        }
    }
    let trimmed = rest.trim_start();
    trimmed
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '(' | '"' | '\'' | '[' | '{'))
}

/// The PHP `$this->prop->method()` receiver shape — encoded by the extractor as
/// `this->prop.method` (a SINGLE property segment, no `()`). Matches the upstream
/// `PHP_PROP_SHAPE = /^this->\w+\.\w+$/` (`index.ts:47`). Deeper chains
/// (`this->a->b.method`) and non-`this` receivers do NOT match, so they stay
/// unlinked exactly as before.
pub(crate) fn is_php_property_receiver_shape(name: &str) -> bool {
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    SHAPE
        .get_or_init(|| Regex::new(r"^this->\w+\.\w+$").expect("php prop shape re"))
        .is_match(name)
}

/// Capture form of the PHP property receiver shape: `^(this->\w+)\.(\w+)$` —
/// group 1 the `this->prop` receiver, group 2 the method (`phpThisPropMatch`,
/// `name-matcher.ts:1477`).
fn php_this_prop_call_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(this->\w+)\.(\w+)$").expect("php this-prop call re"))
}

/// Patterns that recover a PHP class property's declared type for a `$this->prop`
/// receiver (`phpPropertyTypePatterns`, `name-matcher.ts:1367-1384`). Deliberately
/// NOT `local_receiver_type_patterns`: only PROPERTY-shaped declarations qualify —
/// a modifier-prefixed typed declaration (covering both a typed property
/// `private ?Foo $prop;` and a promoted constructor parameter
/// `private readonly Foo $prop`), and the pseudoconstructor assignment
/// `$this->prop = new Foo(...)`. A bare `X $prop` parameter or `$prop = new X()`
/// local elsewhere in the file must NOT match — those variables can never alias
/// `$this->prop`. Union-typed properties (`Foo|Bar $prop`) yield no match and thus
/// no edge (silent beats wrong). The classic untyped-property-assigned-in-constructor
/// shape is handled by `infer_php_assigned_property_type` instead. `escaped_prop`
/// is already regex-escaped; the type is captured in group 1.
fn php_property_type_patterns(escaped_prop: &str) -> Vec<Regex> {
    let build = |src: String| Regex::new(&src).ok();
    [
        // private readonly ?Foo $prop  (typed property / promoted ctor param)
        format!(
            r"\b(?:(?:private|protected|public|readonly|static|final)(?:\(set\))?\s+)+\??([A-Za-z_\\][\w\\]*)\s+&?\${escaped_prop}\b"
        ),
        // $this->prop = new Foo()
        format!(r"\$this->{escaped_prop}\b\s*=\s*new\s+([A-Za-z_\\][\w\\]*)"),
    ]
    .into_iter()
    .filter_map(build)
    .collect()
}

/// Second-chance typing for a PHP `$this->prop` receiver whose property
/// declaration carries no static type (classic pre-7.4 style): find the
/// `$this->prop = $var` assignment, then recover `$var`'s type from its own
/// declaration WITHIN the assignment's function — the constructor's (possibly
/// multi-line) parameter list, a typed setter's parameter, or a `= new X()`
/// local. The backward scan stops at the enclosing `function` line (checked for a
/// match first — a single-line `__construct(Foo $var) { ... }` carries the typed
/// parameter itself), so a same-named variable in another method can never type
/// the property. Ports `inferPhpAssignedPropertyType` (`name-matcher.ts:1396-1445`).
fn infer_php_assigned_property_type(
    prop: &str,
    escaped_prop: &str,
    lines: &[&str],
    call_idx: usize,
    context: &dyn ResolutionContext,
) -> Option<String> {
    // Compiled only once a line writes `$this->prop =` and then a `$`.
    let compiled: OnceCell<Arc<Vec<(Regex, PatternCheck)>>> = OnceCell::new();
    let property = format!("this->{prop}");
    let assign_at = |i: usize| -> Option<String> {
        let line = lines.get(i)?;
        if line.len() > 10_000 || !writes_assignment_of(line, &property, "$") {
            return None;
        }
        compiled
            .get_or_init(|| {
                context.compiled_patterns(&format!("php-assignment:{escaped_prop}"), &|| {
                    Regex::new(&format!(r"\$this->{escaped_prop}\b\s*=\s*\$(\w+)\b"))
                        .ok()
                        .map(|re| (re, PatternCheck::None))
                        .into_iter()
                        .collect()
                })
            })
            .first()?
            .0
            .captures(line)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
    };

    // The assignment is position-independent relative to the call — nearest-
    // backward first, then sweep forward, same order as the componentScoped scan.
    let mut assign_idx: Option<usize> = None;
    let mut var_name: Option<String> = None;
    for i in (0..=call_idx.min(lines.len().saturating_sub(1))).rev() {
        if let Some(v) = assign_at(i) {
            assign_idx = Some(i);
            var_name = Some(v);
            break;
        }
    }
    if var_name.is_none() {
        for i in (call_idx + 1)..lines.len() {
            if let Some(v) = assign_at(i) {
                assign_idx = Some(i);
                var_name = Some(v);
                break;
            }
        }
    }
    let (assign_idx, var_name) = (assign_idx?, var_name?);

    let var_patterns = local_receiver_type_patterns(Language::Php, &regex_escape(&var_name));
    static FUNCTION_RE: OnceLock<Regex> = OnceLock::new();
    let function_re =
        FUNCTION_RE.get_or_init(|| Regex::new(r"\bfunction\b").expect("php function re"));
    for i in (0..=assign_idx).rev() {
        let line = lines[i];
        if line.len() <= 10_000 {
            for (re, _) in &var_patterns {
                if let Some(caps) = re.captures(line) {
                    if let Some(m) = caps.get(1) {
                        if let Some(ty) = normalize_inferred_type_name(m.as_str()) {
                            return Some(ty);
                        }
                    }
                }
            }
        }
        if function_re.is_match(line) {
            break;
        }
    }
    None
}

/// Infer a PHP `$this->prop` receiver's DECLARED type from PROPERTY-shaped
/// declarations only (the PHP `$this->prop` branch of `inferLocalReceiverType`,
/// `name-matcher.ts:1283-1359`). `receiver_with_prefix` is the raw `this->prop`
/// receiver; the `this->` prefix is stripped, and the scan widens to the WHOLE
/// FILE (the property/ctor declaration lives outside the calling method), unlike
/// the scope-bounded `infer_local_receiver_type`. Only `php_property_type_patterns`
/// are consulted (a same-named local/param can never mistype the property); when
/// no property-shaped declaration matches, the classic-ctor assignment
/// second-chance (`infer_php_assigned_property_type`) runs. Returns `None` when
/// the type can't be recovered → the caller produces NO edge (never guessed).
fn infer_php_property_receiver_type(
    receiver_with_prefix: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let prop = receiver_with_prefix.strip_prefix("this->")?;
    let escaped = regex_escape(prop);
    // Compiled only once a line could match one: `… ?Foo $prop` writes the
    // property after whitespace, `$this->prop = new Foo` its assignment.
    let compiled: OnceCell<Arc<Vec<(Regex, PatternCheck)>>> = OnceCell::new();
    let property = format!("this->{prop}");
    let may_declare = |line: &str| {
        writes_typed_variable(line, prop) || writes_assignment_of(line, &property, "new")
    };
    let source = context.read_file(&reference.file_path)?;
    let lines: Vec<&str> = source
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let call_idx = ((reference.line - 1).max(0) as usize).min(lines.len() - 1);

    for line in &lines {
        // A generated/minified line is not where a human declaration lives, and
        // regexing multi-KB text per ref is pure waste — skip it.
        if line.len() > 10_000 || !may_declare(line) {
            continue;
        }
        let patterns = compiled.get_or_init(|| {
            context.compiled_patterns(&format!("php-property:{escaped}"), &|| {
                php_property_type_patterns(&escaped)
                    .into_iter()
                    .map(|re| (re, PatternCheck::None))
                    .collect()
            })
        });
        for (re, _) in patterns.iter() {
            if let Some(caps) = re.captures(line) {
                if let Some(m) = caps.get(1) {
                    if let Some(ty) = normalize_inferred_type_name(m.as_str()) {
                        return Some(ty);
                    }
                }
            }
        }
    }

    // Classic pre-7.4 untyped-property-assigned-in-constructor second chance.
    infer_php_assigned_property_type(prop, &escaped, &lines, call_idx, context)
}

/// Try to resolve by method name on a class/object (`matchMethodCall`,
/// `name-matcher.ts:930-1133`).
///
/// Local-variable / typed-parameter receiver-type inference (#1108/#1125) runs
/// first: C++ keeps its dedicated inferrer (header scan + `auto`), every other
/// language uses the shared source-based `infer_local_receiver_type`. Java/Kotlin
/// then also try field-receiver inference (name-matcher.ts:975-996). All validate
/// the method via `resolve_method_on_type` so a wrong inference yields no edge.
/// Strategies 1-3 (direct class match, capitalized receiver, receiver-overlap
/// scoring) then cover the remaining instance-method edges, each preferring the
/// call site's own file among same-named candidates (#1079).
pub fn match_method_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // PHP property receiver: `$this->prop->method()` reaches the resolver as
    // `this->prop.method` (extractor records the receiver's raw text, leading `$`
    // stripped). Resolve it EXCLUSIVELY through declared-type inference +
    // resolve_method_on_type — the name-similarity strategies below must NEVER see
    // this shape, so a property whose type can't be recovered stays unlinked
    // rather than guessed. Returns unconditionally (`Some` or `None`), mirroring
    // the upstream `phpThisPropMatch` early return (name-matcher.ts:1475-1500).
    if reference.language == Language::Php {
        if let Some(caps) = php_this_prop_call_re().captures(&reference.reference_name) {
            let receiver = caps.get(1)?.as_str();
            let php_method = caps.get(2)?.as_str();
            let inferred = infer_php_property_receiver_type(receiver, reference, context)?;
            return resolve_method_on_type(
                &inferred,
                php_method,
                reference,
                context,
                0.9,
                ResolvedBy::InstanceMethod,
                imported_fqn_of(&inferred, reference, context).as_deref(),
                0,
            );
        }
    }

    // A TS/JS call through an ES private field of the enclosing class —
    // `this.#items.add()`, emitted as `this.#items.add` (#1987) — resolves
    // exactly like `this.<field>` below (#1496). `#` is outside the dotted
    // receiver grammar, so the shape is matched here.
    if is_js_ts(reference.language)
        && let Some((field, method)) = split_private_this_field_call(&reference.reference_name)
    {
        return match_ts_this_field_call(field, method, reference, context, false);
    }

    // An element of a field, `this.listeners[type].push()`, emitted as
    // `this.listeners[].push`: the element type the field's declaration
    // writes, or nothing (upstream `449eefa7`).
    if is_js_ts(reference.language)
        && let Some((field, method)) =
            crate::ts_typed_receivers::split_this_element_call(&reference.reference_name)
    {
        return match_ts_this_field_call(field, method, reference, context, true);
    }

    let parsed = parse_method_call(&reference.reference_name, reference.language)?;
    let (object_or_class, method_name) = parsed;

    // A Go call through a two-hop field chain, `s.db.CreateItem()`, recorded
    // by its last receiver segment (`db.CreateItem`, KEEP-RUST #1496): it
    // resolves through the field's declared type, or not at all (upstream
    // #1276, #2361).
    if let Some((base, field)) =
        crate::go_packages::go_call_chain(reference, &object_or_class, &method_name, context)
    {
        return crate::go_packages::go_field_chain_call(
            &base,
            &field,
            &method_name,
            reference,
            context,
            0.85,
            ResolvedBy::InstanceMethod,
        );
    }

    // A Go variable named like a standard-library package resolves by its
    // declaration alone: the resolver let it past the package list only as a
    // parameter or local that can hold a project value (upstream #2489).
    if reference.language == Language::Go
        && is_dot_call(&reference.reference_name)
        && crate::resolver::is_go_stdlib_package(&object_or_class)
        && let Some(local) = crate::go_packages::go_local_decl(&object_or_class, reference, context)
    {
        return crate::go_packages::go_local_value(&object_or_class, &local, reference, context)
            .and_then(|value| {
                crate::go_packages::match_go_stdlib_named_local_call(
                    &object_or_class,
                    &method_name,
                    &value,
                    reference,
                    context,
                )
            });
    }

    // A Go call through a variable or constant its package declares at the
    // top level, in this file or another, is read by that declaration
    // (upstream #2667).
    if reference.language == Language::Go
        && is_dot_call(&reference.reference_name)
        && !object_or_class.contains('.')
        && let Some(package_value) = crate::go_packages::match_go_package_value_call(
            &object_or_class,
            &method_name,
            reference,
            context,
        )
    {
        return package_value;
    }

    // Rust call through one field of the enclosing type — emitted as
    // `self.<field>.<method>`. This branch is exclusive: a missing, external,
    // generic, container, or ambiguous field type must stay unresolved rather
    // than reaching the receiver-name heuristics below.
    if reference.language == Language::Rust {
        if let Some(field) = object_or_class.strip_prefix("self.") {
            return match_rust_self_field_call(field, &method_name, reference, context);
        }
        if object_or_class == "self" {
            return match_rust_self_call(&method_name, reference, context);
        }
    }

    if is_js_ts(reference.language) {
        if let Some(field) = object_or_class.strip_prefix("this.") {
            return match_ts_this_field_call(field, &method_name, reference, context, false);
        }
    }

    // Lua table functions carry the stable qualified form `Table::method`,
    // while calls may use either `Table.method()` or `Table:method()`. Resolve
    // that exact table member before receiver-type heuristics; an ambiguous
    // exact qualified name stays unresolved instead of falling through to a
    // same-named global guess.
    if matches!(reference.language, Language::Lua | Language::Luau) {
        let want = format!("{object_or_class}::{method_name}");
        let exact = nodes_named(context, &method_name)
            .into_iter()
            .filter(|candidate| {
                candidate.language == reference.language
                    && matches!(candidate.kind, NodeKind::Function | NodeKind::Method)
                    && candidate.qualified_name == want
            })
            .collect::<Vec<_>>();
        if !exact.is_empty() {
            let same_file = exact
                .iter()
                .filter(|candidate| candidate.file_path == reference.file_path)
                .collect::<Vec<_>>();
            let target = if same_file.len() == 1 {
                Some(same_file[0])
            } else if same_file.is_empty() && exact.len() == 1 {
                exact.first()
            } else {
                None
            };
            return target.map(|target| {
                ResolvedRef::new(
                    reference.clone(),
                    target.id.clone(),
                    0.95,
                    ResolvedBy::InstanceMethod,
                )
            });
        }
    }

    // A Dart call through a type's name is to that type's own member, or to
    // nothing in the project (upstream #2380): the static constant a call
    // through the type invokes (#2367) among them.
    if reference.language == Language::Dart
        && is_dot_call(&reference.reference_name)
        && let Some(own) = crate::dart_members::match_dart_type_member_call(
            &object_or_class,
            &method_name,
            reference,
            context,
        )
    {
        return own;
    }

    // Receiver-type inference (#1108/#1125): only for a simple `obj.method` /
    // `obj:method` (Lua) / `obj$method` (R) shape — a `Class::method` colon-call
    // is not an instance call. C++ uses its dedicated inferrer; every other
    // language uses the shared source-based inferrer.
    if is_inferable_receiver_call(&reference.reference_name, reference.language) {
        // A Go local bound from a type assertion calls a method of the type
        // Go finds for it, or nothing the project declares: `flusher.Flush()`
        // after `flusher, ok := w.(http.Flusher)` went to a project type
        // named after it (upstream #2478).
        if reference.language == Language::Go
            && let Some(asserted) =
                crate::go_packages::go_receiver_decl(&object_or_class, reference, context).asserted
        {
            return asserted.and_then(|asserted| {
                resolve_method_on_type(
                    &asserted.name,
                    &method_name,
                    reference,
                    context,
                    0.9,
                    ResolvedBy::InstanceMethod,
                    Some(&asserted.dir),
                    0,
                )
            });
        }
        let mut cpp_declaration = CppReceiverDeclaration::default();
        // A CFML type as its declaration writes it: the component path tells
        // same-named components apart (W4-CF-02); a Go one, the package
        // declaring it (W4-GO-01).
        let mut cfml_written: Option<String> = None;
        let mut go_written: Option<String> = None;
        // A TS/JS one, whose import says which of several same-named
        // classes it is (upstream #2641).
        let mut ts_written: Option<String> = None;
        // A Go call of a standard method name — `String`, `Error`, `Len`,
        // `Lock` — on a plain variable: a name nearly every type carries, so
        // the call says nothing of the receiver's type.
        let go_std = reference.language == Language::Go
            && is_dot_call(&reference.reference_name)
            && !object_or_class.contains('.')
            && is_std_method_name(Language::Go, &method_name);
        let mut inferred = if reference.language == Language::Cpp {
            infer_cpp_receiver_type(
                &object_or_class,
                reference,
                context,
                0,
                Some(&mut cpp_declaration),
            )
        } else {
            // The field lookup runs ONLY where the function-scope scan declined,
            // so it can add an inference but never change one (#1566, ESM only).
            infer_local_receiver_declaration(&object_or_class, reference, context)
                .map(|(name, written)| {
                    if reference.language == Language::Cfml {
                        cfml_written = Some(written);
                    } else if reference.language == Language::Go {
                        go_written = Some(written);
                    } else if crate::ts_typed_receivers::is_esm_family(reference.language) {
                        ts_written = Some(written);
                    }
                    name
                })
                .or_else(|| infer_class_field_receiver_type(&object_or_class, reference, context))
                // A pytest test's parameter is what its fixture returns:
                // flaskbb's `cli_runner.invoke(…)` is click's `CliRunner`, not
                // the project's one `invoke` (upstream #2228).
                .or_else(|| {
                    (reference.language == Language::Python)
                        .then(|| {
                            crate::python_values::python_fixture_return_type(
                                &object_or_class,
                                reference,
                                context,
                            )
                        })
                        .flatten()
                })
        };
        // A data member the classes the caller may be in declare with
        // different types gives no edge, nor a guess by the receiver's name.
        if reference.language == Language::Cpp && cpp_declaration.ambiguous {
            return None;
        }
        // A C++ receiver the calling function or its class declares calls a
        // member of the class C++ name lookup finds for its type, not of any
        // class sharing the type's last name (upstream #2493).
        if reference.language == Language::Cpp {
            match crate::cpp_receivers::match_cpp_declared_type_call(
                &object_or_class,
                &method_name,
                &cpp_declaration,
                reference,
                context,
            ) {
                crate::cpp_receivers::CppTypedCall::Call(resolved) => return Some(resolved),
                crate::cpp_receivers::CppTypedCall::NoEdge => return None,
                crate::cpp_receivers::CppTypedCall::AsBefore => {}
            }
        }
        // A call through a module-level instance of this file, `_svc =
        // SceneService()` at module scope, from a function: the method its
        // class has or inherits (upstream #2608), as a method value through
        // the same global reaches. Otherwise the call goes on to the
        // strategies below, as before.
        if inferred.is_none()
            && reference.language == Language::Python
            && reference.reference_kind == EdgeKind::Calls
            && is_dot_call(&reference.reference_name)
            && let Some(target) = crate::python_globals::global_receiver_call(
                &object_or_class,
                &method_name,
                reference,
                context,
            )
        {
            return Some(ResolvedRef::new(
                reference.clone(),
                target.id.clone(),
                0.9,
                ResolvedBy::InstanceMethod,
            ));
        }
        // A Go receiver's declaration in scope, as the scope reader finds it,
        // decides over the patterns, which scan back for the name without
        // block scope and can read another declaration of it (upstream
        // #2706): a slice, map, channel, function or interface literal type
        // has no project method, and only a type read there rules a call out
        // below. A standard method name says nothing of its receiver, so a
        // value a package from outside the project hands out (`ctx, cancel
        // := context.WithTimeout(…)`) has no project method (#2664).
        let mut go_declared: Option<String> = None;
        if reference.language == Language::Go && !object_or_class.contains('.') {
            let decl = crate::go_packages::go_receiver_decl(&object_or_class, reference, context);
            match decl.declared {
                Some(None) => return None,
                Some(Some(named)) => go_declared = Some(named),
                None => {
                    if go_std
                        && decl.asserted.is_none()
                        && crate::go_packages::go_local_decl(&object_or_class, reference, context)
                            .and_then(|local| local.from)
                            .is_some_and(|from| {
                                crate::go_packages::is_go_outside_package(
                                    &from,
                                    &reference.file_path,
                                    context,
                                )
                            })
                    {
                        return None;
                    }
                }
            }
        }
        // A field or property of the class around the call, or of one it
        // inherits, is its declared type (upstream #2171): Newtonsoft's
        // `_innerWriter.WriteValue(…)` is JsonWriter's.
        if inferred.is_none()
            && crate::member_types::is_member_typed_language(reference.language)
            && is_dot_call(&reference.reference_name)
        {
            inferred = crate::member_types::infer_member_receiver_type(
                &object_or_class,
                reference,
                context,
            );
            // A member of a built-in type (`string _name`, `int count`) has
            // no project method; a C# one keeps the project's extension
            // method for it (KEEP-RUST, W3-05c), unless the name is one the
            // keyword type declares itself.
            if let Some(keyword) = inferred
                .as_deref()
                .filter(|t| t.starts_with(|c: char| c.is_ascii_lowercase()))
            {
                if reference.language != Language::CSharp
                    || is_std_method_name(Language::CSharp, &method_name)
                {
                    return None;
                }
                return crate::csharp_extensions::extension_method_target(
                    keyword,
                    &method_name,
                    reference,
                    context,
                );
            }
        }
        // A C# local or parameter of a keyword type (`this string format`) is
        // an outside type as well: only the project's extension method for it
        // (KEEP-RUST, W3-05c; the scorer below no longer takes the method's
        // own words, upstream #2171).
        if inferred.is_none()
            && reference.language == Language::CSharp
            && is_dot_call(&reference.reference_name)
            && let Some(keyword) = csharp_keyword_local_type(&object_or_class, reference, context)
        {
            // `s.StartsWith(".")` is `string.StartsWith`, never a project
            // extension of that name (upstream #2171's standard names).
            if is_std_method_name(Language::CSharp, &method_name) {
                return None;
            }
            return crate::csharp_extensions::extension_method_target(
                &keyword,
                &method_name,
                reference,
                context,
            );
        }
        // A type parameter is its bound; with none, only `Object`'s methods.
        if let Some(type_name) = inferred.clone()
            && crate::member_types::is_member_typed_language(reference.language)
            && !nodes_named(context, &type_name)
                .iter()
                .any(|n| crate::kotlin_scope::is_method_owner_kind(n))
        {
            match crate::member_types::type_parameter_bound(&type_name, reference, context) {
                crate::member_types::TypeParameterBound::Unbounded => return None,
                crate::member_types::TypeParameterBound::Bound(bound) => inferred = Some(bound),
                crate::member_types::TypeParameterBound::NotParameter => {}
            }
        }
        if let Some(mut inferred) = inferred {
            // A TS/JS type the file imports is the declaration its import
            // binds, under that declaration's own name (`{ Runner as R }`, a
            // default import), in the file that declares it: of several
            // same-named classes, the one the file means (upstream #2641).
            // An import that ends at an import statement names no class.
            let mut ts_type_file: Option<String> = None;
            // Whether the type is read through the import alone (B-TS3): the
            // method is the bound declaration's or its chain's.
            let mut ts_bound_alone = false;
            // A TS annotation with brackets after the type (upstream #2639):
            // an array's own method on an array is the array's, which no
            // project class declares, where `distinctElements.find(…)` on
            // vscode's `ExplorerItem[]` reached `ExplorerItem.find`; any
            // other is called on an element under the array's name, as in
            // `d.forEach(d => d.dispose())`, so it takes the element's type.
            // Any other bracketed type reads as the type before it.
            if crate::ts_typed_receivers::is_esm_family(reference.language)
                && inferred.ends_with(']')
            {
                use crate::ts_typed_receivers::Bracketed;
                match crate::ts_typed_receivers::read_bracketed(
                    &inferred,
                    ts_written.as_deref().unwrap_or(&inferred),
                    &method_name,
                ) {
                    Bracketed::ArrayMethod => return None,
                    Bracketed::Element { written, name } => {
                        inferred = name;
                        ts_written = Some(written);
                    }
                    // One of a type's properties (`ed:
                    // IChatWidget['inputEditor']`) has the type that property
                    // is declared with, and it decides alone (upstream #2640).
                    Bracketed::Plain(name) => {
                        if let Some(answer) = crate::ts_typed_receivers::indexed_property_call(
                            &inferred,
                            &method_name,
                            reference,
                            context,
                        ) {
                            return answer;
                        }
                        inferred = name;
                    }
                }
            }
            if crate::ts_typed_receivers::is_esm_family(reference.language) {
                use crate::ts_typed_receivers::TsImportBinding;
                match crate::ts_typed_receivers::ts_call_type_binding(
                    ts_written.as_deref().unwrap_or(&inferred),
                    reference,
                    context,
                ) {
                    TsImportBinding::Declared { name, file } => {
                        ts_bound_alone = crate::ts_typed_receivers::read_through_the_import(
                            ts_written.as_deref().unwrap_or(&inferred),
                            &name,
                        );
                        inferred = name;
                        ts_type_file = Some(file);
                    }
                    TsImportBinding::Statement { .. } => return None,
                    TsImportBinding::Unbound | TsImportBinding::Outside => {}
                }
            }
            // #1566 — an inferred type the call site cannot SEE is not this
            // project's type: a built-in `Map` must never resolve onto a
            // same-named project class. Refuse before typed resolution runs, and
            // before Strategies 1/2/3 below, because the hijack arrives via a
            // typed-resolution SUCCESS as readily as via its failure.
            if is_esm_language(reference.language)
                && ts_type_file.is_none()
                && !is_receiver_type_bound_at_call_site(&inferred, reference, context)
            {
                return None;
            }
            // Java/Kotlin: the file's import pins WHICH same-named class (#314);
            // Go: the package declaring the type (#2323); TS/JS: the file
            // declaring the class the file imports (#2641); other languages
            // disambiguate by call-site file in resolve_method_on_type.
            let imported_fqn = if ts_type_file.is_some() {
                ts_type_file.clone()
            } else if matches!(reference.language, Language::Java | Language::Kotlin) {
                imported_fqn_of(&inferred, reference, context)
            } else if reference.language == Language::Go {
                // A type whose package is known calls only that package's
                // methods: one from outside the project, or one written
                // through a name two of the project's imports share, calls
                // none; one its project package's indexed files declare no
                // type node of (its file over `max_file_size`, say) only a
                // method the package declares on the name. Neither is
                // looked up by its name elsewhere.
                match crate::go_packages::go_declared_type_package(
                    go_written.as_deref(),
                    &reference.file_path,
                    context,
                ) {
                    crate::go_packages::GoDeclaredPackage::Unknown => None,
                    crate::go_packages::GoDeclaredPackage::Dir(dir) => Some(dir),
                    crate::go_packages::GoDeclaredPackage::Untyped { dir, name } => {
                        return crate::go_packages::go_untyped_receiver_method(
                            &name,
                            &method_name,
                            &dir,
                            reference,
                            context,
                            0.9,
                            ResolvedBy::InstanceMethod,
                        );
                    }
                    crate::go_packages::GoDeclaredPackage::NoProjectType => return None,
                }
            } else {
                None
            };
            // A Go receiver declared as a type from a package outside the
            // project (`var mu sync.Mutex`, `w http.ResponseWriter`), or as an
            // alias of one, calls that type's own method, never a same-named
            // project type's (upstream #2664, #2706).
            if go_declared.as_deref().is_some_and(|declared| {
                crate::go_packages::go_has_no_project_methods(declared, reference, context)
            }) {
                return None;
            }
            let typed = if reference.language == Language::Cfml {
                match crate::cfml_scope::typed_receiver_call(
                    cfml_written.as_deref().unwrap_or(&inferred),
                    &method_name,
                    reference,
                    context,
                ) {
                    crate::cfml_scope::TypedReceiverCall::Method(method) => Some(ResolvedRef::new(
                        reference.clone(),
                        method.id.clone(),
                        0.9,
                        ResolvedBy::InstanceMethod,
                    )),
                    // The receiver is one of the namesakes and nothing says
                    // which: a method picked by name below is a guess.
                    crate::cfml_scope::TypedReceiverCall::Ambiguous => return None,
                    crate::cfml_scope::TypedReceiverCall::Missing => None,
                }
            } else if ts_bound_alone && let Some(file) = ts_type_file.as_deref() {
                es_method_on_declaration(
                    &inferred,
                    &method_name,
                    file,
                    reference,
                    context,
                    0.9,
                    ResolvedBy::InstanceMethod,
                )
            } else {
                resolve_method_on_type(
                    &inferred,
                    &method_name,
                    reference,
                    context,
                    0.9,
                    ResolvedBy::InstanceMethod,
                    imported_fqn.as_deref(),
                    0,
                )
            };
            if let Some(typed) = typed {
                // C++ lookup deliberately declines a template parameter
                // (`template<class Descriptor>`). A fallback using only
                // that name or the type of a name hidden by a generic
                // lambda cannot prove a macro method's owner.
                if reference.language == Language::Cpp
                    && context
                        .get_node_by_id_shared(&typed.target_node_id)
                        .is_some_and(|n| crate::cpp_receivers::macro_method_head(&n).is_some())
                    && (cpp_declaration.generic_lambda
                        || (!cpp_declaration.raw.contains("::")
                            && context
                                .get_node_by_id_shared(&reference.from_node_id)
                                .is_some_and(|caller| {
                                    crate::cpp_type_aliases::template_parameters_around(
                                        &caller, context,
                                    )
                                    .contains(&inferred)
                                })))
                {
                    return None;
                }
                // `medium and 0xff` on an Int: the standard library's
                // member, not a project `Int.and(Long)` (upstream #2174).
                if reference.language == Language::Kotlin
                    && context
                        .get_node_by_id_shared(&typed.target_node_id)
                        .is_some_and(|target| {
                            crate::kotlin_scope::is_kotlin_number_bitwise(&target, reference)
                        })
                {
                    return None;
                }
                return Some(typed);
            }
            // A TS/JS type read through the import alone whose declaration
            // and chain lack the method names no other class: the strategies
            // below would take one of the receiver's name (`widget` for
            // `Widget`). A value assigned an object literal keeps the
            // literal's member (#1573, typescript's customTransforms).
            if ts_bound_alone {
                if is_object_literal_language(reference.language)
                    && !object_or_class.contains('.')
                    && let Some(Some(member)) = crate::object_owners::resolve_object_path_member(
                        &object_or_class,
                        &method_name,
                        reference,
                        context,
                        None,
                    )
                {
                    return Some(member);
                }
                return None;
            }
            // A Go standard method name the declared type lacks is no other
            // type's: in kubernetes' `func …(err error)`, `err.Error()` is the
            // error interface's, not `notRegisteredErr::Error` by the shared
            // word (upstream #2664). Any other name the declared type lacks
            // goes on to the strategies below, as one on a receiver of unread
            // type does: a type defined over an interface has methods the
            // index doesn't give it (#2706).
            if go_std && go_declared.is_some() {
                return None;
            }
            // The receiver's declared type is one the project doesn't declare
            // (`List<String> list`, `String s`, `path = Path("x")`), so the
            // method is that outside type's, never a project method guessed
            // by name (upstream #2169). Only a type name: the last segment of
            // `java.util.List`, not of a call chain. A C++ declared type is
            // read the way upstream's `normalizeCppTypeName` reads it, which
            // the C++ inferrer here does not: `SkipList<Key, Comparator>` is
            // the project's `SkipList`.
            let type_name = if reference.language == Language::Cpp {
                cpp_declared_type_name(&inferred)
            } else {
                Some(inferred.rsplit('.').next().unwrap_or(&inferred).to_string())
            };
            if let Some(type_name) = type_name
                && is_undeclared_type_name(&type_name, reference, context)
            {
                // KEEP-RUST (owner 2026-10-11, W3-05c): a C# call on an
                // outside type still reaches the one project extension method
                // in scope that takes it as `this` (`objectType.IsEnum()` on a
                // `System.Type`); anything else stops here.
                return crate::csharp_extensions::extension_method_target(
                    &type_name,
                    &method_name,
                    reference,
                    context,
                );
            }
        } else {
            match crate::awaited::infer_awaited_receiver(&object_or_class, reference, context) {
                crate::awaited::AwaitedInference::NotApplicable => {}
                crate::awaited::AwaitedInference::Unresolved => return None,
                crate::awaited::AwaitedInference::Inferred {
                    type_name,
                    file_path,
                    factory_file,
                } => {
                    // Resolve on the awaited type from its own file, and accept
                    // only a method that file's type declares (upstream v1.6.1).
                    // KEEP-RUST: a TS/JS call walks the type's supertypes only
                    // when the call's own file declares the awaited function:
                    // then its return annotation and that file's imports name
                    // the type, as for a typed local. A function of another
                    // module names the type through that module's annotation
                    // and imports, which a sync of the call's file does not
                    // read again, so the call takes only a method the type
                    // declares itself (a TS/JS walk starts only at a type the
                    // call's own file writes). Colby walks both.
                    let mut at_type = reference.clone();
                    at_type.file_path = file_path.clone();
                    let supertypes = if is_js_family(reference.language)
                        && factory_file != reference.file_path
                    {
                        Supertypes::Skip
                    } else {
                        Supertypes::Walk
                    };
                    let typed = method_on_type(
                        &type_name,
                        &method_name,
                        &at_type,
                        context,
                        0.9,
                        ResolvedBy::InstanceMethod,
                        None,
                        0,
                        supertypes,
                    )?;
                    let target = context.get_node_by_id_shared(&typed.target_node_id)?;
                    if target.qualified_name.starts_with(&format!("{type_name}::"))
                        && target.file_path != file_path
                    {
                        return None;
                    }
                    return Some(ResolvedRef {
                        original: reference.clone(),
                        ..typed
                    });
                }
            }
        }
        if cpp_declaration.aliased {
            // A C++ receiver the calling function or its class declares
            // through an alias has the type the alias names. When that type
            // and its supertypes lack the method (`files_.clear()` through
            // `using Files = std::vector<int>;`), or the alias names a template
            // parameter's type, a method picked by the receiver's name below
            // would be some other type's (upstream #2399).
            if !cpp_declaration.class_template
                && (cpp_declaration.pointer
                    || is_cpp_dot_call(&object_or_class, reference, context))
            {
                return None;
            }
            // Not so for `it->m()` on an iterator or smart pointer, whose `->`
            // reaches an element type the alias doesn't name, nor for one of
            // the project's class templates, whose specializations may declare
            // members the template itself doesn't (rocksdb's
            // `omt_node_templated<T, true>` adds `get_marked`): that call goes
            // on as it did before aliases were followed.
            if is_undeclared_type_name(&cpp_declaration.written, reference, context) {
                return None;
            }
        }
        // (A C++ receiver the calling function or its class declares as a
        // type from outside the project with a lowercase name calls none of
        // the project's methods: `match_cpp_declared_type_call` above says
        // so before any lookup by the type's last name, upstream #2532.)
        // A `->` call on a standard smart pointer or optional the calling
        // function or its class declares is a call on the type it holds
        // (upstream #2440): rocksdb's `std::unique_ptr<Iterator> iter;
        // iter->Valid()` reached `ArenaWrappedDBIter::Valid` by the method's
        // name.
        if reference.language == Language::Cpp
            && cpp_declaration.callers
            && !cpp_declaration.aliased
            && !cpp_declaration.shadowed
            && !cpp_declaration.pointer
            && cpp_member_operator(&object_or_class, reference, context) == Some("->")
        {
            match crate::cpp_receivers::match_cpp_held_type_call(
                &cpp_declaration.raw,
                &method_name,
                reference,
                context,
            ) {
                crate::cpp_receivers::CppTypedCall::Call(resolved) => return Some(resolved),
                crate::cpp_receivers::CppTypedCall::NoEdge => return None,
                crate::cpp_receivers::CppTypedCall::AsBefore => {}
            }
        }
    }

    // Java/Kotlin field-receiver inference (name-matcher.ts:975-996): the
    // receiver may be a field whose name doesn't match its type by convention
    // (Spring `@Resource`/`@Autowired`). Resolve the method on the field's type.
    if matches!(reference.language, Language::Java | Language::Kotlin)
        && is_dot_call(&reference.reference_name)
    {
        if let Some(inferred) = infer_java_field_receiver_type(&object_or_class, reference, context)
        {
            let imported_fqn = imported_fqn_of(&inferred, reference, context);
            if let Some(typed) = resolve_method_on_type(
                &inferred,
                &method_name,
                reference,
                context,
                0.9,
                ResolvedBy::InstanceMethod,
                imported_fqn.as_deref(),
                0,
            ) {
                return Some(typed);
            }
        }
    }

    // Object-literal namespace receiver (#1573): `api.call()` where `api` is a
    // `const api = { call() {…}, get: () => {…} }`. Its members are functions
    // inside the constant's extent, found by containment before the
    // class-shaped strategies. The holder is the one the call can see: in its
    // own file, the nearest enclosing declaration (an IIFE's `const App`
    // before the file's); otherwise a global, `window.App = {…}` or a classic
    // script's top-level `App`, when the file neither imports nor binds the
    // name (upstream #2363). An imported holder reaches the same member
    // through the import path.
    if is_object_literal_language(reference.language)
        && !object_or_class.contains('.')
        && let Some(Some(member)) = crate::object_owners::resolve_object_path_member(
            &object_or_class,
            &method_name,
            reference,
            context,
            None,
        )
    {
        return Some(member);
    }

    // Strategy 1: direct class name match (name-matcher.ts:825-850). When the
    // receiver names a class in several files, try the call site's own file
    // first (#1079), and a C# class the call's namespaces can see before one
    // they can't: serilog's `Some.InformationEvent()` in Serilog.Tests is its
    // own Support namespace's `Some` (upstream #2220).
    let mut class_candidates =
        prefer_call_site_file(nodes_named(context, &object_or_class), &reference.file_path);
    if reference.language == Language::CSharp && class_candidates.len() > 1 {
        let type_ref = RefView {
            reference_name: object_or_class.clone(),
            ..reference.clone()
        };
        let (visible, hidden): (Vec<Arc<Node>>, Vec<Arc<Node>>) =
            class_candidates.into_iter().partition(|c| {
                c.language != Language::CSharp
                    || crate::csharp_types::is_csharp_type_visible(c, &type_ref, context)
            });
        class_candidates = visible.into_iter().chain(hidden).collect();
    }
    for class_node in class_candidates {
        // A Scala `object` owns methods callable as `Obj.method()` (#1824).
        if matches!(
            class_node.kind,
            NodeKind::Class | NodeKind::Struct | NodeKind::Union | NodeKind::Interface
        ) || crate::types::is_scala_singleton(&class_node)
        {
            if class_node.language != reference.language {
                continue;
            }
            if let Some(method_node) =
                find_method_in_class(&class_node, &method_name, context, &|_| true)
            {
                return Some(ResolvedRef::new(
                    reference.clone(),
                    method_node.id,
                    0.85,
                    ResolvedBy::QualifiedName,
                ));
            }
        }
    }
    // A class method the named class inherits (Horse's `THorse.Get(…)` is
    // THorseCore's, three `class(…)` heads up) before any guess by name
    // (upstream #2180). The answer depends only on the language and the two
    // names, so a pass computes it once (W5-08).
    let tables = context.name_matcher_tables();
    let inherited =
        tables.inherited_method(reference.language, &object_or_class, &method_name, || {
            // The walk finds a method of the name or nothing: with no method
            // of the name in the project, nothing (W5-08).
            if tables
                .method_owners(&method_name, || {
                    nodes_named(context, &method_name)
                        .iter()
                        .filter(|node| node.kind == NodeKind::Method)
                        .map(|node| member_owner_name(&node.qualified_name).to_string())
                        .collect()
                })
                .is_empty()
            {
                return None;
            }
            let walk = tables.supertype_walk(reference.language, &object_or_class, || {
                nodes_named(context, &object_or_class)
                    .into_iter()
                    .filter(|class_node| {
                        class_node.language == reference.language
                            && (matches!(
                                class_node.kind,
                                NodeKind::Class
                                    | NodeKind::Struct
                                    | NodeKind::Union
                                    | NodeKind::Interface
                            ) || crate::types::is_scala_singleton(class_node))
                    })
                    .collect()
            });
            inherited_class_method(&walk, &method_name, context)
        });
    if let Some(inherited) = inherited {
        return Some(ResolvedRef::new(
            reference.clone(),
            inherited.id.clone(),
            0.8,
            ResolvedBy::QualifiedName,
        ));
    }

    // Built-in method names need a validated receiver (#1987). Typed, imported,
    // object-literal and direct class receivers have had their chance above;
    // capitalization, word overlap or a unique method name are not evidence
    // that `list.map()` / `cache.get()` calls a project class.
    if reference.reference_kind == EdgeKind::Calls
        && is_js_family(reference.language)
        && !matches!(object_or_class.as_str(), "this" | "super")
        && is_js_builtin_method(&method_name)
    {
        return None;
    }

    // A receiver the file imports is past guessing. A namespace import is the
    // module object, whose members are its exports, never some class's method;
    // a binding from a package outside the repository names nothing in it,
    // and a function imported by name is a function object (upstream #3345).
    // The import resolver placed what it could, and a method picked by name
    // alone is wrong (upstream #2120: zod's `z.string()` bound a test
    // helper's `string` getter).
    if reference.reference_kind == EdgeKind::Calls
        && is_js_family(reference.language)
        && (is_imported_module_receiver(&object_or_class, reference, context)
            || is_imported_function_receiver(&object_or_class, reference, context))
    {
        return None;
    }

    // A receiver written as a type name the project doesn't declare
    // (`Exception.Create(…)` in Delphi, `Collections.sort(…)`,
    // `Object.assign(…)`) is a type from outside it: a same-named method of
    // some project type is a guess (upstream #2166).
    // A C# using alias names its type: `using Assert =
    // Newtonsoft.Json.Tests.XUnitAssert;` (upstream #2171).
    if reference.language == Language::CSharp
        && let Some(aliased) =
            crate::csharp_types::csharp_using_alias(&object_or_class, reference, context)
    {
        return resolve_method_on_type(
            &aliased,
            &method_name,
            reference,
            context,
            0.9,
            ResolvedBy::InstanceMethod,
            None,
            0,
        );
    }
    // In C#, Java and Rust a capitalized receiver is a type: a project
    // property of that name elsewhere (a test object's `DateTime`) does not
    // make `DateTime.Parse(…)` the project's (upstream #2171, #2177).
    let types_only = matches!(
        reference.language,
        Language::CSharp | Language::Java | Language::Rust
    );
    if names_external_type(&object_or_class, reference.language)
        && !nodes_named(context, &object_or_class).iter().any(|n| {
            same_language_family(n.language, reference.language)
                && (!types_only
                    || crate::kotlin_scope::is_method_owner_kind(n)
                    || matches!(
                        n.kind,
                        NodeKind::Enum
                            | NodeKind::Namespace
                            | NodeKind::Module
                            | NodeKind::Trait
                            | NodeKind::TypeAlias
                    ))
        })
    {
        return None;
    }
    // Rust `task::spawn(…)` / `io::stdout()`: a function through a module
    // path — never a method some type of that name owns (upstream #2177).
    if reference.language == Language::Rust
        && match_dot_call(&reference.reference_name).is_none()
        && match_colon_call(&reference.reference_name).is_some()
        && is_rust_module_path(&object_or_class)
    {
        return None;
    }
    // `string.Equals(…)`, `object.ReferenceEquals(…)`: a C# keyword type.
    if reference.language == Language::CSharp
        && matches!(
            object_or_class.as_str(),
            "string"
                | "object"
                | "int"
                | "long"
                | "short"
                | "byte"
                | "bool"
                | "char"
                | "double"
                | "float"
                | "decimal"
                | "uint"
                | "ulong"
                | "ushort"
                | "sbyte"
        )
    {
        return None;
    }

    // Strategy 2: instance-variable receiver → capitalized class
    // (name-matcher.ts:852-880), call-site file first (#1079).
    let capitalized = capitalize(&object_or_class);
    if capitalized != object_or_class {
        let go_std = reference.language == Language::Go
            && is_dot_call(&reference.reference_name)
            && !object_or_class.contains('.')
            && is_std_method_name(Language::Go, &method_name);
        for class_node in
            prefer_call_site_file(nodes_named(context, &capitalized), &reference.file_path)
        {
            if matches!(
                class_node.kind,
                NodeKind::Class | NodeKind::Struct | NodeKind::Union | NodeKind::Interface
            ) || crate::types::is_scala_singleton(&class_node)
            {
                if class_node.language != reference.language {
                    continue;
                }
                // A Go standard method name is the type's own, not one of
                // another type its name is part of: kubernetes'
                // `status.String()` is no `RuntimeStatus::String` beside a
                // `Status` type (upstream #2664).
                let own = format!("{}::{method_name}", class_node.name);
                if let Some(method_node) =
                    find_method_in_class(&class_node, &method_name, context, &|method| {
                        crate::cpp_receivers::macro_method_head(method).is_none()
                            && callable_on_a_value(method, reference, context)
                            && (!go_std || method.qualified_name == own)
                    })
                {
                    return Some(
                        ResolvedRef::new(
                            reference.clone(),
                            method_node.id,
                            0.8,
                            ResolvedBy::InstanceMethod,
                        )
                        .guessed_by_name(),
                    );
                }
            }
        }
    }

    // Strategy 3: methods-by-name, receiver-overlap scoring
    // (name-matcher.ts:882-933).
    let mut method_candidates = nodes_named(context, &method_name);
    // Receiver words are only a guess. A generated accessor cannot be a
    // candidate here, even when its owner shares the receiver's last word.
    method_candidates.retain(|n| crate::cpp_receivers::macro_method_head(n).is_none());
    // Ubiquitous-method ceiling (#999): bail before the O(K) scoring work when a
    // method name is re-declared across a vendored theme/SDK.
    if method_candidates.len() > ambiguous_name_ceiling() {
        return None;
    }
    let methods: Vec<Arc<Node>> = method_candidates
        .into_iter()
        .filter(|n| {
            n.kind == NodeKind::Method
                && n.name == method_name
                && callable_on_a_value(n, reference, context)
        })
        .collect();
    let same_language: Vec<Arc<Node>> = methods
        .iter()
        .filter(|m| m.language == reference.language)
        .cloned()
        .collect();
    let mut target_methods = if !same_language.is_empty() {
        same_language
    } else {
        methods
    };
    // A receiver the file imports is another module's value: never a method
    // declared in the calling file (upstream #2134: expo-camera's
    // `CameraManager.isAvailableAsync()` reached `CameraView`'s own static
    // method, the one making the call). Ruling the caller's file out may
    // reject a guess; it must never manufacture one, so the one method left
    // is then no likelier than before.
    let mut narrowed = false;
    if is_js_family(reference.language) && is_import_binding(&object_or_class, reference, context) {
        let before = target_methods.len();
        target_methods.retain(|method| method.file_path != reference.file_path);
        narrowed = target_methods.len() != before;
    }
    // A handler the web framework dispatches to (a view's `post`, a
    // controller's `update`) is never called through an instance by name, nor
    // is a project's bitwise extension on a number type (`x and 0xff` is the
    // standard library's), and ruling those out must not leave a lone other
    // one to guess at (upstream #2175, #2174).
    {
        let before = target_methods.len();
        target_methods.retain(|method| {
            !is_dispatched_handler(method)
                && !crate::kotlin_scope::is_kotlin_number_bitwise(method, reference)
        });
        narrowed |= target_methods.len() != before;
    }
    // A Vue component's own method is reached as `this.m()` inside it, never
    // as `e.preventDefault()` on an event nor `this.editor.setValue()` on
    // something the component holds (upstream #2140). A template ref
    // (`this.$refs.form.validate()`) names a child this cannot tell apart.
    // Production code never calls into a test suite (upstream #2171): its
    // methods were never in the running, so ruling them out may leave one.
    if !codegraph_core::file_class::is_test_path(&reference.file_path) {
        target_methods
            .retain(|method| !codegraph_core::file_class::is_test_path(&method.file_path));
    }
    if is_js_family(reference.language) {
        let before = target_methods.len();
        target_methods.retain(|method| {
            !is_vue_component_method(method)
                || (object_or_class == "this" && method.file_path == reference.file_path)
        });
        narrowed |= target_methods.len() != before;
    }
    // What the receiver is named after is its last link (a constant's type):
    // `builder.tokeniser` is a Tokeniser, `table.Columns` no kind of table. A
    // standard-library method name on it (`reader.Value.ToString()`,
    // `sym.map(…)`) is the library type's unless the receiver names the
    // owner (upstream #2171).
    let link = receiver_link(&object_or_class);
    let std = is_std_method_name(reference.language, &method_name)
        && !matches!(object_or_class.as_str(), "self" | "Self" | "this" | "base");

    // A SINGLE same-named candidate is not on its own evidence that the receiver
    // is that candidate's type. Without the overlap check this branch bound every
    // built-in call — `Array.push`, `Vec::len`, `HashMap::get`, tree-sitter
    // `Node::kind` — onto whichever lone project method happened to share the
    // name, which is what manufactured a false reverse `Calls` edge (and with it
    // a phantom import cycle) for a project whose class had a `push` method.
    // The threshold is not a new policy: the multi-candidate block below scores
    // `overlap + 1` for a same-language candidate and gates at `>= 2`, i.e.
    // `overlap >= 1`. Same-language is already guaranteed here, so requiring one
    // shared word makes the two branches say the same thing. Do NOT remove it as
    // redundant, and do NOT drop the language guard — the block below only
    // *bonuses* same language, it does not require it, and `Calls` edges get no
    // cross-family protection from `gate_language`.
    // Where nothing types a receiver, the receiver-word rule (#226) also
    // takes what upstream's owner-word rule does: the receiver's last link
    // spelling the owner's name (`cbsecurity` -> CBSecurity), or a word of
    // it with a trailing number dropped (`executor1` -> Executor; upstream
    // #2148).
    let untyped = crate::ruby_scope::is_untyped_receiver_language(reference.language);
    // An Objective-C receiver also names the owner when it names a class, or
    // ends in a property declared with a type, whose hierarchy has it
    // (upstream #2150): `[managed.anyDataObj containsObject:]` is RLMSet's.
    let objc_reaches = OnceCell::new();
    // A PHP one, when it names a class whose ancestry has it (upstream
    // #2152): `$page->save()` is Entity's, Page extending it.
    let php_reaches = OnceCell::new();
    let names_owner = |method: &Node| {
        crate::kotlin_scope::shares_receiver_word(&object_or_class, method)
            || (reference.language == Language::ObjC
                && *objc_reaches.get_or_init(|| {
                    crate::objc_scope::objc_receiver_reaches(&object_or_class, method, context)
                }))
            || (reference.language == Language::Php
                && *php_reaches.get_or_init(|| {
                    crate::php_scope::php_receiver_reaches(&object_or_class, method, context)
                }))
    };
    if target_methods.len() == 1
        && !narrowed
        && target_methods[0].language == reference.language
        && (receiver_shares_word(&object_or_class, &target_methods[0].qualified_name)
            || (untyped && names_owner(&target_methods[0])))
        // A test double is only what a test names (upstream #2197).
        && !is_unnamed_test_double(&target_methods[0], &object_or_class, reference, context)
        && !(std && !receiver_names_owner(link, &target_methods[0], context))
        // Where nothing types a receiver, the one method of that name must
        // also belong to something the receiver is named after
        // (`web_push_request.legacy_encrypt` -> WebPushRequest; rubocop's
        // `node.loc` went to the project's one `loc` 1,201 times; upstream
        // #2147).
        && !(untyped
            && !crate::ruby_scope::is_self_receiver(&object_or_class)
            && !names_owner(&target_methods[0]))
    {
        // A wrapper handing its call on to another object
        // (`wrapped.unbind(value)` inside `unbind`) names its own method by
        // a shared word: that guess is the caller itself, and no answer, as
        // in the scorer below (upstream `0b194448`).
        if crate::self_loops::is_foreign_receiver_self_loop(
            &target_methods[0],
            &object_or_class,
            reference,
            context,
        ) {
            return None;
        }
        return Some(
            ResolvedRef::new(
                reference.clone(),
                target_methods[0].id.clone(),
                0.7,
                ResolvedBy::InstanceMethod,
            )
            .guessed_by_name(),
        );
    }

    if target_methods.len() > 1 {
        // Same-file candidates first, so a score tie (`score > best_score` keeps
        // the first seen) resolves to the call site's own file (#1079).
        let ordered = prefer_call_site_file(target_methods, &reference.file_path);
        let receiver_words = split_camel_case(link);
        let head = receiver_words.last().map(|w| w.to_ascii_lowercase());
        let mut best_match: Option<&Node> = None;
        let mut best_score = 0i64;
        for method in &ordered {
            if std && !receiver_names_owner(link, method, context) {
                continue;
            }
            // A test double is only what a test constructs or names, never a
            // guess from `response.json()` in a file that never mentions it
            // (upstream #2175).
            if is_unnamed_test_double(method, &object_or_class, reference, context) {
                continue;
            }
            // The owner type's own name, not its namespace (`eShop.ClientApp…`
            // shares `Client` with every `httpClient`) nor the method's
            // (upstream #2171).
            let class_words = if method.qualified_name.contains("::") {
                split_camel_case(member_owner_name(&method.qualified_name))
            } else {
                Vec::new()
            };
            let mut score = receiver_words
                .iter()
                .filter(|w| class_words.iter().any(|cw| cw.eq_ignore_ascii_case(w)))
                .count() as i64;
            // The receiver's head noun naming the owner's: `bookPage` is a
            // Page before it is anything of a Book's.
            if head.as_ref().is_some_and(|head| {
                class_words
                    .last()
                    .is_some_and(|cw| cw.eq_ignore_ascii_case(head))
            }) {
                score += 1;
            }
            if method.language == reference.language {
                score += 1;
            }
            if score > best_score {
                best_score = score;
                best_match = Some(method);
            }
        }
        // A wrapper handing its call on (`FileStorage::delete` doing
        // `$storage->delete($path)`) names the caller's own class only by a
        // shared word: a guess that is the caller itself is no guess
        // (upstream #2221).
        if let Some(best) = best_match {
            if best_score >= 2 && best.id != reference.from_node_id {
                return Some(
                    ResolvedRef::new(
                        reference.clone(),
                        best.id.clone(),
                        0.65,
                        ResolvedBy::InstanceMethod,
                    )
                    .guessed_by_name(),
                );
            }
        }
    }

    None
}

const RUST_NON_PROJECT_FIELD_TYPES: &[&str] = &[
    "bool", "char", "str", "String", "i8", "i16", "i32", "i64", "i128", "isize", "u8", "u16",
    "u32", "u64", "u128", "usize", "f32", "f64", "Self", "self",
];

const RUST_NON_DEREF_CONTAINERS: &[&str] = &[
    "Option",
    "Vec",
    "VecDeque",
    "LinkedList",
    "HashMap",
    "BTreeMap",
    "HashSet",
    "BTreeSet",
    "Mutex",
    "RwLock",
    "RefCell",
    "Cell",
    "OnceLock",
    "Result",
];

/// Reduce a Rust field type to the project type reached by method-call
/// auto-deref. Only references and `Box`/`Rc`/`Arc` are unwrapped.
fn rust_field_type_name(raw: &str) -> Option<String> {
    static REF_PREFIX: OnceLock<Regex> = OnceLock::new();
    let ref_prefix = REF_PREFIX.get_or_init(|| {
        Regex::new(r"^&\s*(?:'\w+\s+)?(?:mut\s+)?").expect("rust reference prefix")
    });

    let mut value = raw.trim();
    loop {
        let before = value;
        if let Some(prefix) = ref_prefix.find(value) {
            value = value[prefix.end()..].trim_start();
        }
        if let Some(open) = value.find('<') {
            let wrapper = value[..open].trim().rsplit("::").next();
            if wrapper.is_some_and(|wrapper| matches!(wrapper, "Box" | "Rc" | "Arc")) {
                value = value[open + 1..].trim_start();
            }
        }
        if let Some(rest) = value.strip_prefix("dyn ") {
            value = rest.trim_start();
        } else if let Some(rest) = value.strip_prefix("impl ") {
            value = rest.trim_start();
        }
        if value == before {
            break;
        }
    }

    let end = value
        .char_indices()
        .find_map(|(index, ch)| matches!(ch, '<' | '>' | '+').then_some(index))
        .unwrap_or(value.len());
    let type_path = value[..end].trim();
    if type_path.contains("::") {
        let root = type_path.split("::").find(|part| !part.is_empty())?;
        if !matches!(root, "crate" | "self" | "super") {
            return None;
        }
    }
    let segment = type_path.rsplit("::").find(|part| !part.is_empty())?;
    if !is_word(segment)
        || RUST_NON_PROJECT_FIELD_TYPES.contains(&segment)
        || RUST_NON_DEREF_CONTAINERS.contains(&segment)
        || (segment.len() == 1 && segment.as_bytes()[0].is_ascii_uppercase())
    {
        return None;
    }
    Some(segment.to_string())
}

fn strip_rust_field_line_comments(line: &str) -> String {
    let line = line.split_once("//").map_or(line, |(head, _)| head);
    let mut output = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(start) = rest.find("/*") {
        output.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("*/") else {
            return output;
        };
        rest = &after_start[end + 2..];
    }
    output.push_str(rest);
    output
}

/// Resolve `self.method()` on the Rust type that owns the calling method.
///
/// The extractor preserves this shape as `self.<method>` so the resolver can
/// read the owner from the caller's qualified name. This is deliberately an
/// exclusive, exact match: if the caller is not a method, the owner is absent,
/// or more than one method claims the same owner-qualified name, the reference
/// stays unresolved instead of falling through to proximity/name heuristics.
fn match_rust_self_call(
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if method_name.is_empty() || !is_word(method_name) {
        return None;
    }
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    if caller.language != Language::Rust || caller.kind != NodeKind::Method {
        return None;
    }
    let (owner, _) = caller.qualified_name.rsplit_once("::")?;
    if owner.is_empty() {
        return None;
    }
    let wanted = format!("{owner}::{method_name}");
    let mut owned: Vec<Arc<Node>> = nodes_named(context, method_name)
        .into_iter()
        .filter(|candidate| {
            candidate.language == Language::Rust
                && candidate.kind == NodeKind::Method
                && candidate.qualified_name == wanted
        })
        .collect();
    // Rust qualified names omit module paths, so two modules can each declare
    // `Target`; matching `Target::reset` alone then proves nothing. With more
    // than one owner declaration, require exactly one in the caller's file and
    // a method in that file (upstream #1882). A unique owner still permits
    // impl blocks split across files.
    let owners = nodes_with_qualified_name(context, owner)
        .into_iter()
        .filter(|node| {
            node.language == Language::Rust
                && matches!(
                    node.kind,
                    NodeKind::Struct
                        | NodeKind::Enum
                        | NodeKind::Union
                        | NodeKind::Trait
                        | NodeKind::Class
                )
        })
        .collect::<Vec<_>>();
    if owners.len() > 1 {
        if owners
            .iter()
            .filter(|node| node.file_path == caller.file_path)
            .count()
            != 1
        {
            return None;
        }
        owned.retain(|node| node.file_path == caller.file_path);
    }
    let [target] = owned.as_slice() else {
        return None;
    };
    Some(ResolvedRef::new(
        reference.clone(),
        target.id.clone(),
        0.9,
        ResolvedBy::QualifiedName,
    ))
}

/// Resolve `self.field.method()` through the field type declared on the
/// caller's own Rust struct/union. Any uncertainty is a deliberate miss.
fn match_rust_self_field_call(
    field: &str,
    method_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if field.is_empty() || field.contains('.') || !is_word(field) {
        return None;
    }
    let caller = context.get_node_by_id_shared(&reference.from_node_id)?;
    let (owner_prefix, _) = caller.qualified_name.rsplit_once("::")?;
    let owner_name = owner_prefix.rsplit("::").next()?;
    if owner_name.is_empty() {
        return None;
    }

    let owners = nodes_named(context, owner_name)
        .into_iter()
        .filter(|node| {
            node.language == Language::Rust
                && matches!(
                    node.kind,
                    NodeKind::Struct | NodeKind::Union | NodeKind::Class
                )
        })
        .collect::<Vec<_>>();
    let same_file = owners
        .iter()
        .filter(|node| node.file_path == reference.file_path)
        .collect::<Vec<_>>();
    let owner = if same_file.len() == 1 {
        same_file[0]
    } else if same_file.is_empty() && owners.len() == 1 {
        &owners[0]
    } else {
        return None;
    };

    let source = context.read_file(&owner.file_path)?;
    let lines = source.lines().collect::<Vec<_>>();
    let start = owner.start_line.saturating_sub(1) as usize;
    let end = (owner.end_line.max(owner.start_line) as usize).min(lines.len());
    if start >= end {
        return None;
    }
    let field_re = Regex::new(&format!(r"\b{}\s*:\s*([^,{{}}]+)", regex::escape(field))).ok()?;

    for raw_line in &lines[start..end] {
        let line = strip_rust_field_line_comments(raw_line);
        let Some(captures) = field_re.captures(&line) else {
            continue;
        };
        let raw_type = captures.get(1)?.as_str();
        let field_type = rust_field_type_name(raw_type)?;

        // A same-named type in multiple project locations is not enough
        // evidence to choose one. External types have zero candidates.
        let type_candidates = nodes_named(context, &field_type)
            .into_iter()
            .filter(|node| {
                node.language == Language::Rust
                    && matches!(
                        node.kind,
                        NodeKind::Struct
                            | NodeKind::Union
                            | NodeKind::Enum
                            | NodeKind::Trait
                            | NodeKind::Class
                    )
            })
            .collect::<Vec<_>>();
        if type_candidates.len() != 1 {
            return None;
        }

        return resolve_method_on_type(
            &field_type,
            method_name,
            reference,
            context,
            0.85,
            ResolvedBy::InstanceMethod,
            None,
            0,
        );
    }
    None
}

/// Parse `obj.method`, `Class::method`, Lua/Luau `obj:method`, or R `obj$method`
/// (name-matcher.ts:770-778 + #1112). The `:`/`$` separators are recognized ONLY
/// for their owning language, so a `lg:log` ref elsewhere is not a call shape.
fn parse_method_call(name: &str, language: Language) -> Option<(String, String)> {
    if is_js_family(language)
        && let Some(captures) = match_js_dot_call(name)
    {
        return Some(captures);
    }
    if let Some(captures) = match_dot_call(name) {
        return Some(captures);
    }
    if matches!(language, Language::C | Language::Cpp) {
        if let Some(captures) = match_cpp_operator_dot_call(name) {
            return Some(captures);
        }
    }
    if let Some(captures) = match_colon_call(name) {
        return Some(captures);
    }
    if matches!(language, Language::Lua | Language::Luau) {
        if let Some(captures) = match_lua_colon_call(name) {
            return Some(captures);
        }
    }
    if language == Language::R {
        if let Some(captures) = match_r_dollar_call(name) {
            return Some(captures);
        }
    }
    None
}

/// A simple `receiver.method` / `receiver:method` (Lua) / `receiver$method` (R)
/// shape whose receiver type we can try to infer (`inferableReceiver`,
/// name-matcher.ts:#1108/#1112). A `Class::method` colon-call is excluded — it is
/// not an instance call.
fn is_inferable_receiver_call(name: &str, language: Language) -> bool {
    if match_dot_call(name).is_some()
        || (is_js_family(language) && match_js_dot_call(name).is_some())
    {
        return true;
    }
    if matches!(language, Language::C | Language::Cpp)
        && match_cpp_operator_dot_call(name).is_some()
    {
        return true;
    }
    if matches!(language, Language::Lua | Language::Luau) && match_lua_colon_call(name).is_some() {
        return true;
    }
    if language == Language::R && match_r_dollar_call(name).is_some() {
        return true;
    }
    false
}

/// Did the ref match the dotted `obj.method` shape (the upstream `dotMatch` that
/// gates the Java field-receiver hook, name-matcher.ts:975)?
fn is_dot_call(name: &str) -> bool {
    match_dot_call(name).is_some()
}

/// Matches `/^([\w.]+):(\w+)$/` — a Lua/Luau method call `obj:method` (#1112).
fn match_lua_colon_call(name: &str) -> Option<(String, String)> {
    let idx = name.find(':')?;
    let receiver = &name[..idx];
    let method = &name[idx + 1..];
    if receiver.is_empty() || method.is_empty() {
        return None;
    }
    if !receiver
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    if !is_word(method) {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

/// Matches `/^([\w.]+)\$(\w+)$/` — an R method call `obj$method` (#1112).
fn match_r_dollar_call(name: &str) -> Option<(String, String)> {
    let idx = name.find('$')?;
    let receiver = &name[..idx];
    let method = &name[idx + 1..];
    if receiver.is_empty() || method.is_empty() {
        return None;
    }
    if !receiver
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    if !is_word(method) {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

/// Matches `/^([\w.]+)\.([\w$]+)$/`, the JS family's method call (upstream
/// #2662): a method name may carry `$`, as an RxJS-style
/// `this.organizationService.organizations$()` or vscode's RPC
/// `this._proxy.$acceptModelChanged()` do. The receiver is read as
/// [`match_dot_call`] reads it, with no `$`, so `this.destroy$.next()` stays
/// out of the receiver rules.
fn match_js_dot_call(name: &str) -> Option<(String, String)> {
    let (receiver, method) = name.rsplit_once('.')?;
    if receiver.is_empty()
        || method.is_empty()
        || !receiver
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        || !method
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

/// Matches `/^([\w.]+)\.(\w+:?(?:\w+:)*)$/` (name-matcher.ts:770).
fn match_dot_call(name: &str) -> Option<(String, String)> {
    let last_dot = name.rfind('.')?;
    if last_dot == 0 {
        return None;
    }
    let receiver = &name[..last_dot];
    let method = &name[last_dot + 1..];
    if receiver.is_empty()
        || !receiver
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    if !is_selector_like(method) {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

/// Matches `/^([\w.]+)\.(operator[^\w\s.]+)$/` — a C++ explicit operator call
/// (`a.operator+`, `it.operator[]`) reaching the resolver from the extraction
/// recovery (#1268). The operator's symbol chars fail `match_dot_call`'s
/// selector-like method part, so they are admitted here instead. At least one
/// non-word char after `operator` is required, so `a.operatorTable` stays on the
/// plain dotted pattern (tried first); every downstream strategy compares the
/// method part by exact string equality, so a stray match cannot invent an edge.
fn match_cpp_operator_dot_call(name: &str) -> Option<(String, String)> {
    let idx = name.rfind(".operator")?;
    if idx == 0 {
        return None;
    }
    let receiver = &name[..idx];
    let method = &name[idx + 1..];
    if !receiver
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    let symbol = method.strip_prefix("operator")?;
    if symbol.is_empty()
        || !symbol
            .chars()
            .all(|c| !c.is_alphanumeric() && c != '_' && c != '.' && !c.is_whitespace())
    {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

/// Matches `/^(\w+)::(\w+)$/` (name-matcher.ts:771).
fn match_colon_call(name: &str) -> Option<(String, String)> {
    let idx = name.find("::")?;
    let receiver = &name[..idx];
    let method = &name[idx + 2..];
    if receiver.is_empty() || method.is_empty() {
        return None;
    }
    if !is_word(receiver) || !is_word(method) {
        return None;
    }
    Some((receiver.to_string(), method.to_string()))
}

fn is_word(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// `\w+:?(?:\w+:)*` — a word with optional trailing ObjC selector colons.
fn is_selector_like(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut chars = s.chars().peekable();
    let mut saw_word = false;
    while let Some(&c) = chars.peek() {
        if c.is_alphanumeric() || c == '_' {
            saw_word = true;
            chars.next();
        } else {
            break;
        }
    }
    if !saw_word {
        return false;
    }
    // Remaining must be groups of `:` then word, ending after a `:`-word or a `:`.
    while let Some(c) = chars.next() {
        if c != ':' {
            return false;
        }
        // optional word after colon
        while let Some(&w) = chars.peek() {
            if w.is_alphanumeric() || w == '_' {
                chars.next();
            } else {
                break;
            }
        }
    }
    true
}

fn find_method_in_class(
    class_node: &Node,
    method_name: &str,
    context: &dyn ResolutionContext,
    accept: &dyn Fn(&Node) -> bool,
) -> Option<Node> {
    // A file holding no method of the name holds none in the class: its
    // nodes are not read (W5-08).
    if context
        .method_files(method_name)
        .is_some_and(|files| !files.contains(class_node.file_path.as_str()))
    {
        return None;
    }
    context
        .get_nodes_in_file_shared(&class_node.file_path)
        .into_iter()
        .find(|n| {
            n.kind == NodeKind::Method
                && n.name == method_name
                && n.qualified_name.contains(&class_node.name)
                && accept(n)
        })
        .map(|node| node.as_ref().clone())
}

/// The files holding a method named `name`, once per pass (W5-08): what a
/// production context's [`ResolutionContext::method_files`] answers.
pub(crate) fn method_files_of<C: ResolutionContext + ?Sized>(
    name: &str,
    context: &C,
) -> Arc<HashSet<String>> {
    context.name_matcher_tables().method_files(name, || {
        nodes_named(context, name)
            .iter()
            .filter(|node| node.kind == NodeKind::Method)
            .map(|node| node.file_path.clone())
            .collect()
    })
}

/// Whether `method` can be what a call through a value means: a Dart named
/// constructor is reached through its class only (KEEP-RUST, W4d end; the
/// type path is [`crate::dart_members::match_dart_type_member_call`]), so the
/// value strategies never offer one.
fn callable_on_a_value(
    method: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    !(reference.language == Language::Dart
        && method.language == Language::Dart
        && crate::dart_members::is_dart_constructor(method, context))
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// How many [`split_camel_case`] words a receiver shares, case-insensitively,
/// with a candidate's qualified name. The SINGLE implementation of that
/// comparison: Strategy 3's one-candidate branch and its multi-candidate scorer
/// both route through here, so the two can no longer drift apart.
fn receiver_word_overlap(receiver: &str, qualified_name: &str) -> usize {
    let receiver_words = split_camel_case(receiver);
    let class_words = split_camel_case(qualified_name);
    receiver_words
        .iter()
        .filter(|w| class_words.iter().any(|cw| cw.eq_ignore_ascii_case(w)))
        .count()
}

/// The bool face of [`receiver_word_overlap`] — is there ANY shared word?
///
/// Note that [`split_camel_case`] drops single-character words, so a receiver
/// named `r` shares nothing with anything.
fn receiver_shares_word(receiver: &str, qualified_name: &str) -> bool {
    receiver_word_overlap(receiver, qualified_name) >= 1
}

/// Split a camelCase/PascalCase string into words (`splitCamelCase`,
/// `name-matcher.ts:941-946`).
pub(crate) fn split_camel_case(s: &str) -> Vec<String> {
    // Insert spaces at lower→upper and ACRONYM→Word boundaries, then split on
    // separators, then drop single-char words.
    let spaced = insert_camel_spaces(s);
    spaced
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | ':' | '/' | '\\'))
        .filter(|w| w.chars().count() > 1)
        .map(str::to_string)
        .collect()
}

fn insert_camel_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 8);
    for i in 0..chars.len() {
        let c = chars[i];
        // /([a-z])([A-Z])/ -> '$1 $2'
        if i + 1 < chars.len() {
            let next = chars[i + 1];
            if c.is_ascii_lowercase() && next.is_ascii_uppercase() {
                out.push(c);
                out.push(' ');
                continue;
            }
        }
        // /([A-Z]+)([A-Z][a-z])/ -> '$1 $2'
        if i + 2 < chars.len()
            && c.is_ascii_uppercase()
            && chars[i + 1].is_ascii_uppercase()
            && chars[i + 2].is_ascii_lowercase()
        {
            out.push(c);
            out.push(' ');
            continue;
        }
        out.push(c);
    }
    out
}

/// Compute directory proximity between two file paths (`computePathProximity`,
/// `name-matcher.ts:953-968`).
pub(crate) fn compute_path_proximity(file_path1: &str, file_path2: &str) -> f64 {
    let dir1: Vec<&str> = drop_last(file_path1);
    let dir2: Vec<&str> = drop_last(file_path2);
    let mut shared = 0usize;
    for i in 0..dir1.len().min(dir2.len()) {
        if dir1[i] == dir2[i] {
            shared += 1;
        } else {
            break;
        }
    }
    ((shared * 15) as f64).min(80.0)
}

fn drop_last(path: &str) -> Vec<&str> {
    let segs: Vec<&str> = path.split('/').collect();
    if segs.is_empty() {
        Vec::new()
    } else {
        segs[..segs.len() - 1].to_vec()
    }
}

/// Whether [`find_best_match`] picked `best` because it is THE definition in
/// the call site's own file (`isDecisiveSameFileMatch`, upstream `cde4cd74`),
/// so the match scores as a lone candidate does (0.9) rather than by how many
/// folders the paths share: a shallow file's own function read as a guess
/// across unrelated modules (0.4), and lost to a framework's naming guess
/// that sent the name to another file (ASP.NET's took a Blazor component's
/// `ToastService` property for the `ToastService` class). Decisive only when:
///
/// - `best` is the only candidate in that file: line distance is what
///   separates several, and it is no evidence;
/// - `best` is not the caller itself: `super.onCreate()`,
///   `parent::__construct()` and `json.dumps` inside `dumps` arrive here
///   without their receiver, and recursion cannot be told apart from them;
/// - a member of a type, module or namespace belongs to one the caller is
///   inside: a bare call does not reach a sibling class's method because the
///   file declares it, nor is okhttp's `Dns()` in one class the `Dns` entry
///   of the enum beside it. A method's owner is always such a scope; another
///   member's owner is one only when the file declares it as something other
///   than a function or method, whose nested definitions lexical
///   reachability already scoped.
fn is_decisive_same_file_match(
    best: &Node,
    reference: &RefView,
    candidates: &[Arc<Node>],
    context: &dyn ResolutionContext,
) -> bool {
    if best.file_path != reference.file_path || best.id == reference.from_node_id {
        return false;
    }
    if candidates
        .iter()
        .any(|c| c.id != best.id && c.file_path == reference.file_path)
    {
        return false;
    }
    let Some(sep) = best.qualified_name.rfind("::").filter(|&sep| sep > 0) else {
        return best.kind != NodeKind::Method;
    };
    let owner = &best.qualified_name[..sep];
    if best.kind != NodeKind::Method {
        let owner_name = owner.rfind("::").map_or(owner, |cut| &owner[cut + 2..]);
        let only_callables = context
            .get_nodes_by_qualified_name_shared(owner)
            .iter()
            .filter(|n| n.file_path == best.file_path && n.name == owner_name)
            .all(|n| matches!(n.kind, NodeKind::Function | NodeKind::Method));
        if only_callables {
            return true;
        }
    }
    context
        .get_node_by_id_shared(&reference.from_node_id)
        .is_some_and(|from| {
            from.qualified_name
                .strip_prefix(owner)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
        })
}

/// Find the best matching node among multiple candidates (`findBestMatch`,
/// `name-matcher.ts:973-1055`).
pub(crate) fn find_best_match<'a, T: Borrow<Node>>(
    reference: &RefView,
    candidates: &'a [T],
) -> Option<&'a Node> {
    let mut best_score = -1.0f64;
    let mut best_node: Option<&Node> = None;
    // The later candidates scoring `best_score`, beside `best_node`.
    let mut tied: Vec<&Node> = Vec::new();

    for candidate in candidates {
        let candidate = candidate.borrow();
        let mut score = 0.0f64;

        if candidate.file_path == reference.file_path {
            score += 100.0;
        }
        score += compute_path_proximity(&reference.file_path, &candidate.file_path);
        // C, C++ and Objective-C rank as one language; between them the very
        // language adds a point, which only breaks a tie: a directory nearer
        // counts 15 (upstream #3052).
        if same_ranking_language(candidate.language, reference.language) {
            score += if candidate.language == reference.language {
                51.0
            } else {
                50.0
            };
        } else {
            score -= 80.0;
        }

        match reference.reference_kind {
            EdgeKind::Calls => {
                if matches!(candidate.kind, NodeKind::Function | NodeKind::Method) {
                    score += 25.0;
                }
            }
            EdgeKind::Instantiates => {
                if matches!(
                    candidate.kind,
                    NodeKind::Class | NodeKind::Struct | NodeKind::Union | NodeKind::Interface
                ) {
                    score += 25.0;
                }
            }
            EdgeKind::Decorates => {
                if matches!(candidate.kind, NodeKind::Function | NodeKind::Method) {
                    score += 25.0;
                } else if matches!(candidate.kind, NodeKind::Class | NodeKind::Interface) {
                    score += 15.0;
                }
            }
            _ => {}
        }

        // A Scala companion `object` is a module and may share both name and
        // file with its trait/class. It remains type-eligible for languages that
        // do inherit/include modules, but an actual type must win an inheritance
        // tie deterministically (#1824).
        if crate::types::is_inheritance_ref(reference.reference_kind)
            && candidate.kind == NodeKind::Module
        {
            score -= 50.0;
        }

        if candidate.is_exported {
            score += 10.0;
        }

        // Closer line number within same file (name-matcher.ts:1043-1046).
        if candidate.file_path == reference.file_path && candidate.start_line != 0 {
            let distance = (candidate.start_line - reference.line).abs() as f64;
            score += (20.0 - distance / 10.0).max(0.0);
        }

        if score > best_score {
            best_score = score;
            best_node = Some(candidate);
            tied.clear();
        } else if score == best_score {
            tied.push(candidate);
        }
    }

    // Proximity is capped, so on a deep tree two copies of one symbol in
    // sibling modules tie: the caller's own copy, when it is uniquely
    // closest, wins (upstream `81559dcc`).
    if !tied.is_empty() {
        let tied: Vec<&Node> = best_node.into_iter().chain(tied).collect();
        if let Some(copy) = closest_copy(reference, &tied) {
            return Some(copy);
        }
    }
    best_node
}

/// Whether `best` is the [`closest_copy`] among the `candidates`
/// [`find_best_match`] weighs: those it ranks as the reference's own
/// language ([`same_ranking_language`]) when one is.
fn is_closest_copy(best: &Node, reference: &RefView, candidates: &[Arc<Node>]) -> bool {
    let own_language = candidates
        .iter()
        .any(|c| same_ranking_language(c.language, reference.language));
    let weighed: Vec<&Node> = candidates
        .iter()
        .filter(|c| !own_language || same_ranking_language(c.language, reference.language))
        .map(AsRef::as_ref)
        .collect();
    closest_copy(reference, &weighed).is_some_and(|copy| copy.id == best.id)
}

/// The leading directory segments two file paths share, uncapped
/// (`sharedDirDepth`).
fn shared_dir_depth(file_path1: &str, file_path2: &str) -> usize {
    drop_last(file_path1)
        .iter()
        .zip(drop_last(file_path2).iter())
        .take_while(|(a, b)| a == b)
        .count()
}

/// When every candidate is a copy of one symbol — the same qualified name,
/// kind and file name, as when a module is duplicated under another source
/// root (`rc2/…` beside `rcpro2/…`) — the copy whose file shares the longest
/// directory prefix with the reference: the one in the caller's own module
/// (`closestCopy`, upstream `81559dcc`). `None` when the candidates are not
/// all copies or no copy is uniquely closest.
fn closest_copy<'a>(reference: &RefView, candidates: &[&'a Node]) -> Option<&'a Node> {
    let (first, _) = candidates
        .split_first()
        .filter(|(_, rest)| !rest.is_empty())?;
    let base = crate::pathutil::basename(&first.file_path);
    let mut best: Option<&'a Node> = None;
    let mut best_depth = 0usize;
    let mut unique = false;
    for &candidate in candidates {
        if candidate.qualified_name != first.qualified_name
            || candidate.kind != first.kind
            || crate::pathutil::basename(&candidate.file_path) != base
        {
            return None;
        }
        let depth = shared_dir_depth(&reference.file_path, &candidate.file_path);
        if best.is_none() || depth > best_depth {
            best_depth = depth;
            best = Some(candidate);
            unique = true;
        } else if depth == best_depth {
            unique = false;
        }
    }
    best.filter(|_| unique)
}

/// Fuzzy match — last resort with lower confidence (`matchFuzzy`,
/// `name-matcher.ts:1060-1088`).
pub fn match_fuzzy(reference: &RefView, context: &dyn ResolutionContext) -> Option<ResolvedRef> {
    // A Rust method call whose receiver was dropped takes no fuzzy guess
    // (KEEP-RUST, P15 R2); a bare Rust call still never reaches a method (R1).
    let rust_shape = rust_call_shape(reference, context);
    if rust_shape == Some(RustCallShape::Method) {
        return None;
    }
    let lower_name = reference.reference_name.to_lowercase();
    let mut candidates = nodes_with_lower_name(context, &lower_name);
    // The fuzzy fallback must not restore an expansion refused above.
    candidates.retain(|n| crate::cpp_receivers::macro_method_head(n).is_none());
    if candidates.len() > ambiguous_name_ceiling() {
        return None;
    }

    let callable_kinds = [NodeKind::Function, NodeKind::Method, NodeKind::Class];
    let case_insensitive = is_case_insensitive_language(reference.language);
    let python_shape = crate::python_values::python_call_shape(reference, context);
    let objc_shape = objc_call_shape(reference, context);
    let objc_c_call = objc_shape == Some(ObjcCallShape::CCall);
    let objc_send = objc_send_target(objc_shape);
    let objc_hierarchy = OnceCell::new();
    let java_bare = crate::java_scope::is_java_bare_call(reference);
    let java_call_scope = OnceCell::new();
    let ruby_bare = crate::ruby_scope::is_ruby_bare_call(reference);
    let cfml_bare = crate::cfml_scope::is_cfml_bare_call(reference);
    let kotlin_call = crate::kotlin_scope::is_kotlin_call(reference);
    let kotlin_bare =
        kotlin_call && crate::kotlin_scope::is_receiver_less_kotlin_call(reference, context);
    let kotlin_site = crate::kotlin_scope::KotlinSite::new(reference);
    let kotlin_std_chain = crate::kotlin_scope::std_chain_receiver(reference, context);
    let scala_bare = crate::scala_scope::is_scala_bare_call(reference);
    let csharp_type_ref = crate::csharp_types::is_csharp_type_ref(reference, context);
    // A bare C# name whose line shows no receiver (upstream #2151).
    let csharp_bare = crate::csharp_types::is_csharp_bare_name(reference)
        && has_no_receiver_on_line(reference, context);
    let swift_shape = crate::swift_scope::swift_call_shape(reference, context);
    let go_shape = crate::go_calls::go_call_shape(reference, context);
    let rust_scoped = crate::rust_scope::is_rust_bare_identifier(reference);
    let php_self = crate::php_scope::php_self_scope(reference, context);
    let bare_r = crate::r_scope::is_bare_r_call(reference, context);
    let dart_bare = crate::dart_scope::is_dart_bare_call(reference, context);
    let dart_type_ref = crate::dart_libraries::is_dart_type_ref(reference);
    let dart_prefix = if dart_type_ref {
        crate::dart_libraries::dart_import_prefix_of(reference, context)
    } else {
        None
    };
    let solidity_bare = crate::solidity_scope::is_receiver_less_solidity_call(reference, context);
    let callable_candidates = apply_language_gate(
        candidates
            .into_iter()
            .filter(|n| callable_kinds.contains(&n.kind))
            // A plain R call is no object's method (upstream #2177).
            .filter(|n| !(bare_r && n.kind == NodeKind::Method))
            // A bare Dart call stays in its class hierarchy (upstream #2145).
            .filter(|n| {
                !(dart_bare
                    && crate::dart_scope::is_dart_type_member(n, context)
                    && !crate::dart_scope::is_dart_method_in_scope(n, reference, context))
            })
            // A Dart constructor, only through its class (upstream #2380).
            .filter(|n| {
                !(reference.language == Language::Dart
                    && crate::dart_members::is_dart_constructor(n, context))
            })
            // A receiver-less Dart name, only what its library sees (upstream
            // #2386).
            .filter(|n| {
                !((dart_bare || dart_type_ref)
                    && !crate::dart_libraries::is_dart_top_level_visible(
                        n,
                        reference,
                        context,
                        dart_prefix.as_deref(),
                    ))
            })
            // C call syntax in Objective-C is no message, and a message to
            // `self` or `super` stays in the sender's hierarchy (upstream
            // #2150, #2179).
            .filter(|n| !(objc_c_call && crate::objc_scope::is_objc_member_kind(n.kind)))
            .filter(|n| {
                objc_send.is_none_or(|to_super| {
                    crate::objc_scope::is_objc_self_send_target(
                        n,
                        reference,
                        objc_hierarchy
                            .get_or_init(|| {
                                crate::objc_scope::objc_hierarchy_at(reference, context)
                            })
                            .as_deref(),
                        to_super,
                    )
                })
            })
            // A bare Java call reaches a method in scope (upstream #2126).
            .filter(|n| {
                !(java_bare
                    && n.kind == NodeKind::Method
                    && !java_call_scope
                        .get_or_init(|| crate::java_scope::JavaCallScope::of(reference, context))
                        .reaches(n, reference))
            })
            // A bare Ruby call in a class, only its ancestry (upstream #2147).
            .filter(|n| {
                !(ruby_bare
                    && n.kind == NodeKind::Method
                    && !crate::ruby_scope::is_ruby_method_in_scope(n, reference, context))
            })
            // A bare CFML call in a component, only its chain (upstream #2148).
            .filter(|n| {
                !(cfml_bare
                    && n.kind == NodeKind::Method
                    && !crate::cfml_scope::is_cfml_method_in_scope(n, reference, context))
            })
            // A bare Solidity call, only its contract's `is` chain (upstream
            // #2178).
            .filter(|n| {
                !(solidity_bare
                    && !crate::solidity_scope::is_solidity_member_in_scope(n, reference, context))
            })
            // Kotlin's visibility, member reach, number bitwise extensions
            // and standard chain names, as in exact matching (upstream
            // #2146, #2172, #2174, #2168).
            .filter(|n| {
                !kotlin_call
                    || crate::kotlin_scope::is_kotlin_top_level_visible(n, reference, context)
            })
            .filter(|n| !kotlin_bare || kotlin_site.reaches(n, context))
            .filter(|n| !crate::kotlin_scope::is_kotlin_number_bitwise(n, reference))
            .filter(|n| {
                kotlin_std_chain
                    .as_deref()
                    .is_none_or(|receiver| crate::kotlin_scope::is_std_chain_target(n, receiver))
            })
            // A bare Scala name, only a member in reach (upstream #2160).
            .filter(|n| {
                !scala_bare || crate::scala_scope::is_scala_member_in_scope(n, reference, context)
            })
            // A C# type position, only a type (upstream #2121).
            .filter(|n| !csharp_type_ref || crate::csharp_types::can_name_in_type_position(n))
            // A bare C# name, only a member in scope (upstream #2151).
            .filter(|n| {
                !csharp_bare
                    || crate::csharp_types::is_csharp_member_in_scope(n, reference, context)
            })
            .filter(|n| {
                python_shape.as_ref().is_none_or(|shape| {
                    crate::python_values::fits_python_call_shape(n, shape, reference, context)
                })
            })
            // A Swift call's shape, as in exact matching (upstream #2170).
            .filter(|n| {
                swift_shape.as_ref().is_none_or(|shape| {
                    crate::swift_scope::is_swift_call_target(n, shape, reference, context)
                })
            })
            // A Go call's shape, as in exact matching (upstream #2167).
            .filter(|n| {
                go_shape
                    .as_ref()
                    .is_none_or(|shape| crate::go_calls::is_go_call_target(n, shape))
            })
            // A bare Rust name, only what is in scope (upstream #2124, #2214).
            .filter(|n| {
                !rust_scoped || crate::rust_scope::is_rust_name_in_scope(n, reference, context)
            })
            // A PHP call through `$this` / `self` / `parent`, only the class
            // hierarchy's method (upstream #2142).
            .filter(|n| {
                php_self
                    .as_ref()
                    .is_none_or(|scope| n.kind == NodeKind::Method && scope.admits(n, context))
            })
            // `new …MockData()` makes an instance of a type; a method is never
            // what it names (upstream #2141).
            .filter(|n| {
                !(reference.reference_kind == EdgeKind::Instantiates && n.kind == NodeKind::Method)
            })
            // Names are case-sensitive in every language but a handful: a
            // Java `@Test` is not a `test()` method, TS `Mock()` not `mock`,
            // Python `Path(…)` not `path`. Only those whose identifiers
            // resolve regardless of case use this fallback's lowercase index
            // as such (upstream #2139).
            .filter(|n| case_insensitive || n.name == reference.reference_name)
            .collect(),
        reference,
    );

    let same_language: Vec<Arc<Node>> = callable_candidates
        .iter()
        .filter(|n| n.language == reference.language)
        .cloned()
        .collect();
    // Upstream #2386 also prefers a Dart library's own declaration here. The
    // port leaves it out, as it can never apply: exact matching keeps every
    // own declaration this strategy keeps, so it has resolved the name
    // already, and where exact matching declines past the ambiguity ceiling,
    // this strategy declines first, on the unfiltered set.
    let final_candidates = if !same_language.is_empty() {
        same_language
    } else {
        callable_candidates
    };

    // Every gate below judges the ONE candidate this strategy would commit to,
    // never the candidate set: filtering the unreachable ones out of a crowd
    // would leave a single survivor and hand it every call of that name.
    // These gates may reject a unique guess; they must never manufacture one
    // (upstream v1.6.1 `matchFuzzy`). Cross-file visibility and sealed modules
    // are enforced post-pipeline for every strategy.
    let [candidate] = final_candidates.as_slice() else {
        return None;
    };
    let bare_js_rejects = is_bare_js_call(reference, context)
        && (is_type_member_kind(candidate.kind)
            || (candidate.file_path != reference.file_path
                && is_locally_bound_js_name(
                    &reference.reference_name,
                    &reference.file_path,
                    context,
                )));
    // A name the file binds from outside the repository names nothing in it,
    // for every reference kind (upstream #2120, #2134).
    let out_of_repo = is_js_family(reference.language)
        && is_out_of_repo_binding(&reference.reference_name, reference, context);
    if bare_js_rejects
        || out_of_repo
        // A bare supertype its ES module doesn't import is the module's own
        // or a global one, here as in exact matching (upstream #2726).
        || crate::ts_global_scope::is_out_of_scope_bare_supertype(candidate, reference, context)
        || (candidate.kind == NodeKind::Method
            && (is_bare_go_call(reference, context) || rust_shape == Some(RustCallShape::Bare)))
        // A bare PHP call is a function call (case-insensitive, so fuzzy may
        // find one): never the class `View` for `view(…)`, never a method
        // (upstream #2103).
        || (candidate.kind != NodeKind::Function
            && crate::php_scope::is_bare_php_call(reference, context))
        // A builtin method call (`res.text()`) whose only same-named project
        // symbol is some function's closure must decline (#1708).
        || !is_lexically_reachable(candidate, reference, context)
    {
        return None;
    }
    // Another language family's candidate is the weaker guess (upstream
    // #3052): a `.tsx` file's call into `.ts` is not one.
    let is_cross_language = !same_language_family(candidate.language, reference.language);
    Some(ResolvedRef::new(
        reference.clone(),
        candidate.id.clone(),
        if is_cross_language { 0.3 } else { 0.5 },
        ResolvedBy::Fuzzy,
    ))
}

/// Resolve a `::`-scoped factory chain (`matchScopedCallChain`,
/// `name-matcher.ts:583-598`).
pub fn match_scoped_call_chain(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (inner, method) = parse_chain_shape(&reference.reference_name)?;
    if !inner.contains("::") {
        return None;
    }
    let factory_class = &inner[..inner.rfind("::").unwrap()];
    let ret = lookup_callee_return_type(&inner, reference, context)?;
    let resolved_class = if ret == "self" {
        factory_class.to_string()
    } else {
        ret
    };
    resolve_method_on_type(
        &resolved_class,
        &method,
        reference,
        context,
        0.85,
        ResolvedBy::InstanceMethod,
        None,
        0,
    )
}

/// Resolve a dotted chained static-factory / fluent call (`matchDottedCallChain`,
/// `name-matcher.ts:620-678`).
///
/// NOTE: the Go bare-factory fallback (name-matcher.ts:632-657) calls into
/// `matchByExactName`/`matchFuzzy`; we keep the structure but the deterministic
/// core only relies on the declared-return-type path. Construction-via-bare-call
/// (`CONSTRUCTS_VIA_BARE_CALL`, name-matcher.ts:608) is mirrored.
pub fn match_dotted_call_chain(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (inner, method) = parse_chain_shape(&reference.reference_name)?;
    let last_dot = inner.rfind('.');

    match last_dot {
        None | Some(0) => {
            // Go bare package-level factory (name-matcher.ts:632-658).
            if reference.language == Language::Go {
                if let Some(ret) = lookup_callee_return_type(&inner, reference, context) {
                    return resolve_method_on_type(
                        &ret,
                        &method,
                        reference,
                        context,
                        0.85,
                        ResolvedBy::InstanceMethod,
                        imported_fqn_of(&ret, reference, context).as_deref(),
                        0,
                    );
                }
                let bare_ref = RefView {
                    reference_name: method.clone(),
                    ..reference.clone()
                };
                let bare_match = match_by_exact_name(&bare_ref, context)
                    .or_else(|| match_fuzzy(&bare_ref, context));
                return bare_match.map(|m| ResolvedRef {
                    original: reference.clone(),
                    ..m
                });
            }
            // C#: a bare call (`GetMailer().Send()`) is to a method of the
            // types around it; the receiver is what that method returns
            // (upstream #3388).
            if reference.language == Language::CSharp {
                return crate::csharp_calls::match_csharp_call_result_call(
                    &inner, &method, reference, context,
                );
            }
            // Constructor receiver in construct-via-bare-call languages
            // (name-matcher.ts:659-667).
            if !constructs_via_bare_call(reference.language)
                || !inner.chars().next().is_some_and(|c| c.is_uppercase())
            {
                return None;
            }
            resolve_method_on_type(
                &inner,
                &method,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
                imported_fqn_of(&inner, reference, context).as_deref(),
                0,
            )
        }
        Some(_)
            if reference.language == Language::CSharp
                && crate::csharp_calls::is_self_call_result_inner(&inner) =>
        {
            // C#: `this.GetMailer().Send()` and `base.GetMailer().Send()`
            // likewise (upstream #3388).
            crate::csharp_calls::match_csharp_call_result_call(&inner, &method, reference, context)
        }
        Some(dot) => {
            // Factory/fluent receiver (name-matcher.ts:670-677).
            let factory_class = inner[..dot].rsplit('.').next()?;
            let factory_method = &inner[dot + 1..];
            if factory_class.is_empty() || factory_method.is_empty() {
                return None;
            }
            let ret = lookup_callee_return_type(
                &format!("{factory_class}::{factory_method}"),
                reference,
                context,
            )?;
            resolve_method_on_type(
                &ret,
                &method,
                reference,
                context,
                0.85,
                ResolvedBy::InstanceMethod,
                imported_fqn_of(&ret, reference, context).as_deref(),
                0,
            )
        }
    }
}

/// `CONSTRUCTS_VIA_BARE_CALL` (name-matcher.ts:608).
fn constructs_via_bare_call(language: Language) -> bool {
    matches!(
        language,
        Language::Kotlin | Language::Swift | Language::Scala | Language::Dart
    )
}

/// Matches `/^(.+)\(\)\.(\w+)$/` (name-matcher.ts:565,587,624).
fn parse_chain_shape(name: &str) -> Option<(String, String)> {
    let suffix_start = name.rfind("().")?;
    let inner = &name[..suffix_start];
    let method = &name[suffix_start + 3..];
    if inner.is_empty() || method.is_empty() || !is_word(method) {
        return None;
    }
    Some((inner.to_string(), method.to_string()))
}

/// `importedFqnOf` (`name-matcher.ts:685-692`).
fn imported_fqn_of(
    type_name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    context
        .get_import_mappings(&reference.file_path, reference.language)
        .into_iter()
        .find(|i| i.local_name == type_name)
        .map(|i| i.source)
}

/// Whether every function [`lookup_callee_return_type`] could have taken
/// for the C++ `callee` records `ret` as its return type: a bare callee's
/// functions of that name, a qualified one's of that tail.
fn cpp_callee_return_types_agree(
    callee: &str,
    ret: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let parts: Vec<&str> = callee.split("::").filter(|s| !s.is_empty()).collect();
    let Some((method, scope)) = parts.split_last() else {
        return true;
    };
    let want = scope.join("::");
    nodes_named(context, method)
        .iter()
        .filter(|n| {
            matches!(n.kind, NodeKind::Method | NodeKind::Function)
                && n.language == reference.language
                && n.return_type.as_ref().is_some_and(|r| !r.is_empty())
        })
        .filter(|n| {
            if scope.is_empty() {
                n.kind == NodeKind::Function
            } else {
                let qualified = format!("{want}::{method}");
                n.qualified_name == qualified
                    || n.qualified_name.ends_with(&format!("::{qualified}"))
                    || qualified.ends_with(&format!("::{}", n.qualified_name))
            }
        })
        .all(|n| n.return_type.as_deref() == Some(ret))
}

/// `lookupCalleeReturnType` (`name-matcher.ts:440-475`).
fn lookup_callee_return_type(
    callee: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let mut method = callee.to_string();
    let mut cls: Option<String> = None;
    if callee.contains("::") {
        let parts: Vec<&str> = callee.split("::").filter(|s| !s.is_empty()).collect();
        method = parts.last().copied().unwrap_or(callee).to_string();
        cls = Some(parts[..parts.len() - 1].join("::"));
    }
    let candidates: Vec<Arc<Node>> = nodes_named(context, &method)
        .into_iter()
        .filter(|n| {
            matches!(n.kind, NodeKind::Method | NodeKind::Function)
                && n.language == reference.language
                && n.return_type.as_ref().is_some_and(|r| !r.is_empty())
        })
        .collect();

    if let Some(cls) = cls {
        let want = format!("{cls}::{method}");
        return candidates
            .iter()
            .find(|n| {
                n.qualified_name == want
                    || n.qualified_name.ends_with(&format!("::{want}"))
                    || want.ends_with(&format!("::{}", n.qualified_name))
            })
            .and_then(|n| n.return_type.clone());
    }
    candidates
        .iter()
        .find(|n| n.kind == NodeKind::Function)
        .and_then(|n| n.return_type.clone())
}

/// How a call the extractor recorded by its bare name is written in the
/// source (upstream #2223 `bareCallReceiver`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BareCallReceiver {
    /// `this.m()`, `self.m()`, `super.m()`, `super().m()`.
    OwnObject,
    /// Any other receiver: `window.$events.m()`, `make().m()`, `self.0.m()`.
    /// `receiver` is the end of the receiver's text, its last 40 characters;
    /// `links` are the member names between `this` and the method, for a
    /// `this.a.b.m()` chain.
    Other {
        receiver: String,
        links: Vec<String>,
    },
}

/// An ASCII word character or `$` (JS `[\w$]`).
fn is_js_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// Where the receiver of a bare-recorded call is written, read from up to
/// eight source lines from the reference's column: the first `name` not
/// preceded by a word character and followed (past `<…>` or Scala `[…]` type
/// arguments) by `(` or `{`, whose preceding text ends in `.` or `?.`.
/// `None` for a call written bare, or not found.
pub(crate) fn bare_call_receiver(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<BareCallReceiver> {
    let name = reference.reference_name.as_str();
    if reference.reference_kind != EdgeKind::Calls || !is_simple_js_identifier(name) {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let start = usize::try_from(reference.line).ok()?.checked_sub(1)?;
    let end = (start + 8).min(facts.line_count());
    if start >= end {
        return None;
    }
    let window = facts.join_lines(start, end, "\n");
    let column = usize::try_from(reference.column).unwrap_or(0);
    let text = window.get(column..)?;
    let tail = Regex::new(&format!(
        r"^{}\s*(?:<[^<>()]*>|\[(?:[^\[\]]|\[[^\[\]]*\])*\])?\s*[({{]",
        regex::escape(name)
    ))
    .ok()?;
    let at = text.match_indices(name).map(|(at, _)| at).find(|&at| {
        !text[..at].bytes().next_back().is_some_and(is_js_word_byte) && tail.is_match(&text[at..])
    })?;
    let before = text[..at].trim_end();
    let head = before.strip_suffix('.')?;
    let head = head.strip_suffix('?').unwrap_or(head).trim_end();
    static OWN_OBJECT: OnceLock<Regex> = OnceLock::new();
    static SUPER_CALL: OnceLock<Regex> = OnceLock::new();
    static THIS_CHAIN: OnceLock<Regex> = OnceLock::new();
    let own_object = OWN_OBJECT.get_or_init(|| {
        Regex::new(r"(?:^|[^A-Za-z0-9_$.])(?:this|self|super|Self)$").expect("own object")
    });
    let super_call = SUPER_CALL
        .get_or_init(|| Regex::new(r"(?:^|[^A-Za-z0-9_$.])super\s*\([^()]*\)$").expect("super()"));
    if own_object.is_match(head) || super_call.is_match(head) {
        return Some(BareCallReceiver::OwnObject);
    }
    let this_chain = THIS_CHAIN.get_or_init(|| {
        Regex::new(r"(?:^|[^A-Za-z0-9_$.#])((?:this|super)(?:\s*\??\.\s*#?[A-Za-z0-9_$]+)+)$")
            .expect("this chain")
    });
    let links = this_chain
        .captures(head)
        .map(|chain| {
            chain[1]
                .split('.')
                .skip(1)
                .map(|link| {
                    link.chars()
                        .filter(|c| !c.is_whitespace() && *c != '?')
                        .collect()
                })
                .collect()
        })
        .unwrap_or_default();
    let skip = head.chars().count().saturating_sub(40);
    Some(BareCallReceiver::Other {
        receiver: head.chars().skip(skip).collect(),
        links,
    })
}

/// Whether a call recorded by its bare name is written on something other
/// than the caller's own object (upstream #2221, #2223
/// `isCollapsedNonRecursion`).
fn is_collapsed_non_recursion(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    match bare_call_receiver(reference, context) {
        None | Some(BareCallReceiver::OwnObject) => false,
        Some(BareCallReceiver::Other { links, .. }) => {
            !(is_js_family(reference.language)
                && is_collapsed_self_recursion(&links, reference, context))
        }
    }
}

/// Whether a collapsed `this.<field>.m()` inside `m` can be `m` itself: only
/// when the class declares the field as its own type, a tree node's
/// `this.left.insert(v)` (upstream #2221 `isCollapsedSelfRecursion`).
fn is_collapsed_self_recursion(
    links: &[String],
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let [link] = links else {
        return false;
    };
    if link.contains('(') {
        return false;
    }
    let field = link.strip_prefix('#').unwrap_or(link);
    let Some(caller) = context.get_node_by_id_shared(&reference.from_node_id) else {
        return false;
    };
    let Some(cut) = caller.qualified_name.rfind("::").filter(|&cut| cut > 0) else {
        return false;
    };
    let owner = caller.qualified_name[..cut]
        .rsplit("::")
        .next()
        .unwrap_or_default();
    let Some(class) = context
        .get_nodes_in_file_shared(&reference.file_path)
        .into_iter()
        .find(|node| {
            node.kind == NodeKind::Class
                && node.name == owner
                && node.start_line <= reference.line
                && node.end_line >= reference.line
        })
    else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let first = usize::try_from(class.start_line)
        .unwrap_or(1)
        .saturating_sub(1);
    let last = usize::try_from(class.end_line)
        .unwrap_or(0)
        .min(facts.line_count());
    if first >= last {
        return false;
    }
    let body = facts.join_lines(first, last, "\n");
    let field = regex::escape(field);
    let annotated = Regex::new(&format!(
        r"(?m)(?:^|[\s(,])#?{field}\s*[?!]?\s*:\s*([A-Za-z_$][A-Za-z0-9_$]*)"
    ));
    let constructed = Regex::new(&format!(
        r"(?-u:\b)this\.{field}\s*=\s*new\s+([A-Za-z_$][A-Za-z0-9_$]*)"
    ));
    let declared = annotated
        .ok()
        .and_then(|re| re.captures(&body).map(|c| c[1].to_string()))
        .or_else(|| {
            constructed
                .ok()
                .and_then(|re| re.captures(&body).map(|c| c[1].to_string()))
        });
    declared.as_deref() == Some(owner)
}

/// A declaration's dotted owner path: its file's `package` clauses, then its
/// enclosing types (`cats.kernel.instances`, `cats.Functor`; upstream #2229
/// `ownerPathOf`).
fn owner_path_of(node: &Node, context: &dyn ResolutionContext) -> String {
    static PACKAGE: OnceLock<Regex> = OnceLock::new();
    let package = PACKAGE.get_or_init(|| {
        Regex::new(r"(?m)^\s*package\s+([A-Za-z0-9_.]+)\s*;?\s*$").expect("package clause")
    });
    let text = context.read_file(&node.file_path).unwrap_or_default();
    let pkg = package
        .captures_iter(&text)
        .map(|c| c[1].to_string())
        .collect::<Vec<_>>()
        .join(".");
    let owners = node
        .qualified_name
        .rfind("::")
        .filter(|&cut| cut > 0)
        .map(|cut| node.qualified_name[..cut].replace("::", "."))
        .unwrap_or_default();
    [pkg.as_str(), owners.as_str()]
        .into_iter()
        .filter(|part| {
            !part.is_empty() && !(!pkg.is_empty() && *part == owners && owners.starts_with(&pkg))
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// The supertype an inheritance ref names when the name is the declaring
/// type's own: the other type of that name the written qualifier
/// (`cats.kernel.instances.`, `Functor.`) leads to by its owner path, or
/// `None` unless exactly one fits (upstream #2229 `otherSupertypeNamed`).
fn other_supertype_named(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let name = reference
        .reference_name
        .rsplit("::")
        .next()
        .and_then(|tail| tail.rsplit('.').next())
        .unwrap_or_default();
    if name.is_empty() {
        return None;
    }
    let line = usize::try_from(reference.line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .and_then(|index| {
            context
                .source_facts(&reference.file_path)
                .and_then(|facts| facts.raw_line(index).map(str::to_string))
        })
        .unwrap_or_default();
    let column = usize::try_from(reference.column).unwrap_or(0);
    let rest = line.get(column..).unwrap_or_default();
    let qualifier = Regex::new(&format!(
        r"^\s*((?:[A-Za-z0-9_$]+\.)+){}(?-u:\b)",
        regex::escape(name)
    ))
    .ok()
    .and_then(|re| {
        re.captures(rest)
            .map(|c| c[1].trim_end_matches('.').to_string())
    })
    .unwrap_or_default();
    let candidates: Vec<Arc<Node>> = nodes_named(context, name)
        .into_iter()
        .filter(|node| {
            node.id != reference.from_node_id
                && node_is_eligible_target(reference.reference_kind, node)
                && same_language_family(node.language, reference.language)
                && (qualifier.is_empty() || {
                    let path = owner_path_of(node, context);
                    path == qualifier || path.ends_with(&format!(".{qualifier}"))
                })
        })
        .collect();
    // Among several, the declaring file's own, then for `implements` a
    // protocol, interface or trait (upstream #2242): SDWebImage's
    // `@interface SDWebImageCacheKeyFilter : NSObject <SDWebImageCacheKeyFilter>`.
    let mut pool = candidates;
    if pool.len() > 1 && pool.iter().any(|n| n.file_path == reference.file_path) {
        pool.retain(|n| n.file_path == reference.file_path);
    }
    let conformable = |n: &Arc<Node>| {
        matches!(
            n.kind,
            NodeKind::Protocol | NodeKind::Interface | NodeKind::Trait
        )
    };
    if pool.len() > 1
        && reference.reference_kind == EdgeKind::Implements
        && pool.iter().any(conformable)
    {
        pool.retain(conformable);
    }
    let [candidate] = pool.as_slice() else {
        return None;
    };
    Some(ResolvedRef::new(
        reference.clone(),
        candidate.id.clone(),
        0.8,
        ResolvedBy::QualifiedName,
    ))
}

/// Reference kinds a bare JS/TS local can be: a call, a value (function refs
/// included), a construction (upstream `JS_LOCAL_REF_KINDS`).
fn is_js_local_ref_kind(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls | EdgeKind::References | EdgeKind::Instantiates
    )
}

/// A name the calling JS/TS function binds itself shadows the file's own
/// (upstream #2226, in `matchReference`): lodash's `mixin(object, …)` calling
/// `object(this.__wrapped__)` is its parameter, whichever strategy (fuzzy
/// included) found a `function object`. A target of another name is what the
/// local was followed to (`const selected = useStore(s => s.reset);
/// selected()` is the store's `reset`) and stays.
pub fn veto_js_local_shadow(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    // Only a JS/TS function binds a local here ([`js_function_local_scope`]
    // answers `None` for any other language), so nothing else is read for
    // another language's reference.
    if !is_js_family(reference.language) || !is_js_local_ref_kind(reference.reference_kind) {
        return Some(result);
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if target.name == reference.reference_name && is_outside_js_local(&target, reference, context) {
        return None;
    }
    Some(result)
}

/// Whether an import-resolved `result` is the file's import of the
/// reference's name while the calling code binds that name itself in a
/// scope that holds at the reference (upstream #2732, #3345
/// `isImportShadowedByJsBinding`): bitwarden's `pick(…, isAvailable: (f:
/// string) => boolean)` calling `isAvailable(f)` means its parameter, not
/// the file's `import { isAvailable } from './sdk'`, and so does a local or
/// a nested function in a function around the call. A member call,
/// `stream.onAbort()`, is answered through the import of its receiver,
/// which is read where the call is written as a bare name is: a callback
/// parameter named `stream` is the receiver. The import resolver answers
/// before [`veto_js_local_shadow`]'s check, which reads the whole
/// function's text: too coarse for an import, whose link is usually right.
/// A parameter or a local is a value, which hides no interface or type
/// alias (`let coords: Bounds`).
pub(crate) fn is_import_shadowed_by_js_binding(
    result: &ResolvedRef,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if result.resolved_by != ResolvedBy::Import
        || !is_js_family(reference.language)
        || !is_js_local_ref_kind(reference.reference_kind)
    {
        return false;
    }
    let mut segments = reference.reference_name.split('.');
    let name = segments.next().unwrap_or_default();
    if !is_simple_js_identifier(name) || !segments.all(is_simple_js_identifier) {
        return false;
    }
    let member = name.len() < reference.reference_name.len();
    if member && reference.reference_kind != EdgeKind::Calls {
        return false;
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return false;
    };
    if (!member && target.name != name)
        || matches!(target.kind, NodeKind::Interface | NodeKind::TypeAlias)
    {
        return false;
    }
    if member && import_binding_named(name, reference, context).is_none() {
        return false;
    }
    // A JSX tag is [`crate::jsx_tags::gate_jsx_local_tag`]'s to judge.
    if crate::jsx_tags::is_jsx_tag(reference, context) {
        return false;
    }
    // No function binds a name its file never does (read once per file and
    // name).
    if !is_locally_bound_js_name(name, &reference.file_path, context) {
        return false;
    }
    if !member
        && reference.reference_kind == EdgeKind::Calls
        && bare_call_receiver(reference, context).is_some()
    {
        return false;
    }
    crate::js_call_scope::binding_around_reference(name, reference, context, Some(&target))
}

/// Whether a JS/TS call recorded by its bare name was written on the
/// instance, `this.findAll(q)` or `super.findAll(q)` (upstream #3345
/// `isJsThisCall`): the extractor drops the `this.`, so the file's `import
/// { findAll }` would otherwise claim the method call.
pub(crate) fn is_js_this_call(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    is_js_family(reference.language)
        && !starts_with_its_name(reference, context)
        && matches!(
            bare_call_receiver(reference, context),
            Some(BareCallReceiver::OwnObject)
        )
}

/// Whether the reference's line holds its name, whole, at its column: a
/// call written bare, which no receiver precedes there, as
/// [`bare_call_receiver`] would find after compiling its pattern.
fn starts_with_its_name(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let name = reference.reference_name.as_str();
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(line) = usize::try_from(reference.line)
        .ok()
        .and_then(|line| line.checked_sub(1))
        .and_then(|index| facts.raw_line(index))
    else {
        return false;
    };
    let column = usize::try_from(reference.column).unwrap_or(usize::MAX);
    line.get(column..).is_some_and(|rest| {
        rest.starts_with(name)
            && !rest
                .as_bytes()
                .get(name.len())
                .copied()
                .is_some_and(crate::js_call_scope::is_js_word_byte)
    })
}

/// Whether `node` lies outside the function that binds the reference's name
/// itself ([`js_function_local_scope`]; upstream `isOutsideJsLocal`).
fn is_outside_js_local(node: &Node, reference: &RefView, context: &dyn ResolutionContext) -> bool {
    // Only a function that binds the name itself has a local of it; most do
    // not, so that is read first and the receiver (a regex per call) only
    // for one that does.
    let Some((start, end)) = js_function_local_scope(&reference.reference_name, reference, context)
    else {
        return false;
    };
    // `const indexName = this.dataSource.namingStrategy.indexName(…)`: a
    // member, whatever the local's name.
    if reference.reference_kind == EdgeKind::Calls
        && bare_call_receiver(reference, context).is_some()
    {
        return false;
    }
    !(node.file_path == reference.file_path && start <= node.start_line && node.start_line <= end)
}

/// The lines of the JS/TS function a reference sits in when that function
/// binds the name itself, a parameter or a `var` / `let` / `const` above the
/// reference (upstream #2226 `jsFunctionLocalScope`). Such a name is the
/// local, never a same-named function declared elsewhere: every lodash
/// helper lives inside `runInContext`, so `baseHas(object, key)`'s `object`
/// reached a `function object() {}` an IIFE declares there. `None` when the
/// function does not bind it.
pub(crate) fn js_function_local_scope(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<(i64, i64)> {
    if !is_js_family(reference.language) || !is_simple_js_identifier(name) {
        return None;
    }
    let function = context.get_node_by_id_shared(&reference.from_node_id)?;
    if !matches!(function.kind, NodeKind::Function | NodeKind::Method)
        || function.start_line > reference.line
        || function.end_line < reference.line
    {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    // Every function that starts on the same line has the same code through
    // the reference's line, so they share the answer (upstream #2334).
    let key = format!("{}\0{}\0{name}", function.start_line, reference.line);
    facts
        .node_decision("js_code_binds", &key, |facts| {
            js_code_binds_name(name, &function, reference.line, facts)
        })
        .then_some((function.start_line, function.end_line))
}

/// Whether `function`'s code from its first line through `line` declares
/// `name` with `var` / `let` / `const` or names it in a parameter list
/// (upstream `jsCodeBindsName`), comments and strings blanked.
pub(crate) fn js_code_binds_name(
    name: &str,
    function: &Node,
    line: i64,
    facts: &SourceFacts,
) -> bool {
    let Some(start) = usize::try_from(function.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return false;
    };
    let through = usize::try_from(line.min(function.end_line))
        .unwrap_or(0)
        .min(facts.line_count());
    if start >= through {
        return false;
    }
    let code = crate::strip_comments::strip_comments_for_regex(
        &facts.join_lines(start, through, "\n"),
        crate::strip_comments::CommentLang::JavaScript,
    );
    if js_declares_name(&code, name) {
        return true;
    }
    // A parameter list, never a control-flow head (`if (openMarkerClose) {`):
    // the list each whole occurrence of the name sits in, read back over the
    // balanced groups before it, once per list, when no `if` / `while` /
    // `for` / `switch` / `with` precedes it (upstream's `(?<!…)`
    // lookbehind), read as a balanced group (upstream #2732
    // `jsParameterListPattern`).
    let mut tried = None;
    code.match_indices(name).any(|(at, _)| {
        if !crate::js_call_scope::is_whole_name_at(&code, at, name)
            || !crate::js_call_scope::may_name_a_parameter(&code, at, name)
        {
            return false;
        }
        let Some(open) = crate::js_call_scope::enclosing_open_paren(&code, at) else {
            return false;
        };
        if tried == Some(open) {
            return false;
        }
        tried = Some(open);
        !follows_control_keyword(&code[..open])
            && crate::js_call_scope::parameter_list_binds(
                &code,
                open,
                name,
                crate::js_call_scope::ReturnType::OneLine,
            )
            .is_some()
    })
}

/// Whether `code` declares `name` with `var` / `let` / `const`: a match of
/// `(?-u:\b)(?:const|let|var)\s+{name}(?![\w$])`, found left to right
/// without overlap, that no `,`, `]` or `}` follows past whitespace. Destructuring
/// re-binds what a call returns under the same name (`const { t } =
/// useI18n()`), which is the same-named function more often than not, so
/// `const a, …` / `[a]` / `{ a }` forms (`(?!\s*[,\]}])` upstream) do not
/// count. `name` is a simple JS identifier.
fn js_declares_name(code: &str, name: &str) -> bool {
    let bytes = code.as_bytes();
    let is_word = |at: usize| {
        bytes
            .get(at)
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    };

    // Where the last match ended: the next one starts at or after it.
    let mut searched = 0;
    for at in 0..bytes.len() {
        if at < searched || (at > 0 && is_word(at - 1)) {
            continue;
        }
        let Some(keyword) = ["const", "let", "var"]
            .into_iter()
            .find(|keyword| bytes[at..].starts_with(keyword.as_bytes()))
        else {
            continue;
        };
        let after = &code[at + keyword.len()..];
        let spaced = after.trim_start();
        if spaced.len() == after.len() || !spaced.starts_with(name) {
            continue;
        }
        let end = code.len() - spaced.len() + name.len();
        // No `[\w$]` after the name (upstream #2732: `const syncState$`
        // declares no `syncState`).
        if bytes
            .get(end)
            .copied()
            .is_some_and(crate::js_call_scope::is_js_word_byte)
        {
            continue;
        }
        if !code[end..].trim_start().starts_with([',', ']', '}']) {
            return true;
        }
        searched = end;
    }
    false
}

/// Whether `before` ends, past trailing whitespace, with `if`, `while`,
/// `for`, `switch` or `with` as a whole word.
fn follows_control_keyword(before: &str) -> bool {
    let before = before.trim_end();
    ["if", "while", "for", "switch", "with"]
        .iter()
        .any(|keyword| {
            before.strip_suffix(keyword).is_some_and(|head| {
                !head
                    .bytes()
                    .next_back()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
        })
}

/// C has no methods, and C code cannot call a C++ one (upstream #2234, in
/// `matchReference`): hiredis' function pointer `c->funcs->read(c, buf, …)`
/// and redis' POSIX `read(fd, buf, n)` are no Qt adapter's `read`.
pub fn veto_c_method_target(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if reference.language == Language::C
        && reference.reference_kind == EdgeKind::Calls
        && context
            .get_node_by_id_shared(&result.target_node_id)
            .is_some_and(|target| target.kind == NodeKind::Method)
    {
        return None;
    }
    Some(result)
}

/// How a bare Objective-C name is written at its site (upstream #2150
/// `objcCallShape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjcCallShape {
    /// C call syntax (`completionBlock()`): a function, a block or a function
    /// pointer, never a method or property.
    CCall,
    /// A message to `self` or `[self class]`, whose receiver the extractor
    /// drops.
    SelfSend,
    /// A message to `super`.
    SuperSend,
}

/// Whether a shape is a message to `self` (`Some(false)`) or to `super`
/// (`Some(true)`), which reach only the sender's hierarchy.
fn objc_send_target(shape: Option<ObjcCallShape>) -> Option<bool> {
    match shape {
        Some(ObjcCallShape::SelfSend) => Some(false),
        Some(ObjcCallShape::SuperSend) => Some(true),
        _ => None,
    }
}

/// The shape of the Objective-C call `reference` (a bare name or selector) on
/// its line, `None` when the line shows neither.
fn objc_call_shape(reference: &RefView, context: &dyn ResolutionContext) -> Option<ObjcCallShape> {
    static SELECTOR: OnceLock<Regex> = OnceLock::new();
    static MESSAGE: OnceLock<Regex> = OnceLock::new();
    static SUPER: OnceLock<Regex> = OnceLock::new();
    static SELF: OnceLock<Regex> = OnceLock::new();
    if reference.language != Language::ObjC
        || reference.reference_kind != EdgeKind::Calls
        || !SELECTOR
            .get_or_init(|| {
                Regex::new(r"^[A-Za-z_][0-9A-Za-z_]*:*(?:[0-9A-Za-z_]+:)*$").expect("selector")
            })
            .is_match(&reference.reference_name)
    {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let index = usize::try_from(reference.line - 1)
        .ok()
        .filter(|&index| index < facts.line_count())?;
    let line = facts.line(index);
    let name = reference.reference_name.split(':').next()?;
    if name.is_empty() {
        return None;
    }
    let word = Regex::new(&format!(r"\b{}\b", regex_escape(name))).ok()?;
    let message = MESSAGE.get_or_init(|| Regex::new(r"\[\s*[\w.]+\s+$").expect("message"));
    let to_super = SUPER.get_or_init(|| Regex::new(r"\[\s*super\s+$").expect("super"));
    let to_self =
        SELF.get_or_init(|| Regex::new(r"\[\s*(?:self|\[\s*self\s+class\s*\])\s+$").expect("self"));
    let mut shape = None;
    for found in word.find_iter(line) {
        // Not a member written after `.` (`object.name`), nor the tail of a
        // longer word.
        if line[..found.start()]
            .chars()
            .next_back()
            .is_some_and(|c| c == '.' || c == '_' || c.is_alphanumeric())
        {
            continue;
        }
        let before = &line[..found.start()];
        let after = &line[found.end()..];
        if after.trim_start().starts_with('(') && !message.is_match(before) {
            shape.get_or_insert(ObjcCallShape::CCall);
        } else if to_super.is_match(before) {
            return Some(ObjcCallShape::SuperSend);
        } else if to_self.is_match(before) {
            return Some(ObjcCallShape::SelfSend);
        }
    }
    shape
}

/// The name matcher's self vetoes (upstream `matchReference`): a result that
/// lands on the reference's own node is the caller only when nothing rules it
/// out. A call written on another object is not (#2221, #2223); a type never
/// inherits from itself, so the other type of its name the qualifier leads to
/// is chosen instead (#2229); and a value's initializer never calls the value
/// (#2223).
pub fn veto_self_target(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if result.target_node_id != reference.from_node_id {
        return Some(result);
    }
    if is_collapsed_non_recursion(reference, context) {
        return None;
    }
    if crate::types::is_inheritance_ref(reference.reference_kind) {
        return other_supertype_named(reference, context);
    }
    if reference.reference_kind == EdgeKind::Calls
        && context
            .get_node_by_id_shared(&reference.from_node_id)
            .is_some_and(|from| {
                matches!(
                    from.kind,
                    NodeKind::Variable | NodeKind::Constant | NodeKind::Field | NodeKind::Property
                )
            })
    {
        return None;
    }
    Some(result)
}

/// Match all strategies in order of confidence (`matchReference`,
/// `name-matcher.ts:1093-1157`).
/// The decorators that make an ArkTS function an attribute helper a chained
/// attribute may name (upstream `ARKUI_ATTRIBUTE_DECORATORS`).
const ARKUI_ATTRIBUTE_DECORATORS: [&str; 4] = ["Extend", "Styles", "AnimatableExtend", "Builder"];

/// The one ArkTS function named `attribute` that an attribute decorator
/// marks, at 0.85; none when there is no such helper or more than one
/// (upstream's `preferCallSiteFile` only reorders before its `chosen.length
/// !== 1` check, as [`crate::scala_scope::match_scala_symbolic_type`] has it).
fn match_arkui_attribute(
    reference: &RefView,
    attribute: &str,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let candidates: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(attribute)
        .into_iter()
        .filter(|node| {
            node.language == Language::ArkTs
                && node.kind == NodeKind::Function
                && node
                    .decorators
                    .iter()
                    .any(|decorator| ARKUI_ATTRIBUTE_DECORATORS.contains(&decorator.as_str()))
        })
        .collect();
    let chosen = if candidates.len() > 1 {
        prefer_call_site_file(candidates, &reference.file_path)
    } else {
        candidates
    };
    match chosen.as_slice() {
        [only] => Some(ResolvedRef::new(
            reference.clone(),
            only.id.clone(),
            0.85,
            ResolvedBy::ExactMatch,
        )),
        _ => None,
    }
}

pub fn match_reference(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    // A chained ArkUI attribute, written with a leading dot (`.titleStyle`,
    // `.width`), links only an attribute helper a decorator marks, and by no
    // other strategy: a framework attribute on nearly every UI line would
    // otherwise bind any same-named symbol (upstream #1186; on the
    // OpenHarmony samples that made 36k wrong edges).
    if reference.language == Language::ArkTs
        && let Some(attribute) = reference.reference_name.strip_prefix('.')
    {
        return match_arkui_attribute(reference, attribute, context);
    }

    // `import java.lang.reflect.Field;`: the file's `Field` is the JDK's,
    // never a project class of that name, by any strategy (upstream #2195:
    // gson's production code bound it to a test's nested
    // `ParameterizedTypesTest.Field`).
    if crate::java_scope::binds_an_outside_import(reference, context) {
        return None;
    }

    // A Swift call through a type path (`API.PackageController.GetRoute.query`)
    // resolves on the type the path names, or not at all: the strategies below
    // would bind it by the member's name alone (upstream #2118).
    if crate::swift_type_visibility::is_swift_type_path_call(reference) {
        return crate::swift_type_visibility::resolve_swift_type_path_call(reference, context);
    }

    // A Dart call through an import prefix (`http.get(…)`) is to what the
    // prefixed import exports, or to nothing: the strategies below would take
    // the prefix for a receiver and guess a method by its name (upstream
    // #2389).
    if let Some(prefixed) = crate::dart_prefixes::match_dart_prefixed_call(reference, context) {
        return prefixed;
    }

    // A symbolic name in a Scala type is a type (`F ~> G`) or a
    // kind-projector placeholder (`Either[A, *]`), never an operator method,
    // by any strategy (upstream #2217).
    if let Some(result) = crate::scala_scope::match_scala_symbolic_type(reference, context) {
        return result;
    }

    // A bare Lua call through a `local` alias reaches what the alias names
    // (upstream #2188); `ipairs(t)` is Lua's, unless the file defines its own
    // (upstream #2202: telescope's 122 `for _, v in ipairs(…)` went to a
    // linked list's `ipairs` method).
    if crate::lua_scope::is_lua_bare_call(reference) {
        if let Some(aliased) = crate::lua_scope::lua_alias_target(reference, context) {
            return aliased;
        }
        if crate::lua_scope::LUA_GLOBAL_FUNCTIONS.contains(&reference.reference_name.as_str())
            && !context
                .get_nodes_in_file_shared(&reference.file_path)
                .iter()
                .any(|node| {
                    node.name == reference.reference_name && node.kind == NodeKind::Function
                })
        {
            return None;
        }
    }

    // An Erlang `-behaviour(m)` names a module, and so does every name an
    // `.app`/`.app.src` resource file writes (its callback module, the apps
    // it depends on): the module's namespace, never a same-named macro or
    // function; an OTP behaviour or application outside the project stays
    // unresolved (upstream #1169: on emqx `-behaviour(supervisor)` bound a
    // `-define(supervisor, …)`, and the `ssl` app a test helper `ssl/0`).
    if reference.language == Language::Erlang
        && (reference.reference_kind == EdgeKind::Implements
            || codegraph_extract::engine::is_erlang_app_file(&reference.file_path))
    {
        let modules: Vec<Arc<Node>> = context
            .get_nodes_by_name_shared(&reference.reference_name)
            .into_iter()
            .filter(|node| node.language == Language::Erlang && node.kind == NodeKind::Namespace)
            .collect();
        return prefer_call_site_file(modules, &reference.file_path)
            .first()
            .map(|module| {
                ResolvedRef::new(
                    reference.clone(),
                    module.id.clone(),
                    0.9,
                    ResolvedBy::ExactMatch,
                )
            });
    }

    // KEEP-RUST (OD-B58): an Erlang macro use (`?X`, `?X(…)`, read from its
    // source) means a `-define` of its name and nothing else: the call
    // site's own (the first by line), else that of the one header (`.hrl`)
    // defining it. A macro is file-scoped, so another module's define is no
    // candidate; a same-named type, record or function never answers it;
    // and a macro two headers define links neither, as no `-include` is read.
    // On rebar3, 833 `?config(…)` uses (Common Test's macro, from a header
    // outside the project) bound a vendored `-type config()` by name.
    if is_erlang_macro_use(reference, context) {
        let macros: Vec<Arc<Node>> = context
            .get_nodes_by_name_shared(&reference.reference_name)
            .into_iter()
            .filter(|node| node.language == Language::Erlang && node.kind == NodeKind::Constant)
            .collect();
        let first = |nodes: &mut dyn Iterator<Item = &Arc<Node>>| {
            nodes
                .min_by(|a, b| (a.start_line, &a.id).cmp(&(b.start_line, &b.id)))
                .cloned()
        };
        let own = first(
            &mut macros
                .iter()
                .filter(|node| node.file_path == reference.file_path),
        );
        let in_headers: Vec<&Arc<Node>> = macros
            .iter()
            .filter(|node| node.file_path.ends_with(".hrl"))
            .collect();
        let headers: BTreeSet<&str> = in_headers
            .iter()
            .map(|node| node.file_path.as_str())
            .collect();
        let target = match (own, headers.len()) {
            (Some(own), _) => own,
            (None, 1) => first(&mut in_headers.into_iter())?,
            _ => return None,
        };
        return Some(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.9,
            ResolvedBy::ExactMatch,
        ));
    }

    // A Scala chain link the extractor records with its last receiver
    // segment, `b.c` for `a.b.c()` (KEEP-RUST G14), is the bare `c` upstream
    // records: what the receiver strategies below choose must pass
    // upstream's chain-link rule for it, and when they choose nothing the
    // bare name matches as upstream matches it (upstream #2160, #2199).
    let scala_link =
        crate::scala_scope::scala_nested_chain_link(reference, context).map(|bare| RefView {
            reference_name: bare,
            ..reference.clone()
        });
    // So is a Swift one (`entries.removeAll` for `axis.entries.removeAll()`,
    // KEEP-RUST #1496): upstream's chained-call rule for the bare name
    // (#2170).
    let swift_link =
        crate::swift_scope::swift_nested_chain_link(reference, context).map(|bare| RefView {
            reference_name: bare,
            ..reference.clone()
        });
    let in_link_scope = |result: ResolvedRef| -> Option<ResolvedRef> {
        if let Some(bare) = scala_link.as_ref() {
            let target = context.get_node_by_id_shared(&result.target_node_id)?;
            return crate::scala_scope::is_scala_member_in_scope(&target, bare, context)
                .then_some(result);
        }
        if let Some(bare) = swift_link.as_ref() {
            let target = context.get_node_by_id_shared(&result.target_node_id)?;
            let shape = crate::swift_scope::swift_call_shape(bare, context);
            return shape
                .as_ref()
                .is_none_or(|shape| {
                    crate::swift_scope::is_swift_call_target(&target, shape, bare, context)
                })
                .then_some(result);
        }
        Some(result)
    };

    // `window.App.init()` / a sibling's `this.init()`, recorded by the bare
    // name: the object they are written on comes first (upstream #2363).
    if let Some(result) = crate::object_owners::match_collapsed_object_call(reference, context) {
        return Some(result);
    }

    // A C# `this.M()` or `base.M()` is the object's method the bare `M()`
    // reaches in that scope, or none: never one guessed by the receiver's
    // word.
    if let Some(result) = crate::csharp_calls::match_csharp_self_call(reference, context) {
        return result;
    }

    // A C++ call chained on another call's result (`f->item()->Touch()`),
    // which the extractor records by the method's name, reaches the method of
    // the class the inner call is declared to return, or none (upstream
    // #2532).
    if reference.language == Language::Cpp && reference.reference_kind == EdgeKind::Calls {
        match crate::cpp_chains::match_cpp_chain_call(reference, context) {
            crate::cpp_receivers::CppTypedCall::Call(resolved) => return Some(resolved),
            crate::cpp_receivers::CppTypedCall::NoEdge => return None,
            crate::cpp_receivers::CppTypedCall::AsBefore => {}
        }
        // So is one on a member reached through a member chain,
        // `options.cf_paths.emplace_back(…)`, which the extractor records by
        // its last member (upstream #2626).
        match crate::cpp_members::match_cpp_member_chain_call(reference, context) {
            crate::cpp_receivers::CppTypedCall::Call(resolved) => return Some(resolved),
            crate::cpp_receivers::CppTypedCall::NoEdge => return None,
            crate::cpp_receivers::CppTypedCall::AsBefore => {}
        }
    }

    // 0. File path match.
    if let Some(result) = match_by_file_path(reference, context) {
        return Some(result);
    }

    // 1. Qualified name match. A dotted Java, Kotlin or C# supertype
    // (`extends Outer.Inner`) is a nested type's path: the type it names in
    // the file's reach, or nothing (upstream #3051).
    if let Some(dotted) = crate::jvm_supertypes::match_dotted_supertype(reference, context) {
        return dotted;
    }
    if let Some(result) = match_by_qualified_name(reference, context) {
        return Some(result);
    }

    // Erlang local call/fun refs (`f/1`) resolve only to the definition of the
    // written arity. Language semantics make the call site's own module the
    // strongest signal; a missing arity stays unresolved rather than linking a
    // same-name sibling.
    if reference.language == Language::Erlang
        && !reference.reference_name.contains("::")
        && matches!(
            reference.reference_kind,
            EdgeKind::Calls | EdgeKind::References
        )
        && let Some((name, arity)) = split_erlang_arity(&reference.reference_name)
    {
        let arity_tail = format!("/{arity}");
        let candidates: Vec<Arc<Node>> = nodes_named(context, name)
            .into_iter()
            .filter(|candidate| {
                candidate.language == Language::Erlang
                    && candidate.kind == NodeKind::Function
                    && candidate.qualified_name.ends_with(&arity_tail)
            })
            .collect();
        if let Some(same_file) = candidates
            .iter()
            .find(|candidate| candidate.file_path == reference.file_path)
        {
            return Some(ResolvedRef::new(
                reference.clone(),
                same_file.id.clone(),
                0.95,
                ResolvedBy::ExactMatch,
            ));
        }
        // Another module's function is called bare only through `-import(Mod,
        // [f/N])`, or from a `.hrl` a module includes (upstream #2178):
        // cowboy's `-import(req_SUITE, [do_get/3])` went to compress_SUITE's
        // `do_get/3`.
        let imports = context
            .source_facts(&reference.file_path)
            .map(|facts| facts.erlang_imports())
            .unwrap_or_default();
        if let Some(module) = crate::erlang_imports::imported_module(&imports, name, arity) {
            let prefix = format!("{module}::");
            return candidates
                .iter()
                .find(|candidate| candidate.qualified_name.starts_with(&prefix))
                .map(|chosen| {
                    ResolvedRef::new(
                        reference.clone(),
                        chosen.id.clone(),
                        0.9,
                        ResolvedBy::ExactMatch,
                    )
                });
        }
        let candidates: Vec<Arc<Node>> =
            if crate::erlang_imports::is_erlang_header(&reference.file_path) {
                candidates
            } else {
                candidates
                    .into_iter()
                    .filter(|candidate| {
                        crate::erlang_imports::is_erlang_header(&candidate.file_path)
                    })
                    .collect()
            };
        if candidates.len() == 1 {
            return Some(ResolvedRef::new(
                reference.clone(),
                candidates[0].id.clone(),
                0.8,
                ResolvedBy::ExactMatch,
            ));
        }
        if let Some(best) = find_best_match(reference, &candidates) {
            let proximity = compute_path_proximity(&reference.file_path, &best.file_path);
            return Some(ResolvedRef::new(
                reference.clone(),
                best.id.clone(),
                if proximity >= 30.0 { 0.7 } else { 0.4 },
                ResolvedBy::ExactMatch,
            ));
        }
        return None;
    }

    // 1c. `::`-scoped factory chain (PHP / Rust) (name-matcher.ts:1116-1123).
    if matches!(reference.language, Language::Php | Language::Rust) {
        if let Some(result) = match_scoped_call_chain(reference, context) {
            return Some(result);
        }
    }

    // 1d. Dotted chained static-factory / fluent call
    // (Java/Kotlin/C#/Swift/Go/Scala/Dart) (name-matcher.ts:1125-1142).
    if matches!(
        reference.language,
        Language::Java
            | Language::Kotlin
            | Language::CSharp
            | Language::Swift
            | Language::Go
            | Language::Scala
            | Language::Dart
    ) {
        if let Some(result) = match_dotted_call_chain(reference, context).and_then(&in_link_scope) {
            return Some(result);
        }
    }

    // A JS/TS/Python call-result receiver carries no proven result type. It
    // stays unresolved instead of degrading to a global same-named callable:
    // the fuzzy strategy would split `make().run` on `.` and hand it to any
    // `run` (#1683). The one exception is a store accessor, whose store is
    // identified (`useStore.getState().reset`, #1862).
    if reference.reference_kind == EdgeKind::Calls
        && (is_js_ts(reference.language) || reference.language == Language::Python)
        && reference.reference_name.contains("().")
    {
        // A constructed receiver, `new Runner().run`, resolves through the
        // class written at the call, or not at all (upstream `0d46dba0`).
        if crate::ts_typed_receivers::parse_new_receiver_call(&reference.reference_name).is_some() {
            return crate::ts_typed_receivers::match_new_receiver_call(reference, context);
        }
        return crate::js_store::match_store_accessor_chain(reference, context);
    }

    // 2. Method call pattern.
    if let Some(result) = match_method_call(reference, context).and_then(&in_link_scope) {
        return Some(result);
    }
    if let Some(bare) = scala_link.as_ref().or(swift_link.as_ref()) {
        return match_by_exact_name(bare, context)
            .or_else(|| match_fuzzy(bare, context))
            .map(|result| ResolvedRef {
                original: reference.clone(),
                ..result
            });
    }

    // 3. Exact name match.
    if let Some(result) = match_by_exact_name(reference, context) {
        return Some(result);
    }

    // 4. Fuzzy match.
    if let Some(result) = match_fuzzy(reference, context) {
        return Some(result);
    }

    // 5. A C / C++ name qualified by a namespace the project opens with a
    // macro (`fmt::format`, `FMT_BEGIN_NAMESPACE`), which the index cannot
    // see (upstream #2176).
    if matches!(reference.language, Language::C | Language::Cpp)
        && reference.reference_name.contains("::")
    {
        return crate::cpp_namespaces::match_cpp_macro_namespaced(reference, context);
    }
    None
}

fn split_erlang_arity(name: &str) -> Option<(&str, &str)> {
    let (base, arity) = name.rsplit_once('/')?;
    if base.is_empty() || !is_erlang_arity_digits(arity) {
        return None;
    }
    Some((base, arity))
}

fn is_erlang_arity_digits(value: &str) -> bool {
    (1..=3).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn is_python_class_function_ref_target(language: Language, kind: NodeKind) -> bool {
    language == Language::Python && kind == NodeKind::Class
}

/// Resolve a `function_ref` (callback-as-value) reference. Receiver-qualified
/// method values reuse the ordinary method-call target selection (#1820); bare
/// names use exact function/method targets plus Python class targets (Python
/// bare methods remain excluded), same language family, same-file first, and
/// cross-file only when unique. No fuzzy fallback. `this.<member>` refs are
/// resolved elsewhere (`resolve_this_member_fn_ref`). Ports `matchFunctionRef`
/// (name-matcher.ts:179-310) plus the issue #1820 extension.
pub fn match_function_ref(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if reference
        .reference_name
        .strip_prefix("this.")
        .is_some_and(|member| !member.contains('.'))
    {
        return None;
    }

    // Python, Go and C# member values retain their receiver path and resolve
    // through the receiver's scope before a unique name (upstream #1820,
    // #3391).
    if matches!(
        reference.language,
        Language::Python | Language::Go | Language::CSharp
    ) && reference.reference_name.contains('.')
    {
        return crate::member_value::match_member_function_ref(reference, context);
    }

    // Receiver-qualified first-class method value (#1820): reuse the exact
    // same conservative target selection as `obj.method(...)`, but preserve
    // the original `references` kind and label the result as function-ref.
    // This gives callback wiring and direct calls identical receiver inference
    // without fabricating an immediate `calls` edge.
    if match_dot_call(&reference.reference_name).is_some() {
        let mut resolved = match_method_call(reference, context)?;
        resolved.resolved_by = ResolvedBy::FunctionRef;
        return Some(resolved);
    }

    // A bare identifier cannot be a method value in JS/TS/ArkTS/C++/Python/
    // PHP (methods need a receiver). Those match FUNCTIONS; Python additionally
    // accepts CLASS targets through the shared predicate, but still not METHODS.
    let bare_fn_only = matches!(
        reference.language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
            | Language::Cpp
            | Language::Python
            | Language::Php
    );

    // Qualified member-pointer (`&Widget::on_click`): resolve the member on
    // that scope, unique-or-drop. Exempt from bare_fn_only.
    if let Some(sep) = reference.reference_name.rfind("::") {
        let member_name = &reference.reference_name[sep + 2..];
        let scoped: Vec<Arc<Node>> = nodes_named(context, member_name)
            .into_iter()
            .filter(|n| {
                matches!(n.kind, NodeKind::Function | NodeKind::Method)
                    && same_language_family(n.language, reference.language)
                    && n.id != reference.from_node_id
                    && (n.qualified_name == reference.reference_name
                        || n.qualified_name
                            .ends_with(&format!("::{}", reference.reference_name)))
            })
            .collect();
        // A Java `Type::method` names a member of a `Type` the file can see
        // (upstream #3188).
        let scoped = if reference.language == Language::Java && scoped.len() > 1 {
            crate::java_scope::members_of_visible_type(scoped, reference, context)
        } else {
            scoped
        };
        if scoped.is_empty() {
            return None;
        }
        let same_file: Vec<&Node> = scoped
            .iter()
            .map(Arc::as_ref)
            .filter(|n| n.file_path == reference.file_path)
            .collect();
        if same_file.is_empty() && scoped.len() > 1 {
            return None;
        }
        let pool: Vec<&Node> = if same_file.is_empty() {
            scoped.iter().map(Arc::as_ref).collect()
        } else {
            same_file
        };
        let target = pool
            .iter()
            .copied()
            .reduce(|a, b| if a.start_line <= b.start_line { a } else { b })?;
        return Some(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            0.9,
            ResolvedBy::FunctionRef,
        ));
    }

    let named: Vec<Arc<Node>> = nodes_named(context, &reference.reference_name)
        .into_iter()
        .filter(|n| {
            (n.kind == NodeKind::Function
                || (!bare_fn_only && n.kind == NodeKind::Method)
                || is_python_class_function_ref_target(reference.language, n.kind))
                && same_language_family(n.language, reference.language)
                && n.id != reference.from_node_id
        })
        .collect();
    // A function declared inside another is in scope only in there: httpx's
    // `self._build_auth(auth)` passes its own parameter, not the `auth` a test
    // defines inside `test_custom_auth`. Those still count against a lone
    // cross-file guess below: a name several functions use for themselves is
    // as likely a local's (upstream #2219).
    let mut candidates: Vec<Arc<Node>> = named
        .iter()
        .filter(|n| is_lexically_reachable(n, reference, context))
        // A Dart constructor is torn off through its class, never by a bare
        // name (upstream #2380).
        .filter(|n| !crate::dart_members::is_dart_constructor(n, context))
        .cloned()
        .collect();
    if candidates.is_empty() {
        return None;
    }
    // A Python name the function around it binds (a parameter, an
    // assignment) is that local's value: httpx's `auth_flow(self, request)`
    // handing `request` on is not the package's `request()` function. A
    // pytest fixture is what a test's parameter of its name receives.
    if reference.language == Language::Python
        && !candidates
            .iter()
            .any(|n| crate::python_values::is_fixture_in_reach(n, &reference.file_path, context))
        && crate::python_values::is_python_locally_bound(
            &reference.reference_name,
            reference,
            context,
        )
    {
        return None;
    }
    // Likewise a JS/TS parameter or local: lodash's `baseHas(object, key)`
    // passes its own `object` (upstream #2226).
    if let Some((start, end)) =
        js_function_local_scope(&reference.reference_name, reference, context)
    {
        candidates.retain(|n| {
            n.file_path == reference.file_path && start <= n.start_line && n.start_line <= end
        });
        if candidates.is_empty() {
            return None;
        }
    }

    // Swift implicit-self: a bare identifier names a METHOD only of the
    // ENCLOSING type; a same-named method on another class is a parameter
    // collision (name-matcher.ts:250-270).
    if reference.language == Language::Swift
        && candidates.iter().any(|n| n.kind == NodeKind::Method)
    {
        let class_prefix = context
            .get_node_by_id_shared(&reference.from_node_id)
            .and_then(|f| {
                let sep = f.qualified_name.rfind("::")?;
                if sep > 0 {
                    Some(f.qualified_name[..sep].to_string())
                } else {
                    None
                }
            });
        candidates.retain(|n| {
            if n.kind != NodeKind::Method {
                return true;
            }
            let Some(class_prefix) = class_prefix.as_deref() else {
                return false;
            };
            let Some(m_sep) = n.qualified_name.rfind("::") else {
                return false;
            };
            if m_sep == 0 {
                return false;
            }
            let method_prefix = &n.qualified_name[..m_sep];
            method_prefix == class_prefix
                || method_prefix.ends_with(&format!("::{class_prefix}"))
                || class_prefix.ends_with(&format!("::{method_prefix}"))
        });
        if candidates.is_empty() {
            return None;
        }
    }

    let same_file: Vec<&Node> = candidates
        .iter()
        .map(Arc::as_ref)
        .filter(|n| n.file_path == reference.file_path)
        .collect();
    if !same_file.is_empty() {
        // Swift: several same-named methods in one file is an overload family
        // and a bare id hitting it is almost always a parameter collision —
        // refuse (name-matcher.ts:282-288).
        if reference.language == Language::Swift
            && same_file.len() > 1
            && same_file.iter().all(|n| n.kind == NodeKind::Method)
        {
            return None;
        }
        let target = same_file
            .iter()
            .copied()
            .reduce(|a, b| if a.start_line <= b.start_line { a } else { b })?;
        return Some(ResolvedRef::new(
            reference.clone(),
            target.id.clone(),
            if same_file.len() == 1 { 0.95 } else { 0.9 },
            ResolvedBy::FunctionRef,
        ));
    }

    // Cross-file: only an unambiguous match resolves, or, in Python, the one
    // in reach of a name the file imports (netbox's `sender=CustomField`
    // beside a test's own nested `CustomField`).
    if candidates.len() == 1
        && (named.len() == 1
            || (reference.language == Language::Python
                && crate::python_values::python_imports_name(
                    &reference.file_path,
                    &reference.reference_name,
                    context,
                )))
    {
        return Some(ResolvedRef::new(
            reference.clone(),
            candidates[0].id.clone(),
            0.8,
            ResolvedBy::FunctionRef,
        ));
    }
    None
}

#[cfg(test)]
mod js_module_tests {
    use std::sync::Arc;

    use super::{follows_control_keyword, read_module_exports};
    use crate::source_facts::SourceFacts;

    fn exports(source: &str) -> Option<Vec<String>> {
        read_module_exports(&SourceFacts::new(Arc::from(source))).map(|names| {
            let mut names: Vec<String> = names.into_iter().collect();
            names.sort();
            names
        })
    }

    #[test]
    fn an_es_modules_export_lists_name_its_exported_bindings() {
        let source = "import { a } from './a.js';\nfunction one() {}\nfunction two() {}\nexport { one, two as second, type Shape };\nexport default three;\nexport default { four, five: six, 'seven': eight };\n";
        assert_eq!(
            exports(source).unwrap(),
            ["Shape", "eight", "four", "one", "six", "three", "two"]
        );
    }

    #[test]
    fn classic_scripts_commonjs_and_ambient_globals_are_no_es_modules() {
        assert_eq!(exports("function legacy() {}\n"), None);
        assert_eq!(
            exports("import x from 'x';\nmodule.exports = { x };\n"),
            None
        );
        assert_eq!(
            exports("export {};\ndeclare global { interface Window { a: 1 } }\n"),
            None
        );
        assert_eq!(exports("export const a = 1;\n"), Some(Vec::new()));
    }

    #[test]
    fn control_flow_heads_are_no_parameter_lists() {
        assert!(follows_control_keyword("    if "));
        assert!(follows_control_keyword("x = 1; while"));
        assert!(follows_control_keyword("for"));
        assert!(!follows_control_keyword("elif"));
        assert!(!follows_control_keyword("function handler"));
        assert!(!follows_control_keyword(""));
    }
}

#[cfg(test)]
mod cpp_declared_type_tests {
    use super::{cpp_declared_type_name, normalize_cpp_type_name};

    #[test]
    fn a_capture_naming_no_type_lets_the_declarator_scan_go_on() {
        let is_cpp_non_type_capture = |capture: &str| normalize_cpp_type_name(capture).is_none();
        for capture in [
            "return",
            "return *",
            "throw",
            "delete",
            "sizeof",
            "",
            "&",
            "leveldb::",
        ] {
            assert!(is_cpp_non_type_capture(capture), "{capture:?}");
        }
        for capture in [
            "Table",
            "const Table&",
            "SymbolsByParentSet",
            "leveldb::Table*",
            "SkipList<Key, Comparator>",
            "auto",
        ] {
            assert!(!is_cpp_non_type_capture(capture), "{capture:?}");
        }
    }

    #[test]
    fn a_declared_cpp_type_is_read_as_upstream_reads_it() {
        let read = |declared: &str| cpp_declared_type_name(declared);
        assert_eq!(
            read("SkipList<Key, Comparator>").as_deref(),
            Some("SkipList")
        );
        assert_eq!(read("const ScopedHandle").as_deref(), Some("ScopedHandle"));
        assert_eq!(read("Table<int, Box<int>>&").as_deref(), Some("Table"));
        assert_eq!(
            read("leveldb::Table::Iterator*").as_deref(),
            Some("Iterator")
        );
        assert_eq!(read("std::vector<std::string>").as_deref(), Some("vector"));
        assert_eq!(
            read("typename T::value_type").as_deref(),
            Some("value_type")
        );
        // A type begun on an earlier line, an expression, or no type at all.
        assert_eq!(read("Foo<Bar>>>&"), None);
        assert_eq!(read("BlobContents>>>&"), None);
        assert_eq!(read("return"), None);
        assert_eq!(read("sizeof"), None);
        assert_eq!(read(""), None);
        assert_eq!(read("&"), None);
    }

    /// Upstream #2443: a receiver's declared type keeps no debris of nested
    /// template arguments, and the end of a declaration begun on an earlier
    /// line names no type; the namespaces it writes stay.
    #[test]
    fn a_receiver_type_drops_nested_template_arguments() {
        let read = |raw: &str| super::normalize_cpp_type_name(raw);
        assert_eq!(
            read("autovector<std::pair<int, FileMetaData*>>").as_deref(),
            Some("autovector")
        );
        assert_eq!(
            read("Striped<CacheAlignedWrapper<port::Mutex>>").as_deref(),
            Some("Striped")
        );
        assert_eq!(read("std::vector<Slice>*").as_deref(), Some("std::vector"));
        assert_eq!(read("port::Mutex&").as_deref(), Some("port::Mutex"));
        assert_eq!(read("auto&").as_deref(), Some("auto"));
        assert_eq!(read("std::unique_ptr<BlobContents>>>&"), None);
        assert_eq!(read("CachableEntry<BlobContents>>>&"), None);
        assert!(super::cpp_type_began_above("Blob>>>&"));
        assert!(!super::cpp_type_began_above("a<b<c>>"));
    }

    /// Upstream #2413: the declaration scan reads code, not comments. A line
    /// starting with `*` is code since #2552: a block comment's lines are
    /// blanked before this reads them.
    #[test]
    fn a_line_as_code_blanks_its_comments_and_keeps_columns() {
        let code = |line: &str| super::cpp_code_of(line);
        assert_eq!(code("  // a non-null imm_"), None);
        assert_eq!(
            code("   *reinterpret_cast<Foo*>(handle);").as_deref(),
            Some("   *reinterpret_cast<Foo*>(handle);")
        );
        assert_eq!(
            code("/* static */ bool Status::Check(const std::string& msg) {").as_deref(),
            Some("             bool Status::Check(const std::string& msg) {")
        );
        assert_eq!(
            code("  MemTable* imm_;  // the one being compacted").as_deref(),
            Some("  MemTable* imm_;  ")
        );
        assert_eq!(code("  int x; /* runs on").as_deref(), Some("  int x; "));
    }

    /// Upstream #2413: a range-`for` variable or a structured binding
    /// re-declares the receiver in a form the declarator pattern doesn't read.
    #[test]
    fn a_range_for_variable_or_a_structured_binding_rebinds_the_receiver() {
        let rebinding = super::CppRebinding::new("key").expect("patterns");
        assert!(rebinding.rebinds("  for (const Slice& key : slices) {"));
        assert!(rebinding.rebinds("  for (auto& [key, value] : map) {"));
        assert!(rebinding.rebinds("  auto [key, value] = Split(line);"));
        assert!(rebinding.rebinds("  const auto& [first, key] = pair;"));
        assert!(!rebinding.rebinds("  for (int i = 0; i < key::kMax; ++i) {"));
        assert!(!rebinding.rebinds("  std::string key;"));
        assert!(!rebinding.rebinds("  key.clear();"));
    }
}

#[cfg(test)]
mod self_veto_tests {
    use super::*;
    use crate::types::ImportMapping;

    /// A context whose only node is the reference's own.
    struct OneNode(Node);

    impl ResolutionContext for OneNode {
        fn get_nodes_in_file(&self, _file_path: &str) -> Vec<Node> {
            vec![self.0.clone()]
        }
        fn get_nodes_by_name(&self, _name: &str) -> Vec<Node> {
            vec![self.0.clone()]
        }
        fn get_nodes_by_qualified_name(&self, _qualified_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _kind: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, _file_path: &str) -> bool {
            false
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            ""
        }
        fn get_all_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            (id == self.0.id).then(|| self.0.clone())
        }
        fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn own_node(kind: NodeKind) -> Node {
        Node {
            id: format!("{}:00000000000000000000000000000001", kind.as_str()),
            kind,
            name: "response".to_string(),
            qualified_name: "CurlTest::response".to_string(),
            file_path: "src/Curl.scala".to_string(),
            language: Language::Scala,
            start_line: 2,
            end_line: 4,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    fn self_result(node: &Node) -> (RefView, Option<ResolvedRef>) {
        let reference = RefView {
            row_id: None,
            from_node_id: node.id.clone(),
            reference_name: "response".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 4,
            column: 4,
            file_path: node.file_path.clone(),
            language: Language::Scala,
            is_function_ref: false,
            reference_subkind: None,
        };
        let result = ResolvedRef::new(
            reference.clone(),
            node.id.clone(),
            0.9,
            ResolvedBy::ExactMatch,
        );
        (reference, Some(result))
    }

    /// Upstream #2223: sttp's `val response = basicRequest.get(…).response(…)`
    /// is a request's `response`, never the value calling itself; a method's
    /// call of its own name (recursion) keeps its edge.
    #[test]
    fn a_value_initializer_never_calls_the_value() {
        for kind in [
            NodeKind::Variable,
            NodeKind::Constant,
            NodeKind::Field,
            NodeKind::Property,
        ] {
            let node = own_node(kind);
            let (reference, result) = self_result(&node);
            assert_eq!(
                veto_self_target(result, &reference, &OneNode(node.clone())),
                None,
                "{kind:?}"
            );
        }
        let method = own_node(NodeKind::Method);
        let (reference, result) = self_result(&method);
        assert!(veto_self_target(result, &reference, &OneNode(method.clone())).is_some());
    }
}

#[cfg(test)]
mod ceiling_tests {
    use super::*;
    use crate::types::ImportMapping;
    use codegraph_core::types::ReferenceSubkind;

    struct FakeContext {
        by_name: Vec<Node>,
        by_lower: Vec<Node>,
    }

    impl ResolutionContext for FakeContext {
        fn get_nodes_in_file(&self, _file_path: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_name(&self, _name: &str) -> Vec<Node> {
            self.by_name.clone()
        }
        fn get_nodes_by_qualified_name(&self, _qualified_name: &str) -> Vec<Node> {
            Vec::new()
        }
        fn get_nodes_by_kind(&self, _kind: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, _file_path: &str) -> bool {
            false
        }
        fn read_file(&self, _file_path: &str) -> Option<String> {
            None
        }
        fn get_project_root(&self) -> &str {
            ""
        }
        fn get_all_files(&self) -> Vec<String> {
            Vec::new()
        }
        fn get_nodes_by_lower_name(&self, _lower_name: &str) -> Vec<Node> {
            self.by_lower.clone()
        }
        fn get_node_by_id(&self, _id: &str) -> Option<Node> {
            None
        }
        fn get_import_mappings(&self, _file_path: &str, _language: Language) -> Vec<ImportMapping> {
            Vec::new()
        }
    }

    fn node(idx: usize) -> Node {
        Node {
            id: format!("function:{idx:032x}"),
            kind: NodeKind::Function,
            name: "doThing".to_string(),
            qualified_name: "doThing".to_string(),
            file_path: format!("src/f{idx}.ts"),
            language: Language::TypeScript,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    fn reference() -> RefView {
        RefView {
            row_id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: "doThing".to_string(),
            reference_kind: EdgeKind::Calls,
            line: 10,
            column: 0,
            file_path: "src/caller.ts".to_string(),
            language: Language::TypeScript,
            is_function_ref: false,
            reference_subkind: None::<ReferenceSubkind>,
        }
    }

    fn nodes(count: usize) -> Vec<Node> {
        (0..count).map(node).collect()
    }

    /// Upstream #2139: the fuzzy fallback's lowercase index matches across
    /// case only in a case-insensitive language (PHP `formatprice` reaches
    /// `FormatPrice`); a TypeScript `Mock()` never reaches `mock`.
    #[test]
    fn fuzzy_ignores_case_only_in_a_case_insensitive_language() {
        let mut php = node(1);
        php.name = "FormatPrice".to_string();
        php.qualified_name = "FormatPrice".to_string();
        php.language = Language::Php;
        php.file_path = "src/helpers.php".to_string();
        let ctx = FakeContext {
            by_name: Vec::new(),
            by_lower: vec![php.clone()],
        };
        let mut call = reference();
        call.reference_name = "formatprice".to_string();
        call.language = Language::Php;
        call.file_path = "src/view.php".to_string();
        assert_eq!(
            match_fuzzy(&call, &ctx).map(|m| m.target_node_id),
            Some(php.id.clone())
        );

        let mut ts = node(2);
        ts.name = "mock".to_string();
        ts.qualified_name = "mock".to_string();
        let ctx = FakeContext {
            by_name: Vec::new(),
            by_lower: vec![ts],
        };
        let mut call = reference();
        call.reference_name = "Mock".to_string();
        assert_eq!(match_fuzzy(&call, &ctx), None);
    }

    /// Upstream #2141 (c): `new MockData()` never instantiates a method.
    #[test]
    fn a_fuzzy_instantiation_never_names_a_method() {
        let mut method = node(3);
        method.kind = NodeKind::Method;
        method.name = "MockData".to_string();
        method.qualified_name = "Store::MockData".to_string();
        let ctx = FakeContext {
            by_name: Vec::new(),
            by_lower: vec![method],
        };
        let mut new_call = reference();
        new_call.reference_name = "MockData".to_string();
        new_call.reference_kind = EdgeKind::Instantiates;
        assert_eq!(match_fuzzy(&new_call, &ctx), None);
    }

    #[test]
    fn exact_match_declines_above_ceiling_but_resolves_at_it() {
        // Given a candidate set just over the default ceiling, the multi-candidate
        // exact-match branch declines rather than proximity-rank it.
        let over = FakeContext {
            by_name: nodes(AMBIGUOUS_NAME_CEILING + 1),
            by_lower: Vec::new(),
        };
        assert!(match_by_exact_name(&reference(), &over).is_none());

        // Given exactly the ceiling, it still ranks and resolves a winner.
        let at = FakeContext {
            by_name: nodes(AMBIGUOUS_NAME_CEILING),
            by_lower: Vec::new(),
        };
        assert!(match_by_exact_name(&reference(), &at).is_some());
    }

    #[test]
    fn fuzzy_declines_above_ceiling() {
        // Given a fuzzy candidate set over the ceiling, match_fuzzy declines.
        let over = FakeContext {
            by_name: Vec::new(),
            by_lower: nodes(AMBIGUOUS_NAME_CEILING + 1),
        };
        assert!(match_fuzzy(&reference(), &over).is_none());

        // Given a single fuzzy candidate (well under), it resolves.
        let one = FakeContext {
            by_name: Vec::new(),
            by_lower: nodes(1),
        };
        assert!(match_fuzzy(&reference(), &one).is_some());
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_swift_constructor_call_is_unchained_unless_a_member_follows() {
        use super::swift_call_unchained;
        assert!(swift_call_unchained("(path: \"x\"); x.store(1) }"));
        assert!(swift_call_unchained("(config: f(g(1)))"));
        assert!(swift_call_unchained("(host: \"i\","));
        assert!(!swift_call_unchained("().write { Note() }"));
        assert!(!swift_call_unchained("() ?.write()"));
        assert!(!swift_call_unchained("()?.write()"));
        // Three levels of parentheses inside the list: no match, as
        // upstream's pattern nests two.
        assert!(!swift_call_unchained("(a(b(c(d))))"));
        // Open at the line's end, with a closed call inside: no match.
        assert!(!swift_call_unchained("(host: f(1),"));
    }

    use super::*;
    use crate::types::ImportMapping;
    use codegraph_core::types::ReferenceSubkind;
    use std::collections::HashMap;

    /// OD-B57: the type name `tsImportedTypeFile` reads, upstream's
    /// `/^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*/`.
    #[test]
    fn w724_b57_leading_dotted_identifier_reads_upstreams_pattern() {
        assert_eq!(leading_dotted_identifier("Store"), Some("Store"));
        assert_eq!(
            leading_dotted_identifier("async.Delayer<T>"),
            Some("async.Delayer")
        );
        assert_eq!(leading_dotted_identifier("a."), Some("a"));
        assert_eq!(leading_dotted_identifier("a.1b"), Some("a"));
        assert_eq!(leading_dotted_identifier("$x_1.y$"), Some("$x_1.y$"));
        assert_eq!(leading_dotted_identifier("1x"), None);
        assert_eq!(leading_dotted_identifier(""), None);
    }

    // ---- Configurable in-memory ResolutionContext ---------------------------

    /// A fully configurable fake context. Every lookup is backed by a map keyed
    /// by the exact query string, so a test can wire precise candidate sets for
    /// each named lookup the matcher performs.
    #[derive(Default)]
    struct Ctx {
        by_name: HashMap<String, Vec<Node>>,
        by_qualified: HashMap<String, Vec<Node>>,
        by_lower: HashMap<String, Vec<Node>>,
        in_file: HashMap<String, Vec<Node>>,
        by_id: HashMap<String, Node>,
        files: std::collections::HashSet<String>,
        file_content: HashMap<String, String>,
        supertypes: HashMap<(String, Language), Vec<String>>,
        /// A node id's `extends`/`implements` targets; any entry makes the
        /// context read the edges ([`ResolutionContext::reads_supertype_nodes`]).
        supertype_nodes: HashMap<String, Vec<Node>>,
        imports: HashMap<String, Vec<ImportMapping>>,
        /// The keys of the pattern sets compiled through this context, in
        /// order ([`ResolutionContext::compiled_patterns`]).
        pattern_keys: std::cell::RefCell<Vec<String>>,
    }

    impl Ctx {
        fn name(mut self, key: &str, ns: Vec<Node>) -> Self {
            self.by_name.insert(key.to_string(), ns);
            self
        }
        fn qualified(mut self, key: &str, ns: Vec<Node>) -> Self {
            self.by_qualified.insert(key.to_string(), ns);
            self
        }
        fn lower(mut self, key: &str, ns: Vec<Node>) -> Self {
            self.by_lower.insert(key.to_string(), ns);
            self
        }
        fn nodes_in_file(mut self, path: &str, ns: Vec<Node>) -> Self {
            self.in_file.insert(path.to_string(), ns);
            self
        }
        fn node_by_id(mut self, n: Node) -> Self {
            self.by_id.insert(n.id.clone(), n);
            self
        }
        fn file(mut self, path: &str, content: &str) -> Self {
            self.files.insert(path.to_string());
            self.file_content
                .insert(path.to_string(), content.to_string());
            self
        }
        fn supertype(mut self, ty: &str, lang: Language, sups: Vec<&str>) -> Self {
            self.supertypes.insert(
                (ty.to_string(), lang),
                sups.into_iter().map(str::to_string).collect(),
            );
            self
        }
        fn import(mut self, path: &str, mappings: Vec<ImportMapping>) -> Self {
            self.imports.insert(path.to_string(), mappings);
            self
        }
        fn supertype_nodes(mut self, id: &str, sups: Vec<Node>) -> Self {
            self.supertype_nodes.insert(id.to_string(), sups);
            self
        }
        /// Declare `type_name` imported into `path`, ADDING to any mappings the
        /// file already has. A real ESM file that names a type from another file
        /// carries this import statement; the mock reports none unless a test
        /// wires one, so a receiver-type fixture needs it to be BOUND at its call
        /// site (#1566).
        fn imports_type(mut self, path: &str, type_name: &str) -> Self {
            self.imports
                .entry(path.to_string())
                .or_default()
                .push(ImportMapping {
                    local_name: type_name.to_string(),
                    exported_name: type_name.to_string(),
                    source: "./dep".to_string(),
                    is_default: false,
                    is_namespace: false,
                });
            self
        }
    }

    impl ResolutionContext for Ctx {
        fn compiled_patterns(
            &self,
            key: &str,
            build: &dyn Fn() -> Vec<(regex::Regex, PatternCheck)>,
        ) -> Arc<Vec<(regex::Regex, PatternCheck)>> {
            self.pattern_keys.borrow_mut().push(key.to_string());
            Arc::new(build())
        }
        fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
            self.in_file.get(file_path).cloned().unwrap_or_default()
        }
        fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
            self.by_name.get(name).cloned().unwrap_or_default()
        }
        fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
            self.by_qualified
                .get(qualified_name)
                .cloned()
                .unwrap_or_default()
        }
        fn get_nodes_by_kind(&self, _kind: NodeKind) -> Vec<Node> {
            Vec::new()
        }
        fn file_exists(&self, file_path: &str) -> bool {
            self.files.contains(file_path)
        }
        fn read_file(&self, file_path: &str) -> Option<String> {
            self.file_content.get(file_path).cloned()
        }
        fn get_project_root(&self) -> &str {
            ""
        }
        fn get_all_files(&self) -> Vec<String> {
            self.files.iter().cloned().collect()
        }
        fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
            self.by_lower.get(lower_name).cloned().unwrap_or_default()
        }
        fn get_node_by_id(&self, id: &str) -> Option<Node> {
            self.by_id.get(id).cloned()
        }
        fn get_supertypes(&self, type_name: &str, language: Language) -> Vec<String> {
            self.supertypes
                .get(&(type_name.to_string(), language))
                .cloned()
                .unwrap_or_default()
        }
        fn get_import_mappings(&self, file_path: &str, _language: Language) -> Vec<ImportMapping> {
            self.imports.get(file_path).cloned().unwrap_or_default()
        }
        fn reads_supertype_nodes(&self) -> bool {
            !self.supertype_nodes.is_empty()
        }
        fn get_supertype_nodes(&self, id: &str) -> Vec<Arc<Node>> {
            self.supertype_nodes
                .get(id)
                .map(|nodes| nodes.iter().cloned().map(Arc::new).collect())
                .unwrap_or_default()
        }
    }

    // ---- Node / RefView builders --------------------------------------------

    fn mk(id: &str, kind: NodeKind, name: &str, qname: &str, path: &str, lang: Language) -> Node {
        Node {
            id: id.to_string(),
            kind,
            name: name.to_string(),
            qualified_name: qname.to_string(),
            file_path: path.to_string(),
            language: lang,
            start_line: 1,
            end_line: 1,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    /// Java's receiver patterns compile one at a time, once a line could
    /// match that one: a parameter (`JsonWriter out,`) compiles the typed
    /// declaration's pattern alone, and finds the type the whole set finds.
    #[test]
    fn java_receiver_patterns_compile_only_what_a_line_could_match() {
        let source = "class W {\n  void write(JsonWriter out, Number value) {\n    out.value(value);\n  }\n}\n";
        let mut method = mk(
            "method:write",
            NodeKind::Method,
            "write",
            "W::write",
            "W.java",
            Language::Java,
        );
        method.start_line = 2;
        method.end_line = 4;
        let ctx = Ctx::default()
            .file("W.java", source)
            .nodes_in_file("W.java", vec![method]);
        let r = refv("out.value", EdgeKind::Calls, "W.java", Language::Java, 3);
        assert_eq!(
            infer_local_receiver_type("out", &r, &ctx).as_deref(),
            Some("JsonWriter")
        );
        assert_eq!(*ctx.pattern_keys.borrow(), ["receiver:java:out:1"]);
        let whole = local_receiver_type_patterns(Language::Java, "out");
        let line = "  void write(JsonWriter out, Number value) {";
        let found = whole
            .iter()
            .find_map(|(re, _)| re.captures(line).map(|caps| caps[1].to_string()));
        assert_eq!(found.as_deref(), Some("JsonWriter"));
    }

    /// [`java_line_may_match`] never says no where its pattern matches, with
    /// Unicode whitespace between the parts too.
    #[test]
    fn java_line_may_match_holds_wherever_its_pattern_matches() {
        let templates = [
            "Foo {r} = new Bar();",
            "{r}\u{3000}=\u{a0}new Bar()",
            "{r}=new Bar()",
            "final List<String> {r} = new ArrayList<>();",
            "JsonWriter {r}, Number v",
            "void f(JsonWriter {r})",
            "Map<K, V>[] {r};",
            "Foo\t{r}\u{2003};",
            "for (Item {r} : items)",
            "for(final Map.Entry<K, V> {r}\u{a0}: map.entrySet())",
            "for (int[] {r}: rows)",
            "{r}.call(); x = {r}",
            "{r} == new X",
            "{r} += 1",
            "for (Item a{r} : items)",
            "Foo a{r} = new Bar();",
        ];
        let mut matched = [0usize; JAVA_RECEIVER_PATTERNS];
        for receiver in ["out", "value", "e", "x$y", "\u{e9}t\u{e9}"] {
            let escaped = regex_escape(receiver);
            for (index, count) in matched.iter_mut().enumerate() {
                let re = Regex::new(&java_receiver_pattern(index, &escaped)).unwrap();
                for template in templates {
                    let line = template.replace("{r}", receiver);
                    if re.is_match(&line) {
                        *count += 1;
                        assert!(
                            java_line_may_match(index, &line, receiver),
                            "pattern {index} matches `{line}`"
                        );
                    }
                }
            }
        }
        assert!(matched.iter().all(|&count| count > 0), "{matched:?}");
    }

    /// Swift's receiver patterns compile one at a time, once a line could
    /// match that one: a local declared through `try` compiles that
    /// pattern alone, a parameter (`_ lg: Logger`) the annotation's alone,
    /// and each finds the type the whole set finds.
    #[test]
    fn swift_receiver_patterns_compile_only_what_a_line_could_match() {
        let cases = [
            (
                "func run() {\n  let storage = try! DiskStorage.Backend<String>(config)\n  storage.store(1)\n}\n",
                "storage",
                "storage.store",
                3,
                "receiver:swift:storage:1",
                "DiskStorage.Backend",
            ),
            (
                "func run(_ lg: Logger) {\n  lg.info(1)\n}\n",
                "lg",
                "lg.info",
                2,
                "receiver:swift:lg:2",
                "Logger",
            ),
            (
                "func run() {\n  let pool = Pool<String>(size: 2)\n  pool.take()\n}\n",
                "pool",
                "pool.take",
                3,
                "receiver:swift:pool:0",
                "Pool",
            ),
        ];
        for (source, receiver, name, line, key, written) in cases {
            let mut function = mk(
                "function:run",
                NodeKind::Function,
                "run",
                "run",
                "A.swift",
                Language::Swift,
            );
            function.start_line = 1;
            function.end_line = 4;
            let ctx = Ctx::default()
                .file("A.swift", source)
                .nodes_in_file("A.swift", vec![function]);
            let r = refv(name, EdgeKind::Calls, "A.swift", Language::Swift, line);
            let found = infer_local_receiver_declaration(receiver, &r, &ctx);
            assert_eq!(*ctx.pattern_keys.borrow(), [key], "{source}");
            let whole = local_receiver_type_patterns(Language::Swift, &regex_escape(receiver));
            let decl = source.lines().nth(line as usize - 2).unwrap();
            let want = whole.iter().find_map(|(re, check)| {
                re.captures_iter(decl).find_map(|caps| {
                    let (all, m) = (caps.get(0)?, caps.get(1)?);
                    check.passes(decl, all, m).then(|| m.as_str().to_string())
                })
            });
            assert_eq!(want.as_deref(), Some(written), "{source}");
            assert_eq!(
                found.map(|(_, raw)| raw).as_deref(),
                Some(written),
                "{source}"
            );
        }
    }

    /// [`swift_line_may_match`] never says no where its pattern matches,
    /// with Unicode whitespace between the parts too.
    #[test]
    fn swift_line_may_match_holds_wherever_its_pattern_matches() {
        let templates = [
            "let {r} = Logger()",
            "{r}\u{3000}=\u{a0}Pool<String>(size: 2)",
            "{r}=Foo.Bar(x)",
            "var {r} = Box<[Int: String]>(x)",
            "let {r} = try! DiskStorage.Backend<String>(config)",
            "let {r} = try? Foo()",
            "var {r}\u{2003}=\u{a0}try await Client.make(x)",
            "let {r} = await try Foo()",
            "let {r} = try await Foo(); let {r} = try Bar()",
            "let {r} = try Realm().write { }",
            "func f(_ {r}: Logger)",
            "{r}\u{a0}:\u{3000}Service",
            "let {r}: Foo.Bar = make()",
            "{r}.call(); x = {r}",
            "{r} == Foo()",
            "{r} += 1",
            "a{r} = Foo(); let a{r} = try Foo(); a{r}: Foo",
            "{r} = try ServerBootstrap(group: g)",
            "let x = {r}; {r}: [Foo]",
        ];
        let mut matched = [0usize; SWIFT_RECEIVER_PATTERNS];
        for receiver in ["lg", "storage", "e", "x_y", "\u{e9}t\u{e9}", "tryx"] {
            let escaped = regex_escape(receiver);
            for (index, count) in matched.iter_mut().enumerate() {
                let (src, _) = swift_receiver_pattern(index, &escaped);
                let re = Regex::new(&src).unwrap();
                for template in templates {
                    let line = template.replace("{r}", receiver);
                    if re.is_match(&line) {
                        *count += 1;
                        assert!(
                            swift_line_may_match(index, &line, receiver),
                            "pattern {index} matches `{line}`"
                        );
                    }
                }
            }
        }
        assert!(matched.iter().all(|&count| count > 0), "{matched:?}");
        let whole = local_receiver_type_patterns(Language::Swift, "lg");
        assert_eq!(whole.len(), SWIFT_RECEIVER_PATTERNS);
        for (index, (re, check)) in whole.iter().enumerate() {
            let (src, want) = swift_receiver_pattern(index, "lg");
            assert_eq!((re.as_str(), *check), (src.as_str(), want));
        }
    }

    /// [`csharp_receiver_capture`] captures what each of C#'s compiled
    /// receiver patterns captures, on written declarations and on lines
    /// pieced together from the parts the patterns read (Unicode words and
    /// whitespace, type arguments, arrays, overlapping receivers).
    #[test]
    fn csharp_receiver_capture_is_what_the_compiled_patterns_capture() {
        let templates = [
            "var {r} = new Foo();",
            "{r}\u{3000}=\u{a0}new Bar.Baz<T>()",
            "Foo {r} = new Bar();",
            "List<string> {r};",
            "Dictionary<string, List<int>>? {r} = null;",
            "Dictionary<{r}, Foo> {r};",
            "Abc<x Foo {r}, y> {r};",
            "public void Go(JsonReader {r}, int depth)",
            "Map<K, V>[] {r};",
            "int[,] {r} = x; Foo {r})",
            "Foo\t{r}\u{2003};",
            "foreach (Item {r} in items)",
            "foreach(var {r} in xs) foreach (JToken? {r}\u{a0}in t)",
            "foreach (KeyValuePair<string, JToken> {r} in o)",
            "{r}.Call(); x = {r}",
            "{r} == new X",
            "a{r} = new X(); Foo a{r};",
            "\u{e9}{r} = new X(); \u{c9}t\u{e9} {r};",
            "Foo.Bar {r}, Baz {r}= new Qux()",
            "Abc<Def<G>> [] [ , ]  ? {r} ;",
            "Foo<(a, b)> {r};",
            "x = Foo {r} ; y = Bar {r} =",
        ];
        let receivers = ["reader", "r", "aa", "_items", "x1", "Value"];
        let compiled = |receiver: &str| local_receiver_type_patterns(Language::CSharp, receiver);
        let check = |line: &str, receiver: &str, patterns: &[(Regex, PatternCheck)]| {
            assert_eq!(patterns.len(), CSHARP_RECEIVER_PATTERNS);
            for (index, (re, _)) in patterns.iter().enumerate() {
                let want = re
                    .captures(line)
                    .and_then(|caps| caps.get(1).map(|m| m.as_str()));
                assert_eq!(
                    csharp_receiver_capture(index, line, receiver),
                    want,
                    "pattern {index}, receiver {receiver}, line `{line}`"
                );
            }
        };
        let mut matched = [0usize; CSHARP_RECEIVER_PATTERNS];
        for receiver in receivers {
            assert!(is_plain_csharp_receiver(receiver));
            let patterns = compiled(receiver);
            for template in templates {
                let line = template.replace("{r}", receiver);
                check(&line, receiver, &patterns);
                for (index, (re, _)) in patterns.iter().enumerate() {
                    matched[index] += usize::from(re.is_match(&line));
                }
            }
        }
        assert!(matched.iter().all(|&count| count > 0), "{matched:?}");
        // Lines pieced from the parts, by a fixed generator.
        let pieces = [
            "Foo",
            "Bar.Baz",
            "a",
            "aa",
            "aaa",
            "r",
            "_items",
            "x1",
            "Value",
            "new",
            "foreach",
            "in",
            "var",
            " ",
            "  ",
            "\t",
            "\u{a0}",
            "\u{3000}",
            "=",
            ";",
            ",",
            ")",
            "(",
            "<",
            ">",
            "[",
            "]",
            "?",
            ".",
            "{",
            "}",
            "\u{e9}",
            "\u{c9}t\u{e9}",
            "List<int>",
            "[,]",
            "<string, List<int>>",
            "Dictionary<",
        ];
        let mut seed: u64 = 0x2026_1217;
        let mut next = |bound: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as usize) % bound
        };
        let all: Vec<_> = receivers.iter().map(|r| (*r, compiled(r))).collect();
        for _ in 0..4000 {
            let length = 2 + next(12);
            let line: String = (0..length).map(|_| pieces[next(pieces.len())]).collect();
            let (receiver, patterns) = &all[next(all.len())];
            check(&line, receiver, patterns);
        }
        for receiver in ["", "a.b", "x$y", "\u{e9}t\u{e9}", &"a".repeat(129)] {
            assert!(!is_plain_csharp_receiver(receiver), "{receiver}");
        }
    }

    /// [`ts_receiver_capture`] matches what each of the JavaScript family's
    /// compiled receiver patterns matches, the whole match and its capture,
    /// on written declarations and on lines pieced together from the parts
    /// the patterns read (Unicode words and whitespace, `$`, namespaces,
    /// type arguments, brackets, overlapping receivers).
    #[test]
    fn ts_receiver_capture_is_what_the_compiled_patterns_capture() {
        let templates = [
            "const {r} = new Foo();",
            "let {r}\u{3000}=\u{a0}new lib.Bar$()",
            "function go({r}: Foo, depth: number)",
            "{r} : lib.Cache<string, number>",
            "{r}: Item[] = [];",
            "{r}: Map<string, Item[]>[]",
            "{r}: Foo<A<B>> [ ]",
            "{r}: Element[\"ids\"]",
            "{r}: ts.SourceFile; other: x.y.Z",
            "{r}: string; {r}: Widget",
            "a{r}: Foo; {r}: Bar",
            "\u{e9}{r}: Foo; \u{c9}t\u{e9} {r}: Baz",
            "x.{r}: Foo",
            "{r}.call(); x = {r}",
            "{r} == new X",
            "{r}: Foo<(a: number) => void>[]",
            "({r}: lib.a.B<T>[]) => {r}",
            "{r}: lowercase.only",
        ];
        let receivers = [
            "r", "aa", "_items", "x1", "Value", "$scope", "store$", "a$b",
        ];
        let compiled = |receiver: &str| {
            local_receiver_type_patterns(Language::TypeScript, &regex_escape(receiver))
        };
        let check = |line: &str, receiver: &str, patterns: &[(Regex, PatternCheck)]| {
            assert_eq!(patterns.len(), TS_RECEIVER_PATTERN_RESTS.len());
            for (index, (re, _)) in patterns.iter().enumerate() {
                let want = re
                    .captures(line)
                    .and_then(|caps| Some((caps.get(0)?.as_str(), caps.get(1)?.as_str())));
                assert_eq!(
                    ts_receiver_capture(index, line, receiver),
                    want,
                    "pattern {index}, receiver {receiver}, line `{line}`"
                );
            }
        };
        let mut matched = [0usize; 2];
        for receiver in receivers {
            assert!(is_plain_ts_receiver(receiver));
            let patterns = compiled(receiver);
            for template in templates {
                let line = template.replace("{r}", receiver);
                check(&line, receiver, &patterns);
                for (index, (re, _)) in patterns.iter().enumerate() {
                    matched[index] += usize::from(re.is_match(&line));
                }
            }
        }
        assert!(matched.iter().all(|&count| count > 0), "{matched:?}");
        // Lines pieced from the parts, by a fixed generator.
        let pieces = [
            "Foo",
            "lib.",
            "Bar.Baz",
            "a",
            "aa",
            "aaa",
            "r",
            "_items",
            "x1",
            "Value",
            "$",
            "$scope",
            "store$",
            "a$b",
            "new",
            " ",
            "  ",
            "\t",
            "\u{a0}",
            "\u{3000}",
            "=",
            ":",
            ";",
            ",",
            ")",
            "(",
            "<",
            ">",
            "[",
            "]",
            "[]",
            "\"ids\"",
            ".",
            "{",
            "}",
            "\u{e9}",
            "\u{c9}t\u{e9}",
            "Map<string, Item[]>",
            "<A<B>>",
            "ts.",
            "x.y.",
        ];
        let mut seed: u64 = 0x2027_0101;
        let mut next = |bound: usize| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((seed >> 33) as usize) % bound
        };
        let all: Vec<_> = receivers.iter().map(|r| (*r, compiled(r))).collect();
        for _ in 0..4000 {
            let length = 2 + next(12);
            let line: String = (0..length).map(|_| pieces[next(pieces.len())]).collect();
            let (receiver, patterns) = &all[next(all.len())];
            check(&line, receiver, patterns);
        }
        for receiver in ["", "a.b", "\u{e9}t\u{e9}", "a-b", &"a".repeat(129)] {
            assert!(!is_plain_ts_receiver(receiver), "{receiver}");
        }
    }

    fn refv(name: &str, kind: EdgeKind, path: &str, lang: Language, line: i64) -> RefView {
        RefView {
            row_id: None,
            from_node_id: "function:caller".to_string(),
            reference_name: name.to_string(),
            reference_kind: kind,
            line,
            column: 0,
            file_path: path.to_string(),
            language: lang,
            is_function_ref: false,
            reference_subkind: None::<ReferenceSubkind>,
        }
    }

    // ================= language family helpers ================================

    #[test]
    fn language_families_group_correctly() {
        assert!(same_language_family(Language::Java, Language::Kotlin));
        assert!(same_language_family(Language::Kotlin, Language::Scala));
        assert!(same_language_family(Language::Swift, Language::ObjC));
        assert!(same_language_family(Language::TypeScript, Language::Jsx));
        assert!(same_language_family(Language::JavaScript, Language::Tsx));
        assert!(same_language_family(Language::C, Language::Cpp));
        // C, C++, Objective-C and Swift interoperate natively (v1.6.1).
        assert!(same_language_family(Language::Swift, Language::Cpp));
        assert!(same_language_family(Language::ArkTs, Language::TypeScript));
        assert!(same_language_family(Language::Vue, Language::TypeScript));
        assert!(same_language_family(Language::CSharp, Language::Razor));
        // Identity always matches even for a language with no family.
        assert!(same_language_family(Language::Rust, Language::Rust));
        // Different families do not match.
        assert!(!same_language_family(Language::Java, Language::Swift));
        // A language with no family (Rust) does not match a different one.
        assert!(!same_language_family(Language::Rust, Language::Go));
    }

    #[test]
    fn code_boundary_covers_singleton_families_and_leaves_config_open() {
        // Two different code families cross.
        assert!(crosses_code_boundary(Language::Java, Language::Swift));
        assert!(crosses_code_boundary(Language::Rust, Language::TypeScript));
        assert!(crosses_code_boundary(Language::Python, Language::Go));
        // One family (or one language) does not.
        assert!(!crosses_code_boundary(Language::Java, Language::Kotlin));
        assert!(!crosses_code_boundary(Language::Lua, Language::Luau));
        assert!(!crosses_code_boundary(Language::Rust, Language::Rust));
        // Config and markup transitions stay open.
        assert!(!crosses_code_boundary(Language::Yaml, Language::Php));
        assert!(!crosses_code_boundary(
            Language::TypeScript,
            Language::Liquid
        ));
    }

    #[test]
    fn cross_family_results_need_bridge_evidence() {
        let ts_method = mk(
            "method:Adapter::map",
            NodeKind::Method,
            "map",
            "Adapter::map",
            "ui/adapter.ts",
            Language::TypeScript,
        );
        let rust_call = refv("map", EdgeKind::Calls, "src/lib.rs", Language::Rust, 1);
        let ctx = Ctx::default().node_by_id(ts_method.clone());
        let chosen = || {
            Some(ResolvedRef::new(
                rust_call.clone(),
                ts_method.id.clone(),
                0.5,
                ResolvedBy::ExactMatch,
            ))
        };
        assert!(
            gate_language_match(chosen(), &rust_call, &ctx).is_none(),
            "`v.iter().map()` never reaches TS"
        );

        let exported = {
            let mut node = mk(
                "function:add",
                NodeKind::Function,
                "add",
                "add",
                "go/lib.go",
                Language::Go,
            );
            node.start_line = 4;
            node.end_line = 4;
            node
        };
        let c_call = refv("add", EdgeKind::Calls, "native/main.c", Language::C, 1);
        let cgo = Ctx::default()
            .node_by_id(exported.clone())
            .file("go/lib.go", "package main\nimport \"C\"\n//export add\nfunc add(a, b C.int) C.int { return a + b }\n");
        let via_cgo = Some(ResolvedRef::new(
            c_call.clone(),
            exported.id.clone(),
            0.5,
            ResolvedBy::ExactMatch,
        ));
        assert!(
            gate_language_match(via_cgo, &c_call, &cgo).is_some(),
            "a cgo //export is a C ABI bridge"
        );
    }

    #[test]
    fn language_gate_references_keeps_only_same_family() {
        // References edge: cross-family candidates are dropped.
        let same = mk(
            "function:a",
            NodeKind::Function,
            "f",
            "f",
            "src/a.ts",
            Language::TypeScript,
        );
        let cross = mk(
            "function:b",
            NodeKind::Function,
            "f",
            "f",
            "src/b.java",
            Language::Java,
        );
        let r = refv(
            "f",
            EdgeKind::References,
            "src/c.ts",
            Language::TypeScript,
            1,
        );
        let out = apply_language_gate(vec![same.clone(), cross], &r);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "function:a");
    }

    #[test]
    fn language_gate_other_kind_passes_through() {
        let a = mk(
            "function:a",
            NodeKind::Function,
            "f",
            "f",
            "src/a.java",
            Language::Java,
        );
        let b = mk(
            "function:b",
            NodeKind::Function,
            "f",
            "f",
            "src/b.ts",
            Language::TypeScript,
        );
        let r = refv("f", EdgeKind::Calls, "src/x.ts", Language::TypeScript, 1);
        let out = apply_language_gate(vec![a, b], &r);
        assert_eq!(out.len(), 2);
    }

    // ================= match_by_file_path =====================================

    #[test]
    fn file_path_bare_symbol_without_extension_declines() {
        // A bare ref without `/` and without a short extension is not a file ref.
        let ctx = Ctx::default();
        let r = refv(
            "Widget",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_file_path(&r, &ctx).is_none());
    }

    #[test]
    fn file_path_no_matching_file_nodes_declines() {
        // Path-like ref but there are no File nodes with that basename.
        let ctx = Ctx::default().name("b.ts", vec![]);
        let r = refv(
            "a/b.ts",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_file_path(&r, &ctx).is_none());
    }

    #[test]
    fn file_path_exact_qualified_match_high_confidence() {
        let file = mk(
            "file:src/a/b.ts",
            NodeKind::File,
            "b.ts",
            "a/b.ts",
            "a/b.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("b.ts", vec![file]);
        let r = refv(
            "a/b.ts",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        let res = match_by_file_path(&r, &ctx).expect("exact file match");
        assert_eq!(res.target_node_id, "file:src/a/b.ts");
        assert_eq!(res.resolved_by, ResolvedBy::FilePath);
        assert!((res.confidence - 0.95).abs() < 1e-9);
    }

    #[test]
    fn file_path_suffix_match_picks_closest_and_medium_confidence() {
        // Two file nodes end with the ref; the one in the same dir as the ref wins.
        let near = mk(
            "file:1",
            NodeKind::File,
            "util.ts",
            "app/util.ts",
            "app/util.ts",
            Language::TypeScript,
        );
        let far = mk(
            "file:2",
            NodeKind::File,
            "util.ts",
            "lib/util.ts",
            "lib/util.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("util.ts", vec![near, far]);
        let r = refv(
            "util.ts",
            EdgeKind::References,
            "app/main.ts",
            Language::TypeScript,
            1,
        );
        let res = match_by_file_path(&r, &ctx).expect("suffix match");
        assert_eq!(res.target_node_id, "file:1");
        assert!((res.confidence - 0.85).abs() < 1e-9);
    }

    #[test]
    fn file_path_single_same_named_file_low_confidence() {
        // Single file node whose path neither equals nor suffix-matches the ref.
        let f = mk(
            "file:only",
            NodeKind::File,
            "b.ts",
            "totally/other.ts",
            "totally/other.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("b.ts", vec![f]);
        let r = refv(
            "weird/b.ts",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        let res = match_by_file_path(&r, &ctx).expect("single file fallback");
        assert_eq!(res.target_node_id, "file:only");
        assert!((res.confidence - 0.7).abs() < 1e-9);
    }

    #[test]
    fn file_path_multiple_non_matching_files_declines() {
        // >1 file node, none exact/suffix — no fallback (len != 1).
        let a = mk(
            "file:a",
            NodeKind::File,
            "b.ts",
            "one/other.ts",
            "one/other.ts",
            Language::TypeScript,
        );
        let b = mk(
            "file:b",
            NodeKind::File,
            "b.ts",
            "two/other.ts",
            "two/other.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("b.ts", vec![a, b]);
        let r = refv(
            "weird/b.ts",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_file_path(&r, &ctx).is_none());
    }

    #[test]
    fn file_path_short_extension_bare_filename_is_file_ref() {
        // `Foo.h` — bare filename with a short extension counts as a file ref.
        let f = mk(
            "file:h",
            NodeKind::File,
            "Foo.h",
            "inc/Foo.h",
            "inc/Foo.h",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("Foo.h", vec![f]);
        let r = refv("Foo.h", EdgeKind::References, "src/x.cpp", Language::Cpp, 1);
        assert!(match_by_file_path(&r, &ctx).is_some());
    }

    #[test]
    fn has_short_extension_variants() {
        assert!(has_short_extension("Foo.h"));
        assert!(has_short_extension("a.ts"));
        // A 6-char extension is too long (max 4).
        assert!(!has_short_extension("x.liquid"));
        assert!(!has_short_extension("noext"));
        assert!(!has_short_extension("trailingdot."));
        // The extension must start with an alphabetic char.
        assert!(!has_short_extension("bad.123"));
        assert!(has_short_extension("f.cpp"));
        assert!(!has_short_extension("f.toolong"));
    }

    #[test]
    fn file_path_empty_basename_declines() {
        // A ref ending in `/` yields an empty basename.
        let ctx = Ctx::default();
        let r = refv(
            "a/b/",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_file_path(&r, &ctx).is_none());
    }

    // ================= match_by_exact_name ====================================

    #[test]
    fn exact_name_empty_candidates_declines() {
        let ctx = Ctx::default();
        let r = refv("Nope", EdgeKind::Calls, "src/a.ts", Language::TypeScript, 1);
        assert!(match_by_exact_name(&r, &ctx).is_none());
    }

    #[test]
    fn exact_name_single_same_language_high_confidence() {
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_by_exact_name(&r, &ctx).expect("single match");
        assert_eq!(res.resolved_by, ResolvedBy::ExactMatch);
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn exact_name_single_cross_language_half_confidence() {
        // Single candidate in another language family (Python calling C):
        // name matching gives it 0.5; the gate on the chosen result judges
        // the code boundary afterwards.
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "native/run.c",
            Language::C,
        );
        let ctx = Ctx::default().name("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "app/b.py", Language::Python, 1);
        let res = match_by_exact_name(&r, &ctx).expect("single cross match");
        assert!((res.confidence - 0.5).abs() < 1e-9);
    }

    /// #3052: the one candidate of a name in another language of the
    /// reference's family is no cross-language guess: a `.jsx` helper
    /// called from `.ts`, `.ts` from `.tsx`, Java from Kotlin, C from
    /// Objective-C, Swift from Objective-C.
    #[test]
    fn c14_a_lone_candidate_in_the_references_family_scores_0_9() {
        for (candidate_path, candidate_language, reference_path, reference_language) in [
            ("src/a.jsx", Language::Jsx, "src/b.ts", Language::TypeScript),
            ("src/a.ts", Language::TypeScript, "src/b.tsx", Language::Tsx),
            ("src/A.java", Language::Java, "src/B.kt", Language::Kotlin),
            ("src/a.c", Language::C, "src/b.m", Language::ObjC),
            ("src/A.swift", Language::Swift, "src/b.m", Language::ObjC),
        ] {
            let n = mk(
                "function:x",
                NodeKind::Function,
                "run",
                "run",
                candidate_path,
                candidate_language,
            );
            let ctx = Ctx::default().name("run", vec![n]);
            let r = refv(
                "run",
                EdgeKind::Calls,
                reference_path,
                reference_language,
                1,
            );
            let res = match_by_exact_name(&r, &ctx).expect("single family match");
            assert_eq!(
                (reference_path, res.confidence),
                (reference_path, 0.9),
                "{candidate_path}"
            );
        }
    }

    /// #3052: judging a lone candidate by family lets no Go call into C
    /// through: the two are no family, so the match stays a 0.5 guess, and
    /// the gate on the chosen result still wants the cgo bridge.
    #[test]
    fn c14_a_go_call_into_c_still_needs_the_cgo_bridge() {
        let add = mk(
            "function:add",
            NodeKind::Function,
            "add",
            "add",
            "native/add.c",
            Language::C,
        );
        let ctx = Ctx::default()
            .name("add", vec![add.clone()])
            .node_by_id(add);
        let r = refv("add", EdgeKind::Calls, "cmd/main.go", Language::Go, 3);
        let res = match_by_exact_name(&r, &ctx).expect("single cross match");
        assert!((res.confidence - 0.5).abs() < 1e-9, "{}", res.confidence);
        assert!(gate_language_match(Some(res), &r, &ctx).is_none());
    }

    #[test]
    fn exact_name_multi_candidate_ranks_same_file_high_confidence() {
        // Multiple candidates; the same-file one wins, and as the one candidate
        // in the reference's own file it is a settled pick => confidence 0.9.
        let same = mk(
            "function:same",
            NodeKind::Function,
            "run",
            "run",
            "src/app/b.ts",
            Language::TypeScript,
        );
        let other = mk(
            "function:other",
            NodeKind::Function,
            "run",
            "run",
            "far/away/x.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("run", vec![same, other]);
        let r = refv(
            "run",
            EdgeKind::Calls,
            "src/app/b.ts",
            Language::TypeScript,
            5,
        );
        let res = match_by_exact_name(&r, &ctx).expect("multi match");
        assert_eq!(res.target_node_id, "function:same");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn exact_name_multi_candidate_near_pick_high_confidence() {
        // Multiple candidates; the winner, in another file, shares >=2 leading
        // dir segments with the ref (proximity 2*15=30 >= 30) => confidence 0.7.
        let near = mk(
            "function:near",
            NodeKind::Function,
            "run",
            "run",
            "src/app/a.ts",
            Language::TypeScript,
        );
        let other = mk(
            "function:other",
            NodeKind::Function,
            "run",
            "run",
            "far/away/x.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("run", vec![near, other]);
        let r = refv(
            "run",
            EdgeKind::Calls,
            "src/app/b.ts",
            Language::TypeScript,
            5,
        );
        let res = match_by_exact_name(&r, &ctx).expect("multi near match");
        assert_eq!(res.target_node_id, "function:near");
        assert!((res.confidence - 0.7).abs() < 1e-9);
    }

    #[test]
    fn exact_name_multi_candidate_low_proximity_low_confidence() {
        // Multiple candidates all far away => best proximity < 30 => 0.4.
        let a = mk(
            "function:a",
            NodeKind::Function,
            "run",
            "run",
            "aaa/bbb/x.ts",
            Language::TypeScript,
        );
        let b = mk(
            "function:b",
            NodeKind::Function,
            "run",
            "run",
            "ccc/ddd/y.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("run", vec![a, b]);
        let r = refv(
            "run",
            EdgeKind::Calls,
            "zzz/main.ts",
            Language::TypeScript,
            1,
        );
        let res = match_by_exact_name(&r, &ctx).expect("multi far match");
        assert!((res.confidence - 0.4).abs() < 1e-9);
    }

    // ---- exact-name confidence: what decided the pick scores it ------------

    /// `node` starting and ending at `line`.
    fn at_line(mut node: Node, line: i64) -> Node {
        node.start_line = line;
        node.end_line = line;
        node
    }

    /// `node` spanning `start..=end`.
    fn spanning(mut node: Node, start: i64, end: i64) -> Node {
        node.start_line = start;
        node.end_line = end;
        node
    }

    /// `reference` written inside the node `from`.
    fn from(mut reference: RefView, from: &str) -> RefView {
        reference.from_node_id = from.to_string();
        reference
    }

    #[track_caller]
    fn assert_match(result: Option<ResolvedRef>, target: &str, confidence: f64) {
        let result =
            result.unwrap_or_else(|| panic!("no match; expected {target} at {confidence}"));
        assert_eq!(
            (result.target_node_id.as_str(), result.confidence),
            (target, confidence)
        );
    }

    /// #211: the one candidate the scope filters leave is the match, counted
    /// after them: a Rust `impl Error` whose enum-member namesake the
    /// supertype filter drops reaches the trait at 0.9, not at the proximity
    /// score of a pick between two.
    #[test]
    fn x12_the_survivor_of_the_scope_filters_scores_as_a_lone_candidate() {
        let member = mk(
            "enum_member:Error",
            NodeKind::EnumMember,
            "Error",
            "MapperError::Error",
            "src/lib.rs",
            Language::Rust,
        );
        let trait_node = mk(
            "trait:Error",
            NodeKind::Trait,
            "Error",
            "Error",
            "src/ports.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("Error", vec![member, trait_node]);
        let r = refv(
            "Error",
            EdgeKind::Implements,
            "src/lib.rs",
            Language::Rust,
            8,
        );
        assert_match(match_by_exact_name(&r, &ctx), "trait:Error", 0.9);
    }

    /// #211: a survivor the filters cut out of several candidates, in
    /// another language of the reference's code family, is a 0.5 guess: a
    /// bare Lua call reaches no table's method, which leaves the Luau
    /// function.
    #[test]
    fn x12_a_survivor_in_another_language_of_the_code_family_is_a_guess() {
        let method = mk(
            "method:M::shared",
            NodeKind::Method,
            "shared",
            "M::shared",
            "lib/mod.lua",
            Language::Lua,
        );
        let luau = mk(
            "function:shared",
            NodeKind::Function,
            "shared",
            "shared",
            "lib/util.luau",
            Language::Luau,
        );
        let ctx = Ctx::default().name("shared", vec![method, luau]);
        let r = refv("shared", EdgeKind::Calls, "main.lua", Language::Lua, 2);
        assert_match(match_by_exact_name(&r, &ctx), "function:shared", 0.5);
    }

    /// KEEP-RUST (#211): a survivor the filters cut out of several candidates,
    /// in another language, is declined, where upstream gives it 0.5, when
    /// its language or the reference's has no code family: the language gate
    /// after the pipeline judges a pair only when both languages have one. A
    /// GDScript `extends Node` is no C++ struct, and a Python class extending
    /// `Node` no GDScript class, once the enum entry of the name is filtered
    /// out. (A GDScript `extends` and a Rust struct: see
    /// `kind_filter_does_not_reach_the_single_candidate_shortcut`.)
    #[test]
    fn x12_a_survivor_where_a_language_has_no_code_family_is_declined() {
        let cases = [
            (
                "scripts/effect_manager.gd",
                Language::Gdscript,
                mk(
                    "enum_member:Kind::Node",
                    NodeKind::EnumMember,
                    "Node",
                    "Kind::Node",
                    "native/kind.h",
                    Language::Cpp,
                ),
                mk(
                    "struct:Node",
                    NodeKind::Struct,
                    "Node",
                    "Node",
                    "native/node.h",
                    Language::Cpp,
                ),
            ),
            (
                "app/tree.py",
                Language::Python,
                mk(
                    "enum_member:Kind::Node",
                    NodeKind::EnumMember,
                    "Node",
                    "Kind::Node",
                    "app/kinds.py",
                    Language::Python,
                ),
                mk(
                    "class:Node",
                    NodeKind::Class,
                    "Node",
                    "Node",
                    "scripts/node.gd",
                    Language::Gdscript,
                ),
            ),
        ];
        for (path, language, member, survivor) in cases {
            let ctx = Ctx::default().name("Node", vec![member, survivor]);
            let r = refv("Node", EdgeKind::Extends, path, language, 1);
            assert_eq!(
                match_by_exact_name(&r, &ctx).map(|res| res.target_node_id),
                None,
                "{path}"
            );
        }
    }

    /// #211: a survivor the filters cut out of several candidates, in another
    /// code family than the reference's, scores 0.5 as upstream's does, and
    /// the language gate after the pipeline keeps it only across a bridge: a
    /// Python class extending `Node` is no C++ struct once the enum entry of
    /// the name is filtered out.
    #[test]
    fn x12_a_survivor_from_another_code_family_is_left_to_the_language_gate() {
        let member = mk(
            "enum_member:Kind::Node",
            NodeKind::EnumMember,
            "Node",
            "Kind::Node",
            "native/kind.h",
            Language::Cpp,
        );
        let strukt = mk(
            "struct:Node",
            NodeKind::Struct,
            "Node",
            "Node",
            "native/node.h",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .name("Node", vec![member.clone(), strukt.clone()])
            .node_by_id(member)
            .node_by_id(strukt);
        let r = refv(
            "Node",
            EdgeKind::Extends,
            "app/tree.py",
            Language::Python,
            3,
        );
        assert_match(match_by_exact_name(&r, &ctx), "struct:Node", 0.5);
        let picked = match_reference(&r, &ctx);
        assert_match(picked.clone(), "struct:Node", 0.5);
        // No bridge joins Python and C++, so the gate drops the pick.
        assert_eq!(gate_language_match(picked, &r, &ctx), None);
    }

    /// `cde4cd74`: of several candidates, the one definition in the call
    /// site's own file is a settled pick and scores 0.9 however shallow the
    /// path.
    #[test]
    fn n58_the_one_definition_in_the_call_sites_file_is_a_settled_pick() {
        let own = mk(
            "function:x.helper",
            NodeKind::Function,
            "helper",
            "helper",
            "x.py",
            Language::Python,
        );
        let other = mk(
            "function:other.helper",
            NodeKind::Function,
            "helper",
            "helper",
            "pkg/other.py",
            Language::Python,
        );
        let ctx = Ctx::default().name("helper", vec![other, own]);
        let r = refv("helper", EdgeKind::Calls, "x.py", Language::Python, 5);
        assert_match(match_by_exact_name(&r, &ctx), "function:x.helper", 0.9);
    }

    /// `cde4cd74`: a pick the file does not settle keeps the proximity score:
    /// a second candidate in the file, where line distance decides, or the
    /// caller itself, which a call that lost its receiver reaches too.
    #[test]
    fn n58_a_pick_the_file_does_not_settle_keeps_the_proximity_score() {
        let first = at_line(
            mk(
                "function:helper@2",
                NodeKind::Function,
                "helper",
                "helper",
                "x.c",
                Language::C,
            ),
            2,
        );
        let second = at_line(
            mk(
                "function:helper@4",
                NodeKind::Function,
                "helper",
                "helper",
                "x.c",
                Language::C,
            ),
            4,
        );
        let other = mk(
            "function:other.helper",
            NodeKind::Function,
            "helper",
            "helper",
            "lib/other.c",
            Language::C,
        );
        let ctx = Ctx::default().name("helper", vec![other, first, second]);
        let r = refv("helper", EdgeKind::Calls, "x.c", Language::C, 6);
        assert_match(match_by_exact_name(&r, &ctx), "function:helper@4", 0.4);

        let walk = mk(
            "function:walk",
            NodeKind::Function,
            "walk",
            "walk",
            "x.py",
            Language::Python,
        );
        let other = mk(
            "function:other.walk",
            NodeKind::Function,
            "walk",
            "walk",
            "pkg/other.py",
            Language::Python,
        );
        let ctx = Ctx::default().name("walk", vec![other, walk]);
        let r = from(
            refv("walk", EdgeKind::Calls, "x.py", Language::Python, 2),
            "function:walk",
        );
        assert_match(match_by_exact_name(&r, &ctx), "function:walk", 0.4);
    }

    /// `cde4cd74`: the file settles a method only for a caller inside the
    /// method's class, and another member only for a caller inside its
    /// owner, unless the file declares that owner as nothing but a function
    /// or method (lexical reachability scoped the member already) or not at
    /// all. A sibling class's method and the entry of an enum beside the
    /// caller keep the proximity score.
    #[test]
    fn n58_a_member_is_settled_only_inside_its_owner() {
        let run = mk(
            "method:A::run",
            NodeKind::Method,
            "run",
            "A::run",
            "x.cpp",
            Language::Cpp,
        );
        let free = mk(
            "function:run",
            NodeKind::Function,
            "run",
            "run",
            "pkg/other.h",
            Language::Cpp,
        );
        let in_class = mk(
            "method:A::go",
            NodeKind::Method,
            "go",
            "A::go",
            "x.cpp",
            Language::Cpp,
        );
        let outside = mk(
            "function:go",
            NodeKind::Function,
            "go",
            "go",
            "x.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .name("run", vec![free, run])
            .node_by_id(in_class)
            .node_by_id(outside);
        let call = refv("run", EdgeKind::Calls, "x.cpp", Language::Cpp, 5);
        assert_match(
            match_by_exact_name(&from(call.clone(), "method:A::go"), &ctx),
            "method:A::run",
            0.9,
        );
        assert_match(
            match_by_exact_name(&from(call, "function:go"), &ctx),
            "method:A::run",
            0.4,
        );

        // An enum's entry, read beside the enum by a function outside it.
        let entry = mk(
            "enum_member:Param::Dns",
            NodeKind::EnumMember,
            "Dns",
            "Param::Dns",
            "x.cpp",
            Language::Cpp,
        );
        let class = mk(
            "class:Dns",
            NodeKind::Class,
            "Dns",
            "Dns",
            "dns.h",
            Language::Cpp,
        );
        let param = mk(
            "enum:Param",
            NodeKind::Enum,
            "Param",
            "Param",
            "x.cpp",
            Language::Cpp,
        );
        let make = mk(
            "function:make",
            NodeKind::Function,
            "make",
            "make",
            "x.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .name("Dns", vec![class, entry])
            .qualified("Param", vec![param])
            .node_by_id(make);
        let read = from(
            refv("Dns", EdgeKind::References, "x.cpp", Language::Cpp, 6),
            "function:make",
        );
        assert_match(
            match_by_exact_name(&read, &ctx),
            "enum_member:Param::Dns",
            0.4,
        );

        // An owner the file declares only as a function, or not at all: the
        // caller's whereabouts do not matter.
        let inner = mk(
            "function:outer::inner",
            NodeKind::Function,
            "inner",
            "outer::inner",
            "x.ts",
            Language::TypeScript,
        );
        let elsewhere = mk(
            "function:inner",
            NodeKind::Function,
            "inner",
            "inner",
            "lib/inner.ts",
            Language::TypeScript,
        );
        let outer = spanning(
            mk(
                "function:outer",
                NodeKind::Function,
                "outer",
                "outer",
                "x.ts",
                Language::TypeScript,
            ),
            1,
            10,
        );
        let ctx = Ctx::default()
            .name("inner", vec![elsewhere.clone(), inner])
            .qualified("outer", vec![outer]);
        let call = refv("inner", EdgeKind::Calls, "x.ts", Language::TypeScript, 5);
        assert_match(
            match_by_exact_name(&call, &ctx),
            "function:outer::inner",
            0.9,
        );
        let undeclared = mk(
            "function:ns::helper",
            NodeKind::Function,
            "helper",
            "ns::helper",
            "x.cpp",
            Language::Cpp,
        );
        let free = mk(
            "function:helper",
            NodeKind::Function,
            "helper",
            "helper",
            "lib/helper.h",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("helper", vec![free, undeclared]);
        let call = refv("helper", EdgeKind::Calls, "x.cpp", Language::Cpp, 5);
        assert_match(match_by_exact_name(&call, &ctx), "function:ns::helper", 0.9);
    }

    /// `81559dcc`: proximity is capped, so on a deep tree two copies of one
    /// symbol tie; the caller's own copy, uniquely closest, wins, and exact
    /// matching scores it 0.8: the name is not in doubt, only which copy.
    #[test]
    fn n61_a_tie_among_copies_goes_to_the_callers_own_copy() {
        let rc2 = mk(
            "function:rc2.compute",
            NodeKind::Function,
            "compute",
            "compute",
            "a/b/c/d/e/f/rc2/util.py",
            Language::Python,
        );
        let rcpro2 = mk(
            "function:rcpro2.compute",
            NodeKind::Function,
            "compute",
            "compute",
            "a/b/c/d/e/f/rcpro2/util.py",
            Language::Python,
        );
        let r = refv(
            "compute",
            EdgeKind::Calls,
            "a/b/c/d/e/f/rcpro2/main.py",
            Language::Python,
            2,
        );
        let pool = [rc2.clone(), rcpro2.clone()];
        assert_eq!(
            find_best_match(&r, &pool).map(|best| best.id.as_str()),
            Some("function:rcpro2.compute")
        );
        let ctx = Ctx::default().name("compute", vec![rc2, rcpro2]);
        assert_match(
            match_by_exact_name(&r, &ctx),
            "function:rcpro2.compute",
            0.8,
        );
    }

    /// `81559dcc`: without a copy uniquely closest, or when the tied
    /// candidates are not all copies of one symbol, the first of the tie
    /// keeps the pick and the proximity score; the caller's own copy being
    /// the caller keeps the proximity score too.
    #[test]
    fn n61_without_a_uniquely_closest_copy_the_pick_stays() {
        let copy = |id: &str, path: &str| {
            mk(
                id,
                NodeKind::Function,
                "compute",
                "compute",
                path,
                Language::Python,
            )
        };
        let rc2 = copy("function:rc2", "a/b/c/d/e/f/rc2/util.py");
        let rcpro2 = copy("function:rcpro2", "a/b/c/d/e/f/rcpro2/util.py");
        let ctx = Ctx::default().name("compute", vec![rc2.clone(), rcpro2]);
        let top = refv(
            "compute",
            EdgeKind::Calls,
            "a/b/c/d/e/f/top.py",
            Language::Python,
            2,
        );
        assert_match(match_by_exact_name(&top, &ctx), "function:rc2", 0.7);

        // Another file name: not a copy.
        let tools = copy("function:tools", "a/b/c/d/e/f/rcpro2/tools.py");
        let ctx = Ctx::default().name("compute", vec![rc2, tools]);
        let r = refv(
            "compute",
            EdgeKind::Calls,
            "a/b/c/d/e/f/rcpro2/main.py",
            Language::Python,
            2,
        );
        assert_match(match_by_exact_name(&r, &ctx), "function:rc2", 0.7);

        let walk = |id: &str, path: &str| {
            mk(
                id,
                NodeKind::Function,
                "walk",
                "walk",
                path,
                Language::Python,
            )
        };
        let ctx = Ctx::default().name(
            "walk",
            vec![
                walk("function:rc2.walk", "a/b/c/d/e/f/rc2/walk.py"),
                walk("function:rcpro2.walk", "a/b/c/d/e/f/rcpro2/walk.py"),
            ],
        );
        let r = from(
            refv(
                "walk",
                EdgeKind::Calls,
                "a/b/c/d/e/f/rcpro2/walk.py",
                Language::Python,
                2,
            ),
            "function:rcpro2.walk",
        );
        assert_match(match_by_exact_name(&r, &ctx), "function:rcpro2.walk", 0.7);
    }

    /// `81559dcc`: the tie rule is `find_best_match`'s, so an Erlang call
    /// into a header two copies of an application define reaches the
    /// caller's own copy too; its score stays the header pick's proximity
    /// score, the 0.8 being exact matching's alone.
    #[test]
    fn n61_an_erlang_header_pick_takes_the_callers_own_copy() {
        let header = |id: &str, path: &str| {
            mk(
                id,
                NodeKind::Function,
                "f",
                "defs::f/1",
                path,
                Language::Erlang,
            )
        };
        let ctx = Ctx::default().name(
            "f",
            vec![
                header("function:rc2.f", "a/b/c/d/e/f/rc2/include/defs.hrl"),
                header("function:rcpro2.f", "a/b/c/d/e/f/rcpro2/include/defs.hrl"),
            ],
        );
        let r = refv(
            "f/1",
            EdgeKind::Calls,
            "a/b/c/d/e/f/rcpro2/src/app.erl",
            Language::Erlang,
            3,
        );
        assert_match(match_reference(&r, &ctx), "function:rcpro2.f", 0.7);
    }

    // ================= match_by_qualified_name ================================

    #[test]
    fn qualified_name_requires_separator() {
        let ctx = Ctx::default();
        let r = refv(
            "bareName",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_qualified_name(&r, &ctx).is_none());
    }

    #[test]
    fn qualified_name_single_exact_match() {
        let n = mk(
            "method:m",
            NodeKind::Method,
            "get",
            "Foo::get",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().qualified("Foo::get", vec![n]);
        let r = refv("Foo::get", EdgeKind::Calls, "src/b.rs", Language::Rust, 1);
        let res = match_by_qualified_name(&r, &ctx).expect("qualified exact");
        assert_eq!(res.resolved_by, ResolvedBy::QualifiedName);
        assert!((res.confidence - 0.95).abs() < 1e-9);
    }

    #[test]
    fn qualified_name_partial_suffix_match() {
        // No exact qualified hit, but the last segment's node ends with the ref.
        let n = mk(
            "method:m",
            NodeKind::Method,
            "get",
            "pkg::Foo::get",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .qualified("Foo::get", vec![])
            .name("get", vec![n]);
        let r = refv("Foo::get", EdgeKind::Calls, "src/b.rs", Language::Rust, 1);
        let res = match_by_qualified_name(&r, &ctx).expect("partial qualified");
        assert!((res.confidence - 0.85).abs() < 1e-9);
    }

    /// Upstream `keepForRef` (#1180): a `calls` reference's exact and partial
    /// qualified candidates leave out config-key constants; a `references`
    /// one (an `@Value` binding's) keeps them.
    #[test]
    fn a_call_never_resolves_to_a_config_key() {
        let key = |language: Language| {
            mk(
                "constant:key",
                NodeKind::Constant,
                "process",
                "service.process",
                "src/main/resources/application.yml",
                language,
            )
        };
        let method = mk(
            "method:process",
            NodeKind::Method,
            "process",
            "app.service.process",
            "src/S.java",
            Language::Java,
        );
        for language in [Language::Yaml, Language::Properties] {
            let ctx = Ctx::default()
                .qualified("service.process", vec![key(language)])
                .name("process", vec![key(language), method.clone()]);
            let call = refv(
                "service.process",
                EdgeKind::Calls,
                "src/A.java",
                Language::Java,
                1,
            );
            let res = match_by_qualified_name(&call, &ctx).expect("the method by its tail");
            assert_eq!(res.target_node_id, "method:process");
            assert!((res.confidence - 0.85).abs() < 1e-9);
            let binding = refv(
                "service.process",
                EdgeKind::References,
                "src/A.java",
                Language::Java,
                1,
            );
            let res = match_by_qualified_name(&binding, &ctx).expect("the key");
            assert_eq!(res.target_node_id, "constant:key");
        }
        // Another language's constant stays a candidate.
        let ctx = Ctx::default().qualified("service.process", vec![key(Language::Java)]);
        let call = refv(
            "service.process",
            EdgeKind::Calls,
            "src/A.java",
            Language::Java,
            1,
        );
        assert_eq!(
            match_by_qualified_name(&call, &ctx).map(|res| res.target_node_id),
            Some("constant:key".to_string())
        );
    }

    #[test]
    fn qualified_name_dotted_no_match_declines() {
        let ctx = Ctx::default();
        let r = refv(
            "a.b.c",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_by_qualified_name(&r, &ctx).is_none());
    }

    #[test]
    fn erlang_qualified_name_requires_exact_written_arity() {
        let f1 = mk(
            "function:f1",
            NodeKind::Function,
            "f",
            "mod::f/1",
            "src/mod.erl",
            Language::Erlang,
        );
        let f2 = mk(
            "function:f2",
            NodeKind::Function,
            "f",
            "mod::f/2",
            "src/mod.erl",
            Language::Erlang,
        );
        let ctx = Ctx::default()
            .qualified("mod::f/2", vec![f2.clone()])
            .name("f", vec![f1, f2]);
        let hit = refv(
            "mod::f/2",
            EdgeKind::Calls,
            "src/client.erl",
            Language::Erlang,
            1,
        );
        assert_eq!(
            match_by_qualified_name(&hit, &ctx)
                .expect("exact arity")
                .target_node_id,
            "function:f2"
        );
        let miss = refv(
            "mod::f/3",
            EdgeKind::Calls,
            "src/client.erl",
            Language::Erlang,
            1,
        );
        assert!(match_by_qualified_name(&miss, &ctx).is_none());
    }

    #[test]
    fn erlang_arityless_qualified_name_requires_one_arity() {
        let single = mk(
            "function:work",
            NodeKind::Function,
            "work",
            "single::work/1",
            "src/single.erl",
            Language::Erlang,
        );
        let unique = Ctx::default().name("work", vec![single]);
        let reference = refv(
            "single::work",
            EdgeKind::Calls,
            "src/spawner.erl",
            Language::Erlang,
            1,
        );
        assert_eq!(
            match_by_qualified_name(&reference, &unique)
                .expect("unique arity")
                .target_node_id,
            "function:work"
        );

        let job1 = mk(
            "function:job1",
            NodeKind::Function,
            "job",
            "multi::job/1",
            "src/multi.erl",
            Language::Erlang,
        );
        let job2 = mk(
            "function:job2",
            NodeKind::Function,
            "job",
            "multi::job/2",
            "src/multi.erl",
            Language::Erlang,
        );
        let ambiguous = Ctx::default().name("job", vec![job1, job2]);
        let reference = refv(
            "multi::job",
            EdgeKind::Calls,
            "src/spawner.erl",
            Language::Erlang,
            1,
        );
        assert!(match_by_qualified_name(&reference, &ambiguous).is_none());
    }

    // ================= parse helpers ==========================================

    #[test]
    fn dot_and_colon_call_parsing() {
        assert_eq!(
            match_dot_call("obj.method"),
            Some(("obj".to_string(), "method".to_string()))
        );
        assert_eq!(
            match_dot_call("a.b.method"),
            Some(("a.b".to_string(), "method".to_string()))
        );
        // ObjC selector with trailing colon.
        assert_eq!(
            match_dot_call("obj.doThis:"),
            Some(("obj".to_string(), "doThis:".to_string()))
        );
        // Leading dot => no receiver.
        assert_eq!(match_dot_call(".method"), None);
        // No dot at all.
        assert_eq!(match_dot_call("method"), None);
        // Receiver with an illegal char.
        assert_eq!(match_dot_call("ob-j.method"), None);

        assert_eq!(
            match_colon_call("Foo::bar"),
            Some(("Foo".to_string(), "bar".to_string()))
        );
        assert_eq!(match_colon_call("::bar"), None);
        assert_eq!(match_colon_call("Foo::"), None);
        assert_eq!(match_colon_call("nocolon"), None);
    }

    #[test]
    fn selector_like_and_word_predicates() {
        assert!(is_selector_like("do"));
        assert!(is_selector_like("do:"));
        assert!(is_selector_like("do:with:"));
        assert!(!is_selector_like(""));
        assert!(!is_selector_like(":leading"));
        assert!(is_word("abc_1"));
        assert!(!is_word(""));
        assert!(!is_word("a b"));
    }

    #[test]
    fn js_builtin_methods_are_sorted_for_binary_search() {
        assert!(JS_BUILTIN_METHODS.windows(2).all(|pair| pair[0] < pair[1]));
        for name in ["map", "get", "then", "addEventListener", "return", "with"] {
            assert!(is_js_builtin_method(name), "{name}");
        }
        for name in ["send", "run", "Map", "mapAll"] {
            assert!(!is_js_builtin_method(name), "{name}");
        }
    }

    #[test]
    fn private_this_field_calls_split_only_the_exact_shape() {
        assert_eq!(
            split_private_this_field_call("this.#items.add"),
            Some(("#items", "add"))
        );
        assert_eq!(
            split_private_this_field_call("this.#$store.get"),
            Some(("#$store", "get"))
        );
        for name in [
            "this.items.add",
            "this.#.add",
            "this.#items",
            "this.#a.b.c",
            "that.#items.add",
            "this.#items.a-b",
        ] {
            assert_eq!(split_private_this_field_call(name), None, "{name}");
        }
    }

    #[test]
    fn ts_field_declarations_keep_public_and_private_names_apart() {
        let declared = |line: &str, field: &str, this_only: bool| {
            ts_field_on_line(line, field, this_only)
                .map(|found| (found.value_type, found.type_name))
        };
        assert_eq!(
            declared("  #items = new Set<string>();", "#items", false),
            Some((false, "Set".to_string()))
        );
        assert_eq!(declared("  #items = new Set();", "items", false), None);
        assert_eq!(declared("  items = new Cart();", "#items", false), None);
        assert_eq!(
            declared("  private readonly mailer?: ns.Mailer;", "mailer", false),
            Some((false, "ns.Mailer".to_string()))
        );
        assert_eq!(
            declared("  storage: typeof DraftHubStorage;", "storage", false),
            Some((true, "DraftHubStorage".to_string()))
        );
        assert_eq!(declared("  mailerX: Decoy;", "mailer", false), None);
        assert_eq!(
            declared("  users$: Observable<User>;", "users$", false),
            Some((false, "Observable".to_string()))
        );
        // Inside a method body only a `this.<field>` assignment counts.
        assert_eq!(
            declared(
                "  constructor() { this.mailer = new Mailer(); }",
                "mailer",
                true
            ),
            Some((false, "Mailer".to_string()))
        );
        assert_eq!(
            declared("  run() { const mailer = new Decoy(); }", "mailer", true),
            None
        );
        assert_eq!(
            declared("  run() { xthis.mailer = new Decoy(); }", "mailer", true),
            None
        );
    }

    #[test]
    fn parameter_properties_need_a_modifier_before_the_exact_name() {
        let line = "  constructor(private readonly mailer: Mailer, other: X, public items: Y) {}";
        assert!(declares_parameter_property(line, "mailer"));
        assert!(declares_parameter_property(line, "items"));
        assert!(!declares_parameter_property(line, "other"));
        assert!(!declares_parameter_property(line, "mail"));
        assert!(!declares_parameter_property(line, "#mailer"));
    }

    #[test]
    fn parse_method_call_prefers_dot_then_colon() {
        assert_eq!(
            parse_method_call("obj.m", Language::TypeScript),
            Some(("obj".to_string(), "m".to_string()))
        );
        assert_eq!(
            parse_method_call("Foo::m", Language::TypeScript),
            Some(("Foo".to_string(), "m".to_string()))
        );
        assert_eq!(parse_method_call("plain", Language::TypeScript), None);
        // Lua colon separator only recognized for Lua/Luau.
        assert_eq!(
            parse_method_call("lg:log", Language::Lua),
            Some(("lg".to_string(), "log".to_string()))
        );
        assert_eq!(parse_method_call("lg:log", Language::Rust), None);
        // R dollar separator only recognized for R.
        assert_eq!(
            parse_method_call("lg$log", Language::R),
            Some(("lg".to_string(), "log".to_string()))
        );
        assert_eq!(parse_method_call("lg$log", Language::TypeScript), None);
    }

    #[test]
    fn is_dot_call_gate() {
        assert!(is_dot_call("obj.method"));
        assert!(!is_dot_call("Foo::method"));
        assert!(!is_dot_call("plain"));
    }

    #[test]
    fn capitalize_and_camel_split() {
        assert_eq!(capitalize("word"), "Word");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("Already"), "Already");
        let words = split_camel_case("HTTPServerConfig");
        assert!(words.iter().any(|w| w == "HTTP"));
        assert!(words.iter().any(|w| w == "Server"));
        assert!(words.iter().any(|w| w == "Config"));
        // single-char words are dropped
        let ws = split_camel_case("aB");
        assert!(ws.is_empty() || ws.iter().all(|w| w.chars().count() > 1));
    }

    // ================= match_method_call ======================================

    #[test]
    fn method_call_declines_when_not_a_call_shape() {
        let ctx = Ctx::default();
        let r = refv(
            "plainname",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn rust_field_type_name_unwraps_only_auto_deref_layers() {
        for (raw, expected) in [
            ("Inner", Some("Inner")),
            ("&Inner", Some("Inner")),
            ("&'a mut Inner", Some("Inner")),
            ("Box<Inner>", Some("Inner")),
            ("Rc<Inner>", Some("Inner")),
            ("std::sync::Arc<Box<crate::inner::Inner>>", Some("Inner")),
            ("Box<dyn Source + Send>", Some("Source")),
            ("crate::inner::Inner", Some("Inner")),
            ("std::vec::IntoIter<u8>", None),
            ("regex::Regex", None),
            ("Option<Inner>", None),
            ("Vec<Inner>", None),
            ("Mutex<Inner>", None),
            ("T", None),
            ("u32", None),
            ("(Inner, Other)", None),
            ("*const Inner", None),
            ("[Inner; 4]", None),
        ] {
            assert_eq!(rust_field_type_name(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn rust_self_field_call_resolves_on_the_declared_type() {
        let source = "pub struct Outer {\n    pub(crate) inner: Box<Inner>,\n}\n";
        let mut owner = mk(
            "struct:outer",
            NodeKind::Struct,
            "Outer",
            "Outer",
            "src/outer.rs",
            Language::Rust,
        );
        owner.start_line = 1;
        owner.end_line = 3;
        let caller = mk(
            "method:outer-go",
            NodeKind::Method,
            "go",
            "Outer::go",
            "src/outer.rs",
            Language::Rust,
        );
        let inner = mk(
            "struct:inner",
            NodeKind::Struct,
            "Inner",
            "Inner",
            "src/inner.rs",
            Language::Rust,
        );
        let target = mk(
            "method:inner-run",
            NodeKind::Method,
            "run",
            "Inner::run",
            "src/inner.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .file("src/outer.rs", source)
            .node_by_id(caller)
            .name("Outer", vec![owner])
            .name("Inner", vec![inner])
            .name("run", vec![target]);
        let mut reference = refv(
            "self.inner.run",
            EdgeKind::Calls,
            "src/outer.rs",
            Language::Rust,
            6,
        );
        reference.from_node_id = "method:outer-go".to_string();

        let resolved = match_method_call(&reference, &ctx).expect("typed field call");
        assert_eq!(resolved.target_node_id, "method:inner-run");
        assert_eq!(resolved.resolved_by, ResolvedBy::InstanceMethod);
        assert!((resolved.confidence - 0.85).abs() < 1e-9);
    }

    #[test]
    fn arkts_import_only_module_is_sealed_across_files() {
        let candidate = mk(
            "function:hidden",
            NodeKind::Function,
            "hidden",
            "hidden",
            "src/private.ets",
            Language::ArkTs,
        );
        let reference = refv(
            "hidden",
            EdgeKind::Calls,
            "src/consumer.ets",
            Language::ArkTs,
            1,
        );
        let context = Ctx::default().file(
            "src/private.ets",
            "import { fs } from '@ohos.file.fs';\nfunction hidden() { return fs; }\n",
        );

        assert!(
            !is_js_name_target_visible(&candidate, &reference, &context),
            "ArkTS shares the ESM sealed-module boundary"
        );
    }

    #[test]
    fn rust_self_call_uses_the_callers_impl_owner_and_declines_uncertainty() {
        let caller = mk(
            "method:target-run",
            NodeKind::Method,
            "run",
            "Target::run",
            "src/target.rs",
            Language::Rust,
        );
        let target = mk(
            "method:target-reset",
            NodeKind::Method,
            "reset",
            "Target::reset",
            "src/target.rs",
            Language::Rust,
        );
        let decoy = mk(
            "method:decoy-reset",
            NodeKind::Method,
            "reset",
            "Decoy::reset",
            "src/target.rs",
            Language::Rust,
        );
        let unrelated_missing = mk(
            "method:other-missing",
            NodeKind::Method,
            "missing",
            "Other::missing",
            "src/other.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .node_by_id(caller)
            .name("reset", vec![decoy, target])
            .name("missing", vec![unrelated_missing]);
        let mut reference = refv(
            "self.reset",
            EdgeKind::Calls,
            "src/target.rs",
            Language::Rust,
            40,
        );
        reference.from_node_id = "method:target-run".to_string();

        let resolved = match_method_call(&reference, &ctx).expect("owner-qualified method");
        assert_eq!(resolved.target_node_id, "method:target-reset");
        assert_eq!(resolved.resolved_by, ResolvedBy::QualifiedName);
        assert!((resolved.confidence - 0.9).abs() < f64::EPSILON);

        reference.reference_name = "self.missing".to_string();
        assert!(
            match_method_call(&reference, &ctx).is_none(),
            "a method absent from the enclosing type must not bind to another type"
        );

        let duplicate = mk(
            "method:target-reset-duplicate",
            NodeKind::Method,
            "reset",
            "Target::reset",
            "src/target.rs",
            Language::Rust,
        );
        let ambiguous = Ctx::default()
            .node_by_id(mk(
                "method:target-run",
                NodeKind::Method,
                "run",
                "Target::run",
                "src/target.rs",
                Language::Rust,
            ))
            .name(
                "reset",
                vec![
                    mk(
                        "method:target-reset",
                        NodeKind::Method,
                        "reset",
                        "Target::reset",
                        "src/target.rs",
                        Language::Rust,
                    ),
                    duplicate,
                ],
            );
        reference.reference_name = "self.reset".to_string();
        assert!(
            match_method_call(&reference, &ambiguous).is_none(),
            "two owner-qualified candidates must remain unresolved"
        );
    }

    #[test]
    fn rust_self_field_call_does_not_guess_external_or_container_types() {
        for (field_decl, field_name, method_name, type_name) in [
            ("its: std::vec::IntoIter<u8>,", "its", "next", "IntoIter"),
            ("inner: Option<Inner>,", "inner", "take", "Inner"),
            ("items: T,", "items", "run", "T"),
        ] {
            let source = format!("pub struct Outer<T> {{\n    {field_decl}\n}}\n");
            let mut owner = mk(
                "struct:outer",
                NodeKind::Struct,
                "Outer",
                "Outer",
                "src/outer.rs",
                Language::Rust,
            );
            owner.start_line = 1;
            owner.end_line = 3;
            let caller = mk(
                "method:outer-go",
                NodeKind::Method,
                "go",
                "Outer::go",
                "src/outer.rs",
                Language::Rust,
            );
            let decoy_type = mk(
                "struct:decoy",
                NodeKind::Struct,
                type_name,
                type_name,
                "src/decoy.rs",
                Language::Rust,
            );
            let decoy_method = mk(
                "method:decoy",
                NodeKind::Method,
                method_name,
                &format!("{type_name}::{method_name}"),
                "src/decoy.rs",
                Language::Rust,
            );
            let ctx = Ctx::default()
                .file("src/outer.rs", &source)
                .node_by_id(caller)
                .name("Outer", vec![owner])
                .name(type_name, vec![decoy_type])
                .name(method_name, vec![decoy_method]);
            let mut reference = refv(
                &format!("self.{field_name}.{method_name}"),
                EdgeKind::Calls,
                "src/outer.rs",
                Language::Rust,
                6,
            );
            reference.from_node_id = "method:outer-go".to_string();

            assert!(
                match_method_call(&reference, &ctx).is_none(),
                "{field_decl} must stay unresolved"
            );
        }
    }

    #[test]
    fn rust_self_field_call_rejects_ambiguous_project_type() {
        let source = "pub struct Outer {\n    inner: Inner,\n}\n";
        let mut owner = mk(
            "struct:outer",
            NodeKind::Struct,
            "Outer",
            "Outer",
            "src/outer.rs",
            Language::Rust,
        );
        owner.start_line = 1;
        owner.end_line = 3;
        let caller = mk(
            "method:outer-go",
            NodeKind::Method,
            "go",
            "Outer::go",
            "src/outer.rs",
            Language::Rust,
        );
        let first = mk(
            "struct:first",
            NodeKind::Struct,
            "Inner",
            "Inner",
            "src/a.rs",
            Language::Rust,
        );
        let second = mk(
            "struct:second",
            NodeKind::Struct,
            "Inner",
            "Inner",
            "src/b.rs",
            Language::Rust,
        );
        let target = mk(
            "method:inner-run",
            NodeKind::Method,
            "run",
            "Inner::run",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .file("src/outer.rs", source)
            .node_by_id(caller)
            .name("Outer", vec![owner])
            .name("Inner", vec![first, second])
            .name("run", vec![target]);
        let mut reference = refv(
            "self.inner.run",
            EdgeKind::Calls,
            "src/outer.rs",
            Language::Rust,
            6,
        );
        reference.from_node_id = "method:outer-go".to_string();

        assert!(match_method_call(&reference, &ctx).is_none());
    }

    #[test]
    fn object_literal_member_resolves_by_direct_containment() {
        let mut api = mk(
            "constant:api",
            NodeKind::Constant,
            "api",
            "api",
            "src/api.ts",
            Language::TypeScript,
        );
        api.start_line = 1;
        api.end_line = 8;
        let mut direct = mk(
            "function:direct-call",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        direct.start_line = 2;
        direct.end_line = 2;
        let mut get = mk(
            "function:get",
            NodeKind::Function,
            "get",
            "get",
            "src/api.ts",
            Language::TypeScript,
        );
        get.start_line = 3;
        get.end_line = 6;
        let mut nested = mk(
            "function:nested-call",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        nested.start_line = 4;
        nested.end_line = 4;
        let mut outside = mk(
            "function:outside-call",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        outside.start_line = 10;
        outside.end_line = 10;
        let ctx = Ctx::default()
            .name("api", vec![api.clone()])
            .nodes_in_file("src/api.ts", vec![api, direct, get, nested, outside]);
        let reference = refv(
            "api.call",
            EdgeKind::Calls,
            "src/api.ts",
            Language::TypeScript,
            12,
        );

        let resolved = match_method_call(&reference, &ctx).expect("literal member");
        assert_eq!(resolved.target_node_id, "function:direct-call");
        assert_eq!(resolved.resolved_by, ResolvedBy::InstanceMethod);
        assert!((resolved.confidence - 0.85).abs() < 1e-9);
    }

    #[test]
    fn object_literal_member_rejects_nested_outside_and_ambiguous_candidates() {
        let mut api = mk(
            "constant:api",
            NodeKind::Constant,
            "api",
            "api",
            "src/api.ts",
            Language::TypeScript,
        );
        api.start_line = 1;
        api.end_line = 8;
        let mut get = mk(
            "function:get",
            NodeKind::Function,
            "get",
            "get",
            "src/api.ts",
            Language::TypeScript,
        );
        get.start_line = 2;
        get.end_line = 5;
        let mut nested = mk(
            "function:nested-call",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        nested.start_line = 3;
        nested.end_line = 3;
        let mut outside = mk(
            "function:outside-call",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        outside.start_line = 10;
        outside.end_line = 10;
        let nested_ctx = Ctx::default()
            .name("api", vec![api.clone()])
            .nodes_in_file("src/api.ts", vec![api.clone(), get, nested, outside]);
        let reference = refv(
            "api.call",
            EdgeKind::Calls,
            "src/api.ts",
            Language::TypeScript,
            12,
        );
        assert!(match_method_call(&reference, &nested_ctx).is_none());

        let mut first = mk(
            "function:first",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        first.start_line = 2;
        first.end_line = 2;
        let mut second = mk(
            "function:second",
            NodeKind::Function,
            "call",
            "call",
            "src/api.ts",
            Language::TypeScript,
        );
        second.start_line = 6;
        second.end_line = 6;
        let ambiguous_ctx = Ctx::default()
            .name("api", vec![api.clone()])
            .nodes_in_file("src/api.ts", vec![api, first, second]);
        assert!(match_method_call(&reference, &ambiguous_ctx).is_none());
    }

    #[test]
    fn method_call_strategy1_direct_class_match() {
        // `Widget.render` — Widget is a class in the graph; render is its method.
        let class = mk(
            "class:w",
            NodeKind::Class,
            "Widget",
            "Widget",
            "src/w.ts",
            Language::TypeScript,
        );
        let method = mk(
            "method:r",
            NodeKind::Method,
            "render",
            "Widget::render",
            "src/w.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default()
            .name("Widget", vec![class])
            .nodes_in_file("src/w.ts", vec![method]);
        let r = refv(
            "Widget.render",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let res = match_method_call(&r, &ctx).expect("strategy1");
        assert_eq!(res.target_node_id, "method:r");
        assert_eq!(res.resolved_by, ResolvedBy::QualifiedName);
        assert!((res.confidence - 0.85).abs() < 1e-9);
    }

    #[test]
    fn method_call_strategy2_capitalized_receiver() {
        // `widget.render` — lowercase instance var, capitalized class Widget.
        let class = mk(
            "class:w",
            NodeKind::Class,
            "Widget",
            "Widget",
            "src/w.ts",
            Language::TypeScript,
        );
        let method = mk(
            "method:r",
            NodeKind::Method,
            "render",
            "Widget::render",
            "src/w.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default()
            .name("widget", vec![]) // no direct class for the lowercase receiver
            .name("Widget", vec![class])
            .nodes_in_file("src/w.ts", vec![method]);
        let r = refv(
            "widget.render",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let res = match_method_call(&r, &ctx).expect("strategy2");
        assert_eq!(res.target_node_id, "method:r");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!((res.confidence - 0.8).abs() < 1e-9);
    }

    #[test]
    fn method_call_strategy3_single_method_by_name() {
        // No class match; exactly one same-language method named `render`. The
        // receiver is `thing`, which shares a word with `Thing::render` — a
        // receiver naming nothing about the candidate is refused instead, which
        // `method_call_strategy3_single_candidate_refuses_unrelated_receiver`
        // covers.
        let method = mk(
            "method:r",
            NodeKind::Method,
            "render",
            "Thing::render",
            "src/w.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("render", vec![method]);
        let r = refv(
            "thing.render",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let res = match_method_call(&r, &ctx).expect("strategy3 single");
        assert_eq!(res.target_node_id, "method:r");
        assert!((res.confidence - 0.7).abs() < 1e-9);
    }

    #[test]
    fn method_call_strategy3_single_candidate_refuses_unrelated_receiver() {
        // The unit-level twin of the field report: `out.push(...)` is
        // `Array.push`, and a lone project `DialectGate::push` is not evidence
        // that `out` is a `DialectGate`. Refuse rather than guess.
        let method = mk(
            "method:push",
            NodeKind::Method,
            "push",
            "DialectGate::push",
            "src/streaming/dialect-gate.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("push", vec![method]);
        let r = refv(
            "out.push",
            EdgeKind::Calls,
            "src/tool-call-parser.ts",
            Language::TypeScript,
            6,
        );
        assert!(
            match_method_call(&r, &ctx).is_none(),
            "a receiver sharing no word with the candidate's owner is not evidence"
        );
    }

    #[test]
    fn receiver_shares_word_drops_single_char_words() {
        // `split_camel_case` drops single-character words, so a one-letter
        // receiver can never overlap anything. Pinned because two fixture
        // retargets (`real`, `logger`) depend on it, and a future reader
        // "simplifying" a receiver back to one letter would silently delete
        // their coverage.
        assert!(!receiver_shares_word("r", "R::x"));
        assert!(!receiver_shares_word("r", "Real::poke"));
        assert!(receiver_shares_word("real", "Real::poke"));
        assert_eq!(receiver_word_overlap("r", "R::x"), 0);
    }

    #[test]
    fn method_call_strategy3_receiver_overlap_scoring() {
        // Multiple `save` methods; receiver `UserRepository` overlaps
        // `UserRepository::save` on >=2 words => picked at 0.65.
        let good = mk(
            "method:good",
            NodeKind::Method,
            "save",
            "UserRepository::save",
            "src/u.ts",
            Language::TypeScript,
        );
        let bad = mk(
            "method:bad",
            NodeKind::Method,
            "save",
            "OrderService::save",
            "src/o.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("save", vec![good, bad]);
        let r = refv(
            "userRepository.save",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let res = match_method_call(&r, &ctx).expect("overlap scoring");
        assert_eq!(res.target_node_id, "method:good");
        assert!((res.confidence - 0.65).abs() < 1e-9);
    }

    #[test]
    fn method_call_strategy3_no_overlap_declines() {
        // Multiple methods, receiver overlaps <2 words => declines.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "go",
            "Alpha::go",
            "src/a.ts",
            Language::TypeScript,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "go",
            "Beta::go",
            "src/b.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("go", vec![a, b]);
        let r = refv(
            "zeta.go",
            EdgeKind::Calls,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_method_call(&r, &ctx).is_none());
    }

    // ================= match_fuzzy ============================================

    #[test]
    fn fuzzy_single_same_language() {
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().lower("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_fuzzy(&r, &ctx).expect("fuzzy single");
        assert_eq!(res.resolved_by, ResolvedBy::Fuzzy);
        assert!((res.confidence - 0.5).abs() < 1e-9);
    }

    #[test]
    fn fuzzy_single_cross_language_lower_confidence() {
        // Only a callable in another language family => confidence 0.3.
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/A.java",
            Language::Java,
        );
        let ctx = Ctx::default().lower("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_fuzzy(&r, &ctx).expect("fuzzy cross");
        assert!((res.confidence - 0.3).abs() < 1e-9);
    }

    /// #3052: fuzzy matching judges its one candidate by family too: a
    /// `.jsx` callable for a `.ts` call is no cross-language guess.
    #[test]
    fn c14_fuzzy_judges_its_candidate_by_family() {
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/a.jsx",
            Language::Jsx,
        );
        let ctx = Ctx::default().lower("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_fuzzy(&r, &ctx).expect("fuzzy family");
        assert!((res.confidence - 0.5).abs() < 1e-9, "{}", res.confidence);
    }

    #[test]
    fn fuzzy_filters_non_callable_kinds() {
        // A single Variable candidate is not callable => declines.
        let n = mk(
            "variable:x",
            NodeKind::Variable,
            "Run",
            "Run",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().lower("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        assert!(match_fuzzy(&r, &ctx).is_none());
    }

    #[test]
    fn fuzzy_multiple_candidates_declines() {
        let a = mk(
            "function:a",
            NodeKind::Function,
            "Run",
            "Run",
            "src/a.ts",
            Language::TypeScript,
        );
        let b = mk(
            "function:b",
            NodeKind::Function,
            "Run",
            "Run",
            "src/b.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().lower("run", vec![a, b]);
        let r = refv("run", EdgeKind::Calls, "src/c.ts", Language::TypeScript, 1);
        assert!(match_fuzzy(&r, &ctx).is_none());
    }

    // ================= find_best_match scoring ================================

    #[test]
    fn best_match_scoring_favors_calls_kind_and_export() {
        // Two same-file candidates: a Function (calls kind +25, exported +10)
        // should outrank a Variable of the same name.
        let func = {
            let mut n = mk(
                "function:f",
                NodeKind::Function,
                "x",
                "x",
                "src/a.ts",
                Language::TypeScript,
            );
            n.is_exported = true;
            n.start_line = 10;
            n
        };
        let var = mk(
            "variable:v",
            NodeKind::Variable,
            "x",
            "x",
            "src/a.ts",
            Language::TypeScript,
        );
        let r = refv("x", EdgeKind::Calls, "src/a.ts", Language::TypeScript, 10);
        let pool = [var, func];
        let best = find_best_match(&r, &pool).expect("best");
        assert_eq!(best.id, "function:f");
    }

    #[test]
    fn best_match_instantiates_prefers_class() {
        let class = mk(
            "class:c",
            NodeKind::Class,
            "T",
            "T",
            "far/a.ts",
            Language::TypeScript,
        );
        let func = mk(
            "function:f",
            NodeKind::Function,
            "T",
            "T",
            "far/b.ts",
            Language::TypeScript,
        );
        let r = refv(
            "T",
            EdgeKind::Instantiates,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let pool = [func, class];
        let best = find_best_match(&r, &pool).expect("best");
        assert_eq!(best.id, "class:c");
    }

    #[test]
    fn best_match_decorates_prefers_function_over_class() {
        let func = mk(
            "function:f",
            NodeKind::Function,
            "D",
            "D",
            "far/a.ts",
            Language::TypeScript,
        );
        let class = mk(
            "class:c",
            NodeKind::Class,
            "D",
            "D",
            "far/b.ts",
            Language::TypeScript,
        );
        let r = refv(
            "D",
            EdgeKind::Decorates,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        let pool = [class, func];
        let best = find_best_match(&r, &pool).expect("best");
        assert_eq!(best.id, "function:f");
    }

    #[test]
    fn best_match_penalizes_cross_language() {
        // Same name; the same-language candidate must win over a cross-language one.
        let same = mk(
            "function:s",
            NodeKind::Function,
            "x",
            "x",
            "far/a.ts",
            Language::TypeScript,
        );
        let cross = mk(
            "function:c",
            NodeKind::Function,
            "x",
            "x",
            "far/b.java",
            Language::Java,
        );
        let r = refv("x", EdgeKind::Calls, "src/a.ts", Language::TypeScript, 1);
        let pool = [cross, same];
        let best = find_best_match(&r, &pool).expect("best");
        assert_eq!(best.id, "function:s");
    }

    /// #3052: C, C++ and Objective-C rank as one language. An Objective-C
    /// call reaches the nearer of two C definitions, which both scored as
    /// cross-language and declined before; a C++ call the C definition a
    /// folder nearer than the C++ one, the very language only breaking a
    /// tie: between a C and an Objective-C definition equally near, a C
    /// call takes C's.
    #[test]
    fn c14_c_cpp_and_objc_rank_as_one_language() {
        let function = |id: &str, name: &str, path: &str, language: Language| {
            mk(id, NodeKind::Function, name, name, path, language)
        };
        let pool = [
            function(
                "function:win",
                "setTls",
                "native/win/win32_thread.c",
                Language::C,
            ),
            function(
                "function:posix",
                "setTls",
                "native/app/posix_thread.c",
                Language::C,
            ),
        ];
        let objc = refv(
            "setTls",
            EdgeKind::Calls,
            "native/app/window.m",
            Language::ObjC,
            4,
        );
        assert_eq!(
            find_best_match(&objc, &pool).map(|best| best.id.as_str()),
            Some("function:posix")
        );
        let ctx = Ctx::default().name("setTls", pool.to_vec());
        assert_match(match_by_exact_name(&objc, &ctx), "function:posix", 0.7);

        let pool = [
            function(
                "function:cpp",
                "getTime",
                "native/lib/clock.cpp",
                Language::Cpp,
            ),
            function("function:c", "getTime", "native/app/clock.c", Language::C),
        ];
        let cpp = refv(
            "getTime",
            EdgeKind::Calls,
            "native/app/main.cpp",
            Language::Cpp,
            2,
        );
        assert_eq!(
            find_best_match(&cpp, &pool).map(|best| best.id.as_str()),
            Some("function:c")
        );

        let pool = [
            function(
                "function:objc",
                "inputError",
                "native/app/a.m",
                Language::ObjC,
            ),
            function("function:c", "inputError", "native/app/b.c", Language::C),
        ];
        let plain = refv(
            "inputError",
            EdgeKind::Calls,
            "native/app/main.c",
            Language::C,
            2,
        );
        assert_eq!(
            find_best_match(&plain, &pool).map(|best| best.id.as_str()),
            Some("function:c")
        );
    }

    /// #3052: the ranking group is C, C++ and Objective-C alone. Swift, of
    /// their family, stays a cross-language candidate for an Objective-C
    /// call, and TypeScript and TSX rank as their own languages: a `.ts`
    /// call takes the `.ts` definition over a nearer `.tsx` one.
    #[test]
    fn c14_only_c_cpp_and_objc_rank_as_one_language() {
        let swift = mk(
            "function:swift",
            NodeKind::Function,
            "tally",
            "tally",
            "native/app/Tally.swift",
            Language::Swift,
        );
        let c = mk(
            "function:c",
            NodeKind::Function,
            "tally",
            "tally",
            "native/lib/tally.c",
            Language::C,
        );
        let objc = refv(
            "tally",
            EdgeKind::Calls,
            "native/app/window.m",
            Language::ObjC,
            4,
        );
        let pool = [swift, c];
        assert_eq!(
            find_best_match(&objc, &pool).map(|best| best.id.as_str()),
            Some("function:c")
        );

        let tsx = mk(
            "method:App::scheduleCapture",
            NodeKind::Method,
            "scheduleCapture",
            "App::scheduleCapture",
            "web/components/App.tsx",
            Language::Tsx,
        );
        let ts = mk(
            "method:Store::scheduleCapture",
            NodeKind::Method,
            "scheduleCapture",
            "Store::scheduleCapture",
            "web/store/store.ts",
            Language::TypeScript,
        );
        let r = refv(
            "scheduleCapture",
            EdgeKind::Calls,
            "web/components/App.clipboard.ts",
            Language::TypeScript,
            4,
        );
        let pool = [tsx, ts];
        assert_eq!(
            find_best_match(&r, &pool).map(|best| best.id.as_str()),
            Some("method:Store::scheduleCapture")
        );
    }

    // ================= match_scoped_call_chain ================================

    #[test]
    fn scoped_call_chain_resolves_via_return_type() {
        // Rust `Foo::bar().baz` — bar() returns Foo; baz resolves on Foo.
        let factory = {
            let mut n = mk(
                "method:bar",
                NodeKind::Method,
                "bar",
                "Foo::bar",
                "src/a.rs",
                Language::Rust,
            );
            n.return_type = Some("Foo".to_string());
            n
        };
        let baz = mk(
            "method:baz",
            NodeKind::Method,
            "baz",
            "Foo::baz",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .name("bar", vec![factory])
            .name("baz", vec![baz]);
        let r = refv(
            "Foo::bar().baz",
            EdgeKind::Calls,
            "src/b.rs",
            Language::Rust,
            1,
        );
        let res = match_scoped_call_chain(&r, &ctx).expect("scoped chain");
        assert_eq!(res.target_node_id, "method:baz");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
    }

    #[test]
    fn scoped_call_chain_self_return_uses_factory_class() {
        // Return type "self" resolves the method on the factory class itself.
        let factory = {
            let mut n = mk(
                "method:bar",
                NodeKind::Method,
                "bar",
                "Foo::bar",
                "src/a.rs",
                Language::Rust,
            );
            n.return_type = Some("self".to_string());
            n
        };
        let baz = mk(
            "method:baz",
            NodeKind::Method,
            "baz",
            "Foo::baz",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .name("bar", vec![factory])
            .name("baz", vec![baz]);
        let r = refv(
            "Foo::bar().baz",
            EdgeKind::Calls,
            "src/b.rs",
            Language::Rust,
            1,
        );
        let res = match_scoped_call_chain(&r, &ctx).expect("self chain");
        assert_eq!(res.target_node_id, "method:baz");
    }

    #[test]
    fn scoped_call_chain_requires_colon_scope() {
        // Inner without `::` declines.
        let ctx = Ctx::default();
        let r = refv("foo().baz", EdgeKind::Calls, "src/b.rs", Language::Rust, 1);
        assert!(match_scoped_call_chain(&r, &ctx).is_none());
    }

    #[test]
    fn scoped_call_chain_bad_shape_declines() {
        let ctx = Ctx::default();
        let r = refv("Foo::bar", EdgeKind::Calls, "src/b.rs", Language::Rust, 1);
        assert!(match_scoped_call_chain(&r, &ctx).is_none());
    }

    // ================= match_dotted_call_chain ================================

    #[test]
    fn dotted_chain_go_bare_factory_via_return_type() {
        // Go `NewFoo().Bar` — NewFoo returns Foo; Bar resolves on Foo.
        let newfoo = {
            let mut n = mk(
                "function:nf",
                NodeKind::Function,
                "NewFoo",
                "NewFoo",
                "a.go",
                Language::Go,
            );
            n.return_type = Some("Foo".to_string());
            n
        };
        let bar = mk(
            "method:bar",
            NodeKind::Method,
            "Bar",
            "Foo::Bar",
            "a.go",
            Language::Go,
        );
        let ctx = Ctx::default()
            .name("NewFoo", vec![newfoo])
            .name("Bar", vec![bar]);
        let r = refv("NewFoo().Bar", EdgeKind::Calls, "b.go", Language::Go, 1);
        let res = match_dotted_call_chain(&r, &ctx).expect("go bare chain");
        assert_eq!(res.target_node_id, "method:bar");
    }

    #[test]
    fn dotted_chain_go_bare_fallback_to_exact_name() {
        // Go bare factory with no return type falls back to exact-name on method.
        let target = mk(
            "function:worker",
            NodeKind::Function,
            "Bar",
            "Bar",
            "a.go",
            Language::Go,
        );
        let ctx = Ctx::default()
            .name("NewFoo", vec![]) // no return-type node
            .name("Bar", vec![target]);
        let r = refv("NewFoo().Bar", EdgeKind::Calls, "b.go", Language::Go, 1);
        let res = match_dotted_call_chain(&r, &ctx).expect("go fallback");
        assert_eq!(res.target_node_id, "function:worker");
    }

    #[test]
    fn dotted_chain_construct_via_bare_call_kotlin() {
        // Kotlin `Foo().bar` — capitalized bare constructor receiver.
        let bar = mk(
            "method:bar",
            NodeKind::Method,
            "bar",
            "Foo::bar",
            "a.kt",
            Language::Kotlin,
        );
        let ctx = Ctx::default().name("bar", vec![bar]);
        let r = refv("Foo().bar", EdgeKind::Calls, "b.kt", Language::Kotlin, 1);
        let res = match_dotted_call_chain(&r, &ctx).expect("kotlin construct");
        assert_eq!(res.target_node_id, "method:bar");
    }

    #[test]
    fn dotted_chain_construct_via_bare_lowercase_declines() {
        // Kotlin lowercase bare receiver is not a constructor => declines.
        let ctx = Ctx::default();
        let r = refv("foo().bar", EdgeKind::Calls, "b.kt", Language::Kotlin, 1);
        assert!(match_dotted_call_chain(&r, &ctx).is_none());
    }

    #[test]
    fn dotted_chain_non_go_bare_non_construct_declines() {
        // Java bare `foo().bar` — not Go, not a construct-via-bare language.
        let ctx = Ctx::default();
        let r = refv("foo().bar", EdgeKind::Calls, "b.java", Language::Java, 1);
        assert!(match_dotted_call_chain(&r, &ctx).is_none());
    }

    #[test]
    fn dotted_chain_factory_fluent_receiver() {
        // `Builder.make().build` — make returns Widget; build resolves on Widget.
        let make = {
            let mut n = mk(
                "method:make",
                NodeKind::Method,
                "make",
                "Builder::make",
                "a.java",
                Language::Java,
            );
            n.return_type = Some("Widget".to_string());
            n
        };
        let build = mk(
            "method:build",
            NodeKind::Method,
            "build",
            "Widget::build",
            "a.java",
            Language::Java,
        );
        let ctx = Ctx::default()
            .name("make", vec![make])
            .name("build", vec![build]);
        let r = refv(
            "Builder.make().build",
            EdgeKind::Calls,
            "b.java",
            Language::Java,
            1,
        );
        let res = match_dotted_call_chain(&r, &ctx).expect("fluent chain");
        assert_eq!(res.target_node_id, "method:build");
    }

    #[test]
    fn dotted_chain_bad_shape_declines() {
        let ctx = Ctx::default();
        let r = refv("noshape", EdgeKind::Calls, "b.java", Language::Java, 1);
        assert!(match_dotted_call_chain(&r, &ctx).is_none());
    }

    #[test]
    fn constructs_via_bare_call_languages() {
        assert!(constructs_via_bare_call(Language::Kotlin));
        assert!(constructs_via_bare_call(Language::Swift));
        assert!(constructs_via_bare_call(Language::Scala));
        assert!(constructs_via_bare_call(Language::Dart));
        assert!(!constructs_via_bare_call(Language::Java));
        assert!(!constructs_via_bare_call(Language::Go));
    }

    // ================= resolve_method_on_type =================================

    #[test]
    fn method_on_type_walks_supertype_for_conformance() {
        // ping is on Base, not Sub; resolve_method_on_type walks Sub -> Base.
        let ping = mk(
            "method:ping",
            NodeKind::Method,
            "ping",
            "Base::ping",
            "Base.java",
            Language::Java,
        );
        let ctx =
            Ctx::default()
                .name("ping", vec![ping])
                .supertype("Sub", Language::Java, vec!["Base"]);
        let r = refv("x", EdgeKind::Calls, "Sub.java", Language::Java, 1);
        let res = resolve_method_on_type(
            "Sub",
            "ping",
            &r,
            &ctx,
            0.85,
            ResolvedBy::InstanceMethod,
            None,
            0,
        )
        .expect("supertype walk");
        assert_eq!(res.target_node_id, "method:ping");
    }

    #[test]
    fn method_on_type_no_method_no_supertype_declines() {
        let ctx = Ctx::default().name("ping", vec![]);
        let r = refv("x", EdgeKind::Calls, "Sub.java", Language::Java, 1);
        assert!(
            resolve_method_on_type(
                "Sub",
                "ping",
                &r,
                &ctx,
                0.85,
                ResolvedBy::InstanceMethod,
                None,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn method_on_type_preferred_fqn_disambiguates() {
        // Two Foo::bar methods; preferred_fqn "pkg.Foo" picks the one in that path.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "bar",
            "Foo::bar",
            "src/pkg/Foo.java",
            Language::Java,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "bar",
            "Foo::bar",
            "src/other/Foo.java",
            Language::Java,
        );
        let ctx = Ctx::default().name("bar", vec![a, b]);
        let r = refv("x", EdgeKind::Calls, "src/x.java", Language::Java, 1);
        let res = resolve_method_on_type(
            "Foo",
            "bar",
            &r,
            &ctx,
            0.9,
            ResolvedBy::InstanceMethod,
            Some("pkg.Foo"),
            0,
        )
        .expect("fqn disambiguation");
        assert_eq!(res.target_node_id, "method:a");
    }

    /// A TS call on a type its own file declares walks the declaration's
    /// `extends` edges whether or not the caller names the file declaring
    /// the class (`preferred_fqn`, which a typed local may pass): only a
    /// call through a value another module exports stops the walk, and it
    /// says so itself rather than through the file it passes.
    #[test]
    fn method_on_type_walks_a_ts_type_s_edges_whatever_file_the_caller_names() {
        let widget = Node {
            start_line: 2,
            end_line: 2,
            ..mk(
                "class:widget",
                NodeKind::Class,
                "Widget",
                "Widget",
                "src/c.ts",
                Language::TypeScript,
            )
        };
        let zeta = Node {
            start_line: 1,
            end_line: 5,
            ..mk(
                "class:zeta",
                NodeKind::Class,
                "Zeta",
                "Zeta",
                "src/zeta.ts",
                Language::TypeScript,
            )
        };
        let render = Node {
            start_line: 2,
            end_line: 4,
            ..mk(
                "method:render",
                NodeKind::Method,
                "render",
                "Zeta::render",
                "src/zeta.ts",
                Language::TypeScript,
            )
        };
        let ctx = Ctx::default()
            .name("render", vec![render])
            .name("Widget", vec![widget])
            .supertype_nodes("class:widget", vec![zeta]);
        let r = refv(
            "w.render",
            EdgeKind::Calls,
            "src/c.ts",
            Language::TypeScript,
            4,
        );
        for preferred in [None, Some("src/c.ts")] {
            let res = resolve_method_on_type(
                "Widget",
                "render",
                &r,
                &ctx,
                0.85,
                ResolvedBy::InstanceMethod,
                preferred,
                0,
            );
            assert_eq!(
                res.map(|res| res.target_node_id).as_deref(),
                Some("method:render"),
                "preferred_fqn {preferred:?}"
            );
        }
    }

    // ================= match_function_ref =====================================

    #[test]
    fn function_ref_this_member_declines() {
        let ctx = Ctx::default();
        let r = refv(
            "this.handler",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    #[test]
    fn function_ref_bare_function_same_file() {
        let n = mk(
            "function:h",
            NodeKind::Function,
            "onBlur",
            "onBlur",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("onBlur", vec![n]);
        let r = refv(
            "onBlur",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            5,
        );
        let res = match_function_ref(&r, &ctx).expect("bare fn ref");
        assert_eq!(res.target_node_id, "function:h");
        assert_eq!(res.resolved_by, ResolvedBy::FunctionRef);
        assert!((res.confidence - 0.95).abs() < 1e-9);
    }

    #[test]
    fn function_ref_cross_file_unique() {
        // Not in the same file but the only candidate => confidence 0.8.
        let n = mk(
            "function:h",
            NodeKind::Function,
            "onBlur",
            "onBlur",
            "src/other.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("onBlur", vec![n]);
        let r = refv(
            "onBlur",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            5,
        );
        let res = match_function_ref(&r, &ctx).expect("cross-file unique");
        assert!((res.confidence - 0.8).abs() < 1e-9);
    }

    #[test]
    fn function_ref_bare_fn_only_excludes_methods_in_ts() {
        // In TS a bare id can only be a Function value, so a Method candidate is
        // filtered out => declines.
        let m = mk(
            "method:m",
            NodeKind::Method,
            "handler",
            "Foo::handler",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("handler", vec![m]);
        let r = refv(
            "handler",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    /// W7-24a1: ArkTS is one of the languages whose bare identifier can only
    /// be a function value (upstream `matchFunctionRef`'s `bareFnOnly`,
    /// `name-matcher.ts`, `b635dd46` 1054-1058).
    #[test]
    fn w724a1_function_ref_bare_fn_only_excludes_methods_in_arkts() {
        let m = mk(
            "method:m",
            NodeKind::Method,
            "handler",
            "Page::handler",
            "pages/Page.ets",
            Language::ArkTs,
        );
        let ctx = Ctx::default().name("handler", vec![m]);
        let r = refv(
            "handler",
            EdgeKind::References,
            "pages/Page.ets",
            Language::ArkTs,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    /// W7-24a1: an ArkTS local's `= new T()` and `: T` type its receiver, as
    /// TypeScript's do (upstream `localReceiverTypePatterns`, `case
    /// 'arkts'`, `b635dd46` 9757-9765).
    #[test]
    fn w724a1_infer_local_receiver_type_reads_arkts() {
        let source =
            "function f() {\n  const repo = new CartRepository();\n  repo.addToCart();\n}\n";
        let mut fn_node = mk(
            "function:s",
            NodeKind::Function,
            "f",
            "f",
            "a.ets",
            Language::ArkTs,
        );
        fn_node.start_line = 1;
        fn_node.end_line = 4;
        let ctx = Ctx::default()
            .file("a.ets", source)
            .nodes_in_file("a.ets", vec![fn_node]);
        let r = refv(
            "repo.addToCart",
            EdgeKind::Calls,
            "a.ets",
            Language::ArkTs,
            3,
        );
        assert_eq!(
            infer_local_receiver_type("repo", &r, &ctx).as_deref(),
            Some("CartRepository")
        );
        assert!(has_receiver_patterns(Language::ArkTs));
    }

    #[test]
    fn function_ref_bare_class_target_matrix() {
        let cases = [
            (Language::TypeScript, NodeKind::Class, false),
            (Language::Tsx, NodeKind::Class, false),
            (Language::JavaScript, NodeKind::Class, false),
            (Language::Jsx, NodeKind::Class, false),
            (Language::Cpp, NodeKind::Class, false),
            (Language::Php, NodeKind::Class, false),
            (Language::Python, NodeKind::Method, false),
            (Language::Python, NodeKind::Class, true),
        ];

        for (language, kind, should_resolve) in cases {
            let target = mk(
                "target:id",
                kind,
                "Target",
                "Target",
                "src/target",
                language,
            );
            let ctx = Ctx::default().name("Target", vec![target]);
            let r = refv("Target", EdgeKind::References, "src/consumer", language, 1);
            let resolved = match_function_ref(&r, &ctx);

            if should_resolve {
                let resolved = resolved.unwrap_or_else(|| {
                    panic!("{language:?} {kind:?} must be a function-ref target")
                });
                assert_eq!(resolved.target_node_id, "target:id");
                assert_eq!(resolved.resolved_by, ResolvedBy::FunctionRef);
            } else {
                assert!(
                    resolved.is_none(),
                    "{language:?} {kind:?} must not be a function-ref target"
                );
            }
        }
    }

    #[test]
    fn function_ref_qualified_member_pointer_unique() {
        // C++ `&Widget::on_click` — resolve the member on that scope.
        let m = mk(
            "method:oc",
            NodeKind::Method,
            "on_click",
            "Widget::on_click",
            "src/a.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("on_click", vec![m]);
        let r = refv(
            "Widget::on_click",
            EdgeKind::References,
            "src/a.cpp",
            Language::Cpp,
            1,
        );
        let res = match_function_ref(&r, &ctx).expect("member pointer");
        assert_eq!(res.target_node_id, "method:oc");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn function_ref_qualified_member_pointer_ambiguous_cross_file_declines() {
        // Two matches, neither in the ref's file => ambiguous, declines.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "on_click",
            "Widget::on_click",
            "src/one.cpp",
            Language::Cpp,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "on_click",
            "Widget::on_click",
            "src/two.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("on_click", vec![a, b]);
        let r = refv(
            "Widget::on_click",
            EdgeKind::References,
            "src/three.cpp",
            Language::Cpp,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    #[test]
    fn function_ref_qualified_member_pointer_no_match_declines() {
        let ctx = Ctx::default().name("on_click", vec![]);
        let r = refv(
            "Widget::on_click",
            EdgeKind::References,
            "src/a.cpp",
            Language::Cpp,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    #[test]
    fn function_ref_no_candidates_declines() {
        let ctx = Ctx::default();
        let r = refv(
            "nowhere",
            EdgeKind::References,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    #[test]
    fn function_ref_swift_implicit_self_keeps_enclosing_method() {
        // Swift: bare id names a method only on the enclosing type. The caller's
        // qualified_name gives the class prefix; a method on the same class stays.
        let caller = mk(
            "method:caller",
            NodeKind::Method,
            "run",
            "MyView::run",
            "src/v.swift",
            Language::Swift,
        );
        let same_class = mk(
            "method:h",
            NodeKind::Method,
            "helper",
            "MyView::helper",
            "src/v.swift",
            Language::Swift,
        );
        let ctx = Ctx::default()
            .name("helper", vec![same_class])
            .node_by_id(caller);
        let mut r = refv(
            "helper",
            EdgeKind::References,
            "src/v.swift",
            Language::Swift,
            5,
        );
        r.from_node_id = "method:caller".to_string();
        let res = match_function_ref(&r, &ctx).expect("swift self method");
        assert_eq!(res.target_node_id, "method:h");
    }

    #[test]
    fn function_ref_swift_implicit_self_drops_foreign_class_method() {
        // A same-named method on a DIFFERENT class is a parameter collision => drop.
        let caller = mk(
            "method:caller",
            NodeKind::Method,
            "run",
            "MyView::run",
            "src/v.swift",
            Language::Swift,
        );
        let foreign = mk(
            "method:f",
            NodeKind::Method,
            "helper",
            "OtherView::helper",
            "src/o.swift",
            Language::Swift,
        );
        let ctx = Ctx::default()
            .name("helper", vec![foreign])
            .node_by_id(caller);
        let mut r = refv(
            "helper",
            EdgeKind::References,
            "src/v.swift",
            Language::Swift,
            5,
        );
        r.from_node_id = "method:caller".to_string();
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    // ================= match_reference orchestrator ===========================

    #[test]
    fn match_reference_dispatches_file_path_first() {
        let f = mk(
            "file:1",
            NodeKind::File,
            "b.ts",
            "a/b.ts",
            "a/b.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("b.ts", vec![f]);
        let r = refv(
            "a/b.ts",
            EdgeKind::References,
            "src/x.ts",
            Language::TypeScript,
            1,
        );
        let res = match_reference(&r, &ctx).expect("file path via orchestrator");
        assert_eq!(res.resolved_by, ResolvedBy::FilePath);
    }

    #[test]
    fn match_reference_falls_through_to_exact_name() {
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_reference(&r, &ctx).expect("exact via orchestrator");
        assert_eq!(res.resolved_by, ResolvedBy::ExactMatch);
    }

    #[test]
    fn match_reference_falls_through_to_fuzzy() {
        // Nothing exact; a single fuzzy (lower-name) callable resolves last.
        let n = mk(
            "function:x",
            NodeKind::Function,
            "run",
            "run",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().lower("run", vec![n]);
        let r = refv("run", EdgeKind::Calls, "src/b.ts", Language::TypeScript, 1);
        let res = match_reference(&r, &ctx).expect("fuzzy via orchestrator");
        assert_eq!(res.resolved_by, ResolvedBy::Fuzzy);
    }

    #[test]
    fn match_reference_returns_none_when_nothing_matches() {
        let ctx = Ctx::default();
        let r = refv(
            "ghost",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            1,
        );
        assert!(match_reference(&r, &ctx).is_none());
    }

    #[test]
    fn erlang_local_reference_prefers_same_file_and_never_sibling_arity() {
        let local = mk(
            "function:local",
            NodeKind::Function,
            "header",
            "deleg::header/3",
            "src/deleg.erl",
            Language::Erlang,
        );
        let other = mk(
            "function:other",
            NodeKind::Function,
            "header",
            "other::header/3",
            "src/other.erl",
            Language::Erlang,
        );
        let sibling = mk(
            "function:sibling",
            NodeKind::Function,
            "header",
            "deleg::header/2",
            "src/deleg.erl",
            Language::Erlang,
        );
        let ctx = Ctx::default().name("header", vec![other, sibling, local]);
        let hit = refv(
            "header/3",
            EdgeKind::Calls,
            "src/deleg.erl",
            Language::Erlang,
            10,
        );
        assert_eq!(
            match_reference(&hit, &ctx)
                .expect("same-file exact arity")
                .target_node_id,
            "function:local"
        );
        let miss = refv(
            "header/4",
            EdgeKind::Calls,
            "src/deleg.erl",
            Language::Erlang,
            10,
        );
        assert!(match_reference(&miss, &ctx).is_none());
    }

    // ================= C++ receiver inference =================================

    #[test]
    fn cpp_receiver_inference_from_declarator() {
        // `Foo f;\n f.v()` — infer f's type Foo from the declarator, resolve v on Foo.
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/main.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file(
                "src/main.cpp",
                "struct Foo { int v(); };\nint run() { Foo f; return f.v(); }\n",
            )
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/main.cpp", Language::Cpp, 2);
        let res = match_method_call(&r, &ctx).expect("cpp receiver");
        assert_eq!(res.target_node_id, "method:v");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
    }

    #[test]
    fn cpp_explicit_operator_call_resolves_via_receiver_type() {
        // `const V& a; a.operator+(b)` reaches the resolver as `a.operator+`
        // (#1268). `Aaa` declares the SAME operator and sorts first, so only
        // receiver-type inference can pick `V`.
        let v_op = mk(
            "method:v_plus",
            NodeKind::Method,
            "operator+",
            "V::operator+",
            "src/optest.cpp",
            Language::Cpp,
        );
        let decoy = mk(
            "method:aaa_plus",
            NodeKind::Method,
            "operator+",
            "Aaa::operator+",
            "src/optest.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file(
                "src/optest.cpp",
                "struct Aaa { Aaa operator+(const Aaa& o) const; };\nstruct V { V operator+(const V& o) const; };\nV add(const V& a, const V& b) { return a.operator+(b); }\n",
            )
            .name("operator+", vec![decoy, v_op]);
        let r = refv(
            "a.operator+",
            EdgeKind::Calls,
            "src/optest.cpp",
            Language::Cpp,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("explicit operator call resolves");
        assert_eq!(
            res.target_node_id, "method:v_plus",
            "receiver type V must win over the same-named Aaa::operator+"
        );
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
    }

    #[test]
    fn cpp_operator_dot_shape_is_a_method_call_shape() {
        assert_eq!(
            parse_method_call("a.operator+", Language::Cpp),
            Some(("a".to_string(), "operator+".to_string()))
        );
        assert_eq!(
            parse_method_call("it.operator[]", Language::Cpp),
            Some(("it".to_string(), "operator[]".to_string()))
        );
        // Word-shaped names keep the plain dotted pattern.
        assert_eq!(
            parse_method_call("a.operatorTable", Language::Cpp),
            Some(("a".to_string(), "operatorTable".to_string()))
        );
        // The symbolic form is C/C++-only.
        assert_eq!(parse_method_call("a.operator+", Language::TypeScript), None);
        // `operator` with no trailing symbol is NOT the operator shape; it stays
        // an ordinary dotted call (handled by the plain pattern, tried first).
        assert_eq!(match_cpp_operator_dot_call("a.operator"), None);
        assert_eq!(
            parse_method_call("a.operator", Language::Cpp),
            Some(("a".to_string(), "operator".to_string()))
        );
        // A dotted receiver chain is accepted; a bare `.operator+` is not.
        assert_eq!(
            match_cpp_operator_dot_call("w.inner.operator=="),
            Some(("w.inner".to_string(), "operator==".to_string()))
        );
        assert_eq!(match_cpp_operator_dot_call(".operator+"), None);
    }

    #[test]
    fn cpp_receiver_auto_new_initializer() {
        // `auto f = new Foo();\n f.v()` — infer type from the `new Foo` initializer.
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/main.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file(
                "src/main.cpp",
                "int run() { auto f = new Foo(); return f.v(); }\n",
            )
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/main.cpp", Language::Cpp, 1);
        let res = match_method_call(&r, &ctx).expect("cpp auto new");
        assert_eq!(res.target_node_id, "method:v");
    }

    // ================= Java field receiver ====================================

    #[test]
    fn java_field_receiver_from_signature() {
        // `repo.save()` where `repo` is a field of declared type `Repo`.
        let class = mk(
            "class:svc",
            NodeKind::Class,
            "Service",
            "Service",
            "src/S.java",
            Language::Java,
        );
        let mut class = class;
        class.start_line = 1;
        class.end_line = 5;
        let mut field = mk(
            "field:repo",
            NodeKind::Field,
            "repo",
            "Service::repo",
            "src/S.java",
            Language::Java,
        );
        field.start_line = 2;
        field.end_line = 2;
        field.signature = Some("Repo repo".to_string());
        let save = mk(
            "method:save",
            NodeKind::Method,
            "save",
            "Repo::save",
            "src/R.java",
            Language::Java,
        );
        let ctx = Ctx::default()
            .nodes_in_file("src/S.java", vec![class, field])
            .name("save", vec![save]);
        let r = refv(
            "repo.save",
            EdgeKind::Calls,
            "src/S.java",
            Language::Java,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("java field receiver");
        assert_eq!(res.target_node_id, "method:save");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
    }

    // ================= ambiguous_name_ceiling env override ====================

    #[test]
    fn ambiguous_name_ceiling_default() {
        // The default ceiling is returned when the env var is unset/invalid.
        // (The OnceLock caches on first read; asserting the constant is stable.)
        assert_eq!(AMBIGUOUS_NAME_CEILING, 500);
        // ambiguous_name_ceiling() returns a positive number.
        assert!(ambiguous_name_ceiling() > 0);
    }

    // ================= C++ inference deep paths ===============================

    #[test]
    fn cpp_receiver_auto_make_unique_initializer() {
        // `auto f = std::make_unique<Foo>();\n f->v()` style — the call-shape
        // initializer routes through resolve_cpp_call_result_type's make_unique arm.
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/m.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file(
                "src/m.cpp",
                "int run() { auto f = std::make_unique<Foo>(); return f.v(); }\n",
            )
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/m.cpp", Language::Cpp, 1);
        let res = match_method_call(&r, &ctx).expect("make_unique inference");
        assert_eq!(res.target_node_id, "method:v");
    }

    #[test]
    fn cpp_receiver_auto_call_return_type_initializer() {
        // `auto f = make();\n f.v()` — make() returns Foo (declared return type),
        // so f is a Foo and v resolves on Foo.
        let make = {
            let mut n = mk(
                "function:make",
                NodeKind::Function,
                "make",
                "make",
                "src/m.cpp",
                Language::Cpp,
            );
            n.return_type = Some("Foo".to_string());
            n
        };
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/m.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file(
                "src/m.cpp",
                "int run() { auto f = make(); return f.v(); }\n",
            )
            .name("make", vec![make])
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/m.cpp", Language::Cpp, 1);
        let res = match_method_call(&r, &ctx).expect("call-return inference");
        assert_eq!(res.target_node_id, "method:v");
    }

    #[test]
    fn cpp_receiver_auto_direct_construction_initializer() {
        // `auto f = Foo();\n f.v()` — the initializer names a class that exists,
        // so resolve_cpp_call_result_type's cpp_class_exists arm resolves Foo.
        let class = mk(
            "class:foo",
            NodeKind::Class,
            "Foo",
            "Foo",
            "src/m.cpp",
            Language::Cpp,
        );
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/m.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file("src/m.cpp", "int run() { auto f = Foo(); return f.v(); }\n")
            .name("Foo", vec![class])
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/m.cpp", Language::Cpp, 1);
        let res = match_method_call(&r, &ctx).expect("direct construction");
        assert_eq!(res.target_node_id, "method:v");
    }

    #[test]
    fn cpp_receiver_header_fallback_declarator() {
        // No declarator in the .cpp; the sibling .h declares `Foo f;` — the header
        // fallback recovers the type.
        let v = mk(
            "method:v",
            NodeKind::Method,
            "v",
            "Foo::v",
            "src/m.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default()
            .file("src/m.cpp", "int run() { return f.v(); }\n")
            .file("src/m.h", "struct Bag { Foo f; };\n")
            .name("v", vec![v]);
        let r = refv("f.v", EdgeKind::Calls, "src/m.cpp", Language::Cpp, 1);
        let res = match_method_call(&r, &ctx).expect("header fallback");
        assert_eq!(res.target_node_id, "method:v");
    }

    #[test]
    fn cpp_receiver_no_declarator_no_header_declines() {
        // No declarator anywhere and no method fallback => no C++ typed edge.
        let ctx = Ctx::default().file("src/m.cpp", "int run() { return f.v(); }\n");
        let r = refv("f.v", EdgeKind::Calls, "src/m.cpp", Language::Cpp, 1);
        assert!(match_method_call(&r, &ctx).is_none());
    }

    // ================= match_function_ref extra branches =====================

    #[test]
    fn function_ref_member_pointer_single_cross_file_resolves() {
        // Exactly one scoped match, in a different file => still resolves (unique).
        let m = mk(
            "method:oc",
            NodeKind::Method,
            "on_click",
            "Widget::on_click",
            "src/w.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("on_click", vec![m]);
        let r = refv(
            "Widget::on_click",
            EdgeKind::References,
            "src/other.cpp",
            Language::Cpp,
            1,
        );
        let res = match_function_ref(&r, &ctx).expect("unique cross-file member ptr");
        assert_eq!(res.target_node_id, "method:oc");
    }

    #[test]
    fn function_ref_swift_overload_family_same_file_declines() {
        // Swift: >1 same-named method in the ref's file is a parameter collision.
        let caller = mk(
            "method:caller",
            NodeKind::Method,
            "run",
            "MyView::run",
            "src/v.swift",
            Language::Swift,
        );
        let a = mk(
            "method:a",
            NodeKind::Method,
            "helper",
            "MyView::helper",
            "src/v.swift",
            Language::Swift,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "helper",
            "MyView::helper",
            "src/v.swift",
            Language::Swift,
        );
        let ctx = Ctx::default().name("helper", vec![a, b]).node_by_id(caller);
        let mut r = refv(
            "helper",
            EdgeKind::References,
            "src/v.swift",
            Language::Swift,
            5,
        );
        r.from_node_id = "method:caller".to_string();
        assert!(match_function_ref(&r, &ctx).is_none());
    }

    #[test]
    fn function_ref_method_allowed_in_non_bare_language() {
        // Rust is not a bare-fn-only language, so a Method candidate is eligible.
        let m = mk(
            "method:m",
            NodeKind::Method,
            "handler",
            "Foo::handler",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("handler", vec![m]);
        let r = refv(
            "handler",
            EdgeKind::References,
            "src/a.rs",
            Language::Rust,
            1,
        );
        let res = match_function_ref(&r, &ctx).expect("rust method value");
        assert_eq!(res.target_node_id, "method:m");
    }

    // ================= lookup_callee_return_type / imported_fqn ==============

    #[test]
    fn dotted_chain_uses_imported_fqn_for_preferred_disambiguation() {
        // Go bare factory: NewFoo returns Foo, and the file imports Foo from a
        // module, so imported_fqn_of feeds resolve_method_on_type's preferred fqn.
        let newfoo = {
            let mut n = mk(
                "function:nf",
                NodeKind::Function,
                "NewFoo",
                "NewFoo",
                "a.go",
                Language::Go,
            );
            n.return_type = Some("Foo".to_string());
            n
        };
        // Two Foo::Bar methods; the imported source path picks the one in pkg/Foo.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "Bar",
            "Foo::Bar",
            "pkg/Foo.go",
            Language::Go,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "Bar",
            "Foo::Bar",
            "other/Foo.go",
            Language::Go,
        );
        let import = ImportMapping {
            local_name: "Foo".to_string(),
            exported_name: "Foo".to_string(),
            source: "pkg.Foo".to_string(),
            is_default: false,
            is_namespace: false,
        };
        let ctx = Ctx::default()
            .name("NewFoo", vec![newfoo])
            .name("Bar", vec![a, b])
            .import("b.go", vec![import]);
        let r = refv("NewFoo().Bar", EdgeKind::Calls, "b.go", Language::Go, 1);
        // Kotlin ext is `.kt`; Go/Java use `.java` in resolve_method_on_type's
        // preferred-fqn path, so pkg/Foo.java is sought — no match on `.go` paths
        // means it falls back to matches[0], which is still a valid resolution.
        let res = match_dotted_call_chain(&r, &ctx).expect("go imported fqn");
        assert!(res.target_node_id.starts_with("method:"));
    }

    #[test]
    fn lookup_callee_return_type_bare_function_path() {
        // A bare (no `::`) callee resolves via the first Function candidate's
        // declared return type — exercised through the Go bare-factory chain.
        let make = {
            let mut n = mk(
                "function:mk",
                NodeKind::Function,
                "Build",
                "Build",
                "a.go",
                Language::Go,
            );
            n.return_type = Some("Result".to_string());
            n
        };
        let done = mk(
            "method:done",
            NodeKind::Method,
            "Done",
            "Result::Done",
            "a.go",
            Language::Go,
        );
        let ctx = Ctx::default()
            .name("Build", vec![make])
            .name("Done", vec![done]);
        let r = refv("Build().Done", EdgeKind::Calls, "b.go", Language::Go, 1);
        let res = match_dotted_call_chain(&r, &ctx).expect("bare fn return type");
        assert_eq!(res.target_node_id, "method:done");
    }

    // ================= resolve_method_on_type depth guard ====================

    #[test]
    fn method_on_type_supertype_recursion_bounded() {
        // A supertype cycle deeper than the depth cap (4) still terminates and
        // declines rather than looping forever.
        let ctx = Ctx::default()
            .name("ghost", vec![])
            .supertype("A", Language::Java, vec!["B"])
            .supertype("B", Language::Java, vec!["C"])
            .supertype("C", Language::Java, vec!["D"])
            .supertype("D", Language::Java, vec!["E"])
            .supertype("E", Language::Java, vec!["A"]);
        let r = refv("x", EdgeKind::Calls, "src/a.java", Language::Java, 1);
        assert!(
            resolve_method_on_type(
                "A",
                "ghost",
                &r,
                &ctx,
                0.85,
                ResolvedBy::InstanceMethod,
                None,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn method_on_type_qualified_suffix_match() {
        // The method's qualified_name ends with `::Type::method`, exercising the
        // suffix arm of resolve_method_on_type's match filter.
        let m = mk(
            "method:m",
            NodeKind::Method,
            "run",
            "pkg::Foo::run",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("run", vec![m]);
        let r = refv("x", EdgeKind::Calls, "src/a.rs", Language::Rust, 1);
        let res = resolve_method_on_type(
            "Foo",
            "run",
            &r,
            &ctx,
            0.9,
            ResolvedBy::InstanceMethod,
            None,
            0,
        )
        .expect("suffix match");
        assert_eq!(res.target_node_id, "method:m");
    }

    // ================= Round 5: prefer_call_site_file (#1079) =================

    #[test]
    fn prefer_call_site_file_partitions_same_file_first() {
        // Two same-named nodes: the one in the call site's file is moved first,
        // the rest keep their original order.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a/svc.cpp",
            Language::Cpp,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "log",
            "Logger::log",
            "b/svc.cpp",
            Language::Cpp,
        );
        let c = mk(
            "method:c",
            NodeKind::Method,
            "log",
            "Logger::log",
            "c/svc.cpp",
            Language::Cpp,
        );
        let ordered = prefer_call_site_file(vec![a, b, c], "b/svc.cpp");
        assert_eq!(ordered[0].id, "method:b");
        assert_eq!(ordered[1].id, "method:a");
        assert_eq!(ordered[2].id, "method:c");
    }

    #[test]
    fn prefer_call_site_file_noop_when_lt_two() {
        let a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a/svc.cpp",
            Language::Cpp,
        );
        let ordered = prefer_call_site_file(vec![a], "z/other.cpp");
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].id, "method:a");
    }

    #[test]
    fn prefer_call_site_file_noop_when_none_in_file() {
        // No candidate shares the call site's file — original order preserved.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a/svc.cpp",
            Language::Cpp,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "log",
            "Logger::log",
            "b/svc.cpp",
            Language::Cpp,
        );
        let ordered = prefer_call_site_file(vec![a, b], "z/other.cpp");
        assert_eq!(ordered[0].id, "method:a");
        assert_eq!(ordered[1].id, "method:b");
    }

    #[test]
    fn method_on_type_prefers_call_site_file_when_ambiguous() {
        // Two `Logger::log` methods (ODR clash). Call from b/svc.cpp resolves to
        // the b/ one, NOT the first-indexed a/ one (#1079).
        let a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a/svc.cpp",
            Language::Cpp,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "log",
            "Logger::log",
            "b/svc.cpp",
            Language::Cpp,
        );
        let ctx = Ctx::default().name("log", vec![a, b]);
        let r = refv("x", EdgeKind::Calls, "b/svc.cpp", Language::Cpp, 1);
        let res = resolve_method_on_type(
            "Logger",
            "log",
            &r,
            &ctx,
            0.9,
            ResolvedBy::InstanceMethod,
            None,
            0,
        )
        .expect("ambiguous method resolves to own file");
        assert_eq!(res.target_node_id, "method:b");
    }

    #[test]
    fn method_on_type_preferred_fqn_beats_call_site_file() {
        // #314 must still win over #1079: the preferredFqn picks a DIFFERENT file
        // than the call site (Java import disambiguation targets another file).
        let a = mk(
            "method:a",
            NodeKind::Method,
            "bar",
            "Foo::bar",
            "src/pkg/Foo.java",
            Language::Java,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "bar",
            "Foo::bar",
            "src/callsite/Foo.java",
            Language::Java,
        );
        let ctx = Ctx::default().name("bar", vec![a, b]);
        // Call site is src/callsite/... but the imported FQN pins pkg.Foo.
        let r = refv(
            "x",
            EdgeKind::Calls,
            "src/callsite/Caller.java",
            Language::Java,
            1,
        );
        let res = resolve_method_on_type(
            "Foo",
            "bar",
            &r,
            &ctx,
            0.9,
            ResolvedBy::InstanceMethod,
            Some("pkg.Foo"),
            0,
        )
        .expect("preferred fqn wins");
        assert_eq!(res.target_node_id, "method:a");
    }

    #[test]
    fn qualified_name_exact_ambiguous_prefers_call_site_file() {
        // Two exact `Foo::get` qualified matches; the call site's own file wins (#1079).
        let a = mk(
            "method:a",
            NodeKind::Method,
            "get",
            "Foo::get",
            "a/foo.rs",
            Language::Rust,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "get",
            "Foo::get",
            "b/foo.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().qualified("Foo::get", vec![a, b]);
        let r = refv("Foo::get", EdgeKind::Calls, "b/foo.rs", Language::Rust, 1);
        let res = match_by_qualified_name(&r, &ctx).expect("ambiguous qualified own file");
        assert_eq!(res.target_node_id, "method:b");
        assert!((res.confidence - 0.95).abs() < 1e-9);
    }

    #[test]
    fn qualified_name_exact_ambiguous_no_own_file_declines_to_partial() {
        // Two exact matches, neither in the call site's file: the exact-ambiguous
        // branch does NOT resolve (own file not first); falls through to partial.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "get",
            "Foo::get",
            "a/foo.rs",
            Language::Rust,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "get",
            "Foo::get",
            "b/foo.rs",
            Language::Rust,
        );
        // partial fallback: get-by-name candidates whose qualified_name ends with ref.
        let ctx = Ctx::default()
            .qualified("Foo::get", vec![a, b.clone()])
            .name("get", vec![b]);
        let r = refv("Foo::get", EdgeKind::Calls, "z/other.rs", Language::Rust, 1);
        let res = match_by_qualified_name(&r, &ctx).expect("partial fallback");
        // Partial path returns first candidate whose qname ends with the ref.
        assert_eq!(res.target_node_id, "method:b");
        assert!((res.confidence - 0.85).abs() < 1e-9);
    }

    #[test]
    fn qualified_name_partial_prefers_call_site_file() {
        // Partial qualified match with two candidates ending in the ref; own file wins.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "get",
            "pkg::Foo::get",
            "a/foo.rs",
            Language::Rust,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "get",
            "pkg::Foo::get",
            "b/foo.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .qualified("Foo::get", vec![])
            .name("get", vec![a, b]);
        let r = refv("Foo::get", EdgeKind::Calls, "b/foo.rs", Language::Rust, 1);
        let res = match_by_qualified_name(&r, &ctx).expect("partial own file");
        assert_eq!(res.target_node_id, "method:b");
    }

    #[test]
    fn method_call_strategy1_prefers_call_site_file() {
        // `Logger.log` — two Logger classes in different files; the call site's own
        // file class is tried first (#1079).
        let class_a = mk(
            "class:a",
            NodeKind::Class,
            "Logger",
            "Logger",
            "a/logger.ts",
            Language::TypeScript,
        );
        let class_b = mk(
            "class:b",
            NodeKind::Class,
            "Logger",
            "Logger",
            "b/logger.ts",
            Language::TypeScript,
        );
        let method_a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a/logger.ts",
            Language::TypeScript,
        );
        let method_b = mk(
            "method:b",
            NodeKind::Method,
            "log",
            "Logger::log",
            "b/logger.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default()
            .name("Logger", vec![class_a, class_b])
            .nodes_in_file("a/logger.ts", vec![method_a])
            .nodes_in_file("b/logger.ts", vec![method_b]);
        let r = refv(
            "Logger.log",
            EdgeKind::Calls,
            "b/logger.ts",
            Language::TypeScript,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("strategy1 own file");
        assert_eq!(res.target_node_id, "method:b");
    }

    #[test]
    fn method_call_strategy3_prefers_call_site_file_on_tie() {
        // Two `save` methods with equal receiver-word overlap; the call site's own
        // file wins the tie because prefer_call_site_file reorders it first (#1079).
        let good_a = mk(
            "method:a",
            NodeKind::Method,
            "save",
            "UserRepository::save",
            "a/repo.ts",
            Language::TypeScript,
        );
        let good_b = mk(
            "method:b",
            NodeKind::Method,
            "save",
            "UserRepository::save",
            "b/repo.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("save", vec![good_a, good_b]);
        let r = refv(
            "userRepository.save",
            EdgeKind::Calls,
            "b/repo.ts",
            Language::TypeScript,
            1,
        );
        let res = match_method_call(&r, &ctx).expect("strategy3 tie own file");
        assert_eq!(res.target_node_id, "method:b");
        assert!((res.confidence - 0.65).abs() < 1e-9);
    }

    // ================= Round 5: #1108 local-var receiver inference ============

    /// Build a ctx whose file `path` has `source`, plus an enclosing function
    /// spanning the whole file (so the scope bound includes the call line).
    ///
    /// `method`'s qualified name names the type the receiver is expected to infer
    /// to (`Logger::log` → `Logger`), so that type is also declared imported into
    /// `path` — the binding a real ESM call site carries and the mock otherwise
    /// lacks (#1566).
    fn ctx_with_scope(
        path: &str,
        source: &str,
        lang: Language,
        method: Node,
        method_name: &str,
    ) -> Ctx {
        let mut fn_node = mk(
            "function:scope",
            NodeKind::Function,
            "run",
            "run",
            path,
            lang,
        );
        fn_node.start_line = 1;
        fn_node.end_line = source.split('\n').count() as i64 + 1;
        let owner = method
            .qualified_name
            .rsplit_once("::")
            .map(|(owner, _)| owner.to_string());
        let ctx = Ctx::default()
            .file(path, source)
            .nodes_in_file(path, vec![fn_node])
            .name(method_name, vec![method]);
        match owner {
            Some(owner) => ctx.imports_type(path, &owner),
            None => ctx,
        }
    }

    #[test]
    fn local_var_ts_new_constructor() {
        // TS: `const lg = new Logger(); lg.log()` — infer lg: Logger, resolve log.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = ctx_with_scope(
            "src/a.ts",
            "function run() {\n  const lg = new Logger();\n  lg.log();\n}\n",
            Language::TypeScript,
            m,
            "log",
        );
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("ts new inference");
        assert_eq!(res.target_node_id, "method:log");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn local_var_ts_annotation() {
        // TS: `const lg: Logger = get(); lg.log()` — infer from the annotation.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = ctx_with_scope(
            "src/a.ts",
            "function run() {\n  const lg: Logger = get();\n  lg.log();\n}\n",
            Language::TypeScript,
            m,
            "log",
        );
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("ts annotation inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_python_construction() {
        // Python: `lg = Logger()\n lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.py",
            Language::Python,
        );
        let ctx = ctx_with_scope(
            "src/a.py",
            "def run():\n    lg = Logger()\n    lg.log()\n",
            Language::Python,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.py", Language::Python, 3);
        let res = match_method_call(&r, &ctx).expect("python construction inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_python_annotation() {
        // Python PEP 526: `lg: Logger` param/annotation.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.py",
            Language::Python,
        );
        let ctx = ctx_with_scope(
            "src/a.py",
            "def run(lg: Logger):\n    lg.log()\n",
            Language::Python,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.py", Language::Python, 2);
        let res = match_method_call(&r, &ctx).expect("python annotation inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_go_composite_literal() {
        // Go: `lg := Logger{}\n lg.Log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.go",
            Language::Go,
        );
        let ctx = ctx_with_scope(
            "a.go",
            "func run() {\n\tlg := Logger{}\n\tlg.Log()\n}\n",
            Language::Go,
            m,
            "Log",
        );
        let r = refv("lg.Log", EdgeKind::Calls, "a.go", Language::Go, 3);
        let res = match_method_call(&r, &ctx).expect("go composite literal inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_go_var_decl() {
        // Go: `var lg *Logger\n lg.Log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.go",
            Language::Go,
        );
        let ctx = ctx_with_scope(
            "a.go",
            "func run() {\n\tvar lg *Logger\n\tlg.Log()\n}\n",
            Language::Go,
            m,
            "Log",
        );
        let r = refv("lg.Log", EdgeKind::Calls, "a.go", Language::Go, 3);
        let res = match_method_call(&r, &ctx).expect("go var decl inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_rust_let_new() {
        // Rust: `let logger = Logger::new(); logger.log()`.
        //
        // The confidence assertion is load-bearing (#228). Until the Rust `let`
        // pattern gained its `\s*` before `=`, inference DECLINED on the spaced
        // form and this test passed anyway through Strategy 3's single-candidate
        // branch at 0.7 — green for years while the code path it is named for
        // never ran. Asserting 0.9 + `InstanceMethod` pins the TYPED path, so a
        // regression that pushes resolution back onto any fallback fails here
        // instead of hiding.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = ctx_with_scope(
            "src/a.rs",
            "fn run() {\n    let logger = Logger::new();\n    logger.log();\n}\n",
            Language::Rust,
            m,
            "log",
        );
        let r = refv("logger.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 3);
        let res = match_method_call(&r, &ctx).expect("rust let new inference");
        assert_eq!(res.target_node_id, "method:log");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!(
            (res.confidence - 0.9).abs() < 1e-9,
            "must resolve through receiver-type inference (0.9), not a fallback; got {}",
            res.confidence
        );
    }

    #[test]
    fn local_var_rust_let_struct_literal() {
        // Rust: `let logger = Logger { .. }; logger.log()`. The 0.9 assertion is
        // load-bearing for the same reason as `local_var_rust_let_new` (#228).
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = ctx_with_scope(
            "src/a.rs",
            "fn run() {\n    let logger = Logger { level: 0 };\n    logger.log();\n}\n",
            Language::Rust,
            m,
            "log",
        );
        let r = refv("logger.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 3);
        let res = match_method_call(&r, &ctx).expect("rust struct literal inference");
        assert_eq!(res.target_node_id, "method:log");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!(
            (res.confidence - 0.9).abs() < 1e-9,
            "must resolve through receiver-type inference (0.9), not a fallback; got {}",
            res.confidence
        );
    }

    #[test]
    fn local_var_rust_let_spaced_resolves_without_word_overlap() {
        // #228 end-to-end: `let lg = Logger::new(); lg.log()`.
        //
        // The receiver is spelled `lg` deliberately — it shares no
        // `split_camel_case` word with `Logger::log`, so Strategy 3's
        // single-candidate branch refuses it and NOTHING but receiver-type
        // inference can produce this edge. Before the `\s*` fix the whole call
        // resolved to `None`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = ctx_with_scope(
            "src/a.rs",
            "fn run() {\n    let lg = Logger::new();\n    lg.log();\n}\n",
            Language::Rust,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 3);
        let res = match_method_call(&r, &ctx).expect("rust spaced let inference");
        assert_eq!(res.target_node_id, "method:log");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!(
            (res.confidence - 0.9).abs() < 1e-9,
            "must be the typed inference path (0.9); got {}",
            res.confidence
        );
    }

    #[test]
    fn infer_local_receiver_type_rust_let_spacing_matrix() {
        // #228 — the Rust `let` pattern's optional annotation group
        // `(?:\s*:[^=]+)?` absorbed the whitespace before `=` ONLY when an
        // annotation was present, so the idiomatic spaced form never matched.
        // 3,318 spaced occurrences in this repository against 0 unspaced ones:
        // Rust local-variable inference was effectively dead.
        //
        // Receiver `lg` shares no word with `Logger`, and this calls the
        // inferrer DIRECTLY, so no downstream fallback can mask a decline. The
        // negatives are bundled into the same test on purpose: they must not
        // become independently green, because a guard that passes with the fix
        // reverted proves nothing about the fix.
        let build = |decl: &str, receiver: &str| -> (String, Ctx) {
            let source = format!("fn run() {{\n    {decl}\n    {receiver}.log();\n}}\n");
            let mut fn_node = mk(
                "function:scope",
                NodeKind::Function,
                "run",
                "run",
                "src/a.rs",
                Language::Rust,
            );
            fn_node.start_line = 1;
            fn_node.end_line = 4;
            let ctx = Ctx::default()
                .file("src/a.rs", &source)
                .nodes_in_file("src/a.rs", vec![fn_node]);
            (source, ctx)
        };

        for (label, decl) in [
            ("spaced", "let lg = Logger::new();"),
            ("unspaced", "let lg=Logger::new();"),
            ("annotated", "let lg: Logger = Logger::new();"),
            ("mut spaced", "let mut lg = Logger::new();"),
            ("mut annotated", "let mut lg: Logger = Logger::new();"),
            ("struct literal", "let lg = Logger { level: 0 };"),
            ("borrowed", "let lg = &Logger::new();"),
            ("borrowed mut", "let lg = &mut Logger::new();"),
            ("wide gap", "let lg\t=   Logger::new();"),
            ("generic type", "let lg = Logger::<u8>::new();"),
            ("annotated generic", "let lg: Logger<u8> = Logger::new();"),
        ] {
            let (_, ctx) = build(decl, "lg");
            let r = refv("lg.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 3);
            assert_eq!(
                infer_local_receiver_type("lg", &r, &ctx).as_deref(),
                Some("Logger"),
                "{label}: `{decl}` must infer Logger"
            );
        }

        // The added `\s*` must not widen the pattern. A destructuring binding
        // does not declare `lg` as a whole value, a bare re-assignment is not a
        // declaration at all, and a lowercase initializer is not a type.
        for (label, decl, receiver) in [
            (
                "tuple destructure",
                "let (lg, other) = Logger::pair();",
                "lg",
            ),
            ("struct destructure", "let Wrapper { lg } = make();", "lg"),
            ("bare reassignment", "lg = Logger::new();", "lg"),
            ("lowercase initializer", "let lg = logger_new();", "lg"),
            ("other variable", "let other = Logger::new();", "lg"),
        ] {
            let (_, ctx) = build(decl, receiver);
            let r = refv("lg.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 3);
            assert_eq!(
                infer_local_receiver_type(receiver, &r, &ctx),
                None,
                "{label}: `{decl}` must NOT infer a type"
            );
        }
    }

    #[test]
    fn infer_local_receiver_type_rust_let_shadow_takes_nearest_decl() {
        // #228 — with both bindings now matchable, the backward scan must report
        // the one NEAREST the call. A shadowed earlier binding leaking its type
        // downstream would be a false inference, which is strictly worse than
        // the missing edge this fix removes.
        let source = "fn run() {\n    let cfg = Logger::new();\n    let cfg = Writer::new();\n    cfg.log();\n}\n";
        let mut fn_node = mk(
            "function:scope",
            NodeKind::Function,
            "run",
            "run",
            "src/a.rs",
            Language::Rust,
        );
        fn_node.start_line = 1;
        fn_node.end_line = 5;
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .nodes_in_file("src/a.rs", vec![fn_node]);
        let r = refv("cfg.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 4);
        assert_eq!(
            infer_local_receiver_type("cfg", &r, &ctx).as_deref(),
            Some("Writer")
        );
    }

    #[test]
    fn local_var_java_new() {
        // Java: `Logger lg = new Logger(); lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/A.java",
            Language::Java,
        );
        let ctx = ctx_with_scope(
            "src/A.java",
            "void run() {\n    Logger lg = new Logger();\n    lg.log();\n}\n",
            Language::Java,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/A.java", Language::Java, 3);
        let res = match_method_call(&r, &ctx).expect("java new inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_csharp_new() {
        // C#: `var lg = new Logger(); lg.Log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "src/A.cs",
            Language::CSharp,
        );
        let ctx = ctx_with_scope(
            "src/A.cs",
            "void Run() {\n    var lg = new Logger();\n    lg.Log();\n}\n",
            Language::CSharp,
            m,
            "Log",
        );
        let r = refv("lg.Log", EdgeKind::Calls, "src/A.cs", Language::CSharp, 3);
        let res = match_method_call(&r, &ctx).expect("csharp new inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_kotlin_construction() {
        // Kotlin: `val lg = Logger()\n lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/A.kt",
            Language::Kotlin,
        );
        let ctx = ctx_with_scope(
            "src/A.kt",
            "fun run() {\n    val lg = Logger()\n    lg.log()\n}\n",
            Language::Kotlin,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/A.kt", Language::Kotlin, 3);
        let res = match_method_call(&r, &ctx).expect("kotlin construction inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_swift_construction() {
        // Swift: `let lg = Logger()\n lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/A.swift",
            Language::Swift,
        );
        let ctx = ctx_with_scope(
            "src/A.swift",
            "func run() {\n    let lg = Logger()\n    lg.log()\n}\n",
            Language::Swift,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/A.swift", Language::Swift, 3);
        let res = match_method_call(&r, &ctx).expect("swift construction inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_scala_new() {
        // Scala: `val lg = new Logger\n lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/A.scala",
            Language::Scala,
        );
        let ctx = ctx_with_scope(
            "src/A.scala",
            "def run() = {\n  val lg = new Logger\n  lg.log()\n}\n",
            Language::Scala,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/A.scala", Language::Scala, 3);
        let res = match_method_call(&r, &ctx).expect("scala new inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_dart_construction() {
        // Dart: `var lg = Logger();\n lg.log()`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.dart",
            Language::Dart,
        );
        let ctx = ctx_with_scope(
            "src/a.dart",
            "void run() {\n  var lg = Logger();\n  lg.log();\n}\n",
            Language::Dart,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.dart", Language::Dart, 3);
        let res = match_method_call(&r, &ctx).expect("dart construction inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn local_var_php_new() {
        // PHP: `$lg = new Logger(); $lg->log()` — ref name is `lg.log`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.php",
            Language::Php,
        );
        let ctx = ctx_with_scope(
            "src/a.php",
            "function run() {\n    $lg = new Logger();\n    $lg->log();\n}\n",
            Language::Php,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.php", Language::Php, 3);
        let res = match_method_call(&r, &ctx).expect("php new inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    // ============ #1220 PHP `$this->prop->method()` property resolution ========

    fn php_prop_method(qname: &str) -> Node {
        mk(
            "method:handle",
            NodeKind::Method,
            "handle",
            qname,
            "src/svc.php",
            Language::Php,
        )
    }

    fn php_prop_ctx(source: &str, method: Node) -> Ctx {
        Ctx::default()
            .file("src/svc.php", source)
            .name("handle", vec![method])
    }

    #[test]
    fn php_property_receiver_shape_matches() {
        assert!(is_php_property_receiver_shape("this->dep.method"));
        assert!(!is_php_property_receiver_shape("this->a->b.method"));
        assert!(!is_php_property_receiver_shape("dep.method"));
        assert!(!is_php_property_receiver_shape("this->dep"));
        assert!(!is_php_property_receiver_shape("Foo::bar"));
    }

    #[test]
    fn infer_php_property_typed() {
        let src = "<?php\nclass C {\n    private Foo $dep;\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = Ctx::default().file("src/svc.php", src);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        assert_eq!(
            infer_php_property_receiver_type("this->dep", &r, &ctx),
            Some("Foo".to_string())
        );
    }

    #[test]
    fn infer_php_property_promoted_ctor() {
        let src = "<?php\nclass C {\n    function __construct(private Foo $dep) {}\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = Ctx::default().file("src/svc.php", src);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        assert_eq!(
            infer_php_property_receiver_type("this->dep", &r, &ctx),
            Some("Foo".to_string())
        );
    }

    #[test]
    fn infer_php_property_pseudoctor_new() {
        let src = "<?php\nclass C {\n    function __construct() {\n        $this->dep = new Foo();\n    }\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = Ctx::default().file("src/svc.php", src);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            7,
        );
        assert_eq!(
            infer_php_property_receiver_type("this->dep", &r, &ctx),
            Some("Foo".to_string())
        );
    }

    #[test]
    fn infer_php_property_union_untypable() {
        let src = "<?php\nclass C {\n    private Foo|Bar $dep;\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = Ctx::default().file("src/svc.php", src);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        assert_eq!(
            infer_php_property_receiver_type("this->dep", &r, &ctx),
            None
        );
    }

    #[test]
    fn infer_php_assigned_property_classic_ctor() {
        let src = "<?php\nclass C {\n    private $dep;\n    function __construct(Foo $dep) {\n        $this->dep = $dep;\n    }\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = Ctx::default().file("src/svc.php", src);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            8,
        );
        assert_eq!(
            infer_php_property_receiver_type("this->dep", &r, &ctx),
            Some("Foo".to_string())
        );
    }

    #[test]
    fn php_this_prop_typed_property_resolves() {
        let src = "<?php\nclass Svc {\n    private Foo $dep;\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("php typed property resolves");
        assert_eq!(res.target_node_id, "method:handle");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn php_this_prop_promoted_ctor_resolves() {
        let src = "<?php\nclass Svc {\n    function __construct(private Foo $dep) {}\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("php promoted ctor resolves");
        assert_eq!(res.target_node_id, "method:handle");
    }

    #[test]
    fn php_this_prop_classic_ctor_assignment_resolves() {
        let src = "<?php\nclass Svc {\n    private $dep;\n    function __construct(\n        Foo $dep\n    ) {\n        $this->dep = $dep;\n    }\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            10,
        );
        let res = match_method_call(&r, &ctx).expect("php classic ctor assignment resolves");
        assert_eq!(res.target_node_id, "method:handle");
    }

    #[test]
    fn php_this_prop_typed_setter_injection_resolves() {
        let src = "<?php\nclass Svc {\n    private $dep;\n    function setDep(Foo $dep) {\n        $this->dep = $dep;\n    }\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            8,
        );
        let res = match_method_call(&r, &ctx).expect("php typed setter injection resolves");
        assert_eq!(res.target_node_id, "method:handle");
    }

    #[test]
    fn php_this_prop_interface_typed_resolves_via_supertype() {
        let src = "<?php\nclass Svc {\n    private LoggerInterface $dep;\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let method = mk(
            "method:handle",
            NodeKind::Method,
            "handle",
            "LoggerInterface::handle",
            "src/iface.php",
            Language::Php,
        );
        let ctx = Ctx::default()
            .file("src/svc.php", src)
            .name("handle", vec![method])
            .supertype("LoggerInterface", Language::Php, vec!["LoggerInterface"]);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("php interface-typed resolves");
        assert_eq!(res.target_node_id, "method:handle");
    }

    #[test]
    fn php_this_prop_inherited_method_resolves() {
        let src = "<?php\nclass Svc {\n    private Child $dep;\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let method = mk(
            "method:handle",
            NodeKind::Method,
            "handle",
            "Parent::handle",
            "src/parent.php",
            Language::Php,
        );
        let ctx = Ctx::default()
            .file("src/svc.php", src)
            .name("handle", vec![method])
            .supertype("Child", Language::Php, vec!["Parent"]);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("php inherited method resolves");
        assert_eq!(res.target_node_id, "method:handle");
    }

    #[test]
    fn php_this_prop_same_named_local_does_not_mistype() {
        let src = "<?php\nclass Svc {\n    private Foo $dep;\n    function other() {\n        $dep = new Wrong();\n        $dep->handle();\n    }\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let foo = mk(
            "method:foo_handle",
            NodeKind::Method,
            "handle",
            "Foo::handle",
            "src/svc.php",
            Language::Php,
        );
        let wrong = mk(
            "method:wrong_handle",
            NodeKind::Method,
            "handle",
            "Wrong::handle",
            "src/svc.php",
            Language::Php,
        );
        let ctx = Ctx::default()
            .file("src/svc.php", src)
            .name("handle", vec![foo, wrong]);
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            9,
        );
        let res = match_method_call(&r, &ctx).expect("php property typed, not the local");
        assert_eq!(res.target_node_id, "method:foo_handle");
    }

    #[test]
    fn php_this_prop_untypable_stays_unlinked() {
        let src =
            "<?php\nclass Svc {\n    function run() {\n        $this->dep->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->dep.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            4,
        );
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn php_this_prop_deep_chain_stays_unlinked() {
        let src = "<?php\nclass Svc {\n    private Foo $a;\n    function run() {\n        $this->a->b->handle();\n    }\n}\n";
        let ctx = php_prop_ctx(src, php_prop_method("Foo::handle"));
        let r = refv(
            "this->a->b.handle",
            EdgeKind::Calls,
            "src/svc.php",
            Language::Php,
            5,
        );
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn local_var_ruby_new() {
        // Ruby: `lg = Logger.new\n lg.log` (uses R4 receiver.method extraction).
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.rb",
            Language::Ruby,
        );
        let ctx = ctx_with_scope(
            "src/a.rb",
            "def run\n  lg = Logger.new\n  lg.log\nend\n",
            Language::Ruby,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.rb", Language::Ruby, 3);
        let res = match_method_call(&r, &ctx).expect("ruby new inference");
        assert_eq!(res.target_node_id, "method:log");
    }

    // ================= Round 5: #1125 typed-parameter inference ===============

    #[test]
    fn typed_param_ts_generic_outer_type() {
        // TS generic param: `function use(repo: Repository<User>) { repo.find() }`
        // — infer outer type Repository.
        let m = mk(
            "method:find",
            NodeKind::Method,
            "find",
            "Repository::find",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = ctx_with_scope(
            "src/a.ts",
            "function use(repo: Repository<User>) {\n  repo.find();\n}\n",
            Language::TypeScript,
            m,
            "find",
        );
        let r = refv(
            "repo.find",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            2,
        );
        let res = match_method_call(&r, &ctx).expect("ts typed param generic");
        assert_eq!(res.target_node_id, "method:find");
    }

    #[test]
    fn typed_param_rust_ref() {
        // Rust: `fn use(lg: &Logger) { lg.log() }` — strip `&`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.rs",
            Language::Rust,
        );
        let ctx = ctx_with_scope(
            "src/a.rs",
            "fn r(lg: &Logger) {\n    lg.log();\n}\n",
            Language::Rust,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.rs", Language::Rust, 2);
        let res = match_method_call(&r, &ctx).expect("rust typed ref param");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn typed_param_go_receiver() {
        // Go: `func use(lg Logger) { lg.Log() }`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.go",
            Language::Go,
        );
        let ctx = ctx_with_scope(
            "a.go",
            "func use(lg Logger) {\n\tlg.Log()\n}\n",
            Language::Go,
            m,
            "Log",
        );
        let r = refv("lg.Log", EdgeKind::Calls, "a.go", Language::Go, 2);
        let res = match_method_call(&r, &ctx).expect("go typed param");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn typed_param_dart() {
        // Dart: `void use(Logger lg) { lg.log() }`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.dart",
            Language::Dart,
        );
        let ctx = ctx_with_scope(
            "src/a.dart",
            "void use(Logger lg) {\n  lg.log();\n}\n",
            Language::Dart,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.dart", Language::Dart, 2);
        let res = match_method_call(&r, &ctx).expect("dart typed param");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn typed_param_php() {
        // PHP: `function use(Logger $lg) { $lg->log() }`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.php",
            Language::Php,
        );
        let ctx = ctx_with_scope(
            "src/a.php",
            "function use(Logger $lg) {\n    $lg->log();\n}\n",
            Language::Php,
            m,
            "log",
        );
        let r = refv("lg.log", EdgeKind::Calls, "src/a.php", Language::Php, 2);
        let res = match_method_call(&r, &ctx).expect("php typed param");
        assert_eq!(res.target_node_id, "method:log");
    }

    // ================= Round 5: #1112 separators (Lua : / R $ / Pascal .) =====

    #[test]
    fn separator_lua_colon() {
        // Lua: `local lg = Logger.new()\n lg:log()` — ref name is `lg:log`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a.lua",
            Language::Lua,
        );
        let ctx = ctx_with_scope(
            "a.lua",
            "function run()\n  local lg = Logger.new()\n  lg:log()\nend\n",
            Language::Lua,
            m,
            "log",
        );
        let r = refv("lg:log", EdgeKind::Calls, "a.lua", Language::Lua, 3);
        let res = match_method_call(&r, &ctx).expect("lua colon separator");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn lua_static_table_member_resolves_for_dot_and_colon_calls() {
        let member = mk(
            "method:assigned",
            NodeKind::Method,
            "assignedFn",
            "M::assignedFn",
            "a.lua",
            Language::Lua,
        );
        let ctx = Ctx::default().name("assignedFn", vec![member]);
        for reference_name in ["M.assignedFn", "M:assignedFn"] {
            let reference = refv(reference_name, EdgeKind::Calls, "a.lua", Language::Lua, 3);
            let resolved = match_method_call(&reference, &ctx).expect("static table method");
            assert_eq!(resolved.target_node_id, "method:assigned");
        }
    }

    #[test]
    fn lua_capitalized_method_call_not_self_matched() {
        // #1124: `lg:Log()` is byte-identical to a Luau annotation `lg: Log`; the
        // call line must NOT self-match `type=Log`. The scan continues to the real
        // `local lg = Logger.new()` declaration and resolves to Logger::Log.
        let m = mk(
            "method:Log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.lua",
            Language::Lua,
        );
        let ctx = ctx_with_scope(
            "a.lua",
            "function run()\n  local lg = Logger.new()\n  lg:Log()\nend\n",
            Language::Lua,
            m,
            "Log",
        );
        let r = refv("lg:Log", EdgeKind::Calls, "a.lua", Language::Lua, 3);
        let res = match_method_call(&r, &ctx).expect("lua PascalCase call resolves");
        assert_eq!(res.target_node_id, "method:Log");
    }

    #[test]
    fn lua_annotation_still_resolves() {
        let m = mk(
            "method:Log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.luau",
            Language::Luau,
        );
        let ctx = ctx_with_scope(
            "a.luau",
            "function run()\n  local lg: Logger\n  lg:Log()\nend\n",
            Language::Luau,
            m,
            "Log",
        );
        let r = refv("lg:Log", EdgeKind::Calls, "a.luau", Language::Luau, 3);
        let res = match_method_call(&r, &ctx).expect("lua annotation resolves");
        assert_eq!(res.target_node_id, "method:Log");
    }

    #[test]
    fn luau_typed_param_annotation_preserved() {
        let m = mk(
            "method:Log",
            NodeKind::Method,
            "Log",
            "Logger::Log",
            "a.luau",
            Language::Luau,
        );
        let ctx = ctx_with_scope(
            "a.luau",
            "function f(lg: Logger)\n  lg:Log()\nend\n",
            Language::Luau,
            m,
            "Log",
        );
        let r = refv("lg:Log", EdgeKind::Calls, "a.luau", Language::Luau, 2);
        let res = match_method_call(&r, &ctx).expect("luau typed param resolves");
        assert_eq!(res.target_node_id, "method:Log");
    }

    #[test]
    fn separator_r_dollar() {
        // R: `lg <- Logger$new()\n lg$log()` — ref name is `lg$log`.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a.R",
            Language::R,
        );
        let ctx = ctx_with_scope(
            "a.R",
            "run <- function() {\n  lg <- Logger$new()\n  lg$log()\n}\n",
            Language::R,
            m,
            "log",
        );
        let r = refv("lg$log", EdgeKind::Calls, "a.R", Language::R, 3);
        let res = match_method_call(&r, &ctx).expect("r dollar separator");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn separator_pascal_dot() {
        // Pascal: `var lg: TLogger; lg.Log()` — uses the `.` dot separator.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "Log",
            "TLogger::Log",
            "a.pas",
            Language::Pascal,
        );
        let ctx = ctx_with_scope(
            "a.pas",
            "procedure run;\nvar lg: TLogger;\nbegin\n  lg.Log();\nend;\n",
            Language::Pascal,
            m,
            "Log",
        );
        let r = refv("lg.Log", EdgeKind::Calls, "a.pas", Language::Pascal, 4);
        let res = match_method_call(&r, &ctx).expect("pascal dot separator");
        assert_eq!(res.target_node_id, "method:log");
    }

    #[test]
    fn separator_lua_colon_only_for_lua() {
        // A `lg:log` ref in a non-Lua language is not a method-call shape → declines.
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "a.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("log", vec![m]);
        let r = refv("lg:log", EdgeKind::Calls, "a.rs", Language::Rust, 1);
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn separator_r_dollar_only_for_r() {
        // A `lg$log` ref outside R is not a call shape → declines.
        let ctx = Ctx::default();
        let r = refv("lg$log", EdgeKind::Calls, "a.ts", Language::TypeScript, 1);
        assert!(match_method_call(&r, &ctx).is_none());
    }

    // ================= Round 5: negative cases (no wrong edge) ================

    #[test]
    fn local_var_wrong_type_stays_silent() {
        // `lg = new Widget()` but the method `log` exists only on Logger — the
        // inferred type Widget has no `log`, and there is no Logger receiver word
        // overlap, so no edge is produced (validated-inference invariant).
        let m = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.ts",
            Language::TypeScript,
        );
        let ctx = ctx_with_scope(
            "src/a.ts",
            "function run() {\n  const lg = new Widget();\n  lg.log();\n}\n",
            Language::TypeScript,
            m,
            "log",
        );
        // Only ONE method named log exists → strategy3 single-candidate would
        // resolve it. To make this a true negative, add a second same-lang method
        // so strategy3 needs >=2 overlap which the receiver `lg` can't provide.
        let m2 = mk(
            "method:other",
            NodeKind::Method,
            "log",
            "Other::log",
            "src/b.ts",
            Language::TypeScript,
        );
        let ctx = ctx.name(
            "log",
            vec![
                mk(
                    "method:log",
                    NodeKind::Method,
                    "log",
                    "Logger::log",
                    "src/a.ts",
                    Language::TypeScript,
                ),
                m2,
            ],
        );
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            3,
        );
        // Inference yields Widget → resolve_method_on_type(Widget, log) finds no
        // Widget::log → falls to strategies; two `log` methods, `lg` overlaps
        // neither by >=2 words → declines.
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn local_var_no_declaration_no_inference() {
        // No local declaration for `lg`; with two ambiguous same-named methods and
        // no overlap, inference finds nothing and strategy 3 declines.
        let a = mk(
            "method:a",
            NodeKind::Method,
            "log",
            "Alpha::log",
            "src/a.ts",
            Language::TypeScript,
        );
        let b = mk(
            "method:b",
            NodeKind::Method,
            "log",
            "Beta::log",
            "src/b.ts",
            Language::TypeScript,
        );
        let ctx = ctx_with_scope(
            "src/a.ts",
            "function run() {\n  lg.log();\n}\n",
            Language::TypeScript,
            a,
            "log",
        )
        .name(
            "log",
            vec![
                mk(
                    "method:a",
                    NodeKind::Method,
                    "log",
                    "Alpha::log",
                    "src/a.ts",
                    Language::TypeScript,
                ),
                b,
            ],
        );
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            2,
        );
        assert!(match_method_call(&r, &ctx).is_none());
    }

    #[test]
    fn local_var_inference_bounded_to_enclosing_scope() {
        // A `Logger` decl in function A must NOT leak into function B's call.
        // Function B (lines 5-7) contains the call; the decl is in A (line 2).
        let logger_log = mk(
            "method:log",
            NodeKind::Method,
            "log",
            "Logger::log",
            "src/a.ts",
            Language::TypeScript,
        );
        let widget_log = mk(
            "method:wlog",
            NodeKind::Method,
            "log",
            "Widget::log",
            "src/w.ts",
            Language::TypeScript,
        );
        let mut fn_a = mk(
            "function:a",
            NodeKind::Function,
            "a",
            "a",
            "src/a.ts",
            Language::TypeScript,
        );
        fn_a.start_line = 1;
        fn_a.end_line = 3;
        let mut fn_b = mk(
            "function:b",
            NodeKind::Function,
            "b",
            "b",
            "src/a.ts",
            Language::TypeScript,
        );
        fn_b.start_line = 5;
        fn_b.end_line = 7;
        let source =
            "function a() {\n  const lg = new Logger();\n}\n\nfunction b() {\n  lg.log();\n}\n";
        let ctx = Ctx::default()
            .file("src/a.ts", source)
            .nodes_in_file("src/a.ts", vec![fn_a, fn_b])
            .name("log", vec![logger_log, widget_log]);
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            6,
        );
        // In B's scope there is no `lg` decl → inference finds nothing; two `log`
        // methods → strategy3 needs overlap `lg` can't give → declines.
        assert!(match_method_call(&r, &ctx).is_none());
    }

    // ================= Round 5: branch coverage for helpers ===================

    #[test]
    fn non_type_receiver_token_rejects_keywords() {
        assert!(is_non_type_receiver_token("this"));
        assert!(is_non_type_receiver_token("self"));
        assert!(is_non_type_receiver_token("undefined"));
        assert!(!is_non_type_receiver_token("Logger"));
    }

    #[test]
    fn normalize_inferred_type_name_strips_and_rejects() {
        // Generics + pointer markers stripped, last segment kept.
        assert_eq!(
            normalize_inferred_type_name("Repository<User>").as_deref(),
            Some("Repository")
        );
        assert_eq!(
            normalize_inferred_type_name("pkg.mod.Logger").as_deref(),
            Some("Logger")
        );
        assert_eq!(
            normalize_inferred_type_name("&Logger").as_deref(),
            Some("Logger")
        );
        // A non-type keyword is rejected.
        assert_eq!(normalize_inferred_type_name("self"), None);
        // An empty capture yields None.
        assert_eq!(normalize_inferred_type_name(""), None);
    }

    #[test]
    fn local_receiver_type_patterns_empty_for_unpatterned_language() {
        // C has no shared patterns (C++ uses its own inferrer) → empty;
        // Objective-C has its declaration and parameter forms (upstream
        // #2150).
        assert!(local_receiver_type_patterns(Language::C, "lg").is_empty());
        assert_eq!(local_receiver_type_patterns(Language::ObjC, "lg").len(), 2);
        assert!(!local_receiver_type_patterns(Language::TypeScript, "lg").is_empty());
    }

    #[test]
    fn infer_local_receiver_type_none_when_no_patterns() {
        // C has no patterns → infer returns None regardless of source.
        let ctx = Ctx::default().file("a.c", "int f() { Logger lg; lg.log(); }\n");
        let r = refv("lg.log", EdgeKind::Calls, "a.c", Language::C, 1);
        assert!(infer_local_receiver_type("lg", &r, &ctx).is_none());
    }

    #[test]
    fn infer_local_receiver_type_none_when_file_unreadable() {
        // TS has patterns but the file can't be read → None.
        let ctx = Ctx::default();
        let r = refv(
            "lg.log",
            EdgeKind::Calls,
            "missing.ts",
            Language::TypeScript,
            1,
        );
        assert!(infer_local_receiver_type("lg", &r, &ctx).is_none());
    }

    #[test]
    fn infer_local_receiver_type_none_when_no_declaration() {
        // Readable source but no matching declaration for `lg` → None.
        let ctx = Ctx::default().file("a.ts", "function f() {\n  lg.log();\n}\n");
        let r = refv("lg.log", EdgeKind::Calls, "a.ts", Language::TypeScript, 2);
        assert!(infer_local_receiver_type("lg", &r, &ctx).is_none());
    }

    #[test]
    fn cfml_line_prefilter_admits_every_line_a_receiver_pattern_matches() {
        let lines = [
            "    var svc = new UserService();",
            "<cfset svc = new app.models.UserService()>",
            "    svc = createObject(\"component\", \"svc.UserService\");",
            "    svc=CreateObject('svc.OrderService')",
            "  function process(required UserService svc) {",
            "  function process(UserService svc, any other) {",
            "    UserService svc;",
            "  <cfargument name=\"svc\" type=\"svc.UserService\">",
            "  <CFARGUMENT type='UserService' NAME='SVC'>",
            "  property name=\"svc\" inject=\"UserService\";",
            "  <cfproperty type=\"UserService\" name=\"svc\">",
            "    return svc.save(1);",
            "    svc.save(1);",
            "    n50.save(svc);",
            "    var other = svc;",
        ];
        let patterns = local_receiver_type_patterns_tagged(Language::Cfml, "svc");
        let mut declaring = 0;
        for line in lines {
            let matched = patterns.iter().any(|(re, check)| {
                re.captures(line).is_some_and(|caps| {
                    matches!((caps.get(0), caps.get(1)), (Some(whole), Some(m)) if check.passes(line, whole, m))
                })
            });
            if matched {
                declaring += 1;
                assert!(cfml_line_may_declare(line, "svc"), "{line}");
            }
        }
        assert_eq!(declaring, 11);
        // A plain member call declares nothing, so no pattern is compiled
        // for it.
        assert!(!cfml_line_may_declare("    svc.save(1);", "svc"));
        assert!(!cfml_line_may_declare("    n50.save(50);", "n5"));
        assert!(cfml_line_may_declare("    aaa = new X();", "aa"));
    }

    #[test]
    fn php_line_prefilters_admit_every_line_a_pattern_matches() {
        let lines = [
            "        $repo = new UserRepository();",
            "        $repo=new \\App\\Repo;",
            "        repo  =  new  Repo();",
            "    public function handle(UserRepository $repo) {",
            "    public function handle(Repo &$repo, $other) {",
            "    private readonly ?Repo $repo;",
            "    public function __construct(protected Repo $repo) {}",
            "        $this->repo = new Repo();",
            "        $this->repo = $repo;",
            "        $this->repo->save();",
            "        $repo->save();",
            "        if ($repo == new Repo()) {}",
            "        $repos = new Repo();",
        ];
        let receiver = local_receiver_type_patterns_tagged(Language::Php, "repo");
        let property = php_property_type_patterns("repo");
        let assignment = Regex::new(r"\$this->repo\b\s*=\s*\$(\w+)\b").unwrap();
        let (mut by_receiver, mut by_property, mut by_assignment) = (0, 0, 0);
        for line in lines {
            if receiver.iter().any(|(re, _)| re.is_match(line)) {
                by_receiver += 1;
                assert!(line_may_declare(Language::Php, line, "repo"), "{line}");
            }
            if property.iter().any(|re| re.is_match(line)) {
                by_property += 1;
                assert!(
                    writes_typed_variable(line, "repo")
                        || writes_assignment_of(line, "this->repo", "new"),
                    "{line}"
                );
            }
            if assignment.is_match(line) {
                by_assignment += 1;
                assert!(writes_assignment_of(line, "this->repo", "$"), "{line}");
            }
        }
        assert_eq!((by_receiver, by_property, by_assignment), (8, 3, 1));
        // A plain member call declares nothing, so no pattern is compiled
        // for it.
        assert!(!line_may_declare(
            Language::Php,
            "        $repo->save();",
            "repo"
        ));
        assert!(!writes_assignment_of(
            "        $this->repo->save();",
            "this->repo",
            "new"
        ));
        assert!(!writes_typed_variable(
            "        $this->repo->save();",
            "repo"
        ));
        assert!(writes_assignment_of("    aaa = new X();", "aa", "new"));
    }

    /// W7-24a1: an ArkTS line is prefiltered as a TypeScript one, since
    /// ArkTS takes TypeScript's patterns: it admits every line a pattern
    /// matches, and no plain assignment the other languages' check admits.
    #[test]
    fn w724a1_arkts_line_prefilter_is_typescripts() {
        let lines = [
            "    const repo = new CartRepository();",
            "    repo=new Repo()",
            "  private repo: CartRepository = new CartRepository();",
            "    const repo = load();",
            "    repo.addToCart(id);",
            "    let repo, other;",
        ];
        let patterns = local_receiver_type_patterns_tagged(Language::ArkTs, "repo");
        for line in lines {
            assert_eq!(
                line_may_declare(Language::ArkTs, line, "repo"),
                line_may_declare(Language::TypeScript, line, "repo"),
                "{line}"
            );
            if patterns.iter().any(|(re, _)| re.is_match(line)) {
                assert!(line_may_declare(Language::ArkTs, line, "repo"), "{line}");
            }
        }
        assert!(!line_may_declare(
            Language::ArkTs,
            "    const repo = load();",
            "repo"
        ));
    }

    #[test]
    fn dart_line_prefilter_admits_every_line_a_pattern_matches() {
        let lines = [
            "    final repo = Repo();",
            "    var repo=Repo.named();",
            "    Repo repo;",
            "    Repo repo = makeRepo();",
            "  void go(Repo repo, int n) {",
            "  void go(Repo repo) {",
            "    repo\u{a0}= Repo();",
            "    repo.save();",
            "    if (repo == Repo()) {}",
            "    final repos = Repo();",
            "    expect(repo, isNotNull);",
        ];
        let patterns = local_receiver_type_patterns_tagged(Language::Dart, "repo");
        assert_eq!(patterns.len(), 2);
        let mut matched = 0;
        for line in lines {
            if patterns.iter().any(|(re, _)| re.is_match(line)) {
                matched += 1;
                assert!(line_may_declare(Language::Dart, line, "repo"), "{line}");
            }
        }
        assert_eq!(matched, 7);
        // A plain member call declares nothing, so no pattern is compiled
        // for it.
        assert!(!line_may_declare(
            Language::Dart,
            "    repo.save();",
            "repo"
        ));
        assert!(writes_before_terminator("    aaa = X();", "aa"));
    }

    /// The receiver scan compiles its patterns only once a line could match
    /// one (W4d end, the A/B's Newtonsoft and gson regressions): for every
    /// language with patterns, a line a pattern matches is admitted, and a
    /// plain member call is not.
    #[test]
    fn every_line_prefilter_admits_every_line_a_receiver_pattern_matches() {
        let cases: &[(Language, &str, &[&str], usize)] = &[
            (
                Language::CSharp,
                "writer",
                &[
                    "    JsonTextWriter writer = new JsonTextWriter(sw);",
                    "    var writer = new JsonTextWriter(sw);",
                    "    List<string> writer;",
                    "  void Go(JsonWriter writer, int n) {",
                    "  void Go(JsonWriter? writer) {",
                    "    Dictionary<string, List<int>> writer = Make();",
                    "    foreach (JProperty writer in props) {",
                    "    foreach (JProperty writer\tin props) {",
                    "    writer.WriteEndObject();",
                    "    if (writer == null) {}",
                    "    writers = new X();",
                ],
                8,
            ),
            (
                Language::Java,
                "list",
                &[
                    "    List<String> list = new ArrayList<>();",
                    "    ArrayList list;",
                    "    String[] list = args;",
                    "  void go(Map<K, V> list, int n) {",
                    "    for (final Item list : items) {",
                    "    for (Item list: items) {",
                    "    list = new ArrayList();",
                    "    list.add(1);",
                    "    lists = new ArrayList();",
                ],
                7,
            ),
            (
                Language::TypeScript,
                "svc",
                &[
                    "  const svc = new UserService();",
                    "  let svc: UserService;",
                    "  function f(svc: Svc) {}",
                    "  svc.save();",
                ],
                3,
            ),
            (
                Language::Python,
                "lg",
                &[
                    "    lg = Logger()",
                    "    lg: Logger = make()",
                    "    lg: \"Logger\" = make()",
                    "    lg = Group.objects.create(name=n)",
                    "    lg.info(1)",
                ],
                4,
            ),
            (
                Language::Kotlin,
                "svc",
                &[
                    "    val svc = Service()",
                    "    fun go(svc: Service) {",
                    "    svc.call()",
                ],
                2,
            ),
            (
                Language::Swift,
                "svc",
                &[
                    "    let svc = Service()",
                    "    var svc: Service",
                    "    svc.call()",
                ],
                2,
            ),
            (
                Language::Rust,
                "conn",
                &[
                    "    let mut conn = Connection::open();",
                    "    let conn: &Pool = pool;",
                    "    let conn: crate::db::Connection = Connection::open();",
                    "    let conn:std::sync::Arc<Pool> = Pool::new();",
                    "    fn go(conn: &mut Connection) {",
                    "    conn.execute();",
                ],
                5,
            ),
            (
                Language::Go,
                "s",
                &[
                    "\ts := &server{",
                    "\tvar s *Server",
                    "func (s *server) Run() {",
                    "\ts Server",
                    "\ts.Run()",
                ],
                4,
            ),
            (
                Language::Ruby,
                "svc",
                &["    svc = Service.new", "    svc.call"],
                1,
            ),
            (
                Language::Scala,
                "svc",
                &[
                    "    val svc = new Service()",
                    "    def go(svc: Service) = 1",
                    "    svc.call()",
                ],
                2,
            ),
            (
                Language::Lua,
                "svc",
                &[
                    "local svc = Service.new()",
                    "local svc = Service()",
                    "svc:call()",
                ],
                2,
            ),
            (
                Language::R,
                "svc",
                &["svc <- Service$new()", "svc = Service$new()", "svc$call()"],
                2,
            ),
            (
                Language::Pascal,
                "svc",
                &[
                    "  svc: TService;",
                    "  svc := TService.Create;",
                    "  svc.Run;",
                ],
                2,
            ),
        ];
        for (language, receiver, lines, expected) in cases {
            let patterns = local_receiver_type_patterns_tagged(*language, &regex_escape(receiver));
            assert!(!patterns.is_empty(), "{language:?}");
            let mut matched = 0;
            for line in *lines {
                if patterns.iter().any(|(re, _)| re.is_match(line)) {
                    matched += 1;
                    assert!(
                        line_may_declare(*language, line, receiver),
                        "{language:?}: {line}"
                    );
                }
            }
            assert_eq!(matched, *expected, "{language:?}");
            // The last line is a plain member call: nothing is compiled for it.
            let call = lines.last().unwrap();
            if *language != Language::CSharp && *language != Language::Java {
                assert!(
                    !line_may_declare(*language, call, receiver),
                    "{language:?}: {call}"
                );
            }
        }
        assert!(!line_may_declare(
            Language::CSharp,
            "    writer.WriteEndObject();",
            "writer"
        ));
        assert!(!line_may_declare(
            Language::Java,
            "    list.add(1);",
            "list"
        ));
    }

    /// The JS-family arm admits only what its two patterns write, a `new`
    /// assignment and an uppercase annotation (W4d end, typescript-large):
    /// the other shapes the generic rule admits compile nothing here.
    #[test]
    fn js_receiver_prefilter_admits_new_assignments_and_annotations_only() {
        for line in [
            "  const svc = new UserService();",
            "  svc =new Svc()",
            "  let svc: UserService;",
            "  function f(svc : Svc) {}",
        ] {
            assert!(
                line_may_declare(Language::TypeScript, line, "svc"),
                "{line}"
            );
        }
        for line in [
            "  use(svc, 1);",
            "  return svc;",
            "  if (svc) {",
            "  svc = other;",
            "  svc <T>()",
            "  const x = { svc: value };",
            "  svc.save();",
        ] {
            assert!(
                !line_may_declare(Language::TypeScript, line, "svc"),
                "{line}"
            );
            assert!(
                !line_may_declare(Language::JavaScript, line, "svc"),
                "{line}"
            );
        }
    }

    /// [`js_declares_name`] finds what the declaration pattern finds, its
    /// name ending where no `[\w$]` follows (upstream #2732; before it,
    /// where `\b` did, W4d end), and [`js_code_binds_name`]'s parameter
    /// reading finds a list naming the name, after an earlier parameter
    /// typed as a function or a generic, but no call's arguments.
    #[test]
    fn js_binding_readers_agree_with_the_patterns_they_replace() {
        let codes = [
            "const x = 1;",
            "let  x\n= 2",
            "var x, y",
            "const { x } = f()",
            "const [x] = g()",
            "constx = 1",
            "myconst x = 1",
            "_let x = 1",
            "const xy = 1",
            "const x$ = 1",
            "const $x = 1",
            "let x$y = 1",
            "var a$var a$var",
            "var a$var, a$var",
            "const\tx\u{85}",
            "const é x",
            "éconst x",
            "let\u{a0}x = 3",
            "  return x;",
            "function f(x) { return x; }",
            "const f = (a, x: number) => a;",
            "const f = (x = 1, ...rest) => x",
            "f(x);",
            "if (x) {",
            "(x): Foo => x",
            "(a: Map<K, V>, x) => 1",
            "(\n  x,\n  y\n) {",
            "( x ) =>",
            "(a = (x), b) => 1",
        ];
        for name in ["x", "x$", "$x", "a$var", "xy"] {
            let n = regex::escape(name);
            // `(?![\w$])`, which `regex` cannot look ahead for, read past the
            // name's group.
            let declared = Regex::new(&format!(r"(?-u:\b)(?:const|let|var)\s+({n})")).unwrap();
            for code in codes {
                let mut expected = false;
                let mut from = 0;
                while let Some(found) = declared.captures_at(code, from) {
                    let end = found.get(1).unwrap().end();
                    from = found.get(0).unwrap().start() + 1;
                    if code.as_bytes().get(end).is_some_and(|&byte| {
                        byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
                    }) {
                        continue;
                    }
                    if !code[end..].trim_start().starts_with([',', ']', '}']) {
                        expected = true;
                        break;
                    }
                    from = end;
                }
                assert_eq!(
                    js_declares_name(code, name),
                    expected,
                    "{name:?} in {code:?}"
                );
            }
        }
        let function = Node {
            start_line: 1,
            end_line: 9,
            ..mk(
                "function:f",
                NodeKind::Function,
                "f",
                "f",
                "a.ts",
                Language::TypeScript,
            )
        };
        let binds = |code: &str, name: &str| {
            js_code_binds_name(name, &function, 9, &SourceFacts::new(Arc::from(code)))
        };
        for (code, name, expected) in [
            ("function f(a: Map<K, V>, x) {", "x", true),
            ("function f(cb: () => void, x = (y) => y) {", "x", true),
            ("const f = (a = (x), b) => 1", "b", true),
            ("(\n  x,\n  y\n) {", "y", true),
            ("(x): Foo => x", "x", true),
            ("f(x);", "x", false),
            ("g(f(x)) => 1", "x", false),
            ("if (x) {", "x", false),
            ("const x$ = 1", "x", false),
            ("const x$ = 1", "x$", true),
            ("(x$) => 1", "x", false),
        ] {
            assert_eq!(binds(code, name), expected, "{name:?} in {code:?}");
        }
    }

    /// [`writes_word`] reads `\b{word}\b` as the `regex` crate does, Unicode
    /// word characters on either side included, without compiling it.
    #[test]
    fn writes_word_reads_a_word_as_the_regex_crate_does() {
        let texts = [
            "db->Get(k);",
            "  auto db = Open();",
            "dbs.size()",
            "my_db.size()",
            "éa.foo",
            "a.fooé",
            "x(a.foo)",
            "a.foo",
            "día = 1;",
            "el día.x()",
            "_día",
            "a.b.c",
            "",
            "  ",
            "αβ γ",
        ];
        for word in ["db", "a.foo", "día", "a.b", "foo", "γ", ""] {
            let pattern = Regex::new(&format!(r"\b{}\b", regex_escape(word))).unwrap();
            for text in texts {
                assert_eq!(
                    writes_word(text, word),
                    pattern.is_match(text),
                    "{word:?} in {text:?}"
                );
            }
        }
    }

    /// Template argument lists nested past three are blanked byte for byte,
    /// and the declarator reads the type a declaration writes at any depth;
    /// brackets that don't pair, and a run cut by `;`, `=` or a bracket, stay.
    #[test]
    fn template_arguments_nested_past_three_are_paired_by_hand() {
        let blanked = |text: &str| cpp_deep_template_arguments_blanked(text).into_owned();
        assert!(matches!(
            cpp_deep_template_arguments_blanked("A<B<C<D>>> x"),
            std::borrow::Cow::Borrowed(_)
        ));
        assert_eq!(blanked("A<B<C<D<E>>>> x"), "A<B<C<D#E#>>> x");
        assert_eq!(blanked("A<B<C<D<E<F>>>>> x"), "A<B<C<D#E#F##>>> x");
        // Unpaired: a `>` closing nothing and a `<` nothing closes.
        assert_eq!(blanked("a<b<c<d<e>>>>> x"), "a<b<c<d#e#>>>> x");
        assert_eq!(
            blanked("f(a < b, A<B<C<D<E>>>> x)"),
            "f(a < b, A<B<C<D#E#>>> x)"
        );
        assert_eq!(blanked("a<b<c<d; e>>>>"), "a<b<c<d; e>>>>");
        // Multi-byte text keeps its bytes and columns.
        assert_eq!(blanked("Größe<B<C<D<É>>>> x"), "Größe<B<C<D#É#>>> x");
        let four = "std::map<int, std::vector<std::pair<int, std::set<Foo>>>>";
        let line = format!("  {four}* const buffer;");
        let read = cpp_declarator_captures(&build_declarator_regex("buffer"), &line);
        assert_eq!(read, Some((format!("{four}* const"), line.len() - 1)));
        let read = cpp_declarator_captures(&build_ascii_declarator_regex("buffer"), &line);
        assert_eq!(read, Some((format!("{four}* const"), line.len() - 1)));
        let sixty = format!("{}Foo{}", "Box<".repeat(60), ">".repeat(60));
        let line = format!("{sixty} b;");
        let read = cpp_declarator_captures(&build_ascii_declarator_regex("b"), &line);
        assert_eq!(read.map(|(declared, _)| declared), Some(sixty));
    }

    /// A declared type keeps its cv-qualifiers and its own ALL-CAPS name, and
    /// loses the annotations after a `*` or `&` (upstream #2536).
    #[test]
    fn a_declarator_type_drops_the_annotations_after_a_pointer() {
        assert_eq!(cpp_declarator_type("Arena* PROTOBUF_NULLABLE"), "Arena*");
        assert_eq!(cpp_declarator_type("Arena* absl_nonnull"), "Arena*");
        assert_eq!(cpp_declarator_type("OS_HANDLE* const"), "OS_HANDLE* const");
        assert_eq!(cpp_declarator_type("Iterator* const"), "Iterator* const");
        assert_eq!(
            cpp_declarator_type("Map<A* NOT_DROPPED>* PROTOBUF_NONNULL*"),
            "Map<A* NOT_DROPPED>* *"
        );
        assert_eq!(cpp_declarator_type("Größe* MY_NULLABLE"), "Größe*");
    }

    /// The C++ receiver scan compiles its declarator and rebinding patterns
    /// only once a line could match them (W4d end, leveldb): every line
    /// either pattern matches is admitted, and the call lines are not.
    #[test]
    fn cpp_receiver_prefilters_admit_every_line_their_patterns_match() {
        let receiver = "db";
        let escaped = regex_escape(receiver);
        let declarator = build_declarator_regex(&escaped);
        let rebinding = CppRebinding::new(&escaped).unwrap();
        let calls = [
            "  db->Get(k);",
            "  if (db != nullptr) {",
            "  x = db.size();",
            "  Use(db, 1);",
        ];
        let lines = [
            "  DB* db = nullptr;",
            "  DB *db;",
            "  std::unique_ptr<DB> db(Open());",
            "  const Options& db = opts;",
            "  ns::Db db;",
            "  auto db = DB::Open(o);",
            "Status Open(const Options& o, DB** dbptr, DB* db) {",
            "  for (const auto& db : dbs) {",
            "  for (DB* db: all) {",
            "  auto& [db, ok] = Open();",
            "  auto [ok, db] = pair;",
            "  Foo::db",
            "  return db;",
            "  Größe db;",
            // Qualifiers and annotations around the name (upstream #2536).
            "  Iterator* const db = x;",
            "  Slice const& db;",
            "  Arena* PROTOBUF_NULLABLE db",
            "  VersionSet* const db GUARDED_BY(mu_);",
            "  T* __restrict db;",
        ];
        let (mut declared, mut rebound) = (0, 0);
        for line in lines.iter().chain(&calls) {
            if declarator.is_match(line) {
                declared += 1;
                assert!(may_declare_cpp_receiver(line, receiver), "{line}");
            }
            if rebinding.rebinds(line) {
                rebound += 1;
                assert!(may_rebind_cpp_receiver(line, receiver), "{line}");
            }
        }
        assert_eq!((declared, rebound), (17, 4));
        // On an ASCII line the ASCII-spelled pattern captures what the Unicode
        // one captures.
        let ascii = build_ascii_declarator_regex(&escaped);
        let templates = [
            "  std::map<int, std::vector<Foo*>> db = make();",
            "  Foo<a=b> db;",
            "  Foo<x{y}> db;",
            "  Foo<x(y)> db;",
            "  Foo<x;y> db;",
            "  const char* const db = \"x\";",
            "\tDB\t*\tdb;",
            "  Foo<\x01~|\x7F> db;",
            "  Foo\x0B<T>\x0C&db",
            "  a::b:: db",
        ];
        for line in lines
            .iter()
            .chain(&calls)
            .chain(&templates)
            .filter(|line| line.is_ascii())
        {
            let capture = |re: &Regex| {
                re.captures(line)
                    .map(|caps| (caps.get(0).unwrap().range(), caps[1].to_string()))
            };
            assert_eq!(capture(&ascii), capture(&declarator), "{line}");
        }
        for call in calls {
            assert!(!may_declare_cpp_receiver(call, receiver), "{call}");
            assert!(!may_rebind_cpp_receiver(call, receiver), "{call}");
        }
    }

    /// [`has_receiver_patterns`] names exactly the languages
    /// [`local_receiver_type_patterns_tagged`] has patterns for.
    #[test]
    fn receiver_patterns_cover_every_language_with_patterns() {
        for language in Language::ALL {
            assert_eq!(
                has_receiver_patterns(language),
                !local_receiver_type_patterns_tagged(language, "x").is_empty(),
                "{language:?}"
            );
        }
    }

    #[test]
    fn infer_local_receiver_type_skips_minified_line() {
        // A >10k-char line is skipped rather than scanned; the real decl on the
        // next line up is still found.
        let long = "x".repeat(10_050);
        let source =
            format!("function f() {{\n  const lg = new Logger();\n  {long}\n  lg.log();\n}}\n");
        let mut fn_node = mk(
            "function:s",
            NodeKind::Function,
            "f",
            "f",
            "a.ts",
            Language::TypeScript,
        );
        fn_node.start_line = 1;
        fn_node.end_line = 6;
        let ctx = Ctx::default()
            .file("a.ts", &source)
            .nodes_in_file("a.ts", vec![fn_node]);
        let r = refv("lg.log", EdgeKind::Calls, "a.ts", Language::TypeScript, 4);
        assert_eq!(
            infer_local_receiver_type("lg", &r, &ctx).as_deref(),
            Some("Logger")
        );
    }

    #[test]
    fn enclosing_scope_start_line_defaults_and_tightens() {
        // No enclosing function → default 1. With one enclosing method spanning
        // the call, its start line is returned.
        let ctx = Ctx::default();
        let r = refv("lg.log", EdgeKind::Calls, "a.ts", Language::TypeScript, 5);
        assert_eq!(enclosing_scope_start_line(&r, &ctx), 1);

        let mut m = mk(
            "method:x",
            NodeKind::Method,
            "run",
            "C::run",
            "a.ts",
            Language::TypeScript,
        );
        m.start_line = 3;
        m.end_line = 9;
        // A function in another language is ignored.
        let mut other = mk(
            "function:o",
            NodeKind::Function,
            "o",
            "o",
            "a.ts",
            Language::Python,
        );
        other.start_line = 1;
        other.end_line = 20;
        let ctx = Ctx::default().nodes_in_file("a.ts", vec![m, other]);
        assert_eq!(enclosing_scope_start_line(&r, &ctx), 3);
    }

    #[test]
    fn enclosing_scope_start_line_uses_start_when_end_line_zero() {
        // A node with end_line == 0 falls back to start_line for its span; a
        // single-line function whose start == the call line still encloses it.
        let mut m = mk(
            "method:x",
            NodeKind::Method,
            "run",
            "C::run",
            "a.ts",
            Language::TypeScript,
        );
        m.start_line = 5;
        m.end_line = 0;
        let ctx = Ctx::default().nodes_in_file("a.ts", vec![m]);
        let r = refv("lg.log", EdgeKind::Calls, "a.ts", Language::TypeScript, 5);
        assert_eq!(enclosing_scope_start_line(&r, &ctx), 5);
    }

    #[test]
    fn lua_and_r_separator_reject_bad_shapes() {
        // Empty receiver / method reject.
        assert_eq!(match_lua_colon_call(":log"), None);
        assert_eq!(match_lua_colon_call("lg:"), None);
        // Illegal receiver char.
        assert_eq!(match_lua_colon_call("l-g:log"), None);
        // Non-word method.
        assert_eq!(match_lua_colon_call("lg:lo g"), None);
        // No colon.
        assert_eq!(match_lua_colon_call("lglog"), None);

        assert_eq!(match_r_dollar_call("$log"), None);
        assert_eq!(match_r_dollar_call("lg$"), None);
        assert_eq!(match_r_dollar_call("l-g$log"), None);
        assert_eq!(match_r_dollar_call("lg$lo g"), None);
        assert_eq!(match_r_dollar_call("lglog"), None);
    }

    #[test]
    fn is_inferable_receiver_call_shapes() {
        assert!(is_inferable_receiver_call("lg.log", Language::TypeScript));
        assert!(is_inferable_receiver_call("lg:log", Language::Lua));
        assert!(is_inferable_receiver_call("lg$log", Language::R));
        // Colon-call `Class::method` is not inferable.
        assert!(!is_inferable_receiver_call("Foo::log", Language::Rust));
        // Lua separator not inferable outside Lua/Luau.
        assert!(!is_inferable_receiver_call("lg:log", Language::Rust));
        // R separator not inferable outside R.
        assert!(!is_inferable_receiver_call("lg$log", Language::TypeScript));
    }

    // ---- Nested-local lexical reachability (#1230 / upstream c472cfb) -------

    /// `report_missing` (lines 5-8) calls `join`, but the ONLY project `join`
    /// is nested inside `format_fields` (lines 1-3) — lexically unreachable.
    fn nested_local_ctx() -> Ctx {
        let outer = {
            let mut n = mk(
                "function:format_fields",
                NodeKind::Function,
                "format_fields",
                "format_fields",
                "src/repro.py",
                Language::Python,
            );
            n.start_line = 1;
            n.end_line = 3;
            n
        };
        let nested = {
            let mut n = mk(
                "function:join",
                NodeKind::Function,
                "join",
                "format_fields::join",
                "src/repro.py",
                Language::Python,
            );
            n.start_line = 2;
            n.end_line = 3;
            n
        };
        let caller = {
            let mut n = mk(
                "function:report_missing",
                NodeKind::Function,
                "report_missing",
                "report_missing",
                "src/repro.py",
                Language::Python,
            );
            n.start_line = 5;
            n.end_line = 8;
            n
        };
        Ctx::default()
            .name("join", vec![nested.clone()])
            .qualified("format_fields", vec![outer.clone()])
            .nodes_in_file("src/repro.py", vec![outer, nested, caller])
    }

    #[test]
    fn nested_local_is_unreachable_from_another_function() {
        let ctx = nested_local_ctx();
        let reference = refv("join", EdgeKind::Calls, "src/repro.py", Language::Python, 6);
        assert_eq!(
            match_by_exact_name(&reference, &ctx),
            None,
            "a `join` nested in format_fields must NOT resolve from report_missing"
        );
    }

    #[test]
    fn nested_local_resolves_from_inside_its_container() {
        let ctx = nested_local_ctx();
        let reference = refv("join", EdgeKind::Calls, "src/repro.py", Language::Python, 3);
        let resolved = match_by_exact_name(&reference, &ctx).expect("reachable from inside");
        assert_eq!(resolved.target_node_id, "function:join");
    }

    #[test]
    fn nested_local_is_unreachable_from_another_file() {
        let ctx = nested_local_ctx();
        let reference = refv("join", EdgeKind::Calls, "src/other.py", Language::Python, 2);
        assert_eq!(
            match_by_exact_name(&reference, &ctx),
            None,
            "a nested local is never reachable from a different file"
        );
    }

    #[test]
    fn class_member_candidate_is_not_scope_filtered() {
        let cls = {
            let mut n = mk(
                "class:Fmt",
                NodeKind::Class,
                "Fmt",
                "Fmt",
                "src/fmt.py",
                Language::Python,
            );
            n.start_line = 1;
            n.end_line = 6;
            n
        };
        let member = {
            let mut n = mk(
                "function:join",
                NodeKind::Function,
                "join",
                "Fmt::join",
                "src/fmt.py",
                Language::Python,
            );
            n.start_line = 2;
            n.end_line = 3;
            n
        };
        let ctx = Ctx::default()
            .name("join", vec![member.clone()])
            .qualified("Fmt", vec![cls.clone()])
            .nodes_in_file("src/fmt.py", vec![cls, member]);
        let reference = refv("join", EdgeKind::Calls, "src/other.py", Language::Python, 9);
        let resolved = match_by_exact_name(&reference, &ctx).expect("class members stay reachable");
        assert_eq!(resolved.target_node_id, "function:join");
    }

    #[test]
    fn top_level_and_unparented_candidates_are_not_scope_filtered() {
        let top = mk(
            "function:helper",
            NodeKind::Function,
            "helper",
            "helper",
            "src/top.py",
            Language::Python,
        );
        let ctx = Ctx::default()
            .name("helper", vec![top.clone()])
            .nodes_in_file("src/top.py", vec![top]);
        let reference = refv(
            "helper",
            EdgeKind::Calls,
            "src/other.py",
            Language::Python,
            3,
        );
        assert_eq!(
            match_by_exact_name(&reference, &ctx)
                .expect("top-level symbol stays reachable")
                .target_node_id,
            "function:helper"
        );

        // A C++ namespace prefix has no node, so the qualified name still holds
        // `::` but no container resolves — the candidate must survive.
        let ns_fn = mk(
            "function:emit",
            NodeKind::Function,
            "emit",
            "sim::emit",
            "src/sim.cpp",
            Language::Cpp,
        );
        let ns_ctx = Ctx::default()
            .name("emit", vec![ns_fn.clone()])
            .nodes_in_file("src/sim.cpp", vec![ns_fn]);
        let ns_ref = refv("emit", EdgeKind::Calls, "src/use.cpp", Language::Cpp, 4);
        assert_eq!(
            match_by_exact_name(&ns_ref, &ns_ctx)
                .expect("namespace-prefixed symbol stays reachable")
                .target_node_id,
            "function:emit"
        );
    }

    // ---- Tier 2 item 4: dotted receiver refs vs the file-path strategy ------

    #[test]
    fn dotted_receiver_ref_is_not_treated_as_a_file_path() {
        // `has_short_extension("mailer.send")` is TRUE (a 4-char alphanumeric
        // tail), so item 4's rewritten refs now reach `match_by_file_path` first.
        // It must still decline: the lookup key is the WHOLE dotted name, which
        // no file node carries — a decoy `send` file node must not be adopted.
        let decoy = mk(
            "file:send",
            NodeKind::File,
            "send",
            "src/send.ts",
            "src/send.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default()
            .name("send", vec![decoy.clone()])
            .name("mailer.send", vec![]);
        let r = refv(
            "mailer.send",
            EdgeKind::Calls,
            "src/mail.ts",
            Language::TypeScript,
            4,
        );
        assert!(
            match_by_file_path(&r, &ctx).is_none(),
            "a dotted receiver ref must not resolve as a file path"
        );

        // End to end through `match_reference`: the same ref resolves by the
        // method strategies, never with `ResolvedBy::FilePath`.
        let mailer = mk(
            "class:mailer",
            NodeKind::Class,
            "Mailer",
            "Mailer",
            "src/mail.ts",
            Language::TypeScript,
        );
        let send = mk(
            "method:send",
            NodeKind::Method,
            "send",
            "Mailer::send",
            "src/mail.ts",
            Language::TypeScript,
        );
        let full = Ctx::default()
            .name("send", vec![decoy, send.clone()])
            .name("Mailer", vec![mailer])
            .nodes_in_file("src/mail.ts", vec![send]);
        let resolved = match_reference(&r, &full).expect("dotted receiver still resolves");
        assert_ne!(
            resolved.resolved_by,
            ResolvedBy::FilePath,
            "a dotted receiver ref must not be resolved by the file-path strategy"
        );
        assert_eq!(resolved.target_node_id, "method:send");
    }

    // ---- Tier 2 item 5: inferred-type visibility at the call site (#1566) ---

    /// A file declaring `class Map { <method> }` plus a lone project method of
    /// that name, and a local `const m = new Map(); m.<method>()` in
    /// `main.ts`. `bind_in_main` controls whether `Map` is visible at the call
    /// site (same-file declaration), which is exactly what the gate reads.
    fn builtin_hijack_ctx(method: &str, owner: &str, bind_in_main: bool) -> Ctx {
        let map_class = mk(
            "class:map",
            NodeKind::Class,
            "Map",
            "Map",
            "src/other.ts",
            Language::TypeScript,
        );
        let target = mk(
            "method:target",
            NodeKind::Method,
            method,
            &format!("{owner}::{method}"),
            "src/other.ts",
            Language::TypeScript,
        );
        let mut caller = mk(
            "function:useBuiltin",
            NodeKind::Function,
            "useBuiltin",
            "useBuiltin",
            "src/main.ts",
            Language::TypeScript,
        );
        caller.start_line = 1;
        caller.end_line = 4;
        let mut in_main = vec![caller];
        if bind_in_main {
            let mut shadow = map_class.clone();
            shadow.id = "class:map-main".to_string();
            shadow.file_path = "src/main.ts".to_string();
            in_main.push(shadow);
        }
        Ctx::default()
            .file(
                "src/main.ts",
                "function useBuiltin() {\n  const m = new Map<string, string>();\n  m.MEMBER();\n}\n",
            )
            .nodes_in_file("src/main.ts", in_main)
            .name("Map", vec![map_class])
            .name(method, vec![target])
    }

    fn builtin_hijack_ref(method: &str) -> RefView {
        refv(
            &format!("m.{method}"),
            EdgeKind::Calls,
            "src/main.ts",
            Language::TypeScript,
            3,
        )
    }

    #[test]
    fn unimported_project_class_does_not_hijack_builtin() {
        // Given a built-in `Map` in main.ts and an UNIMPORTED project
        // `class Map { get() }` in other.ts,
        // When the call `m.get("a")` resolves,
        // Then nothing binds — today the TYPED path SUCCEEDS at 0.9 on a flatly
        // wrong edge, which is why the gate must sit before typed resolution.
        let ctx = builtin_hijack_ctx("get", "Map", false);
        let landed = match_method_call(&builtin_hijack_ref("get"), &ctx);
        assert!(
            landed.is_none(),
            "an unbound inferred type must not resolve its method, got: {:?}",
            landed.map(|r| (r.target_node_id, r.resolved_by, r.confidence))
        );
    }

    #[test]
    fn unimported_project_class_without_the_method_does_not_fall_through() {
        // The mirror: the unimported project `Map` has no `get`, so typed
        // resolution FAILS and Strategy 3 would adopt a unique `Decoy::get`
        // at 0.7. The gate refuses before either runs.
        let ctx = builtin_hijack_ctx("get", "Decoy", false);
        let landed = match_method_call(&builtin_hijack_ref("get"), &ctx);
        assert!(
            landed.is_none(),
            "an unbound inferred type must not fall through to Strategy 3, got: {:?}",
            landed.map(|r| (r.target_node_id, r.resolved_by, r.confidence))
        );
    }

    #[test]
    fn same_file_project_map_still_resolves() {
        // V5 — a project `class Map` declared in the CALLING file shadows the
        // built-in, so the receiver type IS bound and the edge must be kept.
        let ctx = builtin_hijack_ctx("get", "Map", true);
        let res =
            match_method_call(&builtin_hijack_ref("get"), &ctx).expect("same-file Map is bound");
        assert_eq!(res.target_node_id, "method:target");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn imported_project_map_still_resolves() {
        // V1 — a named import binds `Map` at the call site.
        let ctx = builtin_hijack_ctx("get", "Map", false).import(
            "src/main.ts",
            vec![ImportMapping {
                local_name: "Map".to_string(),
                exported_name: "Map".to_string(),
                source: "./other".to_string(),
                is_default: false,
                is_namespace: false,
            }],
        );
        let res =
            match_method_call(&builtin_hijack_ref("get"), &ctx).expect("imported Map is bound");
        assert_eq!(res.target_node_id, "method:target");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn barrel_imported_project_map_still_resolves() {
        // V4 — a barrel re-export. The predicate reads the IMPORTING file's
        // `local_name`, so it never has to resolve the specifier.
        let ctx = builtin_hijack_ctx("get", "Map", false).import(
            "src/main.ts",
            vec![ImportMapping {
                local_name: "Map".to_string(),
                exported_name: "Map".to_string(),
                source: "./barrel".to_string(),
                is_default: false,
                is_namespace: false,
            }],
        );
        let res = match_method_call(&builtin_hijack_ref("get"), &ctx).expect("barrel Map is bound");
        assert_eq!(res.target_node_id, "method:target");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    /// C1/C2 — a receiver typed to a same-file PROJECT class `Real`.
    /// `Real::poke` exists; `absentOnReal` does not, but a unique `Decoy` has it.
    fn project_typed_receiver_ctx() -> Ctx {
        let real = mk(
            "class:real",
            NodeKind::Class,
            "Real",
            "Real",
            "src/main.ts",
            Language::TypeScript,
        );
        let poke = mk(
            "method:poke",
            NodeKind::Method,
            "poke",
            "Real::poke",
            "src/main.ts",
            Language::TypeScript,
        );
        let absent = mk(
            "method:absent",
            NodeKind::Method,
            "absentOnReal",
            "Decoy::absentOnReal",
            "src/decoy.ts",
            Language::TypeScript,
        );
        let mut caller = mk(
            "function:use",
            NodeKind::Function,
            "use",
            "use",
            "src/main.ts",
            Language::TypeScript,
        );
        caller.start_line = 1;
        caller.end_line = 4;
        Ctx::default()
            .file(
                "src/main.ts",
                "function use() {\n  const real = new Real();\n  real.poke();\n}\n",
            )
            .nodes_in_file("src/main.ts", vec![real.clone(), poke.clone(), caller])
            .name("Real", vec![real])
            .name("poke", vec![poke])
            .name("absentOnReal", vec![absent])
    }

    #[test]
    fn project_typed_receiver_still_resolves() {
        // C1 — the inferred `Real` is declared in this file, so it is bound and
        // typed resolution proceeds exactly as today.
        let ctx = project_typed_receiver_ctx();
        let r = refv(
            "real.poke",
            EdgeKind::Calls,
            "src/main.ts",
            Language::TypeScript,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("project-typed receiver resolves");
        assert_eq!(res.target_node_id, "method:poke");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    #[test]
    fn absent_method_on_project_type_still_falls_through() {
        // C2 — the type is BOUND but lacks the method, so Strategy 3's guess is
        // reached unchanged. The gate keys on binding, not on method existence.
        // The receiver MUST stay `real`, not `r`: `split_camel_case` drops
        // single-character words, so `r` overlaps nothing and Strategy 3's
        // single-candidate branch would refuse — deleting this test's coverage
        // rather than exercising it. `real` overlaps `Real` in
        // `Decoy::absentOnReal`. The shared fixture declares the same spelling,
        // so all three sites move together or inference declines for the other
        // consumer.
        let ctx = project_typed_receiver_ctx();
        let r = refv(
            "real.absentOnReal",
            EdgeKind::Calls,
            "src/main.ts",
            Language::TypeScript,
            3,
        );
        let res = match_method_call(&r, &ctx).expect("bound type still falls through");
        assert_eq!(res.target_node_id, "method:absent");
        assert!((res.confidence - 0.7).abs() < 1e-9);
    }

    #[test]
    fn go_same_package_receiver_still_resolves() {
        // V3 — Go makes a same-package type in ANOTHER file visible with no
        // import statement at all, so "bound = same-file or imported"
        // under-approximates there. The ESM-only scope is what keeps this edge.
        let thing = mk(
            "struct:thing",
            NodeKind::Struct,
            "Thing",
            "Thing",
            "b.go",
            Language::Go,
        );
        let ping = mk(
            "method:ping",
            NodeKind::Method,
            "Ping",
            "Thing::Ping",
            "b.go",
            Language::Go,
        );
        let mut caller = mk(
            "function:run",
            NodeKind::Function,
            "run",
            "run",
            "a.go",
            Language::Go,
        );
        caller.start_line = 1;
        caller.end_line = 4;
        let ctx = Ctx::default()
            .file("a.go", "func run() {\n\tvar t Thing\n\tt.Ping()\n}\n")
            .nodes_in_file("a.go", vec![caller])
            .name("Thing", vec![thing])
            .name("Ping", vec![ping]);
        let r = refv("t.Ping", EdgeKind::Calls, "a.go", Language::Go, 3);
        let res = match_method_call(&r, &ctx).expect("go same-package receiver resolves");
        assert_eq!(res.target_node_id, "method:ping");
        assert!((res.confidence - 0.9).abs() < 1e-9);
    }

    // ---- Tier 2 item 5: class-field receiver inference (§2.2b) --------------

    /// A class whose FIELD is initialized to a project class, with the call in a
    /// later method — the shape item 4's rewrite produces and that the
    /// function-scope backward scan structurally cannot reach. `with_wrong` adds a
    /// competing `Wrong::doThing`; without it the name is unique project-wide and
    /// Strategy 3 takes its single-candidate shortcut instead of overlap scoring.
    fn class_field_receiver_ctx(
        source: &str,
        field_line: i64,
        sibling: Option<Node>,
        with_wrong: bool,
    ) -> Ctx {
        let mut holder = mk(
            "class:c",
            NodeKind::Class,
            "C",
            "C",
            "src/main.ts",
            Language::TypeScript,
        );
        holder.start_line = 1;
        holder.end_line = source.split('\n').count() as i64;
        let mut field = mk(
            "property:conn",
            NodeKind::Property,
            "conn",
            "C::conn",
            "src/main.ts",
            Language::TypeScript,
        );
        field.start_line = field_line;
        field.end_line = field_line;
        let right = mk(
            "class:right",
            NodeKind::Class,
            "Right",
            "Right",
            "src/dep.ts",
            Language::TypeScript,
        );
        let do_thing = mk(
            "method:right-doThing",
            NodeKind::Method,
            "doThing",
            "Right::doThing",
            "src/dep.ts",
            Language::TypeScript,
        );
        let mut members = vec![holder, field];
        if let Some(sibling) = sibling {
            members.push(sibling);
        }
        let wrong = mk(
            "class:wrong",
            NodeKind::Class,
            "Wrong",
            "Wrong",
            "src/dep.ts",
            Language::TypeScript,
        );
        let mut do_thing_targets = vec![do_thing.clone()];
        if with_wrong {
            do_thing_targets.push(mk(
                "method:wrong-doThing",
                NodeKind::Method,
                "doThing",
                "Wrong::doThing",
                "src/dep.ts",
                Language::TypeScript,
            ));
        }
        // BOTH types are bound at the call site. Binding `Wrong` too is what makes
        // the no-leak control meaningful: were inference to reach a sibling
        // method's `new Wrong()`, the visibility gate would PERMIT it, so the
        // assertion — not the gate — is what catches the leak.
        Ctx::default()
            .file("src/main.ts", source)
            .nodes_in_file("src/main.ts", members)
            .nodes_in_file("src/dep.ts", vec![do_thing, right.clone()])
            .name("Right", vec![right])
            .name("Wrong", vec![wrong])
            .name("doThing", do_thing_targets)
            .imports_type("src/main.ts", "Right")
            .imports_type("src/main.ts", "Wrong")
    }

    #[test]
    fn class_field_project_receiver_resolves_by_type() {
        // Given `private conn = new Right()` as a class FIELD and
        // `conn.doThing()` inside a method,
        // When resolution runs,
        // Then the edge comes from TYPED resolution at 0.9, not a Strategy 3
        // guess at 0.7 — asserting the confidence is what proves inference ran.
        let source = concat!(
            "export class C {\n",
            "  private conn = new Right();\n",
            "\n",
            "  second(): void {\n",
            "    this.conn.doThing();\n",
            "  }\n",
            "}\n",
        );
        let mut second = mk(
            "method:second",
            NodeKind::Method,
            "second",
            "C::second",
            "src/main.ts",
            Language::TypeScript,
        );
        second.start_line = 4;
        second.end_line = 6;
        let ctx = class_field_receiver_ctx(source, 2, Some(second), false);
        let r = refv(
            "conn.doThing",
            EdgeKind::Calls,
            "src/main.ts",
            Language::TypeScript,
            5,
        );
        let res = match_method_call(&r, &ctx).expect("class-field receiver resolves");
        assert_eq!(res.target_node_id, "method:right-doThing");
        assert_eq!(res.resolved_by, ResolvedBy::InstanceMethod);
        assert!(
            (res.confidence - 0.9).abs() < 1e-9,
            "must be typed resolution (0.9), not a Strategy 3 guess: {}",
            res.confidence
        );
    }

    #[test]
    fn class_field_inference_does_not_leak_sibling_method_local() {
        // The falsifier for the rejected widened-window design: the backward
        // scan takes the NEAREST match ABOVE the call, so a class-wide window
        // scanned back from line 12 would hit the sibling method's
        // `const conn = new Wrong()` at line 7 and infer `Wrong`. Reading only
        // the field node's OWN line cannot leak, because it never looks at a
        // line inside any method body.
        let source = concat!(
            "export class C {\n",
            "  private conn = new Right();\n",
            "\n",
            "  first(): void {\n",
            "    const conn = new Wrong();\n",
            "    conn.doThing();\n",
            "  }\n",
            "\n",
            "  second(): void {\n",
            "    this.conn.doThing();\n",
            "  }\n",
            "}\n",
        );
        let mut second = mk(
            "method:second",
            NodeKind::Method,
            "second",
            "C::second",
            "src/main.ts",
            Language::TypeScript,
        );
        second.start_line = 9;
        second.end_line = 11;
        let ctx = class_field_receiver_ctx(source, 2, Some(second), true);
        let r = refv(
            "conn.doThing",
            EdgeKind::Calls,
            "src/main.ts",
            Language::TypeScript,
            10,
        );
        // Asserted as a pure NEGATIVE so it holds both before the fix (where the
        // ref resolves to nothing) and after (where it reaches `Right::doThing`).
        let landed = match_method_call(&r, &ctx).map(|res| res.target_node_id);
        assert_ne!(
            landed.as_deref(),
            Some("method:wrong-doThing"),
            "field inference must not read a sibling method's local declaration"
        );
    }

    // ---- Tier 2 item 6: kind eligibility (#1537/#1536) ---------------------

    #[test]
    fn import_does_not_bind_a_type_member() {
        // `import * as path from 'node:path'` must not bind to some class's
        // `path` PROPERTY — a type member is not importable on its own.
        let prop = mk(
            "property:path",
            NodeKind::Property,
            "path",
            "Request::path",
            "src/types.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("path", vec![prop]);
        let r = refv(
            "path",
            EdgeKind::Imports,
            "src/run.ts",
            Language::TypeScript,
            1,
        );
        let landed = match_by_exact_name(&r, &ctx);
        assert!(
            landed.is_none(),
            "an imports ref must not bind a property, got: {:?}",
            landed.map(|res| res.target_node_id)
        );
    }

    #[test]
    fn import_does_not_bind_a_same_named_function() {
        // 6f — a `function` IS an importable kind, so the kind gate permits it
        // and only import LOCALITY can refuse: `node:path` lives outside the
        // repository, so no in-repo `path` is its referent. Both halves are
        // asserted here so neither gate alone satisfies the test.
        let helper = mk(
            "function:path",
            NodeKind::Function,
            "path",
            "path",
            "src/helpers.ts",
            Language::TypeScript,
        );
        assert!(
            crate::types::is_importable_kind(NodeKind::Function),
            "a function is importable — this case needs the locality gate, not the kind gate"
        );
        let ctx = Ctx::default().name("path", vec![helper]);
        let r = refv(
            "path",
            EdgeKind::Imports,
            "src/run.ts",
            Language::TypeScript,
            1,
        );
        // Locality is decided in the resolver over the file's import mappings, so
        // the end-to-end refusal is asserted by the `esm_import` fixture test.
        // Here the kind gate must at least NOT be what refuses it.
        assert!(
            match_by_exact_name(&r, &ctx).is_some(),
            "the kind gate must permit an importable kind; locality owns this refusal"
        );
    }

    #[test]
    fn out_of_repo_supertype_does_not_bind_enum_member() {
        // 6b — `impl Error for MapperError` where `std::error::Error` is
        // out-of-repo must not bind the enum's own `Error` VARIANT.
        let member = mk(
            "enum_member:Error",
            NodeKind::EnumMember,
            "Error",
            "MapperError::Error",
            "src/lib.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("Error", vec![member]);
        let r = refv(
            "Error",
            EdgeKind::Implements,
            "src/lib.rs",
            Language::Rust,
            8,
        );
        let landed = match_by_exact_name(&r, &ctx);
        assert!(
            landed.is_none(),
            "an implements ref must not bind an enum member, got: {:?}",
            landed.map(|res| res.target_node_id)
        );
    }

    #[test]
    fn in_repo_trait_still_implements() {
        // 6d control — a real in-repo trait target must keep its edge, and the
        // pre-ranking filter is what lets it OUTRANK a same-named enum member
        // rather than merely surviving.
        let member = mk(
            "enum_member:Error",
            NodeKind::EnumMember,
            "Error",
            "MapperError::Error",
            "src/lib.rs",
            Language::Rust,
        );
        let trait_node = mk(
            "trait:Error",
            NodeKind::Trait,
            "Error",
            "Error",
            "src/ports.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("Error", vec![member, trait_node]);
        let r = refv(
            "Error",
            EdgeKind::Implements,
            "src/lib.rs",
            Language::Rust,
            8,
        );
        let res = match_by_exact_name(&r, &ctx).expect("in-repo trait still resolves");
        assert_eq!(
            res.target_node_id, "trait:Error",
            "the legal supertype must outrank the same-named enum member"
        );
    }

    #[test]
    fn kind_filter_does_not_reach_the_single_candidate_shortcut() {
        // Measured on this repo: a GDScript `extends Node` had two same-named
        // rivals — an `enum_member Node` and a cross-language Rust `struct Node` —
        // and `find_best_match` declined both (the −80 cross-language penalty
        // sinks every score below the −1.0 floor). The single-candidate branch
        // counts after the filters, so the struct the kind filter leaves reaches
        // it, and must be declined there: GDScript has no code family, so the
        // language gate after the pipeline would let the edge through.
        let member = mk(
            "enum_member:Node",
            NodeKind::EnumMember,
            "Node",
            "Command::Node",
            "src/main.rs",
            Language::Rust,
        );
        let strukt = mk(
            "struct:Node",
            NodeKind::Struct,
            "Node",
            "Node",
            "src/types.rs",
            Language::Rust,
        );
        let ctx = Ctx::default().name("Node", vec![member, strukt]);
        let r = refv(
            "Node",
            EdgeKind::Extends,
            "fixtures/godot/effect_manager.gd",
            Language::Gdscript,
            1,
        );
        let landed = match_by_exact_name(&r, &ctx);
        assert!(
            landed.is_none(),
            "a cross-language ambiguous supertype must stay unresolved, got: {:?}",
            landed.map(|res| (res.target_node_id, res.confidence))
        );
    }

    #[test]
    fn class_implements_object_type_alias() {
        // Gate 1's `TypeAlias` allowance is pinned as KEPT, not merely permitted:
        // a TS class implementing an object type alias is a real edge.
        let alias = mk(
            "type_alias:Shape",
            NodeKind::TypeAlias,
            "Shape",
            "Shape",
            "src/shape.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default().name("Shape", vec![alias]);
        let r = refv(
            "Shape",
            EdgeKind::Implements,
            "src/box.ts",
            Language::TypeScript,
            2,
        );
        let res = match_by_exact_name(&r, &ctx).expect("type alias is a legal supertype");
        assert_eq!(res.target_node_id, "type_alias:Shape");
    }

    // ================= v1.6.1 gate ports ======================================

    fn at_column(
        name: &str,
        kind: EdgeKind,
        path: &str,
        lang: Language,
        line: i64,
        column: i64,
    ) -> RefView {
        let mut reference = refv(name, kind, path, lang, line);
        reference.column = column;
        reference
    }

    #[test]
    fn no_receiver_on_line_reads_the_name_or_its_first_call() {
        let source = "        AssertValid();\n        this.Check();\n        Easing.Linear\n    .Select(x => x)\n        var t = TestContext.Current;\n        Foo.\tCall(token);\n        x = $call(1); Call(2);\n";
        let ctx = Ctx::default().file("A.cs", source);
        let none = |name: &str, line: i64, column: i64| {
            has_no_receiver_on_line(
                &at_column(
                    name,
                    EdgeKind::Calls,
                    "A.cs",
                    Language::CSharp,
                    line,
                    column,
                ),
                &ctx,
            )
        };
        assert!(none("AssertValid", 1, 8));
        assert!(!none("Check", 2, 13), "`this.` is a receiver");
        assert!(none("Easing", 3, 8));
        assert!(none("easing", 3, 8), "read case-insensitively");
        assert!(!none("Select", 4, 0), "the name is on the line after a `.`");
        assert!(none("TestContext", 5, 27), "a column at the name's end");
        assert!(
            !none("Call", 6, 0),
            "the first `Call(` follows a `.` and blanks"
        );
        assert!(none("Call", 7, 0), "`$call(` is no call of `Call`");
        assert!(
            !none("Missing", 1, 0),
            "a name off its line is a chain link"
        );
    }

    #[test]
    fn receiver_less_call_reads_the_call_site_line() {
        let source = "serialize(x);\nthis.serialize(x);\n  return helper();\nobj.helper();\nx = helper ();\nfinish\n  ();\nnew Foo();\nxreturn helper();\n";
        let ctx = Ctx::default().file("a.ts", source);
        let bare = |name: &str, line: i64, column: i64| {
            is_bare_js_call(
                &at_column(
                    name,
                    EdgeKind::Calls,
                    "a.ts",
                    Language::TypeScript,
                    line,
                    column,
                ),
                &ctx,
            )
        };
        assert!(bare("serialize", 1, 0));
        assert!(!bare("serialize", 2, 5), "this.serialize has a receiver");
        assert!(bare("helper", 3, 9), "a keyword opens an expression");
        assert!(!bare("helper", 4, 4), "obj.helper has a receiver");
        assert!(bare("helper", 5, 4), "an operator precedes a bare call");
        assert!(bare("finish", 6, 0), "ASI never splits `finish\\n()`");
        assert!(bare("Foo", 8, 4), "`new` is a bare-call keyword");
        assert!(
            !bare("helper", 9, 8),
            "a word that merely ends in a keyword is not one"
        );
        assert!(
            !bare("serialize", 1, 1),
            "the name must start at the column"
        );
        // Go shares the check, with its own statement keywords.
        let go = Ctx::default().file("m.go", "\tgo work()\n\tp.work()\n");
        assert!(is_bare_go_call(
            &at_column("work", EdgeKind::Calls, "m.go", Language::Go, 1, 4),
            &go
        ));
        assert!(!is_bare_go_call(
            &at_column("work", EdgeKind::Calls, "m.go", Language::Go, 2, 3),
            &go
        ));
        // Only `calls` refs, and only the owning language family.
        assert!(!is_bare_js_call(
            &at_column(
                "serialize",
                EdgeKind::References,
                "a.ts",
                Language::TypeScript,
                1,
                0
            ),
            &ctx
        ));
        assert!(!is_bare_go_call(
            &at_column(
                "serialize",
                EdgeKind::Calls,
                "a.ts",
                Language::TypeScript,
                1,
                0
            ),
            &ctx
        ));
    }

    // ====== KEEP-RUST P15 — Rust calls that lost their receiver ======

    #[test]
    fn rust_call_shape_reads_bare_and_dropped_receiver_calls() {
        let source = "    join(x);\n    parse::<u8>(s);\n    root().join(x);\n    root()\n        .join(x);\n    joined(x);\n    root().joined(x);\n    0..len();\n    root().collect::<Vec<_>>(x);\n";
        let ctx = Ctx::default().file("src/a.rs", source);
        let shape = |name: &str, line: i64, column: i64| {
            rust_call_shape(
                &at_column(
                    name,
                    EdgeKind::Calls,
                    "src/a.rs",
                    Language::Rust,
                    line,
                    column,
                ),
                &ctx,
            )
        };
        assert_eq!(shape("join", 1, 4), Some(RustCallShape::Bare));
        assert_eq!(
            shape("parse", 2, 4),
            Some(RustCallShape::Bare),
            "a turbofish still opens a bare call"
        );
        assert_eq!(
            shape("join", 3, 4),
            Some(RustCallShape::Method),
            "root().join dropped its receiver"
        );
        assert_eq!(
            shape("join", 4, 4),
            Some(RustCallShape::Method),
            "the `.join(` may sit on a later line"
        );
        assert_eq!(shape("join", 6, 4), None, "`joined(` is another name");
        assert_eq!(shape("join", 7, 4), None, "`.joined(` is not `.join(`");
        assert_eq!(
            shape("len", 8, 7),
            Some(RustCallShape::Bare),
            "a range end is a bare call"
        );
        assert_eq!(
            shape("collect", 9, 4),
            Some(RustCallShape::Method),
            "a turbofish after a dropped receiver"
        );
        assert_eq!(shape("join", 1, 400), None, "a column past the line end");
        assert_eq!(shape("join", 99, 0), None, "a line past the file end");
        // Only Rust `calls` refs whose name has no `.` / `::`, and only with source.
        let unknown = |name: &str, kind: EdgeKind, path: &str, lang: Language| {
            rust_call_shape(&at_column(name, kind, path, lang, 1, 4), &ctx)
        };
        assert_eq!(
            unknown("join", EdgeKind::References, "src/a.rs", Language::Rust),
            None
        );
        assert_eq!(
            unknown("p.join", EdgeKind::Calls, "src/a.rs", Language::Rust),
            None
        );
        assert_eq!(
            unknown("a::join", EdgeKind::Calls, "src/a.rs", Language::Rust),
            None
        );
        assert_eq!(
            unknown("join", EdgeKind::Calls, "src/missing.rs", Language::Rust),
            None
        );
        assert_eq!(
            unknown("join", EdgeKind::Calls, "src/a.rs", Language::TypeScript),
            None
        );
    }

    #[test]
    fn rust_receiver_gates_narrow_exact_name_candidates() {
        // The trailing `use` brings `util.rs`'s `helper` into scope: another
        // file's function is reached only through one (upstream #2214).
        let source = "fn f() {\n    root().join(x);\n    store().nodes_by_ids(x);\n    helper();\n    root().build();\n    Err(1);\n}\nuse crate::util::helper;\n";
        let method = |name: &str, qualified: &str| {
            mk(
                &format!("method:{name}"),
                NodeKind::Method,
                name,
                qualified,
                "src/lib.rs",
                Language::Rust,
            )
        };
        let function = |name: &str| {
            mk(
                &format!("function:{name}"),
                NodeKind::Function,
                name,
                name,
                "src/util.rs",
                Language::Rust,
            )
        };
        let at = |name: &str, line: i64| {
            at_column(name, EdgeKind::Calls, "src/a.rs", Language::Rust, line, 4)
        };
        let target = |reference: &RefView, ctx: &Ctx| {
            match_by_exact_name(reference, ctx).map(|r| r.target_node_id)
        };

        // R3: a lone project method sharing a std method's name binds nothing.
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .name("join", vec![method("join", "LineIndex::join")]);
        assert_eq!(target(&at("join", 2), &ctx), None);
        // R2: a project-specific name binds its lone method, never a free function.
        let ctx = Ctx::default().file("src/a.rs", source).name(
            "nodes_by_ids",
            vec![method("nodes_by_ids", "Store::nodes_by_ids")],
        );
        assert_eq!(
            target(&at("nodes_by_ids", 3), &ctx).as_deref(),
            Some("method:nodes_by_ids")
        );
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .name("build", vec![function("build")]);
        assert_eq!(target(&at("build", 5), &ctx), None);
        // R1: a bare call binds the free fn, and never a method.
        let ctx = Ctx::default().file("src/a.rs", source).name(
            "helper",
            vec![method("helper", "Store::helper"), function("helper")],
        );
        assert_eq!(
            target(&at("helper", 4), &ctx).as_deref(),
            Some("function:helper")
        );
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .name("helper", vec![method("helper", "Store::helper")]);
        assert_eq!(target(&at("helper", 4), &ctx), None);
        // Without that `use`, `util.rs`'s `helper` is out of scope (#2214).
        let unimported = source.replace("use crate::util::helper;\n", "");
        let ctx = Ctx::default()
            .file("src/a.rs", &unimported)
            .name("helper", vec![function("helper")]);
        assert_eq!(target(&at("helper", 4), &ctx), None);
        // R4: a bare `Err` is the prelude's unless a `use` in scope imports one.
        let variant = mk(
            "enum_member:Err",
            NodeKind::EnumMember,
            "Err",
            "Outcome::Err",
            "src/outcome.rs",
            Language::Rust,
        );
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .name("Err", vec![variant.clone()]);
        assert_eq!(target(&at("Err", 6), &ctx), None);
        let imported = format!("use crate::outcome::Outcome::Err;\n{source}");
        let ctx = Ctx::default()
            .file("src/a.rs", &imported)
            .name("Err", vec![variant]);
        assert_eq!(
            target(&at("Err", 7), &ctx).as_deref(),
            Some("enum_member:Err")
        );
        // No source: the shape is unknown and today's binding stands.
        let ctx = Ctx::default().name("join", vec![method("join", "LineIndex::join")]);
        assert_eq!(target(&at("join", 2), &ctx).as_deref(), Some("method:join"));
    }

    #[test]
    fn rust_receiver_gates_close_the_fuzzy_fallback() {
        // Only the lowercase index holds `join` / `helper`, so the fuzzy
        // fallback is the one strategy that finds them; the shapes still gate
        // them. (Fuzzy matching is exact-case in Rust, upstream #2139.) The
        // trailing `use` brings `x.rs`'s `helper` into scope (upstream #2214).
        let source = "fn f() {\n    root().join(x);\n    helper(x);\n}\nuse crate::x::helper;\n";
        let lone = |name: &str, kind: NodeKind| {
            vec![mk(
                &format!("{kind:?}:{name}"),
                kind,
                name,
                name,
                "src/x.rs",
                Language::Rust,
            )]
        };
        let fuzzy = |name: &str, line: i64, ctx: &Ctx| {
            match_fuzzy(
                &at_column(name, EdgeKind::Calls, "src/a.rs", Language::Rust, line, 4),
                ctx,
            )
        };
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .lower("join", lone("join", NodeKind::Method));
        assert!(
            fuzzy("join", 2, &ctx).is_none(),
            "a dropped receiver takes no fuzzy guess"
        );
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .lower("helper", lone("helper", NodeKind::Method));
        assert!(
            fuzzy("helper", 3, &ctx).is_none(),
            "a bare call never reaches a method"
        );
        let ctx = Ctx::default()
            .file("src/a.rs", source)
            .lower("helper", lone("helper", NodeKind::Function));
        assert!(
            fuzzy("helper", 3, &ctx).is_some(),
            "a bare call may still reach a function"
        );
        let ctx = Ctx::default()
            .file("src/a.rs", &source.replace("use crate::x::helper;\n", ""))
            .lower("helper", lone("helper", NodeKind::Function));
        assert!(
            fuzzy("helper", 3, &ctx).is_none(),
            "another file's function only through a `use`"
        );
    }

    #[test]
    fn rust_scope_gate_declines_any_strategys_out_of_scope_target() {
        // Upstream #2214 `gateRustScope`: whichever strategy chose another
        // file's item for a bare Rust name, it stands only when in scope.
        let helper = mk(
            "function:helper",
            NodeKind::Function,
            "helper",
            "helper",
            "src/util.rs",
            Language::Rust,
        );
        let chosen = |reference: &RefView| {
            ResolvedRef::new(
                reference.clone(),
                "function:helper".to_string(),
                0.9,
                ResolvedBy::QualifiedName,
            )
        };
        let gate = |source: &str, reference: &RefView| {
            let ctx = Ctx::default()
                .file(&reference.file_path, source)
                .node_by_id(helper.clone());
            crate::rust_scope::gate_rust_scope(Some(chosen(reference)), reference, &ctx)
                .map(|r| r.target_node_id)
        };
        let source = "fn f() {\n    helper();\n}\n";
        let bare = at_column("helper", EdgeKind::Calls, "src/a.rs", Language::Rust, 2, 4);
        assert_eq!(gate(source, &bare), None, "no `use` brings it in");
        let imported = format!("{source}use crate::util::helper;\n");
        assert_eq!(
            gate(&imported, &bare).as_deref(),
            Some("function:helper"),
            "a `use` binds it"
        );
        let globbed = format!("{source}use crate::util::*;\n");
        assert_eq!(
            gate(&globbed, &bare).as_deref(),
            Some("function:helper"),
            "a glob over its module brings it in"
        );
        // Only bare Rust names are judged.
        let dotted = at_column(
            "x.helper",
            EdgeKind::Calls,
            "src/a.rs",
            Language::Rust,
            2,
            4,
        );
        assert_eq!(gate(source, &dotted).as_deref(), Some("function:helper"));
        let other = at_column(
            "helper",
            EdgeKind::Calls,
            "src/a.ts",
            Language::TypeScript,
            2,
            4,
        );
        assert_eq!(gate(source, &other).as_deref(), Some("function:helper"));
    }

    #[test]
    fn a_rust_outside_type_or_module_path_receiver_is_read_by_its_case() {
        // Upstream #2177: a CamelCase receiver is a type, `Self` the impl's
        // own and a SCREAMING_CASE one a static; a lowercase path a module.
        assert!(names_external_type("Vec", Language::Rust));
        assert!(names_external_type("String", Language::Rust));
        assert!(!names_external_type("Self", Language::Rust));
        assert!(!names_external_type("REQ_ID", Language::Rust));
        assert!(!names_external_type("task", Language::Rust));
        assert!(is_rust_module_path("task"));
        assert!(is_rust_module_path("std::io"));
        assert!(is_rust_module_path("_private::fooBar"));
        assert!(!is_rust_module_path("io::Stdout"));
        assert!(!is_rust_module_path("Vec"));
    }

    #[test]
    fn rust_std_methods_are_sorted_and_unique() {
        assert!(RUST_STD_METHODS.windows(2).all(|pair| pair[0] < pair[1]));
        for name in [
            "join",
            "iter",
            "as_str",
            "is_empty",
            "take",
            "get_or_init",
            "open",
            "path",
        ] {
            assert!(is_rust_std_method(name), "{name}");
        }
        for name in ["nodes_by_ids", "current_db", "downgrade", "json"] {
            assert!(!is_rust_std_method(name), "{name}");
        }
    }

    #[test]
    fn binding_sites_agree_with_the_full_search_for_plain_names() {
        let sources = [
            "const helper = 1;\nhelper();",
            "let { a, helper } = obj;\n",
            "var [x, helper] = arr;",
            "const { helper } = require('./m');\nhelper();",
            "const helper = await import('./m');",
            "const t = await helper();",
            "function helper() {}\n",
            "class helper {}\n",
            "function f(a, helper = 1, ...rest) { return helper; }",
            "const g = (x, helper) => helper(x);",
            "items.map(helper => helper.id);",
            "const h = (name: string = \"helper\") => name;",
            "call(\"helper\");\nhelper();",
            "obj.helper => 1;",
            "function helperish() {}\nconst helperX = 1;",
            "export const $helper = 1;",
            "const a = 1; const helper = require('./x'); const helper = 2;",
            "function f(\n  a: number,\n  helper?: string,\n) {}",
        ];
        for source in sources {
            let facts = SourceFacts::new(Arc::from(source));
            for name in ["helper", "$helper", "a", "helperish", "name"] {
                assert_eq!(
                    binds_at_sites(&facts, name),
                    binds_anywhere(source, name),
                    "{name:?} in {source:?}"
                );
            }
        }
    }

    #[test]
    fn local_binding_exempts_import_initialisers() {
        let ctx = Ctx::default()
            .file("a.js", "const { run } = require('./m');\nrun();\n")
            .file("b.js", "const run = makeRunner();\nrun();\n")
            .file("c.js", "function go(run) { run(); }\n");
        assert!(!is_locally_bound_js_name("run", "a.js", &ctx));
        assert!(is_locally_bound_js_name("run", "b.js", &ctx));
        assert!(is_locally_bound_js_name("run", "c.js", &ctx));
        assert!(!is_locally_bound_js_name("run", "missing.js", &ctx));
    }

    /// Upstream #2732: a parameter after one typed as a function, defaulted
    /// to one or destructured binds its name, and `syncState$` binds no
    /// `syncState`.
    #[test]
    fn local_binding_reads_parameters_of_any_type() {
        let ctx = Ctx::default()
            .file(
                "a.ts",
                "export function pick(xs: string[], isAvailable: (f: string) => boolean) {}\n",
            )
            .file(
                "b.ts",
                "export function later(cb: () => void, { a }: P, compare = (x, y) => x - y) {}\n",
            )
            .file(
                "c.ts",
                "const syncState$ = syncState(o);\nfunction syncState$$() {}\n",
            )
            .file(
                "d.ts",
                "class S {\n  constructor(private readonly compare: (a: number) => number) {}\n}\n",
            );
        assert!(is_locally_bound_js_name("isAvailable", "a.ts", &ctx));
        assert!(is_locally_bound_js_name("compare", "b.ts", &ctx));
        assert!(!is_locally_bound_js_name("syncState", "c.ts", &ctx));
        assert!(is_locally_bound_js_name("syncState$", "c.ts", &ctx));
        assert!(is_locally_bound_js_name("compare", "d.ts", &ctx));
    }

    #[test]
    fn sealed_module_reads_code_not_literals() {
        let exported = {
            let mut node = mk(
                "function:x",
                NodeKind::Function,
                "x",
                "x",
                "exported.js",
                Language::JavaScript,
            );
            node.is_exported = true;
            node
        };
        let ctx = Ctx::default()
            .file(
                "template.js",
                "const t = `\nimport fake from \"fake\";\n`;\nfunction globalFn() {}\n",
            )
            .file(
                "sealed.js",
                "import fs from 'node:fs';\nfunction hidden() { return fs; }\n",
            )
            .file(
                "common.js",
                "import os from 'node:os';\nmodule.exports = { helper };\n",
            )
            .file(
                "comment.js",
                "// import x from 'y';\nfunction classic() {}\n",
            )
            .file("exported.js", "import a from './a';\nfunction x() {}\n")
            .file(
                "ambient.ts",
                "import a from './a';\ndeclare global { interface W {} }\n",
            )
            .nodes_in_file("exported.js", vec![exported]);
        assert!(
            !is_sealed_js_module("template.js", &ctx),
            "a template spelling import is data"
        );
        assert!(is_sealed_js_module("sealed.js", &ctx));
        assert!(
            !is_sealed_js_module("common.js", &ctx),
            "CommonJS exports stay visible"
        );
        assert!(
            !is_sealed_js_module("comment.js", &ctx),
            "a commented import is not a module marker"
        );
        assert!(
            !is_sealed_js_module("exported.js", &ctx),
            "an exported node needs no text scan"
        );
        assert!(
            !is_sealed_js_module("ambient.ts", &ctx),
            "declare global is an export"
        );
        assert!(!is_sealed_js_module("missing.js", &ctx));
    }

    #[test]
    fn json_require_constant_is_not_a_call_target() {
        let mut data = mk(
            "constant:data",
            NodeKind::Constant,
            "data",
            "data",
            "cfg.js",
            Language::JavaScript,
        );
        data.signature = Some("= require('./data.json');".to_string());
        let mut plain = data.clone();
        plain.signature = Some("= require('./data');".to_string());
        let ctx = Ctx::default().file(
            "cfg.js",
            "const data = require('./data.json');\nmodule.exports = { data };\n",
        );
        let call = refv("data", EdgeKind::Calls, "use.js", Language::JavaScript, 1);
        assert!(!is_js_name_target_visible(&data, &call, &ctx));
        assert!(is_js_name_target_visible(&plain, &call, &ctx));
        let value = refv(
            "data",
            EdgeKind::References,
            "use.js",
            Language::JavaScript,
            1,
        );
        assert!(
            is_js_name_target_visible(&data, &value, &ctx),
            "only calls are rejected"
        );
    }

    #[test]
    fn fuzzy_judges_the_survivor_instead_of_filtering_the_crowd() {
        let method = mk(
            "method:Other::save",
            NodeKind::Method,
            "save",
            "Other::save",
            "other.ts",
            Language::TypeScript,
        );
        let function = mk(
            "function:save",
            NodeKind::Function,
            "save",
            "save",
            "lib.ts",
            Language::TypeScript,
        );
        let ctx = Ctx::default()
            .file("a.ts", "save();\n")
            .lower("save", vec![method.clone(), function.clone()]);
        let reference = at_column("save", EdgeKind::Calls, "a.ts", Language::TypeScript, 1, 0);
        assert!(
            match_fuzzy(&reference, &ctx).is_none(),
            "two candidates stay ambiguous even though one is a method"
        );
        let lone_method = Ctx::default()
            .file("a.ts", "save();\n")
            .lower("save", vec![method]);
        assert!(
            match_fuzzy(&reference, &lone_method).is_none(),
            "a bare call never reaches a method"
        );
        let lone_function = Ctx::default()
            .file("a.ts", "save();\n")
            .lower("save", vec![function]);
        assert_eq!(
            match_fuzzy(&reference, &lone_function).map(|r| r.target_node_id),
            Some("function:save".to_string())
        );
    }

    /// W5-08: the per-file index finds the container the qualified-name
    /// lookup finds, the first in that lookup's order (start line, start
    /// column, id) of the same file's functions and methods of the name
    /// whose lines hold the declaration: same-named functions that both
    /// hold it, an overload signature that holds nothing, a method, a
    /// class (no scope) and another file's namesake.
    #[test]
    fn function_scopes_find_the_container_the_qualified_name_lookup_finds() {
        let at = |id: &str, kind, qualified: &str, file: &str, lines: (i64, i64), column| {
            let name = qualified.rsplit("::").next().unwrap_or(qualified);
            let mut node = mk(id, kind, name, qualified, file, Language::TypeScript);
            (node.start_line, node.end_line) = lines;
            node.start_column = column;
            Arc::new(node)
        };
        let nodes = vec![
            at("f-sig", NodeKind::Function, "f", "a.ts", (1, 1), 0),
            at("f-b", NodeKind::Function, "f", "a.ts", (3, 20), 4),
            at("f-a", NodeKind::Function, "f", "a.ts", (3, 20), 0),
            at("f-outer", NodeKind::Function, "f", "a.ts", (2, 30), 0),
            at("m", NodeKind::Method, "C::m", "a.ts", (5, 9), 2),
            at("c", NodeKind::Class, "C", "a.ts", (4, 10), 0),
            at("f-other", NodeKind::Function, "f", "b.ts", (1, 100), 0),
        ];
        let in_file: Vec<Arc<Node>> = nodes
            .iter()
            .filter(|node| node.file_path == "a.ts")
            .cloned()
            .collect();
        let scopes = FileCallables::of(&in_file);
        let mut ordered = nodes.clone();
        crate::context::order_candidates(&mut ordered);
        for (qualified, start, end) in [
            ("f", 6, 7),
            ("f", 3, 20),
            ("f", 25, 26),
            ("f", 1, 1),
            ("f", 31, 31),
            ("C::m", 6, 6),
            ("C", 6, 6),
            ("g", 1, 1),
        ] {
            let lookup = ordered
                .iter()
                .find(|p| {
                    p.file_path == "a.ts"
                        && matches!(p.kind, NodeKind::Function | NodeKind::Method)
                        && p.qualified_name == qualified
                        && p.start_line <= start
                        && p.end_line >= end
                })
                .map(|p| (p.start_line, p.end_line));
            assert_eq!(
                scopes.first_enclosing(qualified, start, end),
                lookup,
                "{qualified} {start}..={end}"
            );
        }
        assert_eq!(scopes.first_enclosing("f", 6, 7), Some((2, 30)));
    }

    /// The walk of upstream #2180 as it was written before W5-08, the
    /// reference the sequence must reproduce.
    fn reference_inherited_class_method(
        classes: &[Arc<Node>],
        name: &str,
        context: &dyn ResolutionContext,
    ) -> Option<Arc<Node>> {
        let mut seen: std::collections::HashSet<String> =
            classes.iter().map(|class| class.id.clone()).collect();
        let mut frontier: Vec<Arc<Node>> = classes.to_vec();
        for _ in 0..5 {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            for class in &frontier {
                for supertype in crate::class_heads::declared_supertypes(class, context) {
                    for decl in context.get_nodes_by_name_shared(&supertype) {
                        if decl.language != class.language
                            || !is_method_owner(&decl)
                            || !seen.insert(decl.id.clone())
                        {
                            continue;
                        }
                        if let Some(method) = context
                            .get_nodes_in_file_shared(&decl.file_path)
                            .into_iter()
                            .find(|n| {
                                n.kind == NodeKind::Method
                                    && n.name == name
                                    && member_owner_name(&n.qualified_name) == decl.name
                            })
                        {
                            return Some(method);
                        }
                        next.push(decl);
                    }
                }
            }
            frontier = next;
        }
        None
    }

    /// W5-08: the supertype sequence, read once per class name, finds for
    /// every method name what the walk found: the nearest level first, a
    /// level's declarations in the walk's order, each declaration once
    /// (a diamond), a method of another owner in the same file skipped,
    /// and nothing past the fifth level.
    #[test]
    fn the_supertype_sequence_finds_what_the_inherited_walk_found() {
        let class = |id: &str, name: &str, file: &str| {
            let mut node = mk(id, NodeKind::Class, name, name, file, Language::Python);
            node.start_line = 1;
            node.end_line = 4;
            node
        };
        let method = |id: &str, owner: &str, name: &str, file: &str| {
            let mut node = mk(
                id,
                NodeKind::Method,
                name,
                &format!("{owner}::{name}"),
                file,
                Language::Python,
            );
            node.start_line = 2;
            node.end_line = 3;
            node
        };
        let heads = [
            ("a1.py", "A", "class A(B):\n    pass\n"),
            ("a2.py", "A", "class A(D):\n    pass\n"),
            ("b.py", "B", "class B(C):\n    def other(self): pass\n"),
            ("c.py", "C", "class C(E1):\n    def m(self): pass\n"),
            ("d.py", "D", "class D(C):\n    def n(self): pass\n"),
            ("e1.py", "E1", "class E1(E2):\n    pass\n"),
            ("e2.py", "E2", "class E2(E3):\n    pass\n"),
            ("e3.py", "E3", "class E3(E4):\n    def deep(self): pass\n"),
            ("e4.py", "E4", "class E4:\n    def deeper(self): pass\n"),
        ];
        let mut ctx = Ctx::default();
        let mut by_name: HashMap<String, Vec<Node>> = HashMap::new();
        for (file, name, text) in heads {
            ctx = ctx.file(file, text);
            by_name.entry(name.to_string()).or_default().push(class(
                &format!("class:{file}"),
                name,
                file,
            ));
        }
        let methods = [
            ("b.py", method("method:b-other", "B", "other", "b.py")),
            ("b.py", method("method:b-both", "B", "both", "b.py")),
            ("d.py", method("method:d-both", "D", "both", "d.py")),
            ("c.py", method("method:c-m", "C", "m", "c.py")),
            ("d.py", method("method:d-n", "D", "n", "d.py")),
            ("d.py", method("method:d-x", "Other", "x", "d.py")),
            ("e3.py", method("method:e3-deep", "E3", "deep", "e3.py")),
            ("e4.py", method("method:e4-deeper", "E4", "deeper", "e4.py")),
        ];
        for (file, _, _) in heads {
            let mut in_file: Vec<Node> = by_name
                .values()
                .flatten()
                .filter(|node| node.file_path == file)
                .cloned()
                .collect();
            in_file.extend(
                methods
                    .iter()
                    .filter(|(f, _)| *f == file)
                    .map(|(_, node)| node.clone()),
            );
            ctx = ctx.nodes_in_file(file, in_file);
        }
        // The methods by name too, as a project's lookup lists them.
        for (_, node) in &methods {
            by_name
                .entry(node.name.clone())
                .or_default()
                .push(node.clone());
        }
        for (name, nodes) in &by_name {
            ctx = ctx.name(name, nodes.clone());
        }
        let classes: Vec<Arc<Node>> = by_name["A"].iter().cloned().map(Arc::new).collect();
        // One walk serves every name, whichever order the searches come in:
        // a near method first, then far ones and back.
        let sequence = Mutex::new(SupertypeWalk::new(classes.clone()));
        for name in [
            "n", "deep", "m", "other", "both", "x", "deeper", "missing", "n",
        ] {
            assert_eq!(
                inherited_class_method(&sequence, name, &ctx).map(|n| n.id.clone()),
                reference_inherited_class_method(&classes, name, &ctx).map(|n| n.id.clone()),
                "method {name}"
            );
        }
        // And a fresh walk per name agrees too.
        for name in ["m", "both", "deep", "deeper"] {
            let fresh = Mutex::new(SupertypeWalk::new(classes.clone()));
            assert_eq!(
                inherited_class_method(&fresh, name, &ctx).map(|n| n.id.clone()),
                reference_inherited_class_method(&classes, name, &ctx).map(|n| n.id.clone()),
                "fresh walk, method {name}"
            );
        }
        // B and D, then C (once), E1, E2 and E3: the fifth level is the
        // last one read.
        assert_eq!(
            inherited_class_method(&sequence, "deep", &ctx).map(|n| n.id.clone()),
            Some("method:e3-deep".to_string()),
            "five levels up"
        );
        assert!(
            inherited_class_method(&sequence, "deeper", &ctx).is_none(),
            "not six"
        );
        assert_eq!(
            inherited_class_method(&sequence, "m", &ctx).map(|n| n.id.clone()),
            Some("method:c-m".to_string())
        );
        // A level's declarations in the walk's order: B before D.
        assert_eq!(
            inherited_class_method(&sequence, "both", &ctx).map(|n| n.id.clone()),
            Some("method:b-both".to_string())
        );
    }

    /// The local scope as computed before W5-08, the reference.
    fn reference_local_scope(candidate: &Node, nodes: &[Node]) -> Option<(i64, i64)> {
        let mut scope: Option<(i64, i64)> = None;
        for n in nodes {
            if !matches!(n.kind, NodeKind::Function | NodeKind::Method) || n.id == candidate.id {
                continue;
            }
            if n.start_line > candidate.start_line
                || n.end_line < candidate.start_line
                || n.start_line == n.end_line
            {
                continue;
            }
            if n.start_line == candidate.start_line && n.start_column >= candidate.start_column {
                continue;
            }
            if scope.is_none_or(|(start, end)| n.end_line - n.start_line < end - start) {
                scope = Some((n.start_line, n.end_line));
            }
        }
        scope
    }

    /// W5-08: a declaration's local scope, read from the per-file index and
    /// kept for the pass, is the innermost function holding its start as
    /// before: a same-line function that starts at or after it, a one-line
    /// function and the declaration itself skipped, the first of equal spans
    /// kept, whichever lines each holds.
    #[test]
    fn a_local_scope_is_the_innermost_function_as_before() {
        let at = |id: &str, kind, name: &str, lines: (i64, i64), column| {
            let mut node = mk(id, kind, name, name, "f.py", Language::Python);
            (node.start_line, node.end_line) = lines;
            node.start_column = column;
            node
        };
        let nodes = vec![
            at("function:outer", NodeKind::Function, "outer", (1, 20), 0),
            at("function:twin-a", NodeKind::Function, "twin_a", (3, 10), 4),
            at("function:twin-b", NodeKind::Function, "twin_b", (3, 10), 8),
            at("function:twin-c", NodeKind::Function, "twin_c", (4, 11), 4),
            at("function:one-line", NodeKind::Function, "one", (5, 5), 4),
            at("function:self", NodeKind::Function, "itself", (12, 14), 4),
            at("method:late", NodeKind::Method, "late", (16, 18), 12),
        ];
        let candidates = vec![
            at("variable:in-twins", NodeKind::Variable, "x", (6, 6), 8),
            at("variable:twin-line", NodeKind::Variable, "y", (3, 3), 6),
            at("variable:one-line", NodeKind::Variable, "z", (5, 5), 10),
            at("variable:outer", NodeKind::Variable, "w", (15, 15), 4),
            at("variable:late-line", NodeKind::Variable, "v", (16, 16), 4),
            at("variable:outside", NodeKind::Variable, "u", (25, 25), 0),
            // The same name elsewhere: the pass keeps a scope per id.
            at("variable:x-again", NodeKind::Variable, "x", (15, 15), 8),
            nodes[5].clone(),
        ];
        let mut in_file = nodes.clone();
        in_file.extend(candidates.iter().cloned());
        let ctx = Ctx::default()
            .file("f.py", "\n".repeat(30).as_str())
            .nodes_in_file("f.py", in_file.clone());
        for candidate in &candidates {
            let expected = reference_local_scope(candidate, &in_file);
            assert_eq!(
                local_declaration_scope(candidate, &ctx),
                expected,
                "{}",
                candidate.id
            );
        }
        assert_eq!(
            local_declaration_scope(&candidates[0], &ctx),
            Some((3, 10)),
            "the first of equal spans, not the later (4, 11)"
        );
        assert_eq!(
            local_declaration_scope(&candidates[6], &ctx),
            Some((1, 20)),
            "a namesake has its own scope"
        );
    }

    /// W5-08: the inherited-method memo is keyed by the reference's
    /// language as well as the two names: a same-named class of another
    /// language computes its own answer, the same key reuses it.
    #[test]
    fn the_inherited_method_memo_keeps_languages_apart() {
        let tables = NameMatcherTables::new();
        let python = Arc::new(mk(
            "method:py",
            NodeKind::Method,
            "create",
            "Base::create",
            "base.py",
            Language::Python,
        ));
        let ruby = Arc::new(mk(
            "method:rb",
            NodeKind::Method,
            "create",
            "Base::create",
            "base.rb",
            Language::Ruby,
        ));
        let computed = std::cell::Cell::new(0);
        let python_hit = tables.inherited_method(Language::Python, "User", "create", || {
            computed.set(computed.get() + 1);
            Some(Arc::clone(&python))
        });
        let ruby_hit = tables.inherited_method(Language::Ruby, "User", "create", || {
            computed.set(computed.get() + 1);
            Some(Arc::clone(&ruby))
        });
        let python_again = tables.inherited_method(Language::Python, "User", "create", || {
            computed.set(computed.get() + 1);
            None
        });
        assert_eq!(
            python_hit.map(|n| n.id.clone()).as_deref(),
            Some("method:py")
        );
        assert_eq!(ruby_hit.map(|n| n.id.clone()).as_deref(), Some("method:rb"));
        assert_eq!(
            python_again.map(|n| n.id.clone()).as_deref(),
            Some("method:py")
        );
        assert_eq!(computed.get(), 2, "the same key is computed once");
        let none = tables.inherited_method(Language::Python, "User", "save", || None);
        assert!(none.is_none());
        assert!(
            tables
                .inherited_method(Language::Python, "User", "save", || Some(Arc::clone(
                    &python
                )))
                .is_none(),
            "a remembered miss stays a miss"
        );
    }

    #[test]
    fn fuzzy_declines_a_closure_but_c_nesting_stays_reachable() {
        let mut inner = mk(
            "function:outer::inner",
            NodeKind::Function,
            "inner",
            "outer::inner",
            "lib.js",
            Language::JavaScript,
        );
        inner.start_line = 2;
        inner.end_line = 3;
        let mut outer = mk(
            "function:outer",
            NodeKind::Function,
            "outer",
            "outer",
            "lib.js",
            Language::JavaScript,
        );
        outer.start_line = 1;
        outer.end_line = 4;
        let ctx = Ctx::default()
            .file("use.js", "x.inner();\n")
            .lower("inner", vec![inner.clone()])
            .qualified("outer", vec![outer.clone()]);
        let reference = at_column(
            "inner",
            EdgeKind::Calls,
            "use.js",
            Language::JavaScript,
            1,
            2,
        );
        assert!(
            match_fuzzy(&reference, &ctx).is_none(),
            "#1708: a closure is not reachable"
        );

        let mut c_inner = inner;
        c_inner.language = Language::C;
        c_inner.file_path = "pid.c".to_string();
        let mut c_outer = outer;
        c_outer.language = Language::C;
        c_outer.file_path = "pid.c".to_string();
        let c_ctx = Ctx::default()
            .file("main.c", "inner();\n")
            .lower("inner", vec![c_inner])
            .qualified("outer", vec![c_outer]);
        let c_reference = at_column("inner", EdgeKind::Calls, "main.c", Language::C, 1, 0);
        assert!(
            match_fuzzy(&c_reference, &c_ctx).is_some(),
            "C has no nested functions"
        );
    }

    #[test]
    fn exact_match_keeps_bare_go_calls_off_methods() {
        let method = mk(
            "method:T::run",
            NodeKind::Method,
            "run",
            "T::run",
            "t.go",
            Language::Go,
        );
        let function = mk(
            "function:run",
            NodeKind::Function,
            "run",
            "run",
            "run.go",
            Language::Go,
        );
        let ctx = Ctx::default()
            .file("main.go", "\trun()\n\tt.run()\n")
            .name("run", vec![method.clone(), function]);
        let bare = at_column("run", EdgeKind::Calls, "main.go", Language::Go, 1, 1);
        assert_eq!(
            match_by_exact_name(&bare, &ctx).map(|r| r.target_node_id),
            Some("function:run".to_string())
        );
        let only_method = Ctx::default()
            .file("main.go", "\trun()\n")
            .name("run", vec![method]);
        assert!(match_by_exact_name(&bare, &only_method).is_none());
    }

    // ================= import statements are never name-match targets ========

    /// Upstream #965 (`0a91d0f5`): an `import` node is a statement, not a
    /// definition. Neither another file's import of the same module nor the
    /// file's own is a candidate, so the reference stays unresolved.
    #[test]
    fn exact_match_never_offers_an_import_statement() {
        let theirs = mk(
            "import:widget-vue",
            NodeKind::Import,
            "vue",
            "vue",
            "src/Widget.svelte",
            Language::Svelte,
        );
        let ours = mk(
            "import:app-vue",
            NodeKind::Import,
            "vue",
            "vue",
            "src/App.vue",
            Language::Vue,
        );
        let ctx = Ctx::default().name("vue", vec![theirs, ours]);
        let reference = refv("vue", EdgeKind::Imports, "src/App.vue", Language::Vue, 6);
        assert_eq!(match_by_exact_name(&reference, &ctx), None);
    }

    /// An import statement named like a definition does not make the
    /// definition look ambiguous: the lone definition takes the single-match
    /// confidence, not a proximity-ranked one.
    #[test]
    fn an_import_statement_never_makes_a_definition_ambiguous() {
        let definition = mk(
            "method:json",
            NodeKind::Method,
            "json",
            "Response::json",
            "lib/response.rb",
            Language::Ruby,
        );
        let statement = mk(
            "import:json",
            NodeKind::Import,
            "json",
            "json",
            "app/main.rb",
            Language::Ruby,
        );
        let ctx = Ctx::default().name("json", vec![statement, definition]);
        let reference = refv("json", EdgeKind::Calls, "app/main.rb", Language::Ruby, 4);
        let resolved = match_by_exact_name(&reference, &ctx).expect("the definition resolves");
        assert_eq!(resolved.target_node_id, "method:json");
        assert_eq!(resolved.confidence, 0.9);
    }

    /// The fuzzy fallback considers callables only, so an import statement is
    /// never its guess either.
    #[test]
    fn fuzzy_match_never_offers_an_import_statement() {
        let statement = mk(
            "import:vue",
            NodeKind::Import,
            "Vue",
            "Vue",
            "src/Widget.svelte",
            Language::Svelte,
        );
        let ctx = Ctx::default().lower("vue", vec![statement]);
        let reference = refv("vue", EdgeKind::Calls, "src/App.vue", Language::Vue, 6);
        assert_eq!(match_fuzzy(&reference, &ctx), None);
    }

    // ================= routes are never name-match targets ===================

    /// A route is named by the URL it serves (KEEP-RUST, W7-19b): a Django
    /// `path('path', …)` route named `path` answers no call of `path()`, no
    /// import of it and no reference to it.
    #[test]
    fn exact_match_never_offers_a_route() {
        let route = mk(
            "route:urls-path",
            NodeKind::Route,
            "path",
            "path",
            "app/urls.py",
            Language::Python,
        );
        let ctx = Ctx::default().name("path", vec![route]);
        for kind in [EdgeKind::Calls, EdgeKind::Imports, EdgeKind::References] {
            let reference = refv("path", kind, "app/views.py", Language::Python, 3);
            assert_eq!(match_by_exact_name(&reference, &ctx), None, "{kind:?}");
        }
    }

    /// A route named like its handler (`path('not_found', views.not_found)`)
    /// is not the handler its own reference names, and does not make the
    /// handler look ambiguous: the function in another file takes the
    /// single-match confidence, where proximity would have picked the route.
    #[test]
    fn a_route_never_answers_or_shadows_its_own_handler() {
        let route = mk(
            "route:urls-not-found",
            NodeKind::Route,
            "not_found",
            "not_found",
            "app/urls.py",
            Language::Python,
        );
        let handler = mk(
            "function:not-found",
            NodeKind::Function,
            "not_found",
            "not_found",
            "app/views.py",
            Language::Python,
        );
        let ctx = Ctx::default().name("not_found", vec![route, handler]);
        let mut reference = refv(
            "not_found",
            EdgeKind::References,
            "app/urls.py",
            Language::Python,
            1,
        );
        reference.from_node_id = "route:urls-not-found".to_string();
        let resolved = match_by_exact_name(&reference, &ctx).expect("the handler resolves");
        assert_eq!(resolved.target_node_id, "function:not-found");
        assert_eq!(resolved.confidence, 0.9);
    }

    // ======= a native view manager's nodes are no name-match targets ========

    /// The component and prop nodes a view manager's class mints, in the
    /// manager's language (KEEP-RUST, W7-21): an Objective-C Paper manager's,
    /// a Java or Kotlin Android one's.
    fn view_manager_nodes(language: Language) -> (String, Node, Node) {
        let file = match language {
            Language::ObjC => "ios/BadgeManager.m",
            Language::Java => "android/BadgeViewManager.java",
            Language::Kotlin => "android/BadgeViewManager.kt",
            other => panic!("no view manager is written in {other:?}"),
        };
        let mut component = mk(
            &format!("fabric-component:{file}:Badge:3"),
            NodeKind::Component,
            "Badge",
            &format!("{file}::Badge"),
            file,
            language,
        );
        component.is_exported = true;
        let mut prop = mk(
            &format!("fabric-prop:{file}:color:5"),
            NodeKind::Property,
            "color",
            &format!("{file}::Badge.color"),
            file,
            language,
        );
        prop.is_exported = true;
        (file.to_string(), component, prop)
    }

    /// KEEP-RUST (W7-21): no name-matching strategy offers the component or
    /// prop a view manager's class mints. A supertype, a type reference or
    /// a call naming one alone, its qualified name, or a dotted name ending
    /// in a prop's, matches nothing.
    #[test]
    fn no_name_match_offers_a_view_managers_component_or_prop() {
        for language in [Language::ObjC, Language::Java, Language::Kotlin] {
            let (file, component, prop) = view_manager_nodes(language);
            let ctx = Ctx::default()
                .name("Badge", vec![component.clone()])
                .name("color", vec![prop.clone()])
                .qualified(&component.qualified_name, vec![component.clone()])
                .qualified(&prop.qualified_name, vec![prop.clone()])
                .lower("badge", vec![component.clone()])
                .lower("color", vec![prop.clone()])
                .node_by_id(component.clone())
                .node_by_id(prop.clone());
            for (name, kind) in [
                ("Badge", EdgeKind::Extends),
                ("Badge", EdgeKind::References),
                ("Badge", EdgeKind::Calls),
                ("color", EdgeKind::Calls),
                ("color", EdgeKind::References),
            ] {
                let reference = refv(name, kind, "app/Use.src", language, 4);
                assert_eq!(
                    match_by_exact_name(&reference, &ctx),
                    None,
                    "{language:?} {kind:?} {name}"
                );
                assert_eq!(
                    match_reference(&reference, &ctx),
                    None,
                    "{language:?} {kind:?} {name}"
                );
            }
            for name in [
                component.qualified_name.as_str(),
                prop.qualified_name.as_str(),
                "Badge.color",
            ] {
                let reference = refv(name, EdgeKind::Calls, "app/Use.src", language, 4);
                assert_eq!(
                    match_by_qualified_name(&reference, &ctx),
                    None,
                    "{language:?} {name} in {file}"
                );
            }
        }
    }

    /// KEEP-RUST (W7-21): a view manager's nodes make no name ambiguous. The
    /// class a Paper or Android manager's component is named for is the one
    /// candidate of its name, at the single-match confidence, and so is the
    /// property a manager's prop is named like.
    #[test]
    fn a_view_managers_nodes_leave_the_namesakes_unambiguous() {
        for language in [Language::ObjC, Language::Java, Language::Kotlin] {
            let (_, component, prop) = view_manager_nodes(language);
            let class = mk(
                "class:badge",
                NodeKind::Class,
                "Badge",
                "Badge",
                "native/Badge.src",
                language,
            );
            let property = mk(
                "property:badge-color",
                NodeKind::Property,
                "color",
                "Badge::color",
                "native/Badge.src",
                language,
            );
            let ctx = Ctx::default()
                .name("Badge", vec![class.clone(), component.clone()])
                .name("color", vec![property.clone(), prop.clone()])
                .node_by_id(class.clone())
                .node_by_id(property.clone())
                .node_by_id(component)
                .node_by_id(prop);
            for (name, kind, target) in [
                ("Badge", EdgeKind::Extends, &class),
                ("Badge", EdgeKind::References, &class),
                ("color", EdgeKind::References, &property),
            ] {
                let reference = refv(name, kind, "app/Use.src", language, 4);
                let resolved = match_by_exact_name(&reference, &ctx)
                    .unwrap_or_else(|| panic!("{language:?} {kind:?} {name}: resolves"));
                assert_eq!(
                    (resolved.target_node_id.as_str(), resolved.confidence),
                    (target.id.as_str(), 0.9),
                    "{language:?} {kind:?} {name}"
                );
            }
        }
    }

    /// KEEP-RUST (W7-21): a receiver named only by a view manager's
    /// component is a type from outside the project, as with no such node:
    /// `[Badge paint]` guesses no `paint` of another class by the words its
    /// owner shares with the receiver.
    #[test]
    fn a_view_managers_component_declares_no_receiver_type() {
        let (_, component, _) = view_manager_nodes(Language::ObjC);
        let mut paint = mk(
            "method:badge-helper-paint",
            NodeKind::Method,
            "paint",
            "BadgeHelper::paint",
            "ios/BadgeHelper.m",
            Language::ObjC,
        );
        paint.start_line = 3;
        let helper = mk(
            "class:badge-helper",
            NodeKind::Class,
            "BadgeHelper",
            "BadgeHelper",
            "ios/BadgeHelper.m",
            Language::ObjC,
        );
        let ctx = Ctx::default()
            .name("Badge", vec![component.clone()])
            .name("paint", vec![paint.clone()])
            .name("BadgeHelper", vec![helper.clone()])
            .node_by_id(component)
            .node_by_id(paint)
            .node_by_id(helper);
        let reference = refv(
            "Badge.paint",
            EdgeKind::Calls,
            "ios/Use.m",
            Language::ObjC,
            4,
        );
        assert_eq!(match_method_call(&reference, &ctx), None);
        assert_eq!(match_reference(&reference, &ctx), None);
    }

    /// KEEP-RUST (W7-21): a view manager's component counts toward no
    /// ceiling either: with as many nodes of a name as the fuzzy ceiling
    /// admits, the one class among them is still the fuzzy answer beside it.
    #[test]
    fn a_view_managers_component_counts_toward_no_fuzzy_ceiling() {
        let (_, component, _) = view_manager_nodes(Language::Java);
        let mut named: Vec<Node> = (1..AMBIGUOUS_NAME_CEILING)
            .map(|index| {
                mk(
                    &format!("property:badge-{index}"),
                    NodeKind::Property,
                    "Badge",
                    &format!("Holder{index}::Badge"),
                    &format!("android/holders/{index}/Holder.java"),
                    Language::Java,
                )
            })
            .collect();
        named.push(mk(
            "class:badge",
            NodeKind::Class,
            "Badge",
            "Badge",
            "android/Badge.java",
            Language::Java,
        ));
        let reference = refv(
            "Badge",
            EdgeKind::Calls,
            "android/Use.java",
            Language::Java,
            4,
        );
        let at_the_ceiling = Ctx::default().lower("badge", named.clone());
        assert_eq!(
            match_fuzzy(&reference, &at_the_ceiling).map(|resolved| resolved.target_node_id),
            Some("class:badge".to_string())
        );
        named.push(component);
        let beside = Ctx::default().lower("badge", named);
        assert_eq!(
            match_fuzzy(&reference, &beside).map(|resolved| resolved.target_node_id),
            Some("class:badge".to_string())
        );
    }

    /// W7-21: a view component a JavaScript-family spec declares
    /// (`codegenNativeComponent`, `requireNativeComponent`) and its
    /// `NativeProps` props stay name-match candidates, in each of the four
    /// script languages a spec is written in.
    #[test]
    fn a_specs_component_and_props_stay_name_match_candidates() {
        for (file, language) in [
            ("src/BadgeNativeComponent.ts", Language::TypeScript),
            ("src/BadgeNativeComponent.tsx", Language::Tsx),
            ("src/BadgeNativeComponent.js", Language::JavaScript),
            ("src/BadgeNativeComponent.jsx", Language::Jsx),
        ] {
            let mut component = mk(
                &format!("fabric-component:{file}:Badge:8"),
                NodeKind::Component,
                "Badge",
                &format!("{file}::Badge"),
                file,
                language,
            );
            component.is_exported = true;
            let mut prop = mk(
                &format!("fabric-prop:{file}:color:5"),
                NodeKind::Property,
                "color",
                &format!("{file}::NativeProps.color"),
                file,
                language,
            );
            prop.is_exported = true;
            let ctx = Ctx::default()
                .name("Badge", vec![component.clone()])
                .name("color", vec![prop.clone()])
                .node_by_id(component.clone())
                .node_by_id(prop.clone());
            let reference = refv("Badge", EdgeKind::References, "src/App.src", language, 4);
            assert_eq!(
                match_by_exact_name(&reference, &ctx).map(|resolved| resolved.target_node_id),
                Some(component.id.clone()),
                "{file}"
            );
            let reference = refv(
                "NativeProps.color",
                EdgeKind::References,
                "src/App.src",
                language,
                4,
            );
            assert_eq!(
                match_by_qualified_name(&reference, &ctx).map(|resolved| resolved.target_node_id),
                Some(prop.id.clone()),
                "{file}"
            );
        }
    }
}

#[cfg(test)]
mod ancestor_walk_tests {
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, HashSet};

    use super::{AncestorMemo, AncestorSource, Namesakes, TypeHead, ancestors_include};

    /// Types by qualified name, each with its simple name, the part of its
    /// name a scope can see it through (its home), the scope its head is read
    /// in and the names the head writes; each scope sees some homes. A name
    /// of two or more types has a part for each home; a written name means
    /// the types of the homes its scope sees, or all of its types. It counts
    /// the reads of the heads, of each name's types and of each scope.
    struct Graph {
        types: Vec<(String, String, String, String, Vec<String>)>,
        scopes: HashMap<String, Vec<String>>,
        heads: Cell<usize>,
        namesakes: RefCell<HashMap<String, usize>>,
        scope_reads: RefCell<HashMap<String, usize>>,
    }

    type Shape<'s> = (&'s str, &'s str, &'s str, &'s str, &'s [&'s str]);

    impl Graph {
        fn new(types: &[Shape<'_>], scopes: &[(&str, &[&str])]) -> Self {
            Self {
                types: types
                    .iter()
                    .map(|(qualified, name, home, scope, written)| {
                        (
                            (*qualified).to_string(),
                            (*name).to_string(),
                            (*home).to_string(),
                            (*scope).to_string(),
                            written.iter().map(|n| (*n).to_string()).collect(),
                        )
                    })
                    .collect(),
                scopes: scopes
                    .iter()
                    .map(|(scope, homes)| {
                        (
                            (*scope).to_string(),
                            homes.iter().map(|home| format!("k:{home}")).collect(),
                        )
                    })
                    .collect(),
                heads: Cell::new(0),
                namesakes: RefCell::new(HashMap::new()),
                scope_reads: RefCell::new(HashMap::new()),
            }
        }

        /// The types the name `written` in a head of scope `scope` means,
        /// read straight from the types.
        fn means(&self, scope: &str, written: &str) -> Vec<String> {
            let named: Vec<&(String, String, String, String, Vec<String>)> = self
                .types
                .iter()
                .filter(|(_, name, ..)| name == written)
                .collect();
            let seen = self.scopes.get(scope).cloned().unwrap_or_default();
            let in_reach: Vec<String> = named
                .iter()
                .filter(|(_, _, home, ..)| named.len() >= 2 && seen.contains(&format!("k:{home}")))
                .map(|(qualified, ..)| qualified.clone())
                .collect();
            if in_reach.is_empty() {
                named
                    .iter()
                    .map(|(qualified, ..)| qualified.clone())
                    .collect()
            } else {
                in_reach
            }
        }

        /// The names written above `start`, by a walk up with no index.
        fn closure(&self, start: &str) -> HashSet<String> {
            let mut names = HashSet::new();
            let mut seen = HashSet::from([start.to_string()]);
            let mut queue = vec![start.to_string()];
            while let Some(walked) = queue.pop() {
                for (_, _, _, scope, written) in self.types.iter().filter(|(q, ..)| *q == walked) {
                    for name in written {
                        names.insert(name.clone());
                        for next in self.means(scope, name) {
                            if seen.insert(next.clone()) {
                                queue.push(next);
                            }
                        }
                    }
                }
            }
            names
        }
    }

    impl AncestorSource for Graph {
        fn read_heads(&self) -> Vec<TypeHead> {
            self.heads.set(self.heads.get() + 1);
            self.types
                .iter()
                .map(|(qualified, name, _, scope, written)| TypeHead {
                    qualified_name: qualified.clone(),
                    name: name.clone(),
                    scope: scope.clone(),
                    writes: written.clone(),
                })
                .collect()
        }

        fn read_namesakes(&self, name: &str) -> Namesakes {
            *self
                .namesakes
                .borrow_mut()
                .entry(name.to_string())
                .or_default() += 1;
            let named: Vec<_> = self.types.iter().filter(|(_, n, ..)| n == name).collect();
            let mut namesakes = Namesakes {
                all: named
                    .iter()
                    .map(|(qualified, ..)| qualified.clone())
                    .collect(),
                parts: HashMap::new(),
            };
            if named.len() >= 2 {
                for (qualified, _, home, ..) in named {
                    namesakes
                        .parts
                        .entry(format!("k:{home}"))
                        .or_default()
                        .push(qualified.clone());
                }
            }
            namesakes
        }

        fn read_scope(&self, scope: &str, each: &mut dyn FnMut(&str)) {
            *self
                .scope_reads
                .borrow_mut()
                .entry(scope.to_string())
                .or_default() += 1;
            for key in self.scopes.get(scope).into_iter().flatten() {
                each(key);
            }
        }

        fn read_part_keys(&self, scope: &str, types: &[&str], each: &mut dyn FnMut(&str)) {
            for (qualified, _, home, head_scope, _) in &self.types {
                if head_scope == scope && types.contains(&qualified.as_str()) {
                    each(&format!("k:{home}"));
                }
            }
        }
    }

    /// A cycle, a type deriving from itself, a diamond, a written name no
    /// type has, one name meaning two types (`a.N`, `b.N`) from a head whose
    /// scope sees both, only one of them (`W`) and neither (`V`, so both).
    const SHAPES: &[Shape<'static>] = &[
        ("A", "A", "h", "s", &["B"]),
        ("B", "B", "h", "s", &["A", "X"]),
        ("S", "S", "h", "s", &["S"]),
        ("D", "D", "h", "s", &["E", "F"]),
        ("E", "E", "h", "s", &["G"]),
        ("F", "F", "h", "s", &["G"]),
        ("G", "G", "h", "s", &[]),
        ("H", "H", "h", "s", &["Missing"]),
        ("C", "C", "h", "both", &["N"]),
        ("a.N", "N", "a", "s", &["P"]),
        ("b.N", "N", "b", "s", &["Q"]),
        ("W", "W", "h", "only-a", &["N"]),
        ("V", "V", "h", "elsewhere", &["N"]),
        ("P", "P", "h", "s", &[]),
    ];

    const SCOPES: &[(&str, &[&str])] = &[
        ("s", &["h"]),
        ("both", &["a", "b", "h"]),
        ("only-a", &["a"]),
        ("elsewhere", &["z"]),
    ];

    fn starts_and_names() -> (Vec<&'static str>, Vec<&'static str>) {
        let mut starts: Vec<&str> = SHAPES.iter().map(|(qualified, ..)| *qualified).collect();
        starts.push("Unknown");
        let mut names: Vec<&str> = SHAPES
            .iter()
            .flat_map(|(_, name, _, _, written)| {
                std::iter::once(*name).chain(written.iter().copied())
            })
            .collect();
        names.push("Nowhere");
        names.sort_unstable();
        names.dedup();
        (starts, names)
    }

    /// Whichever order the questions come in, asked one walk each or many of
    /// one walk, each answer is the one a walk up with no index gives, and
    /// the heads are read once.
    #[test]
    fn every_answer_is_the_plain_walk_s_in_any_order() {
        let (starts, names) = starts_and_names();
        for reversed in [false, true] {
            let graph = Graph::new(SHAPES, SCOPES);
            let memo = AncestorMemo::default();
            let mut questions: Vec<(&str, &str)> = starts
                .iter()
                .flat_map(|start| names.iter().map(move |name| (*start, *name)))
                .collect();
            if reversed {
                questions.reverse();
            }
            for (start, name) in &questions {
                assert_eq!(
                    ancestors_include(&memo, &graph, start, name),
                    graph.closure(start).contains(*name),
                    "{start} / {name}, reversed {reversed}"
                );
            }
            for start in &starts {
                let mut walk = memo.walk(&graph, [*start], []);
                let mut asked = names.clone();
                if reversed {
                    asked.reverse();
                }
                for name in asked {
                    assert_eq!(
                        walk.reaches(&memo, &graph, name),
                        graph.closure(start).contains(name),
                        "{start} / {name} on one walk, reversed {reversed}"
                    );
                }
            }
            assert_eq!(graph.heads.get(), 1, "the heads read once");
        }
    }

    /// The pass keeps nothing for a name asked: asking every question again,
    /// in the other order, reads no name's types or scope again and holds no
    /// more than the first round did.
    #[test]
    fn nothing_is_kept_for_a_question() {
        let (starts, names) = starts_and_names();
        let graph = Graph::new(SHAPES, SCOPES);
        let memo = AncestorMemo::default();
        let mut questions: Vec<(&str, &str)> = starts
            .iter()
            .flat_map(|start| names.iter().map(move |name| (*start, *name)))
            .collect();
        for (start, name) in &questions {
            ancestors_include(&memo, &graph, start, name);
        }
        let held = memo.held();
        let read = (
            graph.namesakes.borrow().clone(),
            graph.scope_reads.borrow().clone(),
        );
        questions.reverse();
        for (start, name) in &questions {
            ancestors_include(&memo, &graph, start, name);
        }
        assert_eq!(memo.held(), held);
        assert_eq!(
            (
                graph.namesakes.borrow().clone(),
                graph.scope_reads.borrow().clone()
            ),
            read
        );
        assert!(read.0.values().all(|reads| *reads == 1), "{:?}", read.0);
        assert!(read.1.values().all(|reads| *reads == 1), "{:?}", read.1);
    }

    /// A chain asked from the bottom about its top: each name's types and
    /// the scope are read once for the pass, and each walk steps over the
    /// types above its start once each, so the steps are the sum of the
    /// starts' ancestors, two for each (the type and its one supertype).
    /// A name no head writes takes no step.
    #[test]
    fn each_walk_steps_over_its_ancestors_once() {
        const DEPTH: usize = 50;
        let names: Vec<String> = (0..=DEPTH).map(|level| format!("L{level}")).collect();
        let above: Vec<Vec<&str>> = (0..=DEPTH)
            .map(|level| {
                names
                    .get(level + 1)
                    .map(|name| vec![name.as_str()])
                    .unwrap_or_default()
            })
            .collect();
        let shapes: Vec<Shape<'_>> = (0..=DEPTH)
            .map(|level| {
                (
                    names[level].as_str(),
                    names[level].as_str(),
                    "h",
                    "s",
                    above[level].as_slice(),
                )
            })
            .collect();
        let graph = Graph::new(&shapes, SCOPES);
        let memo = AncestorMemo::default();
        let top = &names[DEPTH];
        for (level, name) in names.iter().take(DEPTH).enumerate() {
            assert!(ancestors_include(&memo, &graph, name, top));
            assert!(!ancestors_include(
                &memo,
                &graph,
                name,
                &format!("Z{level}")
            ));
        }
        assert_eq!(graph.heads.get(), 1, "the heads read once");
        assert!(
            graph.namesakes.borrow().values().all(|reads| *reads == 1),
            "each name's types read once: {:?}",
            graph.namesakes.borrow()
        );
        assert_eq!(graph.scope_reads.borrow().len(), 0, "no name has parts");
        // L{level} steps over L{level} .. L{DEPTH - 2} (L{DEPTH - 1} writes
        // the top) and reads each one's supertype.
        let ancestors: usize = (0..DEPTH).map(|level| DEPTH - 1 - level).sum();
        assert_eq!(memo.steps(), 2 * ancestors);
    }
}

#[cfg(test)]
mod ancestor_room_tests {
    use std::sync::Arc;

    use codegraph_core::types::{EdgeKind, Language, Node};

    use super::NameMatcherTables;
    use crate::types::{RefView, ResolutionContext};

    /// Index `text` as the one Java file `src/o/All.java` of a fresh project.
    fn indexed_java(tag: &str, text: &str) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cg-ancestor-room-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let path = "src/o/All.java";
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, text).expect("write");
        let mut store = codegraph_store::Store::open(&root.join("index.db")).expect("open store");
        let result = codegraph_extract::extract_file(&root, path).expect("extract");
        store
            .upsert_file(&codegraph_core::types::FileRecord {
                path: path.to_string(),
                content_hash: "fixture".to_string(),
                language: Language::Java,
                size: 0,
                modified_at: 0,
                indexed_at: 0,
                node_count: result.nodes.len() as i64,
                errors: result.errors,
                generated: false,
            })
            .expect("upsert file");
        store.upsert_nodes(&result.nodes).expect("upsert nodes");
        (root, store)
    }

    /// The `Reader` reference on the line of `L{level}`.
    fn reader_in(level: usize, text: &str) -> RefView {
        let line = text.lines().nth(level + 2).expect("the class's line");
        RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: i64::try_from(level + 3).expect("line"),
            column: i64::try_from(line.find("Reader").expect("the reference")).expect("column"),
            file_path: "src/o/All.java".to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    /// Every class of a deep chain, as one site, asks for the `Reader` of its
    /// top ancestor and for the `Reader` of each of 40 inherited decoys. The
    /// pass keeps nothing for a name asked, so after the first class's walk
    /// to the top it holds nothing more; it reads the context a few times
    /// for each type and question; and each class's walk steps over the
    /// types from it to the top once each, two steps a type (the type and
    /// its supertype).
    ///
    /// A chain of 300 is enough: a site walking up again for every name it is
    /// asked takes about 40 times the steps' line, as it does at any depth.
    #[test]
    fn ancestor_questions_up_a_deep_chain_hold_nothing_for_a_name() {
        const DEPTH: usize = 300;
        const DECOYS: usize = 40;
        const READS_PER_STEP: usize = 16;
        let mut text = String::from("package o;\n\n");
        for level in 0..DEPTH {
            text.push_str(&format!(
                "class L{level} extends L{} {{ Reader r() {{ return null; }} }}\n",
                level + 1
            ));
        }
        text.push_str(&format!(
            "class L{DEPTH} {{ public interface Reader {{}} }}\n"
        ));
        for decoy in 0..DECOYS {
            text.push_str(&format!(
                "class Z{decoy} {{ public interface Reader {{}} }}\nclass Y{decoy} extends Z{decoy} {{}}\n"
            ));
        }
        let (root, store) = indexed_java("hold-nothing", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("o::L{DEPTH}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let decoys: Vec<Node> = (0..DECOYS)
            .map(|decoy| {
                store_context
                    .get_nodes_by_qualified_name(&format!("o::Z{decoy}::Reader"))
                    .pop()
                    .expect("the decoy's Reader")
            })
            .collect();
        let tables = Arc::new(NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            Arc::clone(&tables),
        );
        let types = DEPTH + 1 + 3 * DECOYS + 1;
        let questions = DEPTH * (DECOYS + 1);
        let bound = READS_PER_STEP * (types + questions);
        let mut held = None;
        let mut stopped = None;
        'levels: for level in 0..DEPTH {
            let reference = reader_in(level, &text);
            let site = crate::java_scope::JavaTypeSite::new(&reference);
            if !site.visible(&reader, &context) {
                stopped = Some(format!("L{level} does not see its top ancestor's Reader"));
                break;
            }
            for (decoy, decoy_reader) in decoys.iter().enumerate() {
                if site.visible(decoy_reader, &context) {
                    stopped = Some(format!("L{level} sees the unrelated Z{decoy}'s Reader"));
                    break 'levels;
                }
            }
            let now = tables.java_ancestors().held();
            match &held {
                None => held = Some(now),
                Some(before) if *before != now => {
                    stopped = Some(format!(
                        "after L{level} asked, the pass went from holding {before:?} to {now:?}"
                    ));
                    break;
                }
                Some(_) => {}
            }
            if context.reads() > bound {
                stopped = Some(format!(
                    "asking L0 up to L{level} read the context {} times, over {bound} for {types} types and {questions} questions",
                    context.reads()
                ));
                break;
            }
        }
        let steps = tables.java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = stopped {
            panic!("{why}");
        }
        // L{level} walks over L{level} .. L{DEPTH}: each type and its one
        // supertype read.
        let walked: usize = (0..DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "the walks took {steps} steps, over {} for the {walked} types the classes walk over",
            2 * walked
        );
    }
}

#[cfg(test)]
mod ancestor_bound_tests {
    use codegraph_core::types::{EdgeKind, Language, Node};

    use std::sync::OnceLock;

    use super::{AncestorMemo, AncestorSource};
    use crate::types::{RefView, ResolutionContext};

    impl AncestorMemo {
        /// How many type references the pass's ancestor structure holds,
        /// with what they are: each type's meanings, the types of each
        /// written name read and the parts each meaning read chose. Nothing
        /// is kept for a name asked, and a site's walk goes with the site.
        pub(crate) fn held(&self) -> (usize, String) {
            let Some(index) = self.index.get() else {
                return (0, "nothing read".to_string());
            };
            let meanings: usize = index.heads.iter().map(|meanings| meanings.len()).sum();
            let (mut names, mut listed) = (0, 0);
            for namesakes in index.namesakes.iter().filter_map(OnceLock::get) {
                names += 1;
                listed += namesakes
                    .parts
                    .iter()
                    .map(|types| types.len())
                    .sum::<usize>();
            }
            let (mut read, mut chosen) = (0, 0);
            for meaning in &index.meanings {
                if let Some(parts) = meaning.parts.get() {
                    read += 1;
                    chosen += parts.len();
                }
            }
            let keys = index
                .scope_keys
                .0
                .load(std::sync::atomic::Ordering::Relaxed);
            (
                meanings + listed + chosen + keys,
                format!(
                    "{meanings} head meanings, {listed} types listed in the parts of {names} names read, {chosen} parts chosen by {read} meanings, {keys} scope keys"
                ),
            )
        }
    }

    impl AncestorMemo {
        /// How many keys the pass looked up to choose the parts of the
        /// meanings it read.
        pub(crate) fn key_lookups(&self) -> usize {
            self.index.get().map_or(0, |index| {
                index.key_lookups.load(std::sync::atomic::Ordering::Relaxed)
            })
        }

        /// The most scope keys the pass held at once.
        pub(crate) fn scope_keys_most_held(&self) -> usize {
            self.index.get().map_or(0, |index| {
                index
                    .scope_keys
                    .1
                    .load(std::sync::atomic::Ordering::Relaxed)
            })
        }

        /// How many times the pass read a scope's keys.
        pub(crate) fn scope_reads(&self) -> usize {
            self.index.get().map_or(0, |index| {
                index.scope_reads.load(std::sync::atomic::Ordering::Relaxed)
            })
        }

        /// The types the written names of the type `qualified`'s heads mean,
        /// by qualified name, each once, in order.
        pub(crate) fn direct(&self, source: &impl AncestorSource, qualified: &str) -> Vec<String> {
            let index = self.index(source);
            let Some(&at) = index.ids.get(qualified) else {
                return Vec::new();
            };
            let by_index: std::collections::HashMap<u32, &str> = index
                .ids
                .iter()
                .map(|(qualified, &at)| (at, qualified.as_str()))
                .collect();
            let mut types: Vec<String> = Vec::new();
            for &meaning in &index.heads[at as usize] {
                let (namesakes, parts) = index.meaning_parts(meaning, source);
                for &part in parts {
                    types.extend(
                        namesakes.parts[part as usize]
                            .iter()
                            .map(|at| by_index[at].to_string()),
                    );
                }
            }
            types.sort_unstable();
            types.dedup();
            types
        }
    }

    /// Index `files` (path, text) as the Java files of a fresh project.
    fn indexed_java_files(
        tag: &str,
        files: &[(String, String)],
    ) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cg-ancestor-bound-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let mut store = {
            std::fs::create_dir_all(&root).expect("mkdir");
            codegraph_store::Store::open(&root.join("index.db")).expect("open store")
        };
        for (path, text) in files {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(&file, text).expect("write");
            let result = codegraph_extract::extract_file(&root, path).expect("extract");
            store
                .upsert_file(&codegraph_core::types::FileRecord {
                    path: path.clone(),
                    content_hash: "fixture".to_string(),
                    language: Language::Java,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: result.errors,
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
        }
        (root, store)
    }

    /// The Java `Reader` reference on line `line` (1-based) of `text`.
    fn reader_on(path: &str, text: &str, line: usize) -> RefView {
        let written = text.lines().nth(line - 1).expect("the line");
        RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: i64::try_from(line).expect("line"),
            column: i64::try_from(written.find("Reader").expect("the reference")).expect("column"),
            file_path: path.to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    /// The wide layer: `interface Root extends A0, …, A{K-1}`, each `A{k}`
    /// nesting a `Reader`, `N` classes implementing `Root` and a few sites
    /// implementing it too, each with a `Reader` reference judged against
    /// all `K` of them. Every site derives from every owner through `Root`,
    /// two types up, and the pass holds no more type references than a few
    /// for each type and each name a head writes, and reads the context no
    /// more than a few times for each type, written name and question:
    /// nothing kept by owner name and type grows with their product, so no
    /// room for such answers fills (this many answers took more than 64 MiB
    /// as bits).
    #[test]
    fn a_wide_layer_of_owner_names_is_judged_within_bounds() {
        const OWNERS: usize = 18_000;
        const IMPLEMENTERS: usize = 2_000;
        const SITES: usize = 3;
        const HELD_PER_ITEM: usize = 6;
        const READS_PER_ITEM: usize = 16;
        let path = "src/o/All.java";
        let mut text = String::from("package o;\n\ninterface Root extends ");
        text.push_str(
            &(0..OWNERS)
                .map(|owner| format!("A{owner}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        text.push_str(" {}\n");
        for owner in 0..OWNERS {
            text.push_str(&format!("interface A{owner} {{ interface Reader {{}} }}\n"));
        }
        for implementer in 0..IMPLEMENTERS {
            text.push_str(&format!("class M{implementer} implements Root {{}}\n"));
        }
        let first_site = 4 + OWNERS + IMPLEMENTERS;
        for site in 0..SITES {
            text.push_str(&format!(
                "class S{site} implements Root {{ Reader r() {{ return null; }} }}\n"
            ));
        }
        let (root, store) = indexed_java_files("wide-layer", &[(path.to_string(), text.clone())]);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let readers: Vec<Node> = (0..OWNERS)
            .map(|owner| {
                store_context
                    .get_nodes_by_qualified_name(&format!("o::A{owner}::Reader"))
                    .pop()
                    .expect("an owner's Reader")
            })
            .collect();
        let context = crate::counted_context::CountedContext::new(&store_context);
        let types = 1 + 2 * OWNERS + IMPLEMENTERS + SITES;
        let written = OWNERS + IMPLEMENTERS + SITES;
        let questions = SITES * OWNERS;
        let mut wrong = None;
        for site in 0..SITES {
            let reference = reader_on(path, &text, first_site + site);
            let judged = crate::java_scope::JavaTypeSite::new(&reference);
            if let Some(unseen) = readers
                .iter()
                .find(|reader| !judged.visible(reader, &context))
            {
                wrong = Some(format!("S{site} does not see {}", unseen.qualified_name));
                break;
            }
        }
        let (held, what) = context.name_matcher_tables().java_ancestors().held();
        let reads = context.reads();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = wrong {
            panic!("{why}");
        }
        let held_bound = HELD_PER_ITEM * (types + written);
        assert!(
            held <= held_bound,
            "the pass holds {held} type references, over {held_bound} for {types} types and {written} written names: {what}"
        );
        let read_bound = READS_PER_ITEM * (types + written + questions);
        assert!(
            reads <= read_bound,
            "the pass read the context {reads} times, over {read_bound} for {types} types, {written} written names and {questions} questions"
        );
    }

    /// The namesake family: `M` messages of one package, each `F{i} extends
    /// Base` in its own file nesting `Builder extends Base.Builder`, so each
    /// builder's written `Builder` means every builder of the package;
    /// `Base.Builder implements Root`, `Root extends A0`, and `A0` nests a
    /// `Reader`. A `Reader` reference in `F0`'s builder sees it (up through
    /// the family), one in `Site0 extends Base` does not. The family's
    /// builders are read once, not once for every builder, so the pass holds
    /// and reads no more than a few type references for each type and each
    /// name a head writes.
    #[test]
    fn a_namesake_family_is_read_and_held_once() {
        const MESSAGES: usize = 600;
        const HELD_PER_ITEM: usize = 6;
        const READS_PER_ITEM: usize = 16;
        let mut files = vec![
            (
                "src/p/Base.java".to_string(),
                "package p;\n\npublic abstract class Base {\n    public abstract static class Builder implements Root {}\n}\n".to_string(),
            ),
            (
                "src/p/Root.java".to_string(),
                "package p;\n\npublic interface Root extends A0 {}\n".to_string(),
            ),
            (
                "src/p/A0.java".to_string(),
                "package p;\n\npublic interface A0 {\n    interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/p/Site0.java".to_string(),
                "package p;\n\npublic class Site0 extends Base {\n    Reader r() { return null; }\n}\n".to_string(),
            ),
        ];
        for message in 0..MESSAGES {
            let body = if message == 0 {
                "        Reader r() { return null; }\n"
            } else {
                ""
            };
            files.push((
                format!("src/p/F{message}.java"),
                format!(
                    "package p;\n\npublic final class F{message} extends Base {{\n    public static final class Builder extends Base.Builder {{\n{body}    }}\n}}\n"
                ),
            ));
        }
        let (root, store) = indexed_java_files("namesake-family", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("p::A0::Reader")
            .pop()
            .expect("A0's Reader");
        let context = crate::counted_context::CountedContext::new(&store_context);
        let in_builder = reader_on("src/p/F0.java", &files[4].1, 5);
        let in_site = reader_on("src/p/Site0.java", &files[3].1, 4);
        let seen = (
            crate::java_scope::is_java_type_visible(&reader, &in_builder, &context),
            crate::java_scope::is_java_type_visible(&reader, &in_site, &context),
        );
        let (held, what) = context.name_matcher_tables().java_ancestors().held();
        let reads = context.reads();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            seen,
            (true, false),
            "F0's builder and Site0 seeing A0's Reader"
        );
        let types = 2 * MESSAGES + 6;
        let written = 2 * MESSAGES + 3;
        let held_bound = HELD_PER_ITEM * (types + written);
        assert!(
            held <= held_bound,
            "the pass holds {held} type references, over {held_bound} for {types} types and {written} written names: {what}"
        );
        let read_bound = READS_PER_ITEM * (types + written + 2);
        assert!(
            reads <= read_bound,
            "the pass read the context {reads} times, over {read_bound} for {types} types, {written} written names and 2 questions"
        );
    }

    /// Many imports and many written names in one file: `Big` imports `I`
    /// packages on demand and declares `W` classes, `C{j} extends N{j}`,
    /// each with a `Reader` reference judged against `Own`'s, which `Sub`
    /// writes; packages `a` and `b` each declare every `N{j}`, so each
    /// `N{j}` has six part keys (two packages, two single-type imports, two
    /// owners imported on demand) and `Big` has `I + 1`. Choosing the parts
    /// of each of `Big`'s `W` meanings looks up no more keys than a few
    /// times the fewer of the two, never the file's every import for each
    /// name it writes.
    #[test]
    fn a_meaning_looks_up_the_fewer_of_its_file_keys_and_its_name_keys() {
        const IMPORTS: usize = 2_000;
        const WRITTEN: usize = 300;
        const NAME_KEYS: usize = 6;
        const LOOKUPS_PER_KEY: usize = 2;
        let mut big = String::from("package q0;\n\n");
        for import in 0..IMPORTS {
            big.push_str(&format!("import z{import}.*;\n"));
        }
        let first_site = 3 + IMPORTS;
        for class in 0..WRITTEN {
            big.push_str(&format!(
                "class C{class} extends N{class} {{ Reader r() {{ return null; }} }}\n"
            ));
        }
        let namesakes = |package: &str| {
            let mut text = format!("package {package};\n\n");
            for class in 0..WRITTEN {
                text.push_str(&format!("class N{class} {{}}\n"));
            }
            text
        };
        let files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
            ("src/a/All.java".to_string(), namesakes("a")),
            ("src/b/All.java".to_string(), namesakes("b")),
            ("src/q0/Big.java".to_string(), big.clone()),
        ];
        let (root, store) = indexed_java_files("many-imports", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let seen: Vec<usize> = (0..WRITTEN)
            .filter(|class| {
                let reference = reader_on("src/q0/Big.java", &big, first_site + class);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (lookups, (_, meanings)) = (memo.key_lookups(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "C{seen:?} see Own's Reader");
        assert_eq!(meanings, WRITTEN, "the meanings read");
        let bound = LOOKUPS_PER_KEY * WRITTEN * NAME_KEYS.min(IMPORTS + 1);
        assert!(
            lookups <= bound,
            "choosing the parts of {WRITTEN} meanings looked up {lookups} keys, over {bound} for {NAME_KEYS} name keys and {} file keys each",
            IMPORTS + 1
        );
    }

    /// The other way round: `N` has a namesake in each of `K` packages, so
    /// three part keys each, and each of `W` files, of its own package and
    /// no import, writes `N` once. Each file's meaning looks up its one key,
    /// not the name's `3K`.
    #[test]
    fn a_meaning_of_a_name_with_many_namesakes_looks_up_its_few_file_keys() {
        const NAMESAKES: usize = 200;
        const WRITERS: usize = 200;
        const LOOKUPS_PER_KEY: usize = 2;
        let mut files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
        ];
        for namesake in 0..NAMESAKES {
            files.push((
                format!("src/p{namesake}/N.java"),
                format!("package p{namesake};\n\npublic class N {{}}\n"),
            ));
        }
        for writer in 0..WRITERS {
            files.push((
                format!("src/s{writer}/C.java"),
                format!(
                    "package s{writer};\n\nclass C extends N {{\n    Reader r() {{ return null; }}\n}}\n"
                ),
            ));
        }
        let (root, store) = indexed_java_files("many-namesakes", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let seen: Vec<usize> = (0..WRITERS)
            .filter(|writer| {
                let (path, text) = &files[2 + NAMESAKES + writer];
                let reference = reader_on(path, text, 4);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (lookups, (_, meanings)) = (memo.key_lookups(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "s{seen:?}.C see Own's Reader");
        assert_eq!(meanings, WRITERS, "the meanings read");
        let bound = LOOKUPS_PER_KEY * WRITERS;
        assert!(
            lookups <= bound,
            "choosing the parts of {WRITERS} meanings looked up {lookups} keys, over {bound} for one file key and {} name keys each",
            3 * NAMESAKES
        );
    }

    /// Many files write `N`, which packages `a` and `b` both declare, each
    /// file of its own package with on-demand imports of its own, so each
    /// file's meaning of `N` reads the file's keys. The pass holds one
    /// file's keys at a time, never every writer's.
    #[test]
    fn the_pass_holds_one_scopes_keys_at_a_time() {
        const WRITERS: usize = 60;
        const IMPORTS: usize = 40;
        let mut files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
            (
                "src/a/N.java".to_string(),
                "package a;\n\npublic class N {}\n".to_string(),
            ),
            (
                "src/b/N.java".to_string(),
                "package b;\n\npublic class N {}\n".to_string(),
            ),
        ];
        for writer in 0..WRITERS {
            let mut text = format!("package s{writer};\n\n");
            for import in 0..IMPORTS {
                text.push_str(&format!("import z{writer}_{import}.*;\n"));
            }
            text.push_str("\nclass C extends N {\n    Reader r() { return null; }\n}\n");
            files.push((format!("src/s{writer}/C.java"), text));
        }
        let (root, store) = indexed_java_files("scope-keys-held", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let site_line = 5 + IMPORTS;
        let seen: Vec<usize> = (0..WRITERS)
            .filter(|writer| {
                let (path, text) = &files[4 + writer];
                let reference = reader_on(path, text, site_line);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (most, (_, meanings)) = (memo.scope_keys_most_held(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "s{seen:?}.C see Own's Reader");
        assert_eq!(meanings, WRITERS, "the meanings read");
        let bound = 1 + IMPORTS;
        assert!(
            most <= bound,
            "the pass held {most} scope keys at once, over one file's {bound}"
        );
    }

    /// Many files, each of its own package with on-demand imports of its
    /// own, write `N` and `M`, which packages `a` and `b` both declare. A
    /// site in each file's `C` walks up through `N` only, so each file's
    /// meaning of `M` is left to choose and its keys are worth keeping. The
    /// pass keeps the keys of a bounded number of such files, beside the
    /// one it reads, however many there are.
    #[test]
    fn the_pass_keeps_a_bounded_number_of_scopes_keys() {
        const KEPT: usize = 64;
        const FILES: usize = 2 * KEPT;
        const IMPORTS: usize = 10;
        let mut files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
        ];
        for package in ["a", "b"] {
            for class in ["N", "M"] {
                files.push((
                    format!("src/{package}/{class}.java"),
                    format!("package {package};\n\npublic class {class} {{}}\n"),
                ));
            }
        }
        let first = files.len();
        for file in 0..FILES {
            let mut text = format!("package s{file};\n\n");
            for import in 0..IMPORTS {
                text.push_str(&format!("import z{file}_{import}.*;\n"));
            }
            text.push_str(
                "\nclass C extends N {\n    Reader r() { return null; }\n}\n\nclass D extends M {}\n",
            );
            files.push((format!("src/s{file}/C.java"), text));
        }
        let (root, store) = indexed_java_files("scope-keys-kept", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let site_line = 5 + IMPORTS;
        let seen: Vec<usize> = (0..FILES)
            .filter(|file| {
                let (path, text) = &files[first + file];
                let reference = reader_on(path, text, site_line);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (most, (_, meanings)) = (memo.scope_keys_most_held(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "s{seen:?}.C see Own's Reader");
        assert_eq!(meanings, FILES, "the meanings read");
        let bound = (KEPT + 1) * (1 + IMPORTS);
        assert!(
            most <= bound,
            "the pass held {most} scope keys at once, over {} files' {bound}",
            KEPT + 1
        );
    }

    /// One file of many imports writes many names, each of which packages
    /// `a` and `b` both declare, so each of its meanings needs its keys.
    /// The pass reads the file's keys once for all of them, however many
    /// names it writes.
    #[test]
    fn a_scope_of_many_meanings_is_read_once_a_pass() {
        const IMPORTS: usize = 200;
        const WRITTEN: usize = 100;
        let mut big = String::from("package q0;\n\n");
        for import in 0..IMPORTS {
            big.push_str(&format!("import z{import}.*;\n"));
        }
        let first_site = 3 + IMPORTS;
        for class in 0..WRITTEN {
            big.push_str(&format!(
                "class C{class} extends N{class} {{ Reader r() {{ return null; }} }}\n"
            ));
        }
        let namesakes = |package: &str| {
            let mut text = format!("package {package};\n\n");
            for class in 0..WRITTEN {
                text.push_str(&format!("class N{class} {{}}\n"));
            }
            text
        };
        let files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
            ("src/a/All.java".to_string(), namesakes("a")),
            ("src/b/All.java".to_string(), namesakes("b")),
            ("src/q0/Big.java".to_string(), big.clone()),
        ];
        let (root, store) = indexed_java_files("scope-read-once", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let seen: Vec<usize> = (0..WRITTEN)
            .filter(|class| {
                let reference = reader_on("src/q0/Big.java", &big, first_site + class);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (reads, (_, meanings)) = (memo.scope_reads(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "C{seen:?} see Own's Reader");
        assert_eq!(meanings, WRITTEN, "the meanings read");
        assert_eq!(
            reads, 1,
            "Big's keys read {reads} times for {WRITTEN} meanings"
        );
    }

    /// One file of many imports writes many names, each of which packages
    /// `a` and `b` both declare, and a small file's type extends one of the
    /// large file's types. A site in the small file walks up through that
    /// one type, so the pass reads the types of the names the walk reaches,
    /// the small file's `C0` and `C0`'s `N0`, and of no other name the
    /// large file writes.
    #[test]
    fn a_walk_reads_only_the_names_it_reaches() {
        const IMPORTS: usize = 50;
        const WRITTEN: usize = 100;
        const REACHED: usize = 2;
        let mut big = String::from("package q0;\n\n");
        for import in 0..IMPORTS {
            big.push_str(&format!("import z{import}.*;\n"));
        }
        for class in 0..WRITTEN {
            big.push_str(&format!(
                "class C{class} extends N{class} {{ Reader r() {{ return null; }} }}\n"
            ));
        }
        let namesakes = |package: &str| {
            let mut text = format!("package {package};\n\n");
            for class in 0..WRITTEN {
                text.push_str(&format!("class N{class} {{}}\n"));
            }
            text
        };
        let small = "package s;\n\nimport q0.C0;\n\nclass S extends C0 {\n    Reader r() { return null; }\n}\n";
        let files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
            ("src/a/All.java".to_string(), namesakes("a")),
            ("src/b/All.java".to_string(), namesakes("b")),
            ("src/q0/Big.java".to_string(), big),
            ("src/s/S.java".to_string(), small.to_string()),
        ];
        let (root, store) = indexed_java_files("walk-reads-reached", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let reference = reader_on("src/s/S.java", small, 6);
        let seen = crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context);
        let memo = tables.java_ancestors();
        let (names, meanings) = memo.entries();
        let _ = std::fs::remove_dir_all(&root);
        assert!(!seen, "S sees Own's Reader");
        assert!(
            names <= REACHED && meanings <= REACHED,
            "the walk from S read the types of {names} names and chose {meanings} meanings, over the {REACHED} it reaches"
        );
    }

    /// The wide layer, smaller: each site asks about all `K` owner names,
    /// which `Root`, one type up, writes. A site's walk stops once the names
    /// it asks are found: it reads its own supertype (`Root`) and no more,
    /// two steps a site, never the `K` types above `Root`.
    #[test]
    fn a_site_walks_up_only_as_far_as_the_names_it_asks() {
        const OWNERS: usize = 500;
        const SITES: usize = 3;
        let path = "src/o/All.java";
        let mut text = String::from("package o;\n\ninterface Root extends ");
        text.push_str(
            &(0..OWNERS)
                .map(|owner| format!("A{owner}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        text.push_str(" {}\n");
        for owner in 0..OWNERS {
            text.push_str(&format!("interface A{owner} {{ interface Reader {{}} }}\n"));
        }
        for site in 0..SITES {
            text.push_str(&format!(
                "class S{site} implements Root {{ Reader r() {{ return null; }} }}\n"
            ));
        }
        let (root, store) = indexed_java_files("walk-as-far", &[(path.to_string(), text.clone())]);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let readers: Vec<Node> = (0..OWNERS)
            .map(|owner| {
                store_context
                    .get_nodes_by_qualified_name(&format!("o::A{owner}::Reader"))
                    .pop()
                    .expect("an owner's Reader")
            })
            .collect();
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let mut unseen = None;
        for site in 0..SITES {
            let reference = reader_on(path, &text, 4 + OWNERS + site);
            let judged = crate::java_scope::JavaTypeSite::new(&reference);
            unseen = unseen.or_else(|| {
                readers
                    .iter()
                    .find(|reader| !judged.visible(reader, &context))
                    .map(|reader| format!("S{site} does not see {}", reader.qualified_name))
            });
        }
        let steps = tables.java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = unseen {
            panic!("{why}");
        }
        assert!(
            steps <= 2 * SITES,
            "{SITES} sites took {steps} steps for {OWNERS} names one type up"
        );
    }

    /// The namesake family walked to its end: `M` builders of one package,
    /// each in its own file and extending the base's, and a `Reader`
    /// reference in `F0`'s builder judged against the `Reader` of `Other`,
    /// which only `Elsewhere` implements. The site's walk goes over the whole
    /// family before it knows `Other` is not above it, yet the family is
    /// read once for the pass and once for the walk: the pass reads and holds
    /// a few type references for each type and written name, and the walk
    /// steps a few times for each type it walks over.
    #[test]
    fn a_namesake_family_walked_to_its_end_is_read_once() {
        const MESSAGES: usize = 600;
        const HELD_PER_ITEM: usize = 6;
        const READS_PER_ITEM: usize = 16;
        let mut files = vec![
            (
                "src/p/Base.java".to_string(),
                "package p;\n\npublic abstract class Base {\n    public abstract static class Builder {}\n}\n".to_string(),
            ),
            (
                "src/p/Other.java".to_string(),
                "package p;\n\npublic interface Other {\n    interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/p/Elsewhere.java".to_string(),
                "package p;\n\npublic class Elsewhere implements Other {\n}\n".to_string(),
            ),
        ];
        for message in 0..MESSAGES {
            let body = if message == 0 {
                "        Reader r() { return null; }\n"
            } else {
                ""
            };
            files.push((
                format!("src/p/F{message}.java"),
                format!(
                    "package p;\n\npublic final class F{message} extends Base {{\n    public static final class Builder extends Base.Builder {{\n{body}    }}\n}}\n"
                ),
            ));
        }
        let (root, store) = indexed_java_files("family-to-its-end", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("p::Other::Reader")
            .pop()
            .expect("Other's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let in_builder = reader_on("src/p/F0.java", &files[3].1, 5);
        let seen = crate::java_scope::is_java_type_visible(&reader, &in_builder, &context);
        let (held, what) = tables.java_ancestors().held();
        let (reads, steps) = (context.reads(), tables.java_ancestors().steps());
        let _ = std::fs::remove_dir_all(&root);
        assert!(!seen, "F0's builder sees Other's Reader");
        let types = 2 * MESSAGES + 5;
        let written = 2 * MESSAGES + 1;
        let held_bound = HELD_PER_ITEM * (types + written);
        assert!(
            held <= held_bound,
            "the pass holds {held} type references, over {held_bound} for {types} types and {written} written names: {what}"
        );
        let read_bound = READS_PER_ITEM * (types + written + 1);
        assert!(
            reads <= read_bound,
            "the pass read the context {reads} times, over {read_bound} for {types} types, {written} written names and 1 question"
        );
        // F0, its builder, Base and the family's builders, each and the
        // types it reads.
        let walked = MESSAGES + 3;
        assert!(
            steps <= 4 * walked,
            "the walk took {steps} steps, over {} for the {walked} types it walks over",
            4 * walked
        );
    }

    /// `LAYERS` files, each of its own package with an on-demand import of
    /// the next, declare `A0`… or `B0`… in turn, each extending the other
    /// name of the next file's, so a name a head writes has a namesake in
    /// every other layer and each meaning needs its file's keys. A site in
    /// each of the bottom file's types walks its own chain to the top, past
    /// more files than an earlier pass kept the keys of, each file keeping a
    /// meaning for the next walk. Each file's keys are read once a pass,
    /// however many walks pass through it.
    #[test]
    fn a_scope_is_read_once_a_pass_however_many_walks_pass_through_it() {
        const LAYERS: usize = 80;
        const CHAINS: usize = 4;
        let mut files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
        ];
        let first = files.len();
        let first_site = 5;
        for layer in 0..LAYERS {
            let mut text = format!("package g{layer};\n\n");
            if layer + 1 < LAYERS {
                text.push_str(&format!("import g{}.*;\n", layer + 1));
            }
            text.push('\n');
            let (name, base) = if layer % 2 == 0 {
                ("A", "B")
            } else {
                ("B", "A")
            };
            for chain in 0..CHAINS {
                let head = if layer + 1 < LAYERS {
                    format!("class {name}{chain} extends {base}{chain}")
                } else {
                    format!("class {name}{chain}")
                };
                let body = if layer == 0 {
                    " Reader r() { return null; } "
                } else {
                    ""
                };
                text.push_str(&format!("{head} {{{body}}}\n"));
            }
            files.push((format!("src/g{layer}/All.java"), text));
        }
        let (root, store) = indexed_java_files("scope-read-once-a-pass", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let (path, bottom) = &files[first];
        let seen: Vec<usize> = (0..CHAINS)
            .filter(|chain| {
                let reference = reader_on(path, bottom, first_site + chain);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (reads, (_, meanings)) = (memo.scope_reads(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "A{seen:?} see Own's Reader");
        assert_eq!(meanings, CHAINS * (LAYERS - 1), "the meanings read");
        assert!(
            reads <= LAYERS,
            "{CHAINS} walks read the keys of {LAYERS} files {reads} times"
        );
    }

    /// Files of their own packages, no more than an earlier pass kept the
    /// keys of, each with many on-demand imports of its own, write `N` and
    /// `M`, which packages `a` and `b` both declare. A site in each file's
    /// `C` walks up through `N` only, so each file's meaning of `M` is left
    /// to choose. The pass keeps of a file's keys only those a type of a
    /// written name is seen through, not every import it read.
    #[test]
    fn the_pass_keeps_only_the_scope_keys_a_part_is_seen_through() {
        const FILES: usize = 64;
        const IMPORTS: usize = 200;
        let mut files = vec![
            (
                "src/o/Own.java".to_string(),
                "package o;\n\npublic class Own {\n    public interface Reader {}\n}\n".to_string(),
            ),
            (
                "src/o/Sub.java".to_string(),
                "package o;\n\npublic class Sub extends Own {}\n".to_string(),
            ),
        ];
        for package in ["a", "b"] {
            for class in ["N", "M"] {
                files.push((
                    format!("src/{package}/{class}.java"),
                    format!("package {package};\n\npublic class {class} {{}}\n"),
                ));
            }
        }
        let first = files.len();
        for file in 0..FILES {
            let mut text = format!("package s{file};\n\n");
            for import in 0..IMPORTS {
                text.push_str(&format!("import z{file}_{import}.*;\n"));
            }
            text.push_str(
                "\nclass C extends N {\n    Reader r() { return null; }\n}\n\nclass D extends M {}\n",
            );
            files.push((format!("src/s{file}/C.java"), text));
        }
        let (root, store) = indexed_java_files("scope-keys-seen-through", &files);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("o::Own::Reader")
            .pop()
            .expect("Own's Reader");
        let tables = std::sync::Arc::new(super::NameMatcherTables::default());
        let context = crate::counted_context::CountedContext::with_name_matcher_tables(
            &store_context,
            std::sync::Arc::clone(&tables),
        );
        let site_line = 5 + IMPORTS;
        let seen: Vec<usize> = (0..FILES)
            .filter(|file| {
                let (path, text) = &files[first + file];
                let reference = reader_on(path, text, site_line);
                crate::java_scope::JavaTypeSite::new(&reference).visible(&reader, &context)
            })
            .collect();
        let memo = tables.java_ancestors();
        let (most, (_, meanings)) = (memo.scope_keys_most_held(), memo.entries());
        let _ = std::fs::remove_dir_all(&root);
        assert!(seen.is_empty(), "s{seen:?}.C see Own's Reader");
        assert_eq!(meanings, FILES, "the meanings read");
        let bound = FILES + 1 + IMPORTS;
        assert!(
            most <= bound,
            "the pass held {most} scope keys of {FILES} files at once, over one file's {} and one a file",
            1 + IMPORTS
        );
    }
}
