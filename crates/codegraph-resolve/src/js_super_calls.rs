//! A TS/JS call written `super.run(…)` runs the method of the class's parent
//! (upstream `js-super-calls.ts`, `ab92c90a` #2818): the one the class
//! `extends`, or the nearest ancestor of that one that has the method, and a
//! static method's `super` reaches the parent's static methods. The
//! extractor keeps the call under its bare name, so the name strategies
//! answered for it: inside an override of `run` they found the calling
//! method itself, a self-edge the self-call gate then declined, and
//! elsewhere they took any method of the name, like a sibling class's `run`
//! in the same file, or a project `connectedCallback` for a web component
//! whose parent is `HTMLElement`.
//!
//! The parent comes from the class's resolved `extends` edge, which the
//! resolver persists before it resolves calls (`wiring_first`). A parent
//! outside the project, or an ancestry without the method, links nothing:
//! never a guess by name.

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::strip_comments::{CommentLang, blank_string_contents, strip_comments_for_regex};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// The languages whose `super` calls are read where each call starts.
const SUPER_CALL_LANGUAGES: [Language; 4] = [
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
];

/// How far up a class's ancestry a `super` call is looked for.
const MAX_ANCESTRY: usize = 8;

/// How many functions a call may be nested in inside its class member
/// (`run() { const go = () => super.run(); }`).
const MAX_NESTING: usize = 4;

/// Whether `super` calls of `language` are read where each call starts
/// ([`is_js_super_call_site`]).
pub(crate) fn is_js_super_call_language(language: Language) -> bool {
    SUPER_CALL_LANGUAGES.contains(&language)
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$')
}

/// Whether `text` starts with `super`, then a `.` and `name` with only
/// whitespace between, and no identifier character after the name
/// (upstream's `^super\s*\.\s*name(?![\w$])`).
fn starts_with_super_member(text: &str, name: &str) -> bool {
    let Some(rest) = text.strip_prefix("super") else {
        return false;
    };
    let Some(rest) = rest.trim_start().strip_prefix('.') else {
        return false;
    };
    let Some(after) = rest.trim_start().strip_prefix(name) else {
        return false;
    };
    !after.bytes().next().is_some_and(is_word_byte)
}

/// Whether the call `reference` records is written on `super` where it
/// starts: `super.run(…)`, the member on the next line or two included. Only
/// the call's own position counts, so a `this.run()` on the same line is not
/// one.
pub(crate) fn is_js_super_call_site(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    if reference.reference_kind != EdgeKind::Calls
        || !is_js_super_call_language(reference.language)
        || !crate::name_matcher::is_simple_js_identifier(&reference.reference_name)
    {
        return false;
    }
    let (Ok(line), Ok(column)) = (
        usize::try_from(reference.line),
        usize::try_from(reference.column),
    ) else {
        return false;
    };
    let Some(index) = line.checked_sub(1) else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(text) = facts.raw_line(index) else {
        return false;
    };
    let Some(rest) = text.get(column..) else {
        return false;
    };
    if !rest.starts_with("super") {
        return false;
    }
    let name = reference.reference_name.as_str();
    if starts_with_super_member(rest, name) {
        return true;
    }
    let lines: Vec<&str> = (index..index + 3)
        .map_while(|at| facts.raw_line(at))
        .collect();
    lines
        .join("\n")
        .get(column..)
        .is_some_and(|written| starts_with_super_member(written, name))
}

/// The method a TS/JS `super.name(…)` call runs (see the module comment).
/// `None` when the call isn't written on `super`, or the index can't place
/// it in a member of a class (an object literal's method, an anonymous
/// class expression's), which leaves it to the other strategies;
/// `Some(None)` when no ancestor the project declares has the method.
pub(crate) fn match_js_super_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if !context.reads_superclass_nodes() || !is_js_super_call_site(reference, context) {
        return None;
    }
    let caller = context.get_node_by_id(&reference.from_node_id)?;
    let (member, class) = class_member_around(&caller, context)?;
    if writes_class_before(&member, reference, context) {
        return None;
    }
    Some(
        inherited_method(&class, &reference.reference_name, member.is_static, context).map(
            |target| {
                ResolvedRef::new(
                    reference.clone(),
                    target.id,
                    0.9,
                    ResolvedBy::InstanceMethod,
                )
            },
        ),
    )
}

/// The class member a call made in `caller` belongs to, and its class: the
/// caller itself when it is a method or a field of a class, or the member
/// an arrow function nested in it is written in, whose `super` is the
/// member's. A `function` can't use `super`, so a function node named under
/// a member is an arrow function.
fn class_member_around(caller: &Node, context: &dyn ResolutionContext) -> Option<(Node, Node)> {
    let mut member = caller.clone();
    let mut depth = 0;
    while member.kind == NodeKind::Function && depth < MAX_NESTING {
        member = owner_of(&member, context, |node| {
            matches!(
                node.kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Property
            )
        })?;
        depth += 1;
    }
    if !matches!(member.kind, NodeKind::Method | NodeKind::Property) {
        return None;
    }
    let class = owner_of(&member, context, |node| node.kind == NodeKind::Class)?;
    Some((member, class))
}

/// The node `node` is declared in, by its qualified name, in its file and
/// around it.
fn owner_of(
    node: &Node,
    context: &dyn ResolutionContext,
    accept: impl Fn(&Node) -> bool,
) -> Option<Node> {
    let cut = node.qualified_name.rfind("::").filter(|cut| *cut > 0)?;
    context
        .get_nodes_by_qualified_name_shared(&node.qualified_name[..cut])
        .into_iter()
        .find(|owner| {
            accept(owner)
                && owner.file_path == node.file_path
                && owner.start_line <= node.start_line
                && owner.end_line >= node.end_line
        })
        .map(|owner| owner.as_ref().clone())
}

/// Whether `text` holds the word `class`, with no identifier character, `$`
/// or `.` before it and no identifier character or `$` after it (upstream's
/// `(?<![\w$.])class(?![\w$])`).
fn has_class_word(text: &str) -> bool {
    let bytes = text.as_bytes();
    text.match_indices("class").any(|(at, word)| {
        let before = at.checked_sub(1).map(|index| bytes[index]);
        let after = bytes.get(at + word.len()).copied();
        !before.is_some_and(|byte| is_word_byte(byte) || byte == b'.')
            && !after.is_some_and(is_word_byte)
    })
}

/// Whether a `class` is written between where `member` starts and the call,
/// outside comments and strings: an anonymous class expression's methods
/// have no nodes, so a call in one is recorded from the member around it
/// (`make() { return class extends Other { run() { super.run(); } }; }`),
/// and its `super` is that class's.
fn writes_class_before(
    member: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if member.start_line > reference.line {
        return false;
    }
    let (Ok(first), Ok(last)) = (
        usize::try_from(member.start_line - 1),
        usize::try_from(reference.line - 1),
    ) else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let mut span: Vec<String> = (first..=last)
        .map(|index| facts.raw_line(index).unwrap_or("").to_string())
        .collect();
    let column = usize::try_from(reference.column).unwrap_or(0);
    if let Some(tail) = span.last_mut() {
        let end = floor_boundary(tail, column);
        tail.truncate(end);
    }
    let start = usize::try_from(if member.start_line == reference.line {
        member.start_column.min(reference.column)
    } else {
        member.start_column
    })
    .unwrap_or(0);
    if let Some(head) = span.first_mut() {
        let from = floor_boundary(head, start);
        head.replace_range(..from, "");
    }
    let text = span.join("\n");
    if !has_class_word(&text) {
        return false;
    }
    has_class_word(&blank_string_contents(&strip_comments_for_regex(
        &text,
        CommentLang::JavaScript,
    )))
}

/// The largest char boundary of `text` at or below byte `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// The nearest method named `name` of `class`'s ancestors, static or
/// instance as asked, breadth-first through their `extends` edges.
fn inherited_method(
    class: &Node,
    name: &str,
    is_static: bool,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(class.id.clone());
    let mut level = superclasses_of(class, context);
    let mut depth = 0;
    while depth < MAX_ANCESTRY && !level.is_empty() {
        let mut next = Vec::new();
        for parent in level {
            if !seen.insert(parent.id.clone()) {
                continue;
            }
            if let Some(own) = own_method(&parent, name, is_static, context) {
                return Some(own);
            }
            next.extend(superclasses_of(&parent, context));
        }
        level = next;
        depth += 1;
    }
    None
}

/// The TS/JS classes `class` extends, through its own resolved `extends`
/// edges alone: never an interface or a class it only implements.
fn superclasses_of(class: &Node, context: &dyn ResolutionContext) -> Vec<Node> {
    context
        .get_superclass_nodes(&class.id)
        .into_iter()
        .filter(|node| node.kind == NodeKind::Class && is_js_super_call_language(node.language))
        .map(|node| node.as_ref().clone())
        .collect()
}

/// A method `class` itself declares under `name`, static or instance as
/// asked. Of a TypeScript method's overload signatures and its body, the
/// body, which comes last.
fn own_method(
    class: &Node,
    name: &str,
    is_static: bool,
    context: &dyn ResolutionContext,
) -> Option<Node> {
    context
        .get_nodes_by_qualified_name_shared(&format!("{}::{name}", class.qualified_name))
        .into_iter()
        .filter(|method| {
            method.kind == NodeKind::Method
                && method.file_path == class.file_path
                && method.start_line >= class.start_line
                && method.end_line <= class.end_line
                && method.is_static == is_static
        })
        .max_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        })
        .map(|method| method.as_ref().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_super_member_is_read_as_written() {
        assert!(starts_with_super_member("super.run();", "run"));
        assert!(starts_with_super_member("super . run()", "run"));
        assert!(starts_with_super_member("super\n      .run();", "run"));
        assert!(!starts_with_super_member("super.runner()", "run"));
        assert!(!starts_with_super_member("super.run$()", "run"));
        assert!(!starts_with_super_member("superb.run()", "run"));
        assert!(!starts_with_super_member("super()", "run"));
        assert!(!starts_with_super_member("this.run()", "run"));
    }

    #[test]
    fn the_class_word_is_a_word_of_its_own() {
        assert!(has_class_word("return class extends Other {"));
        assert!(has_class_word("(class{"));
        assert!(!has_class_word("const kind = classes;"));
        assert!(!has_class_word("x.class"));
        assert!(!has_class_word("$class"));
        assert!(!has_class_word("subclass"));
        assert!(!has_class_word("class$"));
    }
}
