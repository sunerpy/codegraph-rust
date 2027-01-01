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
//! - One of a type's properties (`ed: IChatWidget['inputEditor']`) has the
//!   type that property is declared with in the project class, interface or
//!   type alias it indexes, the one the call's file imports, and that type
//!   decides alone; its class is the one the declaring file imports or
//!   declares, an array property follows the array rules (upstream #2640).
//!   A property typed by a type parameter of the indexed type, or whose type
//!   isn't written there, says nothing new; either type bound outside the
//!   project, or an indexed type the file cannot see, types nothing.
//!   [`indexed_property_call`].
//!
//! - A call on an element of a class field, `this.items[0].save()`, which
//!   extraction records as `this.items[].save`, is on the element type the
//!   field's declaration writes (`Item[]`, `Array<Item>`, `ReadonlyArray<Item>`,
//!   `Record<string, Item>`), or on nothing: a type parameter of the class, a
//!   union with another type, an array of arrays or an element that is no
//!   plain name holds no one type (upstream `449eefa7`), nor does a class the
//!   call's file neither imports nor declares (#1566).
//!   [`field_element_type`], [`split_this_element_call`].
//!
//! - A call on a constructed object, `new C().m()`, which extraction records
//!   as `new C().m`, is on `C`: the class the file's import binds, under its
//!   own name, or the one of that name; a JS built-in (`RegExp`, `Map`) the
//!   file neither imports nor declares, a class from a package and one the
//!   import cannot find have no project method; an ES5 constructor function
//!   keeps its prototype method (upstream `0d46dba0`).
//!   [`match_new_receiver_call`].
//!
//! Every answer reads the calling file's import mappings and the import
//! resolver's answer for one name, which depend on the file and the name
//! alone; the file's facts remember it per (name, language), so a typed
//! call costs at most one more import resolution per written type and file.
//! The other readers read the reference's name or one declaration's line,
//! once each; the type-parameter reader reads a declaration's head of
//! [`TYPE_HEAD_LINES`] lines once per declaration, in steps linear in the
//! head ([`step!`]).

use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::source_facts::SourceFacts;
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

#[cfg(test)]
thread_local! {
    /// The steps the head reader has taken on this thread ([`step!`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `$n` steps, in a test build only: each byte the type-parameter
/// reader copies or looks at. The tests bound the steps by the head, so a
/// reading that grows faster than its input fails them however loaded the
/// machine is.
macro_rules! step {
    ($n:expr) => {
        #[cfg(test)]
        STEPS.with(|steps| steps.set(steps.get().saturating_add($n)));
    };
}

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

/// Whether a type written as `written`, which the import binds to the
/// declaration `name`, is read through the import alone: a namespace's
/// member (`lib.Cache`), or a name that is not the declaration's own (an
/// alias, a default import). A call on it takes the method the declaration
/// or its own chain has, or none ([`crate::name_matcher::es_method_on_declaration`]);
/// a type written under the declaration's name is also looked up by that
/// name, as before the import was read.
pub(crate) fn read_through_the_import(written: &str, name: &str) -> bool {
    leading_dotted_identifier(written.trim()).is_some_and(|head| head != name)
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
    // A default import binds the file; the type is the class, interface or
    // type alias of the written name there when the import's answer is a
    // guess at the first export, not the default the file states (redash's
    // `import Sorter from "./Sorter"` answers `compile` or another class
    // before `export default class Sorter`; upstream `newReceiverClass`).
    if name == head
        && context
            .get_import_mappings(file_path, language)
            .iter()
            .any(|mapping| mapping.local_name == head && mapping.is_default)
        && context
            .get_nodes_in_file_shared(&node.file_path)
            .iter()
            .any(|declared| {
                declared.name == head
                    && matches!(
                        declared.kind,
                        NodeKind::Class | NodeKind::Interface | NodeKind::TypeAlias
                    )
            })
        && crate::import_resolver::stated_default_of(&node.file_path, language, context)
            .is_none_or(|stated| stated.id != node.id || aliases_constructor(&stated, head))
    {
        return TsImportBinding::Declared {
            name: head.to_string(),
            file: node.file_path.clone(),
        };
    }
    TsImportBinding::Declared {
        name: node.name.clone(),
        file: node.file_path.clone(),
    }
}

/// A default `const Impl = Widget` constructs Widget. An interface or
/// nested class named Impl is unrelated. Only a bare initializer qualifies.
fn aliases_constructor(node: &Node, head: &str) -> bool {
    matches!(node.kind, NodeKind::Constant | NodeKind::Variable)
        && node
            .signature
            .as_deref()
            .and_then(|signature| signature.strip_prefix('='))
            .is_some_and(|value| value.trim() == head)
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

/// Whether what follows a declared type is the `[]` of an array of it, after
/// any type arguments (upstream `TS_ARRAY_SUFFIX`: `items: Item[]`, `items:
/// Item<K, V>[]`).
pub(crate) fn is_array_suffix(rest: &str) -> bool {
    let mut rest = rest.trim_start();
    if let Some(arguments) = rest.strip_prefix('<') {
        // The type arguments, one level of nesting, none of `;=(){}`.
        let mut depth = 1usize;
        let mut end = None;
        for (at, c) in arguments.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at + 1);
                        break;
                    }
                }
                ';' | '=' | '(' | ')' | '{' | '}' => return false,
                _ => {}
            }
        }
        let Some(end) = end else {
            return false;
        };
        rest = arguments[end..].trim_start();
    }
    rest.strip_prefix('[')
        .is_some_and(|inside| inside.trim_start().starts_with(']'))
}

/// `Name['key']` or `Name["key"]`, the key a plain name, as the owner's name
/// and the key (upstream's `/^([A-Za-z_$][\w$]*)\s*\[\s*(['"])([\w$]+)\2\s*\]$/`).
fn indexed_type(text: &str) -> Option<(&str, &str)> {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let open = text.find('[')?;
    let owner = text[..open].trim_end();
    if owner.is_empty()
        || owner.starts_with(|c: char| c.is_ascii_digit())
        || !owner.chars().all(is_word)
    {
        return None;
    }
    let inside = text[open + 1..].strip_suffix(']')?.trim();
    let quote = inside.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let key = inside[1..].strip_suffix(quote)?;
    (!key.is_empty() && key.chars().all(is_word)).then_some((owner, key))
}

/// The call of `method` on a value whose type is `indexed`, one of a
/// type's properties (`Widget['inputEditor']`; upstream
/// `tsIndexedPropertyType`, #2640): `Some` with the method of the type the
/// property is declared with, or `Some(None)` when that type has none, or
/// an array's own method is called on an array property; `None` when
/// `indexed` is no such property of a project class, interface or type
/// alias, or its type isn't written there (a getter, `typeof`, a type
/// parameter of the indexed type), and the value reads as the type it
/// indexes, as before. The indexed type is the one the call's file imports
/// under the name, else the one the call's file declares, whose own lines
/// alone are read (a key it inherits or lacks types nothing: another
/// file's type of the name is not the one the call sees); the property's
/// class, the one the declaring file imports or declares.
/// An indexed type or a property type the import binds to no project
/// declaration (a package's, one it cannot find) types nothing, nor does an
/// indexed type the call's file neither imports nor declares (#1566).
pub(crate) fn indexed_property_call(
    indexed: &str,
    method: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    let (written, key) = indexed_type(indexed)?;
    let (owner_name, bound) = match ts_call_type_binding(written, reference, context) {
        TsImportBinding::Declared { name, file } => (name, Some(file)),
        TsImportBinding::Outside | TsImportBinding::Statement { .. } => return Some(None),
        TsImportBinding::Unbound => {
            if !crate::name_matcher::is_receiver_type_bound_at_call_site(
                written, reference, context,
            ) {
                return None;
            }
            (written.to_string(), Some(reference.file_path.clone()))
        }
    };
    let owners = crate::name_matcher::prefer_call_site_file(
        context.get_nodes_by_name_shared(&owner_name),
        bound.as_deref().unwrap_or(&reference.file_path),
    );
    for owner in owners.iter().filter(|node| {
        bound.as_ref().is_none_or(|file| node.file_path == *file)
            && matches!(
                node.kind,
                NodeKind::Class | NodeKind::Interface | NodeKind::TypeAlias | NodeKind::Component
            )
            && crate::name_matcher::same_language_family(node.language, reference.language)
    }) {
        let Some(facts) = context.source_facts(&owner.file_path) else {
            continue;
        };
        let Some(declared) = facts.ts_field_declaration(&owner.id, key, |facts| {
            crate::name_matcher::scan_ts_field_declaration(facts, owner, key, context)
        }) else {
            continue;
        };
        // A type parameter of the indexed type names no type: `Emitter<T>`'s
        // `fire(event: T)`, which the reader takes for its `event`.
        if declared.value_type || ts_type_parameter(owner, &declared.type_name, context) {
            return None;
        }
        if declared.array && is_js_array_method(method) {
            return Some(None);
        }
        let Some(normalized) =
            crate::name_matcher::normalize_inferred_type_name(&declared.type_name)
        else {
            return Some(None);
        };
        let (type_name, file) = match ts_import_binding(
            &declared.type_name,
            &owner.file_path,
            owner.language,
            reference,
            context,
        ) {
            TsImportBinding::Declared { name, file } => {
                return Some(crate::name_matcher::es_method_on_declaration(
                    &name,
                    method,
                    &file,
                    reference,
                    context,
                    0.9,
                    ResolvedBy::InstanceMethod,
                ));
            }
            TsImportBinding::Statement { .. } | TsImportBinding::Outside => return Some(None),
            TsImportBinding::Unbound => (normalized, owner.file_path.clone()),
        };
        return Some(crate::name_matcher::resolve_method_on_type(
            &type_name,
            method,
            reference,
            context,
            0.9,
            ResolvedBy::InstanceMethod,
            Some(&file),
            0,
        ));
    }
    None
}

/// `this.<field>[].<method>` (an ES private `#field` too) as the field and
/// the method (upstream `/^this\.(#?[\w$]+)\[\]\.([\w$]+)$/`).
pub(crate) fn split_this_element_call(name: &str) -> Option<(&str, &str)> {
    let (field, method) = name.strip_prefix("this.")?.split_once("[].")?;
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let plain = field.strip_prefix('#').unwrap_or(field);
    (!plain.is_empty()
        && plain.chars().all(is_word)
        && !method.is_empty()
        && method.chars().all(is_word))
    .then_some((field, method))
}

/// Whether what follows a field's type joins it with another type, `| Other[]`
/// or `& Extra`; `| null` and `| undefined` do not (upstream
/// `tsJoinsAnotherType`).
pub(crate) fn joins_another_type(tail: &str) -> bool {
    let mut rest = tail;
    loop {
        let trimmed = rest.trim_start();
        let Some(after) = trimmed.strip_prefix('|') else {
            break;
        };
        let after = after.trim_start();
        let word = ["null", "undefined"].iter().find_map(|word| {
            after.strip_prefix(word).filter(|next| {
                !next
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
            })
        });
        match word {
            Some(next) => rest = next,
            None => break,
        }
    }
    rest.trim_start().starts_with(['|', '&'])
}

/// The type an element of a field holds, from the field's written `type`
/// and what follows it on the line (`rest`): `Item` of `Item[]`,
/// `Array<Item>`, `ReadonlyArray<Item>` and `Record<string, Item>` (upstream
/// `tsFieldElementType`, `449eefa7`). `None` for any other type, an array of
/// arrays, an element that is no plain type name (a union, a generic), or a
/// field typed as a union with another type (`Item[] | Other[]`); `| null`
/// and `| undefined` leave the element as it is.
pub(crate) fn field_element_type(type_name: &str, rest: &str) -> Option<String> {
    let plain = |text: &str| -> Option<String> {
        let text = text.trim();
        let mut chars = text.chars();
        (chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
            && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.')))
        .then(|| text.to_string())
    };
    let trimmed = rest.trim_start();
    if let Some(inside) = trimmed.strip_prefix('[')
        && let Some(after) = inside.trim_start().strip_prefix(']')
    {
        return (!after.trim_start().starts_with('[') && !joins_another_type(after))
            .then(|| type_name.to_string());
    }
    let (arguments, at) = match type_name {
        "Array" | "ReadonlyArray" => (1, 0),
        "Record" => (2, 1),
        _ => return None,
    };
    let inside = trimmed.strip_prefix('<')?;
    let mut depth = 0usize;
    let mut from = 0;
    let mut found: Vec<&str> = Vec::new();
    for (index, c) in inside.char_indices() {
        match c {
            '<' | '(' | '[' | '{' => depth += 1,
            '>' | ')' | ']' | '}' if depth > 0 => depth -= 1,
            ',' if depth == 0 => {
                found.push(&inside[from..index]);
                from = index + 1;
            }
            '>' => {
                found.push(&inside[from..index]);
                let after = &inside[index + 1..];
                if after.trim_start().starts_with('[') || joins_another_type(after) {
                    return None;
                }
                return if found.len() == arguments {
                    plain(found[at])
                } else {
                    None
                };
            }
            _ => {}
        }
    }
    None
}

/// `new <C>().<m>` as the constructor as written and the method (upstream
/// `NEW_RECEIVER_SHAPE`, `/^new ([\w$.]+)\(\)\.([\w$]+)$/`).
pub(crate) fn parse_new_receiver_call(name: &str) -> Option<(&str, &str)> {
    let (written, method) = name.strip_prefix("new ")?.split_once("().")?;
    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    (!written.is_empty()
        && written.chars().all(|c| is_word(c) || c == '.')
        && !method.is_empty()
        && method.chars().all(is_word))
    .then_some((written, method))
}

/// Resolve a [`parse_new_receiver_call`] call on the class constructed or
/// one of its supertypes (validated by `resolve_method_on_type`), or on a
/// function assigned onto an ES5 constructor function's prototype in its
/// file, or not at all (upstream `matchNewReceiverCall`, `0d46dba0`). The
/// class is the declaration the file's import binds under the written name,
/// in the file that declares it, of several sharing the name, and the
/// method that declaration or its own chain has, or none (B-TS3); with no
/// import, the class of the written name's last segment, but a JS built-in
/// (`new Map().get()`) only when the file declares a class of its name, and
/// none when the file can see neither the written name's head nor a class
/// of its last name and several files declare a class of the name
/// ([`namesake_files`], #1566). An
/// import of a package's class, or one that finds nothing, binds no project
/// class (KEEP-RUST: upstream looks such a class up by its name).
pub(crate) fn match_new_receiver_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (written, method) = parse_new_receiver_call(&reference.reference_name)?;
    let last = written.rsplit('.').next()?;
    let class = match ts_call_type_binding(written, reference, context) {
        // The class the import binds, or its chain, or its ES5 prototype.
        TsImportBinding::Declared { name, file } => {
            return crate::name_matcher::es_method_on_declaration(
                &name,
                method,
                &file,
                reference,
                context,
                0.9,
                ResolvedBy::InstanceMethod,
            )
            .or_else(|| prototype_method(&name, method, Some(&file), reference, context));
        }
        TsImportBinding::Outside | TsImportBinding::Statement { .. } => return None,
        TsImportBinding::Unbound => {
            if !written.contains('.')
                && crate::resolver::js_built_ins().contains(last)
                && !context
                    .get_nodes_in_file_shared(&reference.file_path)
                    .iter()
                    .any(|node| node.kind == NodeKind::Class && node.name == last)
            {
                return None;
            }
            let head = written.split('.').next().unwrap_or(written);
            let bound = |name: &str| {
                crate::name_matcher::is_receiver_type_bound_at_call_site(name, reference, context)
            };
            if !bound(head) && !bound(last) && namesake_files(last, reference, context) > 1 {
                return None;
            }
            last
        }
    };
    crate::name_matcher::resolve_method_on_type(
        class,
        method,
        reference,
        context,
        0.9,
        ResolvedBy::InstanceMethod,
        None,
        0,
    )
    .or_else(|| prototype_method(class, method, None, reference, context))
}

/// How many files outside the ambient declarations (`.d.ts`) declare a
/// class or interface named `name` of the call's language family: a class
/// the call's file neither imports nor declares is one of them, and several
/// say nothing of which (fail closed); one, or a library's declarations, is
/// the class.
fn namesake_files(name: &str, reference: &RefView, context: &dyn ResolutionContext) -> usize {
    context
        .get_nodes_by_name_shared(name)
        .iter()
        .filter(|node| {
            matches!(node.kind, NodeKind::Class | NodeKind::Interface)
                && crate::name_matcher::same_language_family(node.language, reference.language)
                && !node.file_path.ends_with(".d.ts")
        })
        .map(|node| node.file_path.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

/// The function named `method` assigned onto the prototype of the one ES5
/// constructor function `class` of the call's language family, in `file`
/// when given (`Params.prototype.render = function render() {…}`), in that
/// function's file: the one node of the name there whose first line writes
/// `prototype`.
fn prototype_method(
    class: &str,
    method: &str,
    file: Option<&str>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let constructors: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(class)
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Function
                && file.is_none_or(|file| node.file_path == file)
                && crate::name_matcher::same_language_family(node.language, reference.language)
        })
        .collect();
    let [constructor] = constructors.as_slice() else {
        return None;
    };
    let facts = context.source_facts(&constructor.file_path)?;
    let writes_prototype = |node: &Node| {
        usize::try_from(node.start_line - 1)
            .ok()
            .and_then(|row| facts.raw_line(row))
            .is_some_and(|line| {
                line.match_indices("prototype").any(|(at, word)| {
                    let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
                    !line[..at].chars().next_back().is_some_and(is_word)
                        && !line[at + word.len()..].chars().next().is_some_and(is_word)
                })
            })
    };
    let on_prototype: Vec<Arc<Node>> = context
        .get_nodes_in_file_shared(&constructor.file_path)
        .into_iter()
        .filter(|node| {
            node.name == method
                && matches!(node.kind, NodeKind::Function | NodeKind::Method)
                && writes_prototype(node)
        })
        .collect();
    let [target] = on_prototype.as_slice() else {
        return None;
    };
    Some(ResolvedRef::new(
        reference.clone(),
        target.id.clone(),
        0.8,
        ResolvedBy::InstanceMethod,
    ))
}

/// Lines of a declaration's head the type-parameter reader looks through:
/// decorators, then `class C<…>` over several lines (upstream
/// `TS_CLASS_HEAD_LINES`).
const TYPE_HEAD_LINES: usize = 24;

/// Whether `name` is one of the type parameters the head of the TS/JS
/// class, interface or type alias `decl` declares (upstream
/// `tsClassTypeParameter`, #2640, as `449eefa7` reads it): the list from the
/// `class`, `interface` or `type` keyword and the name to its own `>`, over
/// several lines and through constraints and defaults that hold braces. A
/// list whose `>` is not found reads as declaring `name`: a caller drops the
/// type rather than take a parameter for a project class. The list is read
/// once per declaration.
pub(crate) fn ts_type_parameter(decl: &Node, name: &str, context: &dyn ResolutionContext) -> bool {
    let Some(facts) = context.source_facts(&decl.file_path) else {
        return false;
    };
    match facts.ts_type_parameters(&decl.id, |facts| ts_type_parameters(facts, decl)) {
        Some(parameters) => parameters.iter().any(|parameter| parameter == name),
        None => true,
    }
}

/// [`ts_type_parameter`]'s list for `decl`: `Some` with the parameters
/// (none when the head writes no `<` after the name), `None` when the list's
/// `>` is not found in [`TYPE_HEAD_LINES`] lines.
pub(crate) fn ts_type_parameters(facts: &SourceFacts, decl: &Node) -> Option<Arc<Vec<String>>> {
    let start = usize::try_from(decl.start_line)
        .unwrap_or(1)
        .saturating_sub(1);
    let end = (start + TYPE_HEAD_LINES).min(facts.line_count());
    if start >= end || decl.name.is_empty() {
        return Some(Arc::new(Vec::new()));
    }
    let head = facts.join_lines(start, end, "\n");
    step!(head.len());
    let Some(open) = type_parameter_list_start(&head, &decl.name) else {
        return Some(Arc::new(Vec::new()));
    };
    let named = |parameter: &str| -> String {
        step!(parameter.len());
        let parameter = parameter.trim();
        let parameter = ["in ", "out ", "const "]
            .iter()
            .find_map(|keyword| parameter.strip_prefix(keyword))
            .unwrap_or(parameter)
            .trim_start();
        parameter
            .split(|c: char| c.is_whitespace() || c == '=')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let bytes = head.as_bytes();
    let mut parameters = Vec::new();
    let mut depth = 0i64;
    let mut from = open;
    for at in open..bytes.len() {
        step!(1);
        match bytes[at] {
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'>' if at == 0 || bytes[at - 1] != b'=' => {
                if depth == 0 {
                    parameters.push(named(&head[from..at]));
                    return Some(Arc::new(parameters));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                parameters.push(named(&head[from..at]));
                from = at + 1;
            }
            _ => {}
        }
    }
    None
}

/// Where the type parameter list of `name` opens in `head`, past its `<`:
/// `name` written after `class`, `interface` or `type` and whitespace, a
/// `<` after it past whitespace.
fn type_parameter_list_start(head: &str, name: &str) -> Option<usize> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let bytes = head.as_bytes();
    let mut from = 0;
    while let Some(found) = head[from..].find(name) {
        step!(found + name.len());
        let at = from + found;
        from = at + name.len();
        if bytes.get(from).copied().is_some_and(is_word) {
            continue;
        }
        let before = head[..at].trim_end_matches(|c: char| c.is_whitespace());
        step!(at - before.len() + 1);
        if before.len() == at {
            continue;
        }
        let keyword = ["class", "interface", "type"].iter().any(|keyword| {
            before
                .strip_suffix(keyword)
                .is_some_and(|rest| !rest.as_bytes().last().copied().is_some_and(is_word))
        });
        if !keyword {
            continue;
        }
        if let Some(rest) = head[from..].trim_start().strip_prefix('<') {
            return Some(head.len() - rest.len());
        }
    }
    None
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

    fn reset() {
        STEPS.with(|steps| steps.set(0));
    }

    fn steps() -> usize {
        STEPS.with(std::cell::Cell::get)
    }

    /// The class `name` declared at `line` of `src/w.ts`.
    fn class_node(name: &str, line: i64) -> Node {
        Node {
            id: format!("class:{name}"),
            kind: NodeKind::Class,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "src/w.ts".to_string(),
            language: Language::TypeScript,
            start_line: line,
            end_line: line + 2,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: true,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    /// The head reader's steps are linear in the head: a decorator naming
    /// the class `n` times, which declares nothing, then `n` type parameters
    /// whose constraints and defaults hold braces, brackets and `=>`.
    #[test]
    fn the_type_parameter_reader_takes_steps_linear_in_the_head() {
        let measure = |n: usize| {
            let mentions = "Widget,  ".repeat(n);
            let parameters: Vec<String> = (0..n)
                .map(|index| format!("T{index} extends {{ a: [number] }} = () => {{}}"))
                .collect();
            let source = format!(
                "@register({mentions})\nexport class Widget<{}> {{\n}}\n",
                parameters.join(", ")
            );
            let facts = SourceFacts::new(Arc::from(source.as_str()));
            reset();
            let read = ts_type_parameters(&facts, &class_node("Widget", 1)).expect("closed");
            assert_eq!(read.len(), n);
            assert_eq!(read[n - 1], format!("T{}", n - 1));
            steps()
        };
        let small = measure(200);
        let large = measure(2000);
        assert!(
            large <= small * 11,
            "steps grew faster than the head: {small} for 200, {large} for 2000"
        );
    }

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
    fn array_suffixes_and_indexed_types_are_read_as_upstream_writes_them() {
        assert!(is_array_suffix("[] = [];"));
        assert!(is_array_suffix(" <K, Map<K, V>> [ ]"));
        assert!(!is_array_suffix(" = new Item();"));
        assert!(!is_array_suffix("<K = 1>[]"));
        assert!(!is_array_suffix("['key']"));
        assert_eq!(
            indexed_type("Widget['inputEditor']"),
            Some(("Widget", "inputEditor"))
        );
        assert_eq!(indexed_type("Widget [ \"a$\" ]"), Some(("Widget", "a$")));
        assert_eq!(indexed_type("Parameters[0]"), None);
        assert_eq!(indexed_type("T[K]"), None);
        assert_eq!(indexed_type("Widget['a.b']"), None);
        assert_eq!(indexed_type("Widget['a\"]"), None);
    }

    #[test]
    fn type_parameter_lists_open_after_the_declaring_keyword() {
        let head = "export class Store<Item> {";
        assert_eq!(
            type_parameter_list_start(head, "Store"),
            Some(head.find('<').unwrap() + 1)
        );
        assert_eq!(
            type_parameter_list_start("const Store = x<Item>", "Store"),
            None
        );
        assert_eq!(
            type_parameter_list_start("class StoreX<Item>", "Store"),
            None
        );
        assert_eq!(
            type_parameter_list_start("export type State<Item = unknown> = {}", "State"),
            Some(18)
        );
        assert_eq!(
            type_parameter_list_start("class Wide<\n  A,", "Wide"),
            Some(11)
        );
        assert_eq!(type_parameter_list_start("class Plain {", "Plain"), None);
    }

    #[test]
    fn field_elements_are_read_as_upstream_reads_them() {
        let element = |t: &str, rest: &str| field_element_type(t, rest);
        assert_eq!(element("Item", "[] = [];"), Some("Item".to_string()));
        assert_eq!(
            element("Item", "[] | null = null;"),
            Some("Item".to_string())
        );
        assert_eq!(
            element("Item", "[] | undefined | null;"),
            Some("Item".to_string())
        );
        assert_eq!(element("Item", "[] | Other[] = [];"), None);
        assert_eq!(element("Item", "[] & Other[] = [];"), None);
        assert_eq!(element("Item", "[][] = [];"), None);
        assert_eq!(element("Array", "<Item> = [];"), Some("Item".to_string()));
        assert_eq!(
            element("ReadonlyArray", "<ns.Item>;"),
            Some("ns.Item".to_string())
        );
        assert_eq!(
            element("Record", "<string, Handler> = {};"),
            Some("Handler".to_string())
        );
        assert_eq!(element("Record", "<string, string[]> = {};"), None);
        assert_eq!(element("Record", "<string, Map<K, V>> = {};"), None);
        assert_eq!(element("Array", "<Item>[] = [];"), None);
        assert_eq!(element("Map", "<string, Item>;"), None);
        assert_eq!(element("Item", " = new Item();"), None);
        assert!(joins_another_type(" | nullable"));
        assert!(!joins_another_type(" = [];"));
    }

    #[test]
    fn this_element_calls_split_into_field_and_method() {
        assert_eq!(
            split_this_element_call("this.items[].save"),
            Some(("items", "save"))
        );
        assert_eq!(
            split_this_element_call("this.#store[].save$"),
            Some(("#store", "save$"))
        );
        assert_eq!(split_this_element_call("this.items.save"), None);
        assert_eq!(split_this_element_call("this.a.b[].save"), None);
        assert_eq!(split_this_element_call("items[].save"), None);
        assert_eq!(split_this_element_call("this.[].save"), None);
    }

    #[test]
    fn constructed_receiver_calls_split_into_class_and_method() {
        assert_eq!(
            parse_new_receiver_call("new Runner().run"),
            Some(("Runner", "run"))
        );
        assert_eq!(
            parse_new_receiver_call("new ns.Widget().draw$"),
            Some(("ns.Widget", "draw$"))
        );
        assert_eq!(parse_new_receiver_call("make().run"), None);
        assert_eq!(parse_new_receiver_call("new ().run"), None);
        assert_eq!(parse_new_receiver_call("new Runner().a.run"), None);
        assert_eq!(parse_new_receiver_call("new Runner()."), None);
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
