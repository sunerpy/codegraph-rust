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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock};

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
/// its answers keys on this rather than on the line. They are in line
/// order, so a binary search counts them.
pub(crate) fn usings_before(site: &CppNameSite, context: &dyn ResolutionContext) -> usize {
    context.source_facts(&site.file).map_or(0, |facts| {
        usings_in(&facts).partition_point(|using| using.line < site.line)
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
    class_written_through(written, site, reference, context, false)
}

/// [`cpp_class_written`] going over every `using` before the site for each
/// lookup, as it did before a file's usings were indexed
/// ([`CppUsingsRead`]): what the tests check the index against.
#[cfg(test)]
pub(crate) fn cpp_class_written_alone(
    written: &str,
    site: &CppNameSite,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> CppWrittenClass {
    class_written_through(written, site, reference, context, true)
}

/// [`cpp_class_written`], reading the file's usings by its index, or by going
/// over every one before the site when `scan`.
fn class_written_through(
    written: &str,
    site: &CppNameSite,
    reference: &RefView,
    context: &dyn ResolutionContext,
    scan: bool,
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
    let read = crate::cpp_receivers::usings_read(&site.file, context);
    let scanned: Vec<&CppUsing> = if scan {
        read.usings
            .iter()
            .filter(|using| using.line < site.line)
            .rev()
            .collect()
    } else {
        Vec::new()
    };
    let before = read.before(site.line);
    let named = |kind: UsingKind, name: &str| -> Vec<&CppUsing> {
        if scan {
            scanned
                .iter()
                .copied()
                .filter(|using| using.kind == kind && using.name == name)
                .collect()
        } else {
            read.named(kind, name, before)
        }
    };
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
        let target = named(UsingKind::Alias, &segments[0])
            .first()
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
        for using in named(UsingKind::Declaration, &segments[0]) {
            if let Some(hit) = spelled_from(format!("{}{after}", using.path)) {
                return resolved(hit);
            }
        }
        // `using namespace ROCKSDB_NAMESPACE;` … `public EventListener`: the
        // directives a lookup of the name can find something through.
        let directives: Box<dyn Iterator<Item = &CppUsing> + '_> = if scan {
            Box::new(
                scanned
                    .iter()
                    .copied()
                    .filter(|using| using.kind == UsingKind::Directive),
            )
        } else {
            Box::new(read.directives(written, before, context, &visible))
        };
        for using in directives {
            if let Some(hit) = spelled_from(format!("{}::{written}", using.path)) {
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

#[cfg(test)]
thread_local! {
    /// The words and directive positions [`CppUsingsRead::directives`] told
    /// on this thread.
    static DIRECTIVE_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts what [`CppUsingsRead::directives`] tells, in a test build only.
fn directive_steps(n: usize) {
    #[cfg(test)]
    DIRECTIVE_STEPS.with(|steps| steps.set(steps.get().saturating_add(n)));
    let _ = n;
}

/// A file's `using`s as [`cpp_class_written`] reads them from a site in it,
/// indexed once a pass (they and the nodes don't change during one): those
/// before the site's line, the nearest first, are the namespace aliases and
/// using-declarations that bring in the name's first segment and the
/// using-directives a lookup of the name can find something through. A
/// lookup through a directive whose path's first segment the file sees no
/// type declaration of finds something only when a declaration named like a
/// later segment of the path or of the name writes that first segment in its
/// qualified name ([`crate::cpp_type_aliases::cpp_segment_declarations`]),
/// so such directives are kept by their first segment and told only for the
/// names whose declarations write it (gathered once a pass for each name the
/// file looks up); the others are told for every name. A lookup tells them
/// the nearest first and stops at the first that finds the name. What it
/// reads is then the nearby usings and, once for the name, the declarations
/// of its segments, not every directive of the file.
#[derive(Debug)]
pub(crate) struct CppUsingsRead {
    /// The file's usings, in line order.
    usings: Arc<Vec<CppUsing>>,
    /// The namespace aliases by the alias, each in line order (indexes into
    /// `usings`).
    aliases: HashMap<String, Vec<usize>>,
    /// The using-declarations by the name they bring in, each in line order.
    declarations: HashMap<String, Vec<usize>>,
    /// The directives a lookup of any name may find something through, in
    /// line order.
    open: Vec<usize>,
    /// The other directives by their path's first segment, each in line
    /// order.
    by_first: HashMap<String, Vec<usize>>,
    /// The first of those, or `usize::MAX`.
    first_closed: usize,
    /// [`Self::candidates`] by the name written.
    candidates: RwLock<HashMap<String, Arc<Vec<usize>>>>,
}

impl CppUsingsRead {
    /// The usings of `file`, read as a lookup from a site in it sees the
    /// project.
    pub(crate) fn read(file: &str, context: &dyn ResolutionContext) -> Self {
        let usings = context
            .source_facts(file)
            .map(|facts| usings_in(&facts))
            .unwrap_or_default();
        debug_assert!(
            usings.windows(2).all(|pair| pair[0].line <= pair[1].line),
            "a file's usings in line order"
        );
        let visible = |node: &Node| node.file_path == file || !is_source_file(&node.file_path);
        let mut read = Self {
            usings: Arc::clone(&usings),
            aliases: HashMap::new(),
            declarations: HashMap::new(),
            open: Vec::new(),
            by_first: HashMap::new(),
            first_closed: usize::MAX,
            candidates: RwLock::default(),
        };
        for (at, using) in usings.iter().enumerate() {
            match using.kind {
                UsingKind::Alias => read.aliases.entry(using.name.clone()).or_default(),
                UsingKind::Declaration => read.declarations.entry(using.name.clone()).or_default(),
                UsingKind::Directive => match plain_names(&using.path) {
                    Some(names) if !opens_every_lookup(&names, context, &visible) => {
                        read.first_closed = read.first_closed.min(at);
                        read.by_first.entry(names[0].to_string()).or_default()
                    }
                    _ => &mut read.open,
                },
            }
            .push(at);
        }
        read
    }

    /// How many of the usings come before `line`.
    fn before(&self, line: i64) -> usize {
        self.usings.partition_point(|using| using.line < line)
    }

    /// The using-declarations before `line` that bring in `name`, the
    /// nearest first.
    pub(crate) fn declarations_before(&self, name: &str, line: i64) -> Vec<&CppUsing> {
        self.named(UsingKind::Declaration, name, self.before(line))
    }

    /// The namespace aliases or using-declarations (`kind`) among the first
    /// `before` usings that bring in `name`, the nearest first.
    fn named(&self, kind: UsingKind, name: &str, before: usize) -> Vec<&CppUsing> {
        let by_name = match kind {
            UsingKind::Alias => &self.aliases,
            UsingKind::Declaration => &self.declarations,
            UsingKind::Directive => return Vec::new(),
        };
        by_name.get(name).map_or_else(Vec::new, |at| {
            Self::among(at, before)
                .iter()
                .rev()
                .map(|&at| &self.usings[at])
                .collect()
        })
    }

    /// The using-directives among the first `before` usings that a lookup of
    /// `written` (from a site seeing what `visible` lets it) may find
    /// something through, the nearest first, one at a time: the lookup stops
    /// at the first that finds the name.
    fn directives<'r>(
        &'r self,
        written: &str,
        before: usize,
        context: &dyn ResolutionContext,
        visible: &dyn Fn(&Node) -> bool,
    ) -> impl Iterator<Item = &'r CppUsing> + 'r {
        let open = Self::among(&self.open, before);
        let closed = if self.first_closed < before {
            self.candidates(written, context, visible)
        } else {
            Arc::default()
        };
        let (mut open_end, mut closed_end) =
            (open.len(), closed.partition_point(|&at| at < before));
        std::iter::from_fn(move || {
            let nearest_open = open_end.checked_sub(1).map(|end| open[end]);
            let nearest_closed = closed_end.checked_sub(1).map(|end| closed[end]);
            let at = match (nearest_open, nearest_closed) {
                (Some(open_at), Some(closed_at)) if open_at > closed_at => {
                    open_end -= 1;
                    open_at
                }
                (_, Some(closed_at)) => {
                    closed_end -= 1;
                    closed_at
                }
                (Some(open_at), None) => {
                    open_end -= 1;
                    open_at
                }
                (None, None) => return None,
            };
            directive_steps(1);
            Some(&self.usings[at])
        })
    }

    /// The directives a lookup of any name may not find something through
    /// that a lookup of `written` may: those whose path's first segment the
    /// qualified name of a declaration named like a segment of `written`
    /// writes, every one when `written` is no plain type name. In line order,
    /// read once a pass for each name the file looks up.
    fn candidates(
        &self,
        written: &str,
        context: &dyn ResolutionContext,
        visible: &dyn Fn(&Node) -> bool,
    ) -> Arc<Vec<usize>> {
        if let Some(hit) = self
            .candidates
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(written)
        {
            return Arc::clone(hit);
        }
        let mut found: Vec<usize> =
            match crate::cpp_type_aliases::cpp_segment_declarations(written, context, visible) {
                Some(declarations) => {
                    let words: HashSet<&str> = declarations
                        .iter()
                        .flat_map(|node| words_of(&node.qualified_name))
                        .inspect(|_| directive_steps(1))
                        .collect();
                    if words.len() <= self.by_first.len() {
                        words
                            .iter()
                            .filter_map(|word| self.by_first.get(*word))
                            .flatten()
                            .copied()
                            .collect()
                    } else {
                        self.by_first
                            .iter()
                            .filter(|(first, _)| words.contains(first.as_str()))
                            .flat_map(|(_, at)| at)
                            .copied()
                            .collect()
                    }
                }
                // No lookup of it finds anything; told as before.
                None => self.by_first.values().flatten().copied().collect(),
            };
        directive_steps(found.len());
        found.sort_unstable();
        let found = Arc::new(found);
        self.candidates
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(written.to_string(), Arc::clone(&found));
        found
    }

    /// The indexes in `at` (ascending) below `before`.
    fn among(at: &[usize], before: usize) -> &[usize] {
        &at[..at.partition_point(|&at| at < before)]
    }
}

/// A using-directive's path as the plain names a lookup of a name written
/// past it reads ([`crate::cpp_type_aliases::cpp_class_named`]): `None` when
/// a segment reads otherwise, a word that reading drops or a name that is no
/// ASCII identifier.
fn plain_names(path: &str) -> Option<Vec<&str>> {
    const DROPPED: [&str; 9] = [
        "const", "volatile", "mutable", "typename", "template", "class", "struct", "union", "enum",
    ];
    let names: Vec<&str> = path
        .strip_prefix("::")
        .unwrap_or(path)
        .split("::")
        .collect();
    names
        .iter()
        .all(|name| {
            let mut chars = name.chars();
            chars
                .next()
                .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
                && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
                && !DROPPED.contains(name)
        })
        .then_some(names)
}

/// May a lookup through a directive of the path `names` find something
/// whatever the name looked up: the file sees a type declaration named like
/// its first segment, or a declaration named like a later one writes the
/// first in its qualified name?
fn opens_every_lookup(
    names: &[&str],
    context: &dyn ResolutionContext,
    visible: &dyn Fn(&Node) -> bool,
) -> bool {
    crate::cpp_type_aliases::cpp_declares_type(names[0], context, visible)
        || (names.len() > 1
            && crate::cpp_type_aliases::cpp_segment_declarations(
                &names[1..].join("::"),
                context,
                visible,
            )
            .is_none_or(|declarations| {
                declarations
                    .iter()
                    .any(|node| words_of(&node.qualified_name).any(|word| word == names[0]))
            }))
}

/// The runs of identifier characters in a qualified name: a segment a lookup
/// spells it with is one of them.
fn words_of(qualified: &str) -> impl Iterator<Item = &str> {
    qualified
        .split(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
        .filter(|word| !word.is_empty())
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

    /// What a lookup answered, comparably: found, no class or not found, the
    /// node found and whether exactly.
    type Answer = (u8, String, bool);

    /// [`Answer`] of a lookup.
    fn answer(written: &CppWrittenClass) -> Answer {
        match written {
            CppWrittenClass::Found { node, exact } => (0, node.id.clone(), *exact),
            CppWrittenClass::NoClass => (1, String::new(), false),
            CppWrittenClass::NotFound => (2, String::new(), false),
        }
    }

    /// Random projects of a header declaring classes, nested classes, classes
    /// and typedefs named like namespaces, classes deriving from one with
    /// nested classes, typedefs, alias declarations and namespace aliases in
    /// nested namespaces, and source files writing
    /// using-directives (of namespaces that hold the names, that don't, that
    /// a class is named like, qualified and global), using-declarations,
    /// namespace aliases and classes of their own: each name looked up from
    /// every line and a few scopes by the file's indexed usings is the one
    /// found by going over every using before the line.
    #[test]
    fn a_name_looked_up_by_a_file_s_indexed_usings_is_the_one_every_using_finds() {
        const CASES: u64 = 16;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: usize| -> usize {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            usize::try_from(seed % u64::try_from(bound).expect("bound")).expect("index")
        };
        let segments = ["a", "b", "c"];
        let classes = ["X", "Y", "Z"];
        let paths = [
            "a", "b", "c", "a::b", "b::a", "::a", "u", "a::u", "c::b", "b::c",
        ];
        let written = [
            "X",
            "Y",
            "Z",
            "a::X",
            "b::Y",
            "::a::X",
            "a::b::Y",
            "b::X",
            "q::Y",
            "X::Y",
            "b::X",
            "c::Z",
            "u::X",
            "typename a::X",
            "a::b::X",
            "b::a::Z",
        ];
        let scopes = ["Walk", "a::Walk", ""];
        let (mut compared, mut moved, mut kinds) = (0usize, 0usize, [0usize; 3]);
        for case in 0..CASES {
            let mut header = String::new();
            for _ in 0..3 + next(5) {
                let (s1, s2) = (segments[next(3)], segments[next(3)]);
                let (x, y) = (classes[next(3)], classes[next(3)]);
                header.push_str(&match next(11) {
                    0 => format!("namespace {s1} {{ class {x} {{}}; }}\n"),
                    1 => format!("namespace {s1} {{ namespace {s2} {{ class {x} {{}}; }} }}\n"),
                    2 => format!("class {x} {{ public: class {y} {{}}; }};\n"),
                    3 => format!("class {s1} {{ public: class {x} {{}}; }};\n"),
                    4 => format!("namespace {s1} {{ typedef {x} {y}; }}\n"),
                    5 => format!("namespace {s1} {{ using {y} = {s2}::{x}; }}\n"),
                    6 => format!("namespace q = {s1}::{s2};\n"),
                    7 => {
                        format!("namespace {s1} {{ class {s2} {{ public: class {x} {{}}; }}; }}\n")
                    }
                    8 => format!("namespace {s1} {{ class {s2} : public {x} {{}}; }}\n"),
                    9 => format!("class {s1} : public {x} {{}};\n"),
                    _ => format!("typedef {x} {s1};\n"),
                });
            }
            let mut files = vec![("ns.h".to_string(), header)];
            for file in 0..3 {
                let mut text = String::from("#include \"ns.h\"\n");
                for _ in 0..6 + next(5) {
                    let (s1, x) = (segments[next(3)], classes[next(3)]);
                    text.push_str(&match next(7) {
                        0..=2 => format!("using namespace {};\n", paths[next(paths.len())]),
                        3 => format!("using {s1}::{x};\n"),
                        4 => format!("namespace q = {};\n", paths[next(paths.len())]),
                        5 => format!("namespace {s1} {{ class {x} {{}}; }}\n"),
                        _ => "\n".to_string(),
                    });
                }
                text.push_str("void Walk() {}\n");
                files.push((format!("s{file}.cc"), text));
            }
            let borrowed: Vec<(&str, String)> = files
                .iter()
                .map(|(path, text)| (path.as_str(), text.clone()))
                .collect();
            let (root, store) = indexed_cpp_files(&format!("indexed-usings-{case}"), &borrowed);
            let context =
                crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
            let mut wrong = None;
            'case: for (path, text) in &files[1..] {
                let lines = i64::try_from(text.lines().count() + 1).expect("lines");
                for scope in scopes {
                    for name in written {
                        let mut first = None;
                        for line in 1..=lines {
                            let (site, reference) = site_in(path, scope, line);
                            let indexed =
                                answer(&cpp_class_written(name, &site, &reference, &context));
                            let alone =
                                answer(&cpp_class_written_alone(name, &site, &reference, &context));
                            if indexed != alone {
                                wrong = Some(format!(
                                    "case {case}: {name} from {scope} on line {line} of {path}: indexed {indexed:?}, every using {alone:?}\n{}\n{text}",
                                    files[0].1
                                ));
                                break 'case;
                            }
                            if *first.get_or_insert_with(|| alone.clone()) != alone {
                                moved += 1;
                            }
                            kinds[usize::from(alone.0)] += 1;
                            compared += 1;
                        }
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&root);
            if let Some(why) = wrong {
                panic!("{why}");
            }
        }
        assert!(
            moved > compared / 40 && kinds.iter().all(|&kind| kind > compared / 1_000),
            "{compared} lookups, {moved} answered otherwise past the usings, {kinds:?} found, no class, not found"
        );
    }

    /// `a::b` derives from `X`, which nests `Y`: past `using namespace a;`
    /// the name `b::Y` is `X::Y`, and past `using namespace a::b;` so is `Y`,
    /// each found through the base, whose qualified name writes neither `a`
    /// nor `b`. The indexed usings tell both directives for both names, as
    /// going over every using does.
    #[test]
    fn a_directive_reaching_a_member_through_a_base_is_told_by_the_index() {
        let header = "class X { public: class Y {}; };\nnamespace a { class b : public X {}; }\n";
        let source =
            "#include \"ns.h\"\nusing namespace a;\nusing namespace a::b;\nvoid Walk() {}\n";
        let (root, store) = indexed_cpp_files(
            "base-member",
            &[
                ("ns.h", header.to_string()),
                ("walk.cc", source.to_string()),
            ],
        );
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let (site, reference) = site_in("walk.cc", "Walk", 4);
        let found: Vec<(String, Answer, Answer)> = ["b::Y", "Y"]
            .iter()
            .map(|name| {
                let indexed = cpp_class_written(name, &site, &reference, &context);
                let alone = cpp_class_written_alone(name, &site, &reference, &context);
                let qualified = match &indexed {
                    CppWrittenClass::Found { node, exact: true } => node.qualified_name.clone(),
                    other => format!("{other:?}"),
                };
                (qualified, answer(&indexed), answer(&alone))
            })
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        for (qualified, indexed, alone) in found {
            assert_eq!(qualified, "X::Y");
            assert_eq!(indexed, alone);
        }
    }

    /// A header of `n` namespaces `u{i}` each declaring an `Iterator`, and a
    /// source file writing `using namespace u{i};` for each: `Iterator` looked
    /// up after each directive is the nearest's. Each lookup tells the
    /// directives the name's declarations may be found through once for the
    /// name and then the nearest of them, not every declaration's words and
    /// every directive before it, so the words and directives told grow in
    /// proportion to the namespaces, not their square.
    #[test]
    fn a_name_past_many_directives_of_namespaces_holding_it_tells_the_nearest() {
        let steps = |n: usize| -> usize {
            let header: String = (0..n)
                .map(|i| format!("namespace u{i} {{ class Iterator {{}}; }}\n"))
                .collect();
            let source = format!(
                "#include \"ns.h\"\n{}void Walk() {{}}\n",
                (0..n)
                    .map(|i| format!("using namespace u{i};\n"))
                    .collect::<String>()
            );
            let (root, store) =
                indexed_cpp_files("holding", &[("ns.h", header), ("walk.cc", source)]);
            let context =
                crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
            DIRECTIVE_STEPS.with(|steps| steps.set(0));
            let mut wrong = None;
            for i in 0..n {
                let line = i64::try_from(i + 3).expect("line");
                let (site, reference) = site_in("walk.cc", "Walk", line);
                match cpp_class_written("Iterator", &site, &reference, &context) {
                    CppWrittenClass::Found { node, exact: true }
                        if node.qualified_name == format!("u{i}::Iterator") => {}
                    other => {
                        wrong = Some(format!("Iterator on line {line}: {other:?}"));
                        break;
                    }
                }
            }
            let told = DIRECTIVE_STEPS.with(std::cell::Cell::get);
            let _ = std::fs::remove_dir_all(&root);
            if let Some(why) = wrong {
                panic!("{why}");
            }
            told
        };
        let (half, whole) = (steps(300), steps(600));
        assert!(
            whole <= half * 5 / 2 && whole <= 8 * 600,
            "the lookups told {half} words and directives for 300 namespaces, {whole} for 600"
        );
    }
}
