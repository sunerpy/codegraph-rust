//! C# type names read at their site (W4-CS-01, upstream #2121's C# half,
//! #2216 and #2220 in their `b635dd46` shape).
//!
//! A bare C# name (`TestContext`, `Easing`, `Helper()`) can mean a member
//! only of the types around it, of their bases, or of a type a static using
//! brings in (upstream #2151).
//!
//! A reference in a type position (`Type name`, `List<int>`, `Type?`,
//! `Type[]`, a generic argument, `new X`) names a type, never a member that
//! shares the name. A bare type name of namespace `N` is in reach of a file
//! whose code runs in `N` or a namespace inside it, or that imports `N`: its
//! own `using N;`, the `global using N;` of its project's files (every file's,
//! outside any project), the `<Using Include="N" />` of the project files
//! above it, the SDK's implicit usings, or an alias naming the type. A nested
//! type is reached by bare name only from inside its owner, or from a type
//! deriving from it through any partial part.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::name_matcher::{AncestorMemo, AncestorSource, AncestorWalk, Namesakes, TypeHead};
use crate::strip_comments::{CommentLang, strip_comments_for_regex};
use crate::types::{RefView, ResolutionContext};

/// Upstream `CSHARP_TYPE_KINDS` (`record` has no kind of its own here).
pub fn is_csharp_type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Class | NodeKind::Interface | NodeKind::Enum | NodeKind::Struct
    )
}

/// JavaScript's `\s`, `U+FEFF` included: a C# file often opens with a byte
/// order mark, which upstream's `^\s*namespace` / `^\s*using` read past.
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";

/// A pattern with every `\s` read as JavaScript's (the C# readers, and the
/// Ruby head reader of W4-RB-01).
pub(crate) fn js_regex(pattern: &str) -> Regex {
    Regex::new(&pattern.replace(r"\s", JS_SPACE)).expect("JavaScript-whitespace reader pattern")
}

/// JavaScript's `\w`.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `^[A-Za-z_]\w*$`.
pub(crate) fn is_simple_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(is_word)
}

/// Segment `line` (1-based) of `file.split('\n')`.
fn raw_line(file: &str, line: i64, context: &dyn ResolutionContext) -> Option<String> {
    let facts = context.source_facts(file)?;
    let index = usize::try_from(line).ok()?.checked_sub(1)?;
    facts.raw_line(index).map(str::to_string)
}

/// Whether a C# reference's site is a type position (upstream #2121
/// `isDotNetTypeRef`, its C# half): `Type sourceType`, `List<int>`,
/// `new TypeMap()`, `Exception? e`, `Dictionary<string, Type>`. Read from the
/// source at the reference's column; a member read (`Builder.Services`), a
/// method group (`MapGet("/x", GetItems)`) or a route's handler is not one.
pub(crate) fn is_csharp_type_ref(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    static NEW: OnceLock<Regex> = OnceLock::new();
    static DECLARES: OnceLock<Regex> = OnceLock::new();
    static OPERATOR: OnceLock<Regex> = OnceLock::new();
    static SHAPE: OnceLock<Regex> = OnceLock::new();
    static ARGUMENT: OnceLock<Regex> = OnceLock::new();
    static OPEN_GENERIC: OnceLock<Regex> = OnceLock::new();
    if reference.language != Language::CSharp
        || !matches!(
            reference.reference_kind,
            EdgeKind::References | EdgeKind::Instantiates | EdgeKind::TypeOf | EdgeKind::Returns
        )
    {
        return false;
    }
    let name = reference.reference_name.as_str();
    if !is_simple_identifier(name) {
        return false;
    }
    // `new TypeMap()` constructs a type; the reference's column is the `new`.
    if reference.reference_kind == EdgeKind::Instantiates {
        return true;
    }
    let Some(line) = raw_line(&reference.file_path, reference.line, context) else {
        return false;
    };
    let column = usize::try_from(reference.column).unwrap_or(usize::MAX);
    if !line
        .get(column..)
        .is_some_and(|rest| rest.starts_with(name))
    {
        return false;
    }
    let before = &line[..column];
    let after = &line[column + name.len()..];
    let new = NEW.get_or_init(|| js_regex(r"(?-u:\b)new\s+$"));
    if new.is_match(before) {
        return true;
    }
    // `Type name`: a declaration names its type first.
    let declares = DECLARES.get_or_init(|| js_regex(r"^\s+@?[A-Za-z_]"));
    if declares.is_match(after) {
        let operator = OPERATOR
            .get_or_init(|| js_regex(r"^\s+(?:is|as|and|or|not|when|in|switch|with)(?-u:\b)"));
        return !operator.is_match(after);
    }
    // `List<int>`, `Type?` (not `?.`, `??`, `?[`), `Type[]`, and the
    // arguments of a generic.
    let shape = SHAPE.get_or_init(|| js_regex(r"^<|^\[\s*[,\]]"));
    if shape.is_match(after)
        || after
            .strip_prefix('?')
            .is_some_and(|rest| !rest.starts_with(['.', '?', '[']))
    {
        return true;
    }
    let argument = ARGUMENT.get_or_init(|| js_regex(r"^\s*[,>]"));
    let open = OPEN_GENERIC.get_or_init(|| Regex::new(r"<[^<>()]*$").expect("open generic"));
    argument.is_match(after) && open.is_match(before)
}

/// Whether a candidate can be what a C# type position names: a property, a
/// method (a constructor is one), an enum case, a field or a constant (the
/// kind a `const` / `static readonly` field gets) shares the type's name, not
/// its meaning (upstream #2121 `canNameInTypePosition`, constants since
/// #2348: `new Version(5, 18)` beside a `const string Version`, and `static
/// readonly Meter Meter = new(…)` instantiating itself).
pub(crate) fn can_name_in_type_position(candidate: &Node) -> bool {
    !matches!(
        candidate.kind,
        NodeKind::Property
            | NodeKind::Method
            | NodeKind::EnumMember
            | NodeKind::Field
            | NodeKind::Constant
    )
}

/// The namespaces `<ImplicitUsings>enable</ImplicitUsings>` imports into every
/// file (Microsoft.NET.Sdk; upstream `CSHARP_IMPLICIT_USINGS`).
const CSHARP_IMPLICIT_USINGS: [&str; 7] = [
    "System",
    "System.Collections.Generic",
    "System.IO",
    "System.Linq",
    "System.Net.Http",
    "System.Threading",
    "System.Threading.Tasks",
];

/// The namespaces a C# file's code runs in and the ones it imports
/// (upstream `csharpNamespaceScope`).
#[derive(Debug, Default)]
pub struct CsharpNamespaceScope {
    pub namespaces: Vec<String>,
    pub usings: HashSet<String>,
    pub aliases: HashMap<String, String>,
}

/// What the project files above a directory bring in (upstream
/// `csharpProjectUsings`): their `<Using Include>`s, the SDK's implicit
/// usings, and the `global using`s of the outermost project's own files;
/// `project` says whether a `.csproj` sits there or above.
#[derive(Debug, Clone, Default)]
struct ProjectUsings {
    usings: HashSet<String>,
    project: bool,
}

/// The project-wide C# facts a resolution pass reads.
#[derive(Debug, Default)]
pub struct CsharpTables {
    project_usings: Mutex<HashMap<String, Arc<ProjectUsings>>>,
    global_usings: Mutex<HashMap<String, Arc<HashSet<String>>>>,
    /// The C# ancestor memo ([`AncestorMemo`]).
    ancestors: AncestorMemo,
    /// The bases every declaration of a type name lists (#2151), by name.
    supertypes: Mutex<HashMap<String, Arc<Vec<String>>>>,
    /// The types a file's static usings bring in (#2151), by file.
    static_usings: Mutex<HashMap<String, Arc<HashSet<String>>>>,
    /// The types the static usings of the project files from a directory up
    /// and every `global using static` bring in (#2151), by directory.
    project_static_usings: Mutex<HashMap<String, Arc<HashSet<String>>>>,
    /// The types a file's `using Name = …;` aliases name (#2171), by file.
    aliases: Mutex<HashMap<String, Arc<HashMap<String, String>>>>,
    /// The events a file's types declare, each type by its node id, by
    /// file ([`csharp_declares_event`]).
    events: Mutex<HashMap<String, FileEvents>>,
    /// What each member's declaration says before its name, by node id
    /// ([`csharp_member_head`]).
    member_heads: Mutex<HashMap<String, CsharpMemberHead>>,
    /// The bases one type declaration lists by #2151's reader, by node id
    /// ([`csharp_declaration_supers`]).
    declaration_supers: Mutex<HashMap<String, Arc<Vec<String>>>>,
    /// Each method's declared parameters, by node id
    /// ([`csharp_parameters`]).
    parameters: Mutex<HashMap<String, Option<Arc<CsharpParameters>>>>,
    /// The owners of each member name's methods and value members, by the
    /// name ([`csharp_member_owners`]).
    member_owners: Mutex<HashMap<String, Arc<CsharpMemberOwners>>>,
    /// What each method asks of a call as an extension method, by node id
    /// ([`crate::csharp_extensions`]).
    pub(crate) extension_shapes:
        Mutex<HashMap<String, Option<Arc<crate::csharp_extensions::ExtensionShape>>>>,
}

/// The events one file's C# types declare: each as its type's node id and
/// its name.
type FileEvents = Arc<HashSet<(String, String)>>;

impl CsharpTables {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `using X;` / `global using X;` / `using A = X;`, not `using static`, as
/// upstream's `^\s*(?:global\s+)?using\s+(?!static\b)(?:([A-Za-z_]\w*)\s*=\s*)?([\w.]+)\s*;`
/// reads them: `(alias, target)`.
pub fn using_directives(text: &str) -> Vec<(Option<String>, String)> {
    static USING: OnceLock<Regex> = OnceLock::new();
    let using = USING.get_or_init(|| {
        js_regex(
            r"(?m)^\s*(?:global\s+)?using\s+(?:([A-Za-z_][A-Za-z0-9_]*)\s*=\s*)?([A-Za-z0-9_.]+)\s*;",
        )
    });
    using
        .captures_iter(text)
        .filter(|caps| !starts_with_static(text, caps))
        .map(|caps| {
            (
                caps.get(1).map(|m| m.as_str().to_string()),
                caps[2].to_string(),
            )
        })
        .collect()
}

/// Whether a `using` match is `using static …` (upstream's `(?!static\b)`
/// right after `using\s+`): the text at the first name after the keyword's
/// blanks is `static` and no word character follows it.
fn starts_with_static(text: &str, caps: &regex::Captures<'_>) -> bool {
    caps.get(1)
        .or_else(|| caps.get(2))
        .is_some_and(|m| is_static_at(text, m.start()))
}

fn is_static_at(text: &str, at: usize) -> bool {
    text[at..]
        .strip_prefix("static")
        .is_some_and(|rest| !rest.starts_with(is_word))
}

/// The `global using X;` (not `static`) of `text`, as upstream's
/// `^\s*global\s+using\s+(?!static\b)([\w.]+)\s*;` reads them.
pub fn global_usings(text: &str) -> Vec<String> {
    static GLOBAL: OnceLock<Regex> = OnceLock::new();
    let global = GLOBAL.get_or_init(|| js_regex(r"(?m)^\s*global\s+using\s+([A-Za-z0-9_.]+)\s*;"));
    global
        .captures_iter(text)
        .filter(|caps| caps.get(1).is_some_and(|m| !is_static_at(text, m.start())))
        .map(|caps| caps[1].to_string())
        .collect()
}

/// The `using static X;` and `global using static X;` of `text`, as
/// upstream's `^\s*(?:global\s+)?using\s+static\s+([\w.]+)\s*;` reads them.
pub fn file_static_usings(text: &str) -> Vec<String> {
    static STATIC: OnceLock<Regex> = OnceLock::new();
    STATIC
        .get_or_init(|| js_regex(r"(?m)^\s*(?:global\s+)?using\s+static\s+([A-Za-z0-9_.]+)\s*;"))
        .captures_iter(text)
        .map(|caps| caps[1].to_string())
        .collect()
}

/// The `global using static X;` of `text`, as upstream's
/// `^\s*global\s+using\s+static\s+([\w.]+)\s*;` reads them.
pub fn global_static_usings(text: &str) -> Vec<String> {
    static GLOBAL: OnceLock<Regex> = OnceLock::new();
    GLOBAL
        .get_or_init(|| js_regex(r"(?m)^\s*global\s+using\s+static\s+([A-Za-z0-9_.]+)\s*;"))
        .captures_iter(text)
        .map(|caps| caps[1].to_string())
        .collect()
}

/// The `<Using Include="X" … Static="true"/>` of a project file's text, as
/// upstream's `<Using\s+Include\s*=\s*"([\w.]+)"[^>]*\bStatic\s*=\s*"true"`
/// reads them.
pub fn project_file_static_usings(text: &str) -> Vec<String> {
    static STATIC: OnceLock<Regex> = OnceLock::new();
    STATIC
        .get_or_init(|| {
            js_regex(
                r#"(?i)<Using\s+Include\s*=\s*"([A-Za-z0-9_.]+)"[^>]*(?-u:\b)Static\s*=\s*"true""#,
            )
        })
        .captures_iter(text)
        .map(|caps| caps[1].to_string())
        .collect()
}

/// The `using Name = Some.Namespace.Type;` (or `global using`) aliases of
/// `text` and the simple name of the type each names, as upstream #2171's
/// `^\s*(?:global\s+)?using\s+([A-Za-z_]\w*)\s*=\s*(?:global::)?([\w.]+)\s*(?:<[^;>]*>)?\s*;`
/// reads them.
pub fn using_alias_types(text: &str) -> Vec<(String, String)> {
    static ALIAS: OnceLock<Regex> = OnceLock::new();
    ALIAS
        .get_or_init(|| {
            js_regex(
                r"(?m)^\s*(?:global\s+)?using\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(?:global::)?([A-Za-z0-9_.]+)\s*(?:<[^;>]*>)?\s*;",
            )
        })
        .captures_iter(text)
        .map(|caps| (caps[1].to_string(), last_segment(&caps[2]).to_string()))
        .collect()
}

/// The type a C# file's `using` alias names `name` as, by its simple name
/// (upstream #2171 `csharpUsingAlias`), read once per file and pass.
pub(crate) fn csharp_using_alias(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    if !is_simple_identifier(name) {
        return None;
    }
    let tables = context.csharp_tables();
    let cached = tables
        .aliases
        .lock()
        .ok()
        .and_then(|memo| memo.get(&reference.file_path).cloned());
    let aliases = match cached {
        Some(hit) => hit,
        None => {
            let aliases: HashMap<String, String> = context
                .source_facts(&reference.file_path)
                .map(|facts| using_alias_types(facts.source()).into_iter().collect())
                .unwrap_or_default();
            let aliases = Arc::new(aliases);
            if let Ok(mut memo) = tables.aliases.lock() {
                memo.insert(reference.file_path.clone(), Arc::clone(&aliases));
            }
            aliases
        }
    };
    aliases.get(name).cloned()
}

/// The last `.` segment of a dotted name (`split('.').pop()`).
fn last_segment(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// The namespaces a C# file declares with `namespace X` at a line's start
/// (upstream reads every one, block or file-scoped, after comments are
/// blanked).
pub fn namespace_declarations(stripped: &str) -> Vec<String> {
    static NAMESPACE: OnceLock<Regex> = OnceLock::new();
    NAMESPACE
        .get_or_init(|| js_regex(r"(?m)^\s*namespace\s+([A-Za-z0-9_.]+)"))
        .captures_iter(stripped)
        .map(|caps| caps[1].to_string())
        .collect()
}

/// `path.posix.dirname`.
fn dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(cut) => &path[..cut],
        None => ".",
    }
}

fn is_root_dir(dir: &str) -> bool {
    matches!(dir, "." | "" | "/")
}

/// The `.csproj` and `.props` files of `dir` (a directory of the project,
/// `.` for its root), by name: regular files only, a symlink is not followed.
fn project_files(dir: &str, context: &dyn ResolutionContext) -> Vec<String> {
    project_files_in(Path::new(context.get_project_root()), dir)
}

/// [`project_files`] under the project `root`. A directory that leaves the
/// root lexically lists none (S1f), and a name the index cannot store is
/// not listed (S1b-6).
fn project_files_in(root: &Path, dir: &str) -> Vec<String> {
    let full = if is_root_dir(dir) {
        root.to_path_buf()
    } else {
        match crate::pathutil::lexical_relative(dir) {
            Some(relative) => root.join(relative),
            None => return Vec::new(),
        }
    };
    let Ok(entries) = std::fs::read_dir(full) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            codegraph_core::project_path::stored_name(&entry.file_name())
                .ok()
                .map(str::to_string)
        })
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".csproj") || lower.ends_with(".props")
        })
        .collect();
    names.sort();
    names
}

/// What [`csharp_project_usings`] reads for the C# files `files` (project
/// paths of the files the index holds as C#): each directory from a file's
/// up to the root, whose `.csproj` / `.props` names it lists (`.` for the
/// root), and each project file listed, by project path. Sorted, each once;
/// what a sync compares to know when the project usings may have moved
/// (W5-06).
pub fn csharp_project_inputs(
    root: &Path,
    files: &[String],
) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let mut dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for file in files {
        let mut dir = dirname(file).to_string();
        loop {
            let at_root = is_root_dir(&dir);
            dirs.insert(if at_root {
                ".".to_string()
            } else {
                dir.clone()
            });
            if at_root {
                break;
            }
            dir = dirname(&dir).to_string();
        }
    }
    let mut listings = Vec::new();
    let mut project_paths = Vec::new();
    for dir in dirs {
        let names = project_files_in(root, &dir);
        for name in &names {
            project_paths.push(if dir == "." {
                name.clone()
            } else {
                format!("{dir}/{name}")
            });
        }
        listings.push((dir, names));
    }
    project_paths.sort();
    (listings, project_paths)
}

/// The `<Using Include="X" />` (not `Static="true"`) of a project file's
/// text, and whether it turns the SDK's implicit usings on.
pub fn project_file_usings(text: &str) -> (Vec<String>, bool) {
    static USING: OnceLock<Regex> = OnceLock::new();
    static STATIC: OnceLock<Regex> = OnceLock::new();
    static IMPLICIT: OnceLock<Regex> = OnceLock::new();
    let using =
        USING.get_or_init(|| js_regex(r#"(?i)<Using\s+Include\s*=\s*"([A-Za-z0-9_.]+)"([^>]*)>"#));
    let is_static = STATIC.get_or_init(|| js_regex(r#"(?i)(?-u:\b)Static\s*=\s*"true""#));
    let implicit = IMPLICIT
        .get_or_init(|| js_regex(r"(?i)<ImplicitUsings>\s*(?:enable|true)\s*</ImplicitUsings>"));
    let usings = using
        .captures_iter(text)
        .filter(|caps| !is_static.is_match(&caps[2]))
        .map(|caps| caps[1].to_string())
        .collect();
    (usings, implicit.is_match(text))
}

/// The `global using X;` of the `.cs` files under `dir` (`.` = the whole
/// repository; upstream `csharpGlobalUsings`), once per pass.
fn csharp_global_usings(dir: &str, context: &dyn ResolutionContext) -> Arc<HashSet<String>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .global_usings
        .lock()
        .ok()
        .and_then(|memo| memo.get(dir).cloned())
    {
        return hit;
    }
    let prefix = if dir == "." {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut usings = HashSet::new();
    for file in context.get_all_files_shared().iter() {
        if !file.ends_with(".cs") || !file.starts_with(&prefix) {
            continue;
        }
        let Some(facts) = context.source_facts(file) else {
            continue;
        };
        if !facts.source().contains("global using") {
            continue;
        }
        usings.extend(global_usings(facts.source()));
    }
    let usings = Arc::new(usings);
    if let Ok(mut memo) = tables.global_usings.lock() {
        memo.insert(dir.to_string(), Arc::clone(&usings));
    }
    usings
}

/// What the project files from `dir` up bring in (upstream
/// `csharpProjectUsings`), once per pass: the outermost `.csproj` on the way
/// marks the project, whose own files' `global using`s join; each project
/// file adds its `<Using Include>`s and, when on, the implicit usings.
fn csharp_project_usings(dir: &str, context: &dyn ResolutionContext) -> Arc<ProjectUsings> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .project_usings
        .lock()
        .ok()
        .and_then(|memo| memo.get(dir).cloned())
    {
        return hit;
    }
    let root = is_root_dir(dir);
    let mut result = if root {
        ProjectUsings::default()
    } else {
        csharp_project_usings(dirname(dir), context)
            .as_ref()
            .clone()
    };
    for entry in project_files(dir, context) {
        let relative = if root {
            entry.clone()
        } else {
            format!("{dir}/{entry}")
        };
        let Some(text) = context.read_file_shared(&relative) else {
            continue;
        };
        if entry.to_ascii_lowercase().ends_with(".csproj") && !result.project {
            result.project = true;
            let at = if root { "." } else { dir };
            result
                .usings
                .extend(csharp_global_usings(at, context).iter().cloned());
        }
        let (usings, implicit) = project_file_usings(&text);
        result.usings.extend(usings);
        if implicit {
            result
                .usings
                .extend(CSHARP_IMPLICIT_USINGS.iter().map(|ns| ns.to_string()));
        }
    }
    let result = Arc::new(result);
    if let Ok(mut memo) = tables.project_usings.lock() {
        memo.insert(dir.to_string(), Arc::clone(&result));
    }
    result
}

/// `file`'s namespace scope (upstream `csharpNamespaceScope`), read once.
pub(crate) fn csharp_namespace_scope(
    file: &str,
    context: &dyn ResolutionContext,
) -> Arc<CsharpNamespaceScope> {
    let Some(facts) = context.source_facts(file) else {
        return Arc::new(CsharpNamespaceScope::default());
    };
    facts.csharp_namespace_scope(|| {
        let text = strip_comments_for_regex(facts.source(), CommentLang::Java);
        let project = csharp_project_usings(dirname(file), context);
        let mut usings = project.usings.clone();
        if !project.project {
            usings.extend(csharp_global_usings(".", context).iter().cloned());
        }
        let mut aliases = HashMap::new();
        for (alias, target) in using_directives(&text) {
            match alias {
                Some(alias) => {
                    aliases.insert(alias, target);
                }
                None => {
                    usings.insert(target);
                }
            }
        }
        CsharpNamespaceScope {
            namespaces: namespace_declarations(&text),
            usings,
            aliases,
        }
    })
}

/// Whether a bare C# type name can mean `n` (upstream #2216
/// `isCsharpTypeVisible`): a type in namespace `N` is seen from `N` and the
/// namespaces inside it, and through a `using N;`; an alias names one type;
/// a type in the global namespace is seen everywhere.
pub(crate) fn is_csharp_type_visible(
    n: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let Some(cut) = n.qualified_name.find("::") else {
        return true;
    };
    let namespace = &n.qualified_name[..cut];
    let scope = csharp_namespace_scope(&reference.file_path, context);
    if let Some(aliased) = scope.aliases.get(&reference.reference_name) {
        return *aliased
            == format!(
                "{namespace}.{}",
                n.qualified_name[cut + 2..].replace("::", ".")
            );
    }
    if scope
        .namespaces
        .iter()
        .any(|own| own == namespace || own.starts_with(&format!("{namespace}.")))
    {
        return true;
    }
    scope.usings.contains(namespace)
}

/// The simple names one C# type declaration's base list names, read from
/// its head (up to seven lines, to the first `{`, a `where` clause dropped;
/// upstream `csharpAncestorNames`' reader).
pub fn csharp_declared_bases(facts: &crate::source_facts::SourceFacts, decl: &Node) -> Vec<String> {
    static LIST: OnceLock<Regex> = OnceLock::new();
    static WHERE: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    let list_re = LIST.get_or_init(|| js_regex(r":\s*([^{;]*)"));
    let where_re =
        WHERE.get_or_init(|| Regex::new(r"(?s)(?-u:\b)where(?-u:\b).*$").expect("where"));
    let name_re = NAME.get_or_init(|| js_regex(r"([A-Za-z_][A-Za-z0-9_]*)\s*(?:<.*)?$"));
    let Ok(start) = usize::try_from(decl.start_line) else {
        return Vec::new();
    };
    let mut header = String::new();
    let mut index = start.saturating_sub(1);
    let end = facts.line_count().min(start + 6);
    while index < end && !header.contains('{') {
        header.push_str(facts.line(index));
        header.push(' ');
        index += 1;
    }
    let head = header.split('{').next().unwrap_or_default();
    let head = where_re.replace(head, "");
    let Some(list) = list_re.captures(&head).map(|caps| caps[1].to_string()) else {
        return Vec::new();
    };
    crate::cpp_namespaces::split_cpp_top_level(&list)
        .iter()
        .filter_map(|base| {
            name_re
                .captures(base.trim())
                .map(|caps| caps[1].to_string())
        })
        .collect()
}

/// The types the bases of the C# types of qualified name `qualified` mean:
/// for each simple name every partial part's base list names
/// ([`csharp_declared_bases`]), every C# type of the name. The walks read
/// the same answer from [`CsharpAncestors`]; this is the reading they are
/// checked against.
#[cfg(test)]
fn csharp_supertypes(qualified: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let mut bases: Vec<String> = Vec::new();
    for decl in context.get_nodes_by_qualified_name_shared(qualified) {
        if decl.language != Language::CSharp || !is_csharp_type_kind(decl.kind) {
            continue;
        }
        if let Some(facts) = context.source_facts(&decl.file_path) {
            for base in csharp_declared_bases(&facts, &decl) {
                if !bases.contains(&base) {
                    bases.push(base);
                }
            }
        }
    }
    let mut types = Vec::new();
    for base in bases {
        for t in context.get_nodes_by_name_shared(&base) {
            if t.language == Language::CSharp && is_csharp_type_kind(t.kind) {
                types.push(t.qualified_name.clone());
            }
        }
    }
    types
}

/// What the C# ancestor walks read: every C# type declaration's base list
/// ([`csharp_declared_bases`]), all in one scope, and for a base name every
/// C# type of the name.
struct CsharpAncestors<'c>(&'c dyn ResolutionContext);

impl AncestorSource for CsharpAncestors<'_> {
    fn read_heads(&self) -> Vec<TypeHead> {
        let mut heads = Vec::new();
        for kind in NodeKind::ALL
            .iter()
            .copied()
            .filter(|kind| is_csharp_type_kind(*kind))
        {
            for decl in self
                .0
                .get_nodes_by_kind_in_languages_shared(kind, &[Language::CSharp])
            {
                let writes = self
                    .0
                    .source_facts(&decl.file_path)
                    .map(|facts| csharp_declared_bases(&facts, &decl))
                    .unwrap_or_default();
                heads.push(TypeHead {
                    qualified_name: decl.qualified_name.clone(),
                    name: decl.name.clone(),
                    scope: String::new(),
                    writes,
                });
            }
        }
        heads
    }

    fn read_namesakes(&self, name: &str) -> Namesakes {
        Namesakes {
            all: self
                .0
                .get_nodes_by_name_shared(name)
                .iter()
                .filter(|t| t.language == Language::CSharp && is_csharp_type_kind(t.kind))
                .map(|t| t.qualified_name.clone())
                .collect(),
            parts: HashMap::new(),
        }
    }

    fn read_scope(&self, _scope: &str, _each: &mut dyn FnMut(&str)) {}

    fn read_part_keys(&self, _scope: &str, _types: &[&str], _each: &mut dyn FnMut(&str)) {}
}

/// Whether the C# types `qualified` derives from, through every partial
/// part and base, all the way up, include one named `name` (upstream #3188
/// `csharpAncestorNames`): one walk up
/// ([`crate::name_matcher::ancestors_include`]) on the C# tables.
#[cfg(test)]
fn csharp_ancestors_include(qualified: &str, name: &str, context: &dyn ResolutionContext) -> bool {
    crate::name_matcher::ancestors_include(
        &context.csharp_tables().ancestors,
        &CsharpAncestors(context),
        qualified,
        name,
    )
}

/// A bare C# name's reference site, read once for every candidate it is
/// judged against as a nested type (upstream #2220
/// `isCsharpNestedTypeInScope`).
pub(crate) struct CsharpNestedSite<'r> {
    reference: &'r RefView,
    /// The C# types around the reference.
    enclosing: OnceCell<Vec<Arc<Node>>>,
    /// The pass's C# tables, read once for the site.
    tables: OnceCell<Arc<CsharpTables>>,
    /// The walk up from the types around the reference, begun on the first
    /// written name asked ([`Self::derives_from`]).
    walk: RefCell<Option<AncestorWalk>>,
}

impl<'r> CsharpNestedSite<'r> {
    pub(crate) fn new(reference: &'r RefView) -> Self {
        Self {
            reference,
            enclosing: OnceCell::new(),
            tables: OnceCell::new(),
            walk: RefCell::new(None),
        }
    }

    /// Whether the bare name can reach `n` as a nested type: only from
    /// inside the type declaring it (any partial part, any depth) or a class
    /// deriving from it.
    pub(crate) fn reaches(&self, n: &Node, context: &dyn ResolutionContext) -> bool {
        let Some(owner) = csharp_owner_name(&n.qualified_name) else {
            return true;
        };
        let Some(owner_type) = context
            .get_nodes_in_file_shared(&n.file_path)
            .into_iter()
            .find(|p| is_csharp_owner_type(p, owner))
        else {
            // Declared in a namespace, not a type.
            return true;
        };
        let nested = format!("{owner}::");
        if self
            .enclosing(context)
            .iter()
            .any(|p| p.qualified_name == owner || p.qualified_name.starts_with(&nested))
        {
            return true;
        }
        self.derives_from(&owner_type.name, context)
    }

    fn enclosing(&self, context: &dyn ResolutionContext) -> &[Arc<Node>] {
        self.enclosing.get_or_init(|| {
            context
                .get_nodes_in_file_shared(&self.reference.file_path)
                .into_iter()
                .filter(|p| {
                    is_csharp_type_kind(p.kind)
                        && p.start_line <= self.reference.line
                        && p.end_line >= self.reference.line
                })
                .collect()
        })
    }

    /// Whether a type around the reference derives from one named `name`,
    /// all the way up: never when no base list names it; else the site walks
    /// up from the types around it, only as far as the name, and goes on
    /// from there for the next ([`AncestorWalk::reaches`]).
    fn derives_from(&self, name: &str, context: &dyn ResolutionContext) -> bool {
        let tables = self.tables.get_or_init(|| context.csharp_tables());
        let source = CsharpAncestors(context);
        if !tables.ancestors.is_written(&source, name) {
            return false;
        }
        let mut walk = self.walk.borrow_mut();
        let walk = walk.get_or_insert_with(|| {
            tables.ancestors.walk(
                &source,
                self.enclosing(context)
                    .iter()
                    .map(|p| p.qualified_name.as_str()),
                std::iter::empty(),
            )
        });
        walk.reaches(&tables.ancestors, &source, name)
    }
}

/// Whether a bare C# name can reach `n` as a nested type (upstream #2220
/// `isCsharpNestedTypeInScope`); [`CsharpNestedSite::reaches`] for one
/// candidate.
pub(crate) fn is_csharp_nested_type_in_scope(
    n: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    CsharpNestedSite::new(reference).reaches(n, context)
}

/// The types a C# file sees through static usings (upstream #2151
/// `csharpStaticUsings`): its own `using static`s, every file's `global using
/// static`, and the `<Using … Static="true"/>` of the project files above it,
/// by their last segment.
pub(crate) fn csharp_static_usings(
    file: &str,
    context: &dyn ResolutionContext,
) -> Arc<HashSet<String>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .static_usings
        .lock()
        .ok()
        .and_then(|memo| memo.get(file).cloned())
    {
        return hit;
    }
    let mut owners = csharp_project_static_usings(dirname(file), context)
        .as_ref()
        .clone();
    if let Some(facts) = context.source_facts(file) {
        owners.extend(
            file_static_usings(facts.source())
                .iter()
                .map(|name| last_segment(name).to_string()),
        );
    }
    let owners = Arc::new(owners);
    if let Ok(mut memo) = tables.static_usings.lock() {
        memo.insert(file.to_string(), Arc::clone(&owners));
    }
    owners
}

/// The static usings that apply to every file under `dir` (upstream
/// `csharpProjectStaticUsings`): every `global using static` of the
/// repository, and the `<Using … Static="true"/>` of the project files on the
/// way down to `dir`.
fn csharp_project_static_usings(
    dir: &str,
    context: &dyn ResolutionContext,
) -> Arc<HashSet<String>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .project_static_usings
        .lock()
        .ok()
        .and_then(|memo| memo.get(dir).cloned())
    {
        return hit;
    }
    let root = is_root_dir(dir);
    let mut owners: HashSet<String> = if root {
        let mut owners = HashSet::new();
        for file in context.get_all_files_shared().iter() {
            if !file.ends_with(".cs") {
                continue;
            }
            let Some(facts) = context.source_facts(file) else {
                continue;
            };
            if !facts.source().contains("global using static") {
                continue;
            }
            owners.extend(
                global_static_usings(facts.source())
                    .iter()
                    .map(|name| last_segment(name).to_string()),
            );
        }
        owners
    } else {
        csharp_project_static_usings(dirname(dir), context)
            .as_ref()
            .clone()
    };
    for entry in project_files(dir, context) {
        let relative = if root {
            entry
        } else {
            format!("{dir}/{entry}")
        };
        let Some(text) = context.read_file_shared(&relative) else {
            continue;
        };
        owners.extend(
            project_file_static_usings(&text)
                .iter()
                .map(|name| last_segment(name).to_string()),
        );
    }
    let owners = Arc::new(owners);
    if let Ok(mut memo) = tables.project_static_usings.lock() {
        memo.insert(dir.to_string(), Arc::clone(&owners));
    }
    owners
}

/// The simple names one C# type declaration derives from as upstream #2151's
/// `csharpSupertypesOf` reads them: its head (up to nine lines, to the first
/// `{`) with everything inside `<…>` and `(…)` dropped, the list after
/// `Name :` up to a `where`, each dotted name by its last segment.
pub fn csharp_declared_supers(
    facts: &crate::source_facts::SourceFacts,
    decl: &Node,
) -> Vec<String> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    let Ok(start) = usize::try_from(decl.start_line) else {
        return Vec::new();
    };
    let from = start.saturating_sub(1);
    let to = (start + 8).min(facts.line_count());
    let head = if from < to {
        facts.join_lines(from, to, " ")
    } else {
        String::new()
    };
    let head = &head[..head.find('{').unwrap_or(head.len())];
    let mut depth = 0usize;
    let mut flat = String::new();
    for ch in head.chars() {
        match ch {
            '<' | '(' => depth += 1,
            '>' | ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => flat.push(ch),
            _ => {}
        }
    }
    // JavaScript's `.` stops at a line terminator.
    let Ok(list) = Regex::new(&format!(
        r"(?-u:\b){}{}*:{}*([^\n\r\x{{2028}}\x{{2029}}]*?)(?:(?-u:\b)where(?-u:\b)|$)",
        regex::escape(&decl.name),
        JS_SPACE,
        JS_SPACE
    )) else {
        return Vec::new();
    };
    let bases = list
        .captures(&flat)
        .and_then(|caps| caps.get(1).map(|m| m.as_str().to_string()))
        .unwrap_or_default();
    let name = NAME.get_or_init(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_.]*").expect("base name"));
    name.find_iter(&bases)
        .map(|m| last_segment(m.as_str()).to_string())
        .collect()
}

/// [`csharp_declared_supers`] of `decl` in its file, read once per pass.
pub(crate) fn csharp_declaration_supers(
    decl: &Node,
    context: &dyn ResolutionContext,
) -> Arc<Vec<String>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .declaration_supers
        .lock()
        .ok()
        .and_then(|memo| memo.get(&decl.id).cloned())
    {
        return hit;
    }
    let supers = Arc::new(
        context
            .source_facts(&decl.file_path)
            .map(|facts| csharp_declared_supers(&facts, decl))
            .unwrap_or_default(),
    );
    if let Ok(mut memo) = tables.declaration_supers.lock() {
        memo.insert(decl.id.clone(), Arc::clone(&supers));
    }
    supers
}

/// The bases every C# declaration named `type_name` lists, by #2151's
/// reader (upstream `csharpSupertypesOf`), once per pass.
pub(crate) fn csharp_supertypes_of(
    type_name: &str,
    context: &dyn ResolutionContext,
) -> Arc<Vec<String>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .supertypes
        .lock()
        .ok()
        .and_then(|memo| memo.get(type_name).cloned())
    {
        return hit;
    }
    let mut names = Vec::new();
    for decl in context.get_nodes_by_name_shared(type_name) {
        if decl.language != Language::CSharp || !is_csharp_type_kind(decl.kind) {
            continue;
        }
        if let Some(facts) = context.source_facts(&decl.file_path) {
            names.extend(csharp_declared_supers(&facts, &decl));
        }
    }
    let names = Arc::new(names);
    if let Ok(mut memo) = tables.supertypes.lock() {
        memo.insert(type_name.to_string(), Arc::clone(&names));
    }
    names
}

/// A bare C# name: a `calls` or `references` reference named like
/// `^[A-Za-z_]\w*$` (upstream #2151 `csharpBare`).
pub(crate) fn is_csharp_bare_name(reference: &RefView) -> bool {
    reference.language == Language::CSharp
        && matches!(
            reference.reference_kind,
            EdgeKind::Calls | EdgeKind::References
        )
        && is_simple_identifier(&reference.reference_name)
}

/// Whether a bare C# name, whose line shows no receiver, can mean `n`
/// (upstream #2151 `isCsharpMemberInScope`): a member only of the types
/// around the name (outer types included), of the bases their heads list
/// (every partial declaration, by name, at most 40 types), or of a type a
/// static using brings in. A name outside every type is not judged, nor is
/// anything but a member (no `event` kind here).
pub(crate) fn is_csharp_member_in_scope(
    n: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if !matches!(
        n.kind,
        NodeKind::Method
            | NodeKind::Property
            | NodeKind::Field
            | NodeKind::EnumMember
            | NodeKind::Constant
    ) {
        return true;
    }
    let Some(owner) = member_owner(n) else {
        return true;
    };
    if csharp_static_usings(&reference.file_path, context).contains(owner) {
        return true;
    }
    // No type around the name: its declaration was not recovered.
    csharp_types_around(reference, context, owner) != Some(false)
}

/// What a line holds before an `event` keyword, `before`, from the start
/// of the declaration the keyword is in: past the last `;`, `{` or `}`
/// outside string and character literals and brackets, its attribute lists
/// skipped, trimmed.
fn event_declaration_prefix(before: &str) -> &str {
    let bytes = before.as_bytes();
    let mut depth = 0usize;
    let mut cut = 0usize;
    let mut at = 0usize;
    while at < bytes.len() {
        match bytes[at] {
            b'"' | b'\'' => {
                at = past_literal(bytes, at);
                continue;
            }
            b'[' | b'(' => depth += 1,
            b']' | b')' => depth = depth.saturating_sub(1),
            b';' | b'{' | b'}' if depth == 0 => cut = at + 1,
            _ => {}
        }
        at += 1;
    }
    let mut prefix = before[cut..].trim();
    while prefix.starts_with('[') {
        let bytes = prefix.as_bytes();
        let mut depth = 0usize;
        let mut at = 0usize;
        let mut end = None;
        while at < bytes.len() {
            match bytes[at] {
                b'"' | b'\'' => {
                    at = past_literal(bytes, at);
                    continue;
                }
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at + 1);
                        break;
                    }
                }
                _ => {}
            }
            at += 1;
        }
        let Some(end) = end else {
            break;
        };
        prefix = prefix[end..].trim_start();
    }
    prefix
}

/// The offset past the string or character literal opening at `at` (a
/// `"` or `'`): a regular one ends at its first unescaped quote, a
/// verbatim one (`@"`, `$@"`, `@$"`) at a quote not doubled, a raw one
/// (`"""`) at as many quotes as open it; the end of `bytes` when it does
/// not end on the line.
fn past_literal(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    if quote == b'\'' {
        let mut end = at + 1;
        while end < bytes.len() {
            match bytes[end] {
                b'\\' => end += 2,
                b'\'' => return end + 1,
                _ => end += 1,
            }
        }
        return bytes.len();
    }
    let run = bytes[at..].iter().take_while(|&&b| b == b'"').count();
    if run >= 3 {
        let mut end = at + run;
        while end < bytes.len() {
            let closing = bytes[end..].iter().take_while(|&&b| b == b'"').count();
            if closing >= run {
                return end + closing;
            }
            end += closing.max(1);
        }
        return bytes.len();
    }
    if run == 2 {
        return at + 2;
    }
    let verbatim = at > 0
        && (bytes[at - 1] == b'@' || (at > 1 && bytes[at - 1] == b'$' && bytes[at - 2] == b'@'));
    let mut end = at + 1;
    while end < bytes.len() {
        match bytes[end] {
            b'\\' if !verbatim => end += 2,
            b'"' if verbatim && bytes.get(end + 1) == Some(&b'"') => end += 2,
            b'"' => return end + 1,
            _ => end += 1,
        }
    }
    bytes.len()
}

/// The events `text` declares (`public event Action Fired;`, `event
/// EventHandler<T> A, B;`, `event Action Fire { add {} remove {} }`), each
/// by the 1-based line of its keyword and its name. An event has no node,
/// and a member named like it hides its bases' methods of the name (C#
/// member lookup). `text` has its comments blanked, offsets kept; a
/// declaration is one whose keyword follows only modifiers (C# 14's
/// `partial` too) and attributes since the last `;`, `{` or `}` of its
/// line outside strings, characters and brackets, or its line's start: a
/// second event on a line and an event in a type body written on one line
/// are declarations, and an attribute's string holding `;` (`[Obsolete("a;
/// b")]`) is skipped whole.
pub fn csharp_declared_events(text: &str) -> Vec<(i64, String)> {
    const MODIFIERS: [&str; 15] = [
        "public",
        "private",
        "protected",
        "internal",
        "static",
        "virtual",
        "override",
        "abstract",
        "sealed",
        "new",
        "extern",
        "readonly",
        "unsafe",
        "required",
        "partial",
    ];
    let mut out = Vec::new();
    if !text.contains("event") {
        return out;
    }
    let bytes = text.as_bytes();
    let mut line = 1i64;
    let mut line_start = 0usize;
    let mut at = 0usize;
    while let Some(found) = text[at..].find("event") {
        let start = at + found;
        for (offset, byte) in bytes[at..start].iter().enumerate() {
            if *byte == b'\n' {
                line += 1;
                line_start = at + offset + 1;
            }
        }
        at = start + "event".len();
        let before = bytes[..start].last().copied();
        let after = bytes.get(at).copied();
        if before.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'.'))
            || !after.is_some_and(|b| b == b' ' || b == b'\t' || b == b'\r' || b == b'\n')
        {
            continue;
        }
        let prefix = event_declaration_prefix(&text[line_start..start]);
        if !prefix
            .split_whitespace()
            .all(|word| MODIFIERS.contains(&word))
        {
            continue;
        }
        let mut depth = 0usize;
        let mut declarators = String::new();
        for ch in text[at..].chars() {
            match ch {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth = depth.saturating_sub(1),
                ';' | '{' | '=' if depth == 0 => break,
                _ if depth == 0 => declarators.push(ch),
                _ => {}
            }
        }
        for (index, chunk) in declarators.split(',').enumerate() {
            let words: Vec<&str> = chunk.split_whitespace().collect();
            let name = match (index, words.as_slice()) {
                (0, [_, .., name]) => *name,
                (0, _) => break,
                (_, [name]) => *name,
                _ => break,
            };
            if is_simple_identifier(name) {
                out.push((line, name.to_string()));
            }
        }
    }
    out
}

/// What a C# member's declaration writes before its name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CsharpMemberHead {
    /// It implements an interface member explicitly (`void IFoo.Run()`,
    /// `int IA.Level`): no member of its type by its name.
    pub explicit: bool,
}

/// What `n`'s declaration writes before its name, read from `facts` at its
/// start: its attributes skipped, at most eight lines, up to the first
/// occurrence of its name followed by `(`, `<`, `{`, `=` or `;` ahead of
/// the first `{`, `;` or `=>` outside parentheses and brackets, where a
/// declaration's head ends. Nothing when no such occurrence is found.
pub fn csharp_member_head_in(
    facts: &crate::source_facts::SourceFacts,
    n: &Node,
) -> CsharpMemberHead {
    let Some(first) = usize::try_from(n.start_line)
        .ok()
        .and_then(|line| line.checked_sub(1))
    else {
        return CsharpMemberHead::default();
    };
    let mut text = String::new();
    for index in first..first + 8 {
        let Some(line) = facts.raw_line(index) else {
            break;
        };
        let line = line.trim_end_matches('\r');
        let line = if index == first {
            usize::try_from(n.start_column)
                .ok()
                .and_then(|col| line.get(col..))
                .unwrap_or(line)
        } else {
            line
        };
        text.push_str(line);
        text.push('\n');
    }
    let mut rest = text.as_str();
    loop {
        rest = rest.trim_start();
        let Some(inner) = rest.strip_prefix('[') else {
            break;
        };
        let mut depth = 1usize;
        let mut end = None;
        for (at, ch) in inner.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            return CsharpMemberHead::default();
        };
        rest = &inner[end..];
    }
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '@';
    let head_end = {
        let bytes = rest.as_bytes();
        let mut depth = 0usize;
        let mut end = rest.len();
        for (at, &b) in bytes.iter().enumerate() {
            match b {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth = depth.saturating_sub(1),
                b'{' | b';' if depth == 0 => {
                    end = at;
                    break;
                }
                b'=' if depth == 0 && bytes.get(at + 1) == Some(&b'>') => {
                    end = at;
                    break;
                }
                _ => {}
            }
        }
        end
    };
    let mut from = 0;
    while let Some(found) = rest[from..].find(n.name.as_str()) {
        let at = from + found;
        if at >= head_end {
            break;
        }
        let end = at + n.name.len();
        from = at + n.name.chars().next().map_or(1, char::len_utf8);
        if rest[..at].chars().next_back().is_some_and(word)
            || rest[end..].chars().next().is_some_and(word)
        {
            continue;
        }
        if !rest[end..]
            .trim_start()
            .starts_with(['(', '<', '{', '=', ';'])
        {
            continue;
        }
        let head = &rest[..at];
        return CsharpMemberHead {
            explicit: head.trim_end().ends_with('.'),
        };
    }
    CsharpMemberHead::default()
}

/// [`csharp_member_head_in`] of `n` in its file, read once per pass.
pub(crate) fn csharp_member_head(n: &Node, context: &dyn ResolutionContext) -> CsharpMemberHead {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .member_heads
        .lock()
        .ok()
        .and_then(|memo| memo.get(&n.id).copied())
    {
        return hit;
    }
    let head = context
        .source_facts(&n.file_path)
        .map(|facts| csharp_member_head_in(&facts, n))
        .unwrap_or_default();
    if let Ok(mut memo) = tables.member_heads.lock() {
        memo.insert(n.id.clone(), head);
    }
    head
}

/// The qualified names of the C# types declaring a member name by name
/// (explicit interface implementations left out): as a method, and as a
/// property, field or constant.
#[derive(Debug, Default)]
pub(crate) struct CsharpMemberOwners {
    pub(crate) methods: HashSet<String>,
    pub(crate) values: HashSet<String>,
}

/// The [`CsharpMemberOwners`] `compute` reads of the nodes named `member`,
/// computed once per pass.
pub(crate) fn csharp_member_owners(
    member: &str,
    context: &dyn ResolutionContext,
    compute: impl FnOnce(&[Arc<Node>]) -> CsharpMemberOwners,
) -> Arc<CsharpMemberOwners> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .member_owners
        .lock()
        .ok()
        .and_then(|memo| memo.get(member).cloned())
    {
        return hit;
    }
    let owners = Arc::new(compute(&context.get_nodes_by_name_shared(member)));
    if let Ok(mut memo) = tables.member_owners.lock() {
        memo.insert(member.to_string(), Arc::clone(&owners));
    }
    owners
}

/// The parameters a C# method declares, as an overload is told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CsharpParameters {
    /// Each parameter's type as written, with its modifiers (`ref int`,
    /// `params object[]`, `this Type`): its attributes, its name and its
    /// default left out, whitespace runs collapsed.
    pub(crate) types: Vec<String>,
    /// The fewest arguments a call passes it.
    pub(crate) min: usize,
    /// The most, `None` with a `params` parameter.
    pub(crate) max: Option<usize>,
}

impl CsharpParameters {
    /// The parameters of the list `list` (what the parentheses after a
    /// method's name hold).
    pub(crate) fn of_list(list: &str) -> Self {
        let params: Vec<String> = crate::overloads::split_top_level(list)
            .into_iter()
            .filter(|param| !param.is_empty())
            .collect();
        let min = params
            .iter()
            .filter(|param| !param.contains('=') && !crate::overloads::is_pack(param))
            .count();
        let max =
            (!params.iter().any(|param| crate::overloads::is_pack(param))).then_some(params.len());
        let types = params.iter().map(|param| parameter_type(param)).collect();
        Self { types, min, max }
    }

    /// Whether a call passing `count` arguments can be to it.
    pub(crate) fn takes(&self, count: usize) -> bool {
        count >= self.min && self.max.is_none_or(|max| count <= max)
    }
}

/// A declared parameter's type with its modifiers: attributes skipped,
/// what follows its `=` and its last word (the name) dropped, whitespace
/// runs collapsed.
fn parameter_type(param: &str) -> String {
    let mut rest = param.trim();
    while let Some(inner) = rest.strip_prefix('[') {
        let mut depth = 1usize;
        let mut end = None;
        for (at, ch) in inner.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(at + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            break;
        };
        rest = inner[end..].trim_start();
    }
    let declared = rest.split('=').next().unwrap_or(rest).trim_end();
    let written = declared
        .rsplit_once(char::is_whitespace)
        .map_or(declared, |(written, _name)| written);
    written.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The parameters C# method `n` declares, read from the parentheses after
/// its name at its declaration once per pass, or `None` when they are not
/// found there.
pub(crate) fn csharp_parameters(
    n: &Node,
    context: &dyn ResolutionContext,
) -> Option<Arc<CsharpParameters>> {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .parameters
        .lock()
        .ok()
        .and_then(|memo| memo.get(&n.id).cloned())
    {
        return hit;
    }
    let parameters =
        crate::overloads::paren_list_after(&n.file_path, n.start_line, 0, &n.name, context)
            .map(|list| Arc::new(CsharpParameters::of_list(&list)));
    if let Ok(mut memo) = tables.parameters.lock() {
        memo.insert(n.id.clone(), parameters.clone());
    }
    parameters
}

/// The innermost C# type of `nodes` whose lines hold `line`.
fn innermost_type_at(nodes: &[Arc<Node>], line: i64) -> Option<&Arc<Node>> {
    nodes
        .iter()
        .filter(|t| {
            t.language == Language::CSharp
                && is_csharp_type_kind(t.kind)
                && t.start_line <= line
                && t.end_line >= line
        })
        .max_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        })
}

/// The events `file`'s C# types declare, each as its type's node id and its
/// name, read once per file and pass.
fn csharp_file_events(file: &str, context: &dyn ResolutionContext) -> FileEvents {
    let tables = context.csharp_tables();
    if let Some(hit) = tables
        .events
        .lock()
        .ok()
        .and_then(|memo| memo.get(file).cloned())
    {
        return hit;
    }
    let mut events = HashSet::new();
    if let Some(facts) = context.source_facts(file)
        && may_declare_an_event(facts.source())
    {
        let text = crate::strip_comments::strip_java_comments_keeping_offsets(facts.source());
        let declared = csharp_declared_events(&text);
        if !declared.is_empty() {
            let nodes = context.get_nodes_in_file_shared(file);
            for (line, name) in declared {
                if let Some(owner) = innermost_type_at(&nodes, line) {
                    events.insert((owner.id.clone(), name));
                }
            }
        }
    }
    let events = Arc::new(events);
    if let Ok(mut memo) = tables.events.lock() {
        memo.insert(file.to_string(), Arc::clone(&events));
    }
    events
}

/// Whether `source` writes the word `event` where [`csharp_declared_events`]
/// can read a declaration of it once comments are blanked: after no word
/// character, `@` or `.`, and before whitespace or a comment's `/`. A
/// necessary condition only, read on the text as written, so a file that
/// fails it is not blanked.
fn may_declare_an_event(source: &str) -> bool {
    let bytes = source.as_bytes();
    crate::name_matcher::occurrences(source, "event").any(|at| {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(at + "event".len()).copied();
        !before.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'.'))
            && after.is_some_and(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'/'))
    })
}

/// Whether the C# type declaration `decl` declares an event `member`.
pub(crate) fn csharp_declares_event(
    decl: &Node,
    member: &str,
    context: &dyn ResolutionContext,
) -> bool {
    csharp_file_events(&decl.file_path, context)
        .iter()
        .any(|(owner, name)| owner == &decl.id && name == member)
}

/// Whether `n` is a C# member that is no method a member lookup can stop
/// at: a property, field or constant (an event has no node,
/// [`csharp_declared_events`]).
pub(crate) fn is_csharp_value_member(n: &Node) -> bool {
    n.language == Language::CSharp
        && matches!(
            n.kind,
            NodeKind::Property | NodeKind::Field | NodeKind::Constant
        )
}

/// The simple name of the type a C# member `n` is declared in: the last
/// segment of what comes before its last `::`.
pub(crate) fn member_owner(n: &Node) -> Option<&str> {
    let owner = csharp_owner_name(&n.qualified_name)?;
    Some(last_segment(owner.rsplit("::").next().unwrap_or(owner)))
}

/// The C# types declared around `reference` in its file, outer ones
/// included.
fn csharp_types_around_names(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    context
        .get_nodes_in_file_shared(&reference.file_path)
        .into_iter()
        .filter(|t| {
            is_csharp_type_kind(t.kind)
                && t.start_line <= reference.line
                && t.end_line >= reference.line
        })
        .collect()
}

/// The innermost C# type declared around `reference`: of those around it,
/// the last to start.
pub(crate) fn innermost_csharp_type_around(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Arc<Node>> {
    csharp_types_around_names(reference, context)
        .into_iter()
        .max_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        })
}

/// Whether the C# type named `owner` is one written around `reference` (an
/// enclosing type, outer ones included) or a base of theirs (upstream
/// #3388 `csharpTypesAround`): the types whose members a bare name, or one
/// after `this.` or `base.`, reaches. `None` when no type declaration
/// around the reference was recovered, so there is nothing to judge by.
pub(crate) fn csharp_types_around(
    reference: &RefView,
    context: &dyn ResolutionContext,
    owner: &str,
) -> Option<bool> {
    let around = csharp_types_around_names(reference, context);
    if around.is_empty() {
        return None;
    }
    Some(reaches_csharp_owner(
        around.iter().map(|t| t.name.clone()),
        owner,
        context,
    ))
}

/// The names [`csharp_types_around`] reaches from `reference`, walked once
/// for every owner asked: `None` when no type declaration around the
/// reference was recovered.
pub(crate) fn csharp_types_around_reached(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<HashSet<String>> {
    let around = csharp_types_around_names(reference, context);
    if around.is_empty() {
        return None;
    }
    Some(reached_csharp_types(
        around.iter().map(|t| t.name.clone()),
        context,
    ))
}

/// Every name [`reaches_csharp_owner`] would pop from `starts`: the first 40
/// distinct names of the walk, in which an owner is reached exactly when it
/// is among them.
pub(crate) fn reached_csharp_types(
    starts: impl IntoIterator<Item = String>,
    context: &dyn ResolutionContext,
) -> HashSet<String> {
    let mut queue: VecDeque<String> = starts.into_iter().collect();
    let mut seen: HashSet<String> = HashSet::new();
    while seen.len() < 40 {
        let Some(name) = queue.pop_front() else {
            break;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        queue.extend(csharp_supertypes_of(&name, context).iter().cloned());
    }
    seen
}

/// Whether `owner` is one of `starts` or a base their heads list, walked
/// breadth first through every partial declaration by name, at most 40
/// types (upstream #2151).
fn reaches_csharp_owner(
    starts: impl IntoIterator<Item = String>,
    owner: &str,
    context: &dyn ResolutionContext,
) -> bool {
    let mut queue: VecDeque<String> = starts.into_iter().collect();
    let mut seen: HashSet<String> = HashSet::new();
    while seen.len() < 40 {
        let Some(name) = queue.pop_front() else {
            break;
        };
        if !seen.insert(name.clone()) {
            continue;
        }
        if name == owner {
            return true;
        }
        queue.extend(csharp_supertypes_of(&name, context).iter().cloned());
    }
    false
}

/// The C# visibility rule of exact matching and of the cross-file veto
/// (upstream #2216, #2220): a C# type, by a bare C# name.
pub(crate) fn is_csharp_bare_type_candidate(n: &Node, reference: &RefView) -> bool {
    reference.language == Language::CSharp
        && n.language == Language::CSharp
        && is_csharp_type_kind(n.kind)
        && is_simple_identifier(&reference.reference_name)
}

/// The `project_metadata` key prefix of a C# file's surface row.
pub const SURFACE_ROW_KEY_PREFIX: &str = "csharp_surface:";

/// The `project_metadata` key of `file_path`'s surface row.
pub fn surface_row_key(file_path: &str) -> String {
    format!("{SURFACE_ROW_KEY_PREFIX}{file_path}")
}

/// A C# type declaration's head as the two hierarchy walks read it: the
/// declaration's name and qualified name, the bases the ancestor memo reads
/// ([`csharp_declared_bases`], #2220) and those [`csharp_supertypes_of`] reads
/// (#2151).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CsharpHead {
    pub name: String,
    pub qualified_name: String,
    pub bases: Vec<String>,
    pub supers: Vec<String>,
}

/// A C# method as another file's call reads it: its name and the type it
/// is declared to return (upstream #3388), `None` for `void`, a keyword or
/// an array type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CsharpMethod {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<String>,
}

/// What other files' C# resolution reads of one C# file, by the readers
/// resolution uses: the namespaces its `global using`s import and the types
/// its `global using static`s name (each sorted), the heads of its type
/// declarations that list a base to either reader (node order), its
/// methods with their return types (sorted): a call through `this.`,
/// `base.`, a typed receiver, a method group or a call's result waits for
/// a method of its name, and reads what it returns; and the qualified names
/// of its properties, fields, constants and events (sorted), which hide
/// their bases' methods of the name from a method group. An explicit
/// interface implementation is no member by its name and is left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsharpSurface {
    pub globals: Vec<String>,
    pub global_statics: Vec<String>,
    pub heads: Vec<CsharpHead>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<CsharpMethod>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

impl CsharpSurface {
    /// The row of the C# file whose text is `source` and whose nodes are
    /// `nodes`.
    pub fn of(source: &str, nodes: &[Node]) -> Self {
        let facts = crate::source_facts::SourceFacts::new(Arc::from(source));
        let mut ordered: Vec<&Node> = nodes
            .iter()
            .filter(|node| node.language == Language::CSharp && is_csharp_type_kind(node.kind))
            .collect();
        ordered.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let heads = ordered
            .into_iter()
            .filter_map(|node| {
                let bases = csharp_declared_bases(&facts, node);
                let supers = csharp_declared_supers(&facts, node);
                (!bases.is_empty() || !supers.is_empty()).then(|| CsharpHead {
                    name: node.name.clone(),
                    qualified_name: node.qualified_name.clone(),
                    bases,
                    supers,
                })
            })
            .collect();
        let globals: BTreeSet<String> = if source.contains("global using") {
            global_usings(source).into_iter().collect()
        } else {
            BTreeSet::new()
        };
        let global_statics: BTreeSet<String> = if source.contains("global using static") {
            global_static_usings(source).into_iter().collect()
        } else {
            BTreeSet::new()
        };
        let mut methods: Vec<CsharpMethod> = nodes
            .iter()
            .filter(|node| node.language == Language::CSharp && node.kind == NodeKind::Method)
            .filter(|node| !csharp_member_head_in(&facts, node).explicit)
            .map(|node| CsharpMethod {
                name: node.name.clone(),
                returns: node
                    .return_type
                    .clone()
                    .filter(|returns| !returns.is_empty()),
            })
            .collect();
        methods.sort();
        let mut values: BTreeSet<String> = nodes
            .iter()
            .filter(|node| is_csharp_value_member(node))
            .filter(|node| !csharp_member_head_in(&facts, node).explicit)
            .map(|node| node.qualified_name.clone())
            .collect();
        if source.contains("event") {
            let text = crate::strip_comments::strip_java_comments_keeping_offsets(source);
            let declared = csharp_declared_events(&text);
            if !declared.is_empty() {
                let types: Vec<Arc<Node>> = nodes
                    .iter()
                    .filter(|node| is_csharp_type_kind(node.kind))
                    .cloned()
                    .map(Arc::new)
                    .collect();
                for (line, name) in declared {
                    if let Some(owner) = innermost_type_at(&types, line) {
                        values.insert(format!("{}::{name}", owner.qualified_name));
                    }
                }
            }
        }
        Self {
            globals: globals.into_iter().collect(),
            global_statics: global_statics.into_iter().collect(),
            heads,
            methods,
            values: values.into_iter().collect(),
        }
    }

    /// No fact: no row records it.
    pub fn is_empty(&self) -> bool {
        self.globals.is_empty()
            && self.global_statics.is_empty()
            && self.heads.is_empty()
            && self.methods.is_empty()
            && self.values.is_empty()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("C# surface row encodes")
    }

    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }
}

/// The type a C# declaration named `qualified_name` is nested in, by its
/// qualified name: what comes before its last `::` (`None` at the top).
pub fn csharp_owner_name(qualified_name: &str) -> Option<&str> {
    qualified_name.rfind("::").map(|cut| &qualified_name[..cut])
}

/// Whether `candidate` is the C# type a nested declaration's owner name
/// `owner` names (upstream `isCsharpNestedTypeInScope`'s `ownerType`).
pub fn is_csharp_owner_type(candidate: &Node, owner: &str) -> bool {
    is_csharp_type_kind(candidate.kind) && candidate.qualified_name == owner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csharp_project_inputs_list_each_folder_up_from_a_file() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cg-csharp-inputs-{nanos}"));
        std::fs::create_dir_all(root.join("App/src")).unwrap();
        std::fs::write(root.join("Directory.Build.props"), "<Project />").unwrap();
        std::fs::write(root.join("README.md"), "app\n").unwrap();
        std::fs::write(root.join("App/App.CSPROJ"), "<Project />").unwrap();
        std::fs::write(root.join("App/src/Program.cs"), "class Program {}\n").unwrap();
        let (listings, project_files) =
            csharp_project_inputs(&root, &["App/src/Program.cs".to_string()]);
        assert_eq!(
            listings,
            [
                (".".to_string(), vec!["Directory.Build.props".to_string()]),
                ("App".to_string(), vec!["App.CSPROJ".to_string()]),
                ("App/src".to_string(), Vec::new()),
            ]
        );
        assert_eq!(project_files, ["App/App.CSPROJ", "Directory.Build.props"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn declared_events_follow_only_modifiers_and_attributes() {
        let text = "class A\n{\n    public event Action Fired;\n    [field: NonSerialized] protected virtual event EventHandler<Args, int> Moved, Done;\n    event Action Custom { add { } remove { } }\n    public static event Action? Init = null;\n    var text = \"an event was raised;\";\n    void OnEvent() { }\n    @event.Fire();\n}\n";
        assert_eq!(
            csharp_declared_events(text),
            [
                (3, "Fired".to_string()),
                (4, "Moved".to_string()),
                (4, "Done".to_string()),
                (5, "Custom".to_string()),
                (6, "Init".to_string()),
            ]
        );
        assert!(csharp_declared_events("class B { }\n").is_empty());
    }

    #[test]
    fn a_member_head_says_explicit_implementation() {
        let text = "class A : B, IA\n{\n    [Obsolete(\"x\")] [Pure]\n    public override List<M> M(int i) => null;\n    protected override\n        void Run<T>() { }\n    int IA.Level => 1;\n    void IFoo<int>.Value() { }\n    public virtual string Name { get; }\n    override public int @override() => 0;\n    public int Count;\n    [A(\"]\")]\n    public override string ToString() => \"\";\n}\n";
        let facts = crate::source_facts::SourceFacts::new(Arc::from(text));
        let member = |name: &str, line: i64, col: i64| Node {
            id: format!("method:{name}"),
            kind: NodeKind::Method,
            name: name.to_string(),
            qualified_name: format!("A::{name}"),
            file_path: "A.cs".to_string(),
            language: Language::CSharp,
            start_line: line,
            end_line: line,
            start_column: col,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        };
        let explicit = |name: &str, line: i64, col: i64| {
            csharp_member_head_in(&facts, &member(name, line, col)).explicit
        };
        assert!(!explicit("M", 3, 4));
        assert!(!explicit("Run", 5, 4));
        assert!(explicit("Level", 7, 4));
        assert!(explicit("Value", 8, 4));
        assert!(!explicit("Name", 9, 4));
        assert!(!explicit("@override", 10, 4));
        assert!(!explicit("Count", 11, 4));
        assert!(!explicit("ToString", 12, 4));
        assert!(!explicit("Missing", 9, 4));
    }

    #[test]
    fn parameters_are_told_apart_by_their_types_and_counted() {
        let of = |list: &str| CsharpParameters::of_list(list);
        assert_eq!(of("").types, Vec::<String>::new());
        assert_eq!(of("int i").types, ["int"]);
        assert_eq!(of("int  value").types, of("int i").types);
        assert_eq!(
            of("[NotNull] ref  Span<byte> s, string? name = \"a=b\"").types,
            ["ref Span<byte>", "string?"]
        );
        assert_eq!(
            of("Dictionary<string, int> map, params object[] rest").types,
            ["Dictionary<string, int>", "params object[]"]
        );
        let optional = of("int a, int b = 2");
        assert!(!optional.takes(0) && optional.takes(1) && optional.takes(2));
        assert!(!optional.takes(3));
        let variadic = of("string format, params object[] args");
        assert!(variadic.takes(1) && variadic.takes(9) && !variadic.takes(0));
    }

    #[test]
    fn declared_events_start_after_another_member_or_a_brace_on_their_line() {
        let text = "class A { public event Action X; } class B {\n    event Action Y; protected new event Action Z;\n    public new partial event Action W;\n    void F() { Raise(); } public event Action V;\n    [System.Obsolete(\"a; b\")] public new event System.Action Run;\n    [Description(\"{x}\")] public new event System.Action Go;\n    x = y; Fire(event Action U);\n}\n";
        assert_eq!(
            csharp_declared_events(text),
            [
                (1, "X".to_string()),
                (2, "Y".to_string()),
                (2, "Z".to_string()),
                (3, "W".to_string()),
                (4, "V".to_string()),
                (5, "Run".to_string()),
                (6, "Go".to_string()),
            ]
        );
    }

    #[test]
    fn an_event_declaration_starts_past_literals_and_brackets() {
        assert_eq!(event_declaration_prefix("    public new "), "public new");
        assert_eq!(event_declaration_prefix("void F() { } public "), "public");
        for before in [
            "[Obsolete(\"a; b\")] public ",
            "[A(@\"x;\"\" }\")] public ",
            "[A(\"\"\"raw; {\"\"\")] public ",
            "[A(';')] [B(\"\\\";\")] public ",
            "[A(new[] { 1 })] public ",
            "[A(\"]\")] public ",
            "F(\"[\"); public ",
            "F('['); public ",
        ] {
            assert_eq!(event_declaration_prefix(before), "public", "{before}");
        }
        assert_eq!(event_declaration_prefix("x = \"a\"; static "), "static");
    }

    #[test]
    fn usings_skip_static_and_read_aliases() {
        let text = "using System;\nusing static System.Math;\nglobal using App.Support;\nusing Task = App.Tests.Schema.Task;\n  using staticky.Lib;\nusing static;\n";
        assert_eq!(
            using_directives(text),
            [
                (None, "System".to_string()),
                (None, "App.Support".to_string()),
                (
                    Some("Task".to_string()),
                    "App.Tests.Schema.Task".to_string()
                ),
                (None, "staticky.Lib".to_string()),
            ]
        );
        assert_eq!(
            global_usings("global using Unit.Support;\nglobal using static X.Y;\n"),
            ["Unit.Support"]
        );
    }

    #[test]
    fn project_files_read_usings_and_implicit_usings() {
        let (usings, implicit) = project_file_usings(
            "<Project>\n<ItemGroup>\n<Using Include=\"App.Shared\" />\n<Using Include=\"System.Math\" Static=\"true\" />\n<using include=\"Lower.Case\"/>\n</ItemGroup>\n<PropertyGroup><ImplicitUsings>enable</ImplicitUsings></PropertyGroup>\n</Project>\n",
        );
        assert_eq!(usings, ["App.Shared", "Lower.Case"]);
        assert!(implicit);
        assert!(!project_file_usings("<ImplicitUsings>disable</ImplicitUsings>").1);
    }

    #[test]
    fn namespaces_are_read_at_line_starts() {
        assert_eq!(
            namespace_declarations(
                "namespace Alpha\n{\n}\n  namespace Beta.Inner;\nvar namespaceX = 1;\n"
            ),
            ["Alpha", "Beta.Inner"]
        );
    }

    #[test]
    fn a_byte_order_mark_is_blank_as_upstream_reads_it() {
        let text = "\u{feff}using System.Threading.Tasks;\n\u{feff}global using App.Support;\n\u{feff}namespace App.Tests\n{\n}\n";
        assert_eq!(
            using_directives(text),
            [
                (None, "System.Threading.Tasks".to_string()),
                (None, "App.Support".to_string()),
            ]
        );
        assert_eq!(global_usings(text), ["App.Support"]);
        assert_eq!(namespace_declarations(text), ["App.Tests"]);
        // U+0085 is Rust's `\s`, not JavaScript's.
        assert!(namespace_declarations("\u{85}namespace Alpha\n").is_empty());
    }

    #[test]
    fn static_usings_read_files_globals_and_project_files() {
        let text = "using static System.Math;\nglobal using static App.Execution.ExpressionBuilder;\nusing System;\n  global using static Lib.Statics ;\n";
        assert_eq!(
            file_static_usings(text),
            [
                "System.Math",
                "App.Execution.ExpressionBuilder",
                "Lib.Statics"
            ]
        );
        assert_eq!(
            global_static_usings(text),
            ["App.Execution.ExpressionBuilder", "Lib.Statics"]
        );
        assert_eq!(
            project_file_static_usings(
                "<ItemGroup>\n<Using Include=\"A.B.Builder\" Static=\"true\"/>\n<Using Include=\"A.Plain\" />\n<using include=\"A.Lower\" static=\"TRUE\" />\n</ItemGroup>\n"
            ),
            ["A.B.Builder", "A.Lower"]
        );
        assert_eq!(last_segment("A.B.Builder"), "Builder");
    }

    fn type_node(name: &str, start_line: i64) -> Node {
        Node {
            id: format!("class:{name}"),
            kind: NodeKind::Class,
            name: name.to_string(),
            qualified_name: format!("App::{name}"),
            file_path: "A.cs".to_string(),
            language: Language::CSharp,
            start_line,
            end_line: start_line + 12,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    #[test]
    fn supers_read_nine_lines_with_generics_and_arguments_dropped() {
        let source = "public class Store<T>(int seed) : Base<T>, System.IDisposable where T : class\n{\n}\npublic class Long\n\n\n\n\n\n\n    : Deep.Inner\n{\n}\npublic class Plain\n{\n}\n";
        let facts = crate::source_facts::SourceFacts::new(Arc::from(source));
        assert_eq!(
            csharp_declared_supers(&facts, &type_node("Store", 1)),
            ["Base", "IDisposable"]
        );
        assert_eq!(
            csharp_declared_supers(&facts, &type_node("Long", 4)),
            ["Inner"]
        );
        assert!(csharp_declared_supers(&facts, &type_node("Plain", 14)).is_empty());
        // The #2220 reader stops at seven lines.
        assert!(csharp_declared_bases(&facts, &type_node("Long", 4)).is_empty());
    }

    #[test]
    fn dirname_follows_posix() {
        assert_eq!(dirname("src/Lib/Guard.cs"), "src/Lib");
        assert_eq!(dirname("Program.cs"), ".");
        assert_eq!(dirname("src"), ".");
    }

    /// S1f and the walk rule: the project-file listing of a stored C# file's
    /// directories lists nothing in a directory that leaves the project root
    /// lexically, and (Linux and macOS, where a backslash is an ordinary
    /// byte) no name the index cannot store.
    #[test]
    fn project_inputs_list_nothing_outside_the_root_or_unstorable() {
        let root = std::env::temp_dir().join(format!(
            "cg-csharp-outside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = root.join("repo");
        std::fs::create_dir_all(project.join("App")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/Secret.csproj"), "<Project />").unwrap();
        std::fs::write(project.join("App/App.csproj"), "<Project />").unwrap();
        #[cfg(unix)]
        std::fs::write(project.join("App/a\\..\\b.csproj"), "<Project />").unwrap();
        let outside_file = root
            .join("outside/Secret.cs")
            .to_string_lossy()
            .into_owned();
        let (listings, project_files) = csharp_project_inputs(
            &project,
            &[
                "App/Program.cs".to_string(),
                "../outside/Secret.cs".to_string(),
                "App/../../outside/Secret.cs".to_string(),
                outside_file,
            ],
        );
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(project_files, ["App/App.csproj"], "{listings:?}");
    }

    /// The ancestor walk goes to the top, so each type of a deep chain has
    /// every type above it as an ancestor, and none has a name nothing
    /// declares. Asked from the top down, the pass reads each written name's
    /// types once and each written name's meaning once, so what it holds
    /// grows with the chain's depth, not with its square; each walk steps
    /// over the types from its start to the top once each.
    #[test]
    fn a_deep_chain_keeps_one_memo_entry_per_type_and_name() {
        const DEPTH: usize = 1000;
        let mut text = String::new();
        for level in 0..DEPTH {
            text.push_str(&format!("class L{level} : L{} {{}}\n", level + 1));
        }
        text.push_str(&format!("class L{DEPTH} {{}}\n"));
        let (root, store) = indexed_csharp("deep-chain", &text);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let top = format!("L{DEPTH}");
        for level in (0..=DEPTH).rev() {
            let qualified = format!("L{level}");
            assert_eq!(
                csharp_ancestors_include(&qualified, &top, &context),
                level < DEPTH,
                "L{level} derives from the top"
            );
            assert!(!csharp_ancestors_include(&qualified, "Nowhere", &context));
        }
        let (names, meanings) = context.csharp_tables().ancestors.entries();
        let steps = context.csharp_tables().ancestors.steps();
        let _ = std::fs::remove_dir_all(&root);
        assert!(names <= DEPTH + 1, "{names} written names' types read");
        assert!(meanings <= DEPTH + 1, "{meanings} meanings read");
        let walked: usize = (0..=DEPTH).map(|level| DEPTH + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "{steps} steps for the {walked} types the walks start from and go up to"
        );
    }

    /// Index `text` as the one C# file `All.cs` of a fresh project.
    fn indexed_csharp(tag: &str, text: &str) -> (std::path::PathBuf, codegraph_store::Store) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("cg-csharp-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(root.join("All.cs"), text).expect("write");
        let mut store = codegraph_store::Store::open(&root.join("index.db")).expect("open store");
        let result = codegraph_extract::extract_file(&root, "All.cs").expect("extract");
        store
            .upsert_file(&codegraph_core::types::FileRecord {
                path: "All.cs".to_string(),
                content_hash: "fixture".to_string(),
                language: Language::CSharp,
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

    /// A chain of `depth` classes in one file, `L{level} : L{level + 1}`
    /// each with a `Reader` reference on its line, the top class nesting
    /// `interface Reader`, then `decoys` unrelated classes `Z{decoy}`, each
    /// nesting a `Reader` of its own.
    fn deep_chain(depth: usize, decoys: usize) -> String {
        let mut text = String::new();
        for level in 0..depth {
            text.push_str(&format!(
                "class L{level} : L{} {{ Reader r() {{ return null; }} }}\n",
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
        let line = text.lines().nth(level).expect("the class's line");
        RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: i64::try_from(level + 1).expect("line"),
            column: i64::try_from(line.find("Reader").expect("the reference")).expect("column"),
            file_path: "All.cs".to_string(),
            language: Language::CSharp,
            is_function_ref: false,
            reference_subkind: None,
        }
    }

    /// Asked from the bottom of a deep chain up, whether each class can
    /// reach the `Reader` its top ancestor nests takes work that grows with
    /// the chain's depth, not with its square: the first class's walk to the
    /// top settles every class above it. Each type a walk visits reads the
    /// context (its declarations, or the pass's memo of them), so the reads
    /// count the walk's steps.
    #[test]
    fn a_name_asked_up_a_deep_chain_reads_each_type_once() {
        const DEPTH: usize = 2000;
        const READS_PER_TYPE: usize = 32;
        let text = deep_chain(DEPTH, 0);
        let (root, store) = indexed_csharp("deep-chain-up", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("L{DEPTH}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let context = crate::counted_context::CountedContext::new(&store_context);
        let bound = READS_PER_TYPE * (DEPTH + 1);
        let mut stopped = None;
        for level in 0..DEPTH {
            let reached =
                is_csharp_nested_type_in_scope(&reader, &reader_in(level, &text), &context);
            if !reached || context.reads() > bound {
                stopped = Some((level, reached, context.reads()));
                break;
            }
        }
        let steps = context.csharp_tables().ancestors.steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, reached, reads)) = stopped {
            assert!(reached, "L{level} does not reach its top ancestor's Reader");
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

    /// Asked from the bottom of a deep chain up whether each class can
    /// reach the `Reader` of an unrelated class (a different one for each,
    /// so no answer settles another), each type's declarations and base list
    /// are looked up once for the pass, and since no base list names an
    /// unrelated class, no class walks up at all.
    #[test]
    fn names_asked_up_a_deep_chain_look_each_type_up_once() {
        const DEPTH: usize = 2000;
        const LOOKUPS_PER_TYPE: usize = 32;
        let text = deep_chain(DEPTH, DEPTH);
        let (root, store) = indexed_csharp("deep-chain-decoys", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let decoys: Vec<Node> = (0..DEPTH)
            .map(|decoy| {
                store_context
                    .get_nodes_by_qualified_name(&format!("Z{decoy}::Reader"))
                    .pop()
                    .expect("the decoy's Reader")
            })
            .collect();
        let context = crate::counted_context::CountedContext::new(&store_context);
        let bound = LOOKUPS_PER_TYPE * (DEPTH + 1);
        let mut stopped = None;
        for (level, decoy) in decoys.iter().enumerate() {
            let reached = is_csharp_nested_type_in_scope(decoy, &reader_in(level, &text), &context);
            if reached || context.lookups() > bound {
                stopped = Some((level, reached, context.lookups()));
                break;
            }
        }
        let steps = context.csharp_tables().ancestors.steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some((level, reached, lookups)) = stopped {
            assert!(!reached, "L{level} reaches the unrelated Z{level}'s Reader");
            panic!(
                "asking L0 up to L{level} looked the context up {lookups} times, over {bound} for a chain of {} types",
                DEPTH + 1
            );
        }
        assert_eq!(steps, 0, "names no base list names walked up");
    }
    /// The `Reader` each decoy `Z{decoy}` of [`deep_chain`] nests.
    fn decoy_readers(decoys: usize, context: &dyn ResolutionContext) -> Vec<Node> {
        (0..decoys)
            .map(|decoy| {
                context
                    .get_nodes_by_qualified_name(&format!("Z{decoy}::Reader"))
                    .pop()
                    .expect("the decoy's Reader")
            })
            .collect()
    }

    /// Ask every class of `text`'s chain of `depth`, as one site, for the
    /// `Reader` of its top ancestor and of each of `decoys`, panicking when an
    /// answer is wrong, when the reads pass 16 per type and question, with
    /// `decoys_kept_out` when asking the decoys read anything more into the
    /// ancestor memo, or when the walks took more than two steps for each
    /// type a class goes up to (the type and its supertype).
    fn ask_up_the_chain(
        tag: &str,
        text: &str,
        (depth, decoys, types): (usize, usize, usize),
        decoys_kept_out: bool,
    ) {
        const READS_PER_STEP: usize = 16;
        let (root, store) = indexed_csharp(tag, text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name(&format!("L{depth}::Reader"))
            .pop()
            .expect("the top class's Reader");
        let decoy_readers = decoy_readers(decoys, &store_context);
        let context = crate::counted_context::CountedContext::new(&store_context);
        let questions = depth * (decoys + 1);
        let bound = READS_PER_STEP * (types + questions);
        let mut stopped = None;
        'levels: for level in 0..depth {
            let reference = reader_in(level, text);
            let site = CsharpNestedSite::new(&reference);
            if !site.reaches(&reader, &context) {
                stopped = Some(format!("L{level} does not reach its top ancestor's Reader"));
                break;
            }
            let kept = context.csharp_tables().ancestors.entries();
            for (decoy, decoy_reader) in decoy_readers.iter().enumerate() {
                if site.reaches(decoy_reader, &context) {
                    stopped = Some(format!("L{level} reaches the unrelated Z{decoy}'s Reader"));
                    break 'levels;
                }
            }
            let after = context.csharp_tables().ancestors.entries();
            if decoys_kept_out && after != kept {
                stopped = Some(format!(
                    "asking L{level} about {decoys} names no base list names changed the ancestor memo from {kept:?} to {after:?}"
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
        let steps = context.csharp_tables().ancestors.steps();
        let _ = std::fs::remove_dir_all(&root);
        if let Some(why) = stopped {
            panic!("{why}");
        }
        let walked: usize = (0..depth).map(|level| depth + 1 - level).sum();
        assert!(
            steps <= 2 * walked,
            "the walks took {steps} steps, over {} for the {walked} types they go up to",
            2 * walked
        );
    }

    /// Every class of a deep chain asks for the `Reader` of its top ancestor
    /// and for the `Reader` of each of 40 decoys that no base list names. No
    /// type's ancestors include a name no base list names, so asking one
    /// reads nothing more into the pass's ancestor memo and walks no
    /// further, and the work grows with the types and the questions, not
    /// with their product.
    ///
    /// A chain of 300 is enough: a name no base list names, walked up like the
    /// others, changes the memo at the first class whatever the depth.
    #[test]
    fn names_no_base_list_names_are_kept_out_of_the_ancestor_memo() {
        const DEPTH: usize = 300;
        const DECOYS: usize = 40;
        let text = deep_chain(DEPTH, DECOYS);
        ask_up_the_chain(
            "unwritten-decoys",
            &text,
            (DEPTH, DECOYS, DEPTH + 1 + 2 * DECOYS + 1),
            true,
        );
    }

    /// Every class of a deep chain asks for the `Reader` of its top ancestor
    /// and for the `Reader` of each of 40 inherited decoys (`Y{decoy} :
    /// Z{decoy}`), so each decoy's name is a question every class must
    /// answer. Each class walks up to the top once, whichever names it asks,
    /// so the reads grow with the types and the questions, and the walks'
    /// steps with the types each class goes up to.
    ///
    /// A chain of 300 is enough: a site walking up again for every name it is
    /// asked takes about 40 times the steps' line, as it does at any depth.
    #[test]
    fn inherited_names_asked_up_a_deep_chain_walk_each_site_up_once() {
        const DEPTH: usize = 300;
        const DECOYS: usize = 40;
        let mut text = deep_chain(DEPTH, DECOYS);
        for decoy in 0..DECOYS {
            text.push_str(&format!("class Y{decoy} : Z{decoy} {{}}\n"));
        }
        ask_up_the_chain(
            "inherited-decoys",
            &text,
            (DEPTH, DECOYS, DEPTH + 1 + 3 * DECOYS + 1),
            false,
        );
    }

    /// The namesake family in C#: `M` classes `F{i} : Base`, each nesting
    /// `Builder : Base.Builder`, so each builder's base list names every C#
    /// `Builder`; `Base.Builder : Root`, `Root : A0`, and `A0` nests a
    /// `Reader`. A `Reader` reference in `F0`'s builder reaches it (up
    /// through the family), one in `Site0 : Base` does not. The family's
    /// builders are read once, not once for every builder, so the pass holds
    /// and reads no more than a few type references for each type and each
    /// name a base list writes.
    #[test]
    fn a_namesake_family_is_read_and_held_once() {
        const MESSAGES: usize = 600;
        const HELD_PER_ITEM: usize = 6;
        const READS_PER_ITEM: usize = 16;
        let mut text = String::from(
            "interface A0 { interface Reader {} }\ninterface Root : A0 {}\nabstract class Base\n{\n    public abstract class Builder : Root {}\n}\nclass Site0 : Base { Reader r() { return null; } }\n",
        );
        for message in 0..MESSAGES {
            let body = if message == 0 {
                "        Reader r() { return null; }\n"
            } else {
                ""
            };
            text.push_str(&format!(
                "class F{message} : Base\n{{\n    public class Builder : Base.Builder\n    {{\n{body}    }}\n}}\n"
            ));
        }
        let (root, store) = indexed_csharp("namesake-family", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("A0::Reader")
            .pop()
            .expect("A0's Reader");
        let site = |line: usize| {
            let written = text.lines().nth(line - 1).expect("the line");
            RefView {
                row_id: None,
                from_node_id: String::new(),
                reference_name: "Reader".to_string(),
                reference_kind: EdgeKind::References,
                line: i64::try_from(line).expect("line"),
                column: i64::try_from(written.find("Reader").expect("the reference"))
                    .expect("column"),
                file_path: "All.cs".to_string(),
                language: Language::CSharp,
                is_function_ref: false,
                reference_subkind: None,
            }
        };
        let context = crate::counted_context::CountedContext::new(&store_context);
        let seen = (
            is_csharp_nested_type_in_scope(&reader, &site(12), &context),
            is_csharp_nested_type_in_scope(&reader, &site(7), &context),
        );
        let (held, what) = context.csharp_tables().ancestors.held();
        let reads = context.reads();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(
            seen,
            (true, false),
            "F0's builder and Site0 reaching A0's Reader"
        );
        let types = 2 * MESSAGES + 6;
        let written = 2 * MESSAGES + 3;
        let held_bound = HELD_PER_ITEM * (types + written);
        assert!(
            held <= held_bound,
            "the pass holds {held} type references, over {held_bound} for {types} types and {written} written names: {what}"
        );
        let read_bound = READS_PER_ITEM * (types + written + 2);
        assert!(
            reads <= read_bound,
            "the pass read the context {reads} times, over {read_bound} for {types} types, {written} written names and 2 questions"
        );
    }

    /// The base names a head writes mean, for every C# type, what
    /// [`csharp_supertypes`] reads: every C# type of the name, whatever
    /// namespace the head is in, through every partial part.
    #[test]
    fn the_bases_a_head_names_mean_every_type_of_the_name() {
        let text = "namespace N1\n{\n    class Base {}\n    partial class P : Base {}\n    interface I {}\n}\nnamespace N2\n{\n    class Base {}\n    partial class P : I {}\n    class Q : Base, I, Missing {}\n}\nclass G : Q\n{\n    class Base : G {}\n}\n";
        let (root, store) = indexed_csharp("bases", text);
        let context = crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let memo = AncestorMemo::default();
        let source = CsharpAncestors(&context);
        let mut compared = Vec::new();
        for kind in NodeKind::ALL
            .iter()
            .copied()
            .filter(|kind| is_csharp_type_kind(*kind))
        {
            for decl in context.get_nodes_by_kind_in_languages_shared(kind, &[Language::CSharp]) {
                let mut read = csharp_supertypes(&decl.qualified_name, &context);
                read.sort_unstable();
                read.dedup();
                compared.push((
                    decl.qualified_name.clone(),
                    memo.direct(&source, &decl.qualified_name),
                    read,
                ));
            }
        }
        let _ = std::fs::remove_dir_all(&root);
        for (qualified, meant, read) in &compared {
            assert_eq!(meant, read, "{qualified}");
        }
        assert!(
            compared
                .iter()
                .any(|(qualified, meant, _)| qualified == "G" && meant.len() == 1),
            "{compared:?}"
        );
        assert!(
            compared.iter().any(|(_, meant, _)| meant.len() == 3),
            "a base named Base means all three: {compared:?}"
        );
    }

    /// The namesake family in C# walked to its end: `M` classes `F{i} :
    /// Base`, each nesting `Builder : Base.Builder`, and a `Reader` reference
    /// in `F0`'s builder judged against the `Reader` of `Other`, which only
    /// `Elsewhere` names as a base. The site's walk goes over the whole family
    /// before it knows `Other` is not above it, yet the family is read once:
    /// the pass reads and holds a few type references for each type and
    /// written name, and the walk steps a few times for each type it walks
    /// over.
    #[test]
    fn a_namesake_family_walked_to_its_end_is_read_once() {
        const MESSAGES: usize = 600;
        const HELD_PER_ITEM: usize = 6;
        const READS_PER_ITEM: usize = 16;
        let mut text = String::from(
            "interface Other { interface Reader {} }\nclass Elsewhere : Other {}\nabstract class Base\n{\n    public abstract class Builder {}\n}\n",
        );
        for message in 0..MESSAGES {
            let body = if message == 0 {
                "        Reader r() { return null; }\n"
            } else {
                ""
            };
            text.push_str(&format!(
                "class F{message} : Base\n{{\n    public class Builder : Base.Builder\n    {{\n{body}    }}\n}}\n"
            ));
        }
        let (root, store) = indexed_csharp("family-to-its-end", &text);
        let store_context =
            crate::context::StoreResolutionContext::new(&store, root.to_string_lossy());
        let reader = store_context
            .get_nodes_by_qualified_name("Other::Reader")
            .pop()
            .expect("Other's Reader");
        let line = 11;
        let written = text.lines().nth(line - 1).expect("the line");
        let site = RefView {
            row_id: None,
            from_node_id: String::new(),
            reference_name: "Reader".to_string(),
            reference_kind: EdgeKind::References,
            line: i64::try_from(line).expect("line"),
            column: i64::try_from(written.find("Reader").expect("the reference")).expect("column"),
            file_path: "All.cs".to_string(),
            language: Language::CSharp,
            is_function_ref: false,
            reference_subkind: None,
        };
        let context = crate::counted_context::CountedContext::new(&store_context);
        let reached = is_csharp_nested_type_in_scope(&reader, &site, &context);
        let (held, what) = context.csharp_tables().ancestors.held();
        let (reads, steps) = (context.reads(), context.csharp_tables().ancestors.steps());
        let _ = std::fs::remove_dir_all(&root);
        assert!(!reached, "F0's builder reaches Other's Reader");
        let types = 2 * MESSAGES + 5;
        let written_names = 2 * MESSAGES + 1;
        let held_bound = HELD_PER_ITEM * (types + written_names);
        assert!(
            held <= held_bound,
            "the pass holds {held} type references, over {held_bound} for {types} types and {written_names} written names: {what}"
        );
        let read_bound = READS_PER_ITEM * (types + written_names + 1);
        assert!(
            reads <= read_bound,
            "the pass read the context {reads} times, over {read_bound} for {types} types, {written_names} written names and 1 question"
        );
        let walked = MESSAGES + 3;
        assert!(
            steps <= 4 * walked,
            "the walk took {steps} steps, over {} for the {walked} types it walks over",
            4 * walked
        );
    }
}
