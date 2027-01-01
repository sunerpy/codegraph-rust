//! What resolution reads of a project's control files, which are no source
//! files (W5-06): the JS/TS path aliases, workspace and package manifests,
//! the C# project files, the Cargo manifests and the Go module files
//! (W7-15d1), the root files the Python frameworks are detected by
//! (W7-19b), Spring and Play are (W7-19c), Laravel and Drupal are (W7-19d),
//! Rails is (W7-19e), ASP.NET is (W7-19f) and Vapor is (W7-19g), the
//! workspace packages React Native's view components are detected by
//! (W7-21), and which frameworks the project uses.
//!
//! Each reader reports what it read or probed in the same traversal that
//! reads it ([`codegraph_resolve::path_aliases::alias_config_inputs`],
//! [`codegraph_resolve::path_aliases::nearest_alias_inputs`],
//! [`codegraph_resolve::workspace_packages::workspace_inputs`],
//! [`codegraph_resolve::package_manifests::manifest_inputs`],
//! [`codegraph_resolve::csharp_types::csharp_project_inputs`],
//! [`codegraph_resolve::rust_scope::rust_manifest_inputs`],
//! [`codegraph_resolve::context::go_module_inputs`],
//! [`codegraph_resolve::frameworks::python::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::spring::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::play::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::laravel::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::drupal::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::rails::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::aspnet::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::swift::ROOT_DETECTION_FILES`],
//! [`codegraph_resolve::frameworks::fabric::workspace_listings`]); every
//! full index,
//! migration and sync writes one row per kind holding a digest of each input
//! (a file's text, a directory's listing, `null` for a missing one), and one
//! row naming the detected frameworks. Of the workspace loader's inputs, the
//! JS row holds the digest of the member map it found
//! ([`WORKSPACE_MEMBERS_KEY`]) and of the files that make it: the root's
//! `package.json` and `pnpm-workspace.yaml`, each ohpm manifest and each
//! member's own `package.json`; each folder a glob's walk lists, and each
//! other manifest it probes for a member, read or found missing, is a
//! [`TRIGGER`]. The digest of a `tsconfig.json`, `jsconfig.json` or a
//! config their `extends` chains reach covers only what the alias loaders
//! read of it, and that of a `go.mod` below the root only its module path
//! ([`FIELDS_DIGEST_PREFIX`]), so an edit that moves nothing they read
//! moves no row. A sync re-reads a kind's inputs (the CLI's full sync
//! always, the watcher's when a changed
//! path is one of them, names a control file, is a folder coming into a
//! workspace glob's listing, or changes which files the kind's readers start
//! from) and compares all but the triggers: a kind
//! that moved re-resolves every file of its languages whole (the Python,
//! JVM, PHP, Ruby, .NET and Swift kinds' languages are none: they move only
//! which frameworks a sync detects); a framework that
//! came or went, or a manifest edit that moves which files a framework that
//! runs only in its own apps extracts, re-extracts every file, since
//! framework nodes are made at extraction. Before it does so, or extracts
//! every Lua file again because the Lua loader names changed or their row is
//! missing, a sync removes the files among them that a stat finds gone from
//! disk and compares again from the files left, so the rows describe the
//! files it leaves (a file the stat passes but the extraction drops when it
//! reads it keeps its inputs in the rows until a later sync reads them
//! again). The rows are written last, and a row whose triggers alone moved
//! by a sync that writes nothing else;
//! `control_inputs_version` is withdrawn and restored with the other
//! markers, and `frameworks_version` only by a sync that re-extracts for a
//! framework change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use codegraph_core::node_id::hash_content;
use codegraph_core::project_path::{is_stored_form, join_within_root};
use codegraph_core::source_file::{CONFIG_READ_LIMIT, read_regular_file};
use codegraph_core::types::{FileRecord, Language};
use codegraph_resolve::module_surface::has_module_surface;
use codegraph_resolve::workspace_packages::WorkspaceInput;
use codegraph_store::Store;

/// Metadata key present when no sync left a control-file change unresolved.
pub const VERSION_KEY: &str = "control_inputs_version";
/// Value of [`VERSION_KEY`].
pub const VERSION: &str = "1";
/// Metadata key prefix of a kind's row.
pub const ROW_KEY_PREFIX: &str = "control_inputs:";
/// Metadata key of the detected frameworks, sorted, as JSON, then the digest
/// of which files the frameworks that run only in their own apps extract
/// ([`codegraph_resolve::ReferenceResolver::framework_signature`]).
pub const FRAMEWORKS_KEY: &str = "frameworks_detected";
/// Metadata key present when no sync left a framework change unextracted.
pub const FRAMEWORKS_VERSION_KEY: &str = "frameworks_version";
/// Value of [`FRAMEWORKS_VERSION_KEY`].
pub const FRAMEWORKS_VERSION: &str = "1";
/// The JS row's key of the workspace member map's digest
/// ([`codegraph_resolve::workspace_packages::WorkspacePackages::fingerprint`]),
/// present when the loader finds a member. It names no file.
pub const WORKSPACE_MEMBERS_KEY: &str = "workspace:members";
/// The value of a key no sync compares: one that only tells the watcher and
/// the sync to read its kind again. The workspace loader's are each folder a
/// glob's walk lists, each manifest it finds no file at, and each manifest a
/// walk probes in a folder that names no member, whatever name it declares:
/// what any of them can move is the member map, which
/// [`WORKSPACE_MEMBERS_KEY`] holds, so a folder or a manifest that comes or
/// goes and names no member re-resolves no file. A key another reader of the
/// kind also reads keeps that reader's digest.
pub const TRIGGER: &str = "trigger";

/// A kind of control input, by the languages whose resolution reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ControlKind {
    Js,
    Csharp,
    Rust,
    Go,
    /// The root files Django, Flask and FastAPI are detected by, which
    /// resolution reads whether or not they are indexed: no file re-resolves
    /// when one moves, but the sync detects the frameworks again.
    Python,
    /// The root files Spring and Play are detected by, the same way: a
    /// `build.gradle`, a `build.sbt` and a `conf/application.conf` are never
    /// indexed, and a configuration may leave out a `pom.xml`, a
    /// `build.gradle.kts` or a `conf/routes`.
    Jvm,
    /// The root files Laravel and Drupal are detected by, the same way: an
    /// `artisan` and a `composer.json` are never indexed, and a
    /// configuration may leave out an `app/Http/Kernel.php`.
    Php,
    /// The root files Rails is detected by, the same way: a `Gemfile` is
    /// never indexed, and a configuration may leave out a
    /// `config/application.rb`, an
    /// `app/controllers/application_controller.rb` or a `config/routes.rb`.
    Ruby,
    /// The root files ASP.NET is detected by, the same way: a configuration
    /// may leave out a `Program.cs` or a `Startup.cs`. Not [`Self::Csharp`],
    /// whose project files and listings C# type resolution reads.
    Dotnet,
    /// The root file Vapor is detected by, the same way: a configuration
    /// may leave out the root `Package.swift`, which is an indexed Swift
    /// file otherwise.
    Swift,
}

impl ControlKind {
    pub const ALL: [Self; 10] = [
        Self::Js,
        Self::Csharp,
        Self::Rust,
        Self::Go,
        Self::Python,
        Self::Jvm,
        Self::Php,
        Self::Ruby,
        Self::Dotnet,
        Self::Swift,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Js => "js",
            Self::Csharp => "csharp",
            Self::Rust => "rust",
            Self::Go => "go",
            Self::Python => "python",
            Self::Jvm => "jvm",
            Self::Php => "php",
            Self::Ruby => "ruby",
            Self::Dotnet => "dotnet",
            Self::Swift => "swift",
        }
    }

    /// The `project_metadata` key of this kind's row.
    pub fn row_key(self) -> String {
        format!("{ROW_KEY_PREFIX}{}", self.key())
    }

    /// Whether a file named `name` is a control file of this kind.
    fn names_file(self, name: &str) -> bool {
        match self {
            // `oh-package.json5`: the ohpm manifests whose `file:`
            // dependencies are workspace members (W7-24a1).
            Self::Js => matches!(
                name,
                "package.json"
                    | "deno.json"
                    | "deno.jsonc"
                    | "pnpm-workspace.yaml"
                    | "tsconfig.json"
                    | "jsconfig.json"
                    | "tsconfig.base.json"
                    | "oh-package.json5"
            ),
            Self::Csharp => {
                let lower = name.to_ascii_lowercase();
                lower.ends_with(".csproj") || lower.ends_with(".props")
            }
            Self::Rust => name == "Cargo.toml",
            Self::Go => name == "go.mod",
            // Their files are named by their root paths
            // ([`is_control_file`]).
            Self::Python | Self::Jvm | Self::Php | Self::Ruby | Self::Dotnet | Self::Swift => false,
        }
    }

    /// Whether a file of `language` at `path` is one this kind's readers
    /// start from.
    fn reads_from(self, path: &str, language: Language) -> bool {
        match self {
            Self::Js => has_module_surface(path, language),
            Self::Csharp => language == Language::CSharp,
            Self::Rust => path.ends_with(".rs"),
            Self::Go => path.ends_with(".go"),
            Self::Python | Self::Jvm | Self::Php | Self::Ruby | Self::Dotnet | Self::Swift => false,
        }
    }
}

/// The files a Tauri project is detected by, though they are no source
/// files (`frameworks::tauri`'s config markers).
const TAURI_MARKERS: [&str; 4] = [
    "src-tauri/tauri.conf.json",
    "src-tauri/tauri.conf.json5",
    "tauri.conf.json",
    "tauri.conf.json5",
];

/// The root files Spring and Play are detected by, by their project paths.
fn jvm_root_files() -> impl Iterator<Item = &'static str> {
    codegraph_resolve::frameworks::spring::ROOT_DETECTION_FILES
        .into_iter()
        .chain(codegraph_resolve::frameworks::play::ROOT_DETECTION_FILES)
}

/// The root files Laravel and Drupal are detected by, by their project
/// paths.
fn php_root_files() -> impl Iterator<Item = &'static str> {
    codegraph_resolve::frameworks::laravel::ROOT_DETECTION_FILES
        .into_iter()
        .chain(codegraph_resolve::frameworks::drupal::ROOT_DETECTION_FILES)
}

/// Whether `relative` is one of [`TAURI_MARKERS`].
pub fn is_tauri_marker(relative: &str) -> bool {
    TAURI_MARKERS.contains(&relative)
}

/// Whether `relative` names a control file of any kind, a Tauri marker, a
/// root file the Python, Spring, Play, Laravel, Drupal, Rails, ASP.NET or
/// Vapor frameworks are detected by, or a Dart pubspec manifest (the Dart
/// library lane's):
/// the watcher hands its events to the sync, though it is no source file.
pub fn is_control_file(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    is_tauri_marker(relative)
        || codegraph_resolve::frameworks::python::ROOT_DETECTION_FILES.contains(&relative)
        || jvm_root_files().any(|file| file == relative)
        || php_root_files().any(|file| file == relative)
        || codegraph_resolve::frameworks::rails::ROOT_DETECTION_FILES.contains(&relative)
        || codegraph_resolve::frameworks::aspnet::ROOT_DETECTION_FILES.contains(&relative)
        || codegraph_resolve::frameworks::swift::ROOT_DETECTION_FILES.contains(&relative)
        || ControlKind::ALL.iter().any(|kind| kind.names_file(name))
        || crate::dart_libraries::is_pubspec_path(relative)
}

/// A kind's inputs and their digests, by key: a project path for an input
/// inside the project, the absolute path a reader used for one outside it,
/// and `dir:` before a directory listing's; [`WORKSPACE_MEMBERS_KEY`] for
/// the JS row's member map. A [`TRIGGER`] is no digest.
pub type Digests = BTreeMap<String, Option<String>>;

/// `row` as a sync compares it: without its [`TRIGGER`] keys.
fn compared(row: &Digests) -> impl Iterator<Item = (&String, &Option<String>)> {
    row.iter()
        .filter(|(_, digest)| digest.as_deref() != Some(TRIGGER))
}

/// `path` with `.` dropped and each `..` taking the component before it,
/// lexically (no link is followed).
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path`'s key: its project path when it is lexically inside
/// `project_root`, else the absolute path the reader used.
fn key_of(project_root: &Path, path: &Path) -> String {
    let path = lexical(path);
    match path.strip_prefix(lexical(project_root)) {
        Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

/// A file's digest: its whole text's sha256, as its readers read it whole;
/// `None` when it is no readable regular file or is larger than
/// [`CONFIG_READ_LIMIT`], which its readers read as absent.
fn file_digest(path: &Path) -> Option<String> {
    let bytes = read_regular_file(path, CONFIG_READ_LIMIT).ok()?;
    Some(hash_content(&String::from_utf8_lossy(&bytes)))
}

/// The start of a digest that covers what a file's readers read of it, not
/// its whole text: this prefix, then the sha256 of those fields as one
/// string. It is taken only where every reader of the file reads it the
/// same way: the alias loaders' fields of a `tsconfig.json`, a
/// `jsconfig.json` or a config an `extends` chain reaches
/// ([`codegraph_resolve::path_aliases::alias_config_fields`]), which no other
/// reader of the kind reads, and the module path of a `go.mod` below the
/// project root ([`codegraph_resolve::context::go_module_path`]); the root's
/// `go.mod` keeps its whole-text digest, since framework detection reads all
/// of it. A file its readers cannot parse keeps its whole-text digest too,
/// so any edit to it counts. A digest without the prefix is of the whole
/// text, as an older engine recorded every file's: [`check`] counts one that
/// still matches the file's whole text as unchanged.
pub const FIELDS_DIGEST_PREFIX: &str = "fields1:";

/// One read of a file input whose readers read only some fields of it.
#[derive(Debug, Default)]
struct FieldsRead {
    /// The digest of the whole text, as [`file_digest`] gives it.
    whole: Option<String>,
    /// The digest of the fields, under [`FIELDS_DIGEST_PREFIX`]: `None` when
    /// the file is unreadable, is not UTF-8 or yields no fields.
    fields: Option<String>,
}

/// Read `path` once, as [`file_digest`] reads it, for both digests: the
/// fields are `fields` of its text, which must be UTF-8, as its readers
/// require ([`codegraph_core::source_file::read_regular_to_string`]).
fn read_fields(path: &Path, fields: impl FnOnce(&str) -> Option<String>) -> FieldsRead {
    let Ok(bytes) = read_regular_file(path, CONFIG_READ_LIMIT) else {
        return FieldsRead::default();
    };
    let whole = Some(hash_content(&String::from_utf8_lossy(&bytes)));
    let fields = std::str::from_utf8(&bytes)
        .ok()
        .and_then(fields)
        .map(|read| format!("{FIELDS_DIGEST_PREFIX}{}", hash_content(&read)));
    FieldsRead { whole, fields }
}

/// The module path of a `go.mod`, as its module readers read it, as one
/// string (`null` for none).
fn go_module_fields(text: &str) -> Option<String> {
    serde_json::to_string(&codegraph_resolve::context::go_module_path(text)).ok()
}

/// The digest of `relative`, a project path, under `project_root`: `None`,
/// with nothing read or probed, for one that does not stay inside the root
/// lexically ([`join_within_root`]), as for a missing file.
fn digest_within(project_root: &Path, relative: &str) -> Option<String> {
    file_digest(&join_within_root(project_root, relative).ok()?)
}

/// Record `relative`, a project path whose readers probe and read it only
/// once [`codegraph_resolve::pathutil::lexical_relative`] keeps it, with its
/// digest: a kept one joined to `project_root` as they join it. One that
/// rule refuses is read by none of those readers and nothing is read or
/// probed for it: it keeps the digest another list gave the same key, or
/// none. The workspace inputs give such a key none either, since the
/// workspace loader reads a member's `package.json` only in a folder that
/// rule keeps. Either order of the lists gives the same row.
fn record_contained(out: &mut Digests, project_root: &Path, relative: String) {
    match codegraph_resolve::pathutil::lexical_relative(&relative) {
        Some(normalized) => {
            let digest = file_digest(&project_root.join(normalized));
            out.insert(relative, digest);
        }
        None => {
            out.entry(relative).or_insert(None);
        }
    }
}

/// The projects this process warned that their workspace globs stopped at
/// their budget.
static BUDGET_WARNED: std::sync::Mutex<BTreeSet<PathBuf>> = std::sync::Mutex::new(BTreeSet::new());

/// Whether this process has yet to warn that the workspace globs of the
/// project at `project_root` stopped at their budget; true once a project.
fn first_budget_warning(project_root: &Path) -> bool {
    BUDGET_WARNED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(project_root.to_path_buf())
}

/// A listing's digest: the names, one per line; `None` for no directory.
fn listing_digest(dir: &Path, names: &[String]) -> Option<String> {
    dir.is_dir().then(|| hash_content(&names.join("\n")))
}

/// A kind's inputs with their digests, read now, and the whole-text digest
/// of each one whose digest covers only its fields.
#[derive(Debug, Default)]
struct KindInputs {
    digests: Digests,
    /// By key, for each input whose digest is under [`FIELDS_DIGEST_PREFIX`]:
    /// the digest of its whole text from the same read, the one an older
    /// engine recorded for it.
    whole: BTreeMap<String, String>,
}

impl KindInputs {
    /// Record `key` by `read`: its fields' digest when it has one, else its
    /// whole text's.
    fn insert_read(&mut self, key: String, read: FieldsRead) {
        match (read.fields, read.whole) {
            (Some(fields), Some(whole)) => {
                self.digests.insert(key.clone(), Some(fields));
                self.whole.insert(key, whole);
            }
            (_, whole) => {
                self.whole.remove(&key);
                self.digests.insert(key, whole);
            }
        }
    }
}

/// The JS kind's inputs as its readers report them: what the alias loaders
/// read is kept apart, so that an input no other reader of the kind records
/// takes the digest of the fields they read ([`FIELDS_DIGEST_PREFIX`]), and
/// one another reader records too keeps the whole-text digest it has today.
#[derive(Default)]
struct JsInputs {
    /// Every input's whole-text digest, in the order the readers report
    /// them, the later report of a key replacing the earlier.
    digests: Digests,
    /// Each input the alias loaders read, by key, from the read whose
    /// whole-text digest `digests` holds when no other reader records it.
    alias: BTreeMap<String, FieldsRead>,
    /// The inputs another reader of the kind records.
    shared: BTreeSet<String>,
}

impl JsInputs {
    /// An input the alias loaders probed or read, at the path they used.
    fn alias(&mut self, project_root: &Path, path: &Path) {
        let key = key_of(project_root, path);
        let read = read_fields(path, codegraph_resolve::path_aliases::alias_config_fields);
        self.digests.insert(key.clone(), read.whole.clone());
        self.alias.insert(key, read);
    }

    /// An input another reader records, with its digest.
    fn other(&mut self, key: String, digest: Option<String>) {
        self.shared.insert(key.clone());
        self.digests.insert(key, digest);
    }

    /// An input the workspace loader records as a [`TRIGGER`]: a digest
    /// another reader gives the key, written before or after, is kept.
    fn trigger(&mut self, key: String) {
        self.shared.insert(key.clone());
        self.digests
            .entry(key)
            .or_insert_with(|| Some(TRIGGER.to_string()));
    }

    /// An input another reader records by [`record_contained`].
    fn contained(&mut self, project_root: &Path, relative: String) {
        self.shared.insert(relative.clone());
        record_contained(&mut self.digests, project_root, relative);
    }

    fn finish(self) -> KindInputs {
        let mut out = KindInputs {
            digests: self.digests,
            whole: BTreeMap::new(),
        };
        for (key, read) in self.alias {
            if !self.shared.contains(&key) {
                out.insert_read(key, read);
            }
        }
        out
    }
}

/// What `kind`'s readers read for the project at `project_root` whose
/// indexed files are `files`, with each input's digest, read now.
///
/// Only `files` rows in stored form ([`is_stored_form`]) count: a row a
/// swapped-in database holds outside the root leads no reader out of it.
pub fn digests_of(kind: ControlKind, project_root: &Path, files: &[FileRecord]) -> Digests {
    inputs_of(kind, project_root, files).digests
}

/// [`digests_of`], with the whole-text digest of each input whose digest
/// covers only its fields.
fn inputs_of(kind: ControlKind, project_root: &Path, files: &[FileRecord]) -> KindInputs {
    let files: Vec<&FileRecord> = files
        .iter()
        .filter(|file| is_stored_form(&file.path))
        .collect();
    let root = project_root.to_string_lossy().to_string();
    let mut out = Digests::new();
    match kind {
        ControlKind::Js => {
            let mut js = JsInputs::default();
            for path in codegraph_resolve::path_aliases::alias_config_inputs(&root) {
                js.alias(project_root, &path);
            }
            // The workspace members: the map one load found (upstream
            // `workspaceFingerprint`), and the files that make it: the root's
            // `package.json` and `pnpm-workspace.yaml`, each ohpm manifest,
            // and each member's own `package.json`. Each other manifest its
            // globs' walks probe, in a folder that names no member whatever
            // name it declares, each folder they list, and each manifest they
            // find no file at only has the kind read again: it moves the kind
            // when it moves the members.
            let workspace = codegraph_resolve::workspace_packages::read_workspace(&root);
            // The resolver's own loads have no logger. A process warns once a
            // project; a daemon reads the kind again on every sync.
            if workspace.truncated {
                if first_budget_warning(project_root) {
                    tracing::warn!(
                        folders = codegraph_resolve::workspace_packages::GLOB_DIR_BUDGET,
                        steps = codegraph_resolve::workspace_packages::GLOB_STEP_BUDGET,
                        "the workspace globs stopped at their budget of folders listed or \
                         names matched: a member past it is not found"
                    );
                } else {
                    tracing::debug!(
                        "the workspace globs stopped at their budget again; warned once already"
                    );
                }
            }
            // Every member folder's, an ohpm name's whose `main` read the
            // budget refused included: its folder is a member's whether or
            // not the read fits.
            let member_manifests: BTreeSet<String> = workspace
                .packages
                .iter()
                .flat_map(|packages| packages.member_dirs())
                .map(|dir| match dir.as_str() {
                    "" | "." => "package.json".to_string(),
                    dir => format!("{dir}/package.json"),
                })
                .collect();
            for input in workspace.inputs {
                match input {
                    WorkspaceInput::File(path) => {
                        let key = key_of(project_root, &path);
                        // A manifest the walks probe in a folder that names no
                        // member. Another reader of the kind that reads it
                        // keeps its own digest, written before or after.
                        if key.ends_with("/package.json") && !member_manifests.contains(&key) {
                            js.trigger(key);
                            continue;
                        }
                        match file_digest(&path) {
                            Some(digest) => js.other(key, Some(digest)),
                            None => js.trigger(key),
                        }
                    }
                    WorkspaceInput::MemberListing(dir) => {
                        js.trigger(format!("dir:{}", key_of(project_root, &dir)));
                    }
                }
            }
            if let Some(packages) = &workspace.packages {
                js.other(
                    WORKSPACE_MEMBERS_KEY.to_string(),
                    Some(packages.fingerprint()),
                );
            }
            // The Tauri markers a framework is detected by.
            for marker in TAURI_MARKERS {
                js.other(marker.to_string(), digest_within(project_root, marker));
            }
            // React Native's view components are detected by a workspace
            // package's `package.json` one level below `packages/`, `apps/`,
            // `modules/` or `libraries/` (W7-21): each root's listing of the
            // directories holding one, and each of those manifests. A
            // directory holding none is nothing detection can tell from no
            // directory, so an empty one left behind changes no digest.
            for (dir, names) in codegraph_resolve::frameworks::fabric::workspace_listings(&root) {
                let manifests: Vec<(String, String)> = names
                    .into_iter()
                    .filter_map(|name| {
                        let relative = format!("{dir}/{name}/package.json");
                        let digest = digest_within(project_root, &relative)?;
                        Some((name, digest))
                    })
                    .collect();
                let held: Vec<String> = manifests.iter().map(|(name, _)| name.clone()).collect();
                js.other(
                    format!("dir:{dir}"),
                    (!held.is_empty()).then(|| hash_content(&held.join("\n"))),
                );
                for (name, digest) in manifests {
                    js.other(format!("{dir}/{name}/package.json"), Some(digest));
                }
            }
            let sources: Vec<String> = files
                .iter()
                .filter(|file| kind.reads_from(&file.path, file.language))
                .map(|file| file.path.clone())
                .collect();
            // The configs nearer a file than the root's, which its imports
            // try first (upstream #2165).
            for path in codegraph_resolve::path_aliases::nearest_alias_inputs(&root, &sources) {
                js.alias(project_root, &path);
            }
            for relative in codegraph_resolve::package_manifests::manifest_inputs(&sources) {
                let digest = digest_within(project_root, &relative);
                js.other(relative, digest);
            }
            // The Angular workspace markers an app root is found by
            // (W7-23c), recorded whether or not the project uses Angular
            // (OD-B44), in the directories the manifests are read in: above
            // each JavaScript-family file, which holds every Angular routes
            // file, so a file that comes or goes moves them only where it
            // moves the manifests too. Their reader probes a marker only
            // where `lexical_relative` keeps it, so the digest follows that
            // rule.
            for relative in
                codegraph_resolve::frameworks::angular_router::app_marker_inputs(&sources)
            {
                js.contained(project_root, relative);
            }
            // The manifests framework detection reads (upstream #2395): the
            // root's, the ones one or two directories down from any indexed
            // file, and the ones deeper above JavaScript-family code. Their
            // reader, too, reads one only where `lexical_relative` keeps it;
            // a key it refuses gets no digest; the workspace inputs give it
            // none either.
            let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
            for relative in codegraph_resolve::frameworks::package_deps::manifest_candidates(&paths)
            {
                js.contained(project_root, relative);
            }
            return js.finish();
        }
        ControlKind::Csharp => {
            let cs: Vec<String> = files
                .iter()
                .filter(|file| kind.reads_from(&file.path, file.language))
                .map(|file| file.path.clone())
                .collect();
            let (listings, project_files) =
                codegraph_resolve::csharp_types::csharp_project_inputs(project_root, &cs);
            for (dir, names) in listings {
                let full = if dir == "." {
                    Ok(project_root.to_path_buf())
                } else {
                    join_within_root(project_root, &dir)
                };
                let digest = full.ok().and_then(|full| listing_digest(&full, &names));
                out.insert(format!("dir:{dir}"), digest);
            }
            for relative in project_files {
                let digest = digest_within(project_root, &relative);
                out.insert(relative, digest);
            }
        }
        ControlKind::Rust => {
            let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
            for relative in codegraph_resolve::rust_scope::rust_manifest_inputs(&paths) {
                let digest = digest_within(project_root, &relative);
                out.insert(relative, digest);
            }
        }
        ControlKind::Go => {
            let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
            let mut go = KindInputs::default();
            for relative in codegraph_resolve::context::go_module_inputs(&paths) {
                // Framework detection reads the root's whole text (GoFrame's
                // requirement, Go's non-empty file).
                if relative == "go.mod" {
                    let digest = digest_within(project_root, &relative);
                    go.digests.insert(relative, digest);
                    continue;
                }
                let read = join_within_root(project_root, &relative)
                    .map(|path| read_fields(&path, go_module_fields))
                    .unwrap_or_default();
                go.insert_read(relative, read);
            }
            return go;
        }
        ControlKind::Python => {
            for relative in codegraph_resolve::frameworks::python::ROOT_DETECTION_FILES {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
        ControlKind::Jvm => {
            for relative in jvm_root_files() {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
        ControlKind::Php => {
            for relative in php_root_files() {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
        ControlKind::Ruby => {
            for relative in codegraph_resolve::frameworks::rails::ROOT_DETECTION_FILES {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
        ControlKind::Dotnet => {
            for relative in codegraph_resolve::frameworks::aspnet::ROOT_DETECTION_FILES {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
        ControlKind::Swift => {
            for relative in codegraph_resolve::frameworks::swift::ROOT_DETECTION_FILES {
                out.insert(relative.to_string(), digest_within(project_root, relative));
            }
        }
    }
    KindInputs {
        digests: out,
        whole: BTreeMap::new(),
    }
}

/// Whether `row`, a kind's recorded digests, records what `now` read, the
/// [`TRIGGER`]s of both left out: `None` when an input moved, came or went,
/// else whether an input matched only by the whole-text digest an older
/// engine recorded for it (the text is the one it read, so nothing its
/// readers read moved).
fn matches(row: &Digests, now: &KindInputs) -> Option<bool> {
    if compared(row).count() != compared(&now.digests).count() {
        return None;
    }
    let mut older = false;
    for (key, digest) in compared(&now.digests) {
        let recorded = row.get(key)?;
        if recorded == digest {
            continue;
        }
        match (recorded, now.whole.get(key)) {
            (Some(recorded), Some(whole)) if recorded == whole => older = true,
            _ => return None,
        }
    }
    Some(older)
}

fn read_row(store: &Store, kind: ControlKind) -> Result<Option<Digests>> {
    Ok(store
        .get_project_metadata(&kind.row_key())?
        .and_then(|value| serde_json::from_str(&value).ok()))
}

fn write_row(store: &Store, kind: ControlKind, digests: &Digests) -> Result<()> {
    store.set_project_metadata(&kind.row_key(), &serde_json::to_string(digests)?)?;
    Ok(())
}

/// The detected framework names as the row holds them.
fn read_frameworks(store: &Store) -> Result<Option<Vec<String>>> {
    Ok(store
        .get_project_metadata(FRAMEWORKS_KEY)?
        .and_then(|value| serde_json::from_str(&value).ok()))
}

/// Write every kind's row, the frameworks row and both markers for a full
/// index or a migration, once every file row is stored.
pub fn write_index_rows(store: &Store, project_root: &Path, frameworks: &[String]) -> Result<()> {
    let files = store.all_files()?;
    for kind in ControlKind::ALL {
        write_row(store, kind, &digests_of(kind, project_root, &files))?;
    }
    store.set_project_metadata(FRAMEWORKS_KEY, &serde_json::to_string(frameworks)?)?;
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    store.set_project_metadata(FRAMEWORKS_VERSION_KEY, FRAMEWORKS_VERSION)?;
    Ok(())
}

/// Whether this index holds no trustworthy control rows.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

/// Withdraw the frameworks marker before re-extracting for a framework
/// change.
pub(crate) fn withdraw_frameworks_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(FRAMEWORKS_VERSION_KEY)?;
    Ok(())
}

/// The directory a project path is in: `""` for one at the root.
fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// The recorded inputs an event can name, by project path, as the rows hold
/// them once a sync is done (W5-06, and the synthesis stage's, W7-17b): the
/// watcher hands their events to the next sync, though they are no source
/// files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RecordedInputs {
    /// Every input inside the project, a listed directory by its own path.
    pub(crate) paths: BTreeSet<String>,
    /// The directories a workspace glob lists for its members: a directory
    /// coming into one moves the listing, though no event names a control
    /// file in it.
    pub(crate) member_listings: BTreeSet<String>,
}

impl RecordedInputs {
    /// Whether an event for `relative`, a directory when `is_dir`, may move
    /// a recorded input.
    pub fn may_move(&self, relative: &str, is_dir: bool) -> bool {
        self.paths.contains(relative)
            || (is_dir && self.member_listings.contains(parent_of(relative)))
    }
}

/// The recorded inputs of the rows this index holds.
pub fn recorded_paths(store: &Store) -> Result<RecordedInputs> {
    let mut out = RecordedInputs::default();
    for kind in ControlKind::ALL {
        for key in read_row(store, kind)?.unwrap_or_default().into_keys() {
            // The member map names no file an event can name.
            if key == WORKSPACE_MEMBERS_KEY {
                continue;
            }
            let (listing, path) = match key.strip_prefix("dir:") {
                Some(dir) => (true, dir),
                None => (false, key.as_str()),
            };
            if Path::new(path).is_absolute() {
                continue;
            }
            // A C# listing holds only project file names, whose events a
            // control file's name already hands on.
            if listing && kind == ControlKind::Js {
                out.member_listings.insert(path.to_string());
            }
            out.paths.insert(path.to_string());
        }
    }
    // The files the synthesis stage last read beside the index, or found
    // missing (W7-17b): a sync compares them.
    if let Some(inputs) = codegraph_resolve::synthesis::recorded_inputs(store)? {
        out.paths.extend(inputs.into_keys());
    }
    Ok(out)
}

/// A file a sync added (`None` before), removed (`None` after) or gave
/// another language.
pub(crate) type MembershipChange = (String, Option<Language>, Option<Language>);

/// What a sync's control lane found.
#[derive(Debug, Default)]
pub(crate) struct ControlCheck {
    /// The kinds whose inputs moved, or every kind on a bootstrap.
    pub(crate) changed: BTreeSet<ControlKind>,
    /// The kinds whose rows moved in their [`TRIGGER`]s alone: no file
    /// re-resolves, but the row is written as a fresh index writes it.
    retriggered: BTreeSet<ControlKind>,
    /// The kinds that did not move, but whose row holds a whole-text digest
    /// an older engine recorded where this one records the fields'.
    upgraded: BTreeSet<ControlKind>,
    /// The rows to write once the sync's resolution is persisted.
    rows: BTreeMap<ControlKind, Digests>,
}

impl ControlCheck {
    /// Whether any kind moved.
    pub(crate) fn any(&self) -> bool {
        !self.changed.is_empty()
    }

    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        for (kind, digests) in &self.rows {
            write_row(store, *kind, digests)?;
        }
        Ok(())
    }

    /// Write the rows whose triggers alone moved, for a sync that writes no
    /// other row: a folder a workspace glob's walk lists came or went, and
    /// named no member.
    pub(crate) fn write_trigger_rows(&self, store: &Store) -> Result<()> {
        for kind in &self.retriggered {
            if let Some(digests) = self.rows.get(kind) {
                write_row(store, *kind, digests)?;
            }
        }
        Ok(())
    }

    /// Write the rows of the [`Self::upgraded`] kinds alone, for a sync that
    /// writes no other row: each describes the inputs its row does, in this
    /// engine's digests.
    pub(crate) fn write_upgraded_rows(&self, store: &Store) -> Result<()> {
        for kind in &self.upgraded {
            write_row(store, *kind, &self.rows[kind])?;
        }
        Ok(())
    }
}

/// Compare the control inputs after a sync's paths are processed (the store
/// holds the new file set). `full` (the CLI's full sync) re-reads every
/// kind; otherwise a kind is re-read when a `requested` path is one of its
/// recorded inputs, is a listed directory or one directly in a workspace
/// glob's listing, or names one of its control files, or a `membership`
/// change touches a file its readers start from (for the JS kind, any file
/// that comes or goes). A kind moved when its row, [`TRIGGER`]s left out,
/// is not the recorded one. A `bootstrap` (the marker was missing when the
/// sync began) re-reads every kind and counts each as moved.
pub(crate) fn check(
    store: &Store,
    project_root: &Path,
    full: bool,
    bootstrap: bool,
    requested: &[String],
    membership: &[MembershipChange],
) -> Result<ControlCheck> {
    let mut recorded: BTreeMap<ControlKind, Option<Digests>> = BTreeMap::new();
    for kind in ControlKind::ALL {
        recorded.insert(kind, read_row(store, kind)?);
    }
    let touched = |kind: ControlKind| -> bool {
        if full || bootstrap {
            return true;
        }
        let Some(Some(row)) = recorded.get(&kind) else {
            return true;
        };
        // A recorded input, a listed directory, a directory a workspace glob
        // lists for its members, or a file named as a control file of the
        // kind (a C# listing holds only those).
        requested.iter().any(|path| {
            let name = path.rsplit('/').next().unwrap_or(path);
            kind.names_file(name)
                || row.contains_key(path)
                || row.contains_key(&format!("dir:{path}"))
                || (kind == ControlKind::Js
                    && row.contains_key(&format!("dir:{}", parent_of(path))))
        }) || membership.iter().any(|(path, before, after)| {
            // Framework detection reads the manifests one or two directories
            // down from every indexed file, whatever its language (upstream
            // #2395), so a file of any language that comes or goes may move
            // the JS kind's inputs.
            (kind == ControlKind::Js && (before.is_none() || after.is_none()))
                || before
                    .iter()
                    .chain(after)
                    .any(|language| kind.reads_from(path, *language))
        })
    };
    let mut out = ControlCheck::default();
    let mut files: Option<Vec<FileRecord>> = None;
    for kind in ControlKind::ALL {
        if !touched(kind) {
            continue;
        }
        let files = match &files {
            Some(files) => files,
            None => files.insert(store.all_files()?),
        };
        let now = inputs_of(kind, project_root, files);
        let row = recorded.get(&kind).and_then(Option::as_ref);
        match row.and_then(|row| matches(row, &now)) {
            Some(older) if !bootstrap => {
                if older {
                    out.upgraded.insert(kind);
                } else if row != Some(&now.digests) {
                    out.retriggered.insert(kind);
                }
            }
            _ => {
                out.changed.insert(kind);
            }
        }
        out.rows.insert(kind, now.digests);
    }
    Ok(out)
}

/// The frameworks the last finished index or sync recorded, `None` without
/// a row.
pub(crate) fn recorded_frameworks(store: &Store) -> Result<Option<Vec<String>>> {
    read_frameworks(store)
}

/// Whether no finished sync recorded the frameworks: the row or the
/// frameworks marker is missing, so this sync must detect them.
pub(crate) fn frameworks_unchecked(store: &Store) -> Result<bool> {
    Ok(store
        .get_project_metadata(FRAMEWORKS_VERSION_KEY)?
        .as_deref()
        != Some(FRAMEWORKS_VERSION)
        || read_frameworks(store)?.is_none())
}

/// Whether the frameworks a sync detects differ from the row's, or a sync
/// that re-extracted for a framework change did not finish.
pub(crate) fn frameworks_changed(store: &Store, detected: &[String]) -> Result<bool> {
    Ok(store
        .get_project_metadata(FRAMEWORKS_VERSION_KEY)?
        .as_deref()
        != Some(FRAMEWORKS_VERSION)
        || read_frameworks(store)?.as_deref() != Some(detected))
}

/// Record the detected frameworks and the frameworks marker, once the sync's
/// resolution is persisted.
pub(crate) fn write_frameworks(store: &Store, detected: &[String]) -> Result<()> {
    store.set_project_metadata(FRAMEWORKS_KEY, &serde_json::to_string(detected)?)?;
    store.set_project_metadata(FRAMEWORKS_VERSION_KEY, FRAMEWORKS_VERSION)?;
    Ok(())
}

/// Record that every control-file change is resolved.
pub(crate) fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// The indexed files of the kinds in `changed`, in stored form: what
/// re-resolves whole.
pub(crate) fn files_of(store: &Store, changed: &BTreeSet<ControlKind>) -> Result<Vec<String>> {
    if changed.is_empty() {
        return Ok(Vec::new());
    }
    Ok(store
        .all_files()?
        .into_iter()
        .filter(|file| {
            is_stored_form(&file.path)
                && changed
                    .iter()
                    .any(|kind| kind.reads_from(&file.path, file.language))
        })
        .map(|file| file.path)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// W7-24a1: an ohpm manifest is a JavaScript control file wherever it
    /// sits, and each one the workspace walk reads is a Js input.
    #[test]
    fn w724a1_ohpm_manifests_are_js_control_inputs() {
        assert!(is_control_file("oh-package.json5"));
        assert!(is_control_file("feature/goods/oh-package.json5"));
        assert!(!is_control_file("feature/goods/oh-package-lock.json5"));
        let dir = std::env::temp_dir().join(format!(
            "cg-ctl-ohpm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("core/data")).unwrap();
        std::fs::create_dir_all(dir.join("feature/goods")).unwrap();
        std::fs::write(
            dir.join("core/data/oh-package.json5"),
            "{ \"name\": \"data\", \"main\": \"Index.ets\" }",
        )
        .unwrap();
        std::fs::write(
            dir.join("feature/goods/oh-package.json5"),
            "{ \"dependencies\": { \"data\": \"file:../../core/data\" } }",
        )
        .unwrap();
        let digests = digests_of(ControlKind::Js, &dir, &[]);
        for manifest in [
            "core/data/oh-package.json5",
            "feature/goods/oh-package.json5",
        ] {
            assert!(
                digests.get(manifest).is_some_and(Option::is_some),
                "{manifest} missing from {digests:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_files_are_named_by_kind() {
        assert!(is_control_file("package.json"));
        assert!(is_control_file("apps/web/tsconfig.json"));
        assert!(is_control_file("src/App.CSPROJ"));
        assert!(is_control_file("Directory.Build.props"));
        assert!(is_control_file("crates/a/Cargo.toml"));
        assert!(is_control_file("go.mod"));
        assert!(is_control_file("services/api/go.mod"));
        assert!(!is_control_file("go.sum"));
        assert!(!is_control_file("main.go"));
        assert!(is_control_file("src-tauri/tauri.conf.json"));
        assert!(is_control_file("packages/kit/pubspec.yaml"));
        assert!(is_control_file("pubspec_overrides.yaml"));
        assert!(!is_control_file("pubspec.lock"));
        assert!(!is_control_file("apps/tauri.conf.json"));
        assert!(!is_control_file("src/main.ts"));
        assert!(!is_control_file("cargo.toml"));
        // The Python frameworks' root files, at the root only.
        for file in [
            "requirements.txt",
            "setup.py",
            "pyproject.toml",
            "Pipfile",
            "manage.py",
            "app.py",
            "main.py",
            "api.py",
        ] {
            assert!(is_control_file(file), "{file}");
            assert!(!is_control_file(&format!("svc/{file}")), "svc/{file}");
        }
        assert!(!is_control_file("requirements-dev.txt"));
        // Spring's and Play's root files, at the root only.
        for file in [
            "pom.xml",
            "build.gradle",
            "build.gradle.kts",
            "build.sbt",
            "conf/routes",
            "conf/application.conf",
        ] {
            assert!(is_control_file(file), "{file}");
            assert!(!is_control_file(&format!("svc/{file}")), "svc/{file}");
        }
        assert!(!is_control_file("conf/api.routes"));
        assert!(!is_control_file("settings.gradle"));
        // Laravel's and Drupal's root files, at the root only.
        for file in ["artisan", "app/Http/Kernel.php", "composer.json"] {
            assert!(is_control_file(file), "{file}");
            assert!(!is_control_file(&format!("svc/{file}")), "svc/{file}");
        }
        assert!(!is_control_file("composer.lock"));
        assert!(!is_control_file("app/Http/Controllers/Kernel.php"));
        // Rails' root files, at the root only: an engine's
        // `config/routes.rb` is an indexed source file.
        for file in [
            "Gemfile",
            "config/application.rb",
            "app/controllers/application_controller.rb",
            "config/routes.rb",
        ] {
            assert!(is_control_file(file), "{file}");
            assert!(!is_control_file(&format!("engine/{file}")), "engine/{file}");
        }
        assert!(!is_control_file("Gemfile.lock"));
        assert!(!is_control_file("config/routes/admin.rb"));
    }

    /// The Python kind reads its eight root files, present or not, and names
    /// no file to re-resolve.
    #[test]
    fn the_python_kind_digests_its_root_files_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-python-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("requirements.txt"), "Django>=5\n").unwrap();
        let digests = digests_of(ControlKind::Python, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            digests.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "Pipfile",
                "api.py",
                "app.py",
                "main.py",
                "manage.py",
                "pyproject.toml",
                "requirements.txt",
                "setup.py",
            ]
        );
        assert_eq!(
            digests["requirements.txt"],
            Some(hash_content("Django>=5\n"))
        );
        assert_eq!(digests["manage.py"], None);
        assert!(!ControlKind::Python.reads_from("app/views.py", Language::Python));
        assert!(!ControlKind::Python.names_file("requirements.txt"));
        assert_eq!(ControlKind::Python.row_key(), "control_inputs:python");
    }

    /// The JVM kind reads Spring's and Play's six root files, present or
    /// not, and names no file to re-resolve.
    #[test]
    fn the_jvm_kind_digests_its_root_files_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-jvm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        std::fs::write(dir.join("build.sbt"), "enablePlugins(PlayScala)\n").unwrap();
        std::fs::write(dir.join("conf/routes"), "GET / C.m\n").unwrap();
        let digests = digests_of(ControlKind::Jvm, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            digests.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "build.gradle",
                "build.gradle.kts",
                "build.sbt",
                "conf/application.conf",
                "conf/routes",
                "pom.xml",
            ]
        );
        assert_eq!(
            digests["build.sbt"],
            Some(hash_content("enablePlugins(PlayScala)\n"))
        );
        assert_eq!(digests["conf/routes"], Some(hash_content("GET / C.m\n")));
        assert_eq!(digests["pom.xml"], None);
        assert!(!ControlKind::Jvm.reads_from("app/C.java", Language::Java));
        assert!(!ControlKind::Jvm.reads_from("conf/routes", Language::Yaml));
        assert!(!ControlKind::Jvm.names_file("pom.xml"));
        assert_eq!(ControlKind::Jvm.row_key(), "control_inputs:jvm");
    }

    /// The PHP kind reads Laravel's and Drupal's three root files, present
    /// or not, and names no file to re-resolve (W7-19d).
    #[test]
    fn the_php_kind_digests_its_root_files_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-php-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("composer.json"), "{\"name\": \"acme/site\"}\n").unwrap();
        let digests = digests_of(ControlKind::Php, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            digests.keys().map(String::as_str).collect::<Vec<_>>(),
            ["app/Http/Kernel.php", "artisan", "composer.json"]
        );
        assert_eq!(
            digests["composer.json"],
            Some(hash_content("{\"name\": \"acme/site\"}\n"))
        );
        assert_eq!(digests["artisan"], None);
        assert_eq!(digests["app/Http/Kernel.php"], None);
        assert!(!ControlKind::Php.reads_from("app/Http/Kernel.php", Language::Php));
        assert!(!ControlKind::Php.names_file("composer.json"));
        assert_eq!(ControlKind::Php.row_key(), "control_inputs:php");
    }

    /// The Ruby kind reads Rails' four root files, present or not, and names
    /// no file to re-resolve (W7-19e).
    #[test]
    fn the_ruby_kind_digests_its_root_files_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-ruby-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("Gemfile"), "gem \"rails\"\n").unwrap();
        std::fs::write(
            dir.join("config/routes.rb"),
            "Rails.application.routes.draw do\nend\n",
        )
        .unwrap();
        let digests = digests_of(ControlKind::Ruby, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            digests.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "Gemfile",
                "app/controllers/application_controller.rb",
                "config/application.rb",
                "config/routes.rb",
            ]
        );
        assert_eq!(digests["Gemfile"], Some(hash_content("gem \"rails\"\n")));
        assert_eq!(
            digests["config/routes.rb"],
            Some(hash_content("Rails.application.routes.draw do\nend\n"))
        );
        assert_eq!(digests["config/application.rb"], None);
        assert!(!ControlKind::Ruby.reads_from("config/routes.rb", Language::Ruby));
        assert!(!ControlKind::Ruby.names_file("Gemfile"));
        assert_eq!(ControlKind::Ruby.row_key(), "control_inputs:ruby");
    }

    /// The .NET kind reads ASP.NET's two root files, present or not, and
    /// names no file to re-resolve; the watcher hands their events to the
    /// sync (W7-19f).
    #[test]
    fn the_dotnet_kind_digests_its_root_files_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-dotnet-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Program.cs"),
            "var app = WebApplication.Create();\n",
        )
        .unwrap();
        let digests = digests_of(ControlKind::Dotnet, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            digests.keys().map(String::as_str).collect::<Vec<_>>(),
            ["Program.cs", "Startup.cs"]
        );
        assert_eq!(
            digests["Program.cs"],
            Some(hash_content("var app = WebApplication.Create();\n"))
        );
        assert_eq!(digests["Startup.cs"], None);
        assert!(!ControlKind::Dotnet.reads_from("Program.cs", Language::CSharp));
        assert!(!ControlKind::Dotnet.names_file("Startup.cs"));
        assert!(is_control_file("Program.cs"));
        assert!(is_control_file("Startup.cs"));
        assert!(!is_control_file("src/Program.cs"));
        assert_eq!(ControlKind::Dotnet.row_key(), "control_inputs:dotnet");
    }

    /// The Swift kind reads Vapor's root `Package.swift`, present or not,
    /// and names no file to re-resolve; the watcher hands its events to the
    /// sync (W7-19g).
    #[test]
    fn the_swift_kind_digests_its_root_file_and_reresolves_none() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-swift-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = digests_of(ControlKind::Swift, &dir, &[]);
        std::fs::write(dir.join("Package.swift"), "// vapor\n").unwrap();
        let digests = digests_of(ControlKind::Swift, &dir, &[]);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(
            missing.into_iter().collect::<Vec<_>>(),
            [("Package.swift".to_string(), None)]
        );
        assert_eq!(
            digests.into_iter().collect::<Vec<_>>(),
            [(
                "Package.swift".to_string(),
                Some(hash_content("// vapor\n"))
            )]
        );
        assert!(!ControlKind::Swift.reads_from("Package.swift", Language::Swift));
        assert!(!ControlKind::Swift.names_file("Package.swift"));
        assert!(is_control_file("Package.swift"));
        assert!(!is_control_file("Sources/App/Package.swift"));
        assert!(!is_control_file("Sources/App/routes.swift"));
        assert_eq!(ControlKind::Swift.row_key(), "control_inputs:swift");
    }

    /// The JS kind reads the four workspace roots Fabric's detection lists
    /// (W7-21): each root's listing of the directories that hold a
    /// `package.json`, and each such manifest; a directory holding none, or
    /// no root at all, is no listing.
    #[test]
    fn the_js_kind_digests_the_workspace_packages_fabric_detection_reads() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-fabric-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fabric = |digests: Digests| -> Vec<(String, Option<String>)> {
            digests
                .into_iter()
                .filter(|(key, _)| {
                    ["packages", "apps", "modules", "libraries"]
                        .iter()
                        .any(|root| {
                            key == &format!("dir:{root}") || key.starts_with(&format!("{root}/"))
                        })
                })
                .collect()
        };
        let none = fabric(digests_of(ControlKind::Js, &dir, &[]));
        std::fs::create_dir_all(dir.join("packages/native")).unwrap();
        std::fs::create_dir_all(dir.join("apps/empty")).unwrap();
        let empty = fabric(digests_of(ControlKind::Js, &dir, &[]));
        let manifest = "{\"peerDependencies\":{\"react-native\":\"*\"}}\n";
        std::fs::write(dir.join("packages/native/package.json"), manifest).unwrap();
        let held = fabric(digests_of(ControlKind::Js, &dir, &[]));
        std::fs::remove_dir_all(&dir).ok();
        let roots = |packages: Option<String>| {
            vec![
                ("dir:apps".to_string(), None),
                ("dir:libraries".to_string(), None),
                ("dir:modules".to_string(), None),
                ("dir:packages".to_string(), packages),
            ]
        };
        assert_eq!(none, roots(None));
        assert_eq!(empty, roots(None));
        let mut expected = roots(Some(hash_content("native")));
        expected.push((
            "packages/native/package.json".to_string(),
            Some(hash_content(manifest)),
        ));
        assert_eq!(held, expected);
    }

    /// W7-23c (KEEP-RUST, OD-B44): the JS kind reads the Angular workspace
    /// markers an app root is found by, `angular.json` and `nx.json` in each
    /// directory from a JavaScript-family file's up to the root (where it
    /// reads the manifests), a missing one as `None`, whether or not the
    /// project uses Angular. Other languages' files add none.
    #[test]
    fn the_js_kind_digests_the_angular_workspace_markers_above_each_file() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-angular-markers-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("ws")).unwrap();
        std::fs::write(dir.join("ws/nx.json"), "{}\n").unwrap();
        let record = |path: &str, language: Language| FileRecord {
            path: path.to_string(),
            content_hash: String::new(),
            language,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        };
        let files = [
            record("ws/apps/x/main.ts", Language::TypeScript),
            record("ws/libs/nav.js", Language::JavaScript),
            record("web/App.vue", Language::Vue),
            record("tools/build.py", Language::Python),
        ];
        let markers: Vec<(String, Option<String>)> = digests_of(ControlKind::Js, &dir, &files)
            .into_iter()
            .filter(|(key, _)| key.ends_with("angular.json") || key.ends_with("nx.json"))
            .collect();
        std::fs::remove_dir_all(&dir).ok();
        let mut expected: Vec<(String, Option<String>)> = [
            "angular.json",
            "nx.json",
            "ws/angular.json",
            "ws/apps/angular.json",
            "ws/apps/nx.json",
            "ws/apps/x/angular.json",
            "ws/apps/x/nx.json",
            "ws/libs/angular.json",
            "ws/libs/nx.json",
            "web/angular.json",
            "web/nx.json",
        ]
        .iter()
        .map(|key| (key.to_string(), None))
        .collect();
        expected.push(("ws/nx.json".to_string(), Some(hash_content("{}\n"))));
        expected.sort();
        assert_eq!(markers, expected);
    }

    /// A fresh temp directory for one test, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "cg-control-inputs-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fields_digest(digest: Option<&Option<String>>) -> bool {
        digest
            .and_then(Option::as_deref)
            .is_some_and(|digest| digest.starts_with(FIELDS_DIGEST_PREFIX))
    }

    /// A `tsconfig.json` and the config its `extends` names, which only the
    /// alias loaders read, take the digest of what they read: unmoved by an
    /// option they do not read, moved by one they do. One they cannot parse
    /// keeps its whole text's digest, and one another reader of the kind
    /// records too (a `package.json` an `extends` names) keeps the digest
    /// that reader gives it.
    #[test]
    fn alias_configs_take_the_digest_of_what_the_loaders_read() {
        let dir = Scratch::new("alias-fields");
        let package = "{\"name\":\"app\",\"compilerOptions\":{\"baseUrl\":\".\"}}\n";
        dir.write("package.json", package);
        dir.write(
            "configs/base.json",
            "{\"extends\":\"../package.json\",\"compilerOptions\":{\"paths\":{\"@/*\":[\"src/*\"]}}}\n",
        );
        dir.write("tsconfig.json", "{\"extends\":\"./configs/base.json\"}\n");
        let before = digests_of(ControlKind::Js, &dir.0, &[]);
        assert!(fields_digest(before.get("tsconfig.json")), "{before:?}");
        assert!(fields_digest(before.get("configs/base.json")), "{before:?}");
        assert_eq!(
            before.get("package.json"),
            Some(&Some(hash_content(package))),
            "another reader reads the manifest whole"
        );

        dir.write(
            "tsconfig.json",
            "{\n  \"extends\": \"./configs/base.json\",\n  \"compilerOptions\": { \"strict\": true },\n}\n",
        );
        assert_eq!(digests_of(ControlKind::Js, &dir.0, &[]), before);

        dir.write(
            "configs/base.json",
            "{\"extends\":\"../package.json\",\"compilerOptions\":{\"paths\":{\"@/*\":[\"lib/*\"]}}}\n",
        );
        let moved = digests_of(ControlKind::Js, &dir.0, &[]);
        assert_ne!(
            moved.get("configs/base.json"),
            before.get("configs/base.json")
        );
        assert_eq!(moved.get("tsconfig.json"), before.get("tsconfig.json"));

        let broken = "{\"extends\":\"./configs/base.json\"\n";
        dir.write("tsconfig.json", broken);
        let unparsed = digests_of(ControlKind::Js, &dir.0, &[]);
        assert_eq!(
            unparsed.get("tsconfig.json"),
            Some(&Some(hash_content(broken)))
        );
    }

    /// The root `go.mod` keeps its whole text's digest, since framework
    /// detection reads all of it; one below the root takes the digest of
    /// its module path, unmoved by a requirement and moved by a rename.
    #[test]
    fn a_nested_go_mod_takes_the_digest_of_its_module_path() {
        let dir = Scratch::new("go-fields");
        let root = "module example.com/app\n\ngo 1.22\n";
        dir.write("go.mod", root);
        dir.write("svc/go.mod", "module example.com/svc\n\ngo 1.22\n");
        let files = [FileRecord {
            path: "svc/main.go".to_string(),
            content_hash: String::new(),
            language: Language::Go,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        }];
        let before = digests_of(ControlKind::Go, &dir.0, &files);
        assert_eq!(before.get("go.mod"), Some(&Some(hash_content(root))));
        assert!(fields_digest(before.get("svc/go.mod")), "{before:?}");

        dir.write(
            "svc/go.mod",
            "module example.com/svc\n\ngo 1.22\n\nrequire golang.org/x/text v0.14.0\n",
        );
        assert_eq!(digests_of(ControlKind::Go, &dir.0, &files), before);
        dir.write("svc/go.mod", "module example.com/other\n\ngo 1.22\n");
        assert_ne!(
            digests_of(ControlKind::Go, &dir.0, &files).get("svc/go.mod"),
            before.get("svc/go.mod")
        );
        let requiring =
            "module example.com/app\n\ngo 1.22\n\nrequire github.com/gogf/gf/v2 v2.7.0\n";
        dir.write("go.mod", requiring);
        assert_eq!(
            digests_of(ControlKind::Go, &dir.0, &files).get("go.mod"),
            Some(&Some(hash_content(requiring)))
        );
    }

    /// A row matches what a kind read now when every input has the digest
    /// it has now, or, for one whose digest covers its fields, the whole
    /// text's digest of the same read, which an older engine recorded; an
    /// input that moved, came or went does not match.
    #[test]
    fn a_row_matches_by_this_engines_digests_or_an_older_engines() {
        let dir = Scratch::new("row-match");
        let config = "{\"compilerOptions\":{\"baseUrl\":\".\"}}\n";
        dir.write("tsconfig.json", config);
        dir.write("package.json", "{\"name\":\"app\"}\n");
        let now = inputs_of(ControlKind::Js, &dir.0, &[]);
        assert_eq!(
            now.whole.get("tsconfig.json"),
            Some(&hash_content(config)),
            "{now:?}"
        );
        assert_eq!(matches(&now.digests, &now), Some(false));
        let mut older = now.digests.clone();
        for (key, whole) in &now.whole {
            older.insert(key.clone(), Some(whole.clone()));
        }
        assert_ne!(older, now.digests);
        assert_eq!(matches(&older, &now), Some(true));
        let mut moved = older.clone();
        moved.insert(
            "tsconfig.json".to_string(),
            Some(hash_content("{\"compilerOptions\":{}}\n")),
        );
        assert_eq!(matches(&moved, &now), None);
        let mut gone = now.digests.clone();
        gone.remove("tsconfig.json");
        assert_eq!(matches(&gone, &now), None);
        let mut came = now.digests.clone();
        came.insert("extra.json".to_string(), None);
        assert_eq!(matches(&came, &now), None);
        let mut other = now.digests.clone();
        other.insert(
            "package.json".to_string(),
            Some(hash_content("{\"name\":\"other\"}\n")),
        );
        assert_eq!(matches(&other, &now), None);
    }

    /// The files the synthesis stage last read beside the index, and the
    /// candidates it found no file at, are inputs whose events the watcher
    /// hands to a sync (W7-17b).
    #[test]
    fn the_synthesis_stage_inputs_are_recorded_inputs() {
        let dir = std::env::temp_dir().join(format!(
            "cg-control-inputs-synthesis-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir.join("index.db")).unwrap();
        assert_eq!(recorded_paths(&store).unwrap(), RecordedInputs::default());
        store
            .set_project_metadata(
                codegraph_resolve::synthesis::INPUTS_KEY,
                r#"{"missing.def":null,"src/ops.def":"0123"}"#,
            )
            .unwrap();
        let recorded = recorded_paths(&store).unwrap();
        assert!(recorded.may_move("src/ops.def", false));
        assert!(recorded.may_move("missing.def", false));
        assert!(!recorded.may_move("src/other.def", false));
        drop(store);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A temp directory holding `repo/`, the project root, beside
    /// `package.json`, `angular.json` and `outside/`, which hold text no
    /// digest may carry: what a stored row that leaves the root leads to.
    struct OutsideTree {
        base: PathBuf,
        /// The digest of each file outside the root, as a read gives it.
        outside: Vec<(PathBuf, String)>,
    }

    impl Drop for OutsideTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    impl OutsideTree {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "cg-control-inputs-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(base.join("repo/src")).unwrap();
            std::fs::create_dir_all(base.join("outside")).unwrap();
            std::fs::write(base.join("repo/src/a.ts"), "export const a = 1;\n").unwrap();
            let mut outside = Vec::new();
            for relative in [
                "package.json",
                "angular.json",
                "nx.json",
                "outside/package.json",
                "outside/angular.json",
                "outside/nx.json",
                "outside/Cargo.toml",
                "outside/go.mod",
                "outside/x.csproj",
            ] {
                let text = format!("{{\"outside\": \"OUTSIDE-CONTROL-{relative}\"}}\n");
                std::fs::write(base.join(relative), &text).unwrap();
                outside.push((base.join(relative), hash_content(&text)));
            }
            Self { base, outside }
        }

        fn root(&self) -> PathBuf {
            self.base.join("repo")
        }

        /// Stored rows a swapped-in database can hold: one in stored form,
        /// and ones that leave the root by `..`, by an absolute path, or by
        /// a `\` this host's paths may read as a separator.
        fn rows(&self) -> Vec<FileRecord> {
            let absolute = self
                .base
                .join("outside")
                .to_string_lossy()
                .replace('\\', "/");
            let mut rows = vec![("src/a.ts".to_string(), Language::TypeScript)];
            for (name, language) in [
                ("x.ts", Language::TypeScript),
                ("x.rs", Language::Rust),
                ("x.go", Language::Go),
                ("x.cs", Language::CSharp),
            ] {
                rows.push((format!("../outside/{name}"), language));
                rows.push((format!("{absolute}/{name}"), language));
                rows.push((format!("..\\outside\\{name}"), language));
                rows.push((format!("src/..\\..\\outside\\{name}"), language));
            }
            rows.into_iter()
                .map(|(path, language)| FileRecord {
                    path,
                    content_hash: String::new(),
                    language,
                    size: 0,
                    modified_at: 0,
                    indexed_at: 0,
                    node_count: 0,
                    errors: Vec::new(),
                    generated: false,
                })
                .collect()
        }

        /// Every key of `digests` that names a path outside the root, and
        /// every digest of a file outside it, one report line each.
        fn escapes(&self, kind: ControlKind, digests: &Digests) -> Vec<String> {
            let mut out = Vec::new();
            for (key, digest) in digests {
                let path = key.strip_prefix("dir:").unwrap_or(key);
                let inside = path == "."
                    || (codegraph_core::project_path::check_within_root(path).is_ok()
                        && !path.contains('\\'));
                if !inside {
                    out.push(format!("{kind:?}: key {key} leaves the root"));
                }
                for (file, outside) in &self.outside {
                    if digest.as_deref() == Some(outside.as_str()) {
                        out.push(format!("{kind:?}: {key} holds {}", file.display()));
                    }
                }
            }
            out
        }
    }

    /// S1f: a stored row that leaves the root, as a swapped-in database
    /// holds it, leads no kind's readers to read or probe a path outside the
    /// root; the row in stored form still has its inputs.
    #[test]
    fn stored_rows_outside_the_root_lead_no_control_input_out_of_it() {
        let tree = OutsideTree::new("outside-rows");
        let rows = tree.rows();
        let mut escapes = Vec::new();
        for kind in ControlKind::ALL {
            escapes.extend(tree.escapes(kind, &digests_of(kind, &tree.root(), &rows)));
        }
        assert!(escapes.is_empty(), "{}", escapes.join("\n"));
        let js = digests_of(ControlKind::Js, &tree.root(), &rows);
        assert!(js.contains_key("src/package.json"), "{js:?}");
    }

    /// S1f: the rows a full index and a sync write from the store hold no
    /// input outside the root either.
    #[test]
    fn the_rows_written_from_a_store_with_outside_rows_stay_inside() {
        let tree = OutsideTree::new("outside-store");
        let store = Store::open(&tree.base.join("index.db")).unwrap();
        for row in tree.rows() {
            store.upsert_file(&row).unwrap();
        }
        write_index_rows(&store, &tree.root(), &[]).unwrap();
        let mut escapes = Vec::new();
        for kind in ControlKind::ALL {
            escapes.extend(tree.escapes(kind, &read_row(&store, kind).unwrap().unwrap()));
        }
        let check = check(&store, &tree.root(), true, false, &[], &[]).unwrap();
        for (kind, digests) in &check.rows {
            escapes.extend(tree.escapes(*kind, digests));
        }
        assert!(escapes.is_empty(), "{}", escapes.join("\n"));
        drop(store);
    }

    /// S1f's second check: a project path a reader builds that leaves the
    /// root lexically is read as a missing file, though one is there.
    #[test]
    fn a_project_path_outside_the_root_is_read_as_missing() {
        let tree = OutsideTree::new("outside-digest");
        let root = tree.root();
        assert!(digest_within(&root, "src/a.ts").is_some());
        let absolute = tree.base.join("package.json");
        for relative in [
            "../package.json",
            "src/../../package.json",
            "../outside/package.json",
            absolute.to_str().unwrap(),
        ] {
            assert_eq!(digest_within(&root, relative), None, "{relative}");
        }
    }

    /// A TypeScript row at `path`, as the store holds it.
    fn typescript_row(path: &str) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: String::new(),
            language: Language::TypeScript,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        }
    }

    /// Beside a stored row, a row that leaves the root by `..` gives the JS
    /// kind no digest of a file outside it: a key outside the root has no
    /// digest, no digest holds an outside file's text, and the keys inside
    /// the root hold what the stored row alone gives them.
    #[test]
    fn js_digests_never_read_a_candidate_outside_the_root() {
        let tree = OutsideTree::new("js-outside-candidates");
        let root = tree.root();
        let stored = digests_of(ControlKind::Js, &root, &[typescript_row("src/a.ts")]);
        let both = digests_of(
            ControlKind::Js,
            &root,
            &[
                typescript_row("src/a.ts"),
                typescript_row("../outside/x.ts"),
            ],
        );
        let inside = |key: &str| {
            let path = key.strip_prefix("dir:").unwrap_or(key);
            path == "."
                || (codegraph_core::project_path::check_within_root(path).is_ok()
                    && !path.contains('\\'))
        };
        let mut read_outside = Vec::new();
        for (key, digest) in &both {
            if !inside(key) && digest.is_some() {
                read_outside.push(format!("{key} was read"));
            }
            for (file, outside) in &tree.outside {
                if digest.as_deref() == Some(outside.as_str()) {
                    read_outside.push(format!("{key} holds {}", file.display()));
                }
            }
        }
        assert!(read_outside.is_empty(), "{}", read_outside.join("\n"));
        let kept: Digests = both.into_iter().filter(|(key, _)| inside(key)).collect();
        assert_eq!(kept, stored);
    }

    /// On Unix `C:web` is an ordinary directory name, so a TypeScript row in
    /// it is in stored form. The Angular markers and the manifest the JS kind
    /// lists in `C:web` are files its readers never read, since their lexical
    /// rule refuses a drive prefix on every host: each keeps its key with no
    /// digest, though `angular.json` and `package.json` are there. The root's
    /// manifest keeps its digest.
    #[cfg(unix)]
    #[test]
    fn js_digests_skip_a_candidate_the_readers_never_read() {
        let tree = OutsideTree::new("js-drive-directory");
        let root = tree.root();
        std::fs::create_dir_all(root.join("C:web")).unwrap();
        std::fs::write(root.join("C:web/main.ts"), "export const web = 1;\n").unwrap();
        for manifest in ["C:web/angular.json", "C:web/package.json", "package.json"] {
            std::fs::write(root.join(manifest), "{}\n").unwrap();
        }
        let digests = digests_of(ControlKind::Js, &root, &[typescript_row("C:web/main.ts")]);
        let keys = [
            "C:web/angular.json",
            "C:web/nx.json",
            "C:web/package.json",
            "package.json",
        ];
        let got: Vec<(&str, Option<&Option<String>>)> =
            keys.iter().map(|key| (*key, digests.get(*key))).collect();
        let root_manifest = Some(hash_content("{}\n"));
        assert_eq!(
            got,
            [
                ("C:web/angular.json", Some(&None)),
                ("C:web/nx.json", Some(&None)),
                ("C:web/package.json", Some(&None)),
                ("package.json", Some(&root_manifest)),
            ]
        );
    }

    /// The same directory named as a workspace member on Unix, written out
    /// and through a glob: the workspace loader applies the lexical rule to
    /// its entries and member folders too, so `C:web` is no member and its
    /// `package.json` is read by no reader of the kind. Framework detection
    /// lists the key, which keeps no digest, as the Angular marker there
    /// does; nothing the loader lists is below `C:web`.
    #[cfg(unix)]
    #[test]
    fn js_digests_give_a_workspace_member_the_lexical_rule_refuses_no_digest() {
        let tree = OutsideTree::new("js-drive-workspace-member");
        let root = tree.root();
        std::fs::create_dir_all(root.join("C:web")).unwrap();
        std::fs::write(root.join("C:web/index.ts"), "export class Button {}\n").unwrap();
        std::fs::write(root.join("C:web/package.json"), "{\"name\":\"@acme/ui\"}\n").unwrap();
        std::fs::write(root.join("C:web/angular.json"), "{}\n").unwrap();
        for workspaces in ["[\"C:web\"]", "[\"*\"]"] {
            std::fs::write(
                root.join("package.json"),
                format!("{{\"name\":\"root\",\"private\":true,\"workspaces\":{workspaces}}}\n"),
            )
            .unwrap();
            let digests = digests_of(ControlKind::Js, &root, &[typescript_row("C:web/index.ts")]);
            assert_eq!(
                digests.get("C:web/package.json"),
                Some(&None),
                "{workspaces}: no reader reads the manifest"
            );
            assert_eq!(
                digests.get("C:web/angular.json"),
                Some(&None),
                "{workspaces}"
            );
            let below: Vec<&String> = digests
                .keys()
                .filter(|key| {
                    key.strip_prefix("dir:")
                        .is_some_and(|dir| dir.starts_with("C:web"))
                })
                .collect();
            assert!(below.is_empty(), "{workspaces}: listed {below:?}");
        }
    }

    /// A temp directory holding `repo/`, the project root, beside
    /// `index.db`: a pnpm workspace whose glob walks every folder below
    /// `packages/`, with one member, `@acme/p0`, and folders of sources
    /// below it.
    struct WalkTree {
        base: PathBuf,
    }

    impl Drop for WalkTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    impl WalkTree {
        fn new(tag: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "cg-control-inputs-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let tree = Self { base };
            for (relative, text) in [
                ("package.json", "{\"name\":\"root\"}\n"),
                ("pnpm-workspace.yaml", "packages:\n  - 'packages/**'\n"),
                ("packages/p0/package.json", "{\"name\":\"@acme/p0\"}\n"),
                ("packages/p0/src/a/d/f0.ts", "export const f0 = 0;\n"),
            ] {
                tree.write(relative, text);
            }
            tree
        }

        fn root(&self) -> PathBuf {
            self.base.join("repo")
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.root().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    /// #2638's walk: a folder coming into a workspace glob's walk that
    /// names no member, an empty one below a member's sources or a build's
    /// `dist/esm/a/d`, moves no JS input, whether a CLI sync reads the kind
    /// again or a watcher's sync is handed the new folders: the members are
    /// what they were, so no JavaScript-family file re-resolves. The row
    /// still records the new folders, so the watcher hears what comes into
    /// them. A member's folder that comes in moves the kind.
    #[test]
    fn a_folder_a_workspace_walk_lists_moves_the_js_kind_only_with_the_members() {
        let tree = WalkTree::new("walk-folders");
        let root = tree.root();
        let store = Store::open(&tree.base.join("index.db")).unwrap();
        write_index_rows(&store, &root, &[]).unwrap();
        std::fs::create_dir(root.join("packages/p0/src/a/d/new")).unwrap();
        std::fs::create_dir_all(root.join("packages/p0/dist/esm/a/d")).unwrap();
        let full = check(&store, &root, true, false, &[], &[]).unwrap();
        let handed = [
            "packages/p0/src/a/d/new".to_string(),
            "packages/p0/dist".to_string(),
        ];
        let watched = check(&store, &root, false, false, &handed, &[]).unwrap();
        tree.write("packages/p1/package.json", "{\"name\":\"@acme/p1\"}\n");
        let member = check(&store, &root, true, false, &[], &[]).unwrap();
        drop(store);
        assert!(
            !full.changed.contains(&ControlKind::Js),
            "a CLI sync re-resolves every JavaScript-family file for folders that name no member"
        );
        assert!(
            !watched.changed.contains(&ControlKind::Js),
            "a watcher's sync re-resolves every JavaScript-family file for folders that name no \
             member"
        );
        let row = watched
            .rows
            .get(&ControlKind::Js)
            .expect("the watcher's sync reads the JS kind again for a folder the walk lists");
        for dir in ["packages/p0/src/a/d/new", "packages/p0/dist/esm/a/d"] {
            assert!(
                row.contains_key(&format!("dir:{dir}")),
                "the row records no listing of {dir}: {row:?}"
            );
        }
        assert!(
            member.changed.contains(&ControlKind::Js),
            "a member's folder that comes into the walk moves the JS kind"
        );
    }

    /// #2638's walk: a manifest the walk of `packages/**` probes for a
    /// member, in a folder that names none, moves no JS input when it comes
    /// or goes: a build's dual-package marker in `dist/esm`, which declares
    /// no name, and a copy of the member's manifest in `dist`, whose name
    /// the member nearer the root keeps. A CLI sync and a watcher's sync
    /// handed the two files read the members as they were, so no
    /// JavaScript-family file re-resolves.
    #[test]
    fn a_manifest_the_walk_probes_that_names_no_member_moves_no_js_input() {
        let tree = WalkTree::new("walk-manifests");
        let root = tree.root();
        let store = Store::open(&tree.base.join("index.db")).unwrap();
        let marker = "packages/p0/dist/esm/package.json";
        let copy = "packages/p0/dist/package.json";
        let handed = [marker.to_string(), copy.to_string()];
        let syncs = |store: &Store| {
            [
                (
                    "a CLI sync",
                    check(store, &root, true, false, &[], &[]).unwrap(),
                ),
                (
                    "a watcher's sync",
                    check(store, &root, false, false, &handed, &[]).unwrap(),
                ),
            ]
        };
        write_index_rows(&store, &root, &[]).unwrap();
        tree.write(marker, "{\"type\":\"module\"}\n");
        tree.write(copy, "{\"name\":\"@acme/p0\",\"version\":\"1.0.0\"}\n");
        let came = syncs(&store);
        write_index_rows(&store, &root, &[]).unwrap();
        std::fs::remove_file(root.join(marker)).unwrap();
        std::fs::remove_file(root.join(copy)).unwrap();
        let went = syncs(&store);
        drop(store);
        for (edit, syncs) in [("come", came), ("go", went)] {
            for (sync, checked) in syncs {
                assert!(
                    !checked.changed.contains(&ControlKind::Js),
                    "{sync} re-resolves every JavaScript-family file when manifests that name \
                     no member {edit}"
                );
            }
        }
    }

    /// Of two members that declare one name, the one `a/**` finds keeps it
    /// over the exact entry `b/core`. Then 10,000 folders come into `a`,
    /// before `a/x` in name order, and the walk stops at its folder budget
    /// before it lists `a/x`, so `b/core` takes the name. No file the row
    /// compares moved: each member's manifest is also read, with the same
    /// digest, by the readers of the module below it, and the new folders
    /// are triggers. The member map alone moves the kind, for a CLI sync
    /// and for a watcher's sync handed a new folder.
    #[test]
    fn the_member_map_alone_moves_the_js_kind_when_the_budget_hands_a_name_to_another_member() {
        let tree = WalkTree::new("walk-member-map");
        let root = tree.root();
        tree.write(
            "pnpm-workspace.yaml",
            "packages:\n  - 'a/**'\n  - 'b/core'\n",
        );
        for dir in ["a/x/core", "b/core"] {
            tree.write(
                &format!("{dir}/package.json"),
                "{\"name\":\"@acme/core\"}\n",
            );
            tree.write(&format!("{dir}/index.ts"), "export const core = 1;\n");
        }
        let store = Store::open(&tree.base.join("index.db")).unwrap();
        for dir in ["a/x/core", "b/core"] {
            store
                .upsert_file(&typescript_row(&format!("{dir}/index.ts")))
                .unwrap();
        }
        write_index_rows(&store, &root, &[]).unwrap();
        let before = read_row(&store, ControlKind::Js).unwrap().expect("the row");
        for index in 0..codegraph_resolve::workspace_packages::GLOB_DIR_BUDGET {
            std::fs::create_dir_all(root.join(format!("a/f{index:05}"))).unwrap();
        }
        // Under a subscriber of its own: these reads stop at the budget and
        // log it, and `tracing` caches a callsite's interest, so a log
        // callsite first reached on a thread with no subscriber can stay
        // disabled for the tests that record this module's events.
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (full, watched) = tracing::subscriber::with_default(LevelRecorder(events), || {
            (
                check(&store, &root, true, false, &[], &[]).unwrap(),
                check(&store, &root, false, false, &["a/f00000".to_string()], &[]).unwrap(),
            )
        });
        drop(store);
        let members =
            codegraph_resolve::workspace_packages::load_workspace_packages(&root.to_string_lossy())
                .map(|packages| packages.by_name);
        assert_eq!(
            members,
            Some(BTreeMap::from([(
                "@acme/core".to_string(),
                "b/core".to_string()
            )]))
        );
        for (sync, checked) in [("a CLI sync", &full), ("a watcher's sync", &watched)] {
            assert!(
                checked.changed.contains(&ControlKind::Js),
                "{sync} keeps the JavaScript-family files' resolution while another member \
                 takes the name"
            );
        }
        let files = |row: &Digests| -> Vec<(String, Option<String>)> {
            compared(row)
                .filter(|(key, _)| *key != WORKSPACE_MEMBERS_KEY)
                .map(|(key, digest)| (key.clone(), digest.clone()))
                .collect()
        };
        let after = &full.rows[&ControlKind::Js];
        assert_eq!(files(&before), files(after), "the files the row compares");
        assert_ne!(
            before.get(WORKSPACE_MEMBERS_KEY),
            after.get(WORKSPACE_MEMBERS_KEY)
        );
    }

    /// A manifest the walk probes in a folder that names no member keeps
    /// the digest another reader of the kind gives it, whichever writes the
    /// key first: the alias reader, which reads it here as a config's
    /// `extends` before the workspace loader reads it, and the manifest
    /// reader of the indexed module below it, after.
    #[test]
    fn a_manifest_that_names_no_member_keeps_the_digest_another_reader_gives_it() {
        let tree = WalkTree::new("walk-other-readers");
        let root = tree.root();
        let config = "packages/p0/lib/package.json";
        let marker = "packages/p0/src/package.json";
        tree.write(config, "{\"compilerOptions\":{}}\n");
        tree.write(marker, "{\"type\":\"module\"}\n");
        tree.write(
            "tsconfig.json",
            "{\"extends\":\"./packages/p0/lib/package.json\"}\n",
        );
        let digests = digests_of(
            ControlKind::Js,
            &root,
            &[typescript_row("packages/p0/src/a/d/f0.ts")],
        );
        assert_eq!(
            [config, marker].map(|key| digests.get(key).cloned()),
            [
                Some(Some(hash_content("{\"compilerOptions\":{}}\n"))),
                Some(Some(hash_content("{\"type\":\"module\"}\n"))),
            ]
        );
    }

    /// The JS row holds the member map's digest and a member's own manifest
    /// by its digest, and a trigger for each folder a glob's walk lists and
    /// each manifest the loader finds no file at. The member
    /// map names no file an event can name; each trigger stays a recorded
    /// input. A project with no member holds no member map.
    #[test]
    fn the_js_row_holds_the_member_map_and_a_trigger_for_what_the_walk_lists() {
        let tree = WalkTree::new("walk-row");
        let root = tree.root();
        std::fs::create_dir_all(root.join("packages/p0/src/empty")).unwrap();
        let digests = digests_of(ControlKind::Js, &root, &[]);
        let packages =
            codegraph_resolve::workspace_packages::load_workspace_packages(&root.to_string_lossy())
                .expect("the member");
        let trigger = Some(TRIGGER.to_string());
        let got: Vec<(&str, Option<&Option<String>>)> = [
            WORKSPACE_MEMBERS_KEY,
            "packages/p0/package.json",
            "dir:packages/p0/src",
            "packages/p0/src/empty/package.json",
        ]
        .into_iter()
        .map(|key| (key, digests.get(key)))
        .collect();
        assert_eq!(
            got,
            [
                (WORKSPACE_MEMBERS_KEY, Some(&Some(packages.fingerprint()))),
                (
                    "packages/p0/package.json",
                    Some(&Some(hash_content("{\"name\":\"@acme/p0\"}\n")))
                ),
                ("dir:packages/p0/src", Some(&trigger)),
                ("packages/p0/src/empty/package.json", Some(&trigger)),
            ]
        );
        let store = Store::open(&tree.base.join("index.db")).unwrap();
        write_index_rows(&store, &root, &[]).unwrap();
        let recorded = recorded_paths(&store).unwrap();
        drop(store);
        assert!(
            !recorded.paths.contains(WORKSPACE_MEMBERS_KEY),
            "the member map is no recorded input"
        );
        assert!(recorded.may_move("packages/p0/src/empty/package.json", false));
        assert!(recorded.may_move("packages/p0/src/new", true));
        tree.write("packages/p0/package.json", "{}\n");
        let unnamed = digests_of(ControlKind::Js, &root, &[]);
        assert_eq!(unnamed.get(WORKSPACE_MEMBERS_KEY), None, "no member");
    }

    /// A manifest a glob's walk probes in an ohpm member's folder is the
    /// member's own, with its digest, whether or not the step budget refused
    /// the member's `main` read: the `file:` dependency names the folder
    /// without the read. Four ohpm members under `core/`, which a `core/*`
    /// glob also walks; `data4`'s folder holds a nameless `package.json`.
    #[test]
    fn a_refused_ohpm_members_folder_keeps_its_manifests_digest() {
        let tree = WalkTree::new("walk-refused-ohpm");
        let root = tree.root();
        tree.write("pnpm-workspace.yaml", "packages:\n  - 'core/*'\n");
        tree.write(
            "feature/goods/oh-package.json5",
            "{ \"name\": \"goods\", \"dependencies\": { \"data1\": \"file:../../core/data1\", \
             \"data2\": \"file:../../core/data2\", \"data3\": \"file:../../core/data3\", \
             \"data4\": \"file:../../core/data4\" } }\n",
        );
        let large = {
            let head = "{ \"main\": \"src/entry.ets\", \"pad\": \"";
            let tail = "\" }\n";
            format!(
                "{head}{}{tail}",
                "x".repeat(1_024_000 - head.len() - tail.len())
            )
        };
        for index in 1..=4 {
            tree.write(&format!("core/data{index}/oh-package.json5"), &large);
        }
        let manifest = "core/data4/package.json";
        tree.write(manifest, "{\"private\":true}\n");
        let digest = Some(Some(hash_content("{\"private\":true}\n")));
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (refused, refused_read) =
            tracing::subscriber::with_default(LevelRecorder(events), || {
                (
                    digests_of(ControlKind::Js, &root, &[]),
                    codegraph_resolve::workspace_packages::read_workspace(&root.to_string_lossy()),
                )
            });
        tree.write(
            "core/data4/oh-package.json5",
            "{ \"name\": \"data4\", \"main\": \"src/entry.ets\" }\n",
        );
        let small = digests_of(ControlKind::Js, &root, &[]);
        assert!(refused_read.truncated, "data4's read is refused");
        assert_eq!(
            refused_read
                .packages
                .as_ref()
                .and_then(|packages| packages.by_name.get("data4")),
            None,
            "data4's imports resolve to nothing"
        );
        assert_eq!(small.get(manifest).cloned(), digest, "data4 read whole");
        assert_eq!(refused.get(manifest).cloned(), digest, "data4 refused");
    }

    /// Counts the WARN events of this module on the threads it is the
    /// default subscriber of.
    struct WarnCounter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl tracing::Subscriber for WarnCounter {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let metadata = event.metadata();
            if *metadata.level() == tracing::Level::WARN
                && metadata.target() == "codegraph_watch::control_inputs"
            {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// A JS control-input read whose workspace globs stop at the folder
    /// budget logs one warning, since a member below a folder they left
    /// unlisted is not found; one that lists every folder logs none.
    #[test]
    fn a_workspace_read_that_stops_at_the_folder_budget_warns_once() {
        let tree = WalkTree::new("walk-budget-warning");
        let root = tree.root();
        let warnings = |root: &Path| {
            let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            tracing::subscriber::with_default(WarnCounter(count.clone()), || {
                digests_of(ControlKind::Js, root, &[]);
            });
            count.load(std::sync::atomic::Ordering::SeqCst)
        };
        let whole = warnings(&root);
        for index in 0..codegraph_resolve::workspace_packages::GLOB_DIR_BUDGET {
            std::fs::create_dir_all(root.join(format!("packages/f{index:05}"))).unwrap();
        }
        let cut = warnings(&root);
        assert_eq!(
            (whole, cut),
            (0, 1),
            "warnings: every folder listed, then 10,001"
        );
    }

    /// Records the level of each event of this module on the threads it is
    /// the default subscriber of.
    struct LevelRecorder(std::sync::Arc<std::sync::Mutex<Vec<tracing::Level>>>);

    impl tracing::Subscriber for LevelRecorder {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let metadata = event.metadata();
            if metadata.target() == "codegraph_watch::control_inputs" {
                self.0.lock().unwrap().push(*metadata.level());
            }
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// One process warns once a project that its workspace globs stopped at
    /// their budget, however many syncs read the JS kind's inputs again, as
    /// a daemon's do on every edit: each later read logs it at debug.
    /// Another project still gets its own warning.
    #[test]
    fn a_process_warns_once_a_project_that_its_workspace_read_stops_at_the_budget() {
        let trees = [
            WalkTree::new("walk-warn-once"),
            WalkTree::new("walk-warn-once-other"),
        ];
        for tree in &trees {
            for index in 0..codegraph_resolve::workspace_packages::GLOB_DIR_BUDGET {
                std::fs::create_dir_all(tree.root().join(format!("packages/f{index:05}"))).unwrap();
            }
        }
        let levels = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        tracing::subscriber::with_default(LevelRecorder(levels.clone()), || {
            // A callsite another thread reached first may be cached as
            // disabled for this subscriber; ask every subscriber again.
            tracing::callsite::rebuild_interest_cache();
            for tree in [&trees[0], &trees[0], &trees[1]] {
                digests_of(ControlKind::Js, &tree.root(), &[]);
            }
        });
        let levels = levels.lock().unwrap().clone();
        assert_eq!(
            levels,
            [
                tracing::Level::WARN,
                tracing::Level::DEBUG,
                tracing::Level::WARN
            ],
            "events of three reads: a project, the same project again, another project"
        );
    }
}
