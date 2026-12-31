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
