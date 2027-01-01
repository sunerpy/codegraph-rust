//! A named class expression's name is bound inside the expression alone
//! (upstream `js-class-expressions.ts`, `013b91c1` #2499):
//! `register(class Gadget {…})` declares no `Gadget` for the code around it,
//! where `new Gadget()` throws a `ReferenceError`. The extractor gives such
//! a class a node, so its members are its own and its `extends` is known,
//! and marks it with its head as its signature (`class Gadget`), which a
//! class declaration doesn't carry.
//!
//! The class's name is bound nowhere outside the expression, and its value
//! travels in ways resolution doesn't follow, except an import of what a
//! module exports. So the resolver reads a reference outside the class
//! expressions without their classes and members
//! ([`crate::types::ResolutionContext::class_expression_free_view`]): there
//! the reference means what it meant before those classes were indexed. A
//! binding of the same name around an expression, like the `Panel` of
//! `const Panel = class Panel {…}`, keeps the name, at the confidence it
//! had. A class a CommonJS module exports, `module.exports = class Router
//! {…}`, is the module's value, which every importer binds, so it isn't
//! scoped: it is read as a declaration is.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{Language, Node, NodeKind};
use regex::Regex;

use crate::source_facts::SourceFacts;
use crate::types::RefView;

/// Languages a class expression's class and the references to its name can
/// be written in: TS/JS, ArkTS, and the scripts of Vue, Svelte and Astro
/// files.
pub(crate) const CLASS_EXPRESSION_REF_LANGUAGES: [Language; 8] = [
    Language::TypeScript,
    Language::Tsx,
    Language::JavaScript,
    Language::Jsx,
    Language::ArkTs,
    Language::Vue,
    Language::Svelte,
    Language::Astro,
];

/// Whether a reference of `language` is read without the class expressions
/// outside them.
pub(crate) fn is_class_expression_ref_language(language: Language) -> bool {
    CLASS_EXPRESSION_REF_LANGUAGES.contains(&language)
}

/// Whether `node` is a class a named class expression declares.
pub(crate) fn is_js_class_expression(node: &Node) -> bool {
    node.kind == NodeKind::Class
        && node.signature.as_deref().is_some_and(|s| !s.is_empty())
        && is_class_expression_ref_language(node.language)
}

/// What the resolver knows of the classes named class expressions declare,
/// read once per resolution pass from the whole graph.
#[derive(Debug, Default)]
pub struct ClassExpressions {
    /// The classes, by name.
    by_name: HashMap<String, Vec<Arc<Node>>>,
    /// The classes, by the file that holds them.
    by_file: HashMap<String, Vec<Arc<Node>>>,
    /// The ids of the classes and of their members.
    hidden: HashSet<String>,
    /// The names only those classes and members carry, which name nothing
    /// where they are hidden: lit's DOM shims (`class HTMLElement`, `class
    /// Event`) would otherwise send every `HTMLElement` and `new Event()`
    /// across the project through the whole resolution only to find
    /// nothing, where before the name pre-filter dropped them.
    only_names: HashSet<String>,
}

impl ClassExpressions {
    /// The class expressions of a graph, `None` when it has none: `classes`
    /// is every class node, `nodes_in_file` a file's nodes, `named` the
    /// nodes of a name and `facts` a file's source, all of the whole graph.
    /// A class a CommonJS module exports is left out: the module binds it,
    /// so it is read as a declaration is.
    pub(crate) fn of(
        classes: &[Arc<Node>],
        nodes_in_file: impl Fn(&str) -> Vec<Arc<Node>>,
        named: impl Fn(&str) -> Vec<Arc<Node>>,
        facts: impl Fn(&str) -> Option<Arc<SourceFacts>>,
    ) -> Option<Self> {
        let mut index = Self::default();
        // A member is its class's when it is declared in its file under its
        // qualified name (`Widget::run` of `Widget`).
        let mut owners: HashSet<(String, String)> = HashSet::new();
        for class in classes {
            if !is_js_class_expression(class)
                || facts(&class.file_path)
                    .is_some_and(|facts| is_common_js_exported_class(class, &facts))
            {
                continue;
            }
            index
                .by_name
                .entry(class.name.clone())
                .or_default()
                .push(Arc::clone(class));
            index
                .by_file
                .entry(class.file_path.clone())
                .or_default()
                .push(Arc::clone(class));
            owners.insert((class.file_path.clone(), class.qualified_name.clone()));
            index.hidden.insert(class.id.clone());
        }
        if index.by_name.is_empty() {
            return None;
        }
        let mut files: Vec<&String> = index.by_file.keys().collect();
        files.sort();
        let mut hidden_names: HashSet<String> = index.by_name.keys().cloned().collect();
        for file in files {
            for node in nodes_in_file(file) {
                if !matches!(
                    node.kind,
                    NodeKind::Method | NodeKind::Property | NodeKind::Field
                ) {
                    continue;
                }
                let Some(cut) = node.qualified_name.rfind("::").filter(|cut| *cut > 0) else {
                    continue;
                };
                if owners.contains(&(
                    node.file_path.clone(),
                    node.qualified_name[..cut].to_string(),
                )) {
                    index.hidden.insert(node.id.clone());
                    hidden_names.insert(node.name.clone());
                }
            }
        }
        for name in hidden_names {
            if named(&name)
                .iter()
                .all(|node| index.hidden.contains(&node.id))
            {
                index.only_names.insert(name);
            }
        }
        Some(index)
    }

    /// Whether `node` is one of the classes or their members.
    pub(crate) fn hides(&self, node: &Node) -> bool {
        self.hidden.contains(&node.id)
    }

    /// Whether `file_path` holds one of the classes.
    pub(crate) fn holds_file(&self, file_path: &str) -> bool {
        self.by_file.contains_key(file_path)
    }

    /// The names only the classes and their members carry.
    pub(crate) fn only_names(&self) -> &HashSet<String> {
        &self.only_names
    }

    /// Whether `reference` is read without the classes: written outside
    /// every class expression, or naming one it is not written in. Written
    /// in one, a reference sees its class and the classes around it, as
    /// JavaScript scopes them, unless it names another one, which is bound
    /// only inside that one.
    pub(crate) fn hides_from(&self, reference: &RefView) -> bool {
        if !is_class_expression_ref_language(reference.language) {
            return false;
        }
        let name = reference.reference_name.as_str();
        let head = match name.find('.') {
            Some(dot) if dot > 0 => &name[..dot],
            _ => name,
        };
        let inside = self
            .by_file
            .get(&reference.file_path)
            .is_some_and(|classes| classes.iter().any(|class| written_in(class, reference)));
        if !inside {
            return true;
        }
        self.by_name
            .get(head)
            .is_some_and(|named| !named.iter().any(|class| written_in(class, reference)))
    }
}

/// The end of the text before a class a CommonJS module exports:
/// `module.exports = `, `exports.Router = `, `module.exports.Router = `.
fn commonjs_export_before() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"(?:^|[^0-9A-Za-z_$.])(?:module\.)?exports(?:\.[A-Za-z_$][0-9A-Za-z_$]*)?\s*=\s*$",
        )
        .expect("commonjs export prefix")
    })
}

/// Whether a class expression is what its CommonJS module exports, as in
/// `module.exports = class Router {…}` or `exports.Router = class Router
/// {…}`. An importer reaches that class, its statics and, through an
/// instance, its methods, as it reaches a declaration's.
pub(crate) fn is_common_js_exported_class(node: &Node, facts: &SourceFacts) -> bool {
    is_common_js_export_at(node.start_line, node.start_column, facts)
}

/// [`is_common_js_exported_class`] of a class starting at 1-based `line`
/// and byte `column`.
fn is_common_js_export_at(line: i64, column: i64, facts: &SourceFacts) -> bool {
    let Some(index) = usize::try_from(line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return false;
    };
    let Some(line) = facts.raw_line(index) else {
        return false;
    };
    let before = index
        .checked_sub(1)
        .and_then(|above| facts.raw_line(above))
        .unwrap_or("");
    let column = usize::try_from(column).unwrap_or(0).min(line.len());
    let mut cut = column;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    commonjs_export_before().is_match(&format!("{before}\n{}", &line[..cut]))
}

/// Whether the reference is written inside `node`'s source range.
fn written_in(node: &Node, reference: &RefView) -> bool {
    if node.file_path != reference.file_path {
        return false;
    }
    let after_start = reference.line > node.start_line
        || (reference.line == node.start_line && reference.column >= node.start_column);
    let before_end = reference.line < node.end_line
        || (reference.line == node.end_line && reference.column <= node.end_column);
    after_start && before_end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_class_a_commonjs_module_exports_is_read_where_it_is_written() {
        let exported = |source: &str, line: i64, column: i64| {
            is_common_js_export_at(line, column, &SourceFacts::new(Arc::from(source)))
        };
        assert!(exported("module.exports = class Router {};\n", 1, 17));
        assert!(exported("exports.Store = class StoreImpl {};\n", 1, 16));
        assert!(exported("module.exports.Store = class S {};\n", 1, 23));
        assert!(exported("module.exports =\n  class Router {};\n", 2, 2));
        assert!(!exported("register(class Hidden {});\n", 1, 9));
        assert!(!exported("const exports2 = class X {};\n", 1, 17));
        assert!(!exported("a.exports = class X {};\n", 1, 12));
        assert!(!exported("module.exports = [class X {}];\n", 1, 18));
    }
}
