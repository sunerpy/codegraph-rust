//! What a TypeScript or JavaScript call's typed receiver is (B-TS3).
//!
//! - The class a written type names is the one the file's import binds
//!   under the type's head, read through re-exports, `import type`, a
//!   namespace import, an alias, a default import and `require`, under that
//!   declaration's own name (upstream `tsImportedTypeFile`, #2641; the alias
//!   and the default import under their declaration's name are the port's,
//!   B 87's c1 and B 90's n1 of the X25 review). [`ts_import_binding`].
//!
//! - A type an annotation writes with brackets after it: an array of it
//!   (`items: Item[]`) calls an array's own method on the array, which no
//!   project class declares, and any other method on one of its elements
//!   under the array's name (`d.forEach(d => d.dispose())`), so on the
//!   element's class (upstream #2639). [`read_bracketed`].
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

/// The methods an array has: `Array.prototype`'s and those every object
/// inherits (upstream `JS_ARRAY_METHODS`, #2639). Sorted for binary search.
pub(crate) const JS_ARRAY_METHODS: [&str; 42] = [
    "at",
    "concat",
    "copyWithin",
    "entries",
    "every",
    "fill",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "flat",
    "flatMap",
    "forEach",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "isPrototypeOf",
    "join",
    "keys",
    "lastIndexOf",
    "map",
    "pop",
    "propertyIsEnumerable",
    "push",
    "reduce",
    "reduceRight",
    "reverse",
    "shift",
    "slice",
    "some",
    "sort",
    "splice",
    "toLocaleString",
    "toReversed",
    "toSorted",
    "toSpliced",
    "toString",
    "unshift",
    "valueOf",
    "values",
    "with",
];

/// Whether `name` is a method every array has ([`JS_ARRAY_METHODS`]).
pub(crate) fn is_js_array_method(name: &str) -> bool {
    JS_ARRAY_METHODS.binary_search(&name).is_ok()
}

/// The element type of an array type an annotation gave (`Item[]`, `Item
/// []` → `Item`; upstream `arrayElementType`, `/^(.+?)\s*\[\s*\]$/`), or
/// `None`.
pub(crate) fn array_element_type(written: &str) -> Option<&str> {
    let open = written.strip_suffix(']')?;
    let at = open.rfind('[')?;
    if !open[at + 1..].trim().is_empty() {
        return None;
    }
    let element = open[..at].trim_end();
    (!element.is_empty()).then_some(element)
}

/// What a typed call's type, written with brackets after it, says
/// ([`read_bracketed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Bracketed {
    /// An array's own method on an array: no project method, and no guess
    /// by the method's name.
    ArrayMethod,
    /// Any other method on an array: an element's, of this type, as the
    /// annotation writes it and as a name.
    Element { written: String, name: String },
    /// Anything else: the type before the brackets, as before.
    Plain(String),
}

/// What the type `inferred` (normalized, as a typed call reads it: `Item[]`,
/// `Widget['inputEditor']`), annotated as `written`, says of a call of
/// `method` on its value (upstream #2639).
pub(crate) fn read_bracketed(inferred: &str, written: &str, method: &str) -> Bracketed {
    if let Some(element) = array_element_type(inferred) {
        if is_js_array_method(method) {
            return Bracketed::ArrayMethod;
        }
        let written = array_element_type(written).unwrap_or(element);
        return Bracketed::Element {
            written: written.to_string(),
            name: element.to_string(),
        };
    }
    let plain = match inferred.rfind('[') {
        Some(at) => inferred[..at].trim_end(),
        None => inferred,
    };
    Bracketed::Plain(plain.to_string())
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
    fn array_methods_are_sorted_and_read_by_name() {
        assert!(JS_ARRAY_METHODS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(is_js_array_method("find") && is_js_array_method("with"));
        assert!(!is_js_array_method("flush") && !is_js_array_method("get"));
    }

    #[test]
    fn array_types_give_their_element_and_other_brackets_their_head() {
        assert_eq!(array_element_type("Item[]"), Some("Item"));
        assert_eq!(array_element_type("Item [ ]"), Some("Item"));
        assert_eq!(array_element_type("Item[][]"), Some("Item[]"));
        assert_eq!(array_element_type("Widget['a']"), None);
        assert_eq!(array_element_type("[]"), None);
        assert_eq!(
            read_bracketed("Item[]", "Item<K>[]", "find"),
            Bracketed::ArrayMethod
        );
        assert_eq!(
            read_bracketed("Item[]", "Item<K>[]", "flush"),
            Bracketed::Element {
                written: "Item<K>".to_string(),
                name: "Item".to_string()
            }
        );
        assert_eq!(
            read_bracketed("Widget['inputEditor']", "Widget['inputEditor']", "find"),
            Bracketed::Plain("Widget".to_string())
        );
    }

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
