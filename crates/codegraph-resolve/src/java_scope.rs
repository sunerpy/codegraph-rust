//! Java names by scope (upstream #2126, #2195, #2236, in the shape at
//! `b635dd46`): a bare call reaches a method in scope, an import from outside
//! the project owns its name, and a bare type name is a type in reach by
//! package, import or nesting.
//!
//! Supertypes are read from the declarations' heads, as upstream reads them:
//! a first resolution pass has no `extends` edges yet.

use std::cell::OnceCell;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;
use serde::{Deserialize, Serialize};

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
}

/// A Java file's package and imports, sorted, as [`JavaFileScope`] reads
/// them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadScope {
    pub package: String,
    pub single: Vec<String>,
    pub demand: Vec<String>,
}

impl HeadScope {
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
        Self { entries, scope }
    }

    /// No entry: no row records it.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
/// inherits nothing from a record `GeoGrid` nested in another package.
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

/// The names the Java types of qualified name `qualified_name` extend or
/// implement, all the way up (upstream #3188 `javaAncestorNames`), each
/// supertype name through the types its declaring head's file has in reach
/// ([`supertype_declarations`]). A type is walked once, a cycle stops, and
/// only a finished answer is kept for the pass (within the limits of
/// [`crate::name_matcher::AncestorNames`]), so the answer is the index's
/// alone: one filled along the way would hold what a type's ancestors were at
/// the depth it was first reached.
fn ancestor_names(qualified_name: &str, context: &dyn ResolutionContext) -> Arc<HashSet<String>> {
    let tables = context.name_matcher_tables();
    if let Some(finished) = tables.finished_java_ancestors(qualified_name) {
        return finished;
    }
    let mut names = HashSet::new();
    let mut seen: HashSet<String> = HashSet::from([qualified_name.to_string()]);
    let mut level = vec![qualified_name.to_string()];
    while !level.is_empty() {
        let mut next = Vec::new();
        for qualified in &level {
            for declaration in context.get_nodes_by_qualified_name_shared(qualified) {
                if declaration.language != Language::Java || !is_java_type_kind(declaration.kind) {
                    continue;
                }
                for base in head_of(&declaration, context).ancestors.iter() {
                    names.insert(base.clone());
                    for supertype in supertype_declarations(base, &declaration, context) {
                        if !seen.insert(supertype.qualified_name.clone()) {
                            continue;
                        }
                        match tables.finished_java_ancestors(&supertype.qualified_name) {
                            Some(finished) => names.extend(finished.iter().cloned()),
                            None => next.push(supertype.qualified_name.clone()),
                        }
                    }
                }
            }
        }
        level = next;
    }
    let names = Arc::new(names);
    tables.finish_java_ancestors(qualified_name, Arc::clone(&names));
    names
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
    /// What the types around the reference extend or implement, and what
    /// an anonymous class among them instantiates.
    around: OnceCell<HashSet<String>>,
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
        if self.around(context).contains(owner_name) {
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

    /// An anonymous class (`new NodeFilter() { … }`, named
    /// `<NodeFilter$anon@N>`) derives from what it instantiates.
    fn around(&self, context: &dyn ResolutionContext) -> &HashSet<String> {
        self.around.get_or_init(|| {
            let mut names = HashSet::new();
            for (qualified, name) in self.enclosing(context) {
                let Some(instantiated) = anonymous_supertype(name, qualified) else {
                    names.extend(ancestor_names(qualified, context).iter().cloned());
                    continue;
                };
                names.insert(instantiated.to_string());
                for declaration in context.get_nodes_by_name_shared(instantiated) {
                    if declaration.language == Language::Java && is_java_type_kind(declaration.kind)
                    {
                        names.extend(
                            ancestor_names(&declaration.qualified_name, context)
                                .iter()
                                .cloned(),
                        );
                    }
                }
            }
            names
        })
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
    /// every type above it as an ancestor; the finished answers the pass
    /// keeps still hold no more than the memo's name budget (four names per
    /// entry of the pass memos' entry limit), so the memory they take does
    /// not grow with the square of the chain's depth.
    #[test]
    fn a_deep_chain_keeps_the_ancestor_memo_within_its_name_budget() {
        const DEPTH: usize = 1000;
        const BUDGET: usize = 4 * 65_536;
        let mut text = String::from("package o;\n\n");
        for level in 0..DEPTH {
            text.push_str(&format!("class L{level} extends L{} {{}}\n", level + 1));
        }
        text.push_str(&format!("class L{DEPTH} {{}}\n"));
        let (root, store) = indexed_java("deep-chain", "src/o/All.java", &text);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        for level in (0..=DEPTH).rev() {
            let names = ancestor_names(&format!("o::L{level}"), &context);
            assert_eq!(names.len(), DEPTH - level, "ancestors of L{level}");
            assert!(level == DEPTH || names.contains(&format!("L{DEPTH}")));
        }
        let tables = context.name_matcher_tables();
        let kept: usize = (0..=DEPTH)
            .filter_map(|level| tables.finished_java_ancestors(&format!("o::L{level}")))
            .map(|names| names.len())
            .sum();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            kept <= BUDGET,
            "the ancestor memo keeps {kept} names, over its budget of {BUDGET}"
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
    /// the `Reader` its top ancestor nests takes work that grows with the
    /// chain's depth, not with its square: the first class's walk to the top
    /// settles every class above it. Each type a walk visits reads the
    /// context (its declarations, or the pass's memo of them), so the reads
    /// count the walk's steps.
    #[test]
    fn a_name_asked_up_a_deep_chain_walks_each_type_once() {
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
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, visible, reads)) = stopped {
            assert!(visible, "L{level} does not see its top ancestor's Reader");
            panic!(
                "asking L0 up to L{level} read the context {reads} times, over {bound} for a chain of {} types",
                DEPTH + 1
            );
        }
    }

    /// Asked from the bottom of a deep chain up whether each class sees the
    /// `Reader` of an unrelated class (a different one for each, so no
    /// answer settles another), every walk goes to the top, yet each type's
    /// declarations and head are looked up once for the pass.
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
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, visible, lookups)) = stopped {
            assert!(!visible, "L{level} sees the unrelated Z{level}'s Reader");
            panic!(
                "asking L0 up to L{level} looked the context up {lookups} times, over {bound} for a chain of {} types",
                DEPTH + 1
            );
        }
    }

    #[test]
    fn identifiers_are_ascii_with_dollar() {
        assert!(is_java_identifier("$x_1"));
        assert!(!is_java_identifier("1x"));
        assert!(!is_java_identifier("a.b"));
        assert!(!is_java_identifier(""));
    }
}
