//! The module a Python import statement names.
//!
//! The extractor refs the module of `from X import y` where the statement
//! starts, at the import node it makes of it, and each module of `import X,
//! Y as Z` where the module's name is written, inside the statement's import
//! node. Such a reference names a module or a package, never a symbol:
//! `from app import email` is no use of a variable named `app` (upstream
//! #2603), and `import time` is the standard library's module, not a project
//! function named `time` (upstream #3331). What resolves it to anything but a
//! file is dropped, whichever strategy chose it.
//!
//! The statement is told from the import nodes of the reference's file,
//! which the extractor records with the statement's text as their signature,
//! read once per file and pass: the names a from-import takes sit inside a
//! `from` statement's node but never where it starts, and nothing but a
//! module is referenced inside an `import` statement's node. Reading a file
//! is one pass over its nodes and a sort of each name's import statements;
//! telling a reference is a hash lookup and a binary search.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

#[cfg(test)]
thread_local! {
    /// The steps the readers have taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

/// Where the import nodes of one name sit in a Python file: the start of
/// each a `from` statement made, and the span of each an `import` statement
/// made, in start order. Statements never overlap, so a position is inside
/// one of the latter only if it is inside the last that starts before it.
#[derive(Debug, Default)]
pub(crate) struct NameSpans {
    from_starts: HashSet<(i64, i64)>,
    imports: Vec<((i64, i64), (i64, i64))>,
}

impl NameSpans {
    /// Whether a reference of this name at `at` is a statement's module:
    /// where a from-import's node starts, or inside an import statement's.
    /// A hash lookup and a binary search.
    fn holds(&self, at: (i64, i64)) -> bool {
        step!(1);
        if self.from_starts.contains(&at) {
            return true;
        }
        let before = self.imports.partition_point(|&(start, _)| {
            step!(1);
            start < at
        });
        before > 0 && at <= self.imports[before - 1].1
    }
}

/// A Python file's import nodes by the module each names.
pub(crate) type ImportSpans = HashMap<String, NameSpans>;

/// The import spans of `nodes`, one file's: one pass over them, and a sort
/// of each name's import statements.
fn read_spans(nodes: &[Arc<Node>]) -> ImportSpans {
    let mut spans = ImportSpans::new();
    for node in nodes {
        step!(1);
        if node.kind != NodeKind::Import {
            continue;
        }
        let start = (node.start_line, node.start_column);
        let entry = match node.signature.as_deref() {
            Some(statement) if statement.starts_with("from") => {
                spans.entry(node.name.clone()).or_default()
            }
            Some(statement) if statement.starts_with("import") => {
                let entry = spans.entry(node.name.clone()).or_default();
                entry
                    .imports
                    .push((start, (node.end_line, node.end_column)));
                continue;
            }
            _ => continue,
        };
        entry.from_starts.insert(start);
    }
    for name in spans.values_mut() {
        name.imports.sort_unstable();
    }
    spans
}

/// Whether `reference` is the module a Python import statement names: the
/// `X` of `from X import y` or of `import X`.
pub(crate) fn is_statement_module_ref(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.language != Language::Python || reference.reference_kind != EdgeKind::Imports {
        return false;
    }
    let file = reference.file_path.as_str();
    let read = || read_spans(&context.get_nodes_in_file_shared(file));
    let spans = match context.source_facts(file) {
        Some(facts) => facts.python_import_spans(read),
        None => Arc::new(read()),
    };
    spans
        .get(&reference.reference_name)
        .is_some_and(|spans| spans.holds((reference.line, reference.column)))
}

/// `result`, unless `reference` is a Python statement's module and the
/// result is no file (upstream #2603, #3331).
pub(crate) fn gate_module_target(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if !is_statement_module_ref(reference, context) {
        return Some(result);
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    matches!(target.kind, NodeKind::File | NodeKind::Module).then_some(result)
}

/// `result`, unless `reference` is a name a Python from-import binds only
/// under an alias (`h` of `from . import helpers as h`) and no import
/// answered it: the alias is what the module binds as the name it imports,
/// or the submodule of that name, both the import resolver's to find, and
/// never a namesake of the alias or of the name elsewhere (fail closed). A
/// name the file also imports unaliased keeps what answered it.
pub(crate) fn gate_aliased_name(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if result.resolved_by == ResolvedBy::Import
        || reference.language != Language::Python
        || reference.reference_kind != EdgeKind::Imports
    {
        return Some(result);
    }
    let mappings = context.get_import_mappings_shared(&reference.file_path, Language::Python);
    let mut bound = mappings
        .iter()
        .filter(|imp| imp.local_name == reference.reference_name)
        .peekable();
    let aliased = bound.peek().is_some()
        && bound.all(|imp| !imp.is_namespace && imp.exported_name != imp.local_name);
    (!aliased).then_some(result)
}

/// The file a Python statement's module `reference` names, linked as the
/// import resolver links a module (upstream #2823): a relative module from
/// the importer's package, and a dotted absolute one by the lookup `import
/// a.b.c` has always taken ([`crate::import_resolver::find_python_module_file`]).
/// An undotted absolute module (`import config`, `from app import email`)
/// is only the project root's `config.py` or `app/__init__.py`
/// ([`crate::import_resolver::resolve_import_path`]'s direct path): only the
/// package roots tell the standard library's `json` from a
/// `tests/fixtures/json.py`, or the package `users` from a deeper
/// `users/api/users.py`, where a path's suffix guesses wrong. `None` when no
/// indexed file is the module: it stays unresolved, and no other strategy
/// answers it.
pub(crate) fn resolve_statement_module(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let name = reference.reference_name.as_str();
    let file = if name.starts_with('.') {
        relative_module_file(name, &reference.file_path, context)
    } else if name.contains('.') {
        crate::import_resolver::find_python_module_file(name, context, &reference.file_path)
    } else {
        crate::import_resolver::resolve_import_path(
            name,
            &reference.file_path,
            Language::Python,
            context,
        )
        .filter(|file| *file != reference.file_path)
    }?;
    let node = context
        .get_nodes_in_file_shared(&file)
        .into_iter()
        .find(|node| node.kind == NodeKind::File)?;
    Some(ResolvedRef::new(
        reference.clone(),
        node.id.clone(),
        0.9,
        ResolvedBy::Import,
    ))
}

/// The file the relative module `name` of `from_file` is: `.` is the
/// importer's package, each further dot the package above, and the dotted
/// rest a module of it before a package of its name, as the statement's
/// names find it. `None` past the project root.
fn relative_module_file(
    name: &str,
    from_file: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let rest = name.trim_start_matches('.');
    let dots = name.len() - rest.len();
    let mut dir: Vec<&str> = from_file.split('/').collect();
    dir.pop();
    for _ in 1..dots {
        dir.pop()?;
    }
    if !rest.is_empty() {
        dir.extend(rest.split('.'));
    }
    let base = dir.join("/");
    let package = if base.is_empty() {
        "__init__.py".to_string()
    } else {
        format!("{base}/__init__.py")
    };
    let module = (!rest.is_empty()).then(|| format!("{base}.py"));
    module
        .into_iter()
        .chain(std::iter::once(package))
        .find(|candidate| candidate != from_file && context.is_indexed_file(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps() -> usize {
        STEPS.with(std::cell::Cell::get)
    }

    fn reset() {
        STEPS.with(|steps| steps.set(0));
    }

    fn import(name: &str, statement: &str, start: (i64, i64), end: (i64, i64)) -> Arc<Node> {
        Arc::new(Node {
            id: format!("import:{name}:{}:{}", start.0, start.1),
            kind: NodeKind::Import,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "m.py".to_string(),
            language: Language::Python,
            start_line: start.0,
            end_line: end.0,
            start_column: start.1,
            end_column: end.1,
            docstring: None,
            signature: Some(statement.to_string()),
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        })
    }

    /// A from-import's module where its statement starts, an import
    /// statement's modules inside it, and nothing else of the name.
    #[test]
    fn a_statement_module_is_told_by_where_the_reference_sits() {
        let nodes = vec![
            import("app", "from app import email", (1, 0), (1, 21)),
            import("os", "import os, time", (2, 0), (2, 15)),
            import("time", "import os, time", (2, 0), (2, 15)),
            import("time", "import time as t", (3, 4), (3, 20)),
            import("pkg", "from pkg import pkg", (4, 0), (4, 19)),
        ];
        let spans = read_spans(&nodes);
        assert!(spans["app"].holds((1, 0)));
        assert!(!spans["app"].holds((1, 16)));
        assert!(spans["os"].holds((2, 7)));
        assert!(spans["time"].holds((2, 11)));
        assert!(spans["time"].holds((3, 11)));
        assert!(!spans["time"].holds((3, 4)), "the statement's own start");
        assert!(!spans["time"].holds((5, 0)));
        assert!(spans["pkg"].holds((4, 0)));
        assert!(!spans["pkg"].holds((4, 16)), "the name a from-import takes");
    }

    /// Reading is linear in the file's nodes and a lookup logarithmic in the
    /// import statements of its name, whatever their count: 20,000 `import
    /// os` statements and a reference in each.
    #[test]
    fn reading_and_telling_are_bounded() {
        const N: i64 = 20_000;
        let nodes: Vec<Arc<Node>> = (1..=N)
            .map(|line| import("os", "import os", (line, 0), (line, 9)))
            .collect();
        reset();
        let spans = read_spans(&nodes);
        assert_eq!(steps(), N as usize);
        reset();
        for line in 1..=N {
            assert!(spans["os"].holds((line, 7)));
        }
        let per_reference = steps() / N as usize;
        assert!(
            per_reference <= 2 + 16,
            "{per_reference} steps per reference"
        );
    }
}
