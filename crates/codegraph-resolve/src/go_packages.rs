//! Go packages (upstream #2361, for #2323 and #2322; the field chains of
//! #1276/#1316).
//!
//! Go keeps one package per directory, and a Go type name is unique only
//! within its package: each package may have its own `server`, `handler` or
//! `DAO`. A type's methods are declared in its own package, so a receiver
//! typed by its declaration reaches the methods its declaring package has
//! (the caller's own for a bare type, the imported one for `store.Manager`),
//! then those of the types its declaration embeds. A field chain
//! `s.db.CreateItem()` reaches the method on the type the field's declaration
//! names, in the package that declares it. An import path names a package of
//! one of the project's modules: the module declaring the longest prefix of
//! it, the importing file's own module breaking a tie; a module under
//! `testdata/`, or under a directory named with a leading `_` or `.`, serves
//! only its own files. A name written through one of the project's packages
//! is that package's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use crate::source_facts::SourceFacts;
use crate::types::{GoModule, ImportMapping, RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// The memos of one resolution pass.
#[derive(Debug, Default)]
pub struct GoTables {
    embeds: Mutex<HashMap<String, Arc<Vec<GoTypeRef>>>>,
    package_dirs: Mutex<HashMap<(String, String), Option<String>>>,
    /// Each file's `package` clause.
    package_clauses: Mutex<HashMap<String, Option<String>>>,
    /// Each package-level value's type, by node id.
    value_types: Mutex<HashMap<String, Option<PackageValueType>>>,
}

impl GoTables {
    pub fn new() -> Self {
        Self::default()
    }
}

/// A Go type a declaration names, with the directory of the package that
/// declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoTypeRef {
    pub name: String,
    pub pkg_dir: String,
}

/// Go builtin and predeclared types, which never carry a project method.
pub(crate) const GO_BUILTIN_FIELD_TYPES: [&str; 26] = [
    "string",
    "bool",
    "byte",
    "rune",
    "error",
    "any",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
    "float32",
    "float64",
    "complex64",
    "complex128",
    "chan",
    "map",
    "func",
    "struct",
    "interface",
];

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// `^[A-Za-z_]\w*$` with ASCII `\w`.
fn is_identifier(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.bytes().all(is_word_byte)
}

/// The directory of a Go file, which is its package (`""` at the project
/// root; upstream `goPackageDir`).
pub fn package_dir_of(file_path: &str) -> String {
    crate::pathutil::dirname(&file_path.replace('\\', "/"))
}

/// Whether the go tool ignores a module directory: one under `testdata/` or a
/// directory named with a leading `_` or `.`.
fn is_ignored_module_dir(dir: &str) -> bool {
    dir.split('/').any(|segment| {
        segment == "testdata" || segment.starts_with('_') || segment.starts_with('.')
    })
}

/// The module of the nearest `go.mod` at or above `dir`.
fn nearest_module<'m>(dir: &str, modules: &'m [GoModule]) -> Option<&'m GoModule> {
    modules
        .iter()
        .filter(|module| {
            module.dir.is_empty()
                || dir == module.dir
                || dir.starts_with(&format!("{}/", module.dir))
        })
        .max_by_key(|module| module.dir.len())
}

/// The module an import path belongs to (upstream `findGoModuleForImport`):
/// the one whose module path equals it or is a `/`-bounded prefix of it, the
/// longest such path winning, as Go has it; two declaring the same path
/// prefer `own`, the importing file's module. A module the go tool ignores
/// answers only its own files.
fn owning_go_module<'m>(
    import_path: &str,
    modules: &'m [GoModule],
    own: Option<&GoModule>,
) -> Option<&'m GoModule> {
    let is_own = |module: &GoModule| own.is_some_and(|own| own.dir == module.dir);
    let mut best: Option<&GoModule> = None;
    for module in modules
        .iter()
        .filter(|module| !is_ignored_module_dir(&module.dir) || is_own(module))
    {
        if import_path != module.module_path
            && !import_path.starts_with(&format!("{}/", module.module_path))
        {
            continue;
        }
        let longer = best.is_none_or(|best| module.module_path.len() > best.module_path.len());
        let tie_to_own = best
            .is_some_and(|best| module.module_path.len() == best.module_path.len())
            && is_own(module);
        if longer || tie_to_own {
            best = Some(module);
        }
    }
    best
}

/// The project directory of `import_path` inside `module`: the module's own
/// directory followed by the rest of the import path.
fn package_dir_in(import_path: &str, module: &GoModule) -> String {
    let below = import_path
        .strip_prefix(&module.module_path)
        .unwrap_or_default()
        .trim_start_matches('/');
    match (module.dir.as_str(), below) {
        ("", rest) => rest.to_string(),
        (dir, "") => dir.to_string(),
        (dir, rest) => format!("{dir}/{rest}"),
    }
}

/// The project directory of the Go package `import_path` names, when it is a
/// package of one of the project's modules, else `None` (the standard
/// library, a third-party module, a project with no `go.mod`; upstream
/// `getGoPackageDir`). The module declaring the longest prefix of the path
/// takes it; two declaring the same path prefer `from_file`'s own.
pub fn go_import_package_dir(
    import_path: &str,
    from_file: Option<&str>,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let modules = context.get_go_modules();
    let own = from_file.and_then(|file| nearest_module(&package_dir_of(file), &modules));
    let key = (
        import_path.to_string(),
        own.map(|module| module.dir.clone()).unwrap_or_default(),
    );
    let tables = context.go_tables();
    if let Some(hit) = tables
        .package_dirs
        .lock()
        .ok()
        .and_then(|memo| memo.get(&key).cloned())
    {
        return hit;
    }
    let dir = go_module_package_dir(import_path, from_file, &modules);
    if let Ok(mut memo) = tables.package_dirs.lock() {
        memo.insert(key, dir.clone());
    }
    dir
}

/// [`go_import_package_dir`] over a module table, without a resolution
/// context: the directory of the package `import_path` names in `modules`,
/// `from_file`'s own module breaking a tie (`""` at the project root).
pub(crate) fn go_module_package_dir(
    import_path: &str,
    from_file: Option<&str>,
    modules: &[GoModule],
) -> Option<String> {
    let own = from_file.and_then(|file| nearest_module(&package_dir_of(file), modules));
    owning_go_module(import_path, modules, own).map(|module| package_dir_in(import_path, module))
}

/// The import a Go file binds a package name to, of `imports` (the file's
/// mappings, as the import reader lists them). Go binds a name to one import
/// of a file, and a file listing two under one name compiles only when one of
/// them is not a package of that name: an unaliased `"math/rand/v2"` is
/// package `rand`, so beside the project's unaliased `".../site/v2"` both are
/// listed under `v2`, and `v2.` is the project's. So:
/// - one import listed under the name is the one it binds;
/// - of several, the one `is_project` takes binds it, and when none is, the
///   first, since each is a package from outside the project;
/// - two or more that `is_project` takes leave it [`GoBound::Ambiguous`]
///   (KEEP-RUST: upstream takes the first listed).
pub(crate) fn go_bound_import<'i>(
    name: &str,
    imports: &'i [ImportMapping],
    is_project: impl Fn(&ImportMapping) -> bool,
) -> GoBound<'i> {
    let mut listed = imports.iter().filter(|import| import.local_name == name);
    let Some(first) = listed.next() else {
        return GoBound::Unbound;
    };
    let rest: Vec<&ImportMapping> = listed.collect();
    if rest.is_empty() {
        return GoBound::Import(first);
    }
    let mut project = std::iter::once(first)
        .chain(rest)
        .filter(|import| is_project(import));
    match (project.next(), project.next()) {
        (None, _) => GoBound::Import(first),
        (Some(only), None) => GoBound::Import(only),
        (Some(_), Some(_)) => GoBound::Ambiguous,
    }
}

/// What [`go_bound_import`] finds a name bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GoBound<'i> {
    /// No import is listed under the name.
    Unbound,
    /// The import the name binds.
    Import(&'i ImportMapping),
    /// Two or more imports of the project's packages are listed under it:
    /// which one it binds can't be told, so nothing is linked through the
    /// name, it is not taken for a package from outside the project, and no
    /// type written through it is looked up by its name alone.
    Ambiguous,
}

/// [`go_bound_import`] of `file_path`'s imports, owned: an import of one of
/// the project's packages is one [`is_go_outside_import`] does not take for
/// one from outside the project.
pub(crate) fn go_qualifier_import(
    name: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> GoBinding {
    let imports = context.get_import_mappings(file_path, Language::Go);
    match go_bound_import(name, &imports, |import| {
        !is_go_outside_import(import, file_path, context)
    }) {
        GoBound::Unbound => GoBinding::Unbound,
        GoBound::Import(import) => GoBinding::Import(import.clone()),
        GoBound::Ambiguous => GoBinding::Ambiguous,
    }
}

/// [`GoBound`], owned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoBinding {
    Unbound,
    Import(ImportMapping),
    Ambiguous,
}

/// What a qualifier of a Go file names, by package directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoQualifierDir {
    /// No import of the file is listed under it.
    Unbound,
    /// The import it binds is no package of the project's modules.
    NotProject,
    /// The directory of the project package it binds.
    Dir(String),
    /// Two or more imports of the project's packages are listed under it
    /// ([`GoBound::Ambiguous`]).
    Ambiguous,
}

impl GoQualifierDir {
    /// The project package's directory, when the qualifier binds one.
    pub(crate) fn dir(self) -> Option<String> {
        match self {
            Self::Dir(dir) => Some(dir),
            _ => None,
        }
    }
}

/// The project directory of the package `file_path` imports as `qualifier`
/// (upstream `goImportPackageDir`), through the import the name binds
/// ([`go_qualifier_import`]).
pub(crate) fn go_qualifier_package_dir(
    qualifier: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> GoQualifierDir {
    match go_qualifier_import(qualifier, file_path, context) {
        GoBinding::Unbound => GoQualifierDir::Unbound,
        GoBinding::Ambiguous => GoQualifierDir::Ambiguous,
        GoBinding::Import(import) => {
            match go_import_package_dir(&import.source, Some(file_path), context) {
                Some(dir) => GoQualifierDir::Dir(dir),
                None => GoQualifierDir::NotProject,
            }
        }
    }
}

/// Which package declares a Go type as a declaration spells it
/// ([`go_declared_type_package`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoDeclaredPackage {
    /// It can't be told: no type is written, it is written through a name
    /// none of the file's imports is listed under, through an import the
    /// project's modules don't place that may be the project's own (a
    /// relative or `/internal/` path, or any path in a project with no
    /// `go.mod`). Resolution goes on as it did.
    Unknown,
    /// The directory of the package declaring it: the file's own for a bare
    /// name, the imported project package for a qualified one.
    Dir(String),
    /// An imported project package whose indexed files declare no type of
    /// the name (`name`, its qualifier dropped), but may declare methods on
    /// it: the type's own file may be one the index does not hold, over
    /// `max_file_size` or excluded, beside hand-written methods
    /// (`pb/types.pb.go` and `pb/ext.go`). Only a method the package
    /// declares on the name is taken ([`go_untyped_receiver_method`]); with
    /// none, nothing is, as for [`Self::NoProjectType`], and no type of the
    /// name is looked up elsewhere.
    Untyped { dir: String, name: String },
    /// No project package: an import of a package from outside the
    /// project's modules, or a name two of the project's imports share. No
    /// method of the project is reached through it, and none is looked up
    /// by the type's name elsewhere.
    NoProjectType,
}

/// The package directory that declares a Go type spelled `raw` in
/// `file_path` (upstream `goDeclaredTypePackage`): the file's own for a bare
/// name (`server`, `*Store`), the imported package for a qualified one
/// (`store.Manager`) when it is a project package that declares the type, or
/// one whose indexed files declare no such type ([`GoDeclaredPackage`]).
pub(crate) fn go_declared_type_package(
    raw: Option<&str>,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> GoDeclaredPackage {
    let Some(raw) = raw else {
        return GoDeclaredPackage::Unknown;
    };
    let name: String = raw
        .chars()
        .filter(|c| !matches!(c, '*' | '&') && !c.is_whitespace())
        .collect();
    let Some((qualifier, type_name)) = name.split_once('.') else {
        return GoDeclaredPackage::Dir(package_dir_of(file_path));
    };
    match go_qualifier_import(qualifier, file_path, context) {
        GoBinding::Unbound => GoDeclaredPackage::Unknown,
        GoBinding::Ambiguous => GoDeclaredPackage::NoProjectType,
        GoBinding::Import(import) => {
            match go_import_package_dir(&import.source, Some(file_path), context) {
                Some(dir) => {
                    let type_name = &type_name[..type_name
                        .bytes()
                        .position(|b| !is_word_byte(b))
                        .unwrap_or(type_name.len())];
                    if package_types(type_name, &dir, context).is_empty() {
                        GoDeclaredPackage::Untyped {
                            dir,
                            name: type_name.to_string(),
                        }
                    } else {
                        GoDeclaredPackage::Dir(dir)
                    }
                }
                None if is_go_outside_import(&import, file_path, context)
                    && !context.get_go_modules().is_empty() =>
                {
                    GoDeclaredPackage::NoProjectType
                }
                None => GoDeclaredPackage::Unknown,
            }
        }
    }
}

/// The identifier right before a trailing `.` of `prefix`, itself not
/// written after another word or `.`, a variadic `...` aside (upstream's
/// `/(?:^|[^\w.]|\.{3})([A-Za-z_]\w*)\.$/`, #2408: `...chunks.Meta` is
/// written through `chunks`).
fn qualifier_before(prefix: &str) -> Option<&str> {
    let head = prefix.strip_suffix('.')?;
    let start = head
        .bytes()
        .rposition(|b| !is_word_byte(b))
        .map_or(0, |at| at + 1);
    let qualifier = &head[start..];
    if !is_identifier(qualifier) {
        return None;
    }
    if head[..start].ends_with('.') && !head[..start].ends_with("...") {
        return None;
    }
    Some(qualifier)
}

/// Whether `name` is written on `line` with nothing before it but a non-word
/// character other than `.` (upstream's `(?<![\w.])name\b`).
fn written_bare(line: &str, name: &str) -> bool {
    line.match_indices(name).any(|(at, _)| {
        let before_ok = line[..at]
            .bytes()
            .next_back()
            .is_none_or(|b| !is_word_byte(b) && b != b'.');
        let after_ok = line[at + name.len()..]
            .bytes()
            .next()
            .is_none_or(|b| !is_word_byte(b));
        before_ok && after_ok
    })
}

/// The first qualifier `name` is written through on `line` (upstream's
/// `/(?:^|[^\w.])([A-Za-z_]\w*)\.name\b/`).
fn first_qualifier_of<'l>(line: &'l str, name: &str) -> Option<&'l str> {
    let dotted = format!(".{name}");
    line.match_indices(&dotted).find_map(|(at, _)| {
        let after_ok = line[at + dotted.len()..]
            .bytes()
            .next()
            .is_none_or(|b| !is_word_byte(b));
        if !after_ok {
            return None;
        }
        qualifier_before(&line[..=at])
    })
}

/// The package name a Go reference is written through, as spelled — the
/// operand of the selector it is written as, or else the qualifier right
/// before the name at the reference's column, or the line's only spelling of
/// the name — read from its line, since the index keeps only the name
/// (upstream `goRefQualification`'s `written`, #2397, #2448).
fn go_written_qualifier(reference: &RefView, context: &dyn ResolutionContext) -> Option<String> {
    go_qualified_name(reference)?;
    let facts = context.source_facts(&reference.file_path)?;
    go_written_qualifier_in(reference, &facts)
}

/// The name a Go reference's qualifier is read before: its last segment,
/// for a reference that can have one.
fn go_qualified_name(reference: &RefView) -> Option<&str> {
    if reference.language != Language::Go || reference.reference_kind == EdgeKind::Imports {
        return None;
    }
    let name = reference.reference_name.rsplit('.').next()?;
    is_identifier(name).then_some(name)
}

/// [`go_written_qualifier`] over `facts`, the text of the reference's file
/// as the caller read it (the synthesis stage reads only fresh text, W7-15).
pub(crate) fn go_written_qualifier_in(reference: &RefView, facts: &SourceFacts) -> Option<String> {
    let name = go_qualified_name(reference)?;
    let index = usize::try_from(reference.line.checked_sub(1)?)
        .ok()
        .filter(|&index| index < facts.line_count())?;
    let line = facts.line(index);
    let at = usize::try_from(reference.column.max(0)).ok()?;
    if let Some(written) = dotted_qualifier(&reference.reference_name, line, at, name) {
        return written.map(str::to_string);
    }
    if line.get(at..).is_some_and(|rest| rest.starts_with(name)) {
        qualifier_before(&line[..at]).map(str::to_string)
    } else if !written_bare(line, name) {
        first_qualifier_of(line, name).map(str::to_string)
    } else {
        None
    }
}

/// What a dotted Go reference is written through: upstream records a
/// selector of one or two hops (`pkg.F`, `x.f.M`) dotted, and only its first
/// segment can be a package, whatever else the line writes — `perr` in
/// `klog.Error(perr.Error())`, `cmp` in `cmp.Diff(…)` beside a `Diff:`
/// (upstream #2448). The extractor keeps a chain's last receiver segment
/// (#1496), so the operand is read back at the column, on to the next line
/// after a line-final `.`. A chain of more hops, which upstream records bare,
/// is read as a bare name is (`None`); a chain whose root is no plain name — a
/// call's result (`Chain(…).Handler`, `makeOuter().bar.Run`), a conversion, an
/// index — has no package. Only where the line shows no chain at the column
/// is the stored name's head taken, as upstream takes it.
fn dotted_qualifier<'r>(
    reference_name: &'r str,
    line: &'r str,
    column: usize,
    name: &str,
) -> Option<Option<&'r str>> {
    let (head, _) = reference_name.split_once('.')?;
    let stored_head = Some(is_identifier(head).then_some(head));
    let Some(before) = line.get(..column) else {
        return stored_head;
    };
    // A reference recorded at its own name with its whole path written
    // before it — a method value `middleware.Logger`, `c.store.Fetch` — is
    // written through that path's first segment, as upstream reads it.
    if line[column..].starts_with(name)
        && let Some(start) = (column + name.len()).checked_sub(reference_name.len())
        && line.get(start..column + name.len()) == Some(reference_name)
    {
        let lead = line[..start].trim_end_matches([' ', '\t']);
        let free = lead
            .bytes()
            .next_back()
            .is_none_or(|byte| !(is_word_byte(byte) || byte == b'.'));
        return if free { stored_head } else { Some(None) };
    }
    // A column inside a chain: its root is not on show.
    if before.trim_end_matches([' ', '\t']).ends_with('.') {
        return Some(None);
    }
    // A conversion `(*pkg.T)(x)` spells its type, the stored name, inside
    // the parentheses; any other parenthesized root has no package.
    if let Some(inner) = line[column..].strip_prefix('(') {
        let inner = inner.trim_start();
        let inner = inner.strip_prefix(['*', '&']).unwrap_or(inner).trim_start();
        let converts = inner
            .strip_prefix(reference_name)
            .is_some_and(|after| after.trim_start().starts_with(')'));
        return if converts { stored_head } else { Some(None) };
    }
    let (links, end) = selector_chain(line, column);
    if links.is_empty() {
        return stored_head;
    }
    let rest = line[end..].trim_start();
    // The links a chain has, counting the call's own name.
    let hops = if links.last() == Some(&name) {
        links.len()
    } else if rest.starts_with(['(', '[']) {
        return Some(None);
    } else if rest == "." {
        links.len() + 1
    } else {
        return stored_head;
    };
    match hops {
        2 | 3 => Some(Some(links[0])),
        0 | 1 => stored_head,
        _ => None,
    }
}

/// What a Go reference is written through (upstream `GoQualification`).
#[derive(Debug, Default)]
pub(crate) struct GoQualification {
    /// The package name written before the reference's name, as spelled.
    pub(crate) written: Option<String>,
    /// The file's import that name is.
    pub(crate) imported: Option<ImportMapping>,
    /// For a call through a parameter or local that takes an import's name,
    /// the import the type its declaration writes is written through —
    /// `clock` in a parameter `clock clock.PassiveClock`, `atomic` in `cache
    /// := &atomic.Bool{}` — or its value comes from: `reflect` in `value :=
    /// reflect.New(t)`.
    pub(crate) type_package: Option<ImportMapping>,
    /// Whether the package name written is one two or more of the project's
    /// imports are listed under ([`GoBound::Ambiguous`]): nothing is linked
    /// through it.
    pub(crate) ambiguous: bool,
}

/// What a Go reference is written through (upstream `goRefQualification`):
/// the package name it spells and the import that name is. A call through a
/// parameter or local that takes the import's name is a call on that
/// variable (#2448): etcd's `jwt, err := newTokenProviderJWT(…)`, then
/// `jwt.assign(…)` beside `import "github.com/golang-jwt/jwt/v5"`; a testify
/// suite's `func (suite *DaoTestSuite) …` beside testify's `suite`. A type's
/// qualifier is always a package, and a value read through one
/// (`quota.Name`) is no call.
pub(crate) fn go_ref_qualification(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> GoQualification {
    let Some(written) = go_written_qualifier(reference, context) else {
        return GoQualification::default();
    };
    let (imported, ambiguous) = match go_qualifier_import(&written, &reference.file_path, context) {
        GoBinding::Unbound => (None, false),
        GoBinding::Import(import) => (Some(import), false),
        GoBinding::Ambiguous => (None, true),
    };
    if (imported.is_some() || ambiguous)
        && reference.reference_name.contains('.')
        && reference.reference_kind == EdgeKind::Calls
        && let Some(local) = context
            .source_facts(&reference.file_path)
            .and_then(|facts| {
                facts
                    .go_scope_index()
                    .local_decl(&written, reference.line, reference.column)
            })
    {
        // A value a package outside the project hands out is of a type it
        // declares: kubernetes' `clock := clocktesting.NewFakePassiveClock(…)`
        // has no project method `Now`.
        let qualifier = local
            .declared_type
            .as_deref()
            .and_then(written_type_package)
            .or(local.from.as_deref());
        let type_package = qualifier.and_then(|qualifier| {
            match go_qualifier_import(qualifier, &reference.file_path, context) {
                GoBinding::Import(import) => Some(import),
                GoBinding::Unbound | GoBinding::Ambiguous => None,
            }
        });
        return GoQualification {
            written: None,
            imported: None,
            type_package,
            ambiguous: false,
        };
    }
    GoQualification {
        written: Some(written),
        imported,
        type_package: None,
        ambiguous,
    }
}

/// The package a declared type is written through: `clock` in
/// `clock.PassiveClock`, `*pkg.T`, `&pkg.T` (upstream's
/// `/^[*&\s]*([A-Za-z_]\w*)\.[A-Za-z_]\w*$/`).
fn written_type_package(declared: &str) -> Option<&str> {
    let rest = declared.trim_start_matches(|c: char| c == '*' || c == '&' || c.is_whitespace());
    let (qualifier, name) = rest.split_once('.')?;
    (is_identifier(qualifier) && is_identifier(name)).then_some(qualifier)
}

/// The import a Go reference is written through — `context` in
/// `context.Context`, `store` in `store.Manager` (upstream `goRefQualifier`).
/// `None` for a name written bare, through anything that is not one of the
/// file's imports, or through a variable named like one.
pub(crate) fn go_ref_qualifier(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ImportMapping> {
    go_ref_qualification(reference, context).imported
}

/// Whether a Go reference is written through a package that is none of its
/// file's imports as the index knows them (upstream `isGoUnknownQualified`,
/// #2397): `clientv3` in `clientv3.KV` under an unaliased `import
/// "go.etcd.io/etcd/client/v3"`, a package named neither by its path's last
/// element (`v3`) nor by the name goimports assumes for it (`client`). Which
/// package that is cannot be told from here.
pub(crate) fn is_go_unknown_qualified(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let qualification = go_ref_qualification(reference, context);
    qualification.written.is_some() && qualification.imported.is_none()
}

/// Whether a Go reference is written through an imported package from
/// outside the project's modules — `context.Context`, `fmt.Errorf`, a
/// third-party `gin.H` — or is a call on a variable declared as such a
/// package's type: kubernetes' `clock.Now()` on a parameter `clock
/// clock.PassiveClock` (upstream `isGoExternalQualified`, #2233, #2448, with
/// #2361's package directories).
pub(crate) fn is_go_external_qualified(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let qualification = go_ref_qualification(reference, context);
    let Some(import) = qualification.imported.or(qualification.type_package) else {
        return false;
    };
    !(import.source.starts_with('.')
        || import.source.contains("/internal/")
        || go_import_package_dir(&import.source, Some(&reference.file_path), context).is_some())
}

/// What a Go type position — a parameter or result type, a composite
/// literal's type, a type an alias or a defined type names — names: a type,
/// which Go reads from one package (upstream `goTypePositionTarget`, #2416). A
/// method or a function is never it; Go reaches those only through a value or
/// a package. Whichever strategy found a declaration of the name, the type is
/// the one of that name in the reference's own package for a bare name, or in
/// the imported project package for `pkg.T`; without one there, a method or a
/// function of the name is nothing the reference means. etcd's `func (ti
/// *treeIndex) KeyIndex(keyi *keyIndex) *keyIndex` linked both `keyIndex`
/// types to the method `treeIndex.keyIndex` beside it. A bare name that found
/// another package's type means its own package's type of that name when
/// there is one.
pub(crate) fn go_type_position_target(
    mut result: ResolvedRef,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let Some(target) = context.get_node_by_id_shared(&result.target_node_id) else {
        return Some(result);
    };
    if target.language != Language::Go {
        return Some(result);
    }
    let is_type = is_go_type_kind(target.kind);
    // A composite literal keeps its package in the name (`config_util.URL`);
    // a parameter type leaves it on the line.
    let (qualifier, name) = match reference.reference_name.rsplit_once('.') {
        Some((qualifier, name)) => (Some(qualifier), name),
        None => (None, reference.reference_name.as_str()),
    };
    // The package's directory: `Some(None)` for a package outside the
    // project, `None` for a qualifier that is none of the file's imports as
    // indexed.
    let mut bare = false;
    let pkg_dir = match qualifier {
        Some(qualifier) => go_qualifier_package_dir(qualifier, &reference.file_path, context),
        None => match go_written_qualifier(reference, context) {
            None => {
                bare = true;
                GoQualifierDir::Dir(package_dir_of(&reference.file_path))
            }
            Some(written) => go_qualifier_package_dir(&written, &reference.file_path, context),
        },
    };
    // A name two of the project's imports share names no type that can be
    // told, the one found by its name least of all.
    if pkg_dir == GoQualifierDir::Ambiguous {
        return None;
    }
    let pkg_dir = pkg_dir.dir();
    if is_type && (!bare || pkg_dir.as_deref() == Some(package_dir_of(&target.file_path).as_str()))
    {
        return Some(result);
    }
    let types = pkg_dir
        .map(|dir| package_types(name, &dir, context))
        .unwrap_or_default();
    if let Some(first) =
        crate::name_matcher::prefer_call_site_file(types, &reference.file_path).first()
    {
        result.target_node_id = first.id.clone();
        return Some(result);
    }
    is_type.then_some(result)
}

/// A Go call made through a type assertion — `srv.(KVServer).Range(ctx,
/// in)`, `c.Reader.(*pipe).Close()`, `v.(storage.Store).Fetch(k)` — calls a
/// method of the asserted type: its own, the one its interface declares, or
/// one embedding promotes into it (upstream `matchGoAssertedCall`, #2444). The
/// call reaches the resolver by its bare name, at the column where its
/// receiver expression starts, and name matching took any method of that
/// name: every gRPC handler etcd generates went to the `UnimplementedKVServer`
/// stub beside the `KVServer` interface. The type is the one Go finds: in the
/// call's own package or a package it dot-imports for a bare name, in the
/// imported package for a qualified one, and an alias is the type it names. A
/// type found in none — from outside the project (`http.Flusher`), predeclared
/// (`error`) — an alias of such a type, or a type literal links nothing.
/// `None` when the call is not made through an assertion.
pub(crate) fn match_go_asserted_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::Go
        || reference.reference_kind != EdgeKind::Calls
        || !is_identifier(&reference.reference_name)
    {
        return None;
    }
    let asserted = crate::go_calls::go_asserted_type(reference, context)?;
    // Through a type [`go_written_type`] can't tell either, the call links
    // nothing: a bare name gives name matching no receiver to go on.
    let Some(Some(asserted)) = go_written_type(&asserted, reference, context) else {
        return Some(None);
    };
    Some(crate::name_matcher::resolve_method_on_type(
        &asserted.name,
        &reference.reference_name,
        reference,
        context,
        0.9,
        ResolvedBy::InstanceMethod,
        Some(&asserted.dir),
        0,
    ))
}

/// A Go type the project declares, with the directory of its package
/// (upstream `GoProjectType`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GoProjectType {
    pub(crate) name: String,
    pub(crate) dir: String,
}

/// The project type a Go type written at `reference` names — `KVServer`,
/// `*pipe`, `storage.Store`, `*List[int]` — found where Go finds it: in the
/// file's own package or a package it dot-imports for a bare name, in the
/// imported project package for a qualified one (upstream `goWrittenType`,
/// #2478). `Some(None)` for a type found in none — one from outside the
/// project (`http.Flusher`), a predeclared one (`error`) or an alias of such
/// a type: none has a method the project declares. `None` for one it can't
/// tell: a type literal (`interface{ Flush() }`), a name no package of the
/// project declares (a type declared inside a function, a type parameter),
/// or a type the imported project package doesn't hold.
pub(crate) fn go_written_type(
    written: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<GoProjectType>> {
    let (qualifier, name) = crate::go_calls::asserted_type_name(written)?;
    let declares = |dir: &str| !package_types(name, dir, context).is_empty();
    let dir = match qualifier {
        Some(qualifier) => {
            // Through a name two of the project's imports share, no method
            // the project declares can be told to be the type's.
            let Some(dir) =
                go_qualifier_package_dir(qualifier, &reference.file_path, context).dir()
            else {
                return Some(None);
            };
            if !declares(&dir) {
                return None;
            }
            dir
        }
        None => {
            let found = std::iter::once(package_dir_of(&reference.file_path))
                .chain(go_dot_import_dirs(&reference.file_path, context))
                .find(|dir| declares(dir));
            match found {
                Some(dir) => dir,
                None if GO_BUILTIN_FIELD_TYPES.contains(&name) => return Some(None),
                None => return None,
            }
        }
    };
    // An alias of a type from outside the project (`type Ctx =
    // context.Context`) has that type's methods, none the project declares.
    if package_types(name, &dir, context)
        .iter()
        .all(|declaration| matches!(alias_target(declaration, context), Some(None)))
    {
        return Some(None);
    }
    Some(Some(GoProjectType {
        name: name.to_string(),
        dir,
    }))
}

/// What a Go receiver's declaration in scope says besides its type
/// (upstream `GoReceiverDecl`): the type as the declaration spells it
/// (`raw`), and for a local bound from a type assertion the type
/// [`go_written_type`] finds for it (`asserted`, `Some(None)` for one with no
/// method the project declares; `None` when the local is declared some other
/// way, or its type can't be told).
/// `declared` is the named type a Go parameter or local's declaration in
/// scope writes, as the scope reader finds it (`clock.PassiveClock`,
/// `Store`), or `Some(None)` for a type literal; `None` when that
/// declaration writes no type (upstream #2706).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct GoReceiverDecl {
    pub(crate) raw: Option<String>,
    pub(crate) asserted: Option<Option<GoProjectType>>,
    pub(crate) declared: Option<Option<String>>,
}

/// The type the Go local `name` in scope at `reference` is asserted to, as
/// written, when its declaration binds the value of a type assertion
/// (upstream `goAssertedLocalType`): the scope reader says which declaration
/// that is, so an `if` header's binding does not reach a later variable of
/// the name, one in a block that has ended does not hide it, and a comment
/// declares nothing.
pub(crate) fn go_asserted_local_type(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let facts = context.source_facts(&reference.file_path)?;
    let index = facts.go_scope_index();
    let decl = index.local_decl(name, reference.line, reference.column)?;
    index.asserted_type(&decl)
}

/// What the declaration of the Go receiver `receiver` in scope at
/// `reference` says of it (upstream `inferLocalReceiverType`'s Go head): a
/// local bound from a type assertion has the asserted type. The receiver
/// patterns read no assertion, and scan lines with no block scope: an `if`
/// header's `f` would type a loop's `f` below it.
pub(crate) fn go_receiver_decl(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> GoReceiverDecl {
    if reference.language != Language::Go || !is_identifier(receiver) {
        return GoReceiverDecl::default();
    }
    if let Some(written) = go_asserted_local_type(receiver, reference, context)
        && let Some(asserted) = go_written_type(&written, reference, context)
    {
        return GoReceiverDecl {
            raw: Some(written),
            asserted: Some(asserted),
            declared: None,
        };
    }
    // A parameter or local whose declaration in scope writes its type has
    // that type: one declared through a package (`c clock.PassiveClock`,
    // `pod *v1.Pod`), which the receiver patterns don't read, each name of
    // `a, b rest.Interface`, a `var (…)` spec. The patterns scan back for
    // the name with no block scope, so they can also read another
    // declaration of it (upstream #2706).
    if let Some(written) =
        go_local_decl(receiver, reference, context).and_then(|local| local.declared_type)
    {
        let named = go_named_type(&written);
        return GoReceiverDecl {
            raw: named.clone(),
            asserted: None,
            declared: Some(named),
        };
    }
    GoReceiverDecl::default()
}

/// Whether a Go named type a declaration at `reference` writes
/// ([`go_named_type`]) has none of the project's methods (upstream
/// `goHasNoProjectMethods`, #2706): a type from outside the project
/// (`http.ResponseWriter`), a predeclared one, or an alias of such a type
/// (`type Ctx = context.Context`). Not one written through a qualifier none
/// of the file's imports names as a project package, which can't be told.
pub(crate) fn go_has_no_project_methods(
    named: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if is_go_outside_type(named, &reference.file_path, context) {
        return true;
    }
    if let Some((qualifier, _)) = named.split_once('.')
        && go_qualifier_package_dir(qualifier, &reference.file_path, context)
            .dir()
            .is_none()
    {
        return false;
    }
    matches!(go_written_type(named, reference, context), Some(None))
}

/// The named type a Go declaration writes, as `T` or `pkg.T`, its pointer
/// and type arguments dropped (upstream `goNamedType`, #2664): `types.ID`
/// for `*types.ID`, `sets.Set` for `sets.Set[string]`. `None` for a type
/// literal — a slice, map, channel, function, struct or interface — or a
/// variadic `...T`.
pub(crate) fn go_named_type(written: &str) -> Option<String> {
    let text = written.trim();
    let rest = text.strip_prefix('*').unwrap_or(text).trim_start();
    let word = |text: &str| {
        let bytes = text.as_bytes();
        if !bytes
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            return 0;
        }
        bytes.iter().take_while(|b| is_word_byte(**b)).count()
    };
    let first_len = word(rest);
    if first_len == 0 {
        return None;
    }
    let first = &rest[..first_len];
    if matches!(first, "chan" | "func" | "interface" | "map" | "struct") {
        return None;
    }
    let mut after = rest[first_len..].trim_start();
    let mut named = first.to_string();
    if let Some(dotted) = after.strip_prefix('.') {
        let dotted = dotted.trim_start();
        let second_len = word(dotted);
        if second_len == 0 {
            return None;
        }
        named = format!("{first}.{}", &dotted[..second_len]);
        after = dotted[second_len..].trim_start();
    }
    // `(?:\[.*\])?$`: type arguments, or nothing.
    (after.is_empty() || (after.starts_with('[') && after.ends_with(']'))).then_some(named)
}

/// Whether a Go import is of a package from outside the project's modules
/// (upstream `isGoOutsideImport`): a relative or `/internal/` path is the
/// project's own, mapped or not, since Go lets only its own module tree
/// import an internal package.
fn is_go_outside_import(
    import: &ImportMapping,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> bool {
    !(import.source.starts_with('.')
        || import.source.contains("/internal/")
        || go_import_package_dir(&import.source, Some(file_path), context).is_some())
}

/// Whether `name` is the file's import of a package from outside the project
/// (upstream `isGoOutsidePackage`): `context` in `context.WithTimeout(…)`.
/// The import is the one the name binds ([`go_qualifier_import`]): beside
/// the project's `".../site/v2"`, the standard library's `"math/rand/v2"`
/// binds `rand`, not `v2` (KEEP-RUST: upstream takes the first listed); a
/// name two of the project's imports share is no outside one.
pub(crate) fn is_go_outside_package(
    name: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> bool {
    match go_qualifier_import(name, file_path, context) {
        GoBinding::Import(import) => is_go_outside_import(&import, file_path, context),
        GoBinding::Unbound | GoBinding::Ambiguous => false,
    }
}

/// Whether a Go type as a declaration writes it — `sync.Mutex`,
/// `*testing.T` — comes through an import of a package from outside the
/// project (upstream `isGoOutsideType`).
pub(crate) fn is_go_outside_type(
    written: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> bool {
    written_type_package(written)
        .or_else(|| {
            let rest =
                written.trim_start_matches(|c: char| c == '*' || c == '&' || c.is_whitespace());
            rest.split_once('.')
                .map(|(qualifier, _)| qualifier.trim_end())
        })
        .is_some_and(|qualifier| {
            is_identifier(qualifier) && is_go_outside_package(qualifier, file_path, context)
        })
}

/// A Go package-level value's type as its declaration writes it (upstream
/// `GoPackageValueType`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PackageValueType {
    /// The type as written, with the file whose imports read its qualifier.
    Written { written: String, file: String },
    /// A value with no project method: what a package from outside the
    /// project hands out, or an anonymous struct.
    NoProjectMethod,
}

/// The lines a package-level value's spec is read from, walking up from the
/// line the node starts on, and what that spec says past its names
/// (upstream `goPackageValueType`'s walk): `*zap.Logger` in `var lg
/// *zap.Logger`, `Role = "endpoints"` in `RoleEndpoint Role = "endpoints"`,
/// and for a constant written alone in a `const ( … )` group the spec above
/// it, which Go repeats. Returns the index of the line that decides and the
/// text after the names there; `None` when the spec can't be read. At most
/// 200 lines are read.
pub(crate) fn package_value_spec(
    line: impl Fn(usize) -> Option<String>,
    start_line: i64,
    name: &str,
    constant: bool,
) -> Option<(usize, String)> {
    let own = usize::try_from(start_line.checked_sub(1)?).ok()?;
    for index in (own.saturating_sub(199)..=own).rev() {
        let raw = line(index)?;
        // `//.*$` dropped, as upstream does.
        let text = raw.find("//").map_or(raw.as_str(), |at| &raw[..at]);
        let is_own = index == own;
        let trimmed = text.trim_start();
        if !is_own && (trimmed.is_empty() || trimmed.starts_with("/*") || trimmed.starts_with('*'))
        {
            continue;
        }
        // `^\s*(?:(?:var|const)\s*(?:\(\s*)?)?(name(?:\s*,\s*name)*)(.*)$`
        let (names, rest) = spec_names(trimmed)?;
        if is_own && !names.contains(&name) {
            return None;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            // A constant written alone in its group repeats the spec above
            // it.
            if !constant
                || starts_with_keyword(trimmed, "var")
                || starts_with_keyword(trimmed, "const")
            {
                return None;
            }
            continue;
        }
        return Some((index, rest.to_string()));
    }
    None
}

/// Whether `text` opens with the word `keyword`.
fn starts_with_keyword(text: &str, keyword: &str) -> bool {
    text.strip_prefix(keyword)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
}

/// The names a spec line declares and the text after them, upstream's
/// `(?:(?:var|const)\s*(?:\(\s*)?)?` prefix first and then, when what
/// follows the prefix names nothing, the line read from its start.
fn spec_names(text: &str) -> Option<(Vec<&str>, &str)> {
    fn names_at(text: &str) -> Option<(Vec<&str>, &str)> {
        let bytes = text.as_bytes();
        let mut names = Vec::new();
        let mut i = 0;
        loop {
            let start = i;
            if !bytes
                .get(i)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            {
                return (!names.is_empty()).then_some((names, &text[start..]));
            }
            while i < bytes.len() && is_word_byte(bytes[i]) {
                i += 1;
            }
            names.push(&text[start..i]);
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) != Some(&b',') {
                return Some((names, &text[i..]));
            }
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if !bytes
                .get(j)
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            {
                return Some((names, &text[i..]));
            }
            i = j;
        }
    }
    for keyword in ["var", "const"] {
        if starts_with_keyword(text, keyword) {
            let after = text[keyword.len()..].trim_start();
            let after = after.strip_prefix('(').map_or(after, str::trim_start);
            if let Some(found) = names_at(after) {
                return Some(found);
            }
        }
    }
    names_at(text)
}

/// The type a Go package-level variable or constant `node` is declared with
/// (upstream `goPackageValueType`, #2667): what its spec writes, or the type
/// of a composite literal (`var r = &Registry{}`) or a conversion (`var p =
/// Role("pod")`) it is set to. `Some(NoProjectMethod)` for a value a package
/// from outside the project hands out (`var errX = errors.New(…)`); `None`
/// when the spec says no type — a value a project function returns, an
/// untyped constant — or can't be read. Read once per node and pass.
pub(crate) fn go_package_value_type(
    node: &Node,
    context: &dyn ResolutionContext,
) -> Option<PackageValueType> {
    let tables = context.go_tables();
    if let Some(hit) = tables
        .value_types
        .lock()
        .ok()
        .and_then(|memo| memo.get(&node.id).cloned())
    {
        return hit;
    }
    let found = read_package_value_type(node, context);
    if let Ok(mut memo) = tables.value_types.lock() {
        memo.insert(node.id.clone(), found.clone());
    }
    found
}

fn read_package_value_type(
    node: &Node,
    context: &dyn ResolutionContext,
) -> Option<PackageValueType> {
    let facts = context.source_facts(&node.file_path)?;
    let (_, rest) = package_value_spec(
        |index| (index < facts.line_count()).then(|| facts.line(index).to_string()),
        node.start_line,
        &node.name,
        node.kind == NodeKind::Constant,
    )?;
    // `=(?!=)`
    let eq = rest
        .match_indices('=')
        .map(|(at, _)| at)
        .find(|&at| rest.as_bytes().get(at + 1) != Some(&b'='));
    let written = eq.map_or(rest.as_str(), |at| &rest[..at]).trim();
    if written.contains([':', '"', '\'', '`']) {
        return None;
    }
    if !written.is_empty() {
        return Some(PackageValueType::Written {
            written: written.to_string(),
            file: node.file_path.clone(),
        });
    }
    go_value_type(&rest[eq? + 1..], &node.file_path, context)
}

/// The type a Go value gives a declaration that writes none (upstream
/// `goValueType`): a composite literal's (`&Registry{…}`, `pkg.T{…}`) or a
/// conversion's (`Role("pod")`, `pkg.T(x)`). `Some(NoProjectMethod)` for
/// what a package from outside the project hands out, and for an anonymous
/// struct; `None` otherwise.
fn go_value_type(
    value: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> Option<PackageValueType> {
    // `^\s*&?\s*(?:(q)\s*\.\s*)?(name)\s*(?:\[[^\]\n]*\]\s*)?([({])`
    let word = |text: &str| -> usize {
        let bytes = text.as_bytes();
        if !bytes
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        {
            return 0;
        }
        bytes.iter().take_while(|b| is_word_byte(**b)).count()
    };
    let rest = value.trim_start();
    let rest = rest.strip_prefix('&').map_or(rest, str::trim_start);
    let first = word(rest);
    if first == 0 {
        return None;
    }
    let mut qualifier = None;
    let mut name = &rest[..first];
    let mut after = rest[first..].trim_start();
    if let Some(dotted) = after.strip_prefix('.') {
        let dotted = dotted.trim_start();
        let second = word(dotted);
        if second == 0 {
            return None;
        }
        qualifier = Some(name);
        name = &dotted[..second];
        after = dotted[second..].trim_start();
    }
    if let Some(arguments) = after.strip_prefix('[') {
        let close = arguments.find([']', '\n'])?;
        if arguments.as_bytes()[close] != b']' {
            return None;
        }
        after = arguments[close + 1..].trim_start();
    }
    let open = *after.as_bytes().first()?;
    if !matches!(open, b'(' | b'{') {
        return None;
    }
    if qualifier.is_some_and(|qualifier| is_go_outside_package(qualifier, file_path, context)) {
        return Some(PackageValueType::NoProjectMethod);
    }
    // Nor is anything linked through a name two of the project's imports
    // share.
    let dir = match qualifier {
        Some(qualifier) => match go_qualifier_package_dir(qualifier, file_path, context) {
            GoQualifierDir::Ambiguous => return Some(PackageValueType::NoProjectMethod),
            found => found.dir(),
        },
        None => Some(package_dir_of(file_path)),
    };
    let written = qualifier.map_or_else(
        || name.to_string(),
        |qualifier| format!("{qualifier}.{name}"),
    );
    if open == b'{' {
        return Some(
            if matches!(name, "chan" | "func" | "interface" | "map" | "struct") {
                PackageValueType::NoProjectMethod
            } else {
                PackageValueType::Written {
                    written,
                    file: file_path.to_string(),
                }
            },
        );
    }
    // A call is a conversion when it names a type of its package.
    let dir = dir?;
    (!package_types(name, &dir, context).is_empty()).then(|| PackageValueType::Written {
        written,
        file: file_path.to_string(),
    })
}

/// The name a Go file's `package` clause gives its package (upstream
/// `goPackageClause`), read from its first 500 lines past block comments,
/// once per file and pass.
pub(crate) fn go_package_clause(
    file_path: &str,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let tables = context.go_tables();
    if let Some(hit) = tables
        .package_clauses
        .lock()
        .ok()
        .and_then(|memo| memo.get(file_path).cloned())
    {
        return hit;
    }
    let found = context.source_facts(file_path).and_then(|facts| {
        package_clause_in((0..facts.line_count().min(500)).map(|index| facts.line(index)))
    });
    if let Ok(mut memo) = tables.package_clauses.lock() {
        memo.insert(file_path.to_string(), found.clone());
    }
    found
}

/// [`go_package_clause`] of a file's lines.
pub(crate) fn package_clause_in<'l>(lines: impl Iterator<Item = &'l str>) -> Option<String> {
    let mut comment = false;
    for line in lines {
        if comment {
            if line.contains("*/") {
                comment = false;
            }
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("/*") && !line.contains("*/") {
            comment = true;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("package")
            && rest.starts_with(char::is_whitespace)
        {
            let rest = rest.trim_start();
            let len = rest.bytes().take_while(|b| is_word_byte(*b)).count();
            if len > 0 && !rest.as_bytes()[0].is_ascii_digit() {
                return Some(rest[..len].to_string());
            }
        }
    }
    None
}

/// A Go call through a variable or constant its package declares at the
/// top level, in this file or another, read by that declaration (upstream
/// `matchGoPackageValueCall`, #2667): the method of the project type it is
/// declared as (0.9), or nothing for a type from outside the project, a
/// predeclared type, a type literal or a value a package from outside the
/// project hands out. `None`, for the strategies after it, when the name is
/// no such declaration where the call is — a local or parameter binds it,
/// the file imports a package by it — when the declarations say no type or
/// disagree (files for other build targets), or when no method of the
/// project type it names is found. A `package foo_test` file in the
/// directory is another package. The declarations are read in path order.
pub(crate) fn match_go_package_value_call(
    receiver: &str,
    method: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    let dir = package_dir_of(&reference.file_path);
    let mut decls: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(receiver)
        .into_iter()
        .filter(|node| {
            node.language == Language::Go
                && matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
                && package_dir_of(&node.file_path) == dir
        })
        .collect();
    if decls.is_empty()
        || context
            .get_import_mappings(&reference.file_path, Language::Go)
            .iter()
            .any(|import| import.local_name == receiver)
        || go_local_decl(receiver, reference, context).is_some()
    {
        return None;
    }
    decls.sort_by(|a, b| (&a.file_path, a.start_line).cmp(&(&b.file_path, b.start_line)));
    let package = go_package_clause(&reference.file_path, context);
    let squeezed = |found: &PackageValueType| match found {
        PackageValueType::Written { written, .. } => Some(
            written
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
        ),
        PackageValueType::NoProjectMethod => None,
    };
    let mut found: Option<PackageValueType> = None;
    for decl in &decls {
        if go_package_clause(&decl.file_path, context) != package {
            continue;
        }
        let this = go_package_value_type(decl, context)?;
        if found
            .as_ref()
            .is_some_and(|before| squeezed(before) != squeezed(&this))
        {
            return None;
        }
        found = Some(this);
    }
    let (written, file) = match found? {
        PackageValueType::NoProjectMethod => return Some(None),
        PackageValueType::Written { written, file } => (written, file),
    };
    let Some(named) = go_named_type(&written) else {
        return Some(None);
    };
    if is_go_outside_type(&named, &file, context) {
        return Some(None);
    }
    let (qualifier, name) = match named.split_once('.') {
        Some((qualifier, name)) => (Some(qualifier), name),
        None => (None, named.as_str()),
    };
    if qualifier.is_none() && GO_BUILTIN_FIELD_TYPES.contains(&name) {
        return Some(None);
    }
    let pkg_dir = match qualifier {
        Some(qualifier) => match go_qualifier_package_dir(qualifier, &file, context) {
            GoQualifierDir::Dir(dir) => dir,
            // Through a name two of the project's imports share, nothing.
            GoQualifierDir::Ambiguous => return Some(None),
            GoQualifierDir::Unbound | GoQualifierDir::NotProject => return None,
        },
        None => package_dir_of(&file),
    };
    if package_types(name, &pkg_dir, context).is_empty() {
        return None;
    }
    // A project type whose methods aren't found is left to the strategies
    // after this: a type defined over an interface has methods its node
    // doesn't carry.
    crate::name_matcher::resolve_method_on_type(
        name,
        method,
        reference,
        context,
        0.9,
        ResolvedBy::InstanceMethod,
        Some(&pkg_dir),
        0,
    )
    .map(Some)
}

/// What a Go parameter or local holds where a call goes through it, by its
/// declaration in scope there (upstream `GoLocalValue`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GoLocalValue {
    /// The project type it is written or asserted as (`func(context
    /// *Context)`, `user *models.User`, `parser := &files{…}`).
    Type(GoProjectType),
    /// The directory of the project package its value comes from, when a
    /// call says so (`trace := traceutil.Get(ctx)`, `context :=
    /// NewSecurityContext(…)`), or `None` when nothing does (a range value).
    Origin(Option<String>),
}

/// [`GoLocalValue`] of `local`, the declaration of `name` in scope at
/// `reference` (upstream `goLocalValue`, #2489); `None` for a value with no
/// method the project declares: a type from outside the project or a
/// predeclared one, or what an outside package's function hands out
/// (`scanner := bufio.NewScanner(f)`, `url, err := url.Parse(s)`).
pub(crate) fn go_local_value(
    name: &str,
    local: &crate::go_scope::GoDecl,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<GoLocalValue> {
    let written = go_asserted_local_type(name, reference, context).or(local.declared_type.clone());
    if let Some(told) = written.and_then(|written| go_written_type(&written, reference, context)) {
        return told.map(GoLocalValue::Type);
    }
    // The function the declaration calls for its value, `:=` or `var` spec,
    // generic or not: one of a package from outside the project hands out
    // none of the project's methods, and what a function of the project
    // hands out is what its declaration says it returns, so a first result
    // of a type from outside the project or a predeclared one has none
    // either, however few of them bear the name called (`log :=
    // global.GetSlogger()` returning `*zap.SugaredLogger`).
    if let Some(call) = &local.source_call {
        let dir = match &call.qualifier {
            Some(qualifier) => go_qualifier_package_dir(qualifier, &reference.file_path, context),
            None => GoQualifierDir::Dir(package_dir_of(&reference.file_path)),
        };
        match dir {
            // A value an outside package's function hands out, or one
            // through a name two of the project's imports share, through
            // which nothing is linked.
            GoQualifierDir::NotProject | GoQualifierDir::Ambiguous => return None,
            GoQualifierDir::Dir(dir)
                if call.result == 0
                    && go_first_result_has_no_project_methods(
                        &call.function,
                        &dir,
                        reference,
                        context,
                    ) =>
            {
                return None;
            }
            _ => {}
        }
    }
    let origin = if local.callee.is_some() {
        GoQualifierDir::Dir(package_dir_of(&reference.file_path))
    } else {
        local
            .from
            .as_deref()
            .map_or(GoQualifierDir::Unbound, |from| {
                go_qualifier_package_dir(from, &reference.file_path, context)
            })
    };
    match origin {
        GoQualifierDir::NotProject | GoQualifierDir::Ambiguous => None,
        GoQualifierDir::Dir(dir) => Some(GoLocalValue::Origin(Some(dir))),
        GoQualifierDir::Unbound => Some(GoLocalValue::Origin(None)),
    }
}

/// Whether the Go function `function` of the package in `dir` is declared
/// to return first a type with none of the project's methods, read in its
/// own file as [`go_has_no_project_methods`] reads a declared type: one
/// written through an import of a package from outside the project
/// (`*zap.SugaredLogger`, `(*zap.Logger, error)`) or a predeclared one. A
/// declaration that says so settles it for every declaration of the name.
fn go_first_result_has_no_project_methods(
    function: &str,
    dir: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    context
        .get_nodes_by_name_shared(function)
        .iter()
        .filter(|node| {
            node.language == Language::Go
                && node.kind == NodeKind::Function
                && package_dir_of(&node.file_path) == dir
        })
        .any(|node| {
            go_first_result_named(node).is_some_and(|named| {
                let at = RefView {
                    file_path: node.file_path.clone(),
                    ..reference.clone()
                };
                go_has_no_project_methods(&named, &at, context)
            })
        })
}

/// The named type a Go function's node says it returns first, as its
/// signature writes it: the node's return type, with the qualifier its
/// results write before it (`zap.SugaredLogger` for `() *zap.SugaredLogger`,
/// `zap.Logger` for `() (*zap.Logger, error)`, `Logger` for `() *Logger`).
fn go_first_result_named(node: &Node) -> Option<String> {
    let base = node
        .return_type
        .as_deref()
        .filter(|base| is_identifier(base))?;
    let signature = node.signature.as_deref()?;
    // The parameters come first, in their parentheses.
    let mut depth = 0usize;
    let mut end = None;
    for (at, byte) in signature.bytes().enumerate() {
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    end = Some(at + 1);
                    break;
                }
            }
            _ => {}
        }
    }
    let results = &signature[end?..];
    let bytes = results.as_bytes();
    let at = results.match_indices(base).map(|(at, _)| at).find(|&at| {
        (at == 0 || !is_word_byte(bytes[at - 1]))
            && bytes.get(at + base.len()).is_none_or(|b| !is_word_byte(*b))
    })?;
    let before = results[..at].trim_end();
    let qualifier = before.strip_suffix('.').map(|rest| {
        let rest = rest.trim_end();
        let start = rest
            .bytes()
            .rposition(|b| !is_word_byte(b))
            .map_or(0, |found| found + 1);
        &rest[start..]
    });
    Some(
        match qualifier.filter(|qualifier| is_identifier(qualifier)) {
            Some(qualifier) => format!("{qualifier}.{base}"),
            None => base.to_string(),
        },
    )
}

/// The declaration of the Go parameter or local `name` in scope at
/// `reference`.
pub(crate) fn go_local_decl(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<crate::go_scope::GoDecl> {
    context
        .source_facts(&reference.file_path)?
        .go_scope_index()
        .local_decl(name, reference.line, reference.column)
}

/// Whether a dotted Go call through a name taken for a standard-library
/// package is made on a parameter or local of the function around it that
/// may hold one of the project's values (upstream `isGoProjectLocalCall`,
/// #2489): gin's `context.AbortWithError(…)` in `func(context *Context)`,
/// harbor's `context.IsAuthenticated()` after `context :=
/// NewSecurityContext(…)`.
pub(crate) fn is_go_project_local_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    if reference.reference_kind != EdgeKind::Calls {
        return false;
    }
    let Some((name, _)) = reference.reference_name.split_once('.') else {
        return false;
    };
    if name.is_empty() {
        return false;
    }
    go_local_decl(name, reference, context)
        .is_some_and(|local| go_local_value(name, &local, reference, context).is_some())
}

/// A call through a Go parameter or local named like a standard-library
/// package, resolved by what its declaration says, never by its name
/// (upstream `matchGoStdlibNamedLocalCall`, #2489): `plugin`, `printer`,
/// `path` and `user` fit many of a big tree's types.
/// - A project type calls its own method, an interface's or one embedding
///   promotes into it, or nothing.
/// - A value a function of the project hands out calls a method of that
///   function's package: the one of a type named like the variable, or the
///   only one of its name there (0.8).
/// - Any other value, or one whose package declares no method of the name,
///   calls only a method no other type of the project declares, and none
///   named like one of the standard library's (0.7).
pub(crate) fn match_go_stdlib_named_local_call(
    receiver: &str,
    method: &str,
    value: &GoLocalValue,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let origin = match value {
        GoLocalValue::Type(found) => {
            return crate::name_matcher::resolve_method_on_type(
                &found.name,
                method,
                reference,
                context,
                0.9,
                ResolvedBy::InstanceMethod,
                Some(&found.dir),
                0,
            );
        }
        GoLocalValue::Origin(origin) => origin,
    };
    let in_test = codegraph_core::file_class::is_test_path(&reference.file_path);
    let methods: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(method)
        .into_iter()
        .filter(|node| {
            node.kind == NodeKind::Method
                && node.language == Language::Go
                && node.id != reference.from_node_id
                && (in_test || !codegraph_core::file_class::is_test_path(&node.file_path))
        })
        .collect();
    let own: Vec<&Arc<Node>> = origin.as_deref().map_or_else(Vec::new, |origin| {
        methods
            .iter()
            .filter(|node| package_dir_of(&node.file_path) == origin)
            .collect()
    });
    if !own.is_empty() {
        let qualified = format!("{receiver}::{method}");
        let named: Vec<&Arc<Node>> = own
            .iter()
            .copied()
            .filter(|node| node.qualified_name == qualified)
            .collect();
        let pool = if named.is_empty() { own } else { named };
        return (pool.len() == 1).then(|| {
            ResolvedRef::new(
                reference.clone(),
                pool[0].id.clone(),
                0.8,
                ResolvedBy::InstanceMethod,
            )
        });
    }
    (methods.len() == 1 && !crate::go_calls::is_go_std_method(method)).then(|| {
        ResolvedRef::new(
            reference.clone(),
            methods[0].id.clone(),
            0.7,
            ResolvedBy::InstanceMethod,
        )
    })
}

/// Whether `name` at `reference` is a Go local bound from a type assertion
/// whose type [`go_written_type`] can tell, so that the call through it is
/// that type's to resolve (upstream `isGoAssertedLocal`): after `parser, ok
/// := b.(balancer.ConfigParser)`, `parser` is not the standard library's
/// package.
pub(crate) fn is_go_asserted_local(
    name: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    go_asserted_local_type(name, reference, context)
        .is_some_and(|written| go_written_type(&written, reference, context).is_some())
}

/// Whether `name` is one of the standard-library packages a dotted Go
/// reference through it is taken to call, unless the name is a parameter or
/// local where the call is written.
pub fn is_go_stdlib_package_name(name: &str) -> bool {
    crate::resolver::is_go_stdlib_package(name)
}

/// The types that came to declare a method or no longer do, for a sync's
/// Go lane: whether a call written through a receiver may be guessed by its
/// name to be a method of one of them, the receiver sharing a word with the
/// type's name, the test every guess by the receiver's name makes first
/// (`receiver_names_owner`, receiver words). The owners' words are read
/// once, so a receiver is tested once however many owners there are.
#[derive(Debug, Default)]
pub struct GoOwnersWords(crate::kotlin_scope::OwnersWords);

impl GoOwnersWords {
    pub fn of<'o>(owners: impl IntoIterator<Item = &'o str>) -> Self {
        Self(crate::kotlin_scope::OwnersWords::of(owners))
    }

    /// Whether a call written through `receiver` may be guessed to be a
    /// method of one of the owners.
    pub fn may_name_one(&self, receiver: &str) -> bool {
        self.0.shared_by(receiver)
    }
}

/// Whether a dotted Go call `reference` goes through a parameter or local
/// named like a standard-library package, by the scope reader resolution
/// reads the file with ([`is_go_project_local_call`]'s first test:
/// `context` in `context.IsAuthenticated()` after `context :=
/// NewSecurityContext()`).
pub fn is_go_stdlib_named_local_call_at(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    reference
        .reference_name
        .split_once('.')
        .is_some_and(|(name, _)| {
            !name.is_empty()
                && crate::resolver::is_go_stdlib_package(name)
                && go_local_decl(name, reference, context).is_some()
        })
}

/// Whether resolution keeps a Go reference off every Go node of the
/// project ([`is_go_external_qualified`], which every strategy's answer
/// passes through but a framework's): written through an import of a
/// package from outside the project's modules (`assert.Equal(…)`) with no
/// parameter or local of the name where it is written, or a call on one
/// declared as such a package's type. No method a type of the project
/// comes to declare settles it.
pub fn is_go_reference_through_an_outside_package(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    is_go_external_qualified(reference, context)
}

/// The named type a Go function's node says it returns first, as the rule
/// for a local named like a standard-library package reads it
/// ([`go_local_value`]): `zap.SugaredLogger` for `() *zap.SugaredLogger`,
/// `Logger` for `() (*Logger, error)`.
pub fn go_function_first_result(node: &Node) -> Option<String> {
    go_first_result_named(node)
}

/// Whether the Go import path `source`, imported in `file_path`, is of a
/// package from outside the project's modules (upstream
/// `isGoOutsideImport`).
pub fn is_go_outside_import_path(
    source: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
) -> bool {
    !(source.starts_with('.')
        || source.contains("/internal/")
        || go_import_package_dir(source, Some(file_path), context).is_some())
}

/// Whether `name` is one of the predeclared Go types (`error`, `string`),
/// which have none of the project's methods.
pub fn is_go_predeclared_type(name: &str) -> bool {
    GO_BUILTIN_FIELD_TYPES.contains(&name)
}

/// Whether the Go file `file_path` binds a parameter or local named like a
/// standard-library package from a call of one of `functions` (`log :=
/// global.GetSlogger()`, `var log = global.GetSlogger()`), read with the
/// scope reader resolution reads it with: what the function is declared to
/// return decides whether a call through it may reach the project's
/// methods ([`go_local_value`]). `None` for a file that can't be read.
pub fn go_file_takes_stdlib_named_local_from(
    file_path: &str,
    functions: &std::collections::BTreeSet<String>,
    context: &dyn ResolutionContext,
) -> Option<bool> {
    let facts = context.source_facts(file_path)?;
    Some(facts.go_scope_index().declarations().any(|(name, decls)| {
        crate::resolver::is_go_stdlib_package(name)
            && decls.iter().any(|decl| {
                decl.source_call
                    .as_ref()
                    .is_some_and(|call| functions.contains(&call.function))
            })
    }))
}

/// Whether `qualifier` in the Go file `file_path` binds the project package
/// at one of `dirs` ([`go_qualifier_package_dir`]).
pub fn go_qualifier_names_a_dir(
    qualifier: &str,
    file_path: &str,
    context: &dyn ResolutionContext,
    dirs: &std::collections::BTreeSet<String>,
) -> bool {
    go_qualifier_package_dir(qualifier, file_path, context)
        .dir()
        .is_some_and(|dir| dirs.contains(&dir))
}

/// Whether the Go source `text` may bind a parameter or local named like a
/// standard-library package from a call of one of `functions`, read without
/// its scopes: a test [`go_file_takes_stdlib_named_local_from`] answers
/// `true` for no file this answers `false` for. The scope reader records such
/// a binding at a `:=` or a `var` spec's `=`, from the names written right
/// before it, separated by commas, to a call that starts on the same line
/// after it, over the file's code without its comments and strings; a line
/// may hold several (gofmt keeps a short function literal's body on its
/// line: `cleanup := func() { log := global.GetSlogger(); … }`). So each
/// `:=` and `=` of a line (not `==`, `!=`, `<=` or `>=`) is read: a name of a
/// standard-library package among the names before it, and one of
/// `functions` after it on the line, a word as the scope reader's patterns
/// read one ([`crate::go_scope::go_words`]: `GetSloggerÜ` is one word).
pub fn go_text_may_bind_stdlib_named_local_from(
    text: &str,
    functions: &std::collections::BTreeSet<String>,
) -> bool {
    // Every such binding writes the function's name.
    if !functions
        .iter()
        .any(|function| text.contains(function.as_str()))
    {
        return false;
    }
    let code = crate::go_scope::blank_go_code(text);
    code.lines()
        .any(|line| line_may_bind_stdlib_named_local_from(line, functions))
}

fn line_may_bind_stdlib_named_local_from(
    line: &str,
    functions: &std::collections::BTreeSet<String>,
) -> bool {
    let bytes = line.as_bytes();
    // A source function's name is read as the scope reader reads it.
    let calls_one =
        |from: usize| crate::go_scope::go_words(&line[from..]).any(|word| functions.contains(word));
    for at in 0..bytes.len() {
        if bytes[at] != b'='
            || bytes.get(at + 1) == Some(&b'=')
            || (at > 0 && matches!(bytes[at - 1], b'=' | b'!' | b'<' | b'>'))
        {
            continue;
        }
        // The names before it, right to left, as the scope reader reads
        // them: identifiers, commas between, spaces and tabs around.
        let mut p = if at > 0 && bytes[at - 1] == b':' {
            at - 1
        } else {
            at
        };
        let mut std_named = false;
        loop {
            while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
                p -= 1;
            }
            let mut s = p;
            while s > 0 && is_word_byte(bytes[s - 1]) {
                s -= 1;
            }
            if s == p || bytes[s].is_ascii_digit() || (s > 0 && bytes[s - 1] == b'.') {
                break;
            }
            std_named |= crate::resolver::is_go_stdlib_package(&line[s..p]);
            p = s;
            while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
                p -= 1;
            }
            if p == 0 || bytes[p - 1] != b',' {
                break;
            }
            p -= 1;
        }
        if std_named && calls_one(at + 1) {
            return true;
        }
    }
    false
}

/// The project packages a Go file dot-imports (`import .
/// "example.com/app/storage"`), by directory: their names it reads bare
/// (upstream `goDotImportDirs`).
pub fn go_dot_import_dirs(file_path: &str, context: &dyn ResolutionContext) -> Vec<String> {
    let Some(facts) = context.source_facts(file_path) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for index in 0..facts.line_count() {
        let line = facts.line(index);
        // The imports come before any other declaration.
        if ["func", "type", "var", "const"].iter().any(|keyword| {
            line.strip_prefix(keyword).is_some_and(|rest| {
                rest.chars()
                    .next()
                    .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
            })
        }) {
            break;
        }
        let rest = line.trim_start();
        let rest = rest
            .strip_prefix("import")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map_or(rest, str::trim_start);
        let Some(rest) = rest.strip_prefix('.') else {
            continue;
        };
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let Some(path) = rest
            .trim_start()
            .strip_prefix('"')
            .and_then(|rest| rest.split_once('"'))
            .map(|(path, _)| path)
        else {
            continue;
        };
        if let Some(dir) = go_import_package_dir(path, Some(file_path), context) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Whether `candidate` lives in the project package a Go reference is written
/// through, when it is one (upstream `isInGoQualifierPackage`):
/// `store.Manager` names the `Manager` of the directory the `store` import
/// maps to, never a same-named symbol of another package (#2322).
pub(crate) fn is_in_go_qualifier_package(
    candidate: &Node,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    // A package never holds a method: a call or method value landing on one
    // is made through a variable that shadows the import — prometheus's
    // `labels := &maxHeap{}`, then `labels.get()`.
    if candidate.kind == NodeKind::Method
        && (reference.reference_kind == EdgeKind::Calls || reference.is_function_ref)
    {
        return true;
    }
    let qualification = go_ref_qualification(reference, context);
    // Through a name two of the project's imports share, no package's.
    if qualification.ambiguous {
        return false;
    }
    let Some(import) = qualification.imported else {
        return true;
    };
    go_import_package_dir(&import.source, Some(&reference.file_path), context)
        .is_none_or(|dir| package_dir_of(&candidate.file_path) == dir)
}

/// The node kinds a Go `type` declaration produces (upstream `GO_TYPE_KINDS`).
pub(crate) fn is_go_type_kind(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Struct | NodeKind::Interface | NodeKind::TypeAlias
    )
}

/// The declarations of the Go type `type_name` in the package at `pkg_dir`.
fn package_types(
    type_name: &str,
    pkg_dir: &str,
    context: &dyn ResolutionContext,
) -> Vec<Arc<Node>> {
    context
        .get_nodes_by_name_shared(type_name)
        .into_iter()
        .filter(|node| {
            node.language == Language::Go
                && is_go_type_kind(node.kind)
                && package_dir_of(&node.file_path) == pkg_dir
        })
        .collect()
}

/// A Go declaration line without its `//` and single-line `/* */` comments.
pub(crate) fn strip_go_line_comments(line: &str) -> String {
    let line = line.split("//").next().unwrap_or(line);
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(open) = rest.find("/*") {
        out.push_str(&rest[..open]);
        match rest[open + 2..].find("*/") {
            Some(close) => rest = &rest[open + 2 + close + 2..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a Go struct or interface declaration's text embeds, as written: each
/// member that is nothing but a type (`BaseAPI`, `*cached.BaseManager`,
/// `ReadView`, optionally tagged), one per line or `;`-separated, as
/// `(qualifier, name)`.
pub fn written_embeddings(declaration: &str) -> Vec<(Option<String>, String)> {
    let (Some(open), Some(close)) = (declaration.find('{'), declaration.rfind('}')) else {
        return Vec::new();
    };
    if close <= open {
        return Vec::new();
    }
    let mut body = declaration[open + 1..close].to_string();
    // Members of a nested anonymous struct are not this type's.
    while let Some(inner) = innermost_braces(&body) {
        body.replace_range(inner, "");
    }
    body.split(['\n', ';'])
        .filter_map(embedded_member)
        .collect()
}

/// The range of the first `{…}` with no brace inside (upstream's
/// `/\{[^{}]*\}/`).
fn innermost_braces(text: &str) -> Option<std::ops::Range<usize>> {
    let mut open = None;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => open = Some(at),
            b'}' => {
                if let Some(start) = open {
                    return Some(start..at + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// A struct or interface member that is nothing but a type (upstream's
/// `/^\s*\*?\s*([A-Za-z_]\w*)(?:\.([A-Za-z_]\w*))?\s*(?:\[[^\]]*\])?\s*(?:`[^`]*`|"[^"]*")?\s*$/`).
fn embedded_member(member: &str) -> Option<(Option<String>, String)> {
    let mut rest = member.trim_start();
    rest = rest.strip_prefix('*').unwrap_or(rest).trim_start();
    let first_end = rest
        .bytes()
        .position(|b| !is_word_byte(b))
        .unwrap_or(rest.len());
    let first = &rest[..first_end];
    if !is_identifier(first) {
        return None;
    }
    rest = &rest[first_end..];
    let mut qualifier = None;
    let mut name = first.to_string();
    if let Some(after) = rest.strip_prefix('.') {
        let end = after
            .bytes()
            .position(|b| !is_word_byte(b))
            .unwrap_or(after.len());
        let second = &after[..end];
        if !is_identifier(second) {
            return None;
        }
        qualifier = Some(first.to_string());
        name = second.to_string();
        rest = &after[end..];
    }
    rest = rest.trim_start();
    if let Some(after) = rest.strip_prefix('[') {
        let close = after.find(']')?;
        rest = after[close + 1..].trim_start();
    }
    for quote in ['`', '"'] {
        if let Some(after) = rest.strip_prefix(quote) {
            let close = after.find(quote)?;
            rest = after[close + 1..].trim_start();
            break;
        }
    }
    rest.trim().is_empty().then_some((qualifier, name))
}

/// The project types a Go struct or interface embeds, with the directory of
/// the package that declares each (upstream `goEmbeddedTypes`). An embedded
/// type from outside the project's packages (`suite.Suite`, `sync.Mutex`)
/// has no project methods and is left out, as is one whose package cannot be
/// told.
pub(crate) fn embedded_types(
    type_node: &Node,
    context: &dyn ResolutionContext,
) -> Arc<Vec<GoTypeRef>> {
    let tables = context.go_tables();
    if let Some(hit) = tables
        .embeds
        .lock()
        .ok()
        .and_then(|memo| memo.get(&type_node.id).cloned())
    {
        return hit;
    }
    let mut out = Vec::new();
    if let Some(facts) = context.source_facts(&type_node.file_path) {
        let start = usize::try_from(type_node.start_line.saturating_sub(1)).unwrap_or(0);
        let end = usize::try_from(type_node.end_line.max(type_node.start_line))
            .unwrap_or(0)
            .min(facts.line_count());
        let declaration: Vec<String> = (start..end)
            .map(|index| strip_go_line_comments(facts.line(index)))
            .collect();
        for (qualifier, name) in written_embeddings(&declaration.join("\n")) {
            let pkg_dir = match qualifier {
                Some(qualifier) => {
                    go_qualifier_package_dir(&qualifier, &type_node.file_path, context).dir()
                }
                None => Some(package_dir_of(&type_node.file_path)),
            };
            if let Some(pkg_dir) = pkg_dir {
                out.push(GoTypeRef { name, pkg_dir });
            }
        }
    }
    let out = Arc::new(out);
    if let Ok(mut memo) = tables.embeds.lock() {
        memo.insert(type_node.id.clone(), Arc::clone(&out));
    }
    out
}

/// `method_name` on the Go type `type_name` the package at `pkg_dir`
/// declares (upstream `resolveGoMethodInPackage`, #2323): only that
/// package's `<type_name>::<method_name>` counts, then the types its
/// declaration embeds. `None` when the package declares no such type (a dot
/// import, a file that is not indexed): the caller then resolves by name as
/// before. `Some(None)` is no edge.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_go_method_in_package(
    type_name: &str,
    method_name: &str,
    pkg_dir: &str,
    matches: &[Arc<Node>],
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
    depth: u32,
) -> Option<Option<ResolvedRef>> {
    let own: Vec<Arc<Node>> = matches
        .iter()
        .filter(|method| package_dir_of(&method.file_path) == pkg_dir)
        .cloned()
        .collect();
    if !own.is_empty() {
        return Some(own_package_method(own, reference, confidence, resolved_by));
    }
    let types = package_types(type_name, pkg_dir, context);
    if types.is_empty() {
        return None;
    }
    if depth >= 4 {
        return Some(None);
    }
    let mut unplaced = 0;
    for declaration in &types {
        // An alias is the type it names, and has that type's methods
        // (upstream #2417).
        if let Some(aliased) = alias_target(declaration, context) {
            match aliased {
                Some(target) => {
                    if let Some(via) = crate::name_matcher::resolve_method_on_type(
                        &target.name,
                        method_name,
                        reference,
                        context,
                        confidence,
                        resolved_by,
                        Some(&target.pkg_dir),
                        depth + 1,
                    ) {
                        return Some(Some(via));
                    }
                }
                None => unplaced += 1,
            }
            continue;
        }
        for embedded in embedded_types(declaration, context).iter() {
            if let Some(via) = crate::name_matcher::resolve_method_on_type(
                &embedded.name,
                method_name,
                reference,
                context,
                confidence,
                resolved_by,
                Some(&embedded.pkg_dir),
                depth + 1,
            ) {
                return Some(Some(via));
            }
        }
    }
    // An alias of a type from outside the project (`type Ctx =
    // context.Context`) or of no named type declares nothing here: the method
    // is looked up by name, as it was before aliases had nodes.
    if unplaced == types.len() {
        return None;
    }
    Some(None)
}

/// The one of a package's methods `own` (at least one, of the name called,
/// declared on the receiver's type) a reference takes: the call site's
/// file's first; a method value only when there is one.
fn own_package_method(
    own: Vec<Arc<Node>>,
    reference: &RefView,
    confidence: f64,
    resolved_by: ResolvedBy,
) -> Option<ResolvedRef> {
    if reference.is_function_ref && own.len() != 1 {
        return None;
    }
    let ordered = crate::name_matcher::prefer_call_site_file(own, &reference.file_path);
    Some(ResolvedRef::new(
        reference.clone(),
        ordered[0].id.clone(),
        confidence,
        resolved_by,
    ))
}

/// The method `method_name` the project package at `pkg_dir` declares on
/// `type_name`, a receiver's type the package's indexed files declare no
/// type node of ([`GoDeclaredPackage::Untyped`]): read from those methods
/// alone, as the package's own are when the type has a node
/// ([`resolve_go_method_in_package`]). With no such method, none: nothing
/// is promoted into a type whose declaration isn't read, and no type of the
/// name is looked up in another package.
pub(crate) fn go_untyped_receiver_method(
    type_name: &str,
    method_name: &str,
    pkg_dir: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
) -> Option<ResolvedRef> {
    let want = format!("{type_name}::{method_name}");
    let own: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(method_name)
        .into_iter()
        .filter(|method| {
            method.kind == NodeKind::Method
                && method.language == Language::Go
                && (method.qualified_name == want
                    || method.qualified_name.ends_with(&format!("::{want}")))
                && package_dir_of(&method.file_path) == pkg_dir
        })
        .collect();
    if own.is_empty() {
        return None;
    }
    own_package_method(own, reference, confidence, resolved_by)
}

/// The type a Go alias names, with the directory of the package that
/// declares it (upstream `goAliasTarget`, #2417): `mvccpb.Event` for `type
/// Event = mvccpb.Event`, `Local` for `type Ptr = *Local`, `List` for `type
/// Items[T any] = List[T]`, read from the declaration as an embedding is.
/// `Some(None)` for an alias of anything else: a type from outside the
/// project's packages, a predeclared one, a `func(…)` or `map[…]…`. `None`
/// when the node is no alias: a struct, an interface, or a defined type
/// (`type Dur int`), which declares a type of its own.
fn alias_target(type_node: &Node, context: &dyn ResolutionContext) -> Option<Option<GoTypeRef>> {
    if type_node.kind != NodeKind::TypeAlias {
        return None;
    }
    let facts = context.source_facts(&type_node.file_path)?;
    let start = usize::try_from(type_node.start_line.saturating_sub(1)).unwrap_or(0);
    let end = usize::try_from(type_node.end_line.max(type_node.start_line))
        .unwrap_or(0)
        .min(facts.line_count());
    let column = usize::try_from(type_node.start_column.max(0)).unwrap_or(0);
    // From the alias's name, where the node starts, to the end of its type.
    let declaration = (start..end)
        .map(|index| {
            let line = facts.line(index);
            let line = if index == start {
                line.get(column..).unwrap_or_default()
            } else {
                line
            };
            strip_go_line_comments(line)
        })
        .collect::<Vec<_>>()
        .join(" ");
    let rest = &declaration[alias_head_end(&declaration)?..];
    Some(alias_named_type(rest).and_then(|(qualifier, name)| {
        let pkg_dir = match &qualifier {
            Some(qualifier) => {
                go_qualifier_package_dir(qualifier, &type_node.file_path, context).dir()
            }
            None => Some(package_dir_of(&type_node.file_path)),
        }?;
        (qualifier.is_some() || !GO_BUILTIN_FIELD_TYPES.contains(&name.as_str()))
            .then_some(GoTypeRef { name, pkg_dir })
    }))
}

/// Where the type of an alias declaration starts, past `Name =` or `Name[T
/// any] =` (upstream's `/^\s*[A-Za-z_]\w*\s*(?:\[[^\]]*\])?\s*=/`); `None` for
/// a defined type, which has no `=` there.
fn alias_head_end(declaration: &str) -> Option<usize> {
    let mut at = declaration.len() - declaration.trim_start().len();
    let bytes = declaration.as_bytes();
    if at >= bytes.len() || !(bytes[at].is_ascii_alphabetic() || bytes[at] == b'_') {
        return None;
    }
    while at < bytes.len() && is_word_byte(bytes[at]) {
        at += 1;
    }
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    if at < bytes.len() && bytes[at] == b'[' {
        let close = declaration[at..].find(']')?;
        at += close + 1;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
    }
    (at < bytes.len() && bytes[at] == b'=').then_some(at + 1)
}

/// The named type an alias's right-hand side is: `T`, `*T` or `pkg.T`, each
/// perhaps with type arguments (upstream's
/// `/^\s*(?:\*\s*)?([A-Za-z_]\w*)(?:\s*\.\s*([A-Za-z_]\w*))?\s*(?:\[.*\])?\s*;?\s*$/`),
/// as `(qualifier, name)`.
fn alias_named_type(text: &str) -> Option<(Option<String>, String)> {
    let mut rest = text.trim_start();
    if let Some(after) = rest.strip_prefix('*') {
        rest = after.trim_start();
    }
    let word = |text: &str| -> usize {
        text.bytes()
            .position(|b| !is_word_byte(b))
            .unwrap_or(text.len())
    };
    let first_end = word(rest);
    let first = &rest[..first_end];
    if !is_identifier(first) {
        return None;
    }
    rest = &rest[first_end..];
    let mut result = (None, first.to_string());
    let trimmed = rest.trim_start();
    if let Some(after) = trimmed.strip_prefix('.') {
        let after = after.trim_start();
        let end = word(after);
        let second = &after[..end];
        if !is_identifier(second) {
            return None;
        }
        result = (Some(first.to_string()), second.to_string());
        rest = &after[end..];
    }
    let mut tail = rest.trim();
    if tail.starts_with('[') {
        // `(?:\[.*\])?`: a bracketed run to the last `]`.
        let close = tail.rfind(']')?;
        tail = tail[close + 1..].trim();
    }
    let tail = tail.strip_suffix(';').unwrap_or(tail).trim();
    tail.is_empty().then_some(result)
}

/// The type a field of `declaration` (a Go struct) is declared with, as
/// written (upstream's `\bfield\s+\*?\[?\]?([A-Za-z_][\w.]*)`, read line by
/// line with comments stripped).
pub fn written_field_type(declaration_lines: &[String], field: &str) -> Option<String> {
    for line in declaration_lines {
        let mut from = 0;
        while let Some(found) = line[from..].find(field) {
            let at = from + found;
            from = at + field.len();
            if line[..at].bytes().next_back().is_some_and(is_word_byte) {
                continue;
            }
            let mut rest = &line[at + field.len()..];
            if rest.bytes().next().is_some_and(is_word_byte) {
                continue;
            }
            let trimmed = rest.trim_start();
            if trimmed.len() == rest.len() {
                continue;
            }
            rest = trimmed;
            rest = rest.strip_prefix('*').unwrap_or(rest);
            rest = rest.strip_prefix('[').unwrap_or(rest);
            rest = rest.strip_prefix(']').unwrap_or(rest);
            if !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
                continue;
            }
            let end = rest
                .bytes()
                .position(|b| !is_word_byte(b) && b != b'.')
                .unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
    }
    None
}

/// A Go call through a two-hop field chain, `base.field.method()`, which the
/// extractor records by its last receiver segment (`field.method`, KEEP-RUST
/// #1496) at the column where the chain starts: the chain read back from the
/// line, `(base, field)`, when it is that and nothing longer or shorter
/// (upstream emits `base.field.method` for exactly this receiver shape,
/// #1276).
pub(crate) fn go_call_chain(
    reference: &RefView,
    receiver: &str,
    method: &str,
    context: &dyn ResolutionContext,
) -> Option<(String, String)> {
    if reference.language != Language::Go || !is_identifier(receiver) {
        return None;
    }
    let facts = context.source_facts(&reference.file_path)?;
    let index = usize::try_from(reference.line.checked_sub(1)?)
        .ok()
        .filter(|&index| index < facts.line_count())?;
    let line = facts.line(index);
    let column = usize::try_from(reference.column.max(0)).ok()?;
    let (links, end) = selector_chain(line, column);
    let [base, field, called] = links.as_slice() else {
        return None;
    };
    (*field == receiver && *called == method && line[end..].trim_start().starts_with('('))
        .then(|| (base.to_string(), field.to_string()))
}

/// Whether a Go reference `receiver.member` is a link inside a longer
/// selector chain, `s.db.member`, whose receiver is a field rather than the
/// chain's operand: no package qualifies it.
pub(crate) fn is_go_chain_link(reference: &RefView, context: &dyn ResolutionContext) -> bool {
    let Some((receiver, _)) = reference.reference_name.split_once('.') else {
        return false;
    };
    let Some(facts) = context.source_facts(&reference.file_path) else {
        return false;
    };
    let Some(index) = reference
        .line
        .checked_sub(1)
        .and_then(|line| usize::try_from(line).ok())
        .filter(|&index| index < facts.line_count())
    else {
        return false;
    };
    let line = facts.line(index);
    let Ok(column) = usize::try_from(reference.column.max(0)) else {
        return false;
    };
    let (links, _) = selector_chain(line, column);
    links.len() >= 3 && links.first().is_some_and(|operand| *operand != receiver)
}

/// The names of the selector chain a Go expression at `column` of `line`
/// starts with — its operand, then each `.name` — and where it ends.
fn selector_chain(line: &str, column: usize) -> (Vec<&str>, usize) {
    let bytes = line.as_bytes();
    let word_end = |start: usize| {
        let mut end = start;
        while end < bytes.len() && is_word_byte(bytes[end]) {
            end += 1;
        }
        end
    };
    let starts_word =
        |at: usize| at < bytes.len() && (bytes[at].is_ascii_alphabetic() || bytes[at] == b'_');
    if !starts_word(column) || (column > 0 && is_word_byte(bytes[column - 1])) {
        return (Vec::new(), column);
    }
    let mut end = word_end(column);
    let mut links = vec![&line[column..end]];
    loop {
        let mut at = end;
        while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
            at += 1;
        }
        if at >= bytes.len() || bytes[at] != b'.' {
            break;
        }
        at += 1;
        while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
            at += 1;
        }
        if !starts_word(at) {
            break;
        }
        let next = word_end(at);
        links.push(&line[at..next]);
        end = next;
    }
    (links, end)
}

/// Resolve a Go two-hop field chain `base.field.method` (upstream
/// `matchGoFieldChainCall`, #1276, scoped by package since #2361): `base`'s
/// type from the enclosing scope, `field`'s declared type from that struct's
/// own declaration lines (the declaring package's struct first), and the
/// method validated on the field's type in the package declaring it. A field
/// whose type has no project node (`sql.DB`) links nothing.
pub(crate) fn go_field_chain_call(
    base: &str,
    field: &str,
    method: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
    confidence: f64,
    resolved_by: ResolvedBy,
) -> Option<ResolvedRef> {
    // A base bound from a type assertion has the type Go finds for it, or
    // one whose fields the project doesn't declare (upstream #2478).
    let decl = go_receiver_decl(base, reference, context);
    let asserted = match decl.asserted {
        Some(None) => return None,
        Some(Some(asserted)) => Some(asserted),
        None => None,
    };
    // As does one declared as a type from outside the project:
    // `req.URL.Query()` on an `*http.Request` is no project `Request`'s
    // (upstream #2706).
    if let Some(Some(declared)) = &decl.declared
        && go_has_no_project_methods(declared, reference, context)
    {
        return None;
    }
    let (base_type, written) = match &asserted {
        Some(asserted) => (asserted.name.clone(), decl.raw.clone().unwrap_or_default()),
        None => crate::name_matcher::infer_local_receiver_declaration(base, reference, context)?,
    };
    let mut structs: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(&base_type)
        .into_iter()
        .filter(|node| {
            matches!(node.kind, NodeKind::Struct | NodeKind::Class) && node.language == Language::Go
        })
        .collect();
    // The struct the declaring package has is the one the base's type means:
    // Go type names repeat across packages, and another package's
    // same-named struct with a same-named field is not this one (#2323).
    let base_pkg = match &asserted {
        Some(asserted) => Some(asserted.dir.clone()),
        None => match go_declared_type_package(Some(&written), &reference.file_path, context) {
            GoDeclaredPackage::Unknown => None,
            GoDeclaredPackage::Dir(dir) => Some(dir),
            // A struct whose declaration the index doesn't hold has no field
            // to read, and another package's of the name is not it.
            GoDeclaredPackage::Untyped { .. } | GoDeclaredPackage::NoProjectType => return None,
        },
    };
    if let Some(base_pkg) = base_pkg {
        let declared: Vec<Arc<Node>> = structs
            .iter()
            .filter(|node| package_dir_of(&node.file_path) == base_pkg)
            .cloned()
            .collect();
        if !declared.is_empty() || asserted.is_some() {
            structs = declared;
        }
    }
    for declaration in crate::name_matcher::prefer_call_site_file(structs, &reference.file_path) {
        let Some(facts) = context.source_facts(&declaration.file_path) else {
            continue;
        };
        let start = usize::try_from(declaration.start_line.saturating_sub(1)).unwrap_or(0);
        let end = usize::try_from(declaration.end_line.max(0))
            .unwrap_or(0)
            .min(facts.line_count());
        let lines: Vec<String> = (start..end)
            .map(|index| strip_go_line_comments(facts.line(index)))
            .collect();
        for line in &lines {
            let Some(raw_type) = written_field_type(std::slice::from_ref(line), field) else {
                continue;
            };
            // The package declaring the field's type: the struct's own for a
            // bare name, the imported one for a package-qualified name, which
            // is followed only when it is one of the project's packages.
            let pkg_dir = match raw_type.split_once('.') {
                Some((qualifier, _)) => {
                    match go_qualifier_package_dir(qualifier, &declaration.file_path, context).dir()
                    {
                        Some(dir) => dir,
                        None => continue,
                    }
                }
                None => package_dir_of(&declaration.file_path),
            };
            let Some(type_name) = raw_type.rsplit('.').next() else {
                continue;
            };
            if !type_name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                || GO_BUILTIN_FIELD_TYPES.contains(&type_name)
            {
                continue;
            }
            // Nor is an alias of an outside type (`ctx Ctx` with `type Ctx =
            // context.Context`).
            let mut at_struct = reference.clone();
            at_struct.file_path = declaration.file_path.clone();
            if go_has_no_project_methods(&raw_type, &at_struct, context) {
                continue;
            }
            if let Some(resolved) = crate::name_matcher::resolve_method_on_type(
                type_name,
                method,
                reference,
                context,
                confidence,
                resolved_by,
                Some(&pkg_dir),
                0,
            ) {
                return Some(resolved);
            }
        }
    }
    None
}

/// Key prefix of the Go head rows (W4-GO-01): one `project_metadata` row per
/// Go file with a type declaration, written by every full index and
/// migration and kept current by sync.
pub const HEAD_ROW_KEY_PREFIX: &str = "go_heads:";

/// The `project_metadata` key of `file_path`'s head row.
pub fn head_row_key(file_path: &str) -> String {
    format!("{HEAD_ROW_KEY_PREFIX}{file_path}")
}

/// One Go type declaration as resolution reads its text: what it embeds (by
/// name), every name it mentions, a digest of the text itself, so a sync
/// tells a changed field type from an unchanged one, and the import paths
/// each package qualifier it writes (`dep` in `dep.Manager`) is bound to in
/// its file, so a sync tells a retargeted import too, and a second import
/// listed under the qualifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct HeadEntry {
    pub name: String,
    pub embeds: Vec<String>,
    pub mentions: Vec<String>,
    pub digest: String,
    /// `qualifier=import path`, sorted.
    pub imports: Vec<String>,
}

/// A Go file's head row: every struct, interface and type alias, and every
/// package-level variable and constant (upstream #2667: a call through one
/// is read by its spec, which another file of the package may hold), sorted.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeadRow {
    pub entries: Vec<HeadEntry>,
}

impl HeadRow {
    /// The row of a file whose text is `source` and whose nodes are `nodes`.
    pub fn of(source: &str, nodes: &[Node]) -> Self {
        let lines: Vec<&str> = source.lines().collect();
        let file_imports = crate::import_resolver::extract_import_mappings(source, Language::Go);
        let mut entries: Vec<HeadEntry> = nodes
            .iter()
            .filter(|node| node.language == Language::Go && is_go_type_kind(node.kind))
            .map(|node| {
                let start = usize::try_from(node.start_line.saturating_sub(1)).unwrap_or(0);
                let end = usize::try_from(node.end_line.max(node.start_line))
                    .unwrap_or(0)
                    .min(lines.len());
                let declaration = lines
                    .get(start..end.max(start))
                    .unwrap_or_default()
                    .iter()
                    .map(|line| strip_go_line_comments(line))
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut embeds: Vec<String> = written_embeddings(&declaration)
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect();
                embeds.sort();
                embeds.dedup();
                let mut imports: Vec<String> = written_qualifiers(&declaration)
                    .into_iter()
                    .flat_map(|qualifier| bound_imports(qualifier, &file_imports))
                    .collect();
                imports.sort();
                imports.dedup();
                HeadEntry {
                    name: node.name.clone(),
                    embeds,
                    mentions: mentioned_names(&declaration),
                    digest: format!("{:016x}", fnv1a(declaration.as_bytes())),
                    imports,
                }
            })
            .collect();
        // A package-level value's entry is the text its type is read from
        // ([`package_value_spec`]: its spec's line, or for a constant alone
        // in its group the lines up to the spec it repeats), with the file's
        // package clause, which says whose calls it types.
        let clause = package_clause_in(lines.iter().take(500).copied()).unwrap_or_default();
        for node in nodes.iter().filter(|node| {
            node.language == Language::Go
                && matches!(node.kind, NodeKind::Variable | NodeKind::Constant)
        }) {
            let read = package_value_spec(
                |index| lines.get(index).map(|line| (*line).to_string()),
                node.start_line,
                &node.name,
                node.kind == NodeKind::Constant,
            );
            let own = usize::try_from(node.start_line.saturating_sub(1)).unwrap_or(0);
            let first = read.as_ref().map_or(own, |(index, _)| *index);
            let spec = lines
                .get(first..=own.min(lines.len().saturating_sub(1)).max(first))
                .unwrap_or_default()
                .iter()
                .map(|line| strip_go_line_comments(line))
                .collect::<Vec<_>>()
                .join("\n");
            let mut imports: Vec<String> = written_qualifiers(&spec)
                .into_iter()
                .flat_map(|qualifier| bound_imports(qualifier, &file_imports))
                .collect();
            imports.sort();
            imports.dedup();
            let digest_text = format!("package {clause}\n{spec}");
            entries.push(HeadEntry {
                name: node.name.clone(),
                embeds: Vec::new(),
                mentions: mentioned_names(&spec),
                digest: format!("{:016x}", fnv1a(digest_text.as_bytes())),
                imports,
            });
        }
        entries.sort();
        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("go head row encodes")
    }

    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }
}

/// `qualifier=import path` for each of a file's imports listed under
/// `qualifier`: every one, since a name more than one import is listed
/// under names no package from outside the project.
fn bound_imports(qualifier: &str, file_imports: &[ImportMapping]) -> Vec<String> {
    file_imports
        .iter()
        .filter(|import| import.local_name == qualifier)
        .map(|import| format!("{qualifier}={}", import.source))
        .collect()
}

/// The identifiers a declaration's text writes right before a `.` and
/// another identifier: the package qualifiers of its `pkg.Type` names.
fn written_qualifiers(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !(bytes[at].is_ascii_alphabetic() || bytes[at] == b'_')
            || (at > 0 && (is_word_byte(bytes[at - 1]) || bytes[at - 1] == b'.'))
        {
            at += 1;
            continue;
        }
        let mut end = at;
        while end < bytes.len() && is_word_byte(bytes[end]) {
            end += 1;
        }
        if end + 1 < bytes.len()
            && bytes[end] == b'.'
            && (bytes[end + 1].is_ascii_alphabetic() || bytes[end + 1] == b'_')
        {
            out.push(&text[at..end]);
        }
        at = end;
    }
    out
}

/// Every identifier a declaration's text holds, sorted, the predeclared
/// types aside.
fn mentioned_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| is_identifier(word) && !GO_BUILTIN_FIELD_TYPES.contains(word))
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The 64-bit FNV-1a hash: a digest stable across builds.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(path: &str, dir: &str) -> GoModule {
        GoModule {
            module_path: path.to_string(),
            dir: dir.to_string(),
        }
    }

    /// The text test misses no binding the scope reader records of a local
    /// named like a standard-library package from a call: for each such
    /// record of each text, the test of that text with that record's
    /// function answers `true`. The texts write several statements on a line,
    /// nested function literals, an assignment's `=` before the binding,
    /// `==`, `<=` and `!=` around it, `=` and `:=` in strings and comments,
    /// a comment between the names, `var` specs alone, in groups and with
    /// several names, a generic call, an `if` header and an own-package call.
    #[test]
    fn the_text_test_misses_no_binding_the_scope_reader_records() {
        let texts = [
            "package cmd\n\nfunc stop() {\n\tcleanup := func() { log := global.GetSlogger(); log.Info(\"stopped\") }\n\tcleanup()\n}\n",
            "package cmd\n\nfunc wire(srv *Server) {\n\tsrv.OnStop = func() { log := global.GetSlogger(); log.Info(\"stop\") }\n}\n",
            "package cmd\n\nvar hook = func() { var log = global.GetSlogger(); log.Info(\"hook\") }\n",
            "package cmd\n\nfunc f() {\n\ta, b := 1, 2; if a == b { x := func() { y := func() { url, err := neturl.Parse(\"s\"); _ = err; url.Query() }; y() }; x() }\n}\n",
            "package cmd\n\nfunc f() {\n\ts := \"a = b := c\" // d = e := f\n\tlog := global.GetSlogger() /* x := y */\n\t_ = s\n}\n",
            "package cmd\n\nfunc f() {\n\tok := a <= b; ok = a != b; log := global.Get[int](); _ = ok\n}\n",
            "package cmd\n\nfunc f() {\n\tlog /* the logger */, err := global.Open()\n\t_ = err\n}\n",
            "package cmd\n\nfunc f() {\n\tvar (\n\t\tlog, err = global.Pair()\n\t\tpath = filepath.Join(\"a\")\n\t)\n\tvar context, cancel = global.WithCancel(); _ = cancel\n}\n",
            "package cmd\n\nfunc f() {\n\tif log := newLogger(); log != nil {\n\t\tlog.Info()\n\t}\n\tfor context := range global.All() {\n\t}\n\tbytes := bufio.NewScanner(r); sort := own()\n}\n",
            "package cmd\n\nvar (\n\tlog = global.GetSlogger()\n\ttime, errors = global.Clock(), 1\n)\n",
            // Function names with a letter, a combining mark or a full-width
            // digit outside ASCII after their first letter.
            "package cmd\n\nfunc f() {\n\ta, b := 1, 2; _ = a + b; log := global.GetSloggerÜ(); log.Info(\"x\")\n}\n",
            "package cmd\n\nfunc f() {\n\tcontext := global.Ope\u{301}n１(); _ = context\n\tvar url = newURLÜ()\n\tsort := própria(); _ = sort\n}\n",
        ];
        let mut records = 0;
        for text in texts {
            let facts = crate::source_facts::SourceFacts::new(Arc::from(text));
            let index = facts.go_scope_index();
            for (name, decls) in index.declarations() {
                if !crate::resolver::is_go_stdlib_package(name) {
                    continue;
                }
                for decl in decls {
                    let Some(call) = &decl.source_call else {
                        continue;
                    };
                    records += 1;
                    let functions = std::collections::BTreeSet::from([call.function.clone()]);
                    assert!(
                        go_text_may_bind_stdlib_named_local_from(text, &functions),
                        "{name} from {} in\n{text}",
                        call.function
                    );
                }
            }
        }
        // The texts hold the bindings they are written for.
        assert!(records >= 19, "{records} records");
        // And it reads no binding where the line writes none.
        let functions = std::collections::BTreeSet::from(["New".to_string(), "Get".to_string()]);
        for text in [
            "\terr := errors.New(\"x\")\n",
            "\tif log == Get() {\n",
            "\tlog.Info(global.Get())\n",
            "\tlogger := global.Get()\n",
            "\t// log := global.Get()\n",
            "\ts := \"log := global.Get()\"\n",
            "\tlog := global.Other()\n\tNew()\n",
        ] {
            assert!(
                !go_text_may_bind_stdlib_named_local_from(text, &functions),
                "{text}"
            );
        }
        // A binding after another assignment of its line.
        assert!(go_text_may_bind_stdlib_named_local_from(
            "\tsrv.OnStop = func() { log := global.Get(); log.Info() }\n",
            &functions
        ));
    }

    /// A name one import is listed under binds it; of several, the one of a
    /// project package, or the first when every one is from outside the
    /// project; two of the project's leave it ambiguous.
    #[test]
    fn a_name_binds_the_one_project_import_listed_under_it() {
        let text = "package w\n\nimport (\n\t\"math/rand/v2\"\n\t\"golang.org/x/exp/v2\"\n\n\t\"example.com/app/site/v2\"\n\t\"example.com/app/api/v3\"\n\t\"example.com/app/old/v3\"\n\tz \"go.uber.org/zap\"\n)\n";
        let imports = crate::import_resolver::extract_import_mappings(text, Language::Go);
        let project = |import: &ImportMapping| import.source.starts_with("example.com/app/");
        let source = |bound: GoBound<'_>| match bound {
            GoBound::Import(import) => Some(import.source.clone()),
            GoBound::Unbound | GoBound::Ambiguous => None,
        };
        assert_eq!(
            source(go_bound_import("v2", &imports, project)).as_deref(),
            Some("example.com/app/site/v2")
        );
        assert_eq!(
            source(go_bound_import("z", &imports, project)).as_deref(),
            Some("go.uber.org/zap")
        );
        assert_eq!(
            source(go_bound_import("rand", &imports, project)).as_deref(),
            Some("math/rand/v2")
        );
        assert_eq!(go_bound_import("v3", &imports, project), GoBound::Ambiguous);
        assert_eq!(go_bound_import("fmt", &imports, project), GoBound::Unbound);
        // Every import under the name from outside the project: the first.
        let outside = |_: &ImportMapping| false;
        assert_eq!(
            source(go_bound_import("v2", &imports, outside)).as_deref(),
            Some("math/rand/v2")
        );
    }

    /// Upstream #2667's spec reading: a spec's own line, a constant alone in
    /// its group reading the spec above it past comments and blank lines, a
    /// `var ( … )` member, and a line that names another value.
    #[test]
    fn a_package_values_spec_is_read_from_its_line_or_the_spec_it_repeats() {
        let source = "package k\n\nvar lg *zap.Logger\n\nconst (\n\tKindA Kind = iota\n\t// KindB is documented.\n\n\tKindB\n)\n\nvar (\n\tdisplay printer = &simplePrinter{}\n\tfresh = newThing()\n)\n\nconst lone = 3\n";
        let lines: Vec<&str> = source.lines().collect();
        let read = |line: i64, name: &str, constant: bool| {
            package_value_spec(
                |index| lines.get(index).map(|line| (*line).to_string()),
                line,
                name,
                constant,
            )
            .map(|(index, rest)| (index + 1, rest))
        };
        assert_eq!(read(3, "lg", false), Some((3, "*zap.Logger".to_string())));
        assert_eq!(read(9, "KindB", true), Some((6, "Kind = iota".to_string())));
        assert_eq!(read(9, "KindB", false), None);
        assert_eq!(
            read(13, "display", false),
            Some((13, "printer = &simplePrinter{}".to_string()))
        );
        assert_eq!(
            read(14, "fresh", false),
            Some((14, "= newThing()".to_string()))
        );
        assert_eq!(read(17, "lone", true), Some((17, "= 3".to_string())));
        assert_eq!(read(17, "other", true), None);
        assert_eq!(
            package_clause_in(lines.iter().copied()).as_deref(),
            Some("k")
        );
        assert_eq!(
            package_clause_in(["/* package fake", "*/", "package real_test"].into_iter())
                .as_deref(),
            Some("real_test")
        );
        assert_eq!(go_named_type("*types.ID").as_deref(), Some("types.ID"));
        assert_eq!(
            go_named_type("sets.Set[string]").as_deref(),
            Some("sets.Set")
        );
        assert_eq!(go_named_type("[]byte"), None);
        assert_eq!(go_named_type("map[string]int"), None);
        assert_eq!(go_named_type("...T"), None);
    }

    #[test]
    fn owning_go_module_prefers_the_longest_matching_module_path() {
        let modules = vec![module("ex/a", "a"), module("ex/a/sub", "a/sub")];
        assert_eq!(
            owning_go_module("ex/a/sub/pkg", &modules, None).map(|m| m.dir.as_str()),
            Some("a/sub"),
            "the nested module must win over its prefix"
        );
        assert_eq!(
            owning_go_module("ex/a/other", &modules, None).map(|m| m.dir.as_str()),
            Some("a")
        );
        assert!(owning_go_module("github.com/x/y", &modules, None).is_none());
    }

    #[test]
    fn owning_go_module_rejects_a_shared_path_prefix_that_is_not_a_segment() {
        let modules = vec![module("ex/a", "a")];
        assert!(
            owning_go_module("ex/abc", &modules, None).is_none(),
            "`ex/abc` is a different module, not a package inside `ex/a`"
        );
    }

    #[test]
    fn owning_go_module_breaks_a_tie_to_the_own_module_and_skips_ignored_ones() {
        let modules = vec![
            module("ex/svc", "internal/testdata/stub"),
            module("ex/svc", "v1"),
            module("ex/svc", "v2"),
        ];
        assert_eq!(
            owning_go_module("ex/svc/pkg", &modules, None).map(|m| m.dir.as_str()),
            Some("v1")
        );
        assert_eq!(
            owning_go_module("ex/svc/pkg", &modules, Some(&modules[2])).map(|m| m.dir.as_str()),
            Some("v2")
        );
        // The testdata module answers only its own files.
        assert_eq!(
            owning_go_module("ex/svc/pkg", &modules[..1], None).map(|m| m.dir.as_str()),
            None
        );
        assert_eq!(
            owning_go_module("ex/svc/pkg", &modules[..1], Some(&modules[0]))
                .map(|m| m.dir.as_str()),
            Some("internal/testdata/stub")
        );
    }

    #[test]
    fn go_package_dir_joins_module_dir_with_the_path_below_it() {
        assert_eq!(package_dir_in("ex/a", &module("ex/a", "a")), "a");
        assert_eq!(package_dir_in("ex/a/pkg", &module("ex/a", "a")), "a/pkg");
        assert_eq!(package_dir_in("ex/m/pkg", &module("ex/m", "")), "pkg");
        assert_eq!(
            package_dir_in("ex/m", &module("ex/m", "")),
            "",
            "a root module's own package lives in the project root"
        );
    }

    #[test]
    fn a_row_holds_each_type_with_its_embeddings_mentions_and_digest() {
        let text = "package h\n\nimport dep \"example.com/app/store1\"\n\ntype server struct {\n\tBaseAPI // the base\n\tstore *store\n\tdb *dep.Manager\n}\n\ntype store struct{}\n";
        let node = |name: &str, kind: NodeKind, lines: (i64, i64)| Node {
            id: format!("{}:{name}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: name.to_string(),
            file_path: "h/server.go".to_string(),
            language: Language::Go,
            start_line: lines.0,
            end_line: lines.1,
            start_column: 5,
            end_column: 1,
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
        let nodes = [
            node("server", NodeKind::Struct, (5, 9)),
            node("store", NodeKind::Struct, (11, 11)),
        ];
        let row = HeadRow::of(text, &nodes);
        assert_eq!(row.entries.len(), 2);
        assert_eq!(row.entries[0].name, "server");
        assert_eq!(row.entries[0].embeds, ["BaseAPI"]);
        assert_eq!(
            row.entries[0].mentions,
            ["BaseAPI", "Manager", "db", "dep", "server", "store", "type"]
        );
        assert_eq!(row.entries[0].imports, ["dep=example.com/app/store1"]);
        let retyped = HeadRow::of(&text.replace("store *store", "store *cache"), &nodes);
        assert_ne!(retyped.entries[0].digest, row.entries[0].digest);
        // The same declaration through a retargeted import is another entry.
        let retargeted = HeadRow::of(&text.replace("store1", "store2"), &nodes);
        assert_eq!(retargeted.entries[0].digest, row.entries[0].digest);
        assert_ne!(retargeted.entries[0], row.entries[0]);
        // A second import listed under the qualifier is another entry too.
        let twice = HeadRow::of(
            &text.replace(
                "import dep \"example.com/app/store1\"",
                "import (\n\tdep \"example.com/app/store1\"\n\tdep \"example.com/app/store2\"\n)",
            ),
            &nodes
                .iter()
                .cloned()
                .map(|mut node| {
                    node.start_line += 3;
                    node.end_line += 3;
                    node
                })
                .collect::<Vec<_>>(),
        );
        assert_eq!(
            twice.entries[0].imports,
            ["dep=example.com/app/store1", "dep=example.com/app/store2"]
        );
        assert_eq!(HeadRow::decode(&row.encode()), Some(row));
    }

    #[test]
    fn a_dotted_reference_is_written_through_its_operand() {
        let line = "\tklog.Error(perr.Error())";
        assert_eq!(
            dotted_qualifier("klog.Error", line, 1, "Error"),
            Some(Some("klog"))
        );
        assert_eq!(
            dotted_qualifier("perr.Error", line, 12, "Error"),
            Some(Some("perr"))
        );
        // Two hops, kept as their last receiver segment.
        let line = "\t\tzap.String(\"id\", t.ID.String()),";
        assert_eq!(
            dotted_qualifier("ID.String", line, 19, "String"),
            Some(Some("t"))
        );
        // Three hops are recorded bare upstream: read as a bare name.
        let line = "\te.cfg.logger.Error(\"x\", zap.Error(err))";
        assert_eq!(dotted_qualifier("logger.Error", line, 1, "Error"), None);
        // A factory call's result has no package; a bare name is read from
        // its line.
        // The root of the chain is a call's result: no package, whatever the
        // stored name's head is, on its line or above a link on the next.
        assert_eq!(
            dotted_qualifier("bar.Run", "\tmakeOuter().bar.Run()", 1, "Run"),
            Some(None)
        );
        assert_eq!(
            dotted_qualifier("bar.Run", "\tmakeOuter().", 1, "Run"),
            Some(None)
        );
        // A chain going on below a line-final `.`.
        assert_eq!(dotted_qualifier("x.Foo", "\tx.", 1, "Foo"), Some(Some("x")));
        // A conversion through a package, recorded at its parenthesis; a
        // parenthesized value has no package.
        let line = "\tdelResp := (*v3.DeleteResponse)(resp)";
        assert_eq!(
            dotted_qualifier("v3.DeleteResponse", line, 12, "DeleteResponse"),
            Some(Some("v3"))
        );
        assert_eq!(
            dotted_qualifier("x.Close", "\t(x).Close()", 1, "Close"),
            Some(None)
        );
        // A method value recorded at its member, its path before it.
        let line = "\tr.Use(middleware.Logger)";
        assert_eq!(
            dotted_qualifier("middleware.Logger", line, 18, "Logger"),
            Some(Some("middleware"))
        );
        let line = "\tgo Submit(c.store.Fetch)";
        assert_eq!(
            dotted_qualifier("c.store.Fetch", line, 19, "Fetch"),
            Some(Some("c"))
        );
        assert_eq!(
            dotted_qualifier("store.Fetch", "\tSubmit(c.store.Fetch)", 16, "Fetch"),
            Some(None)
        );
        // A line that shows no chain at the column: the stored name's head.
        assert_eq!(
            dotted_qualifier("pkga.FuncX", "package main", 0, "FuncX"),
            Some(Some("pkga"))
        );
        let line = "\tr.Mount(\"/w\", Chain(func(next http.Handler) http.Handler {";
        assert_eq!(
            dotted_qualifier("Chain().Handler", line, 15, "Handler"),
            Some(None)
        );
        assert_eq!(
            dotted_qualifier("Message", "func f(src proto.Message)", 17, "Message"),
            None
        );
    }

    #[test]
    fn an_alias_names_one_type_or_none() {
        assert_eq!(alias_head_end("Event = mvccpb.Event"), Some(7));
        assert_eq!(alias_head_end("Items[T any] = List[T]"), Some(14));
        assert_eq!(alias_head_end("Dur int"), None);
        assert_eq!(
            alias_named_type(" mvccpb.Event"),
            Some((Some("mvccpb".to_string()), "Event".to_string()))
        );
        assert_eq!(
            alias_named_type(" *Local"),
            Some((None, "Local".to_string()))
        );
        assert_eq!(
            alias_named_type(" List[T]"),
            Some((None, "List".to_string()))
        );
        assert_eq!(alias_named_type(" map[string]*KeyValue"), None);
        assert_eq!(alias_named_type(" func(ctx context.Context) error"), None);
        assert_eq!(alias_named_type(" []WatchResponse"), None);
    }

    #[test]
    fn a_module_dir_the_go_tool_ignores_is_told() {
        assert!(is_ignored_module_dir("internal/testdata/stub"));
        assert!(is_ignored_module_dir("_examples/x"));
        assert!(is_ignored_module_dir(".hidden"));
        assert!(!is_ignored_module_dir(""));
        assert!(!is_ignored_module_dir("tools/lint"));
    }

    #[test]
    fn the_nearest_module_is_the_deepest_one_above() {
        let modules = [
            module("ex/root", ""),
            module("ex/svc", "svc"),
            module("ex/svc2", "svc2"),
        ];
        assert_eq!(
            nearest_module("svc/internal", &modules).map(|m| m.dir.as_str()),
            Some("svc")
        );
        assert_eq!(
            nearest_module("svc2", &modules).map(|m| m.dir.as_str()),
            Some("svc2")
        );
        assert_eq!(
            nearest_module("web", &modules).map(|m| m.dir.as_str()),
            Some("")
        );
        assert_eq!(
            package_dir_in("ex/svc/internal/store", &modules[1]),
            "svc/internal/store"
        );
        assert_eq!(package_dir_in("ex/root", &modules[0]), "");
    }

    #[test]
    fn a_qualifier_is_read_before_the_name_or_from_the_line() {
        assert_eq!(qualifier_before("\tdb *store."), Some("store"));
        assert_eq!(qualifier_before("x.store."), None);
        assert_eq!(qualifier_before("("), None);
        assert!(written_bare("func f(c Context) {", "Context"));
        assert!(!written_bare("func f(c context.Context) {", "Context"));
        assert_eq!(
            first_qualifier_of("func f(c context.Context) {", "Context"),
            Some("context")
        );
        assert_eq!(first_qualifier_of("a.b.Context", "Context"), None);
    }

    #[test]
    fn embeddings_are_the_members_that_are_only_a_type() {
        let declaration = "type server struct {\n\tBaseAPI\n\t*cached.BaseManager `json:\"-\"`\n\tservice *domain.Service\n\tinner struct {\n\t\tHidden\n\t}\n\tList[int]\n}";
        assert_eq!(
            written_embeddings(declaration),
            [
                (None, "BaseAPI".to_string()),
                (Some("cached".to_string()), "BaseManager".to_string()),
                (None, "List".to_string()),
            ]
        );
        assert_eq!(
            written_embeddings("type EphemeralKV struct{ RemoteKV }"),
            [(None, "RemoteKV".to_string())]
        );
    }

    #[test]
    fn a_field_type_is_read_from_its_declaration_line() {
        let lines = [
            "\tservice *domain.Service".to_string(),
            "\tstore   *store".to_string(),
        ];
        assert_eq!(
            written_field_type(&lines, "service").as_deref(),
            Some("domain.Service")
        );
        assert_eq!(
            written_field_type(&lines, "store").as_deref(),
            Some("store")
        );
        assert_eq!(written_field_type(&lines, "serv"), None);
        assert_eq!(
            written_field_type(&["\titems []Item".to_string()], "items").as_deref(),
            Some("Item")
        );
    }

    #[test]
    fn a_selector_chain_is_read_from_its_start() {
        assert_eq!(
            selector_chain("\treturn s.db.CreateItem(name)", 8).0,
            ["s", "db", "CreateItem"]
        );
        assert_eq!(selector_chain("x := a . b(c)", 5).0, ["a", "b"]);
        assert!(selector_chain("ab.c()", 1).0.is_empty());
    }
}
