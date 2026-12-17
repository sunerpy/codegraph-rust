//! C and C++ references whose resolution reads another file's text
//! (W4-CPP-04, upstream #2399), so that a sync re-resolves them as a fresh
//! index would.
//!
//! Receiver inference reads a receiver's declaration in the calling file or in
//! its same-stem header (`x.cc` reads `x.h`, `x.hpp`, `x.hxx`), and an alias
//! lookup finds aliases by name in every C/C++ file, reads their declarations
//! and walks class heads for bases. None of that text is a node, so a changed
//! header leaves an unchanged caller's edge where the old text put it. Two
//! lanes send such callers down the sync's whole-file lane:
//!
//! - **Same stem:** a changed header's same-stem sources.
//! - **Names:** what an alias lookup reads of a changed C/C++ file, its *type
//!   surface* (aliases with their declarations, class-like and enum nodes,
//!   each class's bases), before and after the change. An alias that changed,
//!   a type added or removed under an alias's name, and a class whose bases
//!   changed (with every class deriving from it, whose out-of-line methods
//!   name only their own class) seed a set of names, closed over the aliases
//!   whose declarations mention them. Every unchanged C/C++ file whose text
//!   mentions one of them is re-resolved whole, with a header's same-stem
//!   sources.
//! - **Declared types:** a class-like type or enum added or removed under
//!   any name changes the class a receiver's declared or held type names
//!   when C++ name lookup reads it (upstream #2493, #2440), and, as a base,
//!   whether every base of a class deriving from it is known (#2530). The
//!   names that came or went seed a second set, closed over the classes
//!   deriving from them and the aliases whose declarations mention them. In
//!   each unchanged C/C++ file whose text mentions one, or whose same-stem
//!   header does, only the references that may read it are re-resolved, at
//!   their sites ([`CppDependents::reads`], [`reads_through`]): those written
//!   with such a name, and those written through a name its declaration
//!   lines give a type, closed over the range-`for` and `auto` lines that
//!   hand that type on. The work goes with the sites so found, not with the
//!   files mentioning the name, of which a common class name has many.
//!
//! The surfaces before the change come from one snapshot of the store taken
//! before the sync first changes a C/C++ file, so a file changed earlier in
//! the batch, whose nodes took other files' `extends` edges with them, cannot
//! hide what a later file held. The names the namespace rows seed
//! ([`crate::cpp_namespace_rows`], W4-CPP-07) join the name lane. A sync
//! withdraws [`VERSION_KEY`] before its first change and writes it back once
//! everything resolved; an index without it, or with an older version,
//! re-resolves every C/C++ file once and rebuilds the namespace rows.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use codegraph_store::Store;
use codegraph_store::queries::ReferenceSite;

/// Metadata key present when no sync left a C/C++ dependent unrefreshed.
pub const VERSION_KEY: &str = "cpp_type_surface_version";
/// Value of [`VERSION_KEY`]. 2: the namespace rows exist (W4-CPP-07). 3: a
/// type that came or went re-resolves the references that may read it as a
/// declared type or a base.
pub const VERSION: &str = "3";

/// The lines a declaration whose type a line opens may run on to, past that
/// line: a declaration begun above is read over six lines at most
/// (`cpp_receivers::cpp_declaration_begun_above`).
const DECLARATION_LINES: usize = 6;

/// The lines a range-`for`'s range is read over (`cpp_range_expression`).
const RANGE_LINES: usize = 4;

/// Words that name no variable a type is read for, nor hand one on.
const NOT_RECEIVERS: &[&str] = &[
    "auto",
    "bool",
    "char",
    "class",
    "const",
    "constexpr",
    "decltype",
    "delete",
    "do",
    "double",
    "else",
    "false",
    "float",
    "for",
    "if",
    "inline",
    "int",
    "long",
    "new",
    "nullptr",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "std",
    "struct",
    "template",
    "this",
    "true",
    "typename",
    "unsigned",
    "void",
    "volatile",
    "while",
];

/// Kinds of the nodes a type surface reads.
const SURFACE_KINDS: [NodeKind; 5] = [
    NodeKind::TypeAlias,
    NodeKind::Class,
    NodeKind::Struct,
    NodeKind::Union,
    NodeKind::Enum,
];

/// Extensions of the sources whose receiver inference reads a same-stem
/// header (`infer_cpp_receiver_type`, case-insensitive).
const SOURCE_EXTENSIONS: [&str; 4] = ["c", "cc", "cpp", "cxx"];

pub(crate) fn is_c_family(language: Language) -> bool {
    matches!(language, Language::C | Language::Cpp)
}

/// A path receiver inference reads as a source's header: `.h`, `.hpp` or
/// `.hxx`, the spellings it substitutes.
pub(crate) fn is_header_path(path: &str) -> bool {
    path.ends_with(".h") || path.ends_with(".hpp") || path.ends_with(".hxx")
}

/// A written base reduced to the name an alias lookup reads: template
/// arguments dropped, the last `::` segment (`ns::Base<T>` → `Base`).
fn base_name(written: &str) -> String {
    let mut bare = String::with_capacity(written.len());
    let mut depth = 0usize;
    for c in written.chars() {
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ if depth == 0 => bare.push(c),
            _ => {}
        }
    }
    bare.rsplit("::")
        .find(|segment| !segment.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Each identifier token of `text`, `[A-Za-z_][A-Za-z0-9_]*`.
pub(crate) fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    std::iter::from_fn(move || {
        while at < bytes.len() {
            let start = at;
            if bytes[at] == b'_' || bytes[at].is_ascii_alphabetic() {
                at += 1;
                while at < bytes.len() && (bytes[at] == b'_' || bytes[at].is_ascii_alphanumeric()) {
                    at += 1;
                }
                // A token right after a digit run (`0x1F`) is not one.
                if start > 0 && bytes[start - 1].is_ascii_digit() {
                    continue;
                }
                return Some(&text[start..at]);
            }
            at += 1;
        }
        None
    })
}

fn mentions(text: &str, names: &HashSet<String>) -> bool {
    identifiers(text).any(|word| names.contains(word))
}

/// What an alias lookup reads of one file's declarations. Each list is a
/// sorted multiset.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TypeSurface {
    /// `(qualified name, name, declaration)` of each alias.
    aliases: Vec<(String, String, String)>,
    /// `(kind, qualified name, name)` of each class, struct, union and enum.
    types: Vec<(&'static str, String, String)>,
    /// `(class qualified name, class name, base name)` of each base.
    bases: Vec<(String, String, String)>,
}

impl TypeSurface {
    fn note_node(&mut self, node: &Node) {
        if node.kind == NodeKind::TypeAlias {
            self.aliases.push((
                node.qualified_name.clone(),
                node.name.clone(),
                node.signature.clone().unwrap_or_default(),
            ));
        } else {
            self.types.push((
                node.kind.as_str(),
                node.qualified_name.clone(),
                node.name.clone(),
            ));
        }
    }

    fn note_base(&mut self, class: &Node, base: String) {
        self.bases
            .push((class.qualified_name.clone(), class.name.clone(), base));
    }

    fn sort(&mut self) {
        self.aliases.sort();
        self.types.sort();
        self.bases.sort();
    }

    /// `path`'s surface as the store holds it right after the file was
    /// re-extracted: its bases are all still unresolved references.
    fn of_file(store: &Store, path: &str) -> Result<Self> {
        let mut surface = Self::default();
        let mut classes = HashMap::new();
        for node in store.nodes_by_file_path(path)? {
            if is_c_family(node.language) && SURFACE_KINDS.contains(&node.kind) {
                surface.note_node(&node);
                classes.insert(node.id.clone(), node);
            }
        }
        for reference in store.unresolved_refs_by_file_path(path)? {
            if reference.reference_kind == EdgeKind::Extends
                && let Some(class) = classes.get(&reference.from_node_id)
            {
                surface.note_base(class, base_name(&reference.reference_name));
            }
        }
        surface.sort();
        Ok(surface)
    }
}

/// Every C/C++ file's type surface, read in one pass.
#[derive(Debug, Default)]
struct Snapshot {
    files: BTreeMap<String, TypeSurface>,
}

impl Snapshot {
    fn read(store: &Store) -> Result<Self> {
        let mut files: BTreeMap<String, TypeSurface> = BTreeMap::new();
        let mut nodes: HashMap<String, Node> = HashMap::new();
        for kind in SURFACE_KINDS {
            for node in store.nodes_by_kind(kind)? {
                if is_c_family(node.language) {
                    files
                        .entry(node.file_path.clone())
                        .or_default()
                        .note_node(&node);
                    nodes.insert(node.id.clone(), node);
                }
            }
        }
        for edge in store.edges_by_kind(EdgeKind::Extends)? {
            let Some(class) = nodes.get(&edge.source) else {
                continue;
            };
            let base = match nodes.get(&edge.target) {
                Some(target) => target.name.clone(),
                None => match store.node_by_id(&edge.target)? {
                    Some(target) => target.name,
                    None => continue,
                },
            };
            files
                .entry(class.file_path.clone())
                .or_default()
                .note_base(class, base);
        }
        for reference in store.unresolved_refs_of_kind(EdgeKind::Extends)? {
            if let Some(class) = nodes.get(&reference.from_node_id) {
                files
                    .entry(class.file_path.clone())
                    .or_default()
                    .note_base(class, base_name(&reference.reference_name));
            }
        }
        for surface in files.values_mut() {
            surface.sort();
        }
        Ok(Self { files })
    }
}

/// What one sync changed that C/C++ resolution in other files reads.
#[derive(Debug, Default)]
pub(crate) struct CppChanges {
    /// Every C/C++ file's surface before the sync first changed a C/C++
    /// file.
    snapshot: Option<Snapshot>,
    /// Each changed file that is, or was, C or C++, with its surface after
    /// the change (empty once removed or no longer C/C++).
    after: BTreeMap<String, TypeSurface>,
    /// Every changed path a source's receiver inference may read as its
    /// header.
    headers: BTreeSet<String>,
    /// Each changed C/C++ file's methods before its first change and after
    /// its last, as `(owner's qualified name, method name)`.
    methods_before: BTreeMap<String, BTreeSet<(String, String)>>,
    methods_after: BTreeMap<String, BTreeSet<(String, String)>>,
    /// What the changed files held for their namespace rows (W4-CPP-07).
    pub(crate) namespaces: crate::cpp_namespace_rows::NamespaceChanges,
}

impl CppChanges {
    /// Before `path` changes: take the snapshot on the batch's first C/C++
    /// change. `c_family` is whether the file is C or C++ before or after it.
    pub(crate) fn before_change(
        &mut self,
        store: &Store,
        path: &str,
        c_family: bool,
    ) -> Result<()> {
        if is_header_path(path) {
            self.headers.insert(path.to_string());
        }
        if c_family && self.snapshot.is_none() {
            self.snapshot = Some(Snapshot::read(store)?);
        }
        if c_family && !self.methods_before.contains_key(path) {
            self.methods_before
                .insert(path.to_string(), methods_of_file(store, path)?);
        }
        Ok(())
    }

    /// After `path` changed (or left the index): record its surface.
    /// `c_family` is as in [`Self::before_change`]; `present` is whether the
    /// file is still indexed as C or C++.
    pub(crate) fn after_change(
        &mut self,
        store: &Store,
        path: &str,
        c_family: bool,
        present: bool,
    ) -> Result<()> {
        if c_family {
            let surface = if present {
                TypeSurface::of_file(store, path)?
            } else {
                TypeSurface::default()
            };
            self.after.insert(path.to_string(), surface);
            let methods = if present {
                methods_of_file(store, path)?
            } else {
                BTreeSet::new()
            };
            self.methods_after.insert(path.to_string(), methods);
        }
        Ok(())
    }

    /// The methods the changed files gained, by name, each with the names
    /// of the classes that gained it.
    fn gained_methods(&self) -> BTreeMap<String, HashSet<String>> {
        let before: BTreeSet<&(String, String)> = self.methods_before.values().flatten().collect();
        let mut gained: BTreeMap<String, HashSet<String>> = BTreeMap::new();
        for (owner, method) in self.methods_after.values().flatten() {
            if !before.contains(&(owner.clone(), method.clone())) {
                let class = owner.rsplit("::").next().unwrap_or(owner);
                gained
                    .entry(method.clone())
                    .or_default()
                    .insert(class.to_string());
            }
        }
        gained
    }

    /// The names a changed surface touches: see the module documentation.
    fn touched_names(&self, store: &Store) -> Result<Touched> {
        let Some(snapshot) = &self.snapshot else {
            return Ok(Touched::default());
        };
        let empty = TypeSurface::default();
        let mut aliases_changed = HashSet::new();
        let mut types_changed = HashSet::new();
        let mut classes_changed = HashSet::new();
        for (path, after) in &self.after {
            let before = snapshot.files.get(path).unwrap_or(&empty);
            for (_, name, _) in symmetric_difference(&before.aliases, &after.aliases) {
                aliases_changed.insert(name.clone());
            }
            for (_, _, name) in symmetric_difference(&before.types, &after.types) {
                types_changed.insert(name.clone());
            }
            let bases = |surface: &TypeSurface| {
                let mut by_class: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
                for (qualified, name, base) in &surface.bases {
                    by_class
                        .entry((qualified.clone(), name.clone()))
                        .or_default()
                        .push(base.clone());
                }
                by_class
            };
            let (old, new) = (bases(before), bases(after));
            for (class, old_bases) in &old {
                if new.get(class) != Some(old_bases) {
                    classes_changed.insert(class.1.clone());
                }
            }
            for (class, new_bases) in &new {
                if old.get(class) != Some(new_bases) {
                    classes_changed.insert(class.1.clone());
                }
            }
        }
        // Every alias the lookup may see, before the change and now.
        let mut aliases: Vec<(String, String)> = snapshot
            .files
            .values()
            .flat_map(|surface| surface.aliases.iter())
            .map(|(_, name, declaration)| (name.clone(), declaration.clone()))
            .collect();
        for node in store.nodes_by_kind(NodeKind::TypeAlias)? {
            if is_c_family(node.language) {
                aliases.push((node.name, node.signature.unwrap_or_default()));
            }
        }
        let alias_names: HashSet<&str> = aliases.iter().map(|(name, _)| name.as_str()).collect();
        let mut names: HashSet<String> = aliases_changed;
        names.extend(
            types_changed
                .iter()
                .filter(|name| alias_names.contains(name.as_str()))
                .cloned(),
        );
        // A class whose bases changed, and every class deriving from it.
        let mut derivations: Vec<(String, String)> = snapshot
            .files
            .values()
            .chain(self.after.values())
            .flat_map(|surface| surface.bases.iter())
            .map(|(_, class, base)| (class.clone(), base.clone()))
            .collect();
        derivations.sort();
        derivations.dedup();
        let mut classes = classes_changed;
        loop {
            let before = classes.len();
            for (class, base) in &derivations {
                if classes.contains(base) {
                    classes.insert(class.clone());
                }
            }
            if classes.len() == before {
                break;
            }
        }
        names.extend(classes);
        // Close over the aliases whose declarations mention a touched name.
        close_over_aliases(&mut names, &aliases);
        // A type that came or went under any name, with the classes deriving
        // from it and the aliases naming it.
        let mut declared = types_changed;
        close_over_derivations(&mut declared, &derivations, &aliases);
        // A class that gained a method, with the classes deriving from it and
        // the aliases naming them, unless a type of its name came or went.
        let mut gained = self.gained_methods();
        for classes in gained.values_mut() {
            classes.retain(|class| !declared.contains(class));
            close_over_derivations(classes, &derivations, &aliases);
        }
        gained.retain(|_, classes| !classes.is_empty());
        Ok(Touched {
            names,
            declared,
            gained,
        })
    }

    /// The unchanged files this sync must re-resolve: every indexed C/C++
    /// file whole on `bootstrap`, otherwise the lanes of the module
    /// documentation, the name lane also taking the namespace rows'
    /// `namespace_names`. `reindexed` files resolve anyway and are left out.
    pub(crate) fn dependent_files(
        &self,
        store: &Store,
        project_root: &Path,
        max_file_size: u64,
        reindexed: &HashSet<String>,
        bootstrap: bool,
        namespace_names: &HashSet<String>,
    ) -> Result<CppDependents> {
        if !bootstrap
            && self.headers.is_empty()
            && self.snapshot.is_none()
            && namespace_names.is_empty()
        {
            return Ok(CppDependents::default());
        }
        let files = store.all_files()?;
        let mut out = BTreeSet::new();
        let mut declared = HashSet::new();
        let mut reads = BTreeMap::new();
        let mut gained_sites = BTreeMap::new();
        if bootstrap {
            out.extend(
                files
                    .iter()
                    .filter(|file| is_c_family(file.language))
                    .map(|file| file.path.clone()),
            );
        } else {
            let sources = same_stem_sources(files.iter().map(|file| file.path.as_str()));
            for header in &self.headers {
                out.extend(
                    sources
                        .get(header_stem(header))
                        .into_iter()
                        .flatten()
                        .cloned(),
                );
            }
            let touched = self.touched_names(store)?;
            let mut names = touched.names.clone();
            names.extend(namespace_names.iter().cloned());
            declared = touched.declared.clone();
            #[cfg(test)]
            tests::LAST_NAMES.with(|last| {
                let mut sorted: Vec<String> = names.iter().cloned().collect();
                sorted.sort();
                *last.borrow_mut() = Some(sorted);
            });
            // The texts of the files mentioning a declared type's name, for
            // the declared-type lane.
            let mut mentioning: BTreeMap<String, String> = BTreeMap::new();
            if !names.is_empty() || !declared.is_empty() {
                for file in &files {
                    if !(is_c_family(file.language) || is_header_path(&file.path))
                        || reindexed.contains(&file.path)
                    {
                        continue;
                    }
                    let Ok((_, SourceText::Text(text))) =
                        read_stored_source(project_root, &file.path, max_file_size)
                    else {
                        continue;
                    };
                    if mentions(&text, &names) {
                        out.insert(file.path.clone());
                        if is_header_path(&file.path) {
                            out.extend(
                                sources
                                    .get(header_stem(&file.path))
                                    .into_iter()
                                    .flatten()
                                    .cloned(),
                            );
                        }
                    } else if mentions(&text, &declared) {
                        mentioning.insert(file.path.clone(), text);
                    }
                }
            }
            let read = |path: &str| match read_stored_source(project_root, path, max_file_size) {
                Ok((_, SourceText::Text(text))) => Some(text),
                _ => None,
            };
            reads = declared_type_reads(&mentioning, &sources, &out, &declared, read);
            gained_sites = gained_method_sites(store, &touched.gained, read)?;
        }
        out.retain(|file| !reindexed.contains(file));
        reads.retain(|file, _| !reindexed.contains(file) && !out.contains(file));
        gained_sites.retain(|file, _| !reindexed.contains(file) && !out.contains(file));
        Ok(CppDependents {
            files: out,
            reads,
            declared,
            gained_sites,
        })
    }
}

/// What the C/C++ lanes send a sync's resolution: the files it
/// re-resolves whole, and for the declared-type lane the names each other
/// file's references may read a touched type through.
#[derive(Debug, Default)]
pub(crate) struct CppDependents {
    /// The unchanged files re-resolved whole.
    pub(crate) files: BTreeSet<String>,
    /// For each unchanged file whose references may read a declared type
    /// that came or went, the names [`reads_through`] takes.
    pub(crate) reads: BTreeMap<String, BTreeSet<String>>,
    /// The declared-type lane's names.
    pub(crate) declared: HashSet<String>,
    /// The parked calls of a method a class gained whose receivers may be
    /// typed with it, at their sites ([`gained_method_sites`]).
    pub(crate) gained_sites: BTreeMap<String, BTreeSet<ReferenceSite>>,
}

impl CppDependents {
    /// Whether `reference_name`, in `file`, may read a declared type of the
    /// lane's ([`reads_through`]).
    pub(crate) fn reads_through(&self, file: &str, reference_name: &str) -> bool {
        self.reads
            .get(file)
            .is_some_and(|receivers| reads_through(reference_name, receivers, &self.declared))
    }
}

/// The names of [`CppChanges::touched_names`].
#[derive(Debug, Default)]
struct Touched {
    /// Their files are re-resolved whole.
    names: HashSet<String>,
    /// The declared-type lane's.
    declared: HashSet<String>,
    /// For each method name a class gained, the names of the classes whose
    /// receivers may now reach it (the class, the classes deriving from it,
    /// the aliases naming them).
    gained: BTreeMap<String, HashSet<String>>,
}

/// Add to `names` the classes deriving from one of them (`derivations` are
/// `(class, base)` names) and the aliases whose declarations mention one,
/// until none is added.
fn close_over_derivations(
    names: &mut HashSet<String>,
    derivations: &[(String, String)],
    aliases: &[(String, String)],
) {
    loop {
        let before = names.len();
        for (class, base) in derivations {
            if names.contains(base) {
                names.insert(class.clone());
            }
        }
        close_over_aliases(names, aliases);
        if names.len() == before {
            break;
        }
    }
}

/// `(owner's qualified name, method name)` of each C/C++ method `path`
/// declares or defines, as the store holds it.
fn methods_of_file(store: &Store, path: &str) -> Result<BTreeSet<(String, String)>> {
    Ok(store
        .nodes_by_file_path(path)?
        .into_iter()
        .filter(|node| is_c_family(node.language) && node.kind == NodeKind::Method)
        .filter_map(|node| {
            let (owner, _) = node.qualified_name.rsplit_once("::")?;
            Some((owner.to_string(), node.name))
        })
        .collect())
}

/// Add to `names` every alias whose declaration mentions one of them.
fn close_over_aliases(names: &mut HashSet<String>, aliases: &[(String, String)]) {
    loop {
        let before = names.len();
        for (name, declaration) in aliases {
            if !names.contains(name) && mentions(declaration, names) {
                names.insert(name.clone());
            }
        }
        if names.len() == before {
            break;
        }
    }
}

/// For each file `mentioning` (path → text) a `declared` name, and each
/// same-stem source of such a header, the names its references may read a
/// declared type through ([`receivers_reading`]): a source reads its own
/// text and its same-stem headers', as receiver inference does. `whole`
/// files go whole anyway; `read` reads a source the map lacks.
fn declared_type_reads(
    mentioning: &BTreeMap<String, String>,
    sources: &HashMap<&str, Vec<String>>,
    whole: &BTreeSet<String>,
    declared: &HashSet<String>,
    read: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut out = BTreeMap::new();
    if declared.is_empty() || mentioning.is_empty() {
        return out;
    }
    // Each source with the mentioning headers it reads.
    let mut headers_of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for path in mentioning.keys() {
        if is_header_path(path) {
            for source in sources.get(header_stem(path)).into_iter().flatten() {
                headers_of
                    .entry(source.as_str())
                    .or_default()
                    .push(path.as_str());
            }
        }
    }
    let mut files: BTreeSet<&str> = mentioning.keys().map(String::as_str).collect();
    files.extend(headers_of.keys().copied());
    for file in files {
        if whole.contains(file) {
            continue;
        }
        let own = match mentioning.get(file) {
            Some(text) => Some(text.clone()),
            None => read(file),
        };
        let Some(own) = own else {
            continue;
        };
        let mut texts = vec![own.as_str()];
        for header in headers_of.get(file).into_iter().flatten() {
            if let Some(text) = mentioning.get(*header) {
                texts.push(text.as_str());
            }
        }
        let receivers = receivers_reading(&texts, declared);
        if !receivers.is_empty() {
            out.insert(file.to_string(), receivers);
        }
    }
    out
}

/// Bytes that end or open a statement, or close a template argument list:
/// inside a literal they are text, so a literal's are blanked.
fn is_structural(byte: u8) -> bool {
    matches!(byte, b';' | b'{' | b'}' | b'>')
}

/// The raw string literal whose `R"` opens at `bytes[quote - 1..]`, read as
/// C++ reads one (`R"delim(` … `)delim"`, a delimiter of at most 16
/// characters): the closing sequence to look for, or `None` when `R` is part
/// of a longer name or the delimiter is no delimiter.
fn raw_string_close(bytes: &[u8], quote: usize) -> Option<Vec<u8>> {
    // `R`, `u8R`, `uR`, `UR` or `LR`, starting a token.
    let mut start = quote - 1;
    while start > 0 && (bytes[start - 1] == b'_' || bytes[start - 1].is_ascii_alphanumeric()) {
        start -= 1;
    }
    if !matches!(&bytes[start..quote], b"R" | b"u8R" | b"uR" | b"UR" | b"LR") {
        return None;
    }
    let open = bytes[quote + 1..]
        .iter()
        .take(17)
        .position(|&byte| byte == b'(')?;
    let delimiter = &bytes[quote + 1..quote + 1 + open];
    if delimiter
        .iter()
        .any(|&byte| byte.is_ascii_whitespace() || matches!(byte, b'\\' | b')' | b'"'))
    {
        return None;
    }
    let mut close = vec![b')'];
    close.extend_from_slice(delimiter);
    close.push(b'"');
    Some(close)
}

/// Each line of a C or C++ `text` as code, byte for byte: comments blanked
/// (a block comment across lines, a line comment to its line's end), and in
/// string, character and raw string literals the bytes that end or open a
/// statement or close a template argument list ([`is_structural`]) and the
/// comment markers lose their meaning. A literal's names stay: a misread
/// literal can only leave more names, more open `<`s and fewer statement
/// ends than the code has, never fewer names or `<`s. Linear in the text.
pub(crate) fn code_lines(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let literal = |out: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if is_structural(*byte) || matches!(*byte, b'/' | b'*') {
                *byte = b' ';
            }
        }
    };
    let mut at = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                let end = bytes[at..]
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(bytes.len(), |offset| at + offset);
                blank(&mut out, at, end);
                at = end;
            }
            b'/' if bytes.get(at + 1) == Some(&b'*') => {
                let end = bytes[at + 2..]
                    .windows(2)
                    .position(|pair| pair == b"*/")
                    .map_or(bytes.len(), |offset| at + 2 + offset + 2);
                blank(&mut out, at, end);
                at = end;
            }
            b'"' => {
                if at > 0
                    && bytes[at - 1] == b'R'
                    && let Some(close) = raw_string_close(bytes, at)
                {
                    let contents_end = bytes[at + 1..]
                        .windows(close.len())
                        .position(|window| window == close.as_slice())
                        .map_or(bytes.len(), |offset| at + 1 + offset);
                    literal(&mut out, at + 1, contents_end);
                    at = (contents_end + close.len()).min(bytes.len());
                    continue;
                }
                at = literal_end(bytes, at, b'"', &mut out);
            }
            // A `'` after a digit or a name separates digits (`1'000`), past
            // a character literal's prefix (`u8'x'`, `L'x'`).
            b'\'' => {
                let mut start = at;
                while start > 0
                    && (bytes[start - 1] == b'_' || bytes[start - 1].is_ascii_alphanumeric())
                {
                    start -= 1;
                }
                if start == at || matches!(&bytes[start..at], b"u8" | b"u" | b"U" | b"L") {
                    at = literal_end(bytes, at, b'\'', &mut out);
                } else {
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
    // Only ASCII bytes were blanked: the text stays UTF-8.
    String::from_utf8(out)
        .unwrap_or_else(|_| text.to_string())
        .split('\n')
        .map(str::to_string)
        .collect()
}

/// Past the string or character literal whose `quote` opens at
/// `bytes[open]`: the byte after its closing quote, or its line's end.
/// Its contents lose their structure in `out` ([`code_lines`]).
fn literal_end(bytes: &[u8], open: usize, quote: u8, out: &mut [u8]) -> usize {
    let mut at = open + 1;
    while at < bytes.len() && bytes[at] != quote && bytes[at] != b'\n' {
        if bytes[at] == b'\\' && at + 1 < bytes.len() && bytes[at + 1] != b'\n' {
            out[at + 1] = if is_structural(bytes[at + 1]) || matches!(bytes[at + 1], b'/' | b'*') {
                b' '
            } else {
                bytes[at + 1]
            };
            at += 2;
            continue;
        }
        if is_structural(bytes[at]) || matches!(bytes[at], b'/' | b'*') {
            out[at] = b' ';
        }
        at += 1;
    }
    if at < bytes.len() && bytes[at] == quote {
        at + 1
    } else {
        at
    }
}

/// The `<`s a declaration's template argument lists leave open after
/// `line` (code), counted on from `open`, those of the lines before since
/// the last `;`, `{` or `}`: every `<` opens one (a comparison or shift
/// included), a `>` closes one unless it is half of `->` or `>=`.
fn open_template_arguments(line: &str, mut open: usize) -> usize {
    let bytes = line.as_bytes();
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b';' | b'{' | b'}' => open = 0,
            b'<' => open += 1,
            b'>' if !(at > 0 && bytes[at - 1] == b'-') && bytes.get(at + 1) != Some(&b'=') => {
                open = open.saturating_sub(1);
            }
            _ => {}
        }
    }
    open
}

/// For each method a class gained (`gained`: the method's name, the names
/// of the classes whose receivers may now reach it), the C/C++ calls of its
/// name waiting unresolved whose receiver may be typed with one of them
/// ([`receivers_reading`] over the calling file and its same-stem headers,
/// [`reads_through`]), at their sites. A typed call on a class that surely
/// lacks a method waits unresolved (upstream #2530); the sync's retry by a
/// name's tail wakes at most a ceiling of such calls, so this lane takes
/// every one, and re-resolves only those. `read` reads a file's text.
fn gained_method_sites(
    store: &Store,
    gained: &BTreeMap<String, HashSet<String>>,
    read: impl Fn(&str) -> Option<String>,
) -> Result<BTreeMap<String, BTreeSet<ReferenceSite>>> {
    let mut out: BTreeMap<String, BTreeSet<ReferenceSite>> = BTreeMap::new();
    if gained.is_empty() {
        return Ok(out);
    }
    let names: Vec<String> = gained.keys().cloned().collect();
    // Each file's waiting calls, by the method they name.
    let mut by_file: BTreeMap<String, Vec<(String, codegraph_core::types::UnresolvedRef)>> =
        BTreeMap::new();
    for reference in store.unresolved_refs_by_name_tails(&names, usize::MAX)? {
        if !is_c_family(reference.language) || reference.reference_kind != EdgeKind::Calls {
            continue;
        }
        let tail = codegraph_store::reference_name_tail(
            &reference.reference_name,
            reference.reference_kind,
        );
        if gained.contains_key(&tail) {
            by_file
                .entry(reference.file_path.clone())
                .or_default()
                .push((tail, reference));
        }
    }
    for (file, references) in by_file {
        let Some(own) = read(&file) else {
            continue;
        };
        // A source reads its same-stem headers' declarations.
        let headers: Vec<String> = same_stem_headers(&file)
            .iter()
            .filter_map(|header| read(header))
            .collect();
        let mut texts = vec![own.as_str()];
        texts.extend(headers.iter().map(String::as_str));
        let mut receivers: HashMap<&str, BTreeSet<String>> = HashMap::new();
        for (tail, reference) in references {
            let Some((method, classes)) = gained.get_key_value(&tail) else {
                continue;
            };
            let reached = receivers
                .entry(method.as_str())
                .or_insert_with(|| receivers_reading(&texts, classes));
            if reads_through(&reference.reference_name, reached, classes) {
                out.entry(file.clone()).or_default().insert(ReferenceSite {
                    from_node_id: reference.from_node_id,
                    line: reference.line,
                    col: reference.col,
                });
            }
        }
    }
    Ok(out)
}

/// The names in `texts` a reference may read a type named in `seeds`
/// through, an over-approximation read from the texts' code
/// ([`code_lines`]): every identifier from the first one of them on a line
/// that writes one (every identifier of an `auto` line), of the line after
/// it when it ends no statement (a type written alone above its name,
/// upstream #2555) and, when a template argument list is open after it (one
/// it opens or one opened on a line above, since the last `;`, `{` or `}`),
/// of the [`DECLARATION_LINES`] lines a declaration begun there may run on
/// to; then every identifier of a range-`for` line whose range (read on to
/// [`RANGE_LINES`] lines while its parentheses stay open) names one of
/// those, and of an `auto` line that does, until none is added: the loop's
/// variable has its range's element type (upstream #2492), the local its
/// initializer's. Linear in the texts.
fn receivers_reading(texts: &[&str], seeds: &HashSet<String>) -> BTreeSet<String> {
    let mut receivers: BTreeSet<String> = BTreeSet::new();
    let code: Vec<Vec<String>> = texts.iter().map(|text| code_lines(text)).collect();
    // (identifiers a line gives a type to, identifiers it reads one from)
    let mut flows: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for lines in &code {
        let mut reach = 0usize;
        let mut open = 0usize;
        // The aliases the text declares of a seed (`typedef Iterator It;`,
        // `using It = Iterator;`), which receiver inference follows from the
        // calling function's own lines and no node holds: seeds from there
        // on.
        let mut local: HashSet<&str> = HashSet::new();
        for (index, line) in lines.iter().enumerate() {
            open = open_template_arguments(line, open);
            let all: Vec<&str> = identifiers(line).collect();
            let is_for = all.contains(&"for");
            let is_auto = all.contains(&"auto");
            let words: Vec<&str> = all
                .into_iter()
                .filter(|word| !NOT_RECEIVERS.contains(word))
                .collect();
            // A line a declaration begun above runs on to names its
            // variables anywhere; on the line a type is written, they come
            // after it, unless an `auto` initializer names the type.
            let seeded = words
                .iter()
                .position(|word| seeds.contains(*word) || local.contains(word));
            if let Some(seed) = seeded {
                if let Some(alias) = words.iter().position(|word| *word == "using")
                    && line.contains('=')
                    && let Some(name) = words.get(alias + 1)
                {
                    local.insert(*name);
                }
                if words.contains(&"typedef") {
                    local.extend(words[seed + 1..].iter().copied());
                }
            }
            let first = if index < reach {
                Some(0)
            } else if is_auto {
                seeded.map(|_| 0)
            } else {
                seeded
            };
            if let Some(first) = first {
                receivers.extend(words[first..].iter().map(|word| (*word).to_string()));
            }
            if seeded.is_some() {
                // A type line ends no statement.
                reach = reach.max(if line.contains(';') {
                    index + 1
                } else {
                    index + 2
                });
                // The receiver's own line is read with at most six above
                // (`cpp_declaration_begun_above`), so it is at most six
                // below a type line inside an open list.
                if open > 0 {
                    reach = reach.max(index + 1 + DECLARATION_LINES);
                }
            }
            if is_for {
                // The range runs on past the line only while the header's
                // parentheses stay open.
                let parens_open = line.bytes().filter(|&byte| byte == b'(').count()
                    > line.bytes().filter(|&byte| byte == b')').count();
                let lines_read = if parens_open { RANGE_LINES } else { 1 };
                let range = lines[index..lines.len().min(index + lines_read)]
                    .iter()
                    .flat_map(|line| identifiers(line))
                    .filter(|word| !NOT_RECEIVERS.contains(word))
                    .collect();
                flows.push((words, range));
            } else if is_auto {
                flows.push((words.clone(), words));
            }
        }
    }
    let mut by_word: HashMap<&str, Vec<usize>> = HashMap::new();
    for (at, (_, reads)) in flows.iter().enumerate() {
        for word in reads {
            by_word.entry(*word).or_default().push(at);
        }
    }
    let mut fired = vec![false; flows.len()];
    let mut queue: Vec<String> = receivers.iter().cloned().collect();
    while let Some(word) = queue.pop() {
        for &at in by_word.get(word.as_str()).into_iter().flatten() {
            if std::mem::replace(&mut fired[at], true) {
                continue;
            }
            for given in &flows[at].0 {
                if receivers.insert((*given).to_string()) {
                    queue.push((*given).to_string());
                }
            }
        }
    }
    receivers
}

/// Whether a reference written `reference_name` may read a type named in
/// `declared` through `receivers` ([`receivers_reading`]): its last name is
/// one of `declared` (a base's `extends`, a construction), or a name before
/// it (a receiver, a qualifier) is one of either (`it.Next`, `Iterator::Make`).
pub(crate) fn reads_through(
    reference_name: &str,
    receivers: &BTreeSet<String>,
    declared: &HashSet<String>,
) -> bool {
    let words: Vec<&str> = identifiers(reference_name).collect();
    let Some((last, heads)) = words.split_last() else {
        return false;
    };
    declared.contains(*last)
        || heads
            .iter()
            .any(|word| receivers.contains(*word) || declared.contains(*word))
}

/// The items of `a` and `b` (sorted multisets) that one has more of.
fn symmetric_difference<'s, T: Ord>(a: &'s [T], b: &'s [T]) -> Vec<&'s T> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                out.push(x);
                i += 1;
            }
            (Some(_), Some(y)) => {
                out.push(y);
                j += 1;
            }
            (Some(x), None) => {
                out.push(x);
                i += 1;
            }
            (None, Some(y)) => {
                out.push(y);
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

/// `db/memtable` of `db/memtable.h`.
fn header_stem(header: &str) -> &str {
    header.rsplit_once('.').map_or(header, |(stem, _)| stem)
}

/// The indexed sources by stem, for the extensions receiver inference reads
/// a same-stem header from.
fn same_stem_sources<'p>(paths: impl Iterator<Item = &'p str>) -> HashMap<&'p str, Vec<String>> {
    let mut sources: HashMap<&str, Vec<String>> = HashMap::new();
    for path in paths {
        if let Some((stem, extension)) = path.rsplit_once('.')
            && !stem.ends_with('/')
            && SOURCE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        {
            sources.entry(stem).or_default().push(path.to_string());
        }
    }
    sources
}

/// The headers a source's receiver inference reads as its own
/// (`infer_cpp_receiver_type`): `x.h`, `x.hpp` and `x.hxx` of `x.cc`, `x.c`,
/// `x.cpp` or `x.cxx` in any case. None for a header.
fn same_stem_headers(path: &str) -> Vec<String> {
    match path.rsplit_once('.') {
        Some((stem, extension))
            if SOURCE_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known)) =>
        {
            ["h", "hpp", "hxx"]
                .iter()
                .map(|header| format!("{stem}.{header}"))
                .collect()
        }
        _ => Vec::new(),
    }
}

/// Whether the index holds no proof that every C/C++ dependent is current.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every C/C++ dependent is current: a full index, a migration,
/// or a sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    std::thread_local! {
        /// The names the last non-bootstrap [`CppChanges::dependent_files`]
        /// on this thread touched, sorted.
        pub(crate) static LAST_NAMES: std::cell::RefCell<Option<Vec<String>>> =
            const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn a_base_reads_as_its_last_segment_without_template_arguments() {
        assert_eq!(base_name("ns::Base<T, U<V>>"), "Base");
        assert_eq!(base_name("::Base"), "Base");
        assert_eq!(base_name("Base"), "Base");
    }

    #[test]
    fn a_declared_type_reaches_the_names_its_declarations_type() {
        let seeds: HashSet<String> = ["Iterator".to_string()].into();
        let text = "class Holder {\n  std::vector<Iterator*> items_;\n  Other* o;\n};\n\n\n\n\n\nvoid F(Iterator* it, Other* p) {\n  it->Next();\n  for (auto* x : items_)\n    x->Next();\n  for (auto* y : others_) y->Go();\n  auto z = items_.front();\n  Iterator*\n      alone = nullptr;\n  std::map<Iterator*,\n           int,\n           int> table;\n}\n";
        let receivers = receivers_reading(&[text], &seeds);
        for name in ["items_", "it", "p", "x", "z", "alone", "table", "Iterator"] {
            assert!(receivers.contains(name), "{name} in {receivers:?}");
        }
        // Names left of the type on its line, as `F`, declare nothing with it.
        for name in ["o", "y", "others_", "F", "Holder"] {
            assert!(!receivers.contains(name), "{name} in {receivers:?}");
        }
        // A source reads its same-stem header's declarations.
        let header = "class Holder {\n  Iterator* member_;\n};\n";
        let source = "void Holder::Run() {\n  member_->Next();\n  for (auto* m : member_->All()) m->Next();\n}\n";
        let receivers = receivers_reading(&[source, header], &seeds);
        assert!(receivers.contains("member_") && receivers.contains("m"));
        assert!(receivers_reading(&[source], &seeds).is_empty());
    }

    #[test]
    fn a_line_as_code_keeps_its_bytes_and_drops_comments_and_literal_structure() {
        let text = "Foo* a;  // b; c<d\nx = \"//; not a comment\"; /* e;\n f< */ g<h;\nR\"q(/* ; > )\" )q\"; '\"'; 1'000; u8'>';\n// é; ü\n";
        let lines = code_lines(text);
        assert_eq!(
            lines,
            [
                "Foo* a;           ",
                "x = \"    not a comment\";      ",
                "       g<h;",
                "R\"q(       )\" )q\"; '\"'; 1'000; u8' ';",
                "         ",
                "",
            ]
        );
        for (line, code) in text.split('\n').zip(&lines) {
            assert_eq!(line.len(), code.len(), "{line:?}");
        }
        // An unclosed raw string or block comment runs to the end.
        assert_eq!(code_lines("a R\"(x;\ny;"), ["a R\"(x ", "y "]);
        assert_eq!(code_lines("a /* x;\ny;"), ["a      ", "  "]);
        // `R` ending a longer name opens an ordinary string.
        assert_eq!(code_lines("BAR\"(;\"x;"), ["BAR\"( \"x;"]);
    }

    #[test]
    fn open_template_arguments_carry_over_lines_until_a_statement_ends() {
        assert_eq!(open_template_arguments("std::vector<", 0), 1);
        assert_eq!(open_template_arguments("  Iterator*,", 1), 1);
        assert_eq!(open_template_arguments("  PoolAlloc<", 1), 2);
        assert_eq!(open_template_arguments("  int>> its;", 2), 0);
        assert_eq!(open_template_arguments("a->b >= c > d", 2), 1);
        assert_eq!(open_template_arguments("x; y<", 3), 1);
        assert_eq!(open_template_arguments("} z", 3), 0);
    }

    #[test]
    fn a_declaration_over_lines_reaches_its_name() {
        let seeds: HashSet<String> = ["Iterator".to_string()].into();
        for (text, name) in [
            // A list opened above the type, the name two lines below it.
            (
                "void W() {\n  std::vector<\n      Iterator*,\n      PoolAlloc<\n          int>> its;\n  for (auto* it : its) it->Next();\n}\n",
                "it",
            ),
            // A type alone on its line before a comment holding a `;`.
            (
                "void W() {\n  Iterator*  // borrowed; may be null\n      it = Get();\n}\n",
                "it",
            ),
            (
                "void W() {\n  std::unique_ptr<Iterator>  /* owned; */\n      it = Make();\n}\n",
                "it",
            ),
            // A list over four lines, one of them a comment.
            (
                "void W() {\n  std::unique_ptr<\n      Iterator,\n      // the deleter; or none\n      Deleter> it;\n}\n",
                "it",
            ),
        ] {
            let receivers = receivers_reading(&[text], &seeds);
            assert!(
                receivers.contains(name),
                "{name} in {receivers:?} of {text:?}"
            );
        }
        // An alias the walker writes itself names the type on.
        for text in [
            "void W() {\n  typedef Iterator It;\n  It* it = nullptr;\n  it->Next();\n}\n",
            "void W() {\n  using It = Iterator;\n  It* it = nullptr;\n  it->Next();\n}\n",
        ] {
            let receivers = receivers_reading(&[text], &seeds);
            assert!(receivers.contains("it"), "{receivers:?} of {text:?}");
        }
        // A type written only in a comment declares nothing.
        let receivers = receivers_reading(
            &["void W() {\n  // Iterator* it;\n  it->Next();\n}\n"],
            &seeds,
        );
        assert!(receivers.is_empty(), "{receivers:?}");
    }

    #[test]
    fn a_reference_reads_a_declared_type_through_a_receiver_or_a_name() {
        let receivers: BTreeSet<String> = ["it".to_string(), "items_".to_string()].into();
        let declared: HashSet<String> = ["Iterator".to_string()].into();
        let reads = |name: &str| reads_through(name, &receivers, &declared);
        assert!(reads("it.Next"));
        assert!(reads("this.items_.front"));
        assert!(reads("Iterator"));
        assert!(reads("ns::Iterator::Make"));
        assert!(!reads("o.Go"));
        assert!(!reads("Next"));
        assert!(!reads("it"));
    }

    #[test]
    fn identifiers_skip_number_suffixes() {
        assert_eq!(
            identifiers("Table t = 0x1F + Lookup_2;").collect::<Vec<_>>(),
            ["Table", "t", "Lookup_2"]
        );
    }

    #[test]
    fn multiset_differences_count_duplicates() {
        let a = ["a", "a", "b"];
        let b = ["a", "c"];
        assert_eq!(symmetric_difference(&a, &b), [&"a", &"b", &"c"]);
        assert!(symmetric_difference(&a, &a).is_empty());
    }

    #[test]
    fn a_header_reaches_its_sources_of_any_extension_case() {
        let paths = [
            "db/memtable.cc",
            "db/memtable.h",
            "db/MemTable.CPP",
            "db/other.cxx",
        ];
        let sources = same_stem_sources(paths.into_iter());
        assert_eq!(
            sources.get(header_stem("db/memtable.h")),
            Some(&vec!["db/memtable.cc".to_string()])
        );
        assert!(is_header_path("a.hpp") && is_header_path("a.hxx") && !is_header_path("a.H"));
    }
}
