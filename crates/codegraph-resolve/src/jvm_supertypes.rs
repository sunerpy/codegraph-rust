//! JVM and C# supertypes as they are written (upstream #3051, `25144678`):
//! a supertype written through its enclosing type, `Outer.Inner`, names the
//! nested type it spells, and an inherited method is asked of each supertype
//! by the chain of types that names it before its simple name.

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;

use crate::name_matcher::same_language_family;
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef, is_inheritance_ref};

/// The kinds a dotted supertype can name (upstream `DOTTED_SUPERTYPE_KINDS`,
/// and `JVM_DECLARED_TYPE_KINDS` of the walk by chain).
fn is_supertype_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Struct | NodeKind::Trait | NodeKind::Enum
    )
}

/// `written` without its type arguments (two levels deep, upstream's
/// `/<[^<>]*(?:<[^<>]*>[^<>]*)*>/g`) and white space.
fn without_arguments(written: &str) -> String {
    static ARGS: OnceLock<Regex> = OnceLock::new();
    ARGS.get_or_init(|| Regex::new(r"<[^<>]*(?:<[^<>]*>[^<>]*)*>").expect("type arguments"))
        .replace_all(written, "")
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect()
}

/// `^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)+$`: two or more segments.
fn is_dotted_path(written: &str) -> bool {
    let mut segments = 0usize;
    for segment in written.split('.') {
        let mut chars = segment.chars();
        let starts = chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$');
        if !starts || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$') {
            return false;
        }
        segments += 1;
    }
    segments > 1
}

/// A supertype written through its enclosing type (upstream
/// `matchDottedSupertype`): Java's `class Named extends Outer.Inner`,
/// `implements Api.Listener` or `new Api.Listener() { … }`, Kotlin's `class
/// K : Outer.Inner()` or `object : Api.Listener`, C#'s `class N :
/// Outer.IListener`, or one written in full (`com.x.Outer.Inner`). The index
/// names a nested type `p::Outer::Inner`, so the written path is the tail of
/// its qualified name. A path not written in full must start at a type the
/// file can name: in its own file, package or namespace, or one it imports
/// (C#: one its usings reach). Of several, the one nearest to the file in
/// the tree, or none when two are as near.
///
/// `None` when the reference is no such supertype or no project type has the
/// path (a library's), for the other strategies; `Some(None)` when the
/// path's types are all out of reach or tie.
pub(crate) fn match_dotted_supertype(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    // A Kotlin object expression's `instantiates` names its supertype as
    // written too.
    if !matches!(
        reference.language,
        Language::Java | Language::Kotlin | Language::CSharp
    ) || !(is_inheritance_ref(reference.reference_kind)
        || (reference.language == Language::Kotlin
            && reference.reference_kind == EdgeKind::Instantiates))
    {
        return None;
    }
    // Every dotted path writes a `.`.
    if !reference.reference_name.contains('.') {
        return None;
    }
    let written = without_arguments(&reference.reference_name);
    if !is_dotted_path(&written) {
        return None;
    }
    let parts: Vec<&str> = written.split('.').collect();
    let suffix = format!(".{written}");
    let candidates: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(parts[parts.len() - 1])
        .into_iter()
        .filter(|node| {
            if !is_supertype_kind(node.kind)
                || !same_language_family(node.language, reference.language)
                || node.id == reference.from_node_id
            {
                return false;
            }
            let dotted = node.qualified_name.replace("::", ".");
            dotted == written || dotted.ends_with(&suffix)
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let visible: Vec<&Arc<Node>> = candidates
        .iter()
        .filter(|node| path_root_visible(node, &written, &parts, reference, context))
        .collect();
    let chosen = match visible.as_slice() {
        [] => return Some(None),
        [only] => *only,
        _ => {
            let from_dirs = directories(&reference.file_path);
            let closeness = |node: &Node| {
                directories(&node.file_path)
                    .iter()
                    .zip(&from_dirs)
                    .take_while(|(a, b)| a == b)
                    .count()
            };
            let mut ranked: Vec<(usize, &Arc<Node>)> = visible
                .iter()
                .map(|node| (closeness(node), *node))
                .collect();
            ranked.sort_by_key(|entry| std::cmp::Reverse(entry.0));
            if ranked[0].0 == ranked[1].0 {
                return Some(None);
            }
            ranked[0].1
        }
    };
    Some(Some(ResolvedRef::new(
        reference.clone(),
        chosen.id.clone(),
        0.9,
        ResolvedBy::QualifiedName,
    )))
}

/// A file's directories, without the file's own name.
fn directories(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    parts
}

/// Whether the file of `reference` can name the type the written path of
/// `node` starts at: `p::Outer` for `p::Outer::Inner` written `Outer.Inner`.
/// A path written in full, and a type of the file itself, always.
fn path_root_visible(
    node: &Node,
    written: &str,
    parts: &[&str],
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if node.qualified_name.replace("::", ".") == written || node.file_path == reference.file_path {
        return true;
    }
    let segments: Vec<&str> = node.qualified_name.split("::").collect();
    let root_qualified = segments[..segments.len().saturating_sub(parts.len() - 1)].join("::");
    let package = root_qualified
        .split_once("::")
        .map_or("", |(package, _)| package);
    let root_dotted = root_qualified.replace("::", ".");
    match reference.language {
        Language::Java => crate::java_scope::file_names_type_root(
            &reference.file_path,
            package,
            &root_dotted,
            context,
        ),
        Language::Kotlin => context
            .source_facts(&reference.file_path)
            .is_some_and(|facts| {
                facts
                    .kotlin_file_scope()
                    .names_type_root(package, &root_dotted)
            }),
        _ => context
            .get_nodes_by_qualified_name_shared(&root_qualified)
            .into_iter()
            .find(|root| is_supertype_kind(root.kind))
            .is_some_and(|root| {
                let first = RefView {
                    reference_name: parts[0].to_string(),
                    ..reference.clone()
                };
                crate::csharp_types::is_csharp_type_visible(&root, &first, context)
            }),
    }
}

/// The supertypes of the `language` types named `type_name` (`LegacyBuilder`,
/// or a chain, `AssistantMessage::Builder`), each with the chain of types
/// that names it, its package dropped, and its simple name (upstream
/// `jvmSupertypeChains`): a nested supertype (`extends
/// AssistantMessage.Builder<T>`) is asked as `AssistantMessage::Builder`
/// before every `Builder` of the project is. The types are read in path
/// order and their supertypes in the order the clauses write them.
pub(crate) fn jvm_supertype_chains(
    type_name: &str,
    language: Language,
    context: &dyn ResolutionContext,
) -> Vec<(String, String)> {
    let simple = type_name.rsplit("::").next().unwrap_or(type_name);
    let suffix = format!("::{type_name}");
    let mut types: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(simple)
        .into_iter()
        .filter(|node| {
            node.language == language
                && is_supertype_kind(node.kind)
                && (type_name == simple
                    || node.qualified_name == type_name
                    || node.qualified_name.ends_with(&suffix))
        })
        .collect();
    types.sort_by(|a, b| {
        (&a.file_path, a.start_line, a.start_column, &a.id).cmp(&(
            &b.file_path,
            b.start_line,
            b.start_column,
            &b.id,
        ))
    });
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for node in types {
        for supertype in context.get_supertype_nodes(&node.id) {
            if supertype.name.is_empty() || supertype.name == simple {
                continue;
            }
            let segments: Vec<&str> = supertype.qualified_name.split("::").collect();
            let first = segments[..segments.len().saturating_sub(1)]
                .iter()
                .position(|segment| segment.starts_with(|c: char| c.is_ascii_uppercase()))
                .unwrap_or(segments.len().saturating_sub(1));
            let chain = segments[first..].join("::");
            if seen.insert(chain.clone()) {
                out.push((chain, supertype.name.clone()));
            }
        }
    }
    out
}

/// The declaration holding the first anonymous class `qualified_name` passes
/// through, and that class's line: `(k::Host::wire, 12)` of
/// `k::Host::wire::<Listener$anon@12>::onEvent` (upstream #3051
/// `ANON_MEMBER_QN`, `^(.+?)::<[^<>:]*\$anon@(\d+)>(?:::|$)`).
pub(crate) fn anonymous_holder(qualified_name: &str) -> Option<(&str, i64)> {
    static ANON: OnceLock<Regex> = OnceLock::new();
    if !qualified_name.contains("$anon@") {
        return None;
    }
    let anon = ANON.get_or_init(|| {
        Regex::new(r"^(.+?)::<[^<>:]*\$anon@([0-9]+)>(?:::|$)").expect("anonymous member")
    });
    let caps = anon.captures(qualified_name)?;
    let line = caps.get(2)?.as_str().parse().ok()?;
    Some((caps.get(1)?.as_str(), line))
}

/// A member of an anonymous class, Java's `new T() { … }` or Kotlin's
/// `object : T { … }`: its qualified name passes through `<T$anon@line>`.
pub(crate) fn is_anonymous_member(node: &Node) -> bool {
    anonymous_holder(&node.qualified_name).is_some()
}

/// An anonymous class itself, named `<T$anon@line>`.
pub(crate) fn is_anonymous_class(node: &Node) -> bool {
    node.name.starts_with('<') && node.name.contains("$anon@")
}

/// The lines a member of an anonymous class is named in (upstream #3051
/// `isLexicallyReachable`): those of the declaration holding the class,
/// in its own file only, so a bare `block()` elsewhere is never an object's
/// `override val block`. The holder is the declaration of that name around
/// the class's own line (overloads share the name); a Kotlin extension
/// function is named by its receiver instead (`String::produce`), so with
/// none of that name the innermost function, method or property around the
/// line holds it; with none at all, any line of the file. `None` for a node
/// no anonymous class holds.
pub(crate) fn anonymous_member_scope(
    candidate: &Node,
    context: &dyn ResolutionContext,
) -> Option<(i64, i64)> {
    let (holder, at) = anonymous_holder(&candidate.qualified_name)?;
    let end_of = |node: &Node| {
        if node.end_line != 0 {
            node.end_line
        } else {
            node.start_line
        }
    };
    let holds = |node: &Node| node.start_line <= at && end_of(node) >= at;
    let named: Vec<Arc<Node>> = context
        .get_nodes_by_qualified_name_shared(holder)
        .into_iter()
        .filter(|node| node.file_path == candidate.file_path && holds(node))
        .collect();
    if !named.is_empty() {
        let start = named.iter().map(|node| node.start_line).min()?;
        let end = named.iter().map(|node| end_of(node)).max()?;
        return Some((start, end));
    }
    let innermost = context
        .get_nodes_in_file_shared(&candidate.file_path)
        .into_iter()
        .filter(|node| {
            matches!(
                node.kind,
                NodeKind::Function
                    | NodeKind::Method
                    | NodeKind::Constant
                    | NodeKind::Field
                    | NodeKind::Variable
                    | NodeKind::Property
            ) && holds(node)
                && !node.qualified_name.contains("$anon@")
        })
        .max_by(|a, b| {
            (a.start_line, a.start_column, &b.id).cmp(&(b.start_line, b.start_column, &a.id))
        });
    Some(innermost.map_or((i64::MIN, i64::MAX), |node| {
        (node.start_line, end_of(&node))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_anonymous_member_names_the_declaration_holding_its_class() {
        assert_eq!(
            anonymous_holder("k::Host::wire::<Listener$anon@12>::onEvent"),
            Some(("k::Host::wire", 12))
        );
        assert_eq!(
            anonymous_holder("k::Host::wire::<Listener$anon@12>"),
            Some(("k::Host::wire", 12))
        );
        assert_eq!(
            anonymous_holder("v::W::V::<Visitor$anon@4>::a::<Runnable$anon@5>::run"),
            Some(("v::W::V", 4))
        );
        assert_eq!(anonymous_holder("<Listener$anon@12>::onEvent"), None);
        assert_eq!(anonymous_holder("k::Host::wire"), None);
    }

    #[test]
    fn a_dotted_path_has_two_identifier_segments() {
        assert!(is_dotted_path("Outer.Inner"));
        assert!(is_dotted_path("com.x.Outer.$Inner_2"));
        assert!(!is_dotted_path("Outer"));
        assert!(!is_dotted_path("Outer..Inner"));
        assert!(!is_dotted_path("Outer.2Inner"));
        assert!(!is_dotted_path(".Inner"));
    }

    #[test]
    fn type_arguments_and_white_space_are_left_out() {
        assert_eq!(
            without_arguments("Message.Builder<Map<K, V>>"),
            "Message.Builder"
        );
        assert_eq!(without_arguments("Base<\n    A<B>,\n    C>"), "Base");
        assert_eq!(without_arguments("a . B"), "a.B");
    }
}
