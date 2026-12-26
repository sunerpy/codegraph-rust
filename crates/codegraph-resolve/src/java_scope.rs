//! Java names by scope (upstream #2126, #2195, #2236, in the shape at
//! `b635dd46`): a bare call reaches a method in scope, an import from outside
//! the project owns its name, and a bare type name is a type in reach by
//! package, import or nesting.
//!
//! Supertypes are read from the declarations' heads, as upstream reads them:
//! a first resolution pass has no `extends` edges yet.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::name_matcher::{AncestorSource, AncestorWalk, NameMatcherTables, Namesakes, TypeHead};
use crate::source_facts::SourceFacts;
use crate::strip_comments::{CommentLang, strip_comments_for_regex};
use crate::types::{RefView, ResolutionContext};

/// How many type names a bare call's scope walk visits (upstream #2126).
const SCOPE_TYPE_LIMIT: usize = 40;

/// The kinds a Java type declaration is indexed as. Upstream's
/// `JAVA_TYPE_KINDS` and `JAVA_TYPE_KINDS_VISIBLE` also list `struct`,
/// `trait`, `record` and `annotation`, which no Java node has.
fn is_java_type_kind(kind: NodeKind) -> bool {
    matches!(kind, NodeKind::Class | NodeKind::Interface | NodeKind::Enum)
}

/// `^[A-Za-z_$][\w$]*$` (ASCII), the bare names these rules judge.
fn is_java_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// A Java call by a bare name: `verify(mock)`, `helper()`, and `this.x()` and
/// `super.x()`, which the extractor records as `x`.
pub(crate) fn is_java_bare_call(reference: &RefView) -> bool {
    reference.language == Language::Java
        && reference.reference_kind == EdgeKind::Calls
        && is_java_identifier(&reference.reference_name)
}

/// What a Java file declares about the names it sees: its package and
/// imports (upstream `javaFileScope`, read without comments and strings) and
/// its static imports (upstream `javaStaticImportsOf`, read from the raw
/// text).
#[derive(Debug, Default)]
pub(crate) struct JavaFileScope {
    /// `package a.b;`, or empty.
    package: String,
    /// Single-type and single static imports as written: `a.b.C`, `a.B.m`.
    single: HashSet<String>,
    /// On-demand imports, static ones included, without the `.*`.
    demand: HashSet<String>,
    /// The owners of `import static a.B.*;`: `B`.
    static_owners: HashSet<String>,
    /// `B.m` for each `import static a.B.m;`.
    static_members: HashSet<String>,
}

impl JavaFileScope {
    pub(crate) fn read(source: &str) -> Self {
        static PACKAGE: OnceLock<Regex> = OnceLock::new();
        static IMPORT: OnceLock<Regex> = OnceLock::new();
        static STATIC_IMPORT: OnceLock<Regex> = OnceLock::new();
        let package = PACKAGE.get_or_init(|| {
            Regex::new(r"(?m)^\s*package\s+([A-Za-z0-9_.]+)\s*;").expect("java package")
        });
        let import = IMPORT.get_or_init(|| {
            Regex::new(r"(?m)^\s*import\s+(?:static\s+)?([A-Za-z0-9_.]+?)(\.\*)?\s*;")
                .expect("java import")
        });
        let static_import = STATIC_IMPORT.get_or_init(|| {
            Regex::new(
                r"(?m)^\s*import\s+static\s+([A-Za-z0-9_.$]+)\s*\.\s*(\*|[A-Za-z0-9_$]+)\s*;",
            )
            .expect("java static import")
        });
        let text = strip_comments_for_regex(source, CommentLang::Java);
        let mut scope = Self {
            package: package
                .captures(&text)
                .map(|caps| caps[1].to_string())
                .unwrap_or_default(),
            ..Self::default()
        };
        for caps in import.captures_iter(&text) {
            let path = caps[1].to_string();
            if caps.get(2).is_some() {
                scope.demand.insert(path);
            } else {
                scope.single.insert(path);
            }
        }
        for caps in static_import.captures_iter(source) {
            let owner = caps[1].rsplit('.').next().unwrap_or_default();
            if &caps[2] == "*" {
                scope.static_owners.insert(owner.to_string());
            } else {
                scope.static_members.insert(format!("{owner}.{}", &caps[2]));
            }
        }
        scope
    }
}

/// Whether the Java file `file` can name the type a dotted supertype's path
/// starts at (upstream #3051 `matchDottedSupertype`): one of its own
/// package, `package`, or one it imports, `root` (its dotted fully
/// qualified name), singly or on demand.
pub(crate) fn file_names_type_root(
    file: &str,
    package: &str,
    root: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let scope = file_scope(file, context);
    scope.package == package || scope.single.contains(root) || scope.demand.contains(package)
}

/// `file`'s [`JavaFileScope`], read once per resolution pass; empty when the
/// file is unreadable.
fn file_scope(file: &str, context: &dyn ResolutionContext) -> Arc<JavaFileScope> {
    context.source_facts(file).map_or_else(
        || Arc::new(JavaFileScope::default()),
        |facts| facts.java_file_scope(),
    )
}

/// The supertype names a Java type declaration's head writes, by the two
/// readers upstream uses.
#[derive(Debug, Default)]
pub(crate) struct JavaHead {
    /// Upstream `javaSupertypesOf` (#2126): the six lines from the
    /// declaration joined, the `extends` / `implements` clause up to the
    /// first `{` after it, type arguments dropped, each dotted name by its
    /// last segment.
    supertypes: Vec<String>,
    /// The direct names of upstream `javaAncestorNames` (#2236): the lines up
    /// to the one that opens the body (at most seven), the text after the
    /// first `extends` / `implements` before the `{`, type arguments dropped,
    /// each name followed by a `,`, by `implements` or by the end.
    ancestors: Vec<String>,
}

impl JavaHead {
    pub(crate) fn read(facts: &SourceFacts, start_line: i64) -> Self {
        static CLAUSE: OnceLock<Regex> = OnceLock::new();
        static LIST: OnceLock<Regex> = OnceLock::new();
        static NAME: OnceLock<Regex> = OnceLock::new();
        let clause = CLAUSE.get_or_init(|| {
            Regex::new(r"(?-u:\b)(?:extends|implements)(?-u:\b)([^{]*)\{").expect("java clause")
        });
        let list = LIST.get_or_init(|| {
            Regex::new(r"(?-u:\b)(?:extends|implements)(?-u:\b)([^{]*)").expect("java list")
        });
        let name = NAME.get_or_init(|| {
            Regex::new(r"[A-Za-z_$][A-Za-z0-9_$]*(?:\.[A-Za-z_$][A-Za-z0-9_$]*)*")
                .expect("java head name")
        });
        let count = facts.line_count();
        let start = usize::try_from(start_line).unwrap_or(1).saturating_sub(1);

        let end = start.saturating_add(6).min(count);
        let head = if start < end {
            facts.join_lines(start, end, " ")
        } else {
            String::new()
        };
        let written = clause
            .captures(&head)
            .map(|caps| caps[1].to_string())
            .unwrap_or_default();
        let supertypes = name
            .find_iter(&without_type_arguments(&written))
            .filter_map(|m| m.as_str().rsplit('.').next().map(str::to_string))
            .filter(|simple| simple != "extends" && simple != "implements")
            .collect();

        let mut header = String::new();
        let mut at = start;
        while at < start.saturating_add(7).min(count) && !header.contains('{') {
            header.push_str(facts.line(at));
            header.push(' ');
            at += 1;
        }
        let before_body = header.split('{').next().unwrap_or_default();
        let listed = list
            .captures(before_body)
            .map(|caps| without_type_arguments(&caps[1]))
            .unwrap_or_default();
        let ancestors = listed_names(&listed)
            .into_iter()
            .filter(|simple| simple != "extends" && simple != "implements")
            .collect();
        Self {
            supertypes,
            ancestors,
        }
    }
}

/// `text` without its type arguments, two levels deep
/// (`/<[^<>]*(?:<[^<>]*>[^<>]*)*>/g`).
fn without_type_arguments(text: &str) -> String {
    static ARGS: OnceLock<Regex> = OnceLock::new();
    ARGS.get_or_init(|| Regex::new(r"<[^<>]*(?:<[^<>]*>[^<>]*)*>").expect("java type args"))
        .replace_all(text, "")
        .into_owned()
}

/// Each `([A-Za-z_]\w*)\s*(?=,|$|\bimplements\b|\s*$)` of a supertype list:
/// a name followed, after any whitespace, by a `,`, by `implements` or by the
/// end. Upstream's lookahead is checked by hand (the regex crate has none);
/// a word run whose follower fails fails from every start inside it, so a
/// run is judged once, from its first letter or `_`.
fn listed_names(list: &str) -> Vec<String> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = list.as_bytes();
    let mut names = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        if !is_word(bytes[at]) {
            at += 1;
            continue;
        }
        let run = at;
        let mut end = at;
        while end < bytes.len() && is_word(bytes[end]) {
            end += 1;
        }
        let Some(first) = bytes[run..end]
            .iter()
            .position(|b| b.is_ascii_alphabetic() || *b == b'_')
        else {
            at = end;
            continue;
        };
        let rest = &list[end..];
        let after = end + (rest.len() - rest.trim_start().len());
        let follower = &list[after..];
        let followed = follower.is_empty()
            || follower.starts_with(',')
            || follower
                .strip_prefix("implements")
                .is_some_and(|tail| tail.bytes().next().is_none_or(|b| !is_word(b)));
        if followed {
            names.push(list[run + first..end].to_string());
            at = after.max(end);
        } else {
            at = end;
        }
    }
    names
}

/// Key prefix of the Java type head rows (W4-JVM-01): one
/// `project_metadata` row per Java file, so that a sync can tell which
/// heads a change moved once the old text is gone.
pub const HEAD_ROW_KEY_PREFIX: &str = "java_type_heads:";

/// The `project_metadata` key of `file_path`'s head row.
pub fn head_row_key(file_path: &str) -> String {
    format!("{HEAD_ROW_KEY_PREFIX}{file_path}")
}

/// One Java type declaration's head, as resolution reads it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HeadEntry {
    pub name: String,
    pub qualified_name: String,
    /// What the scope walk of a bare call reads (upstream #2126).
    pub supertypes: Vec<String>,
    /// What a type name's ancestor walk reads (upstream #2236).
    pub ancestors: Vec<String>,
}

impl HeadEntry {
    /// Every name the head writes, by either reader.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.supertypes
            .iter()
            .chain(&self.ancestors)
            .map(String::as_str)
    }
}

/// A Java file's head row: each type declaration whose head names
/// anything, in the order of the declarations in the file (the order the
/// scope walk of a bare call reads same-named declarations in, which its
/// limit makes part of what it reaches), and the file's package and imports.
/// A declaration whose head names nothing contributes no name to any walk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadRow {
    pub entries: Vec<HeadEntry>,
    /// What the ancestor walk reads of the file to tell which types a name
    /// its heads write can mean (upstream #3188 `javaSupertypeDecls`).
    #[serde(default)]
    pub scope: HeadScope,
    /// The package resolution reads the file in ([`JavaFileScope`]), kept
    /// when the file declares a Java type and that package is not the one
    /// its package declaration gives the types' qualified names
    /// ([`declared_package`]): a text block line `package zz;` in a file of
    /// no package, or a package line resolution does not read (written with
    /// spaces, or with letters other than ASCII). The ancestor walks part
    /// the file's types among their namesakes by it ([`JavaAncestors`]),
    /// whether their heads name anything or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_package: Option<String>,
}

/// The package `nodes`' package declaration gives the qualified names of
/// the Java types they declare: their one Java namespace's, empty without
/// one, and `None` for more than one.
pub fn declared_package(nodes: &[Node]) -> Option<&str> {
    let mut namespaces = nodes
        .iter()
        .filter(|node| node.language == Language::Java && node.kind == NodeKind::Namespace)
        .map(|node| node.qualified_name.as_str());
    match (namespaces.next(), namespaces.next()) {
        (None, _) => Some(""),
        (Some(package), None) => Some(package),
        (Some(_), Some(_)) => None,
    }
}

/// A Java file's package and imports, sorted, as [`JavaFileScope`] reads
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HeadScope {
    pub package: String,
    pub single: Vec<String>,
    pub demand: Vec<String>,
}

impl HeadScope {
    /// The keys of the parts a head of a file of this scope sees a written
    /// name's types through, as the ancestor walks read the file's scope
    /// ([`JavaAncestors`]): its package, each single-type import and each
    /// on-demand import's owner.
    pub fn keys(&self) -> HashSet<String> {
        std::iter::once(format!("p:{}", self.package))
            .chain(self.single.iter().map(|single| format!("s:{single}")))
            .chain(self.demand.iter().map(|owner| format!("d:{owner}")))
            .collect()
    }

    fn of(scope: &JavaFileScope) -> Self {
        let sorted = |set: &HashSet<String>| {
            let mut names: Vec<String> = set.iter().cloned().collect();
            names.sort();
            names
        };
        Self {
            package: scope.package.clone(),
            single: sorted(&scope.single),
            demand: sorted(&scope.demand),
        }
    }
}

impl HeadRow {
    /// The row of a file whose text is `source` and whose nodes are
    /// `nodes`, read by the functions resolution reads heads with.
    pub fn of(source: &str, nodes: &[Node]) -> Self {
        let facts = SourceFacts::new(Arc::from(source));
        let mut declarations: Vec<&Node> = nodes
            .iter()
            .filter(|node| node.language == Language::Java && is_java_type_kind(node.kind))
            .collect();
        declarations.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let entries: Vec<HeadEntry> = declarations
            .into_iter()
            .filter_map(|node| {
                let head = JavaHead::read(&facts, node.start_line);
                (!head.supertypes.is_empty() || !head.ancestors.is_empty()).then(|| HeadEntry {
                    name: node.name.clone(),
                    qualified_name: node.qualified_name.clone(),
                    supertypes: head.supertypes,
                    ancestors: head.ancestors,
                })
            })
            .collect();
        // Only a file whose heads name something has its scope read.
        let scope = if entries.is_empty() {
            HeadScope::default()
        } else {
            HeadScope::of(&facts.java_file_scope())
        };
        // A package line is read only where `package` is written.
        let declares_type = nodes
            .iter()
            .any(|node| node.language == Language::Java && is_java_type_kind(node.kind));
        let read_package = declares_type
            .then(|| {
                if source.contains("package") {
                    facts.java_file_scope().package.clone()
                } else {
                    String::new()
                }
            })
            .filter(|read| declared_package(nodes) != Some(read.as_str()));
        Self {
            entries,
            scope,
            read_package,
        }
    }

    /// No entry and no read package: no row records it.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.read_package.is_none()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("java head row encodes")
    }

    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }
}

/// `declaration`'s [`JavaHead`], read once per resolution pass.
fn head_of(declaration: &Node, context: &dyn ResolutionContext) -> Arc<JavaHead> {
    context
        .source_facts(&declaration.file_path)
        .map_or_else(Arc::default, |facts| {
            facts.java_head(&declaration.id, |facts| {
                JavaHead::read(facts, declaration.start_line)
            })
        })
}

/// The names every Java type declaration called `type_name` extends or
/// implements (upstream `javaSupertypesOf`). The declarations are read in
/// path order, so the walk's limit cuts the same names on every index
/// (upstream reads them in index order; KEEP-RUST).
fn supertypes_of(type_name: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let mut declarations: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(type_name)
        .into_iter()
        .filter(|node| node.language == Language::Java && is_java_type_kind(node.kind))
        .collect();
    declarations.sort_by(|a, b| {
        (&a.file_path, a.start_line, a.start_column, &a.id).cmp(&(
            &b.file_path,
            b.start_line,
            b.start_column,
            &b.id,
        ))
    });
    declarations
        .iter()
        .flat_map(|declaration| head_of(declaration, context).supertypes.clone())
        .collect()
}

/// What a bare Java call can reach (upstream #2126 `isJavaMethodInScope`):
/// a method of a class around it, of one of that class's supertypes (an
/// anonymous class's being what it instantiates), or one its file imports
/// statically. halo's tests' Mockito `verify(…)` bound 1,038 calls to an
/// `EmailVerificationService.verify`.
pub(crate) struct JavaCallScope {
    file: Arc<JavaFileScope>,
    /// The types around the call and, breadth first, the names their
    /// declarations' heads extend or implement, at most
    /// [`SCOPE_TYPE_LIMIT`].
    types: HashSet<String>,
}

impl JavaCallScope {
    pub(crate) fn of(reference: &RefView, context: &dyn ResolutionContext) -> Self {
        let mut queue: VecDeque<String> = context
            .get_nodes_in_file_shared(&reference.file_path)
            .iter()
            .filter(|node| {
                is_java_type_kind(node.kind)
                    && node.start_line <= reference.line
                    && node.end_line >= reference.line
            })
            .map(|node| node.name.clone())
            .collect();
        let mut types = HashSet::new();
        while types.len() < SCOPE_TYPE_LIMIT {
            let Some(name) = queue.pop_front() else {
                break;
            };
            if types.contains(&name) {
                continue;
            }
            queue.extend(supertypes_of(&name, context));
            // An anonymous class derives from what it instantiates, as the
            // type-name rule reads it: gson's `new LinkedTreeMapIterator<…>()
            // { … nextNode() … }` calls its base's `nextNode`. Upstream reads
            // only the declaration's head, which names nothing (KEEP-RUST).
            if let Some(instantiated) = anonymous_supertype(&name, &name) {
                queue.push_back(instantiated.to_string());
            }
            types.insert(name);
        }
        Self {
            file: file_scope(&reference.file_path, context),
            types,
        }
    }

    /// Whether `method` is a method of a type in reach, or one the file
    /// imports statically. A method without an owner is always in reach.
    pub(crate) fn reaches(&self, method: &Node, reference: &RefView) -> bool {
        let Some((parent, _)) = method.qualified_name.rsplit_once("::") else {
            return true;
        };
        let owner = parent.rsplit("::").next().unwrap_or(parent);
        self.file.static_owners.contains(owner)
            || self
                .file
                .static_members
                .contains(&format!("{owner}.{}", reference.reference_name))
            || self.types.contains(owner)
    }
}

/// Whether `name` is a package a Java, Kotlin or Scala file of the project
/// declares (upstream `JVM_PACKAGES`).
fn is_project_jvm_package(name: &str, context: &dyn ResolutionContext) -> bool {
    context
        .get_nodes_by_qualified_name_shared(name)
        .iter()
        .any(|node| {
            node.kind == NodeKind::Namespace
                && matches!(
                    node.language,
                    Language::Java | Language::Kotlin | Language::Scala
                )
        })
}

/// Whether a Java or Kotlin reference's first segment is bound by a
/// single-type or static import from a package the project does not declare
/// (upstream #2195 `isJavaOutsideImport`, Kotlin since #2196): after `import
/// java.lang.reflect.Field;` the file's `Field` is the JDK's, and after
/// `import static org.junit.Assert.assertEquals;` its `assertEquals` is
/// JUnit's. An import of the project's own class, a nested one included, is
/// under a project package. A declaration the file makes itself comes first,
/// in its own namespace: a callable for a call, a type otherwise (#2196).
/// An `imports` reference is the import resolver's.
pub(crate) fn binds_an_outside_import(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if !matches!(reference.language, Language::Java | Language::Kotlin)
        || reference.reference_kind == EdgeKind::Imports
    {
        return false;
    }
    let head = reference
        .reference_name
        .split('.')
        .next()
        .unwrap_or_default();
    let mappings = context.get_import_mappings_shared(&reference.file_path, reference.language);
    let Some(binding) = mappings.iter().find(|mapping| mapping.local_name == head) else {
        return false;
    };
    // Exposed's `toLocalDateTime(value)` inside the column type that defines
    // it, beside `import kotlinx.datetime.toLocalDateTime`; but gson's `new
    // URI(…)` is `java.net.URI` beside `TypeAdapters`' field `URI`.
    let call = reference.reference_kind == EdgeKind::Calls && head == reference.reference_name;
    if context
        .get_nodes_in_file_shared(&reference.file_path)
        .iter()
        .any(|node| {
            node.name == head
                && if call {
                    matches!(node.kind, NodeKind::Method | NodeKind::Function)
                } else {
                    matches!(
                        node.kind,
                        NodeKind::Class
                            | NodeKind::Interface
                            | NodeKind::Enum
                            | NodeKind::Struct
                            | NodeKind::Trait
                            | NodeKind::TypeAlias
                    )
                }
        })
    {
        return false;
    }
    let parts: Vec<&str> = binding.source.split('.').collect();
    !(1..parts.len()).any(|end| is_project_jvm_package(&parts[..end].join("."), context))
}

/// The first node of `file` (by line) whose qualified name is
/// `qualified_name` and that `keep` accepts.
fn first_in_file(
    qualified_name: &str,
    file: &str,
    keep: impl Fn(&Node) -> bool,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    context
        .get_nodes_by_qualified_name_shared(qualified_name)
        .into_iter()
        .filter(|node| node.file_path == file && keep(node))
        .min_by_key(|node| node.start_line)
}

/// The node of `candidate`'s file named `owner_qualified` that owns it: the
/// one whose span, lines and columns, holds it, a Java type before any
/// other; with none, a Java type of that name, else the first by line. Which
/// same-named field, constant or method comes first does not decide whether
/// it is nested, nor does a same-named type that opens on its line after it
/// (`built { class L { } }, X; interface built { }`).
fn owner_in_file(
    owner_qualified: &str,
    candidate: &Node,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    let holds = |node: &Node| {
        (node.start_line, node.start_column) <= (candidate.start_line, candidate.start_column)
            && (candidate.end_line, candidate.end_column) <= (node.end_line, node.end_column)
    };
    context
        .get_nodes_by_qualified_name_shared(owner_qualified)
        .into_iter()
        .filter(|node| {
            node.file_path == candidate.file_path
                && !matches!(node.kind, NodeKind::Namespace | NodeKind::File)
        })
        .min_by(|a, b| {
            (!holds(a), !is_java_type_kind(a.kind), a.start_line, &a.id).cmp(&(
                !holds(b),
                !is_java_type_kind(b.kind),
                b.start_line,
                &b.id,
            ))
        })
}

/// The type an anonymous class instantiates: `NodeFilter` of
/// `<NodeFilter$anon@12>`, read from its name or the last segment of its
/// qualified name.
fn anonymous_supertype<'n>(name: &'n str, qualified_name: &'n str) -> Option<&'n str> {
    static AT_END: OnceLock<Regex> = OnceLock::new();
    static ANYWHERE: OnceLock<Regex> = OnceLock::new();
    let at_end = AT_END.get_or_init(|| {
        Regex::new(r"<([A-Za-z_$][A-Za-z0-9_$]*)\$anon@[0-9]+>$").expect("java anon name")
    });
    let anywhere = ANYWHERE.get_or_init(|| {
        Regex::new(r"<([A-Za-z_$][A-Za-z0-9_$]*)\$anon@[0-9]+>").expect("java anon segment")
    });
    at_end
        .captures(name)
        .and_then(|caps| caps.get(1))
        .or_else(|| {
            let last = qualified_name.rsplit("::").next().unwrap_or_default();
            anywhere.captures(last).and_then(|caps| caps.get(1))
        })
        .map(|found| found.as_str())
}

/// The Java types a supertype `name` in `from`'s head can mean (upstream
/// #3188 `javaSupertypeDecls`): those its file has in reach (its own, its
/// package's, imported singly, on demand or through an imported owner) when
/// it has any, else every type of the name. elasticsearch's
/// `InternalGeoGrid implements GeoGrid` is its package's interface, and so
/// inherits nothing from a record `GeoGrid` nested in another package. The
/// walks read the same answer from [`JavaAncestors`]' parts; this is the
/// reading they are checked against.
#[cfg(test)]
fn supertype_declarations(
    name: &str,
    from: &Node,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let all: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(name)
        .into_iter()
        .filter(|node| node.language == Language::Java && is_java_type_kind(node.kind))
        .collect();
    if all.len() < 2 {
        return all;
    }
    let here = file_scope(&from.file_path, context);
    let in_reach: Vec<Arc<Node>> = all
        .iter()
        .filter(|declaration| {
            if declaration.file_path == from.file_path {
                return true;
            }
            let package = file_scope(&declaration.file_path, context).package.clone();
            if package == here.package {
                return true;
            }
            let segments: Vec<&str> = declaration.qualified_name.split("::").collect();
            let path = if !package.is_empty() && segments.first() == Some(&package.as_str()) {
                &segments[1..]
            } else {
                &segments[..]
            };
            let dotted = |parts: &[&str]| {
                std::iter::once(package.as_str())
                    .chain(parts.iter().copied())
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(".")
            };
            let fqn = dotted(path);
            let owner = fqn.rsplit_once('.').map_or("", |(owner, _)| owner);
            here.single.contains(&fqn)
                || here.demand.contains(owner)
                || (path.len() > 1 && here.single.contains(&dotted(&path[..1])))
        })
        .cloned()
        .collect();
    if in_reach.is_empty() { all } else { in_reach }
}

/// Each key of the parts a Java type of qualified name `qualified_name`,
/// whose file is read in package `package`, is seen through among its
/// namesakes, built in `key` and handed to `each` in turn: its package
/// (`p:`), its dotted name (`s:`, a single-type import of it), its owner's
/// (`d:`, an on-demand import of the owner) and, nested, its top-level
/// type's (`s:`, a single-type import of that). The dotted names start with
/// the package and go on with the qualified name's segments after it (all of
/// them when the first is not the package), empty parts left out.
fn each_part_key(
    qualified_name: &str,
    package: &str,
    key: &mut String,
    each: &mut dyn FnMut(&str),
) {
    fn push_dotted<'a>(key: &mut String, package: &'a str, parts: impl Iterator<Item = &'a str>) {
        let mut first = true;
        for part in std::iter::once(package)
            .chain(parts)
            .filter(|part| !part.is_empty())
        {
            if !first {
                key.push('.');
            }
            key.push_str(part);
            first = false;
        }
    }
    let skip =
        usize::from(!package.is_empty() && qualified_name.split("::").next() == Some(package));
    let path = || qualified_name.split("::").skip(skip);
    key.clear();
    key.push_str("p:");
    key.push_str(package);
    each(key);
    key.clear();
    key.push_str("s:");
    push_dotted(key, package, path());
    each(key);
    let owner = key[2..].rfind('.').unwrap_or(0);
    key.truncate(2 + owner);
    key.replace_range(..2, "d:");
    each(key);
    if path().nth(1).is_some() {
        key.clear();
        key.push_str("s:");
        push_dotted(key, package, path().take(1));
        each(key);
    }
}

/// The keys of the parts a Java type of qualified name `qualified_name`,
/// whose file is read in package `package`, is seen through among its
/// namesakes ([`each_part_key`]).
fn part_keys(qualified_name: &str, package: &str) -> Vec<String> {
    let mut keys = Vec::with_capacity(4);
    each_part_key(qualified_name, package, &mut String::new(), &mut |key| {
        keys.push(key.to_string());
    });
    keys
}

/// A file's scope keys ([`HeadScope::keys`]), or those of them that can
/// be a name's part keys, as [`JavaNamesakes::meaning`] looks them up.
pub trait ScopeKeys {
    /// How many keys there are.
    fn key_count(&self) -> usize;
    /// Each key, once.
    fn each_key(&self) -> impl Iterator<Item = &str>;
    /// Whether `key` is one of them.
    fn has_key(&self, key: &str) -> bool;
}

impl ScopeKeys for HashSet<String> {
    fn key_count(&self) -> usize {
        self.len()
    }

    fn each_key(&self) -> impl Iterator<Item = &str> {
        self.iter().map(String::as_str)
    }

    fn has_key(&self, key: &str) -> bool {
        self.contains(key)
    }
}

/// The Java types of one simple name, each by qualified name and the
/// package its file is read in, parted as the ancestor walks part them
/// ([`JavaAncestors`]): what a sync reads to tell whether a change of the
/// name's types moves what a head writing the name means.
#[derive(Debug, Default)]
pub struct JavaNamesakes {
    all: BTreeSet<String>,
    parts: HashMap<String, BTreeSet<String>>,
}

impl JavaNamesakes {
    /// The namesakes `types`, each `(qualified name, read package)`, one
    /// for each declaration.
    pub fn new<'t>(types: impl IntoIterator<Item = (&'t str, &'t str)>) -> Self {
        let types: Vec<(&str, &str)> = types.into_iter().collect();
        let mut namesakes = Self {
            all: types
                .iter()
                .map(|(qualified, _)| (*qualified).to_string())
                .collect(),
            parts: HashMap::new(),
        };
        if types.len() < 2 {
            return namesakes;
        }
        for (qualified, package) in types {
            for key in part_keys(qualified, package) {
                namesakes
                    .parts
                    .entry(key)
                    .or_default()
                    .insert(qualified.to_string());
            }
        }
        namesakes
    }

    /// Every type of the name, by qualified name.
    pub fn all(&self) -> impl Iterator<Item = &str> {
        self.all.iter().map(String::as_str)
    }

    /// The keys of the name's parts: none when it has fewer than two
    /// types. A scope key that is none of them adds nothing to a meaning.
    pub fn part_keys(&self) -> impl Iterator<Item = &str> {
        self.parts.keys().map(String::as_str)
    }

    /// The qualified names the name means written in a head of a file whose
    /// scope has the keys `keys` ([`HeadScope::keys`]): the types of the
    /// parts those keys see, or all of them when they see none or the name
    /// has fewer than two types. The fewer of the keys and the name's part
    /// keys are looked up in the other.
    pub fn meaning(&self, keys: &impl ScopeKeys) -> BTreeSet<&str> {
        let mut meant: BTreeSet<&str> = BTreeSet::new();
        if keys.key_count() <= self.parts.len() {
            for key in keys.each_key() {
                if let Some(part) = self.parts.get(key) {
                    meant.extend(part.iter().map(String::as_str));
                }
            }
        } else {
            for (key, part) in &self.parts {
                if keys.has_key(key) {
                    meant.extend(part.iter().map(String::as_str));
                }
            }
        }
        if meant.is_empty() {
            meant.extend(self.all());
        }
        meant
    }
}

/// The types the names written in the heads of the Java types of qualified
/// name `qualified_name` mean: for each name each declaration's head writes
/// (upstream #2236 `javaAncestorNames`' reader), the types its declaring
/// head's file has in reach ([`supertype_declarations`]).
#[cfg(test)]
fn java_supertypes(qualified_name: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let mut types = Vec::new();
    for declaration in context.get_nodes_by_qualified_name_shared(qualified_name) {
        if declaration.language != Language::Java || !is_java_type_kind(declaration.kind) {
            continue;
        }
        for base in head_of(&declaration, context).ancestors.iter() {
            for supertype in supertype_declarations(base, &declaration, context) {
                types.push(supertype.qualified_name.clone());
            }
        }
    }
    types
}

/// What the Java ancestor walks read: every Java type declaration's head
/// ([`head_of`]), read in its file; and for a written name its types as a
/// file sees them (upstream #3188 `javaSupertypeDecls`): with fewer than
/// two, all of them; else those of its own package (its own file's are of
/// it), those a single-type import names (the type or its top-level owner)
/// and those an on-demand import reaches (their owner), each a part a file's
/// keys ([`AncestorSource::read_scope`]) pick, or all of them when it picks
/// none.
struct JavaAncestors<'c>(&'c dyn ResolutionContext);

impl AncestorSource for JavaAncestors<'_> {
    fn read_heads(&self) -> Vec<TypeHead> {
        let mut heads = Vec::new();
        for kind in NodeKind::ALL
            .iter()
            .copied()
            .filter(|kind| is_java_type_kind(*kind))
        {
            for declaration in self
                .0
                .get_nodes_by_kind_in_languages_shared(kind, &[Language::Java])
            {
                heads.push(TypeHead {
                    qualified_name: declaration.qualified_name.clone(),
                    name: declaration.name.clone(),
                    scope: declaration.file_path.clone(),
                    writes: head_of(&declaration, self.0).ancestors.clone(),
                });
            }
        }
        heads
    }

    fn read_namesakes(&self, name: &str) -> Namesakes {
        let declarations: Vec<Arc<Node>> = self
            .0
            .get_nodes_by_name_shared(name)
            .into_iter()
            .filter(|node| node.language == Language::Java && is_java_type_kind(node.kind))
            .collect();
        let mut namesakes = Namesakes {
            all: declarations
                .iter()
                .map(|declaration| declaration.qualified_name.clone())
                .collect(),
            parts: HashMap::new(),
        };
        if declarations.len() < 2 {
            return namesakes;
        }
        for declaration in &declarations {
            let package = file_scope(&declaration.file_path, self.0).package.clone();
            for key in part_keys(&declaration.qualified_name, &package) {
                namesakes
                    .parts
                    .entry(key)
                    .or_default()
                    .push(declaration.qualified_name.clone());
            }
        }
        namesakes
    }

    fn read_scope(&self, scope: &str, each: &mut dyn FnMut(&str)) {
        let here = file_scope(scope, self.0);
        let mut key = format!("p:{}", here.package);
        each(&key);
        for (prefix, names) in [("s:", &here.single), ("d:", &here.demand)] {
            for name in names {
                key.clear();
                key.push_str(prefix);
                key.push_str(name);
                each(&key);
            }
        }
    }

    fn read_part_keys(&self, scope: &str, types: &[&str], each: &mut dyn FnMut(&str)) {
        let here = file_scope(scope, self.0);
        let mut key = String::new();
        for qualified in types {
            each_part_key(qualified, &here.package, &mut key, each);
        }
    }
}

/// Whether the Java types of qualified name `qualified_name` extend or
/// implement one written `name`, all the way up (upstream #3188
/// `javaAncestorNames`), each supertype name meaning the types its declaring
/// head's file has in reach ([`supertype_declarations`]): one walk up
/// ([`crate::name_matcher::ancestors_include`]) on the name matcher's tables.
#[cfg(test)]
fn java_ancestors_include(
    qualified_name: &str,
    name: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let tables = context.name_matcher_tables();
    crate::name_matcher::ancestors_include(
        tables.java_ancestors(),
        &JavaAncestors(context),
        qualified_name,
        name,
    )
}

/// How the reference's own line writes its name.
#[derive(Debug, Default)]
struct Written {
    /// `outer.new Inner()`.
    through_new: bool,
    /// Each qualifier written before the name, `RequestFactory` of
    /// `RequestFactory.Builder`, a type annotation allowed between them
    /// (jsoup's `Range.@Nullable Spans`).
    qualifiers: Vec<String>,
    /// What is written right before this very reference, when its column
    /// is on the name: `java.io` of `java.io.Reader` (upstream #3188).
    before: Option<String>,
}

/// A bare Java name's reference site, read once for every candidate it is
/// judged against (upstream #2236 `isJavaTypeVisible`).
pub(crate) struct JavaTypeSite<'r> {
    reference: &'r RefView,
    judged: bool,
    here: OnceCell<Arc<JavaFileScope>>,
    line: OnceCell<String>,
    written: OnceCell<Written>,
    /// `(qualified name, name)` of each Java type around the reference.
    enclosing: OnceCell<Vec<(String, String)>>,
    /// The qualified name of each Java type around the reference, with
    /// what it instantiates when it is an anonymous class.
    around: OnceCell<Vec<(String, Option<String>)>>,
    /// The pass's name matcher tables, read once for the site.
    tables: OnceCell<Arc<NameMatcherTables>>,
    /// The walk up from the types around the reference, begun on the first
    /// written name asked ([`Self::derives_from`]).
    walk: RefCell<Option<AncestorWalk>>,
}

impl<'r> JavaTypeSite<'r> {
    pub(crate) fn new(reference: &'r RefView) -> Self {
        Self {
            reference,
            judged: reference.language == Language::Java
                && is_java_identifier(&reference.reference_name),
            here: OnceCell::new(),
            line: OnceCell::new(),
            written: OnceCell::new(),
            enclosing: OnceCell::new(),
            around: OnceCell::new(),
            tables: OnceCell::new(),
            walk: RefCell::new(None),
        }
    }

    /// Whether the bare name can mean `candidate`. A top-level type is in
    /// reach from its own package and through a single-type or on-demand
    /// import; a nested type from inside its owner (or a type deriving from
    /// it), through an import of it or of its owner's members, or written
    /// through its owner. A constructor is in reach where its type is, and an
    /// enum constant inside its enum, in a `case` label, through a static
    /// import or written through its enum. Anything else, and any name in
    /// another language, is not judged here.
    pub(crate) fn visible(&self, candidate: &Node, context: &dyn ResolutionContext) -> bool {
        if !self.judged || candidate.language != Language::Java {
            return true;
        }
        match candidate.kind {
            NodeKind::Method => self.constructor_visible(candidate, context),
            NodeKind::EnumMember => self.enum_constant_visible(candidate, context),
            kind if is_java_type_kind(kind) => self.type_visible(candidate, context),
            _ => true,
        }
    }

    /// lombok's `@Builder` and okhttp's `new OkHttpClient.Builder()` are no
    /// project `Builder`'s constructor. A call is judged as a method.
    fn constructor_visible(&self, candidate: &Node, context: &dyn ResolutionContext) -> bool {
        let segments: Vec<&str> = candidate.qualified_name.split("::").collect();
        if segments.len() < 2
            || segments[segments.len() - 2] != candidate.name
            || self.reference.reference_kind == EdgeKind::Calls
        {
            return true;
        }
        let owner_qualified = segments[..segments.len() - 1].join("::");
        first_in_file(
            &owner_qualified,
            &candidate.file_path,
            |node| is_java_type_kind(node.kind),
            context,
        )
        .is_none_or(|owner| self.visible(&owner, context))
    }

    /// Never `java.lang.Character`'s `Character.MIN_SUPPLEMENTARY_CODE_POINT`
    /// for jsoup's `TokenType.Character`.
    fn enum_constant_visible(&self, candidate: &Node, context: &dyn ResolutionContext) -> bool {
        if candidate.file_path == self.reference.file_path {
            return true;
        }
        let segments: Vec<&str> = candidate.qualified_name.split("::").collect();
        let enum_name = segments
            .len()
            .checked_sub(2)
            .map_or("", |index| segments[index]);
        let line = self.line(context);
        let name = regex::escape(&self.reference.reference_name);
        let in_case = Regex::new(&format!(
            r"(?-u:\b)case(?-u:\b)[^:;]*(?-u:\b){name}(?-u:\b)"
        ))
        .is_ok_and(|label| label.is_match(line));
        let through_enum = Regex::new(&format!(
            r"(?-u:\b){}\s*\.\s*{name}(?-u:\b)",
            regex::escape(enum_name)
        ))
        .is_ok_and(|written| written.is_match(line));
        if in_case || through_enum {
            return true;
        }
        let package = file_scope(&candidate.file_path, context);
        let enum_path = std::iter::once(package.package.as_str())
            .chain(
                segments
                    .get(1..segments.len().saturating_sub(1))
                    .unwrap_or_default()
                    .iter()
                    .copied(),
            )
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".");
        let here = self.here(context);
        here.single
            .contains(&format!("{enum_path}.{}", self.reference.reference_name))
            || here.demand.contains(&enum_path)
    }

    /// halo's `Context`, retrofit's `Builder`, jsoup's `Attribute` (meant:
    /// `Evaluator.Attribute`) reached a same-named type nothing imported.
    fn type_visible(&self, candidate: &Node, context: &dyn ResolutionContext) -> bool {
        let segments: Vec<&str> = candidate.qualified_name.split("::").collect();
        let candidate_scope = file_scope(&candidate.file_path, context);
        let package = candidate_scope.package.as_str();
        // The qualified name leads with the package when there is one.
        let type_path = if !package.is_empty() && segments.first() == Some(&package) {
            &segments[1..]
        } else {
            &segments[..]
        };
        let path = std::iter::once(package)
            .chain(type_path.iter().copied())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(".");
        let written = self.written(context);
        if written.through_new {
            return true;
        }
        // Nested only inside a type the file declares; a class local to a
        // method is the lexical rule's to judge. A same-named constant,
        // field or method declared before the owning type leaves the type
        // nested.
        let owner_qualified = segments[..segments.len().saturating_sub(1)].join("::");
        let owner = (segments.len() > 1)
            .then(|| owner_in_file(&owner_qualified, candidate, context))
            .flatten();
        if owner
            .as_ref()
            .is_some_and(|owner| !is_java_type_kind(owner.kind))
        {
            return true;
        }
        let owner_name = owner.as_ref().map_or("", |owner| owner.name.as_str());
        let nested = owner.is_some();
        let owner_suffix = format!(".{owner_name}");
        if written.qualifiers.iter().any(|qualifier| {
            if nested {
                qualifier == owner_name || qualifier.ends_with(&owner_suffix)
            } else {
                qualifier == package
            }
        }) {
            return true;
        }
        // Through a package it is that package's: `java.io.Reader` is no
        // `Writeable.Reader` the class inherits. And through a type that
        // declares one of the name it is that one: `Bucket.Reader`
        // (upstream #3188).
        if let Some(before) = written.before.as_deref() {
            if before.starts_with(|c: char| c.is_ascii_lowercase() || c == '_' || c == '$') {
                return false;
            }
            if nested && nested_in_qualifier(&self.reference.reference_name, before, context) {
                return false;
            }
        }
        let here = self.here(context);
        if !nested {
            if candidate.file_path == self.reference.file_path || package == here.package {
                return true;
            }
            return here.single.contains(&path) || here.demand.contains(package);
        }
        // Nested: inside its owner, a subtype of it, or imported.
        let owner_prefix = format!("{owner_qualified}::");
        if self.enclosing(context).iter().any(|(qualified, _)| {
            *qualified == owner_qualified || qualified.starts_with(&owner_prefix)
        }) {
            return true;
        }
        if self.derives_from(owner_name, context) {
            return true;
        }
        let owner_path = path.rsplit_once('.').map_or("", |(owner, _)| owner);
        here.single.contains(&path) || here.demand.contains(owner_path)
    }

    fn here(&self, context: &dyn ResolutionContext) -> &JavaFileScope {
        self.here
            .get_or_init(|| file_scope(&self.reference.file_path, context))
    }

    /// The reference's own line, or empty.
    fn line(&self, context: &dyn ResolutionContext) -> &str {
        self.line.get_or_init(|| {
            context
                .source_facts(&self.reference.file_path)
                .and_then(|facts| {
                    usize::try_from(self.reference.line)
                        .ok()
                        .and_then(|line| line.checked_sub(1))
                        .filter(|index| *index < facts.line_count())
                        .map(|index| facts.line(index).to_string())
                })
                .unwrap_or_default()
        })
    }

    fn written(&self, context: &dyn ResolutionContext) -> &Written {
        self.written.get_or_init(|| {
            let line = self.line(context);
            // Both shapes write a `.` before the name.
            if !line.contains('.') {
                return Written::default();
            }
            // And both write the name; the references of a file name the
            // same few, so the shapes compile once a pass.
            if !line.contains(self.reference.reference_name.as_str()) {
                return Written::default();
            }
            let name = regex::escape(&self.reference.reference_name);
            let through_new = context
                .compiled_regex(&format!(r"\.\s*new\s+{name}(?-u:\b)"))
                .is_some_and(|shape| shape.is_match(line));
            let qualifiers = context
                .compiled_regex(&format!(
                    r"([A-Za-z_$][A-Za-z0-9_$.]*)\s*\.\s*(?:@[A-Za-z0-9_.]+(?:\([^)]*\))?\s+)*{name}(?-u:\b)"
                ))
            .map(|shape| {
                shape
                    .captures_iter(line)
                    .map(|caps| caps[1].to_string())
                    .collect()
            })
            .unwrap_or_default();
            let before = qualifier_before(line, &self.reference.reference_name, self.reference.column);
            Written {
                through_new,
                qualifiers,
                before,
            }
        })
    }

    fn enclosing(&self, context: &dyn ResolutionContext) -> &[(String, String)] {
        self.enclosing.get_or_init(|| {
            context
                .get_nodes_in_file_shared(&self.reference.file_path)
                .iter()
                .filter(|node| {
                    is_java_type_kind(node.kind)
                        && node.start_line <= self.reference.line
                        && node.end_line >= self.reference.line
                })
                .map(|node| (node.qualified_name.clone(), node.name.clone()))
                .collect()
        })
    }

    fn around(&self, context: &dyn ResolutionContext) -> &[(String, Option<String>)] {
        self.around.get_or_init(|| {
            self.enclosing(context)
                .iter()
                .map(|(qualified, simple)| {
                    (
                        qualified.clone(),
                        anonymous_supertype(simple, qualified).map(str::to_string),
                    )
                })
                .collect()
        })
    }

    /// Whether a type around the reference extends or implements one
    /// written `name`, all the way up (upstream #3188 `javaAncestorNames`).
    /// An anonymous class (`new NodeFilter() { … }`, named
    /// `<NodeFilter$anon@N>`) derives from what it instantiates and its
    /// ancestors. A name no type head writes is no type's ancestor, so only
    /// an anonymous class instantiating it derives from it; for any other the
    /// site walks up from the types around it, only as far as the name, and
    /// goes on from there for the next ([`AncestorWalk::reaches`]).
    fn derives_from(&self, name: &str, context: &dyn ResolutionContext) -> bool {
        let tables = self.tables.get_or_init(|| context.name_matcher_tables());
        let memo = tables.java_ancestors();
        let source = JavaAncestors(context);
        let around = self.around(context);
        if !memo.is_written(&source, name) {
            return around
                .iter()
                .any(|(_, instantiated)| instantiated.as_deref() == Some(name));
        }
        let mut walk = self.walk.borrow_mut();
        let walk = walk.get_or_insert_with(|| {
            let mut starts: Vec<String> = Vec::new();
            for (qualified, instantiated) in around {
                let Some(instantiated) = instantiated else {
                    starts.push(qualified.clone());
                    continue;
                };
                starts.extend(
                    context
                        .get_nodes_by_name_shared(instantiated)
                        .iter()
                        .filter(|declaration| {
                            declaration.language == Language::Java
                                && is_java_type_kind(declaration.kind)
                        })
                        .map(|declaration| declaration.qualified_name.clone()),
                );
            }
            memo.walk(
                &source,
                starts.iter().map(String::as_str),
                around
                    .iter()
                    .filter_map(|(_, instantiated)| instantiated.as_deref()),
            )
        });
        walk.reaches(memo, &source, name)
    }
}

/// Whether a bare Java name at `reference` can mean `candidate` (upstream
/// #2236 `isJavaTypeVisible`); [`JavaTypeSite::visible`] for one candidate.
pub(crate) fn is_java_type_visible(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    JavaTypeSite::new(reference).visible(candidate, context)
}

/// What is written right before the reference at byte `column` of `line`,
/// when the name starts there: the dotted qualifier ending in `.`, a type
/// annotation allowed between (upstream #3188 `JAVA_QUALIFIER_BEFORE`),
/// read from the 240 characters before it.
fn qualifier_before(line: &str, name: &str, column: i64) -> Option<String> {
    static BEFORE: OnceLock<Regex> = OnceLock::new();
    let at = usize::try_from(column).ok()?;
    if !line.is_char_boundary(at) || !line[at..].starts_with(name) {
        return None;
    }
    let start = line[..at]
        .char_indices()
        .rev()
        .nth(239)
        .map_or(0, |(index, _)| index);
    let before = BEFORE.get_or_init(|| {
        Regex::new(r"([A-Za-z_$][A-Za-z0-9_$.]*)\s*\.\s*(?:@[A-Za-z0-9_.]+(?:\([^)]*\))?\s+)*$")
            .expect("java qualifier before")
    });
    before
        .captures(&line[start..at])
        .map(|caps| caps[1].to_string())
}

/// Whether a Java type named `name` is nested in the type `qualifier` ends
/// in (upstream #3188 `javaNestedInQualifier`).
fn nested_in_qualifier(name: &str, qualifier: &str, context: &dyn ResolutionContext) -> bool {
    let owner = qualifier.rsplit('.').next().unwrap_or(qualifier);
    context.get_nodes_by_name_shared(name).iter().any(|node| {
        if node.language != Language::Java || !is_java_type_kind(node.kind) {
            return false;
        }
        let segments: Vec<&str> = node.qualified_name.split("::").collect();
        segments.len() > 1 && segments[segments.len() - 2] == owner
    })
}

/// Of the members a Java `Type::method` could name, those of a `Type` the
/// file can see, as a bare type name is (upstream #3188
/// `javaMembersOfVisibleType`): elasticsearch's `Template::lifecycle` under
/// `import …metadata.Template` is that class's method, not the accessor of
/// a record `Template` nested elsewhere.
pub(crate) fn members_of_visible_type(
    members: Vec<Arc<Node>>,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    let Some((type_name, _)) = reference.reference_name.rsplit_once("::") else {
        return members;
    };
    let type_reference = RefView {
        reference_name: type_name.to_string(),
        ..reference.clone()
    };
    let site = JavaTypeSite::new(&type_reference);
    members
        .into_iter()
        .filter(|member| {
            let Some((owner, _)) = member.qualified_name.rsplit_once("::") else {
                return true;
            };
            first_in_file(
                owner,
                &member.file_path,
                |node| is_java_type_kind(node.kind),
                context,
            )
            .is_none_or(|owner| site.visible(&owner, context))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listed_names_follow_upstream_lookahead() {
        assert_eq!(
            listed_names(" Base implements Foo, Bar "),
            ["Base", "Foo", "Bar"]
        );
        assert_eq!(listed_names(" a.b.Base "), ["Base"]);
        // A name followed by anything else is no supertype.
        assert_eq!(listed_names(" B permits C, D "), ["C", "D"]);
        assert_eq!(listed_names(" Foo$Bar "), ["Bar"]);
        assert_eq!(listed_names(" 9ab "), ["ab"]);
        assert!(listed_names(" Comparable> ").is_empty());
        assert_eq!(listed_names(" X implementsY"), ["implementsY"]);
    }

    /// The keys a type is seen through, written into one buffer, are the
    /// package, the dotted name, the owner and, nested, the top-level type
    /// a file can name it by, as joined parts: whether the qualified name
    /// starts with the package or not, in the default package and with
    /// empty segments.
    #[test]
    fn a_types_part_keys_are_its_package_dotted_name_owner_and_top_level_type() {
        fn joined(qualified_name: &str, package: &str) -> BTreeSet<String> {
            let segments: Vec<&str> = qualified_name.split("::").collect();
            let path = if !package.is_empty() && segments.first() == Some(&package) {
                &segments[1..]
            } else {
                &segments[..]
            };
            let dotted = |parts: &[&str]| {
                std::iter::once(package)
                    .chain(parts.iter().copied())
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(".")
            };
            let fqn = dotted(path);
            let owner = fqn.rsplit_once('.').map_or("", |(owner, _)| owner);
            let mut keys = BTreeSet::from([
                format!("p:{package}"),
                format!("s:{fqn}"),
                format!("d:{owner}"),
            ]);
            if path.len() > 1 {
                keys.insert(format!("s:{}", dotted(&path[..1])));
            }
            keys
        }
        for (qualified, package) in [
            ("a.b::C", "a.b"),
            ("a::B::", "a"),
            ("a.b::Outer::Inner", "a.b"),
            ("a.b::Outer::Mid::Inner", "a.b"),
            ("C", ""),
            ("Outer::Inner", ""),
            ("a.b::C", ""),
            ("a.b::C", "x.y"),
            ("x.y::Outer::C", "a"),
            ("a::<Runnable$anon@4>", "a"),
            ("::C", "a"),
            ("a::", "a"),
            ("", ""),
            ("", "a"),
        ] {
            let keys: BTreeSet<String> = part_keys(qualified, package).into_iter().collect();
            assert_eq!(
                keys,
                joined(qualified, package),
                "{qualified} in {package:?}"
            );
        }
    }

    #[test]
    fn type_arguments_go_two_levels_deep() {
        assert_eq!(without_type_arguments("Map<K, List<V>> x"), "Map x");
        assert_eq!(without_type_arguments("A<B<C<D>>>"), "A<B>");
    }

    #[test]
    fn file_scope_reads_package_imports_and_static_imports() {
        let scope = JavaFileScope::read(
            "// package nope;\npackage app.web;\n\nimport java.util.List;\nimport static org.junit.Assert.*;\nimport static org.mockito.Mockito.verify;\nimport app.model.*;\n/* import gone.Thing; */\n",
        );
        assert_eq!(scope.package, "app.web");
        assert!(scope.single.contains("java.util.List"));
        assert!(scope.single.contains("org.mockito.Mockito.verify"));
        assert!(scope.demand.contains("org.junit.Assert"));
        assert!(scope.demand.contains("app.model"));
        assert!(!scope.single.contains("gone.Thing"));
        assert!(scope.static_owners.contains("Assert"));
        assert!(scope.static_members.contains("Mockito.verify"));
    }

    #[test]
    fn heads_are_read_by_both_readers() {
        let facts = SourceFacts::new(Arc::from(
            "public class Child<T extends Number>\n    extends Base<Map<String, T>>\n    implements a.b.Runner, Closeable {\n}\n",
        ));
        let head = JavaHead::read(&facts, 1);
        // `javaSupertypesOf` reads the first clause: `extends Number>` here.
        assert_eq!(head.supertypes, ["Number", "Base", "Runner", "Closeable"]);
        assert_eq!(head.ancestors, ["Base", "Runner", "Closeable"]);
        let plain = SourceFacts::new(Arc::from("class Alone {\n}\n"));
        let head = JavaHead::read(&plain, 1);
        assert!(head.supertypes.is_empty() && head.ancestors.is_empty());
    }

    #[test]
    fn anonymous_classes_name_what_they_instantiate() {
        assert_eq!(
            anonymous_supertype("<NodeFilter$anon@5>", "a::B::f::<NodeFilter$anon@5>"),
            Some("NodeFilter")
        );
        assert_eq!(anonymous_supertype("Plain", "a::Plain"), None);
    }

    #[test]
    fn the_qualifier_right_before_a_reference_is_read_at_its_column() {
        let line = "    java.io.Reader throughPackage() { return null; }";
        assert_eq!(
            qualifier_before(line, "Reader", 12).as_deref(),
            Some("java.io")
        );
        assert_eq!(qualifier_before(line, "Reader", 11), None);
        let line = "    Range.@Nullable Spans spans;";
        assert_eq!(
            qualifier_before(line, "Spans", 20).as_deref(),
            Some("Range")
        );
        let line = "        return new Scanner() {";
        assert_eq!(qualifier_before(line, "Scanner", 19), None);
        // A byte column past a wide character.
        let line = "    /* \u{1F600} */ a.B c;";
        assert_eq!(qualifier_before(line, "B", 17).as_deref(), Some("a"));
        assert_eq!(qualifier_before(line, "B", 8), None);
    }

    /// Index `text` as the one Java file `path` of a fresh project.
    fn indexed_java(
        tag: &str,
        path: &str,
        text: &str,
    ) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cg-java-scope-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, text).expect("write");
        let mut store = codegraph_store::Store::open(&root.join("index.db")).expect("open store");
        let result = codegraph_extract::extract_file(&root, path).expect("extract");
        store
            .upsert_file(&codegraph_core::types::FileRecord {
                path: path.to_string(),
                content_hash: "fixture".to_string(),
                language: Language::Java,
                size: 0,
                modified_at: 0,
                indexed_at: 0,
                node_count: result.nodes.len() as i64,
                errors: result.errors,
                generated: false,
            })
            .expect("upsert file");
        store.upsert_nodes(&result.nodes).expect("upsert nodes");
        (root, store)
    }

    /// The ancestor walk goes to the top, so each type of a deep chain has
    /// every type above it as an ancestor, and none has a name nothing
    /// writes. Asked from the top down, the pass reads each written name's
    /// types once and each (file, written name) meaning once, so what it
    /// holds grows with the chain's depth, not with its square; each walk
    /// steps over the types from its start to the top once each.
    #[test]
    fn a_deep_chain_keeps_one_memo_entry_per_type_and_name() {
        const DEPTH: usize = 1000;
        let mut text = String::from("package o;\n\n");
        for level in 0..DEPTH {
            text.push_str(&format!("class L{level} extends L{} {{}}\n", level + 1));
        }
        text.push_str(&format!("class L{DEPTH} {{}}\n"));
        let (root, store) = indexed_java("deep-chain", "src/o/All.java", &text);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let top = format!("L{DEPTH}");
        for level in (0..=DEPTH).rev() {
            let qualified = format!("o::L{level}");
            assert_eq!(
                java_ancestors_include(&qualified, &top, &context),
                level < DEPTH,
                "L{level} derives from the top"
            );
            assert!(!java_ancestors_include(&qualified, "Nowhere", &context));
        }
        let memo = context.name_matcher_tables();
        let (names, meanings) = memo.java_ancestors().entries();
        let steps = memo.java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        assert!(names <= DEPTH + 1, "{names} written names' types read");
        assert!(meanings <= DEPTH + 1, "{meanings} meanings read");
        let walked: usize = (0..=DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "{steps} steps for the {walked} types the walks start from and go up to"
        );
    }

    /// A chain of `depth` classes in one file, `L{level} extends
    /// L{level + 1}` each with a `Reader` reference on its line, the top
    /// class nesting `interface Reader`, then `decoys` unrelated classes
    /// `Z{decoy}`, each nesting a `Reader` of its own.
    fn deep_chain(depth: usize, decoys: usize) -> String {
        let mut text = String::from("package o;\n\n");
        for level in 0..depth {
            text.push_str(&format!(
                "class L{level} extends L{} {{ Reader r() {{ return null; }} }}\n",
                level + 1
            ));
        }
        text.push_str(&format!(
            "class L{depth} {{ public interface Reader {{}} }}\n"
        ));
        for decoy in 0..decoys {
            text.push_str(&format!(
                "class Z{decoy} {{ public interface Reader {{}} }}\n"
            ));
        }
        text
    }

    /// The `Reader` reference on the line of `L{level}` in [`deep_chain`].
    fn reader_in(level: usize, text: &str) -> RefView {
        let line = text.lines().nth(level + 2).expect("the class's line");
        RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: i64::try_from(level + 3).expect("line"),
            column: i64::try_from(line.find("Reader").expect("the reference")).expect("column"),
            file_path: "src/o/All.java".to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    /// Asked from the bottom of a deep chain up, whether each class sees
    /// the `Reader` its top ancestor nests reads the context a few times for
    /// each type of the chain, not for each step of every walk: each type's
    /// head and written name are read once for the pass. Each class's walk
    /// steps over the types from it to the top once each, two steps a type
    /// (the type and its supertype).
    #[test]
    fn a_name_asked_up_a_deep_chain_reads_each_type_once() {
        const DEPTH: usize = 2000;
        const READS_PER_TYPE: usize = 32;
        let text = deep_chain(DEPTH, 0);
        let (root, store) = indexed_java("deep-chain-up", "src/o/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("o::L{DEPTH}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let context = crate::counted_context::CountedContext::new(&store_context);
        let bound = READS_PER_TYPE * (DEPTH + 1);
        let mut stopped = None;
        for level in 0..DEPTH {
            let visible = is_java_type_visible(&reader, &reader_in(level, &text), &context);
            if !visible || context.reads() > bound {
                stopped = Some((level, visible, context.reads()));
                break;
            }
        }
        let steps = context.name_matcher_tables().java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, visible, reads)) = stopped {
            assert!(visible, "L{level} does not see its top ancestor's Reader");
            panic!(
                "asking L0 up to L{level} read the context {reads} times, over {bound} for a chain of {} types",
                DEPTH + 1
            );
        }
        let walked: usize = (0..DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "the walks took {steps} steps, over {} for the {walked} types they go up to",
            2 * walked
        );
    }

    /// Asked from the bottom of a deep chain up whether each class sees the
    /// `Reader` of an unrelated class (a different one for each, so no
    /// answer settles another), each type's declarations and head are looked
    /// up once for the pass, and since no head writes an unrelated class's
    /// name, no class walks up at all.
    #[test]
    fn names_asked_up_a_deep_chain_look_each_type_up_once() {
        const DEPTH: usize = 2000;
        const LOOKUPS_PER_TYPE: usize = 32;
        let text = deep_chain(DEPTH, DEPTH);
        let (root, store) = indexed_java("deep-chain-decoys", "src/o/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let decoys: Vec<Node> = (0..DEPTH)
            .map(|decoy| {
                store_context
                    .get_nodes_by_qualified_name(&format!("o::Z{decoy}::Reader"))
                    .pop()
                    .expect("the decoy's Reader")
            })
            .collect();
        let context = crate::counted_context::CountedContext::new(&store_context);
        let bound = LOOKUPS_PER_TYPE * (DEPTH + 1);
        let mut stopped = None;
        for (level, decoy) in decoys.iter().enumerate() {
            let visible = is_java_type_visible(decoy, &reader_in(level, &text), &context);
            if visible || context.lookups() > bound {
                stopped = Some((level, visible, context.lookups()));
                break;
            }
        }
        let steps = context.name_matcher_tables().java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, visible, lookups)) = stopped {
            assert!(!visible, "L{level} sees the unrelated Z{level}'s Reader");
            panic!(
                "asking L0 up to L{level} looked the context up {lookups} times, over {bound} for a chain of {} types",
                DEPTH + 1
            );
        }
        assert_eq!(steps, 0, "names no head writes walked up");
    }

    /// [`deep_chain`] with every decoy inherited: `class Y{decoy} extends
    /// Z{decoy} {}` after the decoys, so each decoy's name is written as a
    /// supertype.
    fn deep_chain_with_inherited_decoys(depth: usize, decoys: usize) -> String {
        let mut text = deep_chain(depth, decoys);
        for decoy in 0..decoys {
            text.push_str(&format!("class Y{decoy} extends Z{decoy} {{}}\n"));
        }
        text
    }

    /// The `Reader` each decoy `Z{decoy}` of [`deep_chain`] nests.
    fn decoy_readers(decoys: usize, context: &dyn ResolutionContext) -> Vec<Node> {
        (0..decoys)
            .map(|decoy| {
                context
                    .get_nodes_by_qualified_name(&format!("o::Z{decoy}::Reader"))
                    .pop()
                    .expect("the decoy's Reader")
            })
            .collect()
    }

    /// Every class of a deep chain asks for the `Reader` of its top ancestor
    /// and for the `Reader` of each of 40 decoys that no type head writes as
    /// a supertype. No type's ancestors include a name no head writes, so
    /// asking one reads nothing more into the pass's ancestor memo and walks
    /// no further; the reads grow with the types and the questions, and the
    /// walks' steps with the types each class goes up to.
    ///
    /// A chain of 300 is enough: a name no head writes, walked up like the
    /// others, changes the memo at the first class whatever the depth.
    #[test]
    fn names_no_type_head_writes_are_kept_out_of_the_ancestor_memo() {
        const DEPTH: usize = 300;
        const DECOYS: usize = 40;
        const READS_PER_STEP: usize = 16;
        let text = deep_chain(DEPTH, DECOYS);
        let (root, store) = indexed_java("unwritten-decoys", "src/o/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("o::L{DEPTH}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let decoys = decoy_readers(DECOYS, &store_context);
        let context = crate::counted_context::CountedContext::new(&store_context);
        let types = DEPTH + 1 + 2 * DECOYS + 1;
        let questions = DEPTH * (DECOYS + 1);
        let bound = READS_PER_STEP * (types + questions);
        let mut stopped = None;
        'levels: for level in 0..DEPTH {
            let site = reader_in(level, &text);
            if !is_java_type_visible(&reader, &site, &context) {
                stopped = Some(format!("L{level} does not see its top ancestor's Reader"));
                break;
            }
            let kept = context.name_matcher_tables().java_ancestors().entries();
            for (decoy, decoy_reader) in decoys.iter().enumerate() {
                if is_java_type_visible(decoy_reader, &site, &context) {
                    stopped = Some(format!("L{level} sees the unrelated Z{decoy}'s Reader"));
                    break 'levels;
                }
            }
            let after = context.name_matcher_tables().java_ancestors().entries();
            if after != kept {
                stopped = Some(format!(
                    "asking L{level} about {DECOYS} names no type head writes changed the ancestor memo from {kept:?} to {after:?}"
                ));
                break;
            }
            if context.reads() > bound {
                stopped = Some(format!(
                    "asking L0 up to L{level} read the context {} times, over {bound} for {types} types and {questions} questions",
                    context.reads()
                ));
                break;
            }
        }
        let steps = context.name_matcher_tables().java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = stopped {
            panic!("{why}");
        }
        let walked: usize = (0..DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "the walks took {steps} steps, over {} for the {walked} types they go up to",
            2 * walked
        );
    }

    /// Every class of a deep chain, as one site, asks for the `Reader` of its
    /// top ancestor and for the `Reader` of each of 40 inherited decoys, so
    /// each decoy's name is a question every class must answer. The reads
    /// grow with the types and the questions, not with their product; each
    /// class walks up to the top once, whichever names it asks, so the
    /// walks' steps grow with the types each class goes up to.
    ///
    /// A chain of 300 is enough: a site walking up again for every name it is
    /// asked takes about 40 times the steps' line, as it does at any depth.
    #[test]
    fn inherited_names_asked_up_a_deep_chain_walk_each_site_up_once() {
        const DEPTH: usize = 300;
        const DECOYS: usize = 40;
        const READS_PER_STEP: usize = 16;
        let text = deep_chain_with_inherited_decoys(DEPTH, DECOYS);
        let (root, store) = indexed_java("inherited-decoys", "src/o/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("o::L{DEPTH}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let decoys = decoy_readers(DECOYS, &store_context);
        let context = crate::counted_context::CountedContext::new(&store_context);
        let types = DEPTH + 1 + 3 * DECOYS + 1;
        let questions = DEPTH * (DECOYS + 1);
        let bound = READS_PER_STEP * (types + questions);
        let mut stopped = None;
        'levels: for level in 0..DEPTH {
            let reference = reader_in(level, &text);
            let site = JavaTypeSite::new(&reference);
            if !site.visible(&reader, &context) {
                stopped = Some(format!("L{level} does not see its top ancestor's Reader"));
                break;
            }
            for (decoy, decoy_reader) in decoys.iter().enumerate() {
                if site.visible(decoy_reader, &context) {
                    stopped = Some(format!("L{level} sees the unrelated Z{decoy}'s Reader"));
                    break 'levels;
                }
            }
            if context.reads() > bound {
                stopped = Some(format!(
                    "asking L0 up to L{level} read the context {} times, over {bound} for {types} types and {questions} questions",
                    context.reads()
                ));
                break;
            }
        }
        let steps = context.name_matcher_tables().java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = stopped {
            panic!("{why}");
        }
        let walked: usize = (0..DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "the walks took {steps} steps, over {} for the {walked} types they go up to",
            2 * walked
        );
    }

    /// Inside an anonymous class, whether the class derives from an owner
    /// looks up the type it instantiates, once for the site's walk. One site
    /// judged against the `Reader`s of 40 namesake owners (`A{j}.Outer`,
    /// `Outer` inherited by `Holder`) and one judged against the `Reader`s
    /// of 40 differently named inherited owners look the context up as many
    /// times, and each walks over the two types it starts from (the class
    /// around the anonymous one and what that instantiates) once, whichever
    /// names it is asked.
    #[test]
    fn a_site_asks_about_each_owner_name_once() {
        const OWNERS: usize = 40;
        let mut text = String::from("package o;\n\nclass Base {}\n");
        text.push_str("class Use { Object x = new Base() { Reader r() { return null; } }; }\n");
        text.push_str("class Holder extends Outer {}\n");
        for owner in 0..OWNERS {
            text.push_str(&format!(
                "class A{owner} {{ class Outer {{ interface Reader {{}} }} }}\n"
            ));
            text.push_str(&format!(
                "class B{owner} {{ class Outer{owner} {{ interface Reader {{}} }} }}\n"
            ));
            text.push_str(&format!("class Holder{owner} extends Outer{owner} {{}}\n"));
        }
        let (root, store) = indexed_java("one-ask-per-owner", "src/o/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let readers = |owner: &dyn Fn(usize) -> String| -> Vec<Node> {
            (0..OWNERS)
                .map(|j| {
                    store_context
                        .get_nodes_by_qualified_name(&format!("{}::Reader", owner(j)))
                        .pop()
                        .expect("a nested Reader")
                })
                .collect()
        };
        let namesakes = readers(&|j| format!("o::A{j}::Outer"));
        let distinct = readers(&|j| format!("o::B{j}::Outer{j}"));
        let line = text.lines().nth(3).expect("the anonymous class's line");
        let site = RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: 4,
            column: i64::try_from(line.find("Reader").expect("the reference")).expect("column"),
            file_path: "src/o/All.java".to_string(),
            language: Language::Java,
            is_function_ref: false,
            reference_subkind: None,
        };
        let context = crate::counted_context::CountedContext::new(&store_context);
        // Whatever a pass reads once, read before either count.
        for reader in namesakes.iter().chain(&distinct) {
            assert!(!is_java_type_visible(reader, &site, &context));
        }
        let memo = context.name_matcher_tables();
        let lookups_judging = |readers: &[Node]| {
            let judged = JavaTypeSite::new(&site);
            let (before, steps) = (context.lookups(), memo.java_ancestors().steps());
            for reader in readers {
                assert!(
                    !judged.visible(reader, &context),
                    "the anonymous class sees {}",
                    reader.qualified_name
                );
            }
            (
                context.lookups() - before,
                memo.java_ancestors().steps() - steps,
            )
        };
        let (namesake_lookups, namesake_steps) = lookups_judging(&namesakes);
        let (distinct_lookups, distinct_steps) = lookups_judging(&distinct);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            namesake_lookups, distinct_lookups,
            "judging {OWNERS} namesake owners' Readers looked the context up {namesake_lookups} times, {OWNERS} differently named owners' {distinct_lookups}"
        );
        assert!(
            namesake_steps <= 2 && distinct_steps <= 2,
            "the site's walk over its two types took {namesake_steps} and {distinct_steps} steps"
        );
    }

    /// The protobuf shape: messages `F{i} extends Msg implements
    /// F{i}OrBuilder`, each nesting `Builder extends Msg.Builder implements
    /// F{i}OrBuilder`, and a `Builder` reference inside each nested builder
    /// judged against every `Builder`. The owners are the messages, whose
    /// names no head writes, and `Msg`, so the work grows with the types and
    /// the questions, not with their product.
    ///
    /// 100 messages are enough: a walk that goes on past the first type writing
    /// its name, or that walks a name no head writes, takes steps at any size,
    /// where the builders take none.
    #[test]
    fn protobuf_builders_are_judged_in_work_linear_in_the_questions() {
        const MESSAGES: usize = 100;
        const READS_PER_STEP: usize = 16;
        let mut text = String::from(
            "package p;\n\nabstract class Msg {\n    abstract static class Builder {}\n}\n",
        );
        for message in 0..MESSAGES {
            text.push_str(&format!(
                "final class F{message} extends Msg implements F{message}OrBuilder {{\n    static final class Builder extends Msg.Builder implements F{message}OrBuilder {{\n        Builder clear() {{ return this; }}\n    }}\n}}\ninterface F{message}OrBuilder {{}}\n"
            ));
        }
        let (root, store) = indexed_java("protobuf-builders", "src/p/All.java", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let builders: Vec<Node> = store_context
            .get_nodes_by_name("Builder")
            .into_iter()
            .filter(|node| is_java_type_kind(node.kind))
            .collect();
        assert_eq!(builders.len(), MESSAGES + 1);
        let context = crate::counted_context::CountedContext::new(&store_context);
        let types = 3 * MESSAGES + 2;
        let questions = MESSAGES * builders.len();
        let bound = READS_PER_STEP * (types + questions);
        let mut stopped = None;
        for message in 0..MESSAGES {
            // `Builder clear()` is the third line of the message's six,
            // after the five of `Msg`.
            let line = 5 + 6 * message + 3;
            let site = RefView {
                row_id: None,
                from_node_id: String::new(),
                reference_name: "Builder".to_string(),
                reference_kind: EdgeKind::References,
                line: i64::try_from(line).expect("line"),
                column: 8,
                file_path: "src/p/All.java".to_string(),
                language: Language::Java,
                is_function_ref: false,
                reference_subkind: None,
            };
            let seen: Vec<&str> = builders
                .iter()
                .filter(|builder| is_java_type_visible(builder, &site, &context))
                .map(|builder| builder.qualified_name.as_str())
                .collect();
            let own = format!("p::F{message}::Builder");
            if seen.len() != 2
                || !seen.contains(&own.as_str())
                || !seen.contains(&"p::Msg::Builder")
            {
                stopped = Some(format!("F{message}'s builder sees {seen:?}"));
                break;
            }
            if context.reads() > bound {
                stopped = Some(format!(
                    "judging the builders of F0 up to F{message} read the context {} times, over {bound} for {types} types and {questions} questions",
                    context.reads()
                ));
                break;
            }
        }
        let steps = context.name_matcher_tables().java_ancestors().steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = stopped {
            panic!("{why}");
        }
        assert_eq!(
            steps, 0,
            "each builder's message writes Msg, and no head writes a message's name"
        );
    }

    /// Index `files` (path, text) as the Java files of a fresh project.
    fn indexed_java_files(
        tag: &str,
        files: &[(&str, &str)],
    ) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "cg-java-scope-{tag}-{}-{nanos}",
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
                    language: Language::Java,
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

    /// The parts a head's file sees mean, for every Java type, what
    /// [`supertype_declarations`] reads from that file: namesakes in two
    /// packages, a two-segment package, a single-type import of the type and
    /// of its top-level owner, on-demand imports of a package and of an
    /// owner, the same package and the same file, nothing in reach (all of
    /// them), a name with one type, and no package.
    #[test]
    fn the_parts_a_head_sees_mean_the_types_in_reach_of_its_file() {
        let files: &[(&str, &str)] = &[
            (
                "src/a/Top.java",
                "package a;\n\npublic class Top {\n    public static class Inner {}\n}\n",
            ),
            (
                "src/b/Top.java",
                "package b;\n\npublic class Top {\n    public static class Inner {}\n}\n",
            ),
            (
                "src/q/r/Top.java",
                "package q.r;\n\npublic class Top {\n}\n",
            ),
            (
                "src/c/F.java",
                "package c;\n\nimport b.Top;\n\npublic class F extends Top {\n}\n",
            ),
            (
                "src/c/G.java",
                "package c;\n\nimport b.Top;\n\npublic class G extends Inner {\n}\n",
            ),
            (
                "src/d/H.java",
                "package d;\n\nimport a.*;\n\npublic class H extends Top {\n}\n",
            ),
            (
                "src/d/H2.java",
                "package d;\n\nimport a.Top.*;\n\npublic class H2 extends Inner {\n}\n",
            ),
            (
                "src/a/E.java",
                "package a;\n\npublic class E extends Top implements Missing {\n}\n",
            ),
            (
                "src/e/K.java",
                "package e;\n\npublic class K extends Top {\n}\n",
            ),
            (
                "src/e/One.java",
                "package e;\n\nclass One extends Solo {\n}\n",
            ),
            ("src/f/Solo.java", "package f;\n\npublic class Solo {\n}\n"),
            (
                "src/m/N.java",
                "package m;\n\nimport q.r.Top;\n\nclass N extends Top {\n}\n",
            ),
            (
                "src/h/Two.java",
                "package h;\n\nclass Top {\n}\n\nclass U extends Top {\n}\n",
            ),
            ("src/NoPackage.java", "class NoPackage extends Top {\n}\n"),
            (
                "src/g/M.java",
                "package g;\n\nimport a.*;\nimport b.Top;\n\nclass M extends Top implements Inner {\n}\n",
            ),
        ];
        let (root, store) = indexed_java_files("parts", files);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let memo = crate::name_matcher::AncestorMemo::default();
        let source = JavaAncestors(&context);
        let mut compared = Vec::new();
        for kind in NodeKind::ALL
            .iter()
            .copied()
            .filter(|kind| is_java_type_kind(*kind))
        {
            for declaration in
                context.get_nodes_by_kind_in_languages_shared(kind, &[Language::Java])
            {
                let mut read = java_supertypes(&declaration.qualified_name, &context);
                read.sort_unstable();
                read.dedup();
                let meant = memo.direct(&source, &declaration.qualified_name);
                compared.push((
                    declaration.qualified_name.clone(),
                    meant.clone(),
                    read.clone(),
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        for (qualified, meant, read) in &compared {
            assert_eq!(meant, read, "{qualified}");
        }
        let meant = |qualified: &str| {
            compared
                .iter()
                .find(|(known, ..)| known == qualified)
                .map(|(_, meant, _)| meant.clone())
                .unwrap_or_else(|| panic!("no type {qualified}"))
        };
        assert_eq!(meant("c::F"), ["b::Top"]);
        assert_eq!(meant("c::G"), ["b::Top::Inner"]);
        assert_eq!(meant("d::H"), ["a::Top"]);
        assert_eq!(meant("d::H2"), ["a::Top::Inner"]);
        assert_eq!(meant("a::E"), ["a::Top"]);
        assert_eq!(meant("e::One"), ["f::Solo"]);
        assert_eq!(meant("h::U"), ["h::Top"]);
        assert_eq!(meant("e::K").len(), 4, "every Top: {:?}", meant("e::K"));
        assert_eq!(meant("g::M"), ["a::Top", "b::Top", "b::Top::Inner"]);
    }

    /// [`JavaNamesakes`], built from each type's qualified name and the
    /// package its file is read in, means what [`supertype_declarations`]
    /// reads a written name as, for every name every head writes: namesakes
    /// in two packages, single-type, on-demand and owner imports, the same
    /// package and file, nothing in reach, one type, no package, and files
    /// read in another package than their types' qualified names carry (a
    /// text block's `package zz;` line, a package line written with spaces).
    #[test]
    fn java_namesakes_mean_what_the_walk_reads_a_written_name_as() {
        let files: &[(&str, &str)] = &[
            (
                "src/a/Top.java",
                "package a;\n\npublic class Top {\n    public static class Inner {}\n}\n",
            ),
            (
                "src/b/Top.java",
                "package b;\n\npublic class Top {\n    public static class Inner {}\n}\n",
            ),
            (
                "src/q/r/Top.java",
                "package q.r;\n\npublic class Top {\n}\n",
            ),
            (
                "src/n/Top.java",
                "public class Top {\n    String s = \"\"\"\n        package zz;\n        \"\"\";\n}\n",
            ),
            (
                "src/s/Top.java",
                "package s . t;\n\npublic class Top {\n    public static class Inner {}\n}\n",
            ),
            (
                "src/c/F.java",
                "package c;\n\nimport b.Top;\n\npublic class F extends Top {\n}\n",
            ),
            (
                "src/c/G.java",
                "package c;\n\nimport b.Top;\n\npublic class G extends Inner {\n}\n",
            ),
            (
                "src/d/H.java",
                "package d;\n\nimport a.*;\n\npublic class H extends Top {\n}\n",
            ),
            (
                "src/d/H2.java",
                "package d;\n\nimport a.Top.*;\n\npublic class H2 extends Inner {\n}\n",
            ),
            (
                "src/e/K.java",
                "package e;\n\npublic class K extends Top implements Missing {\n}\n",
            ),
            (
                "src/e/One.java",
                "package e;\n\nclass One extends Solo {\n}\n",
            ),
            ("src/f/Solo.java", "package f;\n\npublic class Solo {\n}\n"),
            (
                "src/m/N.java",
                "package m;\n\nimport q.r.Top;\n\nclass N extends Top {\n}\n",
            ),
            (
                "src/h/Two.java",
                "package h;\n\nclass Top {\n}\n\nclass U extends Top {\n}\n",
            ),
            ("src/NoPackage.java", "class NoPackage extends Top {\n}\n"),
            ("src/zz/Z.java", "package zz;\n\nclass Z extends Top {\n}\n"),
            (
                "src/g/M.java",
                "package g;\n\nimport a.*;\nimport b.Top;\n\nclass M extends Top implements Inner {\n}\n",
            ),
        ];
        let (root, store) = indexed_java_files("namesakes", files);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let mut compared = 0usize;
        let mut mismatches = Vec::new();
        for kind in NodeKind::ALL
            .iter()
            .copied()
            .filter(|kind| is_java_type_kind(*kind))
        {
            for declaration in
                context.get_nodes_by_kind_in_languages_shared(kind, &[Language::Java])
            {
                let keys = HeadScope::of(&file_scope(&declaration.file_path, &context)).keys();
                for name in head_of(&declaration, &context).ancestors.iter() {
                    let types: Vec<(String, String)> = context
                        .get_nodes_by_name_shared(name)
                        .iter()
                        .filter(|node| {
                            node.language == Language::Java && is_java_type_kind(node.kind)
                        })
                        .map(|node| {
                            (
                                node.qualified_name.clone(),
                                file_scope(&node.file_path, &context).package.clone(),
                            )
                        })
                        .collect();
                    let namesakes = JavaNamesakes::new(
                        types
                            .iter()
                            .map(|(qualified, package)| (qualified.as_str(), package.as_str())),
                    );
                    let meant: BTreeSet<String> = namesakes
                        .meaning(&keys)
                        .into_iter()
                        .map(str::to_string)
                        .collect();
                    let read: BTreeSet<String> =
                        supertype_declarations(name, &declaration, &context)
                            .iter()
                            .map(|node| node.qualified_name.clone())
                            .collect();
                    compared += 1;
                    if meant != read {
                        mismatches.push((
                            declaration.qualified_name.clone(),
                            name.clone(),
                            meant,
                            read,
                        ));
                    }
                }
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(mismatches.is_empty(), "{mismatches:#?}");
        assert!(compared >= 12, "{compared} written names compared");
    }

    #[test]
    fn identifiers_are_ascii_with_dollar() {
        assert!(is_java_identifier("$x_1"));
        assert!(!is_java_identifier("1x"));
        assert!(!is_java_identifier("a.b"));
        assert!(!is_java_identifier(""));
    }
}
