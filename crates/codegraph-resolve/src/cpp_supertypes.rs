//! A C or C++ base class (`class DynamicMessage final : public Message`) is
//! the class C++ name lookup finds for it (upstream #2407,
//! `cpp-supertypes.ts`).
//!
//! The base used to be matched by its name alone, so one named like a class
//! of another namespace, or of another language, bound to whichever namesake
//! ranked first: protobuf's `google::protobuf::DynamicMessage` derived from
//! `json_internal::ResolverPool::Message`, leveldb's iterators from
//! `SkipList::Iterator`. A wrong supertype reaches everything that walks the
//! hierarchy: the supertype walk that finds an inherited method and the type
//! hierarchy `codegraph_explore` prints.
//!
//! The name is looked up as C++ looks it up:
//!  - from the scope the class is declared in (its own members are not in
//!    scope in its base clause), outwards to the outermost namespace; a class
//!    scope includes its bases, a qualified name is resolved a segment at a
//!    time and an alias is followed to the class it names
//!    (`cpp_type_aliases`); `::Base` is the global one;
//!  - then through what the file writes before the class: a namespace alias
//!    (`namespace _pbi = ::google::protobuf::internal;`), a using-declaration
//!    (`using leveldb::FilterPolicy;`), a using-directive (`using namespace
//!    ROCKSDB_NAMESPACE;`). These come before the global scope: they put the
//!    name in a namespace around the code, and a global declaration of it is
//!    one the file can't see at the same time (upstream #2493);
//!  - then the global scope;
//!  - a class a source file (`.cc`, `.cpp`, `.c`) defines belongs to that
//!    translation unit, so only that file sees it (leveldb's skiplist test
//!    declares its own `leveldb::Comparator`);
//!  - a template parameter (`template <class Base> class X : public Base`) or
//!    a member of one (`public T::Base`) is whatever a template argument makes
//!    it: no edge.
//!
//! A namespace alias the file does not write is read from the project's
//! (`namespace py = pybind11;` in another header), and a qualified base is
//! also a class a namespace macro puts there (`fmt::detail::buffer`, where
//! `FMT_BEGIN_NAMESPACE` opens `namespace fmt` around `detail::buffer`;
//! `cpp_namespaces`, upstream #2176).
//!
//! When none of that finds the class, a class of that name that is the only
//! one the file can see is taken: the index loses a class's namespace in a few
//! shapes (`class PROTOBUF_EXPORT FieldDescriptor`, the classes after a
//! partial specialization), and the lookup from the wrong scope finds nothing.
//! Several such classes would be a guess, so there is no edge. Only C and C++
//! declarations are candidates, and no other strategy sees these references.
//!
//! The same lookup ([`cpp_class_written`]) finds the class a
//! `std::unique_ptr`, `std::shared_ptr` or `std::optional` holds, for a `->`
//! call on it, looked up from the calling function (upstream #2440,
//! `crate::cpp_receivers`).

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node};
use regex::Regex;

use crate::cpp_type_aliases::{
    CppNamedClass, cpp_class_named, cpp_type_segments, is_c_family, is_class_kind, parent_scope,
    scopes_within, strip_template_arguments, template_parameters_around,
};
use crate::source_facts::SourceFacts;
use crate::strip_comments::{CommentLang, strip_comments_for_regex};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// Is `reference` a C or C++ class's base?
pub(crate) fn is_cpp_supertype_ref(reference: &RefView) -> bool {
    matches!(reference.language, Language::Cpp | Language::C)
        && matches!(
            reference.reference_kind,
            EdgeKind::Extends | EdgeKind::Implements
        )
}

/// A C or C++ source file, whose definitions belong to its own translation
/// unit.
pub fn is_source_file(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, extension)| {
        ["c", "cc", "cpp", "cxx", "c++", "cu", "metal"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

/// The base of `reference`, as C++ name lookup finds it; `None` when it names
/// no class (or several).
pub(crate) fn match_cpp_supertype(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let derived = context.get_node_by_id_shared(&reference.from_node_id)?;
    if !is_c_family(&derived) || !is_class_kind(derived.kind) {
        return None;
    }
    let site = CppNameSite {
        scope: parent_scope(&derived.qualified_name).to_string(),
        file: derived.file_path.clone(),
        line: reference.line,
        parameters: template_parameters_around(&derived, context),
        self_id: Some(derived.id.clone()),
    };
    match cpp_class_written(&written_base(reference, context), &site, reference, context) {
        CppWrittenClass::Found { node, exact: true } => Some(ResolvedRef::new(
            reference.clone(),
            node.id.clone(),
            0.9,
            ResolvedBy::QualifiedName,
        )),
        CppWrittenClass::Found { node, exact: false } => Some(ResolvedRef::new(
            reference.clone(),
            node.id.clone(),
            0.7,
            ResolvedBy::ExactMatch,
        )),
        CppWrittenClass::NoClass | CppWrittenClass::NotFound => None,
    }
}

/// Where a C or C++ type name is written, which is where its lookup starts
/// (upstream #2440 `CppNameSite`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CppNameSite {
    /// The scope it is looked up from: a class's enclosing scope for its base
    /// clause, the calling function for code in a function.
    pub(crate) scope: String,
    /// The file that writes it: its translation unit decides which classes
    /// it sees, and its `using`s before `line` apply.
    pub(crate) file: String,
    pub(crate) line: i64,
    /// The template parameters in scope there; a name that starts with one
    /// names no particular class.
    pub(crate) parameters: Arc<BTreeSet<String>>,
    /// A class the name cannot be: the deriving class, in its own base clause.
    pub(crate) self_id: Option<String>,
}

/// The class a C or C++ type name names (upstream #2440 `cppClassWritten`).
#[derive(Debug, Clone)]
pub(crate) enum CppWrittenClass {
    /// The class, or an alias of a type that is none of the project's
    /// classes; `exact` when C++ name lookup found it, rather than as the only
    /// class of that name the file can see.
    Found { node: Arc<Node>, exact: bool },
    /// The name names no particular class: a template parameter, an enum, a
    /// member of a type outside the project.
    NoClass,
    /// Nothing the file can see is named so, or several classes could be.
    NotFound,
}

/// How many of the `using`s and namespace aliases of `site`'s file come
/// before its line: all [`cpp_class_written`] reads of them, so a memo of
/// its answers keys on this rather than on the line.
pub(crate) fn usings_before(site: &CppNameSite, context: &dyn ResolutionContext) -> usize {
    context.source_facts(&site.file).map_or(0, |facts| {
        usings_in(&facts)
            .iter()
            .filter(|using| using.line < site.line)
            .count()
    })
}

/// The class a C or C++ type name written at `site` names, looked up as the
/// comment at the top of this file says.
pub(crate) fn cpp_class_written(
    written: &str,
    site: &CppNameSite,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppWrittenClass {
    let Some(segments) = cpp_type_segments(written) else {
        return CppWrittenClass::NoClass;
    };
    let global = written.starts_with("::");
    if !global && site.parameters.contains(&segments[0]) {
        return CppWrittenClass::NoClass;
    }

    let site_file = site.file.clone();
    let visible =
        move |node: &Node| node.file_path == site_file || !is_source_file(&node.file_path);
    let scopes = scopes_within(&site.scope);
    let resolved = |node: Arc<Node>| CppWrittenClass::Found { node, exact: true };
    let look_up = |spelled: &str, scopes: &[String]| {
        class_node(
            cpp_class_named(spelled, scopes, reference, context, Some(&visible)),
            site,
            context,
        )
    };
    let global_scope = [String::new()];

    // The scopes around the name short of the global one, or only the
    // global one for `::Base` (upstream #2493).
    let enclosing = &scopes[..scopes.len().saturating_sub(1)];
    match look_up(written, if global { &global_scope } else { enclosing }) {
        Lookup::Found(target) => return resolved(target),
        Lookup::NoClass => return CppWrittenClass::NoClass,
        Lookup::NotFound => {}
    }

    // What the file writes before the name, the nearest first: each stands
    // for the name's first segment, and the rest stays as written.
    let path = segments.join("::");
    let after = after_first_segment(written);
    let usings = context
        .source_facts(&site.file)
        .map(|facts| usings_in(&facts))
        .unwrap_or_default();
    let before: Vec<&CppUsing> = usings
        .iter()
        .filter(|using| using.line < site.line)
        .rev()
        .collect();
    let spelled_from = |spelled: String| {
        let scopes = if spelled.starts_with("::") {
            &global_scope[..]
        } else {
            &scopes[..]
        };
        match look_up(&spelled, scopes) {
            Lookup::Found(target) => Some(target),
            Lookup::NoClass | Lookup::NotFound => None,
        }
    };
    // `::_pbi::MessageGlobalsBase` under `namespace _pbi = ::google::protobuf::internal;`,
    // the file's own alias or else the project's.
    if segments.len() > 1 {
        let target = before
            .iter()
            .find(|using| using.kind == UsingKind::Alias && using.name == segments[0])
            .map(|alias| alias.path.clone())
            .or_else(|| {
                context
                    .cpp_namespace_tables()
                    .namespace_alias(&segments[0], context)
            });
        if let Some(target) = target
            && let Some(hit) = spelled_from(format!("{target}{after}"))
        {
            return resolved(hit);
        }
    }
    if !global {
        // `using leveldb::FilterPolicy;` … `public FilterPolicy`.
        for using in &before {
            if using.kind == UsingKind::Declaration
                && using.name == segments[0]
                && let Some(hit) = spelled_from(format!("{}{after}", using.path))
            {
                return resolved(hit);
            }
        }
        // `using namespace ROCKSDB_NAMESPACE;` … `public EventListener`.
        for using in &before {
            if using.kind == UsingKind::Directive
                && let Some(hit) = spelled_from(format!("{}::{written}", using.path))
            {
                return resolved(hit);
            }
        }
        // The global scope, after what the file writes: a `using` puts the
        // name in a namespace around the code (`namespace upb::generator {
        // using google::protobuf::Descriptor; }`), and a global declaration
        // of it is one the file can't see at the same time (protobuf's PHP
        // extension declares a C struct `Descriptor`).
        match look_up(written, &global_scope) {
            Lookup::Found(target) => return resolved(target),
            Lookup::NoClass => return CppWrittenClass::NoClass,
            Lookup::NotFound => {}
        }
    }
    // `fmt::detail::buffer`, where a macro opens `namespace fmt` around
    // `detail::buffer`.
    if segments.len() > 1
        && let Some(hit) = pick(
            named_classes(&segments, site, context, &visible)
                .into_iter()
                .filter(|node| crate::cpp_namespaces::macro_qualified_name(node, context) == path)
                .collect(),
            &site.file,
        )
    {
        return resolved(hit);
    }
    // The only class of that name the file can see, by its qualified tail.
    let suffix = format!("::{path}");
    let tail: Vec<Arc<Node>> = named_classes(&segments, site, context, &visible)
        .into_iter()
        .filter(|node| node.qualified_name == path || node.qualified_name.ends_with(&suffix))
        .collect();
    let own: Vec<&Arc<Node>> = tail
        .iter()
        .filter(|node| node.file_path == site.file)
        .collect();
    let sole: Vec<&Arc<Node>> = if own.is_empty() {
        tail.iter().collect()
    } else {
        own
    };
    match sole.as_slice() {
        [only] => CppWrittenClass::Found {
            node: Arc::clone(only),
            exact: false,
        },
        _ => CppWrittenClass::NotFound,
    }
}

/// `written` past its first segment: `::Inner` of `::_pbi::Inner`, `` of
/// `Base`.
fn after_first_segment(written: &str) -> &str {
    static FIRST: OnceLock<Regex> = OnceLock::new();
    let first =
        FIRST.get_or_init(|| Regex::new(r"^\s*(?:::\s*)?[A-Za-z_]\w*").expect("first segment"));
    first
        .find(written)
        .map_or(written, |found| &written[found.end()..])
}

/// The base as the base clause writes it, template arguments included
/// (`bool_constant<is_utf8_enabled>`): the reference carries the name without
/// them, and an alias template is only ever named with them. The reference's
/// own name when the source there reads otherwise.
fn written_base(reference: &RefView, context: &dyn ResolutionContext) -> String {
    let fallback = || reference.reference_name.trim().to_string();
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return fallback();
    };
    let start = usize::try_from(reference.line - 1).unwrap_or(0);
    let end = start.saturating_add(12).min(facts.line_count());
    if start >= end {
        return fallback();
    }
    let joined = facts.join_lines(start, end, "\n");
    let column = usize::try_from(reference.column).unwrap_or(0);
    let Some(text) = joined.get(column..) else {
        return fallback();
    };
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut depth = 0usize;
    let mut stop = text.len();
    for (index, &(at, c)) in chars.iter().enumerate() {
        let previous = index.checked_sub(1).map(|i| chars[i].1);
        let next = chars.get(index + 1).map(|&(_, c)| c);
        // A template's `<` follows its name; `sizeof(T) <= 8` and `1 << n`
        // compare and shift.
        let opens = c == '('
            || (c == '<'
                && previous.is_some_and(|p| p == '_' || p.is_ascii_alphanumeric())
                && next != Some('=')
                && next != Some('<'));
        let closes = c == ')' || (c == '>' && previous != Some('-') && next != Some('='));
        if opens {
            depth += 1;
        } else if closes {
            if depth == 0 {
                stop = at;
                break;
            }
            depth -= 1;
        } else if depth == 0 && matches!(c, ',' | '{' | ';') {
            stop = at;
            break;
        }
    }
    let written = text[..stop].trim();
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    if squash(&strip_template_arguments(written)) == squash(&reference.reference_name) {
        written.to_string()
    } else {
        fallback()
    }
}

/// What a lookup made of a base.
enum Lookup {
    Found(Arc<Node>),
    /// The name names no particular class.
    NoClass,
    /// Keep looking.
    NotFound,
}

/// The node of the class a lookup found, as the file that writes the name
/// sees it.
fn class_node(named: CppNamedClass, site: &CppNameSite, context: &dyn ResolutionContext) -> Lookup {
    match named {
        CppNamedClass::NoClass => Lookup::NoClass,
        CppNamedClass::NotFound => Lookup::NotFound,
        CppNamedClass::Alias(alias) => Lookup::Found(alias),
        CppNamedClass::Class(class) => {
            let classes: Vec<Arc<Node>> = context
                .get_nodes_by_qualified_name_shared(&class)
                .into_iter()
                .filter(|node| {
                    is_c_family(node)
                        && is_class_kind(node.kind)
                        && site.self_id.as_deref() != Some(node.id.as_str())
                })
                .collect();
            // A lookup that ended on the class itself (its namespace lost)
            // found nothing.
            if classes.is_empty() {
                return Lookup::NotFound;
            }
            let seen: Vec<Arc<Node>> = classes
                .iter()
                .filter(|node| node.file_path == site.file || !is_source_file(&node.file_path))
                .cloned()
                .collect();
            match pick(if seen.is_empty() { classes } else { seen }, &site.file) {
                Some(target) => Lookup::Found(target),
                None => Lookup::NotFound,
            }
        }
    }
}

/// One of several declarations of a class (separate translation units,
/// vendored copies): the one in `file` itself, then in its header, then the
/// nearest by path.
fn pick(classes: Vec<Arc<Node>>, file: &str) -> Option<Arc<Node>> {
    if classes.len() <= 1 {
        return classes.into_iter().next();
    }
    if let Some(own) = classes.iter().find(|node| node.file_path == file) {
        return Some(Arc::clone(own));
    }
    let stem = |path: &str| -> String {
        match path.rfind('.') {
            Some(dot) if !path[dot + 1..].contains(['/', '\\']) && dot + 1 < path.len() => {
                path[..dot].to_string()
            }
            _ => path.to_string(),
        }
    };
    let own_stem = stem(file);
    if let Some(header) = classes
        .iter()
        .find(|node| stem(&node.file_path) == own_stem)
    {
        return Some(Arc::clone(header));
    }
    let shared = |path: &str| -> usize {
        let a: Vec<&str> = path.split('/').collect();
        let b: Vec<&str> = file.split('/').collect();
        let mut i = 0usize;
        while i + 1 < a.len() && i + 1 < b.len() && a[i] == b[i] {
            i += 1;
        }
        i
    };
    let mut best = Arc::clone(&classes[0]);
    for node in &classes[1..] {
        if shared(&node.file_path) > shared(&best.file_path) {
            best = Arc::clone(node);
        }
    }
    Some(best)
}

/// C and C++ classes named like the last of `segments` that the file at
/// `site` can see.
fn named_classes(
    segments: &[String],
    site: &CppNameSite,
    context: &dyn ResolutionContext,
    visible: &dyn Fn(&Node) -> bool,
) -> Vec<Arc<Node>> {
    context
        .get_nodes_by_name_shared(&segments[segments.len() - 1])
        .into_iter()
        .filter(|node| {
            is_c_family(node)
                && is_class_kind(node.kind)
                && site.self_id.as_deref() != Some(node.id.as_str())
                && visible(node)
        })
        .collect()
}

/// What a `using` line brings in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsingKind {
    /// `using leveldb::FilterPolicy;`
    Declaration,
    /// `using namespace rocksdb;`
    Directive,
    /// `namespace _pbi = ::google::protobuf::internal;`
    Alias,
}

/// A `using` declaration or directive, or a namespace alias, a C or C++ file
/// writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CppUsing {
    /// The line its match starts on, 1-based: a site on a later line reads
    /// it.
    pub line: i64,
    /// What it brings in.
    pub kind: UsingKind,
    /// The name it brings in: the declared name, or the alias; empty for a
    /// directive.
    pub name: String,
    /// What it names, as written with its white space dropped:
    /// `leveldb::FilterPolicy`, `ROCKSDB_NAMESPACE`,
    /// `::google::protobuf::internal`.
    pub path: String,
}

/// The `using` declarations and directives and namespace aliases of a file,
/// in order; read once per file.
fn usings_in(facts: &SourceFacts) -> Arc<Vec<CppUsing>> {
    facts.cpp_usings(cpp_usings_of_source)
}

/// The `using` declarations and directives and namespace aliases a C or C++
/// `source` writes, in order, as the resolver reads them (what
/// [`cpp_class_written`] looks a name up through): matched over the text
/// with its comments blanked and its literals kept
/// ([`strip_comments_for_regex`]), `\s` as Unicode white space. Shared with
/// the sync's C/C++ lanes, which read a file's usings by this one reading.
/// Linear in the text.
pub fn cpp_usings_of_source(source: &str) -> Vec<CppUsing> {
    if !(source.contains("using") || source.contains("namespace")) {
        return Vec::new();
    }
    static USING: OnceLock<Regex> = OnceLock::new();
    let using = USING.get_or_init(|| {
        const PATH: &str = r"(?:::\s*)?[A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*";
        Regex::new(&format!(
            r"\busing\s+namespace\s+({PATH})\s*;|\busing\s+({PATH}\s*::\s*[A-Za-z_]\w*)\s*;|\bnamespace\s+([A-Za-z_]\w*)\s*=\s*({PATH})\s*;"
        ))
        .expect("using regex")
    });
    let text = strip_comments_for_regex(source, CommentLang::Cpp);
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let mut found = Vec::new();
    let mut line = 1i64;
    let mut at = 0usize;
    for captures in using.captures_iter(&text) {
        let start = captures.get(0).expect("match").start();
        line += text.as_bytes()[at..start]
            .iter()
            .filter(|&&byte| byte == b'\n')
            .count() as i64;
        at = start;
        if let Some(directive) = captures.get(1) {
            found.push(CppUsing {
                line,
                kind: UsingKind::Directive,
                name: String::new(),
                path: squash(directive.as_str()),
            });
        } else if let Some(declaration) = captures.get(2) {
            let path = squash(declaration.as_str());
            let name = path.rsplit("::").next().unwrap_or_default().to_string();
            found.push(CppUsing {
                line,
                kind: UsingKind::Declaration,
                name,
                path,
            });
        } else if let (Some(name), Some(path)) = (captures.get(3), captures.get(4)) {
            found.push(CppUsing {
                line,
                kind: UsingKind::Alias,
                name: name.as_str().to_string(),
                path: squash(path.as_str()),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_reads_its_usings_and_namespace_aliases_in_order() {
        let facts = SourceFacts::new(Arc::from(
            "// using namespace commented;\nnamespace _pbi = ::google :: protobuf::internal;\nusing leveldb::FilterPolicy;\nusing namespace rocksdb;\nusing Alias = Type;\n",
        ));
        let usings = usings_in(&facts);
        assert_eq!(
            usings
                .iter()
                .map(|using| (
                    using.line,
                    using.kind,
                    using.name.as_str(),
                    using.path.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                (2, UsingKind::Alias, "_pbi", "::google::protobuf::internal"),
                (
                    3,
                    UsingKind::Declaration,
                    "FilterPolicy",
                    "leveldb::FilterPolicy"
                ),
                (4, UsingKind::Directive, "", "rocksdb"),
            ]
        );
    }

    #[test]
    fn a_name_past_its_first_segment_keeps_the_rest_as_written() {
        assert_eq!(
            after_first_segment("::_pbi::MessageGlobalsBase"),
            "::MessageGlobalsBase"
        );
        assert_eq!(after_first_segment("FilterPolicy"), "");
        assert_eq!(after_first_segment("Base<T>::Inner"), "<T>::Inner");
    }

    #[test]
    fn source_files_are_their_own_translation_units() {
        for path in [
            "db/skiplist_test.cc",
            "a.C",
            "b.cpp",
            "k.cu",
            "s.metal",
            "x.c++",
        ] {
            assert!(is_source_file(path), "{path}");
        }
        for path in ["include/leveldb/comparator.h", "a.hpp", "b.hxx", "noext"] {
            assert!(!is_source_file(path), "{path}");
        }
    }

    /// `files` extracted into a store of their own, in a new directory.
    pub(crate) fn indexed_cpp_files(
        tag: &str,
        files: &[(&str, String)],
    ) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cg-cpp-supertypes-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("mkdir");
        let mut store = codegraph_store::Store::open(&root.join("index.db")).expect("open store");
        for (path, text) in files {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(&file, text).expect("write");
            let result = codegraph_extract::extract_file(&root, path).expect("extract");
            store
                .upsert_file(&codegraph_core::types::FileRecord {
                    path: (*path).to_string(),
                    content_hash: "fixture".to_string(),
                    language: Language::Cpp,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: result.nodes.len() as i64,
                    errors: result.errors,
                    generated: false,
                })
                .expect("upsert file");
            store.upsert_nodes(&result.nodes).expect("upsert nodes");
        }
        (root, store)
    }

    /// A name written in `file` on `line`, in the function `scope`.
    pub(crate) fn site_in(file: &str, scope: &str, line: i64) -> (CppNameSite, RefView) {
        let site = CppNameSite {
            scope: scope.to_string(),
            file: file.to_string(),
            line,
            parameters: Arc::default(),
            self_id: None,
        };
        let reference = RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: String::new(),
            reference_kind: EdgeKind::Calls,
            line,
            column: 0,
            file_path: file.to_string(),
            language: Language::Cpp,
            is_function_ref: false,
            reference_subkind: None,
        };
        (site, reference)
    }

    /// A header declaring `n` classes `g::C{i}` and a source file writing `n`
    /// using-directives of namespaces that hold none of them, then a function
    /// that names each class by its qualified name. Each lookup tells only
    /// the directives it can find the class through, here none, so the
    /// lookups read the context in proportion to the classes and the
    /// directives, not their product (they read it 3 times for each class
    /// and directive).
    #[test]
    fn names_past_many_using_directives_that_bring_none_are_looked_up_in_proportion_to_both() {
        let lookups = |n: usize| -> usize {
            let header = format!(
                "namespace g {{\n{}}}\n",
                (0..n)
                    .map(|i| format!("class C{i} {{}};\n"))
                    .collect::<String>()
            );
            let source = format!(
                "#include \"g.h\"\n{}void Walk() {{}}\n",
                (0..n)
                    .map(|i| format!("using namespace u{i};\n"))
                    .collect::<String>()
            );
            let line = i64::try_from(n + 2).expect("line");
            let (root, store) =
                indexed_cpp_files("directives", &[("g.h", header), ("walk.cc", source)]);
            let store_context =
                crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
            let context = crate::counted_context::CountedContext::new(&store_context);
            let (site, reference) = site_in("walk.cc", "Walk", line);
            let mut wrong = None;
            for i in 0..n {
                let written = format!("g::C{i}");
                match cpp_class_written(&written, &site, &reference, &context) {
                    CppWrittenClass::Found { node, exact: true }
                        if node.qualified_name == written => {}
                    other => {
                        wrong = Some(format!("{written}: {other:?}"));
                        break;
                    }
                }
            }
            let looked = context.lookups();
            let _ = std::fs::remove_dir_all(&root);
            if let Some(why) = wrong {
                panic!("{why}");
            }
            looked
        };
        let (half, whole) = (lookups(300), lookups(600));
        assert!(
            whole <= half * 5 / 2,
            "the lookups read the context {half} times for 300 classes and directives, {whole} for 600"
        );
        assert!(
            whole <= 16 * 2 * 600,
            "the lookups read the context {whole} times for 600 classes and directives"
        );
    }
}
