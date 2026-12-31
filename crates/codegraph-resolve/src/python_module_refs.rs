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
//! module is referenced inside an `import` statement's node.

use std::collections::HashMap;
use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language, NodeKind};

use crate::types::{RefView, ResolutionContext, ResolvedRef};

/// Where an import node of a Python file sits, and whether a `from`
/// statement made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImportSpan {
    start: (i64, i64),
    end: (i64, i64),
    from: bool,
}

/// A Python file's import nodes by the module each names.
pub(crate) type ImportSpans = HashMap<String, Vec<ImportSpan>>;

fn read_spans(file: &str, context: &dyn ResolutionContext) -> ImportSpans {
    let mut spans = ImportSpans::new();
    for node in context.get_nodes_in_file_shared(file) {
        if node.kind != NodeKind::Import {
            continue;
        }
        let from = match node.signature.as_deref() {
            Some(statement) if statement.starts_with("from") => true,
            Some(statement) if statement.starts_with("import") => false,
            _ => continue,
        };
        spans
            .entry(node.name.clone())
            .or_default()
            .push(ImportSpan {
                start: (node.start_line, node.start_column),
                end: (node.end_line, node.end_column),
                from,
            });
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
    let spans = match context.source_facts(file) {
        Some(facts) => facts.python_import_spans(|| read_spans(file, context)),
        None => Arc::new(read_spans(file, context)),
    };
    let at = (reference.line, reference.column);
    spans.get(&reference.reference_name).is_some_and(|spans| {
        spans.iter().any(|span| {
            if span.from {
                span.start == at
            } else {
                span.start < at && at <= span.end
            }
        })
    })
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

/// The file a Python statement's module `reference` names, linked as the
/// import resolver links a module (upstream #2823): a relative module from
/// the importer's package, an absolute one, dotted or not, by the lookup the
/// statement's own names take ([`crate::import_resolver::python_import_target`]).
/// `None` when no indexed file is the module: it stays unresolved, and no
/// other strategy answers it.
pub(crate) fn resolve_statement_module(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let name = reference.reference_name.as_str();
    let file = if name.starts_with('.') {
        relative_module_file(name, &reference.file_path, context)
    } else {
        crate::import_resolver::python_import_target(name, &reference.file_path, context)
    }?;
    let node = context
        .get_nodes_in_file_shared(&file)
        .into_iter()
        .find(|node| node.kind == NodeKind::File)?;
    Some(ResolvedRef::new(
        reference.clone(),
        node.id.clone(),
        0.9,
        crate::types::ResolvedBy::Import,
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
