//! What a TypeScript or JavaScript call's typed receiver is (B-TS3).
//!
//! - The class a written type names is the one the file's import binds
//!   under the type's head, read through re-exports, `import type`, a
//!   namespace import, an alias, a default import and `require`, under that
//!   declaration's own name (upstream `tsImportedTypeFile`, #2641; the alias
//!   and the default import under their declaration's name are the port's,
//!   B 87's c1 and B 90's n1 of the X25 review). [`ts_import_binding`].
//!
//! Every answer reads the calling file's import mappings and the import
//! resolver's answer for one name, which depend on the file and the name
//! alone; the file's facts remember it per (name, language), so a typed
//! call costs at most one more import resolution per written type and file.

use codegraph_core::types::{EdgeKind, Language, NodeKind};

use crate::types::{RefView, ResolutionContext};

/// What a file's import binds under the head of a written type
/// ([`ts_import_binding`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TsImportBinding {
    /// The file imports no such name, or the import names a file (a
    /// namespace import written alone) or a node of the file itself: the
    /// caller reads the type as it did before.
    Unbound,
    /// A project declaration in another file: its own name and its file.
    Declared { name: String, file: String },
    /// The import binds no project node: a package's, or one that doesn't
    /// resolve.
    Outside,
    /// The import ends at an import statement in another file (a barrel's
    /// re-export of a module without the name): no declaration (upstream
    /// #965's rule that an import statement is no definition).
    Statement { file: String },
}

/// The leading `a.b.c` run of JavaScript identifiers in `text` (upstream's
/// `/^[A-Za-z_$][\w$]*(?:\.[A-Za-z_$][\w$]*)*/`), or `None`.
pub(crate) fn leading_dotted_identifier(text: &str) -> Option<&str> {
    let is_start = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c == b'$';
    let is_part = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let bytes = text.as_bytes();
    if !bytes.first().copied().is_some_and(is_start) {
        return None;
    }
    let mut end = 1;
    while end < bytes.len() && is_part(bytes[end]) {
        end += 1;
    }
    while end + 1 < bytes.len() && bytes[end] == b'.' && is_start(bytes[end + 1]) {
        end += 2;
        while end < bytes.len() && is_part(bytes[end]) {
            end += 1;
        }
    }
    Some(&text[..end])
}

/// What `file_path`'s import binds under the head of `written` (`Store`,
/// `two.Store`, `Store<K>[]`), resolved as resolution resolves the name from
/// `file_path`. Remembered per (name, language) in the file's facts.
pub(crate) fn ts_import_binding(
    written: &str,
    file_path: &str,
    language: Language,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> TsImportBinding {
    let Some(name) = leading_dotted_identifier(written.trim()) else {
        return TsImportBinding::Unbound;
    };
    let compute = || binding_of(name, file_path, language, reference, context);
    match context.source_facts(file_path) {
        Some(facts) => facts.ts_import_binding(name, language.as_str(), compute),
        None => compute(),
    }
}

/// [`ts_import_binding`] for a typed receiver written in `reference`'s own
/// file: [`TsImportBinding::Unbound`] when that file also declares a class
/// or interface of the written type's name, nested or not, since which of
/// the two a value has is not known from the file's names alone (B-TS1's
/// rule for a typed walk; the call reads the type as it did before).
pub(crate) fn ts_call_type_binding(
    written: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> TsImportBinding {
    let binding = ts_import_binding(
        written,
        &reference.file_path,
        reference.language,
        reference,
        context,
    );
    if binding == TsImportBinding::Unbound {
        return binding;
    }
    let declared = leading_dotted_identifier(written.trim())
        .and_then(|name| name.split('.').next())
        .is_some_and(|head| {
            context.get_nodes_by_name_shared(head).iter().any(|node| {
                node.file_path == reference.file_path
                    && matches!(node.kind, NodeKind::Class | NodeKind::Interface)
            })
        });
    if declared {
        TsImportBinding::Unbound
    } else {
        binding
    }
}

/// [`ts_import_binding`] of the dotted `name`, not remembered.
fn binding_of(
    name: &str,
    file_path: &str,
    language: Language,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> TsImportBinding {
    let Some(head) = name.split('.').next() else {
        return TsImportBinding::Unbound;
    };
    if !context
        .get_import_mappings(file_path, language)
        .iter()
        .any(|mapping| mapping.local_name == head)
    {
        return TsImportBinding::Unbound;
    }
    // The import resolver reads the name, its kind, file and language: the
    // view's site is the asking reference's, which it does not read for
    // these languages.
    let view = RefView {
        row_id: None,
        reference_name: name.to_string(),
        reference_kind: EdgeKind::References,
        file_path: file_path.to_string(),
        language,
        ..reference.clone()
    };
    let Some(node) = crate::import_resolver::resolve_via_import(&view, context)
        .and_then(|imported| context.get_node_by_id_shared(&imported.target_node_id))
    else {
        return TsImportBinding::Outside;
    };
    if node.kind == NodeKind::File || node.file_path == file_path {
        return TsImportBinding::Unbound;
    }
    if node.kind == NodeKind::Import {
        return TsImportBinding::Statement {
            file: node.file_path.clone(),
        };
    }
    TsImportBinding::Declared {
        name: node.name.clone(),
        file: node.file_path.clone(),
    }
}

/// The languages whose typed calls read the import of their type (upstream
/// `ESM_FAMILY`): the four script languages and ArkTS.
pub(crate) fn is_esm_family(language: Language) -> bool {
    matches!(
        language,
        Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Jsx
            | Language::ArkTs
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_dotted_identifiers_stop_at_the_first_non_identifier() {
        assert_eq!(leading_dotted_identifier("Store"), Some("Store"));
        assert_eq!(
            leading_dotted_identifier("two.Store<K>[]"),
            Some("two.Store")
        );
        assert_eq!(leading_dotted_identifier("Item[]"), Some("Item"));
        assert_eq!(leading_dotted_identifier("$a.b$"), Some("$a.b$"));
        assert_eq!(leading_dotted_identifier("a."), Some("a"));
        assert_eq!(leading_dotted_identifier("1a"), None);
        assert_eq!(leading_dotted_identifier(""), None);
    }
}
