//! Java records (upstream `3a93f57a`): a record's implicit component
//! accessor `x()` is reached only through what types its receiver (a typed
//! receiver, `Record::x`, `Record.x`) or from inside the record. A name-only
//! guess bound `result.content()` on a library type to any record with a
//! `content` component, so a name-only result that lands on one from outside
//! its record is no answer at all.

use codegraph_core::types::{Language, NodeKind};
use codegraph_extract::lang::{IMPLICIT_RECORD_ACCESSOR_DOC, RECORD_ACCESSOR_DECORATOR};

use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// `result` unless a name-only strategy (an exact-name or fuzzy match, or a
/// receiver-word guess) chose a Java record's implicit accessor for a
/// reference outside that record (upstream `isGuessedRecordAccessor`).
pub(crate) fn gate_record_accessor(
    result: Option<ResolvedRef>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let result = result?;
    if !(result.by_name
        || matches!(
            result.resolved_by,
            ResolvedBy::ExactMatch | ResolvedBy::Fuzzy
        ))
    {
        return Some(result);
    }
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if target.kind != NodeKind::Method
        || target.language != Language::Java
        || target.docstring.as_deref() != Some(IMPLICIT_RECORD_ACCESSOR_DOC)
        || !target
            .decorators
            .iter()
            .any(|decorator| decorator == RECORD_ACCESSOR_DECORATOR)
    {
        return Some(result);
    }
    let Some((record, _)) = target.qualified_name.rsplit_once("::") else {
        return None;
    };
    let inside = reference.file_path == target.file_path
        && context
            .get_nodes_in_file_shared(&target.file_path)
            .iter()
            .any(|node| {
                node.kind == NodeKind::Class
                    && node.qualified_name == record
                    && node.start_line <= reference.line
                    && node.end_line >= reference.line
            });
    inside.then_some(result)
}
