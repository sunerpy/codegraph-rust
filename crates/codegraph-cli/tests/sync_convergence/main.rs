//! Cross-language sync-versus-fresh convergence matrix.
//!
//! Every case writes a `before` tree, indexes it with the built
//! `codegraph init`, applies one edit, and brings the index up to date through
//! two drivers:
//!
//! - `cli`: `codegraph sync`, the full-scan path a user or a git hook runs;
//! - `watch`: the file watcher's path, `codegraph_watch::sync_changed_paths`
//!   with exactly the changed paths. When an edit touches a watcher control
//!   file (the index root's `config.toml` or `codegraph.json`, or the root
//!   `.gitignore`), the real watcher reloads its scope and runs one full
//!   reconcile instead (`watcher.rs`, the control-file branch of the event
//!   loop), so the driver does the same.
//!
//! The oracle writes the final tree into a separate directory and runs a fresh
//! `init` from an empty index. Each driver's database must equal the oracle's
//! under `canonicalize_db` and `diff_canonical`: every node, file, edge and
//! unresolved reference by its full natural key, plus the schema text. Nothing
//! is compared by count, and no existing database is ever re-indexed.
//!
//! Each case also names the edges its `before` and fresh indexes must hold, so
//! a case cannot pass by exercising nothing. A known gap is an `#[ignore]`d case
//! whose reason names the plan item that fixes it, or says `unscheduled` when no
//! item has taken it yet; run with `-- --ignored`, it fails.
//! `sync_matrix_covers_every_extracted_language` fails when a language with an
//! extractor has no case that runs, and `sync_matrix_covers_every_change_kind`
//! when a [`Change`] has none.

#[path = "../probes/support.rs"]
mod support;

mod c_preparse_cases;
mod cases;
mod cpp_budget;
mod cpp_member_cases;
mod escalation;
mod iface_overloads;
mod js_module_cases;
#[cfg(unix)]
mod literal;
mod rust_cases;
#[cfg(unix)]
mod unreadable;
#[cfg(windows)]
mod unreadable_windows;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use codegraph_bench::oracle::{canonicalize_db, diff_canonical};
use codegraph_core::types::Language;

use support::{Graph, Indexed, Project};

/// The metadata rows [`run_case`] compares beside the canonical rows, by key
/// prefix: what the cases that build their trees themselves (`unreadable`,
/// `unreadable_windows`) and those that run their own flow (a framework or
/// Lua loader change that finds a stored file gone, in `cases`) compare as
/// well.
const METADATA_PREFIXES: &[&str] = &[
    "js_module_surface",
    "cpp_type_surface",
    "cpp_namespace_surface",
    "java_type_heads",
    "kotlin_surface",
    "scala_surface",
    "csharp_surface",
    "member_surface",
    "ruby_heads",
    "cfml_heads",
    "solidity_heads",
    "swift_heads",
    "objc_heads",
    "go_heads",
    "rust_module",
    "php_heads",
    "lua_module",
    "dart_heads",
    "dart_library",
    "shopify_themes",
    "class_heads",
    "control_inputs",
    "frameworks_",
    "dart_pubspec",
    "synthesis_unindexed_inputs",
    "synthesis_pass",
    "play_routes",
    "laravel_routes",
    "drupal_refs",
    "vapor_routes",
    "rust_crate_roots",
    "rn_bridge",
    "binding_facts",
    "lua_loaders",
];

/// The kind of change a case applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    /// A file appears that satisfies an import or include an unchanged file
    /// already has.
    AddImportTarget,
    /// Only a body changes; every declaration keeps its identity.
    BodyEdit,
    /// A declaration is renamed in its own file, under unchanged references.
    RenameSymbol,
    /// A module an unchanged file imports is deleted.
    DeleteImportedModule,
    /// An `extends`/`implements`-style clause changes.
    EditHeritage,
    /// A second declaration of an already-referenced name appears elsewhere.
    AddCompetitor,
    /// A project control file changes: one resolution reads (`package.json`,
    /// `tsconfig.json`, `jsconfig.json` or a config it extends, a workspace
    /// member's manifest, a `.csproj` or `.props`, a `Cargo.toml`, a `go.mod`,
    /// a Tauri config, an Angular workspace's `angular.json` or `nx.json`,
    /// a folder a workspace glob's walk lists),
    /// the root `.gitignore`, `.git/info/exclude`, the index root's
    /// `config.toml` or `codegraph.json`, a Shopify theme marker
    /// (`layout/theme.liquid`, `config/settings_schema.json`), or a file
    /// that moves a folder's unchanged files in or out of scope (a
    /// `project.godot`, a nested `.git` pointer).
    ControlFile,
    /// A `.h` header changes from C to C++ content, or an `.inc` include
    /// between PHP and Pascal content.
    HeaderFlip,
    /// A `.js` file gains Flow's `@flow` pragma, so it is read as TSX.
    PragmaFlip,
    /// A module's re-exports change: a name an unchanged file imports
    /// through it now means another definition, though no node of that
    /// name changed.
    ReexportEdit,
}

impl Change {
    const ALL: [Self; 10] = [
        Self::AddImportTarget,
        Self::BodyEdit,
        Self::RenameSymbol,
        Self::DeleteImportedModule,
        Self::EditHeritage,
        Self::AddCompetitor,
        Self::ControlFile,
        Self::HeaderFlip,
        Self::PragmaFlip,
        Self::ReexportEdit,
    ];
}

/// One file operation of a case's edit.
pub enum Op {
    Write(&'static str, &'static str),
    /// Rewrite a file keeping its modification time: with contents of the
    /// same length, nothing a stat sees moves.
    Replace(&'static str, &'static str),
    Remove(&'static str),
    Rename(&'static str, &'static str),
    /// Create one directory, whose parent exists: a watcher event names it.
    Mkdir(&'static str),
    /// Write a file under a literal name, whose components may hold a `\`
    /// ([`literal::relative`]).
    #[cfg(unix)]
    Literal(&'static str, &'static str),
    /// Remove a file written under a literal name.
    #[cfg(unix)]
    RemoveLiteral(&'static str),
    /// Create a symbolic link at a plain path to a target taken as written.
    #[cfg(unix)]
    Link(&'static str, &'static str),
}

/// How the final tree records a symbolic link: this prefix, then its target.
/// No fixture file starts with a NUL.
const LINK_MARKER: &str = "\0symlink -> ";

/// How the final tree records a directory an edit made and left with no
/// entry: an empty directory is in no other entry's path.
const DIR_MARKER: &str = "\0directory";

impl Op {
    /// The paths a watcher event batch for this operation names.
    fn paths(&self) -> Vec<&'static str> {
        match *self {
            Self::Write(path, _)
            | Self::Replace(path, _)
            | Self::Remove(path)
            | Self::Mkdir(path) => vec![path],
            Self::Rename(from, to) => vec![from, to],
            #[cfg(unix)]
            Self::Literal(path, _) | Self::RemoveLiteral(path) | Self::Link(path, _) => {
                vec![path]
            }
        }
    }
}

type EdgeSpec = (&'static str, &'static str, &'static str);

/// An edge and one string its metadata holds under a key.
type MetadataSpec = (EdgeSpec, &'static str, &'static str);

/// A `before` tree, one edit, and the edges that prove the case is live.
pub struct Case {
    change: Change,
    languages: Vec<Language>,
    before: Vec<(&'static str, &'static str)>,
    edit: Vec<Op>,
    edges_before: Vec<EdgeSpec>,
    edges_after: Vec<EdgeSpec>,
    absent_before: Vec<EdgeSpec>,
    absent_after: Vec<EdgeSpec>,
    metadata_before: Vec<MetadataSpec>,
    metadata_after: Vec<MetadataSpec>,
    absent_metadata_after: Vec<MetadataSpec>,
    languages_after: Vec<(&'static str, &'static str)>,
    names_before: Vec<(&'static str, &'static str)>,
    names_after: Vec<(&'static str, &'static str)>,
    unnamed_before: Vec<(&'static str, &'static str)>,
    unnamed_after: Vec<(&'static str, &'static str)>,
    detected_before: Vec<(&'static str, bool)>,
    detected_after: Vec<(&'static str, bool)>,
    /// Files on disk the `before` index must not hold.
    unindexed_before: Vec<&'static str>,
    /// Files on disk no index of the final tree may hold, fresh or synced.
    unindexed_after: Vec<&'static str>,
    /// Edits after the first, each applied and synced in turn.
    later: Vec<Vec<Op>>,
    /// The synthesis steps the last sync must run again (W9-00 row 27).
    reruns: Vec<&'static str>,
    /// The synthesis steps the last sync must keep the recorded output of.
    keeps: Vec<&'static str>,
    /// Whether the last sync must run the synthesis stage whole.
    whole: bool,
    /// Whether the last sync must run no synthesis step again.
    reruns_nothing: bool,
    /// Whether the last sync must leave the synthesis stage alone: it does
    /// not run.
    untouched: bool,
    /// The paths written under a literal name, `before` or by an edit.
    literal: Vec<&'static str>,
    /// Files written beside the project root, in its parent directory, for
    /// every tree a case builds: what a literal name can lead to.
    beside: Vec<(&'static str, &'static str)>,
}

impl Case {
    /// A case of `change` that exercises `languages`; every one of them must
    /// be the language of an indexed file or node.
    pub fn new(change: Change, languages: &[Language]) -> Self {
        Self {
            change,
            languages: languages.to_vec(),
            before: Vec::new(),
            edit: Vec::new(),
            edges_before: Vec::new(),
            edges_after: Vec::new(),
            absent_before: Vec::new(),
            absent_after: Vec::new(),
            metadata_before: Vec::new(),
            metadata_after: Vec::new(),
            absent_metadata_after: Vec::new(),
            languages_after: Vec::new(),
            names_before: Vec::new(),
            names_after: Vec::new(),
            unnamed_before: Vec::new(),
            unnamed_after: Vec::new(),
            detected_before: Vec::new(),
            detected_after: Vec::new(),
            unindexed_before: Vec::new(),
            unindexed_after: Vec::new(),
            later: Vec::new(),
            reruns: Vec::new(),
            keeps: Vec::new(),
            whole: false,
            reruns_nothing: false,
            untouched: false,
            literal: Vec::new(),
            beside: Vec::new(),
        }
    }

    /// The edit operations being written: the last later edit's, else the
    /// first edit's.
    fn current(&mut self) -> &mut Vec<Op> {
        match self.later.last_mut() {
            Some(step) => step,
            None => &mut self.edit,
        }
    }

    /// Start another edit, applied and synced after the ones before it.
    pub fn then(mut self) -> Self {
        assert!(!self.current().is_empty(), "a step needs an edit");
        self.later.push(Vec::new());
        self
    }

    /// The last sync runs `step` again (W9-00 row 27).
    pub fn reruns(mut self, step: &'static str) -> Self {
        self.reruns.push(step);
        self
    }

    /// The last sync keeps `step`'s recorded output (W9-00 row 27).
    pub fn keeps(mut self, step: &'static str) -> Self {
        self.keeps.push(step);
        self
    }

    /// The last sync runs the synthesis stage whole: no step keeps its
    /// output.
    pub fn whole_stage(mut self) -> Self {
        self.whole = true;
        self
    }

    /// The last sync runs no synthesis step again: the stage does not run,
    /// or keeps every step's output.
    pub fn reruns_nothing(mut self) -> Self {
        self.reruns_nothing = true;
        self
    }

    /// The last sync does not run the synthesis stage: it found nothing the
    /// stage reads moved.
    pub fn leaves_stage(mut self) -> Self {
        self.untouched = true;
        self
    }

    /// This case's `before` tree with a bystander beside it, and one edit
    /// that appends a comment line to the bystander alone: the sync runs the
    /// synthesis stage, and `step`, which reads no YAML file, keeps its
    /// output. The edges, metadata and names of the `before` index hold
    /// throughout (W9-00 row 27).
    pub fn bystander_edit(self, step: &'static str) -> Self {
        self.bystander_edit_in(step, BYSTANDER, BYSTANDER_TEXT, BYSTANDER_EDITED)
    }

    /// [`Self::bystander_edit`] with the bystander `path`, written `text`
    /// before and `edited` after: a file of a language the case's steps
    /// read, as the metric edits append a comment to one (W9-00 row 27).
    pub fn bystander_edit_in(
        mut self,
        step: &'static str,
        path: &'static str,
        text: &'static str,
        edited: &'static str,
    ) -> Self {
        self.change = Change::BodyEdit;
        // The step's own case declares its languages; this one may index
        // only the `before` tree's.
        self.languages.clear();
        self.before.push((path, text));
        self.edit = vec![Op::Write(path, edited)];
        self.later.clear();
        self.edges_after = self.edges_before.clone();
        self.absent_after.clear();
        self.metadata_after = self.metadata_before.clone();
        self.absent_metadata_after.clear();
        self.languages_after.clear();
        self.names_after = self.names_before.clone();
        self.unnamed_after = self.unnamed_before.clone();
        self.detected_after = self.detected_before.clone();
        self.reruns.clear();
        self.keeps = vec![step];
        self.whole = false;
        self.reruns_nothing = false;
        self.untouched = false;
        self
    }

    /// A file of the `before` tree.
    pub fn file(mut self, path: &'static str, contents: &'static str) -> Self {
        self.before.push((path, contents));
        self
    }

    /// Edit: add or rewrite a file.
    pub fn write(mut self, path: &'static str, contents: &'static str) -> Self {
        self.current().push(Op::Write(path, contents));
        self
    }

    /// Edit: delete a file.
    /// Rewrite `path` keeping its modification time (see [`Op::Replace`]).
    pub fn replace(mut self, path: &'static str, contents: &'static str) -> Self {
        self.current().push(Op::Replace(path, contents));
        self
    }

    pub fn remove(mut self, path: &'static str) -> Self {
        self.current().push(Op::Remove(path));
        self
    }

    /// Edit: move a file.
    pub fn rename(mut self, from: &'static str, to: &'static str) -> Self {
        self.current().push(Op::Rename(from, to));
        self
    }

    /// Edit: create the directory `path`, whose parent exists (see
    /// [`Op::Mkdir`]).
    pub fn mkdir(mut self, path: &'static str) -> Self {
        self.current().push(Op::Mkdir(path));
        self
    }

    /// A file of the `before` tree under a literal name (see [`Op::Literal`]).
    #[cfg(unix)]
    pub fn literal_file(mut self, path: &'static str, contents: &'static str) -> Self {
        self.mark_literal(path);
        self.before.push((path, contents));
        self
    }

    /// Edit: add a file under a literal name (see [`Op::Literal`]).
    #[cfg(unix)]
    pub fn write_literal(mut self, path: &'static str, contents: &'static str) -> Self {
        self.mark_literal(path);
        self.current().push(Op::Literal(path, contents));
        self
    }

    /// Edit: delete a file of a literal name.
    #[cfg(unix)]
    pub fn remove_literal(mut self, path: &'static str) -> Self {
        assert!(
            self.is_literal(path),
            "{path} was not written under a literal name"
        );
        self.current().push(Op::RemoveLiteral(path));
        self
    }

    /// Edit: add a symbolic link at `path` to `target`.
    #[cfg(unix)]
    pub fn link(mut self, path: &'static str, target: &'static str) -> Self {
        self.current().push(Op::Link(path, target));
        self
    }

    /// A file every tree of this case holds beside its project root, at
    /// `path` under the root's parent directory.
    pub fn beside(mut self, path: &'static str, contents: &'static str) -> Self {
        self.beside.push((path, contents));
        self
    }

    #[cfg(unix)]
    #[track_caller]
    fn mark_literal(&mut self, path: &'static str) {
        assert!(
            path.contains('\\'),
            "literal path `{path}` holds no backslash; use the plain builders"
        );
        literal::relative(path);
        if !self.is_literal(path) {
            self.literal.push(path);
        }
    }

    /// Whether `path` names a file written under a literal name.
    fn is_literal(&self, path: &str) -> bool {
        self.literal.contains(&path)
    }

    /// Whether this case writes a name the index cannot store: a literal
    /// name, or a link (each such case points its links into a pseudo
    /// filesystem, which the scan must not follow).
    fn writes_unstorable(&self, tree: &BTreeMap<String, String>) -> bool {
        !self.literal.is_empty()
            || tree
                .values()
                .any(|contents| contents.starts_with(LINK_MARKER))
    }

    /// The paths of `tree` the index can store: neither a literal name nor a
    /// link.
    fn storable(&self, tree: &BTreeMap<String, String>) -> BTreeSet<String> {
        tree.iter()
            .filter(|(path, contents)| {
                !self.is_literal(path)
                    && !contents.starts_with(LINK_MARKER)
                    && *contents != DIR_MARKER
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// An edge the `before` index must hold, in the probe selector notation.
    pub fn edge_before(
        mut self,
        source: &'static str,
        kind: &'static str,
        target: &'static str,
    ) -> Self {
        self.edges_before.push((source, kind, target));
        self
    }

    /// An edge a fresh index of the final tree must hold.
    pub fn edge_after(
        mut self,
        source: &'static str,
        kind: &'static str,
        target: &'static str,
    ) -> Self {
        self.edges_after.push((source, kind, target));
        self
    }

    /// An edge the `before` index must NOT hold, between nodes it does hold.
    pub fn no_edge_before(
        mut self,
        source: &'static str,
        kind: &'static str,
        target: &'static str,
    ) -> Self {
        self.absent_before.push((source, kind, target));
        self
    }

    /// An edge a fresh index of the final tree must NOT hold, between nodes it
    /// does hold.
    pub fn no_edge_after(
        mut self,
        source: &'static str,
        kind: &'static str,
        target: &'static str,
    ) -> Self {
        self.absent_after.push((source, kind, target));
        self
    }

    /// An edge the `before` index must hold with `value` under `key` in its
    /// metadata: a synthesized edge, beside a base edge between the same
    /// nodes.
    pub fn edge_metadata_before(
        mut self,
        edge: EdgeSpec,
        key: &'static str,
        value: &'static str,
    ) -> Self {
        self.metadata_before.push((edge, key, value));
        self
    }

    /// No edge between nodes a fresh index of the final tree holds may have
    /// `value` under `key` in its metadata: a synthesized edge gone, though a
    /// base edge between the same nodes stays.
    pub fn no_edge_metadata_after(
        mut self,
        edge: EdgeSpec,
        key: &'static str,
        value: &'static str,
    ) -> Self {
        self.absent_metadata_after.push((edge, key, value));
        self
    }

    /// An edge a fresh index of the final tree must hold with `value` under
    /// `key` in its metadata (a framework edge's `framework`): the
    /// comparison with each sync reads the metadata too.
    pub fn edge_metadata_after(
        mut self,
        edge: EdgeSpec,
        key: &'static str,
        value: &'static str,
    ) -> Self {
        self.metadata_after.push((edge, key, value));
        self
    }

    /// A file of the `before` tree its index must not hold: one the scan
    /// leaves out.
    pub fn unindexed_before(mut self, path: &'static str) -> Self {
        self.unindexed_before.push(path);
        self
    }

    /// A file of the final tree that neither a fresh index nor a synced one
    /// may hold: one the scan leaves out.
    pub fn unindexed_after(mut self, path: &'static str) -> Self {
        self.unindexed_after.push(path);
        self
    }

    /// The language a fresh index of the final tree records for file `path`.
    pub fn file_language_after(mut self, path: &'static str, language: &'static str) -> Self {
        self.languages_after.push((path, language));
        self
    }

    /// A node of `kind` named `name` the `before` index must hold: a change
    /// that renames a node in place (a route's name) shows in no edge.
    pub fn named_before(mut self, kind: &'static str, name: &'static str) -> Self {
        self.names_before.push((kind, name));
        self
    }

    /// A node of `kind` named `name` a fresh index of the final tree must
    /// hold.
    pub fn named_after(mut self, kind: &'static str, name: &'static str) -> Self {
        self.names_after.push((kind, name));
        self
    }

    /// No node of `kind` named `name` may be in the `before` index: a change
    /// that adds a node no edge of the case can show (a route).
    pub fn unnamed_before(mut self, kind: &'static str, name: &'static str) -> Self {
        self.unnamed_before.push((kind, name));
        self
    }

    /// No node of `kind` named `name` may be in a fresh index of the final
    /// tree: a change that removes a node no edge of the case can show.
    pub fn unnamed_after(mut self, kind: &'static str, name: &'static str) -> Self {
        self.unnamed_after.push((kind, name));
        self
    }

    /// Whether the `before` index detected `framework`: a change of the
    /// frameworks a project shows need not show in any edge.
    pub fn detected_before(mut self, framework: &'static str, detected: bool) -> Self {
        self.detected_before.push((framework, detected));
        self
    }

    /// Whether a fresh index of the final tree detects `framework`.
    pub fn detected_after(mut self, framework: &'static str, detected: bool) -> Self {
        self.detected_after.push((framework, detected));
        self
    }

    /// An edge both the `before` index and a fresh index of the final tree
    /// must hold.
    pub fn edge_throughout(
        self,
        source: &'static str,
        kind: &'static str,
        target: &'static str,
    ) -> Self {
        self.edge_before(source, kind, target)
            .edge_after(source, kind, target)
    }

    /// The final tree: `before` with the edit applied.
    #[track_caller]
    fn final_tree(&self) -> BTreeMap<String, String> {
        let mut tree = BTreeMap::new();
        for (path, contents) in &self.before {
            assert!(
                tree.insert(path.to_string(), contents.to_string())
                    .is_none(),
                "`before` lists {path} twice"
            );
        }
        assert!(!self.edit.is_empty(), "a case needs an edit");
        assert!(
            self.later.iter().all(|step| !step.is_empty()),
            "a later step needs an edit"
        );
        for op in self.edit.iter().chain(self.later.iter().flatten()) {
            match *op {
                Op::Write(path, contents) | Op::Replace(path, contents) => {
                    tree.insert(path.to_string(), contents.to_string());
                }
                Op::Remove(path) => {
                    assert!(
                        tree.remove(path).is_some(),
                        "removes {path}, which does not exist"
                    );
                }
                Op::Rename(from, to) => {
                    let contents = tree
                        .remove(from)
                        .unwrap_or_else(|| panic!("renames {from}, which does not exist"));
                    assert!(
                        tree.insert(to.to_string(), contents).is_none(),
                        "renames {from} over the existing {to}"
                    );
                }
                #[cfg(unix)]
                Op::Literal(path, contents) => {
                    tree.insert(path.to_string(), contents.to_string());
                }
                #[cfg(unix)]
                Op::RemoveLiteral(path) => {
                    assert!(
                        tree.remove(path).is_some(),
                        "removes {path}, which does not exist"
                    );
                }
                #[cfg(unix)]
                Op::Link(path, target) => {
                    tree.insert(path.to_string(), format!("{LINK_MARKER}{target}"));
                }
                Op::Mkdir(path) => {
                    assert!(
                        tree.insert(path.to_string(), DIR_MARKER.to_string())
                            .is_none(),
                        "makes the directory {path} over an existing entry"
                    );
                }
            }
        }
        // A directory an edit made is recorded only while it holds nothing:
        // an entry below it records it too.
        let made: Vec<String> = tree
            .iter()
            .filter(|(_, contents)| *contents == DIR_MARKER)
            .map(|(path, _)| path.clone())
            .collect();
        for dir in made {
            let prefix = format!("{dir}/");
            if tree.keys().any(|path| path.starts_with(&prefix)) {
                tree.remove(&dir);
            }
        }
        tree
    }

    fn index_before(&self, label: &str) -> Indexed {
        self.index_tree(label, self.before.iter().copied())
    }

    /// Writes `entries`, each under a literal name where this case wrote it
    /// so and as a link where the final tree records one, beside this case's
    /// [`Self::beside`] files, and runs `codegraph init` on the tree.
    #[track_caller]
    fn index_tree<'a>(
        &self,
        label: &str,
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Indexed {
        let mut project = Project::named(label);
        let parent = project
            .root()
            .parent()
            .expect("a project root has a parent")
            .to_path_buf();
        for &(path, contents) in &self.beside {
            support::write_file(&parent, path, contents, support::base_mtime());
        }
        for (path, contents) in entries {
            if contents == DIR_MARKER {
                let dir = project.root().join(support::checked_relative(path));
                fs::create_dir_all(&dir)
                    .unwrap_or_else(|err| panic!("create {}: {err}", dir.display()));
                continue;
            }
            #[cfg(unix)]
            {
                if let Some(target) = contents.strip_prefix(LINK_MARKER) {
                    literal::link(project.root(), path, target);
                    continue;
                }
                if self.is_literal(path) {
                    literal::write(project.root(), path, contents, support::base_mtime());
                    continue;
                }
            }
            project = project.file(path, contents);
        }
        project.index()
    }

    /// Every edit, in the order they are applied and synced.
    fn steps(&self) -> impl Iterator<Item = &[Op]> {
        std::iter::once(self.edit.as_slice()).chain(self.later.iter().map(Vec::as_slice))
    }

    /// Applies one edit on disk and returns the paths a watcher would report.
    fn apply(project: &mut Indexed, edit: &[Op]) -> Vec<&'static str> {
        let mut changed = Vec::new();
        for op in edit {
            match *op {
                Op::Write(path, contents) => {
                    project.write(path, contents);
                }
                Op::Replace(path, contents) => {
                    let mtime = fs::metadata(project.root().join(path))
                        .and_then(|metadata| metadata.modified())
                        .unwrap_or_else(|err| panic!("stat {path}: {err}"));
                    support::write_file(project.root(), path, contents, mtime);
                }
                Op::Remove(path) => {
                    project.remove(path);
                }
                Op::Rename(from, to) => {
                    project.rename(from, to);
                }
                #[cfg(unix)]
                Op::Literal(path, contents) => {
                    // A later time than any generation a case's plain writes reach.
                    literal::write(project.root(), path, contents, support::edit_mtime(1_000));
                }
                #[cfg(unix)]
                Op::RemoveLiteral(path) => {
                    literal::remove(project.root(), path);
                }
                #[cfg(unix)]
                Op::Link(path, target) => {
                    literal::link(project.root(), path, target);
                }
                Op::Mkdir(path) => {
                    let dir = project.root().join(support::checked_relative(path));
                    fs::create_dir(&dir)
                        .unwrap_or_else(|err| panic!("create {}: {err}", dir.display()));
                }
            }
            for path in op.paths() {
                if !changed.contains(&path) {
                    changed.push(path);
                }
            }
        }
        changed
    }
}

/// Runs one case through both drivers and compares each with a fresh index.
fn run_case(name: &str, case: &Case) {
    run_case_observing(name, case, &[], |_| {});
}

/// What each driver's last sync reported, for a case that checks how the
/// syncs went beside what they left.
pub struct LastSyncs<'a> {
    /// The file rows of the `before` index.
    pub before_files: usize,
    /// What `codegraph sync` printed on stderr.
    pub cli_stderr: &'a str,
    /// What the watcher-path sync returned.
    pub watch: &'a codegraph_watch::SyncOutcome,
}

/// [`run_case`], with `cli_env` set for every `codegraph sync` the CLI
/// driver runs, and `observe` handed the drivers' last syncs once both match
/// a fresh index.
fn run_case_observing(
    name: &str,
    case: &Case,
    cli_env: &[(&str, &str)],
    observe: impl FnOnce(&LastSyncs<'_>),
) {
    let final_tree = case.final_tree();

    let mut cli = case.index_before("cli");
    let before_tree = case
        .before
        .iter()
        .map(|&(path, contents)| (path.to_string(), contents.to_string()))
        .collect::<BTreeMap<_, _>>();
    if case.writes_unstorable(&before_tree) {
        expect_stored_files(name, "before", cli.graph(), &case.storable(&before_tree));
    }
    expect_unindexed(name, "before", cli.graph(), &case.unindexed_before);
    expect_edges(name, "before", cli.graph(), &case.edges_before);
    expect_no_edges(name, "before", cli.graph(), &case.absent_before);
    expect_edge_metadata(name, "before", cli.graph(), &case.metadata_before);
    expect_names(name, "before", cli.graph(), &case.names_before);
    expect_no_names(name, "before", cli.graph(), &case.unnamed_before);
    expect_detected(name, "before", &cli.db(), &case.detected_before);
    let mut languages = indexed_languages(cli.graph());
    let before_files = cli.graph().files.len();
    let mut cli_stage = None;
    let mut cli_stderr = String::new();
    for edit in case.steps() {
        Case::apply(&mut cli, edit);
        let (stage, stderr) = cli_sync_with(&mut cli, cli_env);
        cli_stage = Some(stage);
        cli_stderr = stderr;
    }

    let mut watch = case.index_before("watch");
    let mut watch_stage = None;
    let mut watch_outcome = None;
    for edit in case.steps() {
        let changed = Case::apply(&mut watch, edit);
        let (stage, outcome) = watcher_sync_outcome(&watch, &changed);
        watch_stage = Some(stage);
        watch_outcome = Some(outcome);
    }
    watch.reload();

    let fresh = case.index_tree(
        "fresh",
        final_tree
            .iter()
            .map(|(path, contents)| (path.as_str(), contents.as_str())),
    );
    // A name the index cannot store, or a link into a pseudo filesystem, is
    // in no index: each lists exactly the other files of its tree. Checked
    // before anything prints a graph, so a failure shows paths alone.
    if case.writes_unstorable(&final_tree) {
        let storable = case.storable(&final_tree);
        for (label, project) in [("fresh", &fresh), ("cli", &cli), ("watch", &watch)] {
            expect_stored_files(name, label, project.graph(), &storable);
        }
    }
    for (label, project) in [("fresh", &fresh), ("cli", &cli), ("watch", &watch)] {
        expect_unindexed(name, label, project.graph(), &case.unindexed_after);
    }
    expect_edges(name, "fresh", fresh.graph(), &case.edges_after);
    expect_no_edges(name, "fresh", fresh.graph(), &case.absent_after);
    expect_edge_metadata(name, "fresh", fresh.graph(), &case.metadata_after);
    expect_no_edge_metadata(name, "fresh", fresh.graph(), &case.absent_metadata_after);
    expect_names(name, "fresh", fresh.graph(), &case.names_after);
    expect_no_names(name, "fresh", fresh.graph(), &case.unnamed_after);
    expect_detected(name, "fresh", &fresh.db(), &case.detected_after);
    for &(path, language) in &case.languages_after {
        let recorded = fresh
            .graph()
            .files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.language.as_str());
        assert_eq!(
            recorded,
            Some(language),
            "[{name}] the fresh index records {path} as {recorded:?}"
        );
    }
    languages.extend(indexed_languages(fresh.graph()));
    for language in &case.languages {
        assert!(
            languages.contains(language.as_str()),
            "[{name}] declares {language}, but neither the before nor the fresh index has a \
             {language} file or node; indexed: {languages:?}"
        );
    }
    for project in [&cli, &watch] {
        assert_tree(name, project.root(), &final_tree);
    }
    for (driver, stage) in [("cli", &cli_stage), ("watch", &watch_stage)] {
        expect_stage(name, driver, case, stage.as_ref().expect("a case syncs"));
    }

    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    let mut divergent = Vec::new();
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        let actual = canonicalize_db(&project.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            divergent.push(format!(
                "=== {driver} driver: {} canonical difference(s) from a fresh index\n{}{diff}",
                diff.entries().len(),
                readable_difference(fresh.graph(), project.graph()),
            ));
        }
    }
    // The module-surface rows and their version marker (W4a-F3) are no
    // canonical surface, but the next sync reads them: a sync leaves them as a
    // fresh index writes them.
    let surface_rows = support::project_metadata_with_prefix(&fresh.db(), "js_module_surface");
    // So is the C/C++ dependents marker (W4-CPP-04): every sync that
    // succeeded leaves it as a fresh index writes it, and the namespace rows
    // (W4-CPP-07) with it.
    let cpp_marker = support::project_metadata_with_prefix(&fresh.db(), "cpp_type_surface");
    let namespace_rows =
        support::project_metadata_with_prefix(&fresh.db(), "cpp_namespace_surface");
    // The Java head rows and their marker (W4-JVM-01), one prefix for both.
    let head_rows = support::project_metadata_with_prefix(&fresh.db(), "java_type_heads");
    // And the Kotlin surface rows and their marker (W4-JVM-03).
    let kotlin_rows = support::project_metadata_with_prefix(&fresh.db(), "kotlin_surface");
    // And the Scala surface rows and their marker (W4-SC-01).
    let scala_rows = support::project_metadata_with_prefix(&fresh.db(), "scala_surface");
    // And the C# surface rows and their marker (W4-CS-01).
    let csharp_rows = support::project_metadata_with_prefix(&fresh.db(), "csharp_surface");
    // And the member surface rows and their marker (W4-CS-03).
    let member_rows = support::project_metadata_with_prefix(&fresh.db(), "member_surface");
    // And the Ruby head rows and their marker (W4-RB-01).
    let ruby_rows = support::project_metadata_with_prefix(&fresh.db(), "ruby_heads");
    // And the CFML component rows and their marker (W4-CF-01).
    let cfml_rows = support::project_metadata_with_prefix(&fresh.db(), "cfml_heads");
    // And the Solidity head rows and their marker (W4-SOL-01).
    let solidity_rows = support::project_metadata_with_prefix(&fresh.db(), "solidity_heads");
    // And the Swift head rows and their marker (W4-SW-01).
    let swift_rows = support::project_metadata_with_prefix(&fresh.db(), "swift_heads");
    // And the Objective-C head rows and their marker (W4-SW-04).
    let objc_rows = support::project_metadata_with_prefix(&fresh.db(), "objc_heads");
    // And the Go head rows and their marker (W4-GO-01).
    let go_rows = support::project_metadata_with_prefix(&fresh.db(), "go_heads");
    // And the PHP head rows and their marker (W4-PHP-01).
    let php_rows = support::project_metadata_with_prefix(&fresh.db(), "php_heads");
    let lua_rows = support::project_metadata_with_prefix(&fresh.db(), "lua_module");
    let dart_rows = support::project_metadata_with_prefix(&fresh.db(), "dart_heads");
    // And the Dart library rows (W4-DART-02).
    let dart_library_rows = support::project_metadata_with_prefix(&fresh.db(), "dart_library");
    // And the Shopify theme row and its marker (W4-LIQ-01).
    let shopify_rows = support::project_metadata_with_prefix(&fresh.db(), "shopify_themes");
    // And the class-head rows (W5-07), the control-input rows, the
    // detected frameworks and the Dart pubspec rows (W5-06), and what the
    // synthesis stage read beside the index (W7-17b). An input
    // outside the project is keyed by
    // the absolute path its reader used, which differs between the trees, so
    // only project paths are compared.
    for prefix in [
        "class_heads",
        "control_inputs",
        "frameworks_",
        "dart_pubspec",
        "synthesis_unindexed_inputs",
        // What each synthesis step read and emitted (W9-00 row 27): a step a
        // sync kept must hold what a fresh index records for it, so this
        // compares, under both drivers, every footprint row and every
        // `synthesis_pass:{pass}:edges` output row byte for byte: the
        // output's text, not only the length and hash its footprint row
        // names, so a writer that writes another output under a matching
        // hash still differs from the fresh index here.
        "synthesis_pass",
        // The Play routes marker (W7-19c).
        "play_routes",
        // The Laravel and Drupal lane markers (W7-19d).
        "laravel_routes",
        "drupal_refs",
        // The Vapor lane marker (W7-19g).
        "vapor_routes",
        // The Rust crate roots marker (W7-19h).
        "rust_crate_roots",
        // The Rust module rows and marker (upstream #3014).
        "rust_module",
        // The bridge-facts rows and the bridge lane marker (W7-21).
        "rn_bridge",
        // The binding-facts rows lane B compares (W7-31, OD-B72).
        "binding_facts",
        // The Lua loader settings the index records (W9-02).
        "lua_loaders",
    ] {
        let fresh_rows = comparable_rows(&fresh.db(), prefix);
        for (driver, project) in [("cli", &cli), ("watch", &watch)] {
            let rows = comparable_rows(&project.db(), prefix);
            if rows != fresh_rows {
                divergent.push(format!(
                    "=== {driver} driver: the {prefix} rows differ from a fresh index\n\
                     synced: {rows:#?}\nfresh: {fresh_rows:#?}"
                ));
            }
        }
    }
    // The fresh index writes each synthesis step's output row beside its
    // footprint row (W9-00 row 27's fix round), so the comparison above
    // covers every output.
    let fresh_records = support::project_metadata_with_prefix(&fresh.db(), "synthesis_pass:");
    for (key, _) in &fresh_records {
        let edges = format!("{key}:edges");
        if !key.ends_with(":edges") && !fresh_records.iter().any(|(other, _)| *other == edges) {
            divergent.push(format!("=== the fresh index has no {edges} row"));
        }
    }
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        let rows = support::project_metadata_with_prefix(&project.db(), "js_module_surface");
        if rows != surface_rows {
            divergent.push(format!(
                "=== {driver} driver: module-surface rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {surface_rows:#?}"
            ));
        }
        let marker = support::project_metadata_with_prefix(&project.db(), "cpp_type_surface");
        if marker != cpp_marker {
            divergent.push(format!(
                "=== {driver} driver: the C/C++ dependents marker differs from a fresh index\n\
                 synced: {marker:#?}\nfresh: {cpp_marker:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "cpp_namespace_surface");
        if rows != namespace_rows {
            divergent.push(format!(
                "=== {driver} driver: the C/C++ namespace rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {namespace_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "java_type_heads");
        if rows != head_rows {
            divergent.push(format!(
                "=== {driver} driver: the Java head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {head_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "kotlin_surface");
        if rows != kotlin_rows {
            divergent.push(format!(
                "=== {driver} driver: the Kotlin surface rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {kotlin_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "scala_surface");
        if rows != scala_rows {
            divergent.push(format!(
                "=== {driver} driver: the Scala surface rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {scala_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "csharp_surface");
        if rows != csharp_rows {
            divergent.push(format!(
                "=== {driver} driver: the C# surface rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {csharp_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "member_surface");
        if rows != member_rows {
            divergent.push(format!(
                "=== {driver} driver: the member surface rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {member_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "ruby_heads");
        if rows != ruby_rows {
            divergent.push(format!(
                "=== {driver} driver: the Ruby head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {ruby_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "cfml_heads");
        if rows != cfml_rows {
            divergent.push(format!(
                "=== {driver} driver: the CFML component rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {cfml_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "solidity_heads");
        if rows != solidity_rows {
            divergent.push(format!(
                "=== {driver} driver: the Solidity head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {solidity_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "swift_heads");
        if rows != swift_rows {
            divergent.push(format!(
                "=== {driver} driver: the Swift head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {swift_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "objc_heads");
        if rows != objc_rows {
            divergent.push(format!(
                "=== {driver} driver: the Objective-C head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {objc_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "go_heads");
        if rows != go_rows {
            divergent.push(format!(
                "=== {driver} driver: the Go head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {go_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "php_heads");
        if rows != php_rows {
            divergent.push(format!(
                "=== {driver} driver: the PHP head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {php_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "lua_module");
        if rows != lua_rows {
            divergent.push(format!(
                "=== {driver} driver: the Lua module rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {lua_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "dart_heads");
        if rows != dart_rows {
            divergent.push(format!(
                "=== {driver} driver: the Dart head rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {dart_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "dart_library");
        if rows != dart_library_rows {
            divergent.push(format!(
                "=== {driver} driver: the Dart library rows differ from a fresh index\n\
                 synced: {rows:#?}\nfresh: {dart_library_rows:#?}"
            ));
        }
        let rows = support::project_metadata_with_prefix(&project.db(), "shopify_themes");
        if rows != shopify_rows {
            divergent.push(format!(
                "=== {driver} driver: the Shopify theme row differs from a fresh index\n\
                 synced: {rows:#?}\nfresh: {shopify_rows:#?}"
            ));
        }
    }
    assert!(
        divergent.is_empty(),
        "[{name}] incremental sync after a {:?} edit diverges from a fresh index\n\
         edit: {}\n{}\n=== fresh index\n{}",
        case.change,
        case.steps()
            .map(describe_edit)
            .collect::<Vec<_>>()
            .join("; then "),
        divergent.join("\n"),
        fresh.graph().report(),
    );
    observe(&LastSyncs {
        before_files,
        cli_stderr: &cli_stderr,
        watch: watch_outcome.as_ref().expect("a case syncs"),
    });
}

/// The `prefix` rows of `db`, a control-input row's keys outside the project
/// (absolute paths) dropped.
fn comparable_rows(db: &Path, prefix: &str) -> Vec<(String, String)> {
    support::project_metadata_with_prefix(db, prefix)
        .into_iter()
        .map(|(key, value)| {
            if !key.starts_with("control_inputs:") {
                return (key, value);
            }
            let Ok(serde_json::Value::Object(map)) = serde_json::from_str(&value) else {
                return (key, value);
            };
            let kept: serde_json::Map<String, serde_json::Value> = map
                .into_iter()
                .filter(|(input, _)| {
                    !std::path::Path::new(input.trim_start_matches("dir:")).is_absolute()
                })
                .collect();
            (key, serde_json::Value::Object(kept).to_string())
        })
        .collect()
}

/// The watcher-path driver: what the real watcher runs for one event batch,
/// and what its synthesis stage did.
fn watcher_sync(project: &Indexed, changed: &[&str]) -> StageRun {
    watcher_sync_outcome(project, changed).0
}

/// [`watcher_sync`], and what the sync returned.
fn watcher_sync_outcome(
    project: &Indexed,
    changed: &[&str],
) -> (StageRun, codegraph_watch::SyncOutcome) {
    let root = project.root();
    let paths = support::index_paths(root);
    let controls = [
        paths.config_toml(),
        paths.extension_config(),
        paths.project().join(".gitignore"),
        paths
            .project()
            .join(codegraph_extract::engine::REPOSITORY_EXCLUDE),
    ]
    .map(|path| relative_slash(paths.project(), &path));
    let outcome = if changed
        .iter()
        .any(|path| controls.iter().any(|control| control == path))
    {
        codegraph_watch::sync_project_once(root)
    } else {
        codegraph_watch::sync_changed_paths(
            root,
            paths.current_db(),
            changed.iter().map(|path| event_path(root, path)),
        )
    };
    let outcome =
        outcome.unwrap_or_else(|err| panic!("watcher-path sync of {}: {err:#}", root.display()));
    (
        StageRun::of_stats(outcome.synthesis.as_deref().copied(), &project.db()),
        outcome,
    )
}

/// The absolute path a watcher event names for a case's changed `path`. A
/// `\` reaches here only from a literal operation, whose builder checked it.
fn event_path(root: &Path, path: &str) -> PathBuf {
    #[cfg(unix)]
    if path.contains('\\') {
        return root.join(literal::relative(path));
    }
    root.join(support::checked_relative(path))
}

/// None of `paths` may be a file row of `graph`.
#[track_caller]
fn expect_unindexed(name: &str, label: &str, graph: &Graph, paths: &[&'static str]) {
    let held = paths
        .iter()
        .filter(|path| graph.files.iter().any(|file| file.path == **path))
        .collect::<Vec<_>>();
    assert!(
        held.is_empty(),
        "[{name}] the {label} index holds {held:?}, which the scan leaves out"
    );
}

/// The paths of `graph`'s file rows must be exactly `expected`.
#[track_caller]
fn expect_stored_files(name: &str, label: &str, graph: &Graph, expected: &BTreeSet<String>) {
    let files = graph
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect::<BTreeSet<_>>();
    assert!(
        files == *expected,
        "[{name}] the {label} index's files are not exactly the names of its tree the index \
         can store\nindexed: {files:?}\nexpected: {expected:?}"
    );
}

/// The bystander a [`Case::bystander_edit`] edits: a YAML file, which has no
/// extractor and only a file node, and no synthesis step scans.
const BYSTANDER: &str = "zz-bystander.yaml";
const BYSTANDER_TEXT: &str = "bystander: 1\n";
const BYSTANDER_EDITED: &str = "bystander: 1\n# touched\n";

/// What one sync's synthesis stage did (W9-00 row 27): `None` when it did not
/// run, else the steps it ran again and the steps it kept the recorded
/// output of.
#[derive(Debug, Default)]
struct StageRun {
    ran: Option<(BTreeSet<String>, BTreeSet<String>)>,
}

impl StageRun {
    /// From the in-process sync's stage statistics: the steps that ran are
    /// its bitmap's, the kept ones the other steps the index's stage record
    /// lists as run.
    fn of_stats(stats: Option<codegraph_resolve::synthesis::StageStats>, db: &Path) -> Self {
        let Some(stats) = stats else {
            return Self::default();
        };
        let rerun: BTreeSet<String> = codegraph_resolve::synthesis::step_names()
            .enumerate()
            .filter(|(at, _)| stats.rerun & (1 << at) != 0)
            .map(|(_, name)| name.to_string())
            .collect();
        let listed = support::project_metadata_with_prefix(db, "synthesis_passes")
            .into_iter()
            .next()
            .map(|(_, value)| value)
            .and_then(|value| serde_json::from_str::<serde_json::Value>(&value).ok())
            .and_then(|record| record["passes"].as_array().cloned())
            .unwrap_or_default();
        let kept: BTreeSet<String> = listed
            .iter()
            .filter_map(|name| name.as_str())
            .filter(|name| !rerun.contains(*name))
            .map(str::to_string)
            .collect();
        assert_eq!(kept.len(), stats.reused, "{stats:?} {listed:?}");
        Self {
            ran: Some((rerun, kept)),
        }
    }

    /// From `codegraph sync`'s phase-timing lines.
    fn of_phase_lines(stderr: &str) -> Self {
        let mut ran = false;
        let mut rerun = BTreeSet::new();
        let mut kept = BTreeSet::new();
        for line in stderr.lines() {
            let mut fields = line.split('\t');
            if fields.next() != Some("codegraph-phase") || fields.next() != Some("sync") {
                continue;
            }
            let Some(part) = fields
                .next()
                .and_then(|phase| phase.strip_prefix("synthesis."))
            else {
                continue;
            };
            ran = true;
            if let Some(step) = part.strip_suffix(".reused") {
                kept.insert(step.to_string());
            } else if !matches!(part, "read" | "decide" | "merge" | "replace" | "inputs") {
                rerun.insert(part.to_string());
            }
        }
        Self {
            ran: ran.then_some((rerun, kept)),
        }
    }
}

/// The CLI driver: `codegraph sync` with its phase-timing lines and `env`
/// set, what its synthesis stage did, and what it printed on stderr.
fn cli_sync_with(project: &mut Indexed, env: &[(&str, &str)]) -> (StageRun, String) {
    let root = project.root().to_path_buf();
    let output = std::process::Command::new(support::bin())
        .arg("sync")
        .arg(&root)
        .current_dir(&root)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .env("CODEGRAPH_PHASE_TIMINGS", "1")
        .envs(env.iter().copied())
        .output()
        .unwrap_or_else(|err| panic!("spawn {}: {err}", support::bin().display()));
    assert!(
        output.status.success(),
        "`codegraph sync` exited with {}\n--- stdout\n{}--- stderr\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    project.reload();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (StageRun::of_phase_lines(&stderr), stderr)
}

/// The case's expectations of the last sync's synthesis stage.
fn expect_stage(name: &str, driver: &str, case: &Case, stage: &StageRun) {
    if case.untouched {
        assert!(
            stage.ran.is_none(),
            "[{name}] the {driver} driver's last sync ran the synthesis stage: {:?}",
            stage.ran
        );
        return;
    }
    if case.reruns_nothing
        && let Some((rerun, kept)) = &stage.ran
    {
        assert!(
            rerun.is_empty(),
            "[{name}] the {driver} driver's last sync ran {rerun:?} again (kept {kept:?}); it \
             must run no step again"
        );
    }
    if case.reruns.is_empty() && case.keeps.is_empty() && !case.whole {
        return;
    }
    let Some((rerun, kept)) = &stage.ran else {
        panic!("[{name}] the {driver} driver's last sync did not run the synthesis stage");
    };
    for step in &case.reruns {
        assert!(
            rerun.contains(*step),
            "[{name}] the {driver} driver's last sync kept {step}; ran {rerun:?}, kept {kept:?}"
        );
    }
    for step in &case.keeps {
        assert!(
            kept.contains(*step),
            "[{name}] the {driver} driver's last sync ran {step} again; ran {rerun:?}, kept {kept:?}"
        );
    }
    if case.whole {
        assert!(
            kept.is_empty(),
            "[{name}] the {driver} driver's last sync kept {kept:?}; it must run the stage whole"
        );
    }
}

fn relative_slash(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or_else(|_| panic!("{} is outside {}", path.display(), root.display()))
        .to_string_lossy()
        .replace('\\', "/")
}

#[track_caller]
fn expect_edges(name: &str, label: &str, graph: &Graph, edges: &[EdgeSpec]) {
    for &(source, kind, target) in edges {
        assert!(
            !graph.edges_matching(source, kind, target).is_empty(),
            "[{name}] the {label} index lacks {source} -[{kind}]-> {target}, which this case \
             exists to exercise\n{}",
            graph.report()
        );
    }
}

#[track_caller]
fn expect_detected(name: &str, label: &str, db: &Path, specs: &[(&str, bool)]) {
    let rows = support::project_metadata_with_prefix(db, "frameworks_detected");
    let detected: Vec<String> = rows
        .first()
        .and_then(|(_, value)| serde_json::from_str(value).ok())
        .unwrap_or_default();
    for &(framework, want) in specs {
        assert_eq!(
            detected.iter().any(|known| known == framework),
            want,
            "[{name}] the {label} index detects {detected:?}, which this case exists to \
             exercise with {framework} {}",
            if want { "detected" } else { "not detected" }
        );
    }
}

fn expect_names(name: &str, label: &str, graph: &Graph, names: &[(&str, &str)]) {
    for &(kind, node_name) in names {
        assert!(
            !graph.nodes_named(kind, node_name).is_empty(),
            "[{name}] the {label} index has no {kind} named `{node_name}`, which this case \
             exists to exercise\n{}",
            graph.report()
        );
    }
}

#[track_caller]
fn expect_no_names(name: &str, label: &str, graph: &Graph, names: &[(&str, &str)]) {
    for &(kind, node_name) in names {
        assert!(
            graph.nodes_named(kind, node_name).is_empty(),
            "[{name}] the {label} index has a {kind} named `{node_name}`, which this case \
             exists to rule out\n{}",
            graph.report()
        );
    }
}

#[track_caller]
fn expect_edge_metadata(name: &str, label: &str, graph: &Graph, specs: &[MetadataSpec]) {
    for &((source, kind, target), key, value) in specs {
        assert!(
            graph
                .edges_matching(source, kind, target)
                .iter()
                .any(
                    |edge| edge.metadata.get(key).and_then(serde_json::Value::as_str)
                        == Some(value)
                ),
            "[{name}] the {label} index has no {source} -[{kind}]-> {target} with `{key}: \
             {value:?}` in its metadata, which this case exists to exercise\n{}",
            graph.report()
        );
    }
}

#[track_caller]
fn expect_no_edge_metadata(name: &str, label: &str, graph: &Graph, specs: &[MetadataSpec]) {
    for &((source, kind, target), key, value) in specs {
        for selector in [source, target] {
            assert!(
                !graph.nodes_matching(selector).is_empty(),
                "[{name}] the {label} index has no `{selector}`, so the absence of \
                 {source} -[{kind}]-> {target} with `{key}: {value:?}` would hold vacuously\n{}",
                graph.report()
            );
        }
        assert!(
            !graph
                .edges_matching(source, kind, target)
                .iter()
                .any(
                    |edge| edge.metadata.get(key).and_then(serde_json::Value::as_str)
                        == Some(value)
                ),
            "[{name}] the {label} index holds {source} -[{kind}]-> {target} with `{key}: \
             {value:?}` in its metadata, which this case exists to rule out\n{}",
            graph.report()
        );
    }
}

#[track_caller]
fn expect_no_edges(name: &str, label: &str, graph: &Graph, edges: &[EdgeSpec]) {
    for &(source, kind, target) in edges {
        for selector in [source, target] {
            assert!(
                !graph.nodes_matching(selector).is_empty(),
                "[{name}] the {label} index has no `{selector}`, so the absence of \
                 {source} -[{kind}]-> {target} would hold vacuously\n{}",
                graph.report()
            );
        }
        assert!(
            graph.edges_matching(source, kind, target).is_empty(),
            "[{name}] the {label} index holds {source} -[{kind}]-> {target}, which this case \
             exists to rule out\n{}",
            graph.report()
        );
    }
}

/// The languages of a graph's files and nodes. Both count: a `.h` file keeps
/// the `c` file language while its nodes may be `cpp`.
fn indexed_languages(graph: &Graph) -> BTreeSet<String> {
    graph
        .files
        .iter()
        .map(|file| file.language.clone())
        .chain(graph.nodes.iter().map(|node| node.language.clone()))
        .collect()
}

/// The project tree on disk, the index's own files aside, must be exactly the
/// tree the oracle indexed.
#[track_caller]
fn assert_tree(name: &str, root: &Path, expected: &BTreeMap<String, String>) {
    let paths = support::index_paths(root);
    let index_root = relative_slash(paths.project(), paths.current_root());
    let controls = [paths.config_toml(), paths.extension_config()]
        .map(|path| relative_slash(paths.project(), &path));
    let mut actual = BTreeMap::new();
    let mut pending = vec![paths.project().to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read a project directory") {
            let path: PathBuf = entry.expect("read a directory entry").path();
            let relative = tree_key(paths.project(), &path);
            let in_index =
                relative == index_root || relative.starts_with(&format!("{index_root}/"));
            let link = fs::symlink_metadata(&path)
                .expect("stat a project entry")
                .file_type()
                .is_symlink();
            if link {
                // A case's link points outside the project: it is recorded,
                // never followed.
                let target = fs::read_link(&path).expect("read a project link");
                actual.insert(relative, format!("{LINK_MARKER}{}", target.display()));
            } else if path.is_dir() {
                if !in_index || relative == index_root {
                    pending.push(path);
                }
            } else if !in_index || controls.contains(&relative) {
                let contents = fs::read_to_string(&path).expect("read a project file");
                actual.insert(relative, contents);
            }
        }
    }
    // A directory an edit made is on disk; it holds no file to compare.
    let mut files = expected.clone();
    files.retain(|path, contents| {
        if contents != DIR_MARKER {
            return true;
        }
        assert!(
            paths
                .project()
                .join(support::checked_relative(path))
                .is_dir(),
            "[{name}] the directory {path} an edit made is not under {}",
            root.display()
        );
        false
    });
    assert!(
        actual == files,
        "[{name}] the tree under {} is not the tree the fresh index was built from\n\
         on disk: {:?}\nexpected: {:?}",
        root.display(),
        actual.keys().collect::<Vec<_>>(),
        files.keys().collect::<Vec<_>>()
    );
}

/// The final-tree key of `path` under `root`: its names joined by `/`. On
/// Unix a `\` is a byte of a name and is kept as written (a literal name).
fn tree_key(root: &Path, path: &Path) -> String {
    if cfg!(unix) {
        path.strip_prefix(root)
            .unwrap_or_else(|_| panic!("{} is outside {}", path.display(), root.display()))
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    } else {
        relative_slash(root, path)
    }
}

/// The rows each graph holds that the other lacks, in selector notation.
fn readable_difference(fresh: &Graph, synced: &Graph) -> String {
    fn rows(graph: &Graph) -> Vec<String> {
        let mut rows = graph
            .nodes
            .iter()
            .map(|node| format!("node  {}", graph.describe(&node.id)))
            .chain(
                graph
                    .edges
                    .iter()
                    .map(|edge| format!("edge  {}", graph.describe_edge(edge))),
            )
            .chain(
                graph
                    .unresolved
                    .iter()
                    .map(|reference| format!("ref   {}", graph.describe_ref(reference))),
            )
            .chain(
                graph
                    .files
                    .iter()
                    .map(|file| format!("file  {} ({})", file.path, file.language)),
            )
            .collect::<Vec<_>>();
        rows.sort();
        rows
    }
    let fresh_rows = rows(fresh);
    let synced_rows = rows(synced);
    let mut text = String::new();
    for (title, from, other) in [
        ("only in the fresh index", &fresh_rows, &synced_rows),
        ("only in the synced index", &synced_rows, &fresh_rows),
    ] {
        let mut remaining = other.clone();
        let mut only = Vec::new();
        for row in from {
            match remaining.iter().position(|candidate| candidate == row) {
                Some(index) => {
                    remaining.remove(index);
                }
                None => only.push(row.as_str()),
            }
        }
        text.push_str(&format!("{title} ({}):\n", only.len()));
        for row in only {
            text.push_str(&format!("    {row}\n"));
        }
    }
    text
}

fn describe_edit(edit: &[Op]) -> String {
    edit.iter()
        .map(|op| match *op {
            Op::Write(path, _) => format!("write {path}"),
            Op::Replace(path, _) => format!("replace {path}, its mtime kept"),
            Op::Remove(path) => format!("remove {path}"),
            Op::Rename(from, to) => format!("rename {from} -> {to}"),
            Op::Mkdir(path) => format!("make the directory {path}"),
            #[cfg(unix)]
            Op::Literal(path, _) => format!("write the literal name {path:?}"),
            #[cfg(unix)]
            Op::RemoveLiteral(path) => format!("remove the literal name {path:?}"),
            #[cfg(unix)]
            Op::Link(path, target) => format!("link {path} -> {target}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every language a file can be extracted in: a tree-sitter spec or an
/// embedded extractor. YAML, Twig, Properties and the three Godot formats have
/// no extractor (they get a file node; the Godot resolver reads the latter), so
/// the gate does not require them; a GDScript case still indexes a Godot
/// project and scene.
fn extracted_languages() -> Vec<Language> {
    Language::ALL
        .into_iter()
        .filter(|&language| {
            codegraph_extract::lang::spec_for_language(language).is_some()
                || codegraph_extract::embedded::extract_embedded("coverage-probe", "", language)
                    .is_some()
        })
        .collect()
}

macro_rules! gap {
    () => {
        None
    };
    ($gap:literal) => {
        Some($gap)
    };
}

/// Registers each case function of [`cases`] as one test, `#[ignore]`d with
/// its known-gap reason where one is given, and lists them all for the
/// coverage gates.
macro_rules! matrix {
    ($($(#[ignore = $gap:literal])? $name:ident,)*) => {
        $(
            #[test]
            $(#[ignore = $gap])?
            fn $name() {
                run_case(stringify!($name), &cases::$name());
            }
        )*

        fn registered() -> Vec<(&'static str, Option<&'static str>, Case)> {
            // Each case is built as the list is collected: a literal of all
            // of them builds every case in one stack frame, which a debug
            // test thread's stack no longer holds.
            let cases: &[(&'static str, Option<&'static str>, fn() -> Case)] =
                &[$((stringify!($name), gap!($($gap)?), cases::$name as fn() -> Case),)*];
            cases.iter().map(|(name, gap, case)| (*name, *gap, case())).collect()
        }
    };
}

// Every `#[ignore]` below fails when run.
matrix! {
    typescript_named_import_of_an_added_file,
    typescript_default_import_of_an_added_file,
    typescript_aliased_named_import_of_an_added_file,
    typescript_aliased_named_import_gains_its_export,
    tsx_aliased_component_import_gains_its_export,
    typescript_aliased_named_import_leaves_a_namesake_when_its_module_gains_the_export,
    typescript_aliased_named_import_leaves_an_in_module_namesake_when_its_module_gains_the_export,
    typescript_aliased_named_import_loses_its_export,
    tsx_component_import_of_an_added_file,
    python_from_import_of_an_added_module,
    php_include_of_an_added_file,
    dart_import_of_an_added_library,
    csharp_using_of_an_added_namespace,
    java_import_of_an_added_class,
    lua_require_of_an_added_module,
    lua_loader_target_appears,
    lua_module_root_target_appears_and_takes_over,
    lua_file_literal_target_appears,
    typescript_out_of_repo_call_ignores_an_added_namesake,
    typescript_manual_mock_appears,
    typescript_manual_mock_deleted,
    typescript_manual_mock_deleted_then_restored,
    typescript_real_module_arrives_after_its_manual_mock,
    typescript_production_edit_beside_a_manual_mock,
    vue_manual_mock_components_appear,
    vue_manual_mock_components_deleted,
    typescript_emitter_manual_mock_appears,
    typescript_emitter_manual_mock_deleted,
    svelte_lib_alias_call_reaches_an_added_module,
    vue_bare_call_ignores_an_added_interface_property,
    javascript_unexported_namesake_appears,
    svelte_instance_script_namesake_appears,
    javascript_parameter_shadows_an_added_function,
    typescript_destructured_composable_call_reaches_an_added_module,
    typescript_module_destructuring_call_body_edit,
    vue_own_function_shadows_a_nuxt_auto_import,
    typescript_value_reference_survives_an_added_namesake,
    javascript_global_namespace_member_appears,
    javascript_global_namespace_member_renamed,
    javascript_object_literal_this_call_body_edit,
    tsx_tag_becomes_a_parameter_body_edit,
    tsx_route_element_body_edit,
    tsx_wrapper_value_body_edit,
    non_ascii_constant_value_edited,
    tsx_framework_edge_keeps_its_resolvers_name,
    typescript_interface_moves_into_a_declare_module_body,
    vue_options_api_this_call_body_edit,
    vue_template_call_reaches_an_added_composable,
    vue_self_closing_script_gains_body,
    svelte_self_closing_script_removed,
    vue_script_lang_ts_to_tsx,
    javascript_fetch_body_call_ignores_an_added_method,
    python_bare_call_ignores_an_added_method,
    python_outside_import_ignores_an_added_function,
    python_call_becomes_a_local_binding_body_edit,
    python_star_reexport_of_an_added_module,
    python_package_gains_a_star_reexport,
    python_package_drops_a_star_reexport,
    python_reexporting_package_is_deleted,
    python_named_reexport_moves_to_another_module,
    python_module_member_reexport_appears,
    python_dotted_module_class_of_an_added_module,
    python_self_call_ignores_an_added_import_target,
    python_fixture_returns_another_class,
    python_conftest_plugs_a_fixture_module,
    python_plugged_fixture_returns_another_class,
    python_aliased_plugged_fixture_returns_another_class,
    python_closer_conftest_overrides_a_fixture,
    python_django_manager_result_body_edit,
    python_module_global_retyped_in_its_module,
    python_module_global_gains_an_external_write,
    python_module_global_loses_an_unknown_write,
    python_module_global_writer_is_deleted,
    python_module_global_class_gains_method,
    python_module_global_rebound_to_other_class,
    python_module_global_base_changes,
    python_module_global_base_changes_away,
    python_module_global_alias_base_changes,
    python_module_global_base_of_its_class_changes,
    python_module_global_class_gains_a_shadowing_attribute,
    python_module_global_alias_class_gains_a_shadowing_attribute,
    python_module_global_gains_an_external_instance_write,
    python_module_global_loses_an_external_instance_write,
    python_assignment_initializer_callee_renamed,
    python_assignment_initializer_callee_appears,
    python_module_global_method_added_past_tail_ceiling,
    python_module_global_subclass_base_gains_method_past_tail_ceiling,
    python_module_global_base_reexport_switches,
    python_module_global_package_base_reexport_switches,
    python_module_global_aliased_base_gains_method_past_tail_ceiling,
    python_module_global_reexported_base_gains_method_past_tail_ceiling,
    python_module_global_class_reexport_switches,
    python_module_global_dotted_base_comes_under_an_outside_root,
    python_module_global_dotted_base_leaves_an_outside_root,
    python_module_global_dotted_import_gains_an_alias,
    python_module_global_dotted_import_loses_its_alias,
    python_module_global_base_comes_under_an_unread_import,
    python_module_global_base_leaves_an_unread_import,
    javascript_require_imports_an_added_module,
    javascript_require_member_reaches_an_added_module,
    typescript_require_default_of_an_added_es_module,
    typescript_namespace_reexport_member_reaches_an_added_module,
    typescript_namespace_reexport_names_another_module,
    typescript_named_reexport_names_another_module,
    typescript_nested_wildcard_reexport_names_another_module,
    typescript_local_export_alias_names_another_declaration,
    javascript_commonjs_forward_names_another_module,
    typescript_barrel_gains_a_named_reexport,
    javascript_export_list_drops_a_binding,
    javascript_export_list_gains_a_binding,
    javascript_sealed_module_gains_a_commonjs_export,
    svelte_instance_script_becomes_a_module_script,
    typescript_alias_forwarded_barrel_is_deleted,
    typescript_workspace_entry_barrel_is_renamed,
    javascript_barrel_chain_follows_the_importer_language,
    cpp_attribute_macro_class_body_edit,
    cpp_broken_tree_class_body_edit,
    cpp_declared_base_class_heritage_edit,
    cpp_alias_retarget_moves_an_unchanged_receiver,
    cpp_template_alias_retarget_moves_an_unchanged_receiver,
    cpp_alias_chain_retarget_moves_an_unchanged_receiver,
    cpp_header_member_type_moves_an_unchanged_receiver,
    cpp_inner_class_added_hides_an_outer_alias,
    cpp_alias_in_an_unincluded_header_makes_it_ambiguous,
    cpp_base_change_moves_an_inherited_alias,
    cpp_base_change_reaches_an_out_of_line_method_of_a_derived_class,
    cpp_batch_rewrites_a_base_before_dropping_a_derivation,
    cpp_source_file_namesake_does_not_take_a_base,
    cpp_using_declaration_names_the_base,
    cpp_header_member_becomes_a_library_type,
    cpp_project_declares_a_lowercase_outside_type,
    cpp_nested_template_member_type_moves_an_unchanged_receiver,
    cpp_held_type_alias_retarget_moves_an_unchanged_receiver,
    cpp_held_type_of_a_header_member_moves_an_unchanged_receiver,
    cpp_base_gains_the_method_a_declared_receiver_calls,
    cpp_auto_loop_member_type_moves_an_unchanged_receiver,
    cpp_auto_loop_return_type_moves_an_unchanged_receiver,
    cpp_auto_local_return_type_moves_an_unchanged_receiver,
    cpp_auto_local_return_type_moves_back_an_unchanged_receiver,
    cpp_chained_call_return_type_moves_an_unchanged_call,
    cpp_auto_local_chain_middle_return_type_moves_an_unchanged_receiver,
    cpp_auto_local_return_type_named_outside_ascii_moves_an_unchanged_receiver,
    cpp_auto_local_return_type_named_outside_ascii_moves_back_an_unchanged_receiver,
    cpp_auto_local_return_alias_retarget_moves_an_unchanged_receiver,
    cpp_member_template_overloads_reordered_keep_an_unchanged_receiver,
    cpp_auto_local_namesake_return_types_move_at_once,
    cpp_auto_local_return_type_wakes_a_parked_call_past_the_tail_ceiling,
    cpp_auto_local_return_type_using_retarget_moves_an_unchanged_receiver,
    cpp_auto_local_return_type_goes_with_its_function,
    cpp_member_type_moves_an_unchanged_method_of_another_stem,
    cpp_member_comes_and_goes_under_an_unchanged_method,
    cpp_member_goes_from_under_an_unchanged_method,
    cpp_base_member_type_moves_an_unchanged_derived_method,
    cpp_rebased_class_moves_an_unchanged_member_chain_call,
    cpp_included_namesake_class_without_the_member_moves_an_unchanged_method,
    cpp_anonymous_union_member_moves_an_unchanged_method,
    cpp_anonymous_union_gains_a_declarator_under_an_unchanged_method,
    cpp_member_chain_type_moves_an_unchanged_call,
    cpp_member_declarations_reordered_keep_no_edge_under_an_unchanged_method,
    cpp_member_declaration_branches_come_to_disagree_under_an_unchanged_method,
    cpp_member_named_outside_ascii_moves_an_unchanged_method,
    cpp_member_named_outside_ascii_moves_back_an_unchanged_method,
    cpp_namesake_member_types_move_at_once,
    cpp_member_type_gains_a_nearer_class_in_another_header,
    cpp_member_chain_type_wakes_a_parked_call_past_the_tail_ceiling,
    cpp_auto_construction_gains_a_nearer_class,
    cpp_auto_construction_loses_a_nearer_class,
    cpp_auto_new_gains_a_nearer_class,
    cpp_auto_new_loses_a_nearer_class,
    cpp_auto_make_unique_gains_a_nearer_class,
    cpp_auto_make_unique_loses_a_nearer_class,
    cpp_auto_make_shared_gains_a_nearer_class,
    cpp_auto_make_shared_loses_a_nearer_class,
    cpp_auto_held_pointer_gains_a_nearer_class,
    cpp_auto_held_pointer_loses_a_nearer_class,
    cpp_auto_static_cast_gains_a_nearer_class,
    cpp_auto_static_cast_loses_a_nearer_class,
    cpp_auto_dynamic_cast_gains_a_nearer_class,
    cpp_auto_dynamic_cast_loses_a_nearer_class,
    cpp_auto_const_cast_gains_a_nearer_class,
    cpp_auto_const_cast_loses_a_nearer_class,
    cpp_auto_reinterpret_cast_gains_a_nearer_class,
    cpp_auto_reinterpret_cast_loses_a_nearer_class,
    cpp_auto_member_template_argument_gains_a_nearer_class,
    cpp_auto_member_template_argument_loses_a_nearer_class,
    cpp_auto_initializer_on_the_next_line_gains_a_nearer_class,
    cpp_auto_initializer_on_the_next_line_loses_a_nearer_class,
    cpp_auto_local_of_an_auto_local_gains_a_nearer_class,
    cpp_auto_local_of_an_auto_local_loses_a_nearer_class,
    cpp_auto_local_of_a_declared_local_gains_a_nearer_class,
    cpp_auto_local_of_a_declared_local_loses_a_nearer_class,
    cpp_auto_initializer_above_a_using_gains_a_nearer_class,
    cpp_auto_initializer_above_a_using_loses_a_nearer_class,
    cpp_auto_for_statement_local_gains_a_nearer_class,
    cpp_auto_for_statement_local_loses_a_nearer_class,
    cpp_auto_if_statement_local_gains_a_nearer_class,
    cpp_auto_if_statement_local_loses_a_nearer_class,
    cpp_auto_construction_above_a_block_using_gains_a_global_namesake,
    cpp_auto_construction_above_a_block_using_loses_a_global_namesake,
    cpp_auto_cast_above_a_block_using_gains_a_global_namesake,
    cpp_auto_cast_above_a_block_using_loses_a_global_namesake,
    cpp_auto_local_named_outside_ascii_gains_a_nearer_class,
    cpp_auto_local_named_outside_ascii_loses_a_nearer_class,
    cpp_auto_local_named_from_outside_ascii_gains_a_nearer_class,
    cpp_auto_local_named_from_outside_ascii_loses_a_nearer_class,
    cpp_auto_braced_construction_keeps_no_edge_as_a_nearer_class_comes,
    cpp_auto_construction_nearer_class_gains_the_method_past_the_tail_ceiling,
    cpp_auto_construction_nearer_class_loses_the_method,
    cpp_auto_construction_nearer_class_renamed_away,
    cpp_auto_construction_nearer_class_renamed_to_its_name,
    cpp_auto_construction_nearer_classes_reordered_keep_no_edge,
    cpp_auto_constructions_namesakes_come_and_go_at_once,
    cpp_auto_construction_in_namespaces_outside_ascii_gains_a_nearer_class,
    cpp_auto_construction_in_namespaces_outside_ascii_loses_a_nearer_class,
    cpp_outside_declared_type_gains_a_project_namespace,
    cpp_outside_declared_type_loses_its_project_namespace,
    cpp_outside_return_type_gains_a_project_namespace,
    cpp_outside_return_type_loses_its_project_namespace,
    cpp_outside_auto_local_gains_a_project_namespace,
    cpp_outside_auto_local_loses_its_project_namespace,
    cpp_outside_data_member_gains_a_project_namespace,
    cpp_outside_data_member_loses_its_project_namespace,
    cpp_outside_member_chain_gains_a_project_namespace,
    cpp_outside_member_chain_loses_its_project_namespace,
    cpp_outside_return_type_of_a_header_gains_a_project_namespace,
    cpp_outside_return_type_of_a_header_loses_its_project_namespace,
    cpp_outside_data_member_of_a_header_gains_a_project_namespace,
    cpp_outside_data_member_of_a_header_loses_its_project_namespace,
    cpp_data_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_data_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_base_data_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_base_data_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_member_chain_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_member_chain_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_derived_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_derived_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_derived_member_chain_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_derived_member_chain_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_derived_alias_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_derived_alias_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_derived_auto_local_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_derived_auto_local_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_twice_derived_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_twice_derived_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_derived_through_an_alias_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_derived_through_an_alias_member_class_loses_a_called_method_past_the_tail_ceiling,
    cpp_namespace_function_comes_beside_a_file_scope_using,
    cpp_namespace_function_goes_beside_a_file_scope_using,
    cpp_function_of_a_block_using_comes_to_return_another_type,
    cpp_function_of_a_block_using_returns_its_type_again,
    cpp_class_using_comes_to_name_the_base_of_an_inherited_member,
    cpp_class_using_of_the_base_of_an_inherited_member_goes,
    cpp_second_base_comes_to_declare_an_inherited_member,
    cpp_second_base_no_longer_declares_an_inherited_member,
    cpp_class_comes_to_derive_from_a_second_base_declaring_its_member,
    cpp_class_no_longer_derives_from_a_second_base_declaring_its_member,
    cpp_auto_local_after_a_closed_branch_follows_its_function_s_new_return_type,
    cpp_auto_local_after_a_closed_branch_follows_its_function_s_old_return_type,
    cpp_second_base_comes_to_derive_from_the_first_base_of_a_member,
    cpp_second_base_no_longer_derives_from_the_first_base_of_a_member,
    cpp_header_drops_an_include_it_still_reaches_through_another,
    cpp_header_takes_back_an_include_it_reaches_through_another,
    cpp_two_headers_drop_the_include_of_a_namesake_header_in_one_sync,
    cpp_two_headers_take_back_the_include_of_a_namesake_header_in_one_sync,
    cpp_header_drops_an_include_another_spells_under_another_folder,
    cpp_header_takes_back_an_include_another_spells_under_another_folder,
    cpp_include_spelling_a_namesake_header_s_name_replaces_the_one_reaching_it,
    cpp_include_reaching_a_namesake_header_replaces_one_spelling_its_name,
    cpp_headers_including_each_other_come_to_include_a_namesake_header,
    cpp_headers_including_each_other_drop_the_include_of_a_namesake_header,
    cpp_middle_include_switches_the_namesake_class_past_the_tail_ceiling,
    cpp_middle_include_switches_back_the_namesake_class_past_the_tail_ceiling,
    cpp_middle_include_comes_to_pick_a_namesake_class_past_the_tail_ceiling,
    cpp_middle_include_goes_from_a_namesake_class_past_the_tail_ceiling,
    cpp_header_coming_beside_an_include_takes_it_from_a_namesake_class,
    cpp_header_going_from_beside_an_include_gives_it_back_to_a_namesake_class,
    cpp_member_and_namesake_method_read_an_alias_moved_to_another_type,
    cpp_member_and_namesake_method_read_an_alias_moved_back,
    cpp_data_member_becomes_a_declared_method_of_a_bare_call,
    cpp_declared_method_becomes_a_data_member_of_a_bare_call,
    cpp_middle_include_switches_the_namesake_class_a_member_call_reads,
    cpp_middle_include_switches_back_the_namesake_class_a_member_call_reads,
    cpp_middle_include_comes_to_pick_a_namesake_class_a_member_call_reads,
    cpp_middle_include_goes_from_a_namesake_class_a_member_call_reads,
    cpp_dependent_base_becomes_plain_under_an_unchanged_method,
    cpp_plain_base_becomes_dependent_under_an_unchanged_method,
    cpp_own_class_comes_to_declare_a_method_an_auto_local_calls,
    cpp_own_class_stops_declaring_a_method_an_auto_local_calls,
    cpp_member_type_namesake_comes_beside_the_one_it_reached,
    cpp_member_type_namesake_goes_from_beside_the_one_it_reaches,
    cpp_auto_second_declarator_gains_a_nearer_class,
    cpp_auto_second_declarator_loses_a_nearer_class,
    cpp_aliased_data_member_class_gains_a_parked_method_past_the_tail_ceiling,
    cpp_include_target_comes_to_pick_a_namesake_class_a_member_call_reads,
    cpp_include_target_goes_from_a_namesake_class_a_member_call_reads,
    cpp_middle_include_switches_the_namesake_class_an_inherited_member_call_reads,
    cpp_middle_include_switches_back_the_namesake_class_an_inherited_member_call_reads,
    cpp_dependent_base_becomes_plain_over_a_member_of_its_base,
    cpp_plain_base_becomes_dependent_over_a_member_of_its_base,
    cpp_member_chain_over_lines_type_moves_an_unchanged_call,
    cpp_header_raw_string_gains_a_declaration_text,
    cpp_declared_type_gains_a_nearer_class,
    cpp_declared_type_loses_a_nearer_class,
    cpp_declared_class_base_gains_its_definition,
    cpp_declared_class_base_loses_its_definition,
    cpp_common_type_name_gains_a_namesake,
    cpp_header_member_type_gains_a_nearer_class,
    cpp_auto_loop_element_gains_a_nearer_class,
    cpp_list_opened_above_a_declared_type_gains_a_nearer_class,
    cpp_list_opened_above_a_declared_type_loses_a_nearer_class,
    cpp_held_type_above_a_comment_with_a_semicolon_gains_a_nearer_class,
    cpp_held_type_above_a_comment_with_a_semicolon_loses_a_nearer_class,
    cpp_declared_type_above_a_comment_with_a_semicolon_gains_a_nearer_class,
    cpp_declared_type_above_a_comment_with_a_semicolon_loses_a_nearer_class,
    cpp_held_type_in_a_list_with_a_comment_line_gains_a_nearer_class,
    cpp_held_type_in_a_list_with_a_comment_line_loses_a_nearer_class,
    cpp_held_class_gains_a_method_past_the_tail_ceiling,
    cpp_held_class_loses_a_method_past_the_tail_ceiling,
    cpp_loop_class_gains_a_method_past_the_tail_ceiling,
    cpp_loop_class_loses_a_method_past_the_tail_ceiling,
    cpp_declared_class_gains_a_method_past_the_tail_ceiling,
    cpp_declared_class_loses_a_method_past_the_tail_ceiling,
    cpp_base_of_a_held_class_gains_a_method_past_the_tail_ceiling,
    cpp_receiver_and_method_named_outside_ascii_gain_a_nearer_class,
    cpp_class_gains_a_method_named_outside_ascii_past_the_tail_ceiling,
    cpp_classes_gain_static_methods_named_outside_ascii_past_the_tail_ceiling,
    cpp_qualified_type_named_outside_ascii_reaches_a_class_that_comes,
    cpp_base_change_reaches_an_out_of_line_method_of_a_class_named_outside_ascii,
    cpp_class_read_from_inside_a_word_gains_a_method_past_the_tail_ceiling,
    cpp_using_alias_of_a_declared_type_gains_a_nearer_class,
    cpp_using_alias_of_a_declared_type_loses_a_nearer_class,
    cpp_typedef_of_a_declared_type_gains_a_nearer_class,
    cpp_typedef_of_a_declared_type_loses_a_nearer_class,
    cpp_local_typedef_of_a_declared_type_gains_a_nearer_class,
    cpp_local_typedef_of_a_declared_type_loses_a_nearer_class,
    cpp_local_using_alias_of_a_declared_type_gains_a_nearer_class,
    cpp_local_using_alias_of_a_declared_type_loses_a_nearer_class,
    cpp_using_directive_reaches_a_class_that_comes,
    cpp_using_directive_reaches_a_class_that_goes,
    cpp_using_declaration_reaches_a_class_that_comes,
    cpp_using_declaration_reaches_a_class_that_goes,
    cpp_qualified_type_reaches_a_class_that_comes,
    cpp_qualified_type_reaches_a_class_that_goes,
    cpp_only_namesake_gains_a_rival,
    cpp_only_namesake_loses_a_rival,
    cpp_only_namesake_past_a_commented_using_gains_a_rival,
    cpp_global_class_comes_past_a_namespace_walker,
    cpp_global_class_goes_past_a_namespace_walker,
    cpp_only_namesake_above_a_later_using_gains_a_rival,
    cpp_only_namesake_above_a_later_using_loses_a_rival,
    cpp_base_gains_a_nested_class_its_derived_method_reads,
    cpp_base_loses_a_nested_class_its_derived_method_reads,
    cpp_construction_loses_a_rival_owner,
    cpp_construction_gains_a_rival_owner,
    cpp_derived_class_base_moves_to_a_class_that_comes,
    cpp_derived_class_base_moves_back_when_the_class_goes,
    cpp_sibling_method_local_gains_a_nearer_class,
    cpp_sibling_method_local_loses_a_nearer_class,
    cpp_header_sibling_method_local_gains_a_nearer_class,
    cpp_header_sibling_method_local_loses_a_nearer_class,
    cpp_global_qualified_held_type_gains_a_rival,
    cpp_global_qualified_held_type_loses_a_rival,
    cpp_project_namespace_alias_reaches_a_class_that_comes,
    cpp_project_namespace_alias_reaches_a_class_that_goes,
    cpp_global_walker_through_a_project_namespace_alias_reaches_a_class_that_comes,
    cpp_global_walker_through_a_project_namespace_alias_reaches_a_class_that_goes,
    cpp_construction_past_an_enum_namesake_gains_a_rival_owner,
    cpp_construction_past_an_enum_namesake_loses_a_rival_owner,
    cpp_only_namesake_of_a_global_class_member_gains_a_rival,
    cpp_only_namesake_of_a_global_class_member_loses_a_rival,
    cpp_alias_of_an_alias_of_a_declared_type_gains_a_nearer_class,
    cpp_alias_of_an_alias_of_a_declared_type_loses_a_nearer_class,
    cpp_auto_line_lambda_parameter_gains_a_nearer_class,
    cpp_auto_line_lambda_parameter_loses_a_nearer_class,
    cpp_auto_line_lambda_reference_parameter_gains_a_nearer_class,
    cpp_auto_line_lambda_reference_parameter_loses_a_nearer_class,
    cpp_auto_line_comparator_parameters_gain_a_nearer_class,
    cpp_auto_line_comparator_parameters_lose_a_nearer_class,
    cpp_auto_line_function_parameter_gains_a_nearer_class,
    cpp_auto_line_function_parameter_loses_a_nearer_class,
    cpp_auto_line_second_declaration_gains_a_nearer_class,
    cpp_auto_line_second_declaration_loses_a_nearer_class,
    cpp_auto_line_typed_loop_gains_a_nearer_class,
    cpp_auto_line_typed_loop_loses_a_nearer_class,
    cpp_auto_return_parameter_gains_a_nearer_class,
    cpp_auto_return_parameter_loses_a_nearer_class,
    cpp_trailing_return_parameter_gains_a_nearer_class,
    cpp_trailing_return_parameter_loses_a_nearer_class,
    cpp_auto_line_lambda_called_below_gains_a_nearer_class,
    cpp_auto_line_lambda_called_below_loses_a_nearer_class,
    cpp_decltype_auto_line_lambda_parameter_gains_a_nearer_class,
    cpp_decltype_auto_line_lambda_parameter_loses_a_nearer_class,
    cpp_auto_line_lambda_class_gains_a_method_past_the_tail_ceiling,
    cpp_auto_line_lambda_class_loses_a_method_past_the_tail_ceiling,
    cpp_auto_return_class_gains_a_method_past_the_tail_ceiling,
    cpp_auto_return_class_loses_a_method_past_the_tail_ceiling,
    cpp_auto_line_lambda_called_below_class_gains_a_method_past_the_tail_ceiling,
    cpp_auto_line_lambda_called_below_class_loses_a_method_past_the_tail_ceiling,
    cpp_directive_past_a_line_comment_gains_a_class,
    cpp_directive_past_a_line_comment_loses_a_class,
    cpp_directive_past_a_block_comment_gains_a_class,
    cpp_directive_past_a_block_comment_loses_a_class,
    cpp_directive_commented_after_using_gains_a_class,
    cpp_directive_commented_after_using_loses_a_class,
    cpp_using_declaration_past_a_block_comment_gains_a_class,
    cpp_using_declaration_past_a_block_comment_loses_a_class,
    cpp_using_declaration_past_a_line_comment_gains_a_class,
    cpp_using_declaration_past_a_line_comment_loses_a_class,
    cpp_directive_commented_in_its_path_gains_a_class,
    cpp_directive_commented_in_its_path_loses_a_class,
    cpp_directive_in_a_string_gains_a_class,
    cpp_directive_in_a_string_loses_a_class,
    cpp_directive_in_a_raw_string_gains_a_class,
    cpp_directive_in_a_raw_string_loses_a_class,
    cpp_directive_in_a_raw_string_over_lines_gains_a_class,
    cpp_directive_in_a_raw_string_over_lines_loses_a_class,
    cpp_directive_after_a_quote_character_gains_a_class,
    cpp_directive_after_a_quote_character_loses_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_space_gains_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_space_loses_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_tab_gains_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_tab_loses_a_class,
    cpp_directive_past_an_empty_line_comment_gains_a_class,
    cpp_directive_past_an_empty_line_comment_loses_a_class,
    cpp_directive_past_two_line_comments_gains_a_class,
    cpp_directive_past_two_line_comments_loses_a_class,
    cpp_directive_past_a_line_comment_in_chinese_gains_a_class,
    cpp_directive_past_a_line_comment_in_chinese_loses_a_class,
    cpp_directive_past_a_line_comment_ending_in_an_accent_gains_a_class,
    cpp_directive_past_a_line_comment_ending_in_an_accent_loses_a_class,
    cpp_directive_past_a_line_comment_ending_in_an_emoji_gains_a_class,
    cpp_directive_past_a_line_comment_ending_in_an_emoji_loses_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_no_break_space_gains_a_class,
    cpp_directive_past_a_line_comment_ending_in_a_no_break_space_loses_a_class,
    cpp_directive_past_a_line_comment_in_chinese_then_ascii_gains_a_class,
    cpp_directive_past_a_line_comment_in_chinese_then_ascii_loses_a_class,
    cpp_directive_past_a_line_comment_in_a_crlf_file_gains_a_class,
    cpp_directive_past_a_line_comment_in_a_crlf_file_loses_a_class,
    cpp_directive_in_a_crlf_file_gains_a_class,
    cpp_directive_in_a_crlf_file_loses_a_class,
    cpp_directive_past_a_block_comment_in_a_crlf_file_gains_a_class,
    cpp_directive_past_a_block_comment_in_a_crlf_file_loses_a_class,
    cpp_using_declaration_past_a_line_comment_in_a_crlf_file_gains_a_class,
    cpp_using_declaration_past_a_line_comment_in_a_crlf_file_loses_a_class,
    cpp_namespace_alias_past_a_line_comment_ending_in_a_space_gains_a_class,
    cpp_namespace_alias_past_a_line_comment_ending_in_a_space_loses_a_class,
    cpp_namespace_alias_past_a_line_comment_in_a_crlf_file_gains_a_class,
    cpp_namespace_alias_past_a_line_comment_in_a_crlf_file_loses_a_class,
    cpp_directive_spaced_by_a_no_break_space_after_using_gains_a_class,
    cpp_directive_spaced_by_a_no_break_space_after_using_loses_a_class,
    cpp_directive_spaced_by_a_no_break_space_after_namespace_gains_a_class,
    cpp_directive_spaced_by_a_no_break_space_after_namespace_loses_a_class,
    cpp_directive_spaced_by_a_no_break_space_around_its_scope_gains_a_class,
    cpp_directive_spaced_by_a_no_break_space_around_its_scope_loses_a_class,
    cpp_directive_spaced_by_a_no_break_space_before_its_end_gains_a_class,
    cpp_directive_spaced_by_a_no_break_space_before_its_end_loses_a_class,
    cpp_directive_spaced_by_an_ideographic_space_after_using_gains_a_class,
    cpp_directive_spaced_by_an_ideographic_space_after_using_loses_a_class,
    cpp_directive_spaced_by_an_ideographic_space_after_namespace_gains_a_class,
    cpp_directive_spaced_by_an_ideographic_space_after_namespace_loses_a_class,
    cpp_directive_spaced_by_an_ideographic_space_around_its_scope_gains_a_class,
    cpp_directive_spaced_by_an_ideographic_space_around_its_scope_loses_a_class,
    cpp_directive_spaced_by_an_ideographic_space_before_its_end_gains_a_class,
    cpp_directive_spaced_by_an_ideographic_space_before_its_end_loses_a_class,
    cpp_directive_spaced_by_a_vertical_tab_after_using_gains_a_class,
    cpp_directive_spaced_by_a_vertical_tab_after_using_loses_a_class,
    cpp_directive_spaced_by_a_vertical_tab_after_namespace_gains_a_class,
    cpp_directive_spaced_by_a_vertical_tab_after_namespace_loses_a_class,
    cpp_directive_spaced_by_a_vertical_tab_around_its_scope_gains_a_class,
    cpp_directive_spaced_by_a_vertical_tab_around_its_scope_loses_a_class,
    cpp_directive_spaced_by_a_vertical_tab_before_its_end_gains_a_class,
    cpp_directive_spaced_by_a_vertical_tab_before_its_end_loses_a_class,
    cpp_declaration_past_a_line_comment_opening_a_block_one_gains_a_class,
    cpp_declaration_past_a_line_comment_opening_a_block_one_loses_a_class,
    cpp_declaration_through_a_spaced_qualifier_gains_a_class,
    cpp_declaration_through_a_spaced_qualifier_loses_a_class,
    cpp_base_through_a_global_namespace_alias_gains_a_class_past_the_tail_ceiling,
    cpp_base_through_a_global_namespace_alias_loses_a_class_past_the_tail_ceiling,
    cpp_base_through_a_spaced_global_namespace_alias_gains_a_class_past_the_tail_ceiling,
    cpp_base_through_a_spaced_global_namespace_alias_loses_a_class_past_the_tail_ceiling,
    cpp_base_through_its_own_global_namespace_alias_gains_a_class_past_the_tail_ceiling,
    cpp_base_through_its_own_global_namespace_alias_loses_a_class_past_the_tail_ceiling,
    cpp_qualifiers_past_a_line_break_gain_a_class,
    cpp_qualifiers_past_a_line_break_lose_a_class,
    cpp_qualified_call_past_a_spliced_string_gains_a_class_past_the_tail_ceiling,
    cpp_qualified_call_past_a_spliced_string_loses_a_class_past_the_tail_ceiling,
    cpp_construction_through_an_alias_gains_a_rival_owner,
    cpp_construction_through_an_alias_loses_a_rival_owner,
    cpp_construction_through_a_typedef_of_two_declarators_gains_a_rival_owner,
    cpp_construction_through_a_typedef_of_two_declarators_loses_a_rival_owner,
    cpp_name_qualified_past_a_class_that_comes_reaches_its_member,
    cpp_name_qualified_past_a_class_that_goes_loses_its_member,
    cpp_class_gains_a_static_method_past_the_tail_ceiling,
    cpp_class_loses_a_static_method_past_the_tail_ceiling,
    cpp_class_gains_a_method_its_pointer_names_past_the_tail_ceiling,
    cpp_class_loses_a_method_its_pointer_names_past_the_tail_ceiling,
    cpp_many_classes_come_at_once_past_a_qualified_namesake,
    cpp_cross_file_namespace_alias_retarget,
    cpp_macro_method_definition_added,
    cpp_macro_method_definition_removed,
    cpp_macro_method_invocation_added,
    cpp_macro_method_invocation_removed,
    cpp_macro_method_return_type_changed,
    cpp_macro_method_arity_swapped,
    cpp_macro_method_chain_overload_arity_swapped,
    cpp_macro_method_lambda_parameter_becomes_generic,
    cpp_macro_method_namesake_added,
    cpp_macro_method_namesake_removed,
    cpp_macro_method_specialization_gained,
    cpp_macro_method_specialization_lost,
    cpp_macro_opener_opens_another_namespace,
    cpp_macro_alias_moves_an_opener_it_feeds,
    cpp_macro_closer_moves_a_declaration_out_of_the_namespace,
    cpp_free_operator_moves_out_of_the_macro_namespace,
    cpp_opener_definition_stops_opening_a_namespace,
    c_call_ignores_an_added_cpp_method,
    objc_c_call_ignores_an_added_method,
    cpp_macro_visibility_through_a_deep_include_graph,
    cpp_lowercase_macro_class_body_edit,
    c_auto_local_initializer_call_body_edit,
    java_subclass_gains_a_base_its_caller_reaches,
    java_class_gains_a_second_interface,
    typescript_dollar_import_reaches_an_added_module,
    typescript_dollar_default_export_names_another_declaration,
    java_super_call_in_an_override_body_edit,
    java_override_signature_changes_pairing,
    java_private_method_becomes_an_override,
    java_override_becomes_a_private_base_declaration,
    java_static_hiding_becomes_an_override,
    java_override_becomes_static_hiding,
    csharp_override_parameter_type_changes,
    java_annotation_ignores_a_case_variant_method_body_edit,
    typescript_outside_type_call_ignores_an_added_method,
    cpp_class_template_receiver_body_edit,
    csharp_extension_method_call_body_edit,
    csharp_method_becomes_an_extension_method,
    csharp_extension_overload_of_a_renamed_type_parameter_appears,
    csharp_extension_overload_under_another_constraint_appears,
    csharp_extension_overload_spelled_with_other_spacing_appears,
    csharp_extension_overload_with_a_raw_string_default_appears,
    python_inherited_classmethod_body_edit,
    python_class_method_of_an_added_class,
    python_inherited_classmethod_of_an_added_base,
    typescript_test_suite_namesake_appears,
    java_overload_delegation_body_edit,
    java_field_initializer_call_moves,
    java_field_initializer_call_moves_and_back,
    kotlin_lazy_delegate_call_moves,
    kotlin_function_moves_into_a_property_s_object,
    kotlin_function_moves_out_of_a_property_s_object,
    kotlin_object_expression_override_follows_a_renamed_interface_method,
    java_class_moves_into_a_field_s_lambda,
    java_class_moves_out_of_a_field_s_lambda,
    scala_class_moves_into_a_val_s_block,
    scala_class_moves_out_of_a_val_s_block,
    kotlin_property_becomes_an_object_whose_class_an_import_names,
    kotlin_object_becomes_a_property_whose_class_an_import_names,
    kotlin_property_becomes_an_object_whose_nested_class_a_bare_call_reaches,
    kotlin_function_becomes_an_object_whose_class_an_import_names,
    kotlin_function_becomes_an_object_whose_nested_class_a_bare_call_reaches,
    scala_val_becomes_an_object_whose_class_an_import_names,
    scala_object_becomes_a_val_whose_class_an_import_names,
    scala_def_becomes_an_object_whose_class_an_import_names,
    java_class_moves_from_a_field_to_its_same_named_class,
    java_class_moves_from_a_class_to_its_same_named_field,
    java_class_moves_from_a_method_to_its_same_named_class,
    kotlin_class_moves_from_a_property_to_its_same_named_object,
    kotlin_class_moves_from_an_object_to_its_same_named_property,
    kotlin_class_moves_from_a_function_to_its_same_named_object,
    kotlin_class_moves_from_a_var_to_its_same_named_object,
    kotlin_class_moves_from_a_factory_to_its_same_named_class,
    scala_class_moves_from_a_val_to_its_same_named_class,
    scala_class_moves_from_a_class_to_its_same_named_val,
    scala_class_moves_from_a_def_to_its_same_named_class,
    java_constant_added_before_a_same_named_nested_interface,
    java_constant_removed_before_a_same_named_nested_interface,
    java_constant_moves_before_a_same_named_nested_interface,
    java_constant_moves_after_a_same_named_nested_interface,
    java_lambda_constant_added_before_a_same_named_nested_interface,
    java_lambda_constant_removed_before_a_same_named_nested_interface,
    java_constant_renamed_like_a_nested_interface,
    java_constant_renamed_away_from_a_nested_interface,
    java_field_added_before_a_same_named_nested_class,
    java_field_removed_before_a_same_named_nested_class,
    java_method_added_before_a_same_named_nested_class,
    java_method_removed_before_a_same_named_nested_class,
    java_field_moves_before_a_same_named_nested_class,
    java_field_moves_after_a_same_named_nested_class,
    java_enum_constant_s_class_gains_a_same_named_nested_class,
    java_enum_constant_s_class_loses_a_same_named_nested_class,
    java_enum_constant_s_class_gains_a_same_named_type_on_its_line,
    java_enum_constant_s_class_loses_a_same_named_type_on_its_line,
    java_one_line_enum_constant_s_class_gains_a_same_named_type,
    java_one_line_enum_constant_s_class_loses_a_same_named_type,
    java_field_lambda_class_gains_a_same_named_type_on_its_line,
    java_field_lambda_class_loses_a_same_named_type_on_its_line,
    java_method_class_gains_a_same_named_type_on_its_line,
    java_method_class_loses_a_same_named_type_on_its_line,
    java_one_line_enum_constant_s_class_moves_into_a_same_named_type,
    java_one_line_same_named_type_s_class_moves_into_the_enum_constant,
    java_enum_constant_s_class_moves_into_a_same_named_type_on_its_line,
    java_same_named_type_s_class_moves_into_the_enum_constant_on_its_line,
    java_enum_constant_s_class_becomes_a_same_named_nested_class_s,
    java_same_named_nested_class_s_class_becomes_an_enum_constant_s,
    scala_val_initializer_call_moves,
    java_record_component_added_reaches_typed_caller,
    java_record_component_added_and_removed,
    java_interface_constant_renamed,
    java_dotted_base_renamed_in_other_file,
    java_dotted_base_renamed_in_other_file_and_back,
    java_dotted_base_returns_beside_many_namesake_paths,
    kotlin_supertype_path_changes,
    csharp_qualified_base_moves,
    java_eight_level_chain_middle_changes_parent,
    java_supertype_import_changes_which_namesake_is_in_reach,
    java_supertype_import_change_reaches_many_references_of_a_name,
    java_supertype_namesake_appears_in_reach,
    java_supertype_namesake_appears_in_reach_six_levels_down,
    java_anonymous_class_loses_a_supertype_to_a_headless_namesake,
    java_anonymous_class_loses_a_supertype_to_a_headless_namesake_moving_package,
    java_anonymous_class_regains_a_supertype_when_a_headless_namesake_goes,
    java_anonymous_class_two_heads_down_loses_a_supertype_to_a_headless_namesake,
    java_anonymous_class_loses_a_supertype_to_two_headless_namesakes_on_demand,
    java_anonymous_class_loses_a_supertype_to_a_headless_namesake_of_no_package,
    java_anonymous_class_loses_a_supertype_when_a_text_block_drops_a_package_line,
    java_anonymous_class_regains_a_supertype_when_a_text_block_gains_a_package_line,
    java_anonymous_class_regains_a_supertype_when_a_text_block_package_leaves_its_writer,
    java_anonymous_class_loses_a_supertype_when_a_text_block_namesake_moves_file,
    java_anonymous_class_loses_a_supertype_when_a_text_block_follows_an_unread_package,
    java_anonymous_class_regains_a_supertype_when_a_text_block_follows_an_unread_package,
    java_anonymous_class_regains_a_supertype_when_a_text_block_follows_a_spaced_package,
    java_named_subclass_loses_a_supertype_when_a_text_block_drops_a_package_line,
    java_anonymous_class_two_heads_down_loses_a_supertype_when_a_text_block_drops_a_package_line,
    java_anonymous_class_loses_a_supertype_to_a_namesake_beside_a_text_block_one,
    python_call_ignores_a_react_hook_body_edit,
    typescript_type_parameter_added_body_edit,
    typescript_local_receiver_declared_above_repeated_calls,
    wrapper_receiver_becomes_this,
    wrapper_receiver_becomes_this_and_back,
    wrapper_call_reaches_an_added_class_named_after_its_receiver,
    wrapper_call_leaves_a_removed_class_named_after_its_receiver,
    python_function_value_bound_by_an_added_parameter,
    javascript_minified_script_becomes_readable,
    javascript_readable_script_becomes_minified,
    typescript_side_effect_import_of_an_added_file,
    go_import_of_an_added_package,
    solidity_import_of_an_added_file,
    svelte_import_of_an_added_component,
    vue_import_of_an_added_component,
    go_call_into_an_added_file_of_the_same_package,
    typescript_collapsed_parse_is_fixed,
    go_composite_literal_of_an_added_struct,
    go_parameter_type_of_an_added_struct,
    java_parameter_type_of_an_added_class,
    csharp_parameter_type_of_an_added_class,
    kotlin_property_type_of_an_added_class,
    php_property_type_of_an_added_class,
    c_include_of_an_added_header,
    liquid_render_of_an_added_snippet,
    liquid_json_template_section_of_an_added_section,
    razor_reference_to_an_added_class,
    r_source_of_an_added_file,
    erlang_remote_call_into_an_added_module,
    mybatis_include_of_an_added_fragment,
    erlang_remote_call_into_an_added_module_past_the_tail_ceiling,
    erlang_remote_call_follows_a_module_renamed_in_place_past_the_tail_ceiling,
    mybatis_include_follows_a_namespace_renamed_in_place_past_the_tail_ceiling,
    erlang_remote_call_into_a_deleted_module,
    mybatis_include_of_a_deleted_fragment,
    typescript_pr2288_same_named_methods_keep_typed_callers,
    java_overloads_keep_their_callers,
    jsx_component_body_edit,
    swift_method_body_edit,
    swift_extension_becomes_a_declaration,
    swift_subclass_scope_follows_a_superclass_change_in_another_file,
    swift_conformer_head_moves_an_extension_method_call,
    swift_declaration_of_an_extended_type_appears,
    swift_extension_beside_a_reference_keeps_the_declaration,
    swift_type_path_call_follows_an_extension_path_change,
    swift_type_path_call_reaches_an_extension_that_now_writes_its_path,
    swift_type_path_call_reaches_a_member_its_type_gains,
    swift_type_path_call_reaches_a_member_an_extension_gains_past_the_tail_ceiling,
    swift_type_path_call_follows_a_second_namesake_an_extension_gains,
    swift_type_path_call_drops_a_namesake_an_extension_loses,
    swift_bare_call_follows_a_superclass_change_in_another_file,
    swift_typed_property_follows_an_inherited_declaration,
    swift_nested_type_conformance_change_gives_the_outer_type_no_member,
    swift_nested_type_gains_a_conformance_the_outer_type_does_not_take,
    swift_nested_class_gains_a_superclass_the_outer_types_extension_does_not_see,
    swift_nested_class_loses_a_superclass_the_outer_types_extension_never_saw,
    swift_closure_call_follows_overloads_trading_a_function_parameter,
    swift_value_call_follows_overloads_trading_a_function_parameter,
    swift_try_initialized_local_keeps_its_type_beside_a_new_namesake,
    go_embedded_method_follows_an_embedding_change_in_another_file,
    go_field_chain_follows_a_field_type_change_in_another_file,
    go_field_chain_reaches_a_retyped_field_past_the_tail_ceiling,
    go_field_chain_follows_an_import_retarget_in_the_declaring_file,
    go_embedded_method_follows_an_import_retarget_in_the_declaring_file,
    go_unexported_receiver_reaches_a_method_its_package_gains,
    go_qualified_type_reference_reaches_a_package_type_that_appears,
    go_alias_method_follows_an_alias_target_change_in_another_file,
    go_alias_chain_follows_a_middle_alias_change_in_another_file,
    go_alias_method_reaches_the_aliased_type_once_the_alias_appears,
    go_defined_type_reaches_a_type_its_package_gains,
    go_struct_field_reference_follows_a_field_type_change,
    go_struct_field_reaches_a_type_its_package_gains,
    go_package_variable_call_unlinks_once_its_name_is_unexported,
    go_doc_comment_detached_by_a_blank_line,
    go_package_value_call_follows_a_retyped_variable_in_another_file,
    go_package_value_call_unlinks_once_the_variable_leaves,
    go_package_value_call_settles_past_the_tail_ceiling,
    go_stdlib_named_project_package_appears,
    go_stdlib_named_project_package_leaves,
    go_stdlib_named_import_switches_to_the_standard_library,
    go_external_qualified_reference_never_reaches_a_namesake_that_appears,
    go_asserted_call_follows_an_embedding_change_in_another_file,
    go_asserted_call_reaches_a_method_the_asserted_type_gains,
    go_type_position_reaches_a_type_its_package_gains,
    go_stdlib_named_local_call_settles_once_a_namesake_is_renamed_past_the_tail_ceiling,
    go_stdlib_named_local_call_drops_its_method_once_a_namesake_appears_past_the_tail_ceiling,
    go_stdlib_named_local_call_settles_on_its_packages_method_past_the_tail_ceiling,
    go_typed_receiver_reaches_a_method_its_type_gains_past_the_tail_ceiling,
    go_typed_receiver_drops_a_method_its_type_loses_past_the_tail_ceiling,
    go_receiver_named_after_its_type_reaches_a_method_the_type_gains_past_the_tail_ceiling,
    go_call_result_receiver_reaches_a_method_its_type_gains_past_the_tail_ceiling,
    go_package_value_call_reaches_a_method_its_type_gains_past_the_tail_ceiling,
    go_embedding_receiver_reaches_a_method_an_embedded_type_gains_past_the_tail_ceiling,
    go_field_chain_reaches_a_method_the_fields_type_gains_past_the_tail_ceiling,
    go_stdlib_named_local_call_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_local_call_reaches_its_method_once_its_source_returns_a_project_type,
    go_stdlib_named_var_call_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_var_group_call_reaches_its_method_once_its_source_returns_a_project_type,
    go_package_value_call_follows_a_second_import_of_its_qualifier,
    go_stdlib_named_local_call_drops_its_method_once_its_source_returns_an_outside_alias,
    go_stdlib_named_local_call_reaches_its_method_once_its_outside_source_is_removed,
    go_stdlib_named_local_after_another_binding_of_its_line_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_local_after_another_binding_of_its_line_reaches_its_method_once_its_source_returns_a_project_type,
    go_stdlib_named_local_after_an_assignment_of_its_line_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_local_after_an_assignment_of_its_line_reaches_its_method_once_its_source_returns_a_project_type,
    go_stdlib_named_var_in_a_package_variables_literal_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_var_in_a_package_variables_literal_reaches_its_method_once_its_source_returns_a_project_type,
    go_receiver_through_a_shared_import_name_reaches_a_method_its_type_gains,
    go_receiver_through_a_shared_import_name_drops_a_method_its_type_loses,
    go_calls_keep_the_project_package_once_a_standard_import_shares_its_name,
    go_calls_keep_the_project_package_once_a_standard_import_sharing_its_name_leaves,
    go_stdlib_named_local_call_drops_its_method_once_its_sources_alias_names_an_outside_type,
    go_stdlib_named_local_call_reaches_its_method_once_its_sources_alias_names_a_project_type,
    go_stdlib_named_local_call_reaches_its_method_once_its_sources_alias_becomes_a_struct,
    go_stdlib_named_local_call_drops_its_method_once_its_sources_struct_becomes_an_outside_alias,
    go_stdlib_named_local_call_keeps_its_method_once_its_sources_alias_names_another_project_type,
    go_receiver_keeps_its_packages_method_once_its_type_file_grows_past_the_size_limit,
    go_receiver_keeps_its_packages_method_once_its_type_file_shrinks_under_the_size_limit,
    go_receiver_of_an_unindexed_type_reaches_a_method_its_package_gains,
    go_receiver_of_an_unindexed_type_drops_a_method_its_package_loses,
    go_stdlib_named_local_call_drops_its_method_once_its_sources_dot_imported_alias_names_an_outside_type,
    go_stdlib_named_local_call_reaches_its_method_once_its_sources_dot_imported_alias_names_a_project_type,
    go_stdlib_named_local_call_reaches_its_method_once_its_sources_dot_imported_alias_becomes_a_struct,
    go_stdlib_named_local_call_drops_its_method_once_its_sources_dot_imported_struct_becomes_an_outside_alias,
    go_stdlib_named_local_call_reaches_its_method_once_its_sources_dot_import_moves_to_a_struct,
    go_stdlib_named_local_call_drops_its_method_once_its_sources_dot_import_moves_to_an_outside_alias,
    go_stdlib_named_local_from_a_non_ascii_function_drops_its_method_once_its_source_returns_an_outside_type,
    go_stdlib_named_local_from_a_non_ascii_function_reaches_its_method_once_its_source_returns_a_project_type,
    objc_self_send_follows_a_superclass_change_in_another_file,
    objc_super_send_follows_the_header_of_its_class,
    objc_typed_property_receiver_follows_a_declared_type_change,
    objc_typed_property_receiver_reaches_an_owner_its_type_comes_to_inherit,
    objc_typed_local_reaches_an_inherited_method_past_the_tail_ceiling,
    objc_category_send_reaches_a_system_superclass_category_that_appears,
    objc_namesake_protocol_keeps_its_own_header_when_a_copy_appears,
    php_this_call_follows_an_ancestor_extends_change,
    typescript_line_shift_above_a_function_keeps_namesake_edges_elsewhere,
    php_line_shift_in_a_base_class_keeps_its_callers,
    c_static_function_becomes_visible_with_a_line_added_above,
    php_base_this_call_leaves_a_deeper_subclass_method_once_a_middle_class_is_rebased,
    php_this_call_reaches_a_method_once_a_middle_class_extends_its_class,
    php_this_call_follows_a_trait_use_change_in_an_ancestor,
    php_parent_call_follows_an_import_retarget_in_an_ancestor_file,
    php_this_call_leaves_a_repository_trait_once_the_outside_base_appears,
    php_this_call_leaves_a_method_once_its_trait_becomes_a_class,
    php_this_call_reaches_a_method_once_its_class_becomes_a_trait,
    php_this_call_reaches_a_repository_trait_once_its_imported_base_is_deleted,
    php_untyped_receiver_leaves_a_method_its_class_stops_inheriting,
    php_untyped_receiver_reaches_an_inherited_method_past_the_tail_ceiling,
    php_untyped_receiver_reaches_a_method_its_ancestor_gains_past_the_tail_ceiling,
    php_untyped_receiver_leaves_a_method_a_seed_pushes_past_the_walk_limit,
    php_bare_call_reaches_a_function_that_appears,
    php_bare_class_name_reaches_a_class_added_to_its_namespace,
    php_namespace_alias_instantiation_reaches_a_class_that_appears,
    php_qualified_static_call_leaves_a_class_moved_to_another_namespace,
    php_qualified_static_call_reaches_a_class_that_appears_past_the_tail_ceiling,
    php_qualified_static_call_reaches_a_method_its_class_gains_past_the_tail_ceiling,
    php_function_called_from_the_global_namespace_reaches_it_once_it_appears,
    php_call_in_another_case_reaches_a_function_that_appears,
    pascal_call_in_another_case_reaches_a_function_that_appears,
    lua_function_made_local_leaves_its_callers_in_another_file,
    lua_local_function_made_global_reaches_its_callers_in_another_file,
    lua_alias_reaches_a_member_its_module_starts_exporting,
    lua_alias_through_a_file_literal_reaches_a_new_export,
    lua_alias_reaches_a_member_re_exported_from_a_module_two_away,
    lua_alias_reaches_a_member_of_a_module_that_appears,
    lua_alias_of_a_library_function_reaches_the_patch_that_appears,
    lua_alias_of_a_library_function_leaves_the_patch_once_a_second_appears,
    lua_alias_through_a_module_reaches_the_library_patch_that_appears,
    lua_alias_through_a_changed_module_reaches_the_library_patch_that_appears,
    lua_alias_of_a_host_table_member_reaches_the_method_that_appears,
    lua_alias_through_a_commented_spread_or_multi_target_require_reaches_a_new_export,
    lua_alias_reaches_a_new_export_through_a_middle_module_edited_in_the_same_sync,
    lua_the_first_of_two_local_namesakes_made_global_reaches_its_callers_in_another_file,
    lua_alias_follows_the_first_of_two_same_named_aliases_after_they_swap,
    r_test_file_variable_stays_out_of_another_test_that_calls_its_name,
    r_test_variable_moved_to_a_helper_reaches_the_other_tests,
    r_base_named_binding_whose_line_gains_a_function_reaches_its_callers,
    r_base_named_binding_whose_line_loses_its_function_leaves_its_callers,
    r_bare_call_stays_off_an_objects_method_that_appears,
    dart_bare_call_reaches_a_method_of_a_base_its_superclass_starts_to_extend,
    dart_bare_call_leaves_a_method_of_a_base_its_superclass_stops_extending,
    dart_bare_call_reaches_an_extension_member_once_it_is_on_the_callers_base,
    dart_value_call_named_like_a_constructor_reaches_an_added_extension_member,
    dart_value_call_named_like_a_constructor_leaves_a_removed_extension_member,
    dart_bare_call_reaches_an_extension_member_once_its_superclass_extends_the_on_type,
    dart_bare_call_reaches_a_member_whose_base_its_superclass_brings_nearer,
    dart_bare_call_leaves_a_member_pushed_past_the_walk_limit,
    dart_core_method_call_leaves_an_extension_moved_to_another_type,
    dart_bare_call_leaves_an_extension_member_once_the_extension_is_unnamed,
    dart_core_method_call_reaches_an_extension_moved_onto_its_type_past_the_tail_ceiling,
    dart_export_show_gains_a_name_an_unchanged_importer_calls,
    dart_export_hide_drops_a_name_an_unchanged_importer_calls,
    dart_part_joins_its_library_and_shadows_an_imported_name,
    dart_part_joins_its_library_and_lends_it_a_private_name,
    dart_part_leaves_its_library_with_its_private_name,
    dart_part_moves_to_another_library_with_its_private_name,
    dart_private_method_leaves_a_call_through_a_receiver_with_its_part,
    dart_library_renamed_away_leaves_its_unchanged_parts_private_call,
    dart_part_dropped_with_a_private_mixin_leaves_a_staying_parts_inherited_call,
    dart_part_listed_with_a_private_mixin_gives_a_staying_part_its_inherited_call,
    dart_part_dropped_with_a_private_mixin_leaves_an_importers_inherited_call,
    dart_part_listed_with_a_private_mixin_gives_an_importer_its_inherited_call,
    dart_part_dropped_with_a_private_mixin_under_a_pubspec_leaves_its_inherited_calls,
    dart_part_listed_with_a_private_mixin_under_a_pubspec_gives_its_inherited_calls,
    dart_part_dropped_with_a_private_superclass_leaves_the_calls_it_lent,
    dart_part_listed_with_a_private_superclass_lends_the_calls,
    dart_part_dropped_with_a_private_superclass_under_a_pubspec_leaves_the_calls_it_lent,
    dart_part_moved_with_a_private_superclass_leaves_the_calls_it_lent,
    dart_part_moved_back_with_a_private_superclass_lends_the_calls,
    dart_subclass_part_moved_from_its_private_superclass_leaves_the_inherited_calls,
    dart_subclass_part_moved_back_to_its_private_superclass_reaches_the_inherited_calls,
    dart_typedef_follows_its_aliased_type,
    dart_typedef_reaches_an_aliased_class_that_appears,
    dart_named_primary_constructor_appears_for_an_unchanged_call,
    dart_library_import_reaches_its_unchanged_part,
    dart_library_import_leaves_its_unchanged_part,
    dart_import_prefix_swap_moves_an_unchanged_parts_type,
    dart_library_name_brings_in_an_unchanged_part,
    dart_library_of_an_unchanged_part_appears,
    dart_same_named_package_gains_its_first_dart_file,
    dart_delete_a_part_that_shadowed_an_imported_name,
    dart_unnamed_extension_reaches_a_part_once_its_file_joins_the_library,
    dart_import_of_an_added_library_past_the_import_key_ceiling,
    dart_two_barrels_trade_an_exported_name,
    dart_library_directives_move_down_a_line,
    dart_hidden_base_type_leaves_a_call_on_its_subclass,
    dart_shown_base_type_brings_its_method_to_a_call_on_its_subclass_past_the_tail_ceiling,
    dart_library_import_brings_a_base_method_to_a_call_on_its_parts_subclass,
    dart_getter_read_reaches_a_getter_its_type_gains,
    dart_getter_read_reaches_a_getter_its_type_gains_past_the_tail_ceiling,
    dart_getter_read_leaves_a_getter_its_type_drops,
    dart_getter_read_through_an_inherited_field_follows_its_retyping,
    dart_getter_read_follows_its_receiver_types_new_base,
    dart_call_on_an_enum_reaches_a_member_an_added_extension_brings,
    dart_call_on_an_enum_reaches_a_member_an_added_extension_brings_past_the_tail_ceiling,
    dart_getter_read_reaches_a_getter_an_added_extension_brings_past_the_tail_ceiling,
    dart_call_through_a_type_reaches_the_static_constant_it_gains,
    dart_call_through_a_type_reaches_the_static_constant_it_gains_past_the_tail_ceiling,
    dart_initializer_calls_reach_a_function_added_in_another_file,
    dart_field_and_extension_types_reach_a_type_added_in_another_file,
    dart_getter_read_through_a_deleted_type_links_nothing,
    dart_getter_read_through_a_type_that_appears_reaches_its_base,
    dart_call_through_a_type_that_appears_reaches_its_member_past_the_tail_ceiling,
    dart_getter_read_through_an_inherited_field_follows_its_types_new_base,
    dart_getter_read_leaves_a_base_of_its_own_file_its_receivers_type_stops_extending,
    dart_getter_read_through_a_field_its_class_inherits_from_a_new_base,
    dart_getter_read_reaches_a_getter_an_existing_extension_gains_past_the_tail_ceiling,
    dart_chain_link_follows_a_return_type_retyped_in_another_file,
    dart_chain_link_follows_a_top_level_functions_return_type,
    dart_chain_link_follows_a_static_constants_initializer,
    dart_chain_link_follows_the_end_of_a_long_top_level_initializer,
    dart_chain_link_after_a_universal_extension_it_gains,
    dart_chain_link_leaves_a_method_that_becomes_a_setter,
    dart_chain_link_follows_a_methods_own_type_parameters,
    dart_chain_link_through_fields_of_a_call_result_follows_a_retyping,
    dart_chain_link_through_a_local_follows_its_initializers_return_type,
    dart_chain_link_follows_a_retyped_call_method,
    dart_chain_link_through_a_constant_follows_the_function_its_initializer_calls,
    dart_chain_link_through_a_field_initializer_follows_the_function_it_calls,
    dart_chain_link_after_an_extension_getter_its_receiver_gains,
    dart_chain_link_leaves_a_member_a_base_of_an_inner_type_drops,
    dart_chain_link_after_a_universal_extension_it_gains_past_the_tail_ceiling,
    dart_chain_link_follows_a_class_head_that_stops_declaring_a_type_parameter,
    dart_chain_link_through_a_local_of_a_deleted_type_links_nothing,
    dart_chain_link_reaches_an_unnamed_extension_once_its_file_joins_the_library,
    dart_chain_link_in_a_type_follows_a_base_its_base_gains,
    dart_chain_link_leaves_an_extension_that_moves_to_another_type,
    dart_chain_link_through_a_constant_an_extension_types_leaves_with_it,
    dart_chain_link_through_a_function_typed_by_a_class_whose_head_changes,
    dart_chain_link_through_a_static_constant_follows_a_part_joining_its_library,
    dart_chain_link_headed_by_a_local_follows_a_type_of_its_name,
    dart_chain_link_reads_a_field_its_type_gains_through_a_base,
    dart_chain_link_reaches_an_extension_on_a_base_its_type_gains,
    dart_chain_link_reaches_an_extension_on_any_type_once_its_type_comes,
    dart_parameter_call_links_nothing_when_a_namesake_appears,
    dart_handler_parameter_call_links_nothing_when_its_base_gains_the_method,
    dart_local_function_call_keeps_its_local_when_a_namesake_appears,
    dart_call_through_a_type_reaches_a_const_constructor_it_gains,
    dart_bare_call_leaves_a_method_that_becomes_a_constructor,
    dart_bare_call_reaches_a_constructor_that_becomes_a_method,
    dart_call_through_a_type_reaches_a_factory_added_below_a_getter_of_its_name,
    dart_prefixed_call_reaches_a_name_its_barrel_starts_to_show,
    dart_prefixed_call_leaves_a_name_its_barrel_stops_showing,
    dart_prefixed_call_in_a_part_follows_a_prefix_its_library_gains,
    dart_chain_through_a_prefix_reaches_the_member_its_type_gains,
    dart_annotation_reaches_a_constant_its_imported_library_gains,
    dart_prefixed_call_reaches_a_function_its_library_gains_past_the_tail_ceiling,
    dart_prefixed_call_reaches_a_name_its_barrel_starts_to_show_past_the_tail_ceiling,
    dart_pubspec_rename_strands_a_package_import,
    dart_pubspec_path_dependency_picks_a_same_named_package,
    dart_pubspec_overrides_path_dependency_picks_a_same_named_package,
    dart_ignored_pubspec_overrides_path_dependency_picks_a_same_named_package,
    dart_pubspec_appears_and_its_folder_becomes_a_package,
    dart_pubspec_deleted_strands_a_package_import,
    php_call_in_another_case_leaves_a_function_once_a_namesake_in_another_case_appears,
    php_function_called_in_another_case_from_the_global_namespace_reaches_it_once_it_appears,
    php_inherited_static_call_follows_a_class_head_spread_past_its_third_line,
    python_inherited_classmethod_follows_a_base_change_in_another_file,
    python_inherited_classmethod_follows_a_base_change_beside_its_old_target,
    java_inherited_static_call_follows_a_base_change_in_another_file,
    csharp_inherited_static_call_follows_a_base_change_in_another_file,
    swift_inherited_class_method_follows_a_base_change_in_another_file,
    ruby_class_method_follows_a_base_change_in_another_file,
    kotlin_class_name_call_follows_a_base_change_in_another_file,
    dart_class_name_call_reaches_no_inherited_static_member,
    scala_object_call_follows_a_base_change_in_another_file,
    objc_class_message_follows_a_base_change_in_another_file,
    pascal_class_function_call_follows_a_base_change_in_another_file,
    python_base_class_changes_enclosing_call,
    python_base_class_gained_moves_enclosing_call,
    python_base_import_change_moves_enclosing_call,
    java_extends_changes_enclosing_call,
    java_extends_gained_moves_enclosing_call,
    python_enclosing_call_past_the_ceiling_follows_a_gained_base,
    python_enclosing_call_past_the_ceiling_loses_a_removed_base,
    python_enclosing_calls_past_the_tail_ceiling_follow_a_gained_base,
    python_enclosing_calls_past_the_tail_ceiling_lose_a_removed_base,
    python_enclosing_calls_past_the_site_limit_follow_a_gained_base,
    python_enclosing_calls_past_the_site_limit_lose_a_removed_base,
    python_enclosing_calls_in_two_files_follow_a_gained_base,
    python_enclosing_calls_in_two_files_lose_a_removed_base,
    scala_supertype_added_moves_a_nested_bare_call_to_the_outer_class,
    scala_supertype_removed_leaves_a_nested_bare_call_to_the_ranking,
    java_supertypes_added_move_nested_bare_calls_to_the_outer_class,
    java_supertypes_removed_leave_nested_bare_calls_to_the_ranking,
    python_base_added_breaks_the_mro_of_a_self_call,
    python_base_removed_restores_the_mro_of_a_self_call,
    typescript_base_added_takes_a_this_call_past_the_walks_budget,
    typescript_base_removed_brings_a_this_call_back_within_the_walks_budget,
    typescript_property_member_gained_through_implements,
    typescript_property_member_lost_through_implements,
    typescript_property_member_gained_through_an_aliased_base,
    typescript_property_member_lost_through_an_aliased_base,
    python_nested_class_member_gained_through_an_aliased_base,
    python_nested_class_member_lost_through_an_aliased_base,
    python_enclosing_call_past_the_ceiling_follows_a_base_gained_through_an_alias,
    python_enclosing_call_past_the_ceiling_loses_a_base_removed_through_an_alias,
    python_enclosing_calls_past_the_tail_ceiling_follow_a_base_gained_through_an_alias,
    python_enclosing_calls_past_the_tail_ceiling_lose_a_base_removed_through_an_alias,
    python_self_call_ordered_once_a_base_past_the_walks_levels_goes,
    python_self_call_back_to_the_ranking_once_a_base_past_the_walks_levels_comes,
    python_self_call_below_an_aliased_base_whose_head_breaks_the_order,
    python_self_call_below_an_aliased_base_whose_head_restores_the_order,
    python_self_call_below_a_plain_base_whose_head_breaks_the_order,
    python_self_call_below_a_plain_base_whose_head_restores_the_order,
    python_self_call_regains_its_order_when_an_aliased_base_is_removed,
    typescript_this_call_below_an_aliased_base_goes_past_the_walks_budget,
    typescript_this_call_below_an_aliased_base_comes_back_within_the_walks_budget,
    java_anonymous_class_bare_call_stops_once_its_supertype_is_renamed,
    java_anonymous_class_bare_call_walks_on_once_its_supertype_is_named_again,
    python_self_call_loses_its_order_when_a_reexport_moves_a_base,
    python_self_call_regains_its_order_when_a_reexport_moves_a_base_back,
    python_self_call_loses_its_order_when_a_reexport_moves_a_base_beside_a_seed_of_the_same_name,
    python_self_call_regains_its_order_when_a_reexport_moves_a_base_back_beside_a_seed_of_the_same_name,
    python_self_call_ordered_once_a_bare_base_past_the_walks_levels_goes,
    python_self_call_back_to_the_ranking_once_a_bare_base_past_the_walks_levels_comes,
    python_self_call_ordered_once_the_class_past_the_walks_levels_is_renamed,
    python_self_call_back_to_the_ranking_once_the_class_past_the_walks_levels_is_named_again,
    python_self_call_keeps_the_ranking_when_the_class_past_the_walks_levels_gains_a_base,
    python_self_call_keeps_the_ranking_when_the_class_past_the_walks_levels_loses_its_base,
    python_self_call_keeps_the_ranking_when_the_class_past_the_walks_levels_swaps_its_bases,
    python_self_call_keeps_the_ranking_when_the_class_past_the_walks_levels_swaps_its_bases_back,
    python_self_call_keeps_the_ranking_when_the_walks_last_level_names_another_base,
    python_self_call_keeps_the_ranking_when_the_walks_last_level_names_its_first_base_again,
    python_self_call_follows_two_aliases_swapped_at_the_walks_last_level,
    python_self_call_follows_two_aliases_swapped_back_at_the_walks_last_level,
    python_self_call_follows_a_head_reordered_at_the_walks_last_level,
    python_self_call_follows_two_aliases_swapped_in_the_bases_file,
    python_self_call_follows_two_aliases_swapped_back_in_the_bases_file,
    python_self_call_follows_a_bases_head_reordered,
    typescript_this_call_follows_two_aliases_swapped_in_the_bases_file,
    typescript_this_call_follows_two_aliases_swapped_back_in_the_bases_file,
    typescript_this_call_follows_a_barrel_swapping_the_names_an_interface_extends,
    typescript_this_call_follows_a_barrel_swapping_back_the_names_an_interface_extends,
    typescript_this_call_follows_a_barrel_swapping_the_names_a_class_implements,
    typescript_this_call_follows_a_barrel_swapping_back_the_names_a_class_implements,
    typescript_this_call_follows_a_barrel_swapping_the_names_with_the_second_targets_file_edited,
    typescript_this_call_follows_a_barrel_swapping_back_the_names_with_the_second_targets_file_edited,
    typescript_this_call_follows_a_barrel_moving_a_name_whose_files_also_changed,
    typescript_this_call_follows_a_barrel_moving_back_a_name_whose_files_also_changed,
    typescript_this_call_follows_a_barrel_moving_the_name_an_interface_extends,
    typescript_this_call_follows_a_barrel_moving_a_name_beside_a_seed_of_the_same_name,
    typescript_this_call_follows_a_barrel_moving_back_a_name_beside_a_seed_of_the_same_name,
    typescript_this_call_follows_a_barrel_swapping_the_names_beside_a_seed_of_the_same_name,
    typescript_this_call_follows_a_barrel_swapping_back_the_names_beside_a_seed_of_the_same_name,
    typescript_static_call_through_an_imported_subclass_reads_no_head,
    typescript_interface_gains_an_extends_moves_a_typed_call,
    typescript_interface_loses_its_extends_drops_a_typed_call,
    typescript_typed_call_follows_two_aliases_swapped_in_the_bases_file,
    typescript_typed_call_follows_two_aliases_swapped_back_in_the_bases_file,
    typescript_interface_gains_an_extends_moves_a_typed_call_past_the_tail_ceiling,
    typescript_generic_class_head_changes_its_base,
    javascript_subclass_base_renamed,
    typescript_parameterized_implements_of_an_added_file,
    typescript_abstract_method_added,
    javascript_base_gains_a_static_namesake,
    javascript_member_becomes_static,
    javascript_middle_class_gains_the_method_a_super_call_names,
    javascript_middle_class_import_moves_a_super_call,
    javascript_middle_class_loses_its_parent_drops_a_super_call,
    javascript_grandparent_method_becomes_static_drops_a_super_call,
    typescript_class_expression_renamed,
    typescript_class_becomes_a_class_expression,
    typescript_class_expression_becomes_a_class,
    javascript_commonjs_class_expression_stops_being_exported,
    tsx_base_method_added,
    typescript_middle_interface_import_moves_a_typed_call,
    typescript_middle_class_import_moves_a_typed_call,
    typescript_middle_interface_import_moves_a_typed_call_two_levels_down,
    typescript_middle_interface_import_removed_drops_a_typed_call,
    typescript_middle_class_implements_import_moves_a_typed_call,
    typescript_middle_interface_import_moves_a_typed_call_past_the_tail_ceiling,
    typescript_middle_class_barrel_moves_a_typed_call,
    typescript_middle_interface_barrel_moves_a_typed_call,
    typescript_middle_interface_star_barrel_moves_a_typed_call,
    typescript_middle_class_barrel_two_levels_up_moves_a_typed_call,
    typescript_middle_class_barrel_appears_and_moves_a_typed_call,
    typescript_middle_interface_barrel_appears_and_moves_a_typed_call,
    javascript_middle_class_barrel_appears_and_moves_a_call,
    typescript_middle_class_module_ahead_of_its_folder_moves_a_typed_call,
    javascript_imported_value_file_declares_its_type_as_a_function,
    javascript_imported_value_file_exports_its_type_as_a_function,
    javascript_imported_value_file_type_import_answered_by_a_new_barrel,
    javascript_imported_value_type_import_answered_by_the_call_file,
    javascript_imported_value_type_module_ahead_of_its_folder_names_the_call_file,
    javascript_awaited_value_type_import_moves,
    typescript_imported_value_file_type_import_answered_by_a_new_barrel,
    typescript_imported_value_type_module_ahead_of_its_folder_names_another_class,
    typescript_imported_value_type_import_answered_by_the_call_file,
    tsx_imported_value_file_type_import_answered_by_a_new_barrel,
    typescript_awaited_value_type_import_moves,
    typescript_awaited_value_type_barrel_moves,
    typescript_same_file_factory_awaited_value_follows_its_barrel,
    typescript_same_file_factory_awaited_value_type_import_answered_by_a_new_barrel,
    typescript_same_file_factory_awaited_value_type_module_ahead_of_its_folder,
    typescript_same_file_factory_awaited_value_type_changes_its_base,
    python_inherited_classmethod_leaves_a_deleted_base,
    python_inherited_classmethod_follows_a_middle_class_base_change,
    python_inherited_classmethod_leaves_a_base_pushed_past_five_levels,
    python_parked_class_method_reaches_a_base_its_middle_class_gains,
    python_inherited_classmethod_follows_a_base_two_levels_above_the_changed_head,
    python_multiline_base_second_line_changes,
    python_multiline_base_of_a_base_second_line_changes,
    python_pep695_params_change,
    python_pep695_params_of_a_base_change,
    python_type_argument_only_changes,
    python_type_argument_of_a_base_only_changes,
    python_factory_base_changes,
    python_factory_base_of_a_base_changes,
    python_multiline_base_gains_a_base_past_tail_ceiling,
    typescript_value_reader_body_edit,
    astro_frontmatter_call_body_edit,
    go_value_initializer_body_edit,
    cpp_scoped_read_body_edit,
    java_static_field_read_body_edit,
    ruby_class_constant_reader_body_edit,
    kotlin_object_constant_reader_body_edit,
    cpp_qualified_call_body_edit,
    vue_component_template_edit,
    liquid_snippet_body_edit,
    luau_module_function_body_edit,
    vue_script_function_body_edit,
    svelte_instance_script_call_edit,
    ruby_receiver_call_body_edit,
    objc_implementation_body_edit,
    c_lone_macro_line_added_below_an_include,
    c_lone_macro_line_removed_below_an_include,
    c_if_group_opens_around_an_else_arm,
    c_if_group_around_an_else_arm_goes,
    c_statement_macro_block_body_edit,
    objc_lone_macro_header_body_edit,
    objc_lone_macro_lines_added_around_a_header,
    objc_lone_macro_lines_removed_around_a_header,
    objc_ns_enum_renamed,
    objc_super_send_follows_the_superclass_of_a_class_an_attribute_macro_opens,
    objc_super_send_reaches_a_method_once_a_class_an_attribute_macro_opens_derives_its_owner,
    gdscript_autoload_method_body_edit,
    typescript_rename_an_imported_function,
    javascript_rename_a_function_used_by_import_and_require,
    cpp_rename_a_member_function,
    csharp_rename_a_called_method,
    svelte_rename_an_imported_function,
    pascal_rename_a_unit_function,
    pascal_routine_body_gains_a_call,
    pascal_routine_body_loses_a_call,
    pascal_conditional_after_a_header_changes_shape,
    pascal_implementation_of_a_declared_routine_appears,
    pascal_implementation_only_routine_is_renamed,
    pascal_class_head_changes_its_parent,
    scala_rename_a_called_method,
    terraform_rename_a_variable,
    erlang_rename_a_remotely_called_function,
    erlang_imported_call_reaches_a_function_its_module_gains,
    erlang_bare_call_reaches_a_function_its_header_gains,
    erlang_imported_call_reaches_a_function_its_module_gains_past_the_tail_ceiling,
    mybatis_rename_an_included_fragment,
    typescript_delete_an_imported_module,
    rust_delete_a_used_module,
    rust_glob_module_gains_an_item,
    rust_out_of_scope_namesake_appears,
    rust_prelude_name_ignores_a_project_namesake_that_appears,
    rust_glob_variant_leaves_when_its_enum_is_renamed,
    rust_variant_path_reaches_the_enum_once_it_declares_the_variant,
    rust_variant_path_leaves_the_enum_when_the_variant_is_renamed,
    rust_outside_type_receiver_reaches_a_type_the_project_gains,
    rust_outside_type_receiver_leaves_when_the_project_type_is_renamed,
    rust_alias_receiver_reaches_a_method_once_the_alias_appears,
    rust_alias_receiver_leaves_the_method_when_the_alias_goes,
    rust_cargo_dependency_appears,
    rust_cargo_dependency_leaves,
    rust_workspace_member_becomes_a_project_crate,
    rust_first_source_under_a_nested_manifest_makes_its_crate_the_projects,
    rust_last_source_under_a_nested_manifest_leaves_its_crate_outside,
    dart_delete_an_imported_library,
    astro_delete_an_imported_module,
    lua_delete_a_required_module,
    nix_delete_an_imported_file,
    python_move_an_imported_module_away,
    typescript_change_a_superclass,
    java_change_a_superclass_and_interface,
    java_bare_call_follows_a_base_change_in_another_file,
    java_enum_constant_body_edit,
    java_lombok_data_appears_on_a_class,
    java_lombok_hand_written_getter_replaces_the_generated_one,
    java_lombok_field_removal_drops_its_accessor,
    kotlin_enum_entry_body_edit,
    kotlin_bare_call_follows_a_base_change_in_another_file,
    kotlin_receiver_type_appears_in_another_file,
    kotlin_lambda_receiver_changes_in_another_file,
    kotlin_import_package_appears_in_the_project,
    kotlin_gradle_script_owner_becomes_a_project_class,
    kotlin_platform_ancestry_chain_follows_a_project_head_change,
    kotlin_base_body_edit_keeps_a_bare_call,
    kotlin_batch_rewrites_a_base_and_a_middle_type,
    kotlin_lambda_receiver_changes_through_a_typealias,
    kotlin_gradle_script_follows_a_project_head_change,
    kotlin_infix_function_appears_in_another_file,
    kotlin_number_bitwise_extension_appears_in_another_file,
    kotlin_when_guard_keeps_the_class_around_it,
    kotlin_file_ends_in_an_annotation_without_a_newline,
    kotlin_file_ending_in_an_annotation_is_restored,
    kotlin_one_line_body_split,
    kotlin_one_line_body_joined,
    kotlin_one_line_body_split_and_joined,
    kotlin_one_line_enum_entry_bodies_split_and_joined,
    kotlin_property_initializer_becomes_a_backing_field,
    kotlin_backing_field_becomes_a_property_initializer,
    kotlin_multi_dollar_literal_template_appears,
    kotlin_multi_dollar_literal_template_goes,
    java_nested_type_follows_a_base_change_in_another_file,
    java_nested_type_ignores_an_added_namesake,
    java_import_package_appears_in_the_project,
    java_import_package_leaves_the_project,
    java_import_package_is_renamed_away,
    java_bare_call_follows_a_same_named_head_in_another_file,
    java_anonymous_class_follows_an_interface_head_change,
    java_head_window_text_moves_a_subclass_bare_call,
    java_batch_rewrites_a_base_and_a_middle_type,
    java_same_named_heads_trade_places_at_the_walk_limit,
    csharp_base_list_gains_an_interface,
    objc_change_a_superclass,
    python_change_a_base_class,
    php_change_a_parent_class,
    go_change_an_embedded_struct,
    dart_change_a_mixin,
    scala_change_a_parent_trait,
    scala_bare_call_follows_a_base_change_in_another_file,
    scala_imported_package_object_changes_its_supertype,
    scala_package_object_is_renamed_under_its_members,
    scala_chain_link_type_changes_its_package,
    scala_member_val_becomes_block_local,
    scala_function_becomes_an_extension_method,
    scala_type_reference_follows_a_namesake_head_in_another_file,
    scala_package_object_takes_an_imported_name,
    scala_chain_link_type_moves_into_the_named_package,
    scala_block_local_val_becomes_a_member,
    scala_base_body_edit_keeps_a_bare_call,
    scala_batch_rewrites_a_base_and_a_middle_type,
    scala_same_named_vals_trade_block_and_member_states,
    scala_holder_change_reaches_past_the_tail_ceiling,
    scala_package_object_supertype_head_changes_in_another_file,
    csharp_global_using_appears_for_its_project,
    csharp_global_using_leaves_its_project,
    csharp_csproj_using_appears,
    csharp_partial_part_gains_a_base,
    csharp_middle_type_drops_its_base,
    csharp_nested_owner_becomes_a_namespace,
    csharp_type_moves_into_an_imported_namespace,
    csharp_type_position_ignores_an_added_property,
    csharp_bare_call_follows_a_base_change_in_another_file,
    csharp_bare_call_follows_a_long_head_in_another_file,
    csharp_global_using_static_appears,
    csharp_global_using_static_leaves,
    csharp_csproj_static_using_appears,
    csharp_props_using_appears,
    csharp_implicit_usings_turn_on,
    csharp_new_csproj_hides_another_projects_global_using,
    csharp_deleted_csproj_lets_another_projects_global_using_in,
    csharp_renamed_project_file_keeps_its_using,
    csharp_upper_case_files_read_their_project_file,
    csharp_bare_name_ignores_an_added_property,
    csharp_inherited_member_type_changes_in_another_file,
    csharp_inherited_member_body_edit,
    java_inherited_field_type_changes_in_another_file,
    kotlin_inherited_property_type_changes_in_another_file,
    csharp_middle_type_argument_changes_in_another_file,
    java_type_parameter_bound_changes_in_another_file,
    csharp_accessor_body_call_of_an_added_class,
    csharp_field_initializer_body_edit,
    csharp_target_typed_new_of_an_added_class,
    csharp_type_position_ignores_an_added_constant,
    ruby_bare_call_follows_a_mixin_added_in_another_file,
    ruby_bare_call_follows_a_superclass_change_in_another_file,
    ruby_mixin_resolves_to_a_nearer_module_that_appears,
    ruby_bare_call_ignores_an_added_unrelated_method,
    ruby_untyped_receiver_ignores_a_lone_added_method,
    ruby_ancestor_method_body_edit,
    solidity_change_a_base_contract,
    solidity_bare_call_reaches_a_function_its_chain_comes_to_inherit,
    solidity_bare_call_leaves_a_function_its_chain_stops_inheriting,
    solidity_bare_call_follows_a_namesake_base_that_appears,
    cfml_change_a_base_component,
    cfml_dotted_extends_of_an_added_component,
    cfml_dotted_extends_takes_a_better_corroborated_component,
    cfml_relative_extends_of_an_added_component,
    cfml_typed_receiver_reaches_a_method_its_type_gains,
    cfml_typed_receiver_namesake_appears,
    cfml_typed_receiver_namesake_leaves,
    cfml_typed_receiver_namesake_leaves_past_the_tail_ceiling,
    cfml_typed_receiver_takes_a_better_corroborated_namesake,
    cfml_script_tag_method_body_edit,
    cfml_query_body_in_a_wrapped_method_edit,
    cfml_script_tag_body_nested_past_the_depth_limit_drops_the_file,
    cfml_query_body_nested_past_the_depth_limit_drops_the_file,
    cfml_implements_an_added_interface_tag,
    cfml_bare_call_follows_an_extends_change_in_another_file,
    cfml_bare_extends_takes_a_component_that_appears_beside_it,
    cfml_bare_call_ignores_an_added_built_in_namesake,
    cfml_untyped_receiver_ignores_a_lone_added_method,
    cfml_receiver_named_after_an_added_component,
    cfml_inherited_method_body_edit,
    python_add_a_same_named_competitor,
    arkts_add_a_same_named_competitor,
    kotlin_add_a_same_named_competitor,
    ruby_add_a_same_named_competitor,
    php_add_a_same_named_competitor,
    php_use_of_a_namespace_gains_a_same_named_import_elsewhere,
    tsx_catch_all_alias_ignores_a_same_named_project_component,
    typescript_config_toml_excludes_a_competitor,
    python_root_gitignore_hides_a_competitor,
    python_repository_exclude_hides_a_competitor,
    lua_extension_override_appears_in_codegraph_json,
    lua_loader_functions_appear_in_config_toml,
    lua_loader_function_leaves_config_toml,
    lua_loader_functions_appear_in_codegraph_json,
    luau_loader_functions_appear_in_config_toml,
    lua_module_roots_change_moves_a_require_and_the_calls_through_it,
    typescript_tsconfig_paths_alias_appears,
    typescript_tsconfig_near_the_read_limit_replaced_with_its_size_and_mtime_kept,
    typescript_react_dependency_appears_in_package_json,
    javascript_jsconfig_paths_alias_appears,
    typescript_tsconfig_paths_alias_disappears,
    typescript_tsconfig_overlapping_wildcard_import_appears,
    typescript_tsconfig_overlapping_wildcard_import_disappears,
    typescript_tsconfig_extends_target_appears,
    typescript_tsconfig_gains_an_option_no_alias_reader_reads,
    typescript_tsconfig_gains_comments_and_whitespace,
    typescript_jsonc_tsconfig_gains_an_option_no_alias_reader_reads,
    typescript_tsconfig_paths_come_to_reach_the_module,
    typescript_tsconfig_paths_stop_reaching_the_module,
    typescript_tsconfig_base_url_comes_to_reach_the_module,
    typescript_tsconfig_base_url_stops_reaching_the_module,
    typescript_tsconfig_extends_comes_to_name_the_reaching_config,
    typescript_tsconfig_extends_stops_naming_the_reaching_config,
    typescript_extended_config_paths_come_to_reach_the_module,
    typescript_extended_config_paths_stop_reaching_the_module,
    typescript_tsconfig_stops_parsing,
    typescript_tsconfig_starts_parsing,
    typescript_unparseable_tsconfig_is_edited,
    typescript_tsconfig_gains_a_byte_order_mark,
    typescript_tsconfig_loses_its_byte_order_mark,
    typescript_paths_retarget_moves_a_barrel_source,
    typescript_app_tsconfig_paths_appear,
    typescript_app_tsconfig_paths_retarget_to_the_root,
    typescript_app_tsconfig_is_deleted,
    javascript_app_jsconfig_paths_appear,
    typescript_react_dependency_leaves_package_json,
    typescript_react_dependency_appears_in_an_app_package_json,
    typescript_react_dependency_appears_above_no_script,
    typescript_react_dependency_beside_an_added_script,
    typescript_nestjs_bootstrap_sets_a_global_prefix,
    typescript_nestjs_bootstrap_drops_its_global_prefix,
    typescript_nestjs_e2e_spec_sets_a_global_prefix,
    typescript_nestjs_router_module_registration_is_removed,
    typescript_nestjs_provider_beside_its_controller_appears,
    javascript_express_mount_appears,
    javascript_express_mount_is_removed,
    javascript_express_mount_prefix_changes,
    javascript_express_second_mount_of_a_router_appears,
    javascript_express_mounted_handler_body_edit,
    javascript_express_dependency_appears_in_package_json,
    javascript_express_routes_file_appears_without_a_dependency,
    javascript_express_second_middleware_appears_in_the_file,
    javascript_express_second_middleware_is_removed_from_the_file,
    javascript_express_controller_method_gains_a_candidate,
    javascript_express_controller_method_loses_a_candidate,
    javascript_express_service_method_gains_a_candidate,
    javascript_express_service_method_loses_a_candidate,
    javascript_express_x_middleware_declaration_appears,
    javascript_express_x_middleware_declaration_is_removed,
    javascript_express_controller_object_appears,
    javascript_express_controller_object_is_deleted,
    astro_page_appears,
    typescript_astro_endpoint_verb_changes,
    typescript_astro_dependency_leaves_package_json,
    astro_second_component_appears_in_the_directory,
    astro_second_component_leaves_the_directory,
    astro_global_member_namesakes_appear,
    astro_global_member_namesakes_leave,
    python_django_requirement_appears,
    python_django_requirement_leaves,
    python_django_manage_py_appears,
    python_django_manage_py_is_deleted,
    python_django_urlconf_gains_a_path,
    python_django_urlconf_loses_a_path,
    python_django_included_urlconf_is_deleted,
    python_django_included_urlconf_reappears,
    python_flask_dependency_appears_in_pipfile,
    python_flask_dependency_leaves_pipfile,
    python_flask_url_rule_appears,
    python_flask_url_rule_is_removed,
    python_flask_register_view_gains_a_path,
    python_fastapi_dependency_appears_in_pyproject,
    python_fastapi_dependency_leaves_pyproject,
    python_fastapi_mount_gains_a_prefix,
    python_fastapi_mount_loses_its_prefix,
    python_fastapi_mount_prefix_changes,
    python_fastapi_mount_prefix_becomes_computed,
    python_fastapi_second_mount_of_a_router_appears,
    python_fastapi_second_mount_of_a_router_is_deleted,
    python_fastapi_router_prefix_changes,
    python_fastapi_alias_import_mount_appears,
    python_fastapi_alias_import_mount_is_removed,
    python_fastapi_mounted_handler_body_edit,
    python_django_model_gains_a_namesake_in_the_directory,
    python_django_model_loses_its_namesake_in_the_directory,
    python_django_model_gains_a_second_candidate_in_its_tier,
    cpp_exact_match_member_moves_into_caller_class,
    cpp_exact_match_member_moves_out_of_caller_class,
    python_exact_match_copy_file_added,
    python_exact_match_copy_file_removed,
    objc_namesake_of_a_cpp_function_added,
    python_django_model_loses_its_second_candidate,
    python_django_model_moves_into_a_function_body,
    python_django_model_moves_under_tests,
    java_spring_build_gradle_gains_spring_boot,
    java_spring_build_gradle_drops_spring_boot,
    java_spring_pom_gains_springframework,
    java_spring_pom_drops_springframework,
    java_spring_service_annotation_appears,
    java_spring_service_annotation_is_removed,
    java_spring_mapping_path_changes,
    java_spring_class_prefix_changes,
    java_spring_prefix_constant_changes,
    java_spring_config_key_appears,
    java_spring_config_key_is_removed,
    java_spring_config_key_changes_its_relaxed_spelling,
    java_spring_config_key_appears_in_the_base_file_beside_a_profile,
    java_spring_config_key_appears_in_a_profile_file,
    java_spring_config_base_file_is_deleted,
    java_spring_module_gains_its_own_config_key,
    java_spring_module_loses_its_own_config_key,
    java_spring_configuration_properties_gains_a_shorter_key,
    java_spring_configuration_properties_loses_its_shorter_key,
    java_spring_properties_key_is_renamed_to_a_binding,
    java_spring_properties_key_is_renamed_away_from_a_binding,
    java_spring_service_convention_gains_a_second_candidate,
    java_spring_service_convention_loses_its_second_candidate,
    scala_play_build_sbt_gains_play_scala,
    scala_play_build_sbt_drops_play_scala,
    scala_play_application_conf_appears,
    scala_play_application_conf_is_deleted,
    scala_play_routes_file_appears_in_a_subproject,
    scala_play_routes_file_in_a_subproject_is_deleted,
    scala_play_routes_gains_a_line,
    scala_play_routes_loses_a_line,
    scala_play_nearer_controller_appears,
    scala_play_nearer_controller_is_deleted,
    scala_play_action_is_renamed,
    scala_play_action_is_removed,
    scala_play_controller_is_renamed,
    scala_play_controller_is_renamed_back,
    scala_play_routes_file_moves_into_another_project,
    kotlin_play_class_joins_an_existing_action,
    kotlin_play_class_joins_an_action_at_the_same_depth,
    scala_play_parked_routes_reach_an_added_controller_past_the_tail_ceiling,
    java_play_extension_override_brings_a_controller_into_the_jvm,
    java_play_extension_override_takes_a_controller_out_of_the_jvm,
    php_laravel_artisan_appears,
    php_laravel_artisan_is_deleted,
    php_laravel_kernel_appears,
    php_laravel_kernel_is_deleted,
    php_laravel_controller_gains_the_action,
    php_laravel_controller_loses_the_action,
    php_laravel_controller_file_appears,
    php_laravel_controller_file_is_deleted,
    php_laravel_same_named_controller_appears_in_another_controllers_directory,
    php_laravel_same_named_controller_leaves_the_other_controllers_directory,
    php_laravel_resource_gains_a_second_path_match,
    php_laravel_resource_loses_its_second_path_match,
    php_laravel_route_service_provider_gains_a_prefix,
    php_laravel_route_service_provider_loses_its_prefix,
    php_laravel_with_routing_gains_using,
    php_laravel_with_routing_loses_using,
    php_laravel_with_routing_gains_an_api_prefix,
    php_laravel_with_routing_loses_its_api_prefix,
    php_laravel_required_routes_file_appears,
    php_laravel_required_routes_file_is_deleted,
    php_drupal_composer_json_gains_a_drupal_dependency,
    php_drupal_composer_json_drops_its_drupal_dependency,
    php_drupal_info_yml_appears,
    php_drupal_info_yml_is_deleted,
    php_drupal_controller_gains_the_method,
    php_drupal_controller_loses_the_method,
    php_drupal_another_class_gains_the_method,
    php_drupal_another_class_loses_the_method,
    php_drupal_same_named_class_without_the_method_appears,
    php_drupal_same_named_class_with_the_method_appears,
    php_drupal_same_named_class_with_the_method_goes,
    php_drupal_routing_file_gains_a_form_route,
    php_drupal_routing_file_loses_its_form_route,
    php_drupal_route_handler_names_another_method,
    php_drupal_hook_gains_a_second_implementation,
    php_drupal_hook_loses_its_second_implementation,
    php_drupal_hook_definition_appears,
    php_drupal_hook_definition_is_deleted,
    php_drupal_use_import_stays_unresolved_when_its_last_segment_appears,
    ruby_rails_gemfile_gains_rails,
    ruby_rails_gemfile_drops_rails,
    ruby_rails_engine_routes_file_appears,
    ruby_rails_engine_routes_file_is_deleted,
    ruby_rails_controller_file_appears,
    ruby_rails_controller_file_is_deleted,
    ruby_rails_controller_gains_the_action,
    ruby_rails_controller_loses_the_action,
    ruby_rails_controller_class_is_renamed_to_the_routes_controller,
    ruby_rails_controller_class_is_renamed_away_from_the_routes_controller,
    ruby_rails_second_controller_class_appears,
    ruby_rails_second_controller_class_goes,
    ruby_rails_second_class_is_renamed_to_the_routes_controller,
    ruby_rails_second_class_is_renamed_away_from_the_routes_controller,
    ruby_rails_conventional_controller_file_appears_with_only_a_function,
    ruby_rails_conventional_controller_file_with_only_a_function_goes,
    ruby_rails_conventional_controller_file_appears_beside_the_class,
    ruby_rails_conventional_controller_file_goes_beside_the_class,
    ruby_rails_namespaced_controller_file_moves_out_of_its_namespace,
    ruby_rails_namespaced_controller_file_moves_into_its_namespace,
    ruby_rails_own_module_controller_without_the_action_appears,
    ruby_rails_own_module_controller_without_the_action_goes,
    ruby_rails_routes_file_gains_a_route,
    ruby_rails_routes_file_loses_a_route,
    ruby_rails_model_moves_out_of_app_models,
    ruby_rails_model_moves_into_app_models,
    csharp_aspnet_root_startup_appears,
    csharp_aspnet_root_startup_is_deleted,
    csharp_aspnet_excluded_program_gains_a_web_host,
    csharp_aspnet_excluded_program_loses_its_web_host,
    csharp_aspnet_controller_gains_an_action,
    csharp_aspnet_controller_loses_an_action,
    csharp_aspnet_endpoint_constant_changes_its_value,
    csharp_aspnet_endpoint_constant_changes_its_value_back,
    csharp_aspnet_endpoint_constant_is_deleted,
    csharp_aspnet_endpoint_constant_comes_back,
    csharp_aspnet_group_head_file_appears,
    csharp_aspnet_group_head_file_is_deleted,
    csharp_aspnet_group_gains_a_route_prefix,
    csharp_aspnet_group_loses_its_route_prefix,
    csharp_aspnet_base_route_template_changes,
    csharp_aspnet_base_route_template_changes_back,
    csharp_aspnet_base_route_template_is_no_literal,
    csharp_aspnet_base_route_template_is_a_literal_again,
    csharp_aspnet_base_controller_is_deleted,
    csharp_aspnet_base_controller_comes_back,
    csharp_aspnet_controller_changes_base,
    csharp_aspnet_controller_changes_base_back,
    csharp_aspnet_controller_becomes_abstract,
    csharp_aspnet_controller_is_no_longer_abstract,
    csharp_aspnet_service_moves_out_of_services,
    csharp_aspnet_service_moves_into_services,
    razor_aspnet_page_model_beside_the_page_appears,
    razor_aspnet_page_model_beside_the_page_is_deleted,
    csharp_callee_return_type_changes,
    csharp_callee_return_type_changes_back,
    csharp_callee_return_types_come_to_differ,
    csharp_callee_return_types_come_to_agree,
    csharp_null_conditional_rename,
    csharp_null_conditional_rename_back,
    csharp_method_group_target_appears,
    csharp_method_group_target_goes,
    csharp_this_call_target_appears_in_a_base,
    csharp_this_call_target_leaves_a_base,
    csharp_this_call_target_appears_in_a_base_past_the_tail_ceiling,
    csharp_method_group_target_appears_past_the_tail_ceiling,
    csharp_null_conditional_rename_past_the_tail_ceiling,
    csharp_method_group_target_goes_past_the_tail_ceiling,
    csharp_callee_return_type_changes_past_the_tail_ceiling,
    csharp_callee_return_type_changes_back_past_the_tail_ceiling,
    go_receiver_call_reaches_a_method_past_csharp_values_of_its_tail,
    csharp_hiding_property_leaves_past_the_tail_ceiling,
    csharp_hiding_property_appears_past_the_tail_ceiling,
    csharp_derived_method_hides_a_base_property_past_the_tail_ceiling,
    csharp_derived_method_leaves_a_base_property_past_the_tail_ceiling,
    csharp_hiding_event_leaves_past_the_tail_ceiling,
    csharp_hiding_event_appears,
    csharp_base_list_comes_to_reach_a_method_past_the_tail_ceiling,
    csharp_base_list_comes_to_leave_a_method_past_the_tail_ceiling,
    csharp_new_type_reaches_a_method_past_the_tail_ceiling,
    csharp_base_list_comes_to_skip_a_hiding_property_past_the_tail_ceiling,
    csharp_a_base_overload_comes_beside_an_overridden_method,
    csharp_a_base_overload_goes_beside_an_overridden_method,
    csharp_a_base_overload_comes_beside_an_overridden_method_past_the_tail_ceiling,
    csharp_hiding_property_becomes_an_explicit_implementation_past_the_tail_ceiling,
    csharp_explicit_implementation_becomes_a_hiding_property_past_the_tail_ceiling,
    swift_vapor_handler_type_appears,
    swift_vapor_handler_type_is_deleted,
    swift_vapor_handler_overload_gains_the_request,
    swift_vapor_handler_overload_loses_the_request,
    swift_vapor_handler_rival_overload_gains_the_request,
    swift_vapor_handler_rival_overload_loses_the_request,
    swift_vapor_handler_type_gains_the_handler,
    swift_vapor_handler_type_loses_the_handler,
    swift_vapor_extension_gains_its_api_path,
    swift_vapor_extension_loses_its_api_path,
    swift_vapor_handler_moves_into_its_type,
    swift_vapor_handler_moves_into_an_extension,
    swift_vapor_self_handler_extension_appears,
    swift_vapor_self_handler_extension_is_deleted,
    swift_vapor_bare_handler_gains_a_namesake,
    swift_vapor_bare_handler_loses_its_namesake,
    swift_vapor_package_gains_vapor,
    swift_vapor_package_drops_vapor,
    swift_vapor_excluded_package_gains_vapor,
    swift_vapor_excluded_package_drops_vapor,
    swift_vapor_import_appears_in_a_file_that_routes_nothing,
    swift_vapor_import_goes_from_a_file_that_routes_nothing,
    swiftui_import_appears,
    swiftui_import_goes,
    uikit_view_mention_appears,
    uikit_view_mention_goes,
    swift_vapor_closure_call_target_appears,
    swift_vapor_closure_call_target_is_deleted,
    swift_vapor_controller_moves_out_of_controllers,
    swift_vapor_controller_moves_into_controllers,
    swiftui_model_gains_an_extension_beside_it,
    swiftui_model_loses_its_extension,
    swift_vapor_group_prefix_changes,
    rust_workspace_member_gains_a_lib_beside_its_main,
    rust_workspace_member_loses_its_lib_beside_its_main,
    rust_workspace_member_gains_its_crate_root,
    rust_workspace_member_loses_its_crate_root,
    rust_root_module_appears_over_a_workspace_crate,
    rust_root_module_over_a_workspace_crate_is_deleted,
    rust_root_module_shrinks_under_the_size_limit,
    rust_root_module_grows_over_the_size_limit,
    react_native_alias_becomes_ambiguous,
    react_native_alias_stops_being_ambiguous,
    react_native_alias_is_retargeted,
    react_native_alias_is_retargeted_back,
    react_native_extern_shim_drops_its_method,
    react_native_extern_shim_gains_its_method,
    react_native_extern_shim_becomes_a_remap_module,
    react_native_extern_shim_stops_being_a_remap_module,
    react_native_extern_method_moves_out_of_its_class,
    react_native_extern_method_moves_into_its_class,
    react_native_remap_target_appears,
    react_native_remap_target_is_deleted,
    react_native_jvm_method_loses_its_annotation,
    react_native_jvm_method_gains_its_annotation,
    react_native_turbo_spec_drops_a_method,
    react_native_turbo_spec_gains_a_method,
    swift_objc_bridge_target_appears,
    swift_objc_bridge_target_goes,
    swift_objc_bridge_target_gains_a_namesake,
    swift_objc_bridge_target_loses_its_namesake,
    swift_objc_method_is_exposed_on_its_line,
    swift_objc_method_is_hidden_on_its_line,
    swift_objc_method_is_exposed_on_the_line_above,
    swift_objc_method_is_hidden_on_the_line_above,
    expo_binding_names_another_module,
    expo_binding_names_its_module_again,
    expo_binding_type_argument_changes,
    expo_binding_type_argument_changes_back,
    expo_module_gains_its_kotlin_implementation,
    expo_module_loses_its_kotlin_implementation,
    fabric_workspace_manifest_appears,
    fabric_workspace_manifest_is_deleted,
    fabric_workspace_manifest_comes_to_name_react_native,
    react_native_call_appears_beside_an_unchanged_export,
    react_native_call_appears_beside_an_unchanged_objcpp_export,
    react_native_call_appears_beside_an_unchanged_java_module,
    react_native_call_appears_beside_an_unchanged_kotlin_module,
    react_native_call_appears_beside_an_unchanged_spec,
    react_native_call_appears_beside_an_unchanged_shim,
    react_native_call_appears_through_an_unchanged_alias,
    expo_call_appears_beside_an_unchanged_binding,
    react_native_turbo_implementation_appears,
    react_native_turbo_implementation_is_deleted,
    react_native_extern_method_moves_into_its_class_past_the_tail_ceiling,
    swift_objc_function_is_exposed_on_its_line,
    swift_objc_function_is_hidden_on_its_line,
    react_native_turbo_kotlin_implementation_gains_its_method_past_the_tail_ceiling,
    react_native_turbo_java_implementation_gains_its_method_past_the_tail_ceiling,
    expo_one_binding_name_in_two_files_reaches_each_files_module,
    swift_objc_bridge_gives_way_to_a_namesake_in_the_messages_language,
    swift_objc_bridge_answers_again_when_its_namesake_goes,
    react_native_bridge_gives_way_to_a_namesake_in_the_calls_language,
    react_native_bridge_answers_again_when_its_namesake_goes,
    paper_view_manager_appears_beside_its_view_class,
    paper_view_manager_is_deleted,
    react_native_remapped_bridge_gives_way_to_a_namesake_of_the_call,
    react_native_remapped_bridge_answers_again_when_its_namesake_goes,
    swift_objc_bridge_gives_way_to_a_swift_namesake_of_the_call,
    swift_objc_bridge_answers_again_when_the_swift_namesake_goes,
    swift_objc_bridge_gives_way_to_a_cpp_namesake_of_the_call,
    swift_objc_bridge_answers_again_when_the_cpp_namesake_goes,
    swift_objc_bridge_gives_way_when_a_cpp_namesakes_class_is_renamed,
    swift_objc_bridge_answers_again_when_the_cpp_class_is_renamed_back,
    react_native_bridge_gives_way_to_an_arkts_namesake_of_the_call,
    react_native_bridge_answers_again_when_the_arkts_namesake_goes,
    rust_workspace_crate_root_shrinks_under_the_size_limit,
    rust_workspace_crate_root_grows_over_the_size_limit,
    rust_workspace_members_gain_a_crate,
    rust_workspace_members_lose_a_crate,
    rust_workspace_member_renames_its_package,
    rust_workspace_member_takes_its_package_name_back,
    rust_workspace_glob_gains_a_member,
    rust_workspace_glob_loses_a_member,
    rust_root_manifest_appears_beside_axum_routes,
    rust_root_manifest_beside_axum_routes_is_deleted,
    rust_route_handler_module_appears,
    rust_route_handler_module_is_deleted,
    rust_handler_moves_into_handlers,
    rust_handler_moves_out_of_handlers,
    rust_call_appears_in_a_macros_arguments,
    rust_turbofish_call_appears,
    rust_module_path_moves_to_an_inline_module_the_root_gains,
    rust_module_path_leaves_an_inline_module_the_root_loses,
    rust_block_use_rename_rebinds_its_call,
    rust_use_leaves_a_crate_its_manifest_stops_depending_on,
    rust_use_reaches_a_crate_its_manifest_starts_depending_on,
    rust_glob_chain_middle_module_drops_its_glob,
    rust_glob_chain_middle_module_gains_its_glob,
    rust_use_reaches_a_name_its_module_starts_passing_on,
    rust_use_through_a_module_that_gains_a_path_attribute,
    rust_renamed_use_reaches_an_item_its_module_gains_past_the_tail_ceiling,
    rust_module_path_reaches_a_name_its_module_starts_passing_on_past_the_tail_ceiling,
    rust_module_path_moves_to_an_inline_module_renamed_into_its_name,
    rust_module_path_loses_its_file_module_to_an_empty_inline_module,
    rust_module_path_reaches_an_item_an_inline_module_unwraps_in_place,
    rust_module_path_follows_a_renamed_module_use_to_its_new_module,
    rust_module_path_follows_a_reexported_module_to_its_new_module,
    rust_glob_follows_a_renamed_module_use_to_its_new_module,
    rust_module_path_follows_a_rename_of_a_renamed_module_to_its_new_module,
    rust_module_path_reaches_an_item_below_a_module_file_that_appears,
    rust_module_path_leaves_an_item_below_a_module_file_that_goes,
    rust_module_path_reaches_a_module_the_root_starts_declaring,
    rust_module_path_leaves_a_module_the_root_stops_declaring,
    rust_module_path_leaves_a_module_whose_braces_stop_closing,
    rust_module_path_returns_to_a_module_whose_braces_close_again,
    rust_renamed_call_links_once_its_item_becomes_a_function,
    rust_module_path_leaves_a_glob_whose_module_stops_closing_its_braces,
    rust_module_path_returns_to_a_glob_whose_module_closes_its_braces_again,
    rust_glob_chain_middle_module_stops_closing_its_braces,
    rust_glob_chain_middle_module_closes_its_braces_again,
    rust_module_path_leaves_a_parent_glob_whose_module_stops_closing_its_braces,
    rust_module_path_returns_to_a_parent_glob_whose_module_closes_its_braces_again,
    rust_module_path_reaches_a_private_use_through_a_parent_glob_that_comes,
    rust_module_path_leaves_a_private_use_through_a_parent_glob_that_goes,
    rust_module_path_into_a_module_that_stops_closing_its_braces_takes_no_root_namesake,
    rust_module_path_into_a_module_that_closes_its_braces_again_takes_no_root_namesake,
    rust_glob_over_a_module_that_stops_closing_its_braces_takes_no_namesake_module,
    rust_glob_over_a_module_that_closes_its_braces_again_takes_no_namesake_module,
    rust_module_use_from_a_module_that_stops_closing_its_braces_takes_no_root_namesake,
    rust_module_use_from_a_module_that_closes_its_braces_again_takes_no_root_namesake,
    rust_glob_beside_an_unfollowed_one_keeps_its_namesake_module_as_braces_stop_closing,
    rust_glob_beside_an_unfollowed_one_keeps_its_namesake_module_as_braces_close_again,
    rust_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_use_through_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_block_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_block_use_through_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_renamed_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_renamed_use_through_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_type_use_through_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_type_use_through_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_glob_beside_a_block_use_over_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_glob_beside_a_block_use_over_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_use_of_a_macro_item_through_a_module_that_stops_closing_its_braces_takes_no_namesake,
    rust_use_of_a_macro_item_through_a_module_that_closes_its_braces_again_takes_no_namesake,
    rust_use_through_a_module_whose_use_stops_reading_takes_no_namesake,
    rust_use_through_a_module_whose_use_reads_again_takes_no_namesake,
    rust_module_path_through_a_rename_leaves_its_item_as_the_braces_stop_closing,
    rust_inline_module_rename_leaves_its_item_as_the_braces_stop_closing,
    rust_module_path_follows_a_reexported_inline_module_to_its_new_module,
    rust_glob_reaches_an_inline_module_of_another_file_that_it_starts_globbing,
    rust_glob_leaves_an_inline_module_of_another_file_that_it_stops_globbing,
    rust_glob_reaches_a_use_of_an_inline_module_of_another_file_that_it_starts_globbing,
    rust_use_through_a_module_whose_other_use_stops_being_told_keeps_its_item,
    rust_use_through_a_module_whose_other_use_is_told_again_keeps_its_item,
    rust_module_path_through_a_module_whose_other_use_stops_being_told_keeps_its_item,
    rust_module_path_through_a_module_whose_other_use_is_told_again_keeps_its_item,
    rust_module_path_back_into_its_own_file_leaves_its_item_as_the_roots_glob_goes,
    rust_module_path_back_into_its_own_file_leaves_its_item_as_the_roots_use_goes,
    rust_use_back_into_its_own_file_leaves_its_item_as_the_roots_use_goes,
    rust_module_path_back_into_its_own_file_leaves_its_item_as_the_root_stops_closing,
    rust_let_held_path_links_an_item_that_appears,
    rust_let_held_path_links_an_item_whose_module_closes_its_braces_again,
    rust_let_held_path_links_an_item_that_leaves_a_macro,
    rust_let_held_path_links_an_item_whose_file_appears,
    rust_use_through_a_glob_of_super_in_an_inline_module_links_its_item_as_the_glob_appears,
    rust_module_path_through_a_glob_of_super_super_leaves_its_item_as_the_glob_goes,
    rust_module_path_through_a_glob_of_super_super_links_its_item_as_the_glob_appears,
    rust_module_path_follows_an_item_into_an_inline_module_ahead_of_its_glob,
    rust_use_up_through_a_module_leaves_its_item_as_the_modules_file_goes,
    rust_use_up_through_a_module_links_its_item_as_the_modules_file_comes,
    rust_module_path_up_through_a_module_leaves_its_item_as_the_modules_file_goes,
    rust_module_path_up_through_a_module_links_its_item_as_the_modules_file_comes,
    rust_block_use_from_an_empty_module_converges_as_its_file_goes,
    rust_block_use_from_an_empty_module_converges_as_its_file_comes,
    rust_use_of_super_through_a_glob_of_an_empty_module_converges_as_its_file_goes,
    rust_use_of_super_through_a_glob_of_an_empty_module_converges_as_its_file_comes,
    rust_use_of_the_root_through_its_glob_of_an_empty_module_converges_as_its_file_goes,
    rust_use_of_the_root_through_its_glob_of_an_empty_module_converges_as_its_file_comes,
    rust_renamed_use_converges_as_a_glob_that_cant_be_followed_appears,
    rust_renamed_use_converges_as_a_glob_that_cant_be_followed_goes,
    rust_use_through_a_glob_of_super_super_converges_as_the_globbed_modules_file_goes,
    rust_use_through_a_glob_of_super_super_converges_as_the_globbed_modules_file_comes,
    rust_use_of_super_in_an_inline_module_converges_as_the_roots_globbed_file_goes,
    rust_use_of_super_in_an_inline_module_converges_as_the_roots_globbed_file_comes,
    rust_use_of_a_name_two_uses_bind_converges_as_one_modules_file_goes,
    rust_use_of_a_name_two_uses_bind_converges_as_one_modules_file_comes,
    rust_block_use_of_super_converges_as_its_module_stops_closing_its_braces,
    rust_block_use_of_super_converges_as_its_module_closes_its_braces_again,
    rust_use_through_an_inline_module_converges_as_the_module_goes_with_its_open_brace,
    rust_use_through_an_inline_module_converges_as_the_module_comes_with_its_open_brace,
    rust_use_into_a_module_with_a_glob_that_cant_be_followed_converges_as_it_stops_closing,
    rust_use_into_a_module_with_a_glob_that_cant_be_followed_converges_as_it_closes_again,
    rust_module_path_through_a_glob_that_cant_be_followed_converges_as_it_stops_closing,
    rust_module_path_through_a_glob_that_cant_be_followed_converges_as_it_closes_again,
    rust_use_path_starts_from_its_module_as_the_manifest_gains_an_edition,
    rust_use_path_starts_from_the_root_as_the_manifest_loses_its_edition,
    rust_use_path_starts_from_its_module_as_the_edition_moves_from_2015_to_2021,
    rust_use_path_starts_from_the_root_as_the_edition_moves_from_2021_to_2015,
    rust_use_path_starts_from_its_module_as_the_inherited_edition_moves_to_2021,
    rust_use_path_starts_from_the_root_as_the_inherited_edition_moves_to_2015,
    rust_glob_of_super_links_the_roots_module_as_the_parent_globs_the_root,
    rust_glob_of_super_leaves_the_roots_module_as_the_parent_stops_globbing_it,
    rust_block_use_through_a_path_module_converges_as_its_path_attribute_goes,
    rust_block_use_through_a_path_module_converges_as_its_path_attribute_comes,
    rust_block_use_through_a_path_module_converges_as_a_cfg_attr_path_goes,
    rust_block_use_through_a_path_module_converges_as_a_cfg_attr_path_comes,
    rust_use_past_a_module_with_a_glob_converges_as_its_inline_module_is_renamed,
    rust_use_past_a_module_with_a_glob_converges_as_its_inline_module_is_named_back,
    rust_use_beside_a_glob_of_a_sibling_converges_as_its_empty_module_file_goes,
    rust_use_through_a_module_converges_as_it_gains_a_glob_of_a_sibling,
    rust_use_through_a_module_converges_as_it_loses_its_glob_of_a_sibling,
    rust_path_head_below_a_module_converges_as_it_gains_a_glob_of_a_sibling,
    rust_path_head_below_a_module_converges_as_it_loses_its_glob_of_a_sibling,
    rust_path_past_a_module_converges_as_it_gains_a_pub_glob,
    rust_path_past_a_module_converges_as_it_loses_its_pub_glob,
    rust_path_past_a_module_converges_as_it_gains_a_pub_glob_of_a_glob,
    rust_path_head_through_a_glob_converges_as_a_mod_line_becomes_pub,
    rust_path_head_through_a_glob_converges_as_a_mod_line_stops_being_pub,
    rust_path_head_through_a_glob_converges_as_an_inline_module_becomes_pub,
    rust_use_through_a_glob_converges_as_an_inline_module_comes_to_shadow_it,
    rust_use_through_a_glob_converges_as_a_shadowing_inline_module_goes,
    rust_use_through_a_glob_converges_as_a_shadowing_module_file_goes,
    rust_use_through_a_glob_converges_as_a_private_mod_line_comes_to_hide_it,
    rust_use_through_two_globs_converges_as_an_inline_module_comes_to_shadow_it,
    rust_call_through_two_globs_converges_as_an_inline_module_comes_to_shadow_it,
    rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_goes,
    rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_goes_2015,
    rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_goes,
    rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_goes_2015,
    rust_bin_use_of_the_library_converges_as_a_bin_named_like_the_package_comes,
    rust_test_use_of_the_library_converges_as_a_test_named_like_the_package_comes,
    rust_bin_module_path_converges_as_its_mod_line_goes,
    rust_bin_module_path_converges_as_its_mod_line_comes,
    rust_glob_converges_as_an_items_restricted_pub_widens,
    rust_glob_converges_as_an_items_pub_is_restricted,
    rust_glob_converges_as_a_uses_restricted_pub_widens,
    rust_glob_converges_as_a_uses_crate_pub_narrows,
    rust_glob_converges_as_a_modules_restricted_pub_widens,
    rust_path_below_the_root_converges_as_the_root_gains_a_glob,
    rust_path_below_the_root_converges_as_the_root_loses_its_glob,
    rust_path_below_the_root_converges_as_a_second_glob_brings_a_namesake,
    rust_use_below_the_root_converges_as_the_root_gains_an_outside_glob,
    rust_use_below_the_root_converges_as_the_root_globs_a_std_bound_name,
    rust_bare_name_below_the_root_converges_as_the_root_globs_a_std_bound_name,
    rust_path_below_a_module_converges_as_it_globs_its_parent_with_an_undeclared_file,
    rust_path_below_a_module_converges_as_it_globs_its_parent_whose_undeclared_file_has_a_namesake,
    rust_path_below_a_module_converges_as_it_stops_globbing_its_parent_whose_undeclared_file_has_a_namesake,
    rust_path_two_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_mod_rs_has_a_namesake,
    rust_path_two_below_a_module_converges_as_it_stops_globbing_a_grandparent_whose_undeclared_mod_rs_has_a_namesake,
    rust_use_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_mod_rs_has_a_namesake,
    rust_path_below_a_module_converges_as_it_stops_globbing_a_grandparent_whose_undeclared_file_has_a_namesake,
    rust_use_below_a_module_converges_as_it_globs_a_grandparent_whose_undeclared_file_has_a_namesake_beside_a_root_namesake,
    rust_path_through_two_globs_converges_as_an_inline_module_comes_to_one_of_them,
    rust_path_through_two_globs_converges_as_an_inline_module_leaves_one_of_them,
    rust_path_through_two_globs_converges_as_a_pub_mod_line_comes_to_one_of_them,
    rust_path_through_two_globs_converges_as_an_inline_module_comes_beside_a_namesake_file,
    rust_path_through_two_globs_converges_as_an_inline_module_comes_beside_a_renamed_namesake,
    rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_comes_beside_a_namesake,
    rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_goes_beside_a_namesake,
    rust_path_below_a_glob_of_the_parent_converges_as_a_private_inline_module_comes_beside_a_namesake,
    rust_path_through_a_glob_of_a_glob_converges_as_an_undeclared_file_comes_beside_a_namesake,
    rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_goes_beside_a_namesake,
    rust_path_beside_a_use_of_a_module_converges_as_the_module_comes_beside_a_globbed_namesake,
    rust_path_beside_a_use_of_the_parents_module_converges_as_its_file_goes_beside_a_globbed_namesake,
    rust_use_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_one,
    rust_use_through_a_module_converges_as_it_loses_an_outside_glob_beside_a_relative_one,
    rust_use_through_a_module_converges_as_it_gains_a_std_bound_glob_beside_a_relative_one,
    rust_use_through_a_module_converges_as_it_gains_a_private_outside_glob_beside_a_relative_one,
    rust_use_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_use,
    rust_use_past_a_step_converges_as_its_module_gains_an_outside_glob,
    rust_use_past_a_step_converges_as_its_module_binds_it_from_std,
    rust_use_past_a_step_converges_as_its_module_gains_an_outside_glob_beside_a_project_one,
    rust_glob_through_a_module_converges_as_it_gains_an_outside_glob_beside_a_relative_one,
    rust_use_past_a_step_converges_as_its_module_binds_it_from_an_outside_crate,
    rust_glob_of_a_module_converges_as_it_gains_an_outside_glob,
    rust_glob_of_a_module_converges_as_it_binds_a_name_from_std,
    rust_use_of_a_module_step_converges_as_it_gains_an_outside_glob,
    rust_use_through_the_parent_converges_as_it_binds_the_step_from_std,
    rust_glob_of_the_parent_converges_as_it_binds_a_name_from_an_outside_crate,
    rust_use_past_a_step_converges_as_a_std_use_shadows_a_globbed_module,
    rust_use_through_the_parent_converges_as_a_std_use_shadows_a_globbed_module,
    rust_path_below_a_module_converges_as_its_glob_brings_a_namesake_of_a_readers_glob,
    rust_path_below_a_module_converges_as_its_glob_of_a_readers_namesake_goes,
    rust_path_below_a_module_converges_as_its_crate_glob_brings_a_namesake_of_a_readers_glob,
    rust_path_two_below_a_module_converges_as_its_glob_brings_a_namesake_of_a_readers_glob,
    rust_path_outside_a_module_converges_as_its_pub_glob_brings_a_namesake_of_a_readers_glob,
    rust_path_below_the_root_converges_as_its_glob_brings_a_namesake_of_a_readers_glob,
    rust_path_outside_a_module_converges_as_a_glob_brings_a_namesake_a_child_passes_on,
    rust_path_below_a_module_converges_as_it_gains_a_glob_of_its_parent,
    rust_path_below_a_module_converges_as_it_loses_its_glob_of_its_parent,
    rust_path_under_a_childs_glob_converges_as_its_parent_gains_a_glob,
    rust_path_two_below_a_module_converges_as_it_loses_its_glob_of_its_parent,
    rust_path_below_a_module_converges_as_it_gains_a_crate_glob_of_its_parent,
    rust_path_below_a_module_converges_as_it_gains_a_self_glob_of_its_child,
    rust_step_below_a_module_converges_as_it_globs_its_parent_with_an_undeclared_file,
    rust_path_outside_a_module_converges_as_it_gains_a_glob_bringing_an_item,
    rust_held_path_below_a_module_converges_as_it_gains_a_glob_of_its_parent,
    rust_path_to_its_own_file_below_a_module_converges_as_it_loses_a_glob_of_its_parent,
    rust_path_below_a_module_converges_as_its_glob_of_its_parent_meets_its_own_namesake,
    rust_path_outside_a_module_converges_as_a_glob_brings_the_head_of_its_use,
    rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_use_its_step,
    rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_module_use_its_step,
    rust_path_outside_a_module_converges_as_a_glob_reaches_a_childs_pub_glob,
    rust_path_outside_a_module_converges_as_a_glob_reaches_a_grandchilds_pub_glob,
    rust_renamed_use_below_a_module_converges_as_it_gains_a_glob_of_its_parent,
    rust_path_beside_a_use_through_a_module_converges_as_its_glob_brings_the_module,
    rust_path_beside_a_use_through_a_module_converges_as_its_glob_of_the_module_goes,
    rust_path_two_below_beside_a_use_through_a_module_converges_as_its_glob_brings_the_module,
    rust_path_outside_beside_a_use_through_a_module_converges_as_its_crate_glob_goes,
    rust_path_outside_beside_a_use_a_child_passes_on_converges_as_its_glob_brings_the_module,
    rust_path_outside_beside_a_use_through_a_module_converges_as_its_crate_glob_of_a_std_user_goes,
    rust_path_outside_beside_a_use_a_child_passes_on_converges_as_its_glob_of_a_std_user_comes,
    rust_path_outside_a_module_converges_as_its_pub_glob_of_a_std_user_brings_a_namesake,
    rust_path_outside_a_module_converges_as_a_glob_of_a_std_user_brings_a_namesake_a_child_passes_on,
    rust_path_outside_a_module_converges_as_a_glob_of_a_std_user_brings_a_renamed_module,
    rust_path_outside_a_module_converges_as_a_glob_brings_a_renamed_module_past_a_std_users_glob,
    rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through,
    rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through,
    rust_use_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through,
    rust_use_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through,
    rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_a_childs_pub_glob_reads_a_module_through,
    rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_a_childs_pub_glob_reads_a_module_through,
    rust_path_outside_converges_as_a_mod_rs_module_gains_a_glob_its_pub_glob_reads_through,
    rust_path_outside_converges_as_a_mod_rs_module_loses_a_glob_its_pub_glob_reads_through,
    rust_path_outside_converges_as_a_module_gains_a_glob_its_glob_reads_through,
    rust_path_outside_converges_as_a_module_loses_a_glob_its_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_module_loses_a_glob_its_self_glob_reads_through,
    rust_path_outside_converges_as_a_module_gains_a_glob_its_self_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_module_gains_a_glob_its_pub_glob_reads_through,
    rust_path_outside_converges_as_a_module_loses_a_glob_its_pub_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_glob_reads_through,
    rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_glob_reads_through_beside_a_namesake,
    rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_glob_reads_through,
    rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through,
    rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake,
    rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through,
    rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake,
    rust_glob_outside_converges_as_a_module_gains_a_glob_a_childs_pub_glob_reads_through,
    rust_glob_outside_converges_as_a_module_loses_a_glob_a_childs_pub_glob_reads_through_beside_a_namesake,
    rust_path_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through,
    rust_path_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake,
    rust_use_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through,
    rust_use_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake,
    rust_glob_outside_converges_as_a_module_loses_a_glob_a_childs_crate_glob_reads_through,
    rust_glob_outside_converges_as_a_module_gains_a_glob_a_childs_crate_glob_reads_through_beside_a_namesake,
    rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_module_on,
    rust_path_below_a_module_converges_as_its_glob_of_a_module_passing_a_module_on_goes,
    rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_module_tree_on,
    rust_path_below_a_module_converges_as_its_glob_brings_a_module_passing_a_renamed_module_on,
    rust_path_below_a_module_converges_as_its_glob_of_a_module_passing_a_chain_of_modules_on_goes,
    rust_path_outside_a_module_converges_as_its_pub_glob_brings_a_module_passing_a_module_on,
    rust_path_outside_a_module_converges_as_a_glob_brings_a_childs_use_of_a_module_passing_a_module_on,
    rust_path_outside_a_module_converges_as_a_glob_of_a_childs_glob_of_a_module_passing_a_module_on_goes,
    rust_path_converges_as_a_use_binds_a_module_passing_a_module_on,
    rust_path_into_a_bound_modules_file_module_converges_as_the_use_comes,
    rust_path_into_a_bound_modules_file_module_converges_as_the_use_goes,
    rust_path_into_a_bound_modules_file_module_converges_without_a_namesake_as_the_use_comes,
    rust_path_into_a_bound_modules_file_module_converges_without_a_namesake_as_the_use_goes,
    rust_path_into_a_privately_bound_modules_file_module_converges_as_the_use_comes,
    rust_path_into_a_privately_bound_modules_file_module_converges_as_the_use_goes,
    rust_path_into_a_module_a_use_binds_by_its_name_converges_as_the_use_comes,
    rust_path_into_a_module_a_use_binds_by_its_name_converges_as_the_use_goes,
    rust_path_into_a_module_the_crate_root_binds_converges_as_the_use_comes,
    rust_path_into_a_module_the_crate_root_binds_converges_as_the_use_goes,
    rust_path_into_a_bound_mod_rs_modules_file_module_converges_as_the_use_comes,
    rust_path_into_a_bound_mod_rs_modules_file_module_converges_as_the_use_goes,
    rust_path_two_file_modules_into_a_bound_module_converges_as_the_use_comes,
    rust_path_two_file_modules_into_a_bound_module_converges_as_the_use_goes,
    rust_use_into_a_bound_modules_file_module_converges_as_the_use_comes,
    rust_use_into_a_bound_modules_file_module_converges_as_the_use_goes,
    rust_path_into_a_platform_alias_modules_file_module_converges_as_the_use_comes,
    rust_path_into_a_platform_alias_modules_file_module_converges_as_the_use_goes,
    rust_path_into_a_bound_modules_file_module_converges_beside_other_modules_as_the_use_comes,
    rust_path_into_a_bound_modules_file_module_converges_beside_other_modules_as_the_use_goes,
    rust_path_reading_a_bound_modules_private_glob_converges_as_the_use_comes,
    rust_path_reading_a_bound_modules_private_glob_converges_as_the_use_goes,
    rust_path_reading_a_passed_on_modules_private_glob_converges_as_the_use_comes,
    rust_path_reading_a_passed_on_modules_private_glob_converges_as_the_use_goes,
    rust_path_reading_a_bound_modules_private_use_converges_as_the_use_comes,
    rust_path_reading_a_bound_modules_private_use_converges_as_the_use_goes,
    rust_path_below_reading_a_brought_modules_file_modules_private_glob_converges_as_the_glob_comes,
    rust_path_below_reading_a_brought_modules_file_modules_private_glob_converges_as_the_glob_goes,
    rust_path_reading_a_brought_ancestors_private_glob_through_a_glob_inside_it_converges_as_the_glob_comes,
    rust_path_reading_a_brought_ancestors_private_glob_through_a_glob_inside_it_converges_as_the_glob_goes,
    rust_path_reading_the_private_glob_of_a_brought_module_a_child_passes_on_converges_as_the_glob_comes,
    rust_path_reading_the_private_glob_of_a_brought_module_a_child_passes_on_converges_as_the_glob_goes,
    rust_path_reading_the_private_use_of_a_brought_module_a_child_passes_on_converges_as_the_glob_comes,
    rust_path_reading_the_private_use_of_a_brought_module_a_child_passes_on_converges_as_the_glob_goes,
    rust_path_walking_a_bound_modules_private_module_use_converges_as_the_use_comes,
    rust_path_walking_a_bound_modules_private_module_use_converges_as_the_use_goes,
    rust_path_reading_a_bound_modules_inline_private_glob_converges_as_the_use_comes,
    rust_path_reading_a_bound_modules_inline_private_glob_converges_as_the_use_goes,
    rust_path_below_reading_a_brought_modules_private_glob_converges_as_the_glob_comes,
    rust_path_below_reading_a_brought_modules_private_glob_converges_as_the_glob_goes,
    rust_path_below_reading_a_brought_modules_private_use_converges_as_the_glob_comes,
    rust_path_below_reading_a_brought_modules_private_use_converges_as_the_glob_goes,
    rust_path_walking_the_private_module_use_of_a_bound_module_a_child_passes_on_converges_as_the_use_comes,
    rust_path_walking_the_private_module_use_of_a_bound_module_a_child_passes_on_converges_as_the_use_goes,
    rust_path_inside_a_brought_module_walking_its_private_module_use_converges_as_the_glob_comes,
    rust_path_inside_a_brought_module_walking_its_private_module_use_converges_as_the_glob_goes,
    rust_path_walking_a_renamed_brought_modules_private_module_use_converges_as_the_glob_comes,
    rust_path_walking_a_renamed_brought_modules_private_module_use_converges_as_the_glob_goes,
    rust_use_reading_a_bound_modules_private_use_converges_as_the_use_comes,
    rust_use_reading_a_bound_modules_private_use_converges_as_the_use_goes,
    rust_use_inside_reading_a_passed_on_modules_private_group_use_converges_as_the_use_comes,
    rust_use_inside_reading_a_passed_on_modules_private_group_use_converges_as_the_use_goes,
    rust_path_walking_a_super_bound_modules_private_module_use_converges_as_the_use_comes,
    rust_path_walking_a_super_bound_modules_private_module_use_converges_as_the_use_goes,
    rust_path_reading_a_brought_ancestors_pub_glob_through_a_glob_inside_it_converges_as_the_glob_comes,
    rust_path_reading_a_brought_ancestors_pub_glob_through_a_glob_inside_it_converges_as_the_glob_goes,
    rust_path_through_a_childs_pub_glob_of_a_brought_modules_private_glob_converges_as_the_glob_comes,
    rust_path_through_a_childs_pub_glob_of_a_brought_modules_private_glob_converges_as_the_glob_goes,
    rust_path_below_reading_the_private_use_of_a_module_a_glob_brings_by_a_use_converges_as_the_glob_comes,
    rust_path_below_reading_the_private_use_of_a_module_a_glob_brings_by_a_use_converges_as_the_glob_goes,
    rust_path_below_through_a_pub_glob_below_a_brought_module_converges_as_the_glob_comes,
    rust_path_below_through_a_pub_glob_below_a_brought_module_converges_as_the_glob_goes,
    rust_path_below_through_a_pub_use_below_a_brought_module_converges_as_the_glob_comes,
    rust_path_below_through_a_pub_use_below_a_brought_module_converges_as_the_glob_goes,
    rust_use_linked_to_a_module_file_converges_as_a_pub_glob_of_its_name_comes,
    rust_use_linked_to_a_module_file_converges_as_a_use_of_its_name_comes,
    rust_use_linked_to_a_module_file_converges_as_a_glob_of_its_name_comes,
    rust_bare_call_linked_to_a_module_file_converges_as_a_function_of_its_name_goes,
    rust_module_fallback_block_use_from_a_block_through_an_inline_childs_crate_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_deep_module_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_use_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_use_from_an_inline_module_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_block_use_from_a_sibling_of_its_parent_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_block_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_use_from_an_inline_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_block_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_use_from_a_sibling_of_its_parent_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_block_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_deep_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_use_from_an_inline_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_use_from_a_sibling_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_use_from_a_deep_module_through_a_grandchilds_private_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes_2,
    rust_module_fallback_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_use_from_the_crate_root_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_glob_from_a_deep_module_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_comes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_use_of_q_comes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_glob_of_its_parent_comes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_use_of_q_comes,
    rust_use_linked_to_a_module_file_converges_as_a_pub_glob_of_its_name_goes,
    rust_use_linked_to_a_module_file_converges_as_a_use_of_its_name_goes,
    rust_use_linked_to_a_module_file_converges_as_a_glob_of_its_name_goes,
    rust_bare_call_linked_to_a_module_file_converges_as_a_function_of_its_name_comes,
    rust_module_fallback_block_use_from_a_block_through_an_inline_childs_crate_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_deep_module_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_glob_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_use_from_a_sibling_of_its_parent_through_an_inline_childs_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_use_from_an_inline_module_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_block_use_from_a_sibling_of_its_parent_through_a_childs_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_block_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_use_from_a_deep_module_through_a_childs_private_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_use_from_an_inline_module_through_a_childs_private_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_block_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_use_from_a_sibling_through_a_grandchilds_crate_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_use_from_a_sibling_of_its_parent_through_a_grandchilds_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_block_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_deep_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_use_from_an_inline_module_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_use_from_a_sibling_through_a_grandchilds_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_use_from_a_deep_module_through_a_grandchilds_private_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes_2,
    rust_module_fallback_use_from_a_sibling_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_use_from_the_crate_root_through_a_modules_crate_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_glob_from_a_deep_module_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_glob_of_its_parent_by_path_goes,
    rust_module_fallback_block_use_from_a_sibling_through_a_modules_pub_glob_converges_as_a_use_of_q_goes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_glob_of_its_parent_goes,
    rust_module_fallback_block_use_from_a_block_through_a_modules_private_glob_converges_as_a_use_of_q_goes,
    rust_use_linked_to_a_mod_rs_module_file_converges_as_a_use_of_its_name_comes,
    rust_use_linked_to_a_mod_rs_module_file_converges_as_a_use_of_its_name_goes,
    rust_bare_call_linked_to_a_workspace_crate_root_converges_as_a_function_of_its_name_comes,
    rust_bare_call_linked_to_a_workspace_crate_root_converges_as_a_function_of_its_name_goes,
    rust_path_reading_a_file_modules_private_use_converges_as_an_inline_module_shadows_it_comes,
    rust_path_reading_a_file_modules_private_use_converges_as_an_inline_module_shadows_it_goes,
    rust_path_below_reading_a_brought_modules_private_use_converges_as_a_module_shadows_it_comes,
    rust_path_below_reading_a_brought_modules_private_use_converges_as_a_module_shadows_it_goes,
    rust_path_in_a_binary_reading_a_modules_private_use_converges_as_its_mod_line_comes,
    rust_path_in_a_binary_reading_a_modules_private_use_converges_as_its_mod_line_goes,
    rust_glob_reading_a_modules_private_use_converges_as_its_mod_line_turns_pub,
    rust_glob_reading_a_modules_private_use_converges_as_its_mod_line_turns_private,
    rust_path_reading_a_child_files_private_use_converges_as_its_parent_file_comes,
    rust_path_reading_a_child_files_private_use_converges_as_its_parent_file_goes,
    rust_path_reading_a_private_child_files_private_use_converges_as_its_parent_file_comes,
    rust_path_reading_a_private_child_files_private_use_converges_as_its_parent_file_goes,
    rust_path_below_reading_a_use_bound_brought_modules_private_use_converges_as_a_module_shadows_it_comes,
    rust_path_below_reading_a_use_bound_brought_modules_private_use_converges_as_a_module_shadows_it_goes,
    rust_path_below_a_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_comes,
    rust_path_below_a_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_goes,
    rust_path_below_a_glob_through_a_use_bound_modules_private_module_use_links_nothing_as_the_glob_comes,
    rust_path_below_a_glob_through_a_use_bound_modules_private_module_use_links_nothing_as_the_glob_goes,
    rust_path_below_a_crate_path_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_comes,
    rust_path_below_a_crate_path_glob_through_a_brought_modules_private_module_use_links_nothing_as_the_glob_goes,
    rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_super_glob_comes,
    rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_super_glob_goes,
    rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_crate_glob_comes,
    rust_path_from_a_child_through_a_siblings_private_module_use_links_nothing_as_a_crate_glob_goes,
    rust_path_from_outside_a_module_converges_as_its_use_turns_pub_self,
    rust_path_from_outside_a_module_converges_as_its_pub_self_use_turns_private,
    rust_step_from_outside_a_module_converges_as_its_glob_turns_pub_self,
    rust_step_from_outside_a_module_converges_as_its_pub_self_glob_turns_private,
    rust_path_inside_a_brought_module_through_its_private_module_use_converges_as_a_pub_glob_comes,
    rust_path_inside_a_brought_module_through_its_private_module_use_converges_as_a_pub_glob_goes,
    rust_path_inside_a_brought_ancestor_through_its_private_module_use_converges_as_a_glob_comes,
    rust_path_inside_a_brought_ancestor_through_its_private_module_use_converges_as_a_glob_goes,
    rust_path_through_a_use_binding_an_ancestor_converges_as_the_use_comes,
    rust_path_through_a_use_binding_an_ancestor_converges_as_the_use_goes,
    rust_path_inside_a_module_a_pub_use_binds_converges_as_the_use_comes,
    rust_path_inside_a_module_a_pub_use_binds_converges_as_the_use_goes,
    rust_step_inside_a_brought_module_through_its_private_glob_converges_as_a_pub_glob_comes,
    rust_step_inside_a_brought_module_through_its_private_glob_converges_as_a_pub_glob_goes,
    rust_path_through_a_brought_ancestors_private_module_use_converges_as_a_glob_comes,
    rust_path_through_a_brought_ancestors_private_module_use_converges_as_a_glob_goes,
    rust_path_through_a_pub_use_of_a_private_module_use_converges_as_the_use_comes,
    rust_path_through_a_pub_use_of_a_private_module_use_converges_as_the_use_goes,
    rust_path_through_a_pub_use_of_a_glob_brought_module_converges_as_a_module_shadows_it_comes,
    rust_path_through_a_pub_use_of_a_glob_brought_module_converges_as_a_module_shadows_it_goes,
    rust_path_through_a_pub_use_of_a_private_use_of_a_glob_converges_as_the_glob_comes,
    rust_path_through_a_pub_use_of_a_private_use_of_a_glob_converges_as_the_glob_goes,
    rust_path_through_a_pub_glob_of_a_private_glob_converges_as_the_glob_comes,
    rust_path_through_a_pub_glob_of_a_private_glob_converges_as_the_glob_goes,
    rust_path_through_a_pub_use_of_a_private_rename_of_a_private_use_converges_as_the_use_comes,
    rust_path_through_a_pub_use_of_a_private_rename_of_a_private_use_converges_as_the_use_goes,
    rust_path_through_a_pub_rename_beside_a_private_glob_of_a_private_use_converges_as_the_use_comes,
    rust_path_through_a_pub_rename_beside_a_private_glob_of_a_private_use_converges_as_the_use_goes,
    rust_path_through_a_pub_glob_of_a_private_module_use_converges_as_the_use_comes,
    rust_path_through_a_pub_glob_of_a_private_module_use_converges_as_the_use_goes,
    rust_path_inside_a_brought_module_past_its_private_module_use_into_a_file_below_converges_as_the_glob_comes,
    rust_path_inside_a_brought_module_past_its_private_module_use_into_a_file_below_converges_as_the_glob_goes,
    rust_path_inside_a_brought_module_past_its_private_module_use_beside_a_namesake_converges_as_the_glob_comes,
    rust_path_inside_a_brought_module_past_its_private_module_use_beside_a_namesake_converges_as_the_glob_goes,
    rust_path_below_a_custom_lib_root_through_its_private_module_use_converges_as_the_use_comes,
    rust_path_below_a_custom_lib_root_through_its_private_module_use_converges_as_the_use_goes,
    rust_path_below_a_custom_lib_root_through_its_private_glob_converges_as_the_glob_comes,
    rust_path_below_a_custom_lib_root_through_its_private_glob_converges_as_the_glob_goes,
    rust_path_below_a_custom_bin_root_through_its_private_module_use_converges_as_the_use_comes,
    rust_path_below_a_custom_bin_root_through_its_private_module_use_converges_as_the_use_goes,
    rust_path_below_a_custom_bin_root_through_its_private_glob_converges_as_the_glob_comes,
    rust_path_below_a_custom_bin_root_through_its_private_glob_converges_as_the_glob_goes,
    rust_path_below_the_src_lib_root_through_its_private_module_use_converges_as_the_use_comes,
    rust_path_below_the_src_lib_root_through_its_private_module_use_converges_as_the_use_goes,
    rust_path_below_the_src_lib_root_through_its_private_glob_converges_as_the_glob_comes,
    rust_path_below_the_src_lib_root_through_its_private_glob_converges_as_the_glob_goes,
    rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_module_use_converges_as_the_use_comes,
    rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_module_use_converges_as_the_use_goes,
    rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_glob_converges_as_the_glob_comes,
    rust_path_below_a_lib_rs_root_placed_by_its_manifest_through_its_private_glob_converges_as_the_glob_goes,
    rust_path_below_a_custom_lib_root_converges_as_an_inline_module_shadowing_a_file_module_comes,
    rust_path_below_a_custom_lib_root_converges_as_an_inline_module_shadowing_a_file_module_goes,
    rust_path_below_a_custom_lib_root_converges_as_the_root_file_comes,
    rust_path_below_a_custom_lib_root_converges_as_the_root_file_goes,
    rust_path_below_a_custom_lib_root_through_a_use_binding_the_crate_converges_as_the_use_comes,
    rust_path_below_a_custom_lib_root_through_a_use_binding_the_crate_converges_as_the_use_goes,
    rust_path_below_a_custom_bin_root_through_a_use_binding_the_crate_converges_as_the_use_comes,
    rust_path_below_a_custom_bin_root_through_a_use_binding_the_crate_converges_as_the_use_goes,
    rust_path_inside_an_inline_module_of_a_custom_lib_root_through_its_private_use_converges_as_a_pub_use_binding_it_comes,
    rust_path_inside_an_inline_module_of_a_custom_lib_root_through_its_private_use_converges_as_a_pub_use_binding_it_goes,
    rust_path_below_a_lib_rs_module_that_is_no_root_converges_as_its_parent_glob_comes,
    rust_path_below_a_lib_rs_module_that_is_no_root_converges_as_its_parent_glob_goes,
    rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_its_pub_mod_line_comes,
    rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_its_pub_mod_line_goes,
    rust_path_into_a_test_root_a_sibling_test_declares_converges_as_its_pub_mod_line_comes,
    rust_path_into_a_test_root_a_sibling_test_declares_converges_as_its_pub_mod_line_goes,
    rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_an_inline_module_shadowing_a_file_module_comes,
    rust_path_into_a_binary_root_a_sibling_root_declares_converges_as_an_inline_module_shadowing_a_file_module_goes,
    rust_path_through_a_custom_lib_root_named_as_its_own_module_converges_as_an_inline_module_shadowing_a_file_comes,
    rust_path_through_a_custom_lib_root_named_as_its_own_module_converges_as_an_inline_module_shadowing_a_file_goes,
    rust_path_below_a_mod_rs_test_root_through_its_private_module_use_converges_as_the_use_comes,
    rust_path_below_a_mod_rs_test_root_through_its_private_module_use_converges_as_the_use_goes,
    rust_path_below_a_mod_rs_bench_root_through_its_private_glob_converges_as_the_glob_comes,
    rust_path_below_a_mod_rs_bench_root_through_its_private_glob_converges_as_the_glob_goes,
    rust_path_below_a_mod_rs_example_root_through_its_private_glob_of_an_inline_module_converges_as_the_glob_comes,
    rust_path_below_a_mod_rs_example_root_through_its_private_glob_of_an_inline_module_converges_as_the_glob_goes,
    rust_path_below_a_nested_mod_rs_test_root_through_its_private_glob_of_a_module_tree_converges_as_the_glob_comes,
    rust_path_below_a_nested_mod_rs_test_root_through_its_private_glob_of_a_module_tree_converges_as_the_glob_goes,
    rust_path_in_a_mod_rs_test_roots_helper_through_the_roots_private_glob_of_the_library_prelude_converges_as_the_glob_comes,
    rust_path_in_a_mod_rs_test_roots_helper_through_the_roots_private_glob_of_the_library_prelude_converges_as_the_glob_goes,
    rust_path_into_a_mod_rs_test_root_converges_as_its_mod_line_comes,
    rust_path_into_a_mod_rs_test_root_converges_as_its_mod_line_goes,
    rust_path_into_a_mod_rs_example_root_converges_as_its_mod_line_comes,
    rust_path_into_a_mod_rs_example_root_converges_as_its_mod_line_goes,
    rust_path_into_a_lib_rs_test_root_converges_as_its_mod_line_comes,
    rust_path_into_a_lib_rs_test_root_converges_as_its_mod_line_goes,
    rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_comes,
    rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_goes,
    rust_path_into_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_comes,
    rust_path_into_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_goes,
    rust_path_into_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_comes,
    rust_path_into_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_goes,
    rust_glob_of_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_pub,
    rust_glob_of_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_private,
    rust_glob_of_a_main_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_pub,
    rust_glob_of_a_main_rs_test_root_a_sibling_test_declares_converges_as_its_mod_line_turns_private,
    rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_turns_pub,
    rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_mod_line_turns_private,
    rust_glob_of_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_turns_pub,
    rust_glob_of_a_main_rs_binary_root_the_library_reads_as_a_module_converges_as_its_mod_line_turns_private,
    rust_glob_of_a_main_rs_example_root_a_sibling_example_declares_converges_as_its_mod_line_turns_pub,
    rust_glob_of_a_main_rs_example_root_a_sibling_example_declares_converges_as_its_mod_line_turns_private,
    rust_glob_of_an_inline_module_of_a_main_rs_binary_root_the_library_reads_converges_as_its_mod_line_turns_pub,
    rust_glob_of_an_inline_module_of_a_main_rs_binary_root_the_library_reads_converges_as_its_mod_line_turns_private,
    rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_inline_module_turns_pub,
    rust_glob_of_a_main_rs_binary_root_a_sibling_binary_declares_converges_as_its_inline_module_turns_private,
    rust_glob_of_the_library_root_a_binary_declares_converges_as_its_mod_line_comes,
    rust_glob_of_the_library_root_a_binary_declares_converges_as_its_mod_line_goes,
    rust_path_into_the_library_root_a_binary_declares_converges_as_an_inline_module_comes_to_shadow_its_file,
    rust_path_into_the_library_root_a_binary_declares_converges_as_a_shadowing_inline_module_goes,
    rust_path_into_the_library_root_a_binary_declares_converges_as_a_private_inline_module_comes_to_shadow_its_file,
    rust_path_into_the_library_root_a_binary_declares_converges_as_a_private_shadowing_inline_module_goes,
    rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_private_mod_line_comes,
    rust_path_into_a_lib_rs_test_root_a_sibling_test_declares_converges_as_its_private_mod_line_goes,
    rust_path_through_an_inline_module_of_the_library_root_converges_as_a_mod_line_in_it_turns_inline,
    rust_path_through_an_inline_module_of_the_library_root_converges_as_an_inline_module_in_it_turns_into_a_mod_line,
    rust_path_through_an_inline_module_of_a_file_module_converges_as_a_mod_line_in_it_turns_inline,
    rust_path_through_an_inline_module_of_a_file_module_converges_as_an_inline_module_in_it_turns_into_a_mod_line,
    rust_glob_of_the_library_root_a_binary_declares_converges_as_a_mod_line_in_its_inline_module_turns_inline,
    rust_glob_of_the_library_root_a_binary_declares_converges_as_an_inline_module_in_its_inline_module_turns_into_a_mod_line,
    rust_glob_through_a_pub_glob_of_a_module_file_named_lib_rs_converges_as_the_glob_comes,
    rust_glob_through_a_pub_glob_of_a_module_file_named_lib_rs_converges_as_the_glob_goes,
    rust_path_through_a_pub_use_of_a_module_file_named_main_rs_converges_as_the_use_comes,
    rust_path_through_a_pub_use_of_a_module_file_named_main_rs_converges_as_the_use_goes,
    rust_glob_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_comes,
    rust_glob_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_goes,
    rust_path_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_comes,
    rust_path_through_a_pub_glob_of_the_binary_root_the_library_reads_converges_as_the_glob_goes,
    rust_path_through_a_pub_rename_of_the_binary_root_the_library_reads_converges_as_the_rename_comes,
    rust_path_through_a_pub_rename_of_the_binary_root_the_library_reads_converges_as_the_rename_goes,
    rust_path_through_a_pub_use_of_the_binary_root_the_library_reads_converges_as_the_use_comes,
    rust_path_through_a_pub_use_of_the_binary_root_the_library_reads_converges_as_the_use_goes,
    rust_path_through_a_private_use_of_the_binary_root_the_library_reads_converges_as_the_use_comes,
    rust_path_through_a_private_use_of_the_binary_root_the_library_reads_converges_as_the_use_goes,
    rust_glob_through_a_pub_glob_of_the_library_root_a_binary_declares_converges_as_the_glob_comes,
    rust_glob_through_a_pub_glob_of_the_library_root_a_binary_declares_converges_as_the_glob_goes,
    rust_glob_of_a_module_file_named_lib_rs_beside_another_glob_converges_as_an_inline_module_of_its_name_comes,
    rust_glob_of_a_module_file_named_lib_rs_beside_another_glob_converges_as_an_inline_module_of_its_name_goes,
    rust_glob_of_a_module_file_named_main_rs_beside_another_glob_converges_as_a_pub_mod_line_of_its_name_comes,
    rust_glob_of_a_module_file_named_main_rs_beside_another_glob_converges_as_a_pub_mod_line_of_its_name_goes,
    rust_glob_through_a_module_file_named_lib_rs_beside_a_namesake_glob_converges_as_the_glob_comes,
    rust_glob_through_a_module_file_named_lib_rs_beside_a_namesake_glob_converges_as_the_glob_goes,
    rust_glob_through_the_binary_root_the_library_reads_beside_a_namesake_glob_converges_as_the_glob_comes,
    rust_glob_through_the_binary_root_the_library_reads_beside_a_namesake_glob_converges_as_the_glob_goes,
    rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_lib_rs_comes_beside_a_namesake,
    rust_path_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_lib_rs_goes_beside_a_namesake,
    rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_main_rs_comes_beside_a_namesake,
    rust_path_two_below_a_glob_of_the_parent_converges_as_an_undeclared_file_named_main_rs_goes_beside_a_namesake,
    rust_path_beside_a_use_of_the_parents_module_converges_as_its_file_named_main_rs_goes_beside_a_globbed_namesake,
    rust_path_through_a_pub_use_of_a_module_converges_as_an_inline_module_of_its_name_comes_beside_it,
    rust_path_through_a_pub_use_of_a_module_converges_as_an_inline_module_of_its_name_goes_beside_it,
    rust_path_through_a_private_use_of_a_module_converges_as_an_inline_module_of_its_name_comes_beside_it,
    rust_path_through_a_private_use_of_a_module_converges_as_an_inline_module_of_its_name_goes_beside_it,
    rust_path_through_a_private_use_of_a_module_converges_as_a_file_of_its_name_comes_beside_it,
    rust_path_through_a_private_use_of_a_module_converges_as_a_file_of_its_name_goes_beside_it,
    rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_beside_it,
    rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_beside_it,
    rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_beside_it,
    rust_glob_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_beside_it,
    rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_beside_it,
    rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_beside_it,
    rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_beside_it,
    rust_glob_chain_through_a_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_beside_it,
    rust_glob_through_a_pub_use_in_a_module_file_named_lib_rs_converges_as_a_private_mod_line_of_its_name_comes_beside_it,
    rust_glob_through_a_pub_use_in_a_module_file_named_lib_rs_converges_as_a_private_mod_line_of_its_name_goes_beside_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it,
    rust_glob_of_an_inline_module_in_a_file_with_no_glob_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it,
    rust_glob_of_an_inline_module_in_a_file_with_no_glob_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_comes_in_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_with_no_file_goes_from_it,
    rust_glob_chain_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_comes_in_it,
    rust_glob_chain_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_goes_from_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_into_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_out_of_it,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_in_from_another_inline_module,
    rust_glob_of_an_inline_module_through_its_pub_use_of_a_module_converges_as_a_private_mod_line_of_its_name_moves_out_to_another_inline_module,
    rust_glob_through_a_pub_glob_of_a_namesake_converges_as_a_private_mod_line_of_its_name_moves_into_an_inline_module,
    rust_glob_through_a_pub_glob_of_a_namesake_converges_as_a_private_mod_line_of_its_name_moves_out_of_an_inline_module,
    rust_path_through_a_module_of_a_binary_root_converges_as_its_mod_line_moves_into_an_inline_module,
    rust_path_through_a_module_of_a_binary_root_converges_as_its_mod_line_moves_out_of_an_inline_module,
    rust_path_through_an_inline_module_of_a_binary_root_converges_as_a_mod_line_moves_into_it,
    rust_path_through_an_inline_module_of_a_binary_root_converges_as_a_mod_line_moves_out_of_it,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_glob_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_glob_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_private_mod_line_of_its_use_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_private_mod_line_of_its_use_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_gains_the_pub_mod_line_the_second_holds,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_loses_the_pub_mod_line_the_second_holds,
    rust_path_into_the_first_of_two_inline_modules_of_one_name_converges_as_its_pub_use_of_a_module_moves_to_the_second,
    rust_path_into_the_first_of_two_inline_modules_of_one_name_converges_as_its_pub_use_of_a_module_moves_back_from_the_second,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_a_private_mod_line_beside_its_pub_use_moves_to_the_second,
    rust_glob_of_the_first_of_two_inline_modules_of_one_name_converges_as_a_private_mod_line_beside_its_pub_use_moves_back_from_the_second,
    rust_glob_of_a_use_only_inline_module_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_moves_to_the_second,
    rust_glob_of_a_use_only_inline_module_of_the_first_of_two_inline_modules_of_one_name_converges_as_it_moves_back_from_the_second,
    rust_glob_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds,
    rust_glob_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds,
    rust_path_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds,
    rust_path_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds,
    rust_use_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_gains_the_pub_use_of_a_module_the_second_holds,
    rust_use_through_a_pub_glob_of_the_first_of_two_private_inline_modules_of_one_name_converges_as_it_loses_the_pub_use_of_a_module_the_second_holds,
    rust_path_through_the_first_of_two_pub_uses_of_one_name_converges_as_they_swap,
    rust_path_through_the_first_of_two_pub_uses_of_one_name_converges_as_they_swap_back,
    rust_glob_of_an_inline_module_with_two_pub_uses_of_one_name_converges_as_they_swap,
    rust_glob_of_an_inline_module_with_two_pub_uses_of_one_name_converges_as_they_swap_back,
    rust_use_through_the_first_of_two_inline_modules_of_one_name_with_two_pub_uses_of_one_name_converges_as_they_swap,
    rust_use_through_the_first_of_two_inline_modules_of_one_name_with_two_pub_uses_of_one_name_converges_as_they_swap_back,
    rust_glob_chain_to_two_pub_uses_of_one_name_converges_as_they_swap,
    rust_glob_chain_to_two_pub_uses_of_one_name_converges_as_they_swap_back,
    rust_super_path_through_two_private_uses_of_one_name_converges_as_they_swap,
    rust_super_path_through_two_private_uses_of_one_name_converges_as_they_swap_back,
    rust_path_through_two_pub_uses_renaming_modules_to_one_name_converges_as_they_swap,
    rust_path_through_two_pub_uses_renaming_modules_to_one_name_converges_as_they_swap_back,
    rust_super_path_through_two_private_uses_renaming_modules_to_one_name_converges_as_they_swap,
    rust_super_path_through_two_private_uses_renaming_modules_to_one_name_converges_as_they_swap_back,
    rust_path_through_two_uses_of_one_name_of_two_reaches_converges_as_they_swap,
    rust_path_through_two_uses_of_one_name_of_two_reaches_converges_as_they_swap_back,
    rust_path_through_two_pub_uses_of_one_name_with_an_item_between_converges_as_they_swap,
    rust_path_through_two_pub_uses_of_one_name_with_an_item_between_converges_as_they_swap_back,
    rust_path_through_two_pub_globs_bringing_in_one_name_converges_as_they_swap,
    rust_path_through_two_pub_globs_bringing_in_one_name_converges_as_they_swap_back,
    rust_use_through_two_pub_globs_of_an_inline_module_bringing_in_one_name_converges_as_they_swap,
    rust_use_through_two_pub_globs_of_an_inline_module_bringing_in_one_name_converges_as_they_swap_back,
    rust_use_through_a_glob_beside_a_private_path_module_converges_as_it_moves_into_an_inline_module,
    rust_use_through_a_glob_beside_a_private_path_module_converges_as_it_moves_back_out,
    rust_glob_from_outside_of_a_restricted_item_beside_an_inline_namesake_converges_as_it_turns_pub,
    rust_glob_from_outside_of_a_pub_in_item_beside_an_inline_namesake_converges_as_it_turns_pub,
    rust_glob_from_outside_of_a_restricted_item_beside_two_inline_namesakes_converges_as_its_reach_widens,
    rust_glob_from_outside_of_an_inline_restricted_item_beside_a_namesake_converges_as_it_turns_pub,
    rust_glob_from_outside_of_the_first_of_two_inline_modules_of_one_name_with_a_restricted_item_converges_as_it_turns_pub,
    rust_glob_from_outside_of_the_first_of_two_restricted_items_of_one_name_converges_as_it_turns_pub,
    rust_glob_from_outside_of_a_restricted_item_beside_an_inline_namesake_converges_as_it_turns_restricted_again,
    rust_glob_from_outside_of_a_pub_in_item_beside_an_inline_namesake_converges_as_it_turns_restricted_again,
    rust_glob_from_outside_of_a_restricted_item_beside_two_inline_namesakes_converges_as_its_reach_narrows_again,
    rust_glob_from_outside_of_an_inline_restricted_item_beside_a_namesake_converges_as_it_turns_restricted_again,
    rust_glob_from_outside_of_the_first_of_two_inline_modules_of_one_name_with_a_restricted_item_converges_as_it_turns_restricted_again,
    rust_glob_from_outside_of_the_first_of_two_restricted_items_of_one_name_converges_as_it_turns_restricted_again,
    #[ignore = "B-RS2: a walk through a #[path] or cfg_attr-path module that a use, a glob or a cut use elsewhere reaches; closed by porting upstream #3064 and #3184"]
    rust_block_use_converges_as_a_glob_through_a_path_module_goes,
    #[ignore = "B-RS2: a walk through a #[path] or cfg_attr-path module that a use, a glob or a cut use elsewhere reaches; closed by porting upstream #3064 and #3184"]
    rust_use_converges_as_a_glob_comes_beside_a_cfg_attr_path_module,
    #[ignore = "B-RS2: a walk through a #[path] or cfg_attr-path module that a use, a glob or a cut use elsewhere reaches; closed by porting upstream #3064 and #3184"]
    rust_use_converges_as_a_use_is_cut_short_beside_a_glob_of_a_cfg_attr_path_module,
    #[ignore = "B-RS2: a walk through a #[path] or cfg_attr-path module that a use, a glob or a cut use elsewhere reaches; closed by porting upstream #3064 and #3184"]
    rust_block_use_converges_as_a_module_file_goes_beside_a_glob_of_a_cfg_attr_path_module,
    go_router_gains_a_route_line,
    go_router_loses_a_route_line,
    go_route_path_loses_its_leading_slash,
    go_route_path_regains_its_leading_slash,
    go_mux_pattern_loses_its_method,
    go_mux_pattern_gains_a_method,
    go_route_handler_appears_in_another_file_of_its_package,
    go_route_handler_leaves_another_file_of_its_package,
    go_bare_type_gains_a_namesake_in_its_own_package,
    go_bare_type_loses_its_own_package_namesake,
    go_picked_type_gains_a_build_tag_twin,
    go_picked_type_loses_its_build_tag_twin,
    go_picked_type_gains_a_namesake_in_another_package,
    go_picked_type_loses_a_namesake_in_another_package,
    go_bare_type_is_written_through_a_package,
    go_qualified_type_is_written_bare,
    go_embedded_type_gains_a_namesake_in_its_own_package,
    go_embedded_type_loses_its_own_package_namesake,
    go_first_go_file_appears_in_a_javascript_project,
    go_last_go_file_leaves_a_javascript_project,
    go_root_go_mod_appears_in_a_project_without_go_files,
    go_root_go_mod_leaves_a_project_without_go_files,
    vue_nuxt_config_appears,
    vue_nuxt_app_manifest_gains_nuxt,
    vue_nuxt_page_body_edit,
    typescript_declared_dependency_makes_a_bare_import_external,
    typescript_workspace_member_manifest_renames_its_package,
    typescript_workspace_member_manifest_is_deleted,
    typescript_workspace_glob_gains_a_member,
    typescript_workspace_member_directory_appears,
    typescript_workspaces_entry_comes_to_leave_the_project,
    typescript_workspaces_entry_leaves_the_project_and_comes_back,
    typescript_nested_workspace_member_gains_its_manifest,
    typescript_negated_workspace_glob_comes_to_leave_a_member_out,
    typescript_workspace_walk_gains_folders_that_name_no_member,
    typescript_workspace_walk_gains_a_member_folder,
    typescript_workspace_walk_gains_a_manifest_that_names_no_member,
    typescript_workspace_walk_loses_a_manifest_that_named_no_member,
    typescript_workspace_walk_gains_a_copy_of_a_members_manifest,
    typescript_workspace_walk_member_renames_its_package,
    typescript_workspace_walk_member_manifest_gains_exports,
    typescript_workspace_member_manifest_the_budget_refused_shrinks,
    tauri_config_marker_appears,
    tauri_command_attribute_makes_an_invoke_call_its_edge,
    tauri_command_body_edit_keeps_the_invoke_edges_resolver_name,
    typescript_next_navigation_call_names_another_page,
    tsx_next_page_body_edit_keeps_its_navigations,
    tsx_next_static_page_delete_falls_back_to_the_dynamic_route,
    typescript_next_dependency_appears_in_package_json,
    typescript_next_config_appears,
    typescript_next_app_manifest_gains_next,
    typescript_next_route_handler_body_edit,
    typescript_expo_navigation_call_names_another_screen,
    tsx_expo_screen_body_edit_keeps_its_navigations,
    tsx_expo_static_screen_delete_falls_back_to_the_dynamic_route,
    typescript_expo_router_dependency_appears_in_package_json,
    typescript_expo_config_appears_beside_a_layout,
    typescript_expo_api_route_body_edit,
    typescript_tanstack_navigation_call_names_another_route,
    tsx_tanstack_route_body_edit_keeps_its_navigations,
    tsx_tanstack_static_route_delete_falls_back_to_the_dynamic_route,
    typescript_tanstack_router_dependency_appears_in_package_json,
    tsx_tanstack_code_route_moves_under_another_parent,
    javascript_vue_router_navigation_call_names_another_route,
    javascript_vue_router_route_rename_drops_its_named_navigation,
    javascript_vue_router_static_route_delete_falls_back_to_the_dynamic_route,
    javascript_vue_router_dependency_appears_in_package_json,
    javascript_vue_router_layout_body_edit_keeps_the_layout,
    typescript_nuxt_router_push_names_another_page,
    javascript_vue_router_lazy_view_appears,
    javascript_vue_router_lazy_module_default_export_moves,
    javascript_vue_router_lazy_module_default_statement_names_another,
    typescript_vue_router_imported_layout_appears,
    typescript_vue_router_barrel_reexports_another_layout,
    typescript_vue_router_second_declarator_gains_its_export,
    typescript_vue_router_second_declarator_loses_its_export,
    javascript_sveltekit_goto_names_another_page,
    javascript_sveltekit_server_redirect_names_another_page,
    javascript_sveltekit_static_page_delete_falls_back_to_the_dynamic_page,
    javascript_sveltekit_group_folder_rename_keeps_the_address,
    javascript_sveltekit_dependency_appears_in_package_json,
    javascript_sveltekit_page_appears_where_a_goto_points,
    javascript_sveltekit_static_page_appears_beside_the_dynamic_page,
    javascript_sveltekit_second_optional_page_makes_the_short_path_ambiguous,
    typescript_sveltekit_lib_module_appears,
    typescript_angular_mount_path_edit_moves_the_loaded_routes,
    typescript_angular_constant_path_edit_renames_the_route,
    typescript_angular_constant_barrel_reexports_another_file,
    typescript_angular_ng_module_imports_its_routing_module,
    typescript_angular_nx_barrel_forwards_another_module,
    typescript_angular_nx_alias_retargets_the_mount,
    typescript_angular_lazy_component_default_export_moves,
    typescript_angular_lazy_component_appears,
    typescript_angular_mounted_routes_file_appears,
    typescript_angular_earlier_file_mounts_the_routes_too,
    typescript_angular_dependency_appears_in_package_json,
    typescript_angular_navigation_call_names_another_route,
    typescript_angular_redirect_chain_link_moves,
    tsx_react_router_route_renders_another_page,
    tsx_react_router_page_body_edit_keeps_its_route,
    tsx_react_router_page_delete_leaves_its_route,
    typescript_react_router_navigation_call_names_another_route,
    typescript_react_router_dependency_appears_in_package_json,
    typescript_react_router_route_constant_renames_the_route,
    tsx_react_router_routes_file_edit_names_its_route_before_resolving,
    typescript_synthesis_registration_moves,
    typescript_synthesis_channel_file_deleted,
    typescript_synthesis_survives_an_unrelated_edit,
    typescript_synthesis_target_gains_a_namesake,
    javascript_emitter_handler_gains_a_competitor,
    javascript_emitter_handler_loses_a_competitor,
    swift_closure_collection_keeps_its_field_after_an_edit,
    typescript_react_state_update_goes,
    kotlin_actual_file_deleted,
    cpp_override_renamed,
    pascal_form_appears,
    java_mybatis_mapper_gains_a_namesake,
    typescript_class_drops_its_interface,
    swift_protocol_extension_appears,
    java_interface_file_deleted,
    typescript_registry_gains_a_handler,
    typescript_registry_handler_file_deleted,
    typescript_registry_dispatch_removed,
    tsx_rendered_component_appears,
    tsx_rendered_component_file_deleted,
    tsx_tag_removed,
    go_method_in_an_added_file_gains_its_owner,
    go_interface_method_renamed_off_its_implementer,
    go_embedding_removed_drops_the_interface,
    go_embedded_type_renames_its_method,
    go_interface_embeds_another_std_type,
    go_grpc_server_gains_its_missing_rpc,
    go_gin_registration_moves_to_another_file,
    go_gin_dispatch_call_removed,
    ts_thunk_starts_dispatching_another_thunk,
    ts_thunk_dispatch_target_gains_a_namesake_thunk,
    python_celery_task_loses_its_decorator,
    java_spring_listener_hears_another_event,
    csharp_mediatr_handler_takes_another_request,
    ruby_sidekiq_worker_drops_its_mixin,
    ruby_sidekiq_qualified_worker_is_reopened_with_a_perform,
    php_laravel_listen_map_gains_a_listener,
    ts_pinia_options_store_gains_an_action,
    ts_rtk_api_gains_a_hook_binding,
    js_vuex_module_becomes_a_store_file,
    ts_rtk_endpoint_key_is_renamed,
    ts_rtk_api_gains_a_namesake_of_an_endpoint,
    ts_pinia_factory_gains_a_namesake_in_another_file,
    ts_pinia_store_gains_the_action_its_consumer_calls,
    js_vuex_namespace_gains_a_second_store_file_of_the_action,
    js_vuex_module_gains_the_mutation_its_action_commits,
    go_goframe_go_mod_comes_to_require_goframe,
    go_goframe_handler_takes_another_request_type,
    go_goframe_route_path_is_changed,
    go_goframe_another_controller_takes_the_request_type,
    go_goframe_controller_file_is_deleted,
    tsx_next_link_target_page_appears,
    tsx_next_link_target_page_deleted,
    tsx_react_router_route_file_edit_serves_a_links_path,
    vue_router_route_is_renamed_to_a_links_name,
    svelte_sveltekit_link_target_page_appears,
    svelte_sveltekit_page_server_appears,
    svelte_sveltekit_page_server_deleted,
    svelte_sveltekit_page_appears_beside_its_loader,
    vue_composable_member_is_renamed,
    vue_kebab_component_appears_elsewhere,
    vue_package_json_declares_an_imported_tags_package,
    tsx_tanstack_link_route_file_appears,
    tsx_header_link_default_export_stops_wrapping_a_link,
    tsx_route_config_get_href_returns_another_path,
    tsx_tsconfig_alias_of_a_links_route_config_points_elsewhere,
    tsx_workspace_package_wrapper_wraps_another_component,
    typescript_expo_helper_returns_another_screen,
    typescript_expo_push_comes_to_consume_a_helper,
    typescript_angular_template_file_runs_another_handler,
    typescript_angular_template_file_appears,
    typescript_angular_template_file_deleted,
    typescript_angular_template_url_names_another_template,
    typescript_angular_indexed_template_runs_another_handler,
    c_fnptr_table_gains_an_entry,
    c_fnptr_header_typedef_becomes_data,
    c_fnptr_header_table_macro_changes_its_expansion,
    c_fnptr_dispatch_reads_another_field,
    cpp_local_fn_ptr_binds_another_function,
    c_fnptr_struct_definitions_change_their_order,
    c_fnptr_entry_gains_a_namesake,
    c_fnptr_identical_struct_table_gains_an_entry,
    c_fnptr_shared_definition_splits,
    c_fnptr_header_struct_gains_a_conditional_field,
    c_fnptr_header_struct_drops_its_conditional_field,
    c_fnptr_non_indexed_include_gains_an_entry,
    c_fnptr_non_indexed_include_appears,
    c_fnptr_non_indexed_include_deleted,
    c_fnptr_non_indexed_include_becomes_gitignored,
    c_fnptr_non_indexed_include_becomes_excluded,
    go_var_group_gains_a_member_whose_initializer_calls_another_file,
    go_package_closure_call_reaches_a_function_that_appears,
    go_package_literal_struct_file_deleted,
    go_const_group_member_read_by_a_function,
    go_module_path_renamed_unlinks_a_cross_package_call,
    go_nested_module_file_appears_and_links_its_importer,
    go_nested_module_file_deleted_unlinks_its_importer,
    go_root_module_file_deleted_unlinks_a_cross_package_call,
    go_nested_go_mod_gains_a_requirement,
    go_nested_go_mod_module_path_is_renamed,
    go_nested_go_mod_module_path_comes_to_match_the_import,
    go_root_go_mod_gains_a_requirement,
    go_func_field_wiring_appears_in_a_file_that_only_wires,
    go_func_field_wiring_removed,
    go_func_field_type_stops_being_a_func,
    go_func_field_copied_value_changes_in_another_file,
    go_func_field_package_level_wiring_appears,
    go_func_field_module_renamed_unlinks_a_qualified_literal,
    tsx_react_router_lazy_barrel_page_appears,
    tsx_react_router_lazy_page_default_export_moves,
    tsx_react_router_lazy_page_body_edit_keeps_its_route,
    tsx_react_router_loader_picks_another_export,
    tsx_react_router_picked_default_export_moves,
    tsx_react_router_picked_export_module_appears,
    jsx_react_router_table_edit_moves_its_routes,
    jsx_react_router_consumer_stops_handing_its_table,
    jsx_react_router_consumer_starts_handing_a_table,
    jsx_react_router_table_consumer_deleted,
    jsx_react_router_table_page_moves,
    jsx_react_router_consumer_moves_another_files_table,
    jsx_react_router_layout_around_a_same_file_table_changes,
    jsx_react_router_earlier_consumer_stops_handing_a_table,
    jsx_react_router_earlier_consumer_starts_handing_a_table,
    tsx_jsx_tag_forwarding_index_re_points,
    tsx_jsx_tag_index_value_holds_another_component,
    tsx_jsx_tag_module_behind_the_index_wraps_another,
    tsx_jsx_tag_middle_module_re_points,
    tsx_jsx_tag_index_declares_its_export,
    tsx_jsx_tag_forwarded_module_deleted,
    tsx_jsx_tag_memo_wrapped_component_renamed,
    tsx_jsx_tag_index_later_declarator_re_points,
    tsx_jsx_tag_index_listed_later_declarator_re_points,
    tsx_jsx_tag_index_annotated_value_re_points,
    tsx_jsx_tag_index_shadowed_value_re_points,
    typescript_package_version_bump_keeps_every_edge,
    liquid_json_template_joins_a_theme_once_its_settings_schema_appears,
    liquid_json_templates_leave_once_the_theme_layout_goes,
    liquid_json_template_in_a_mixed_case_folder_joins_a_marked_theme,
    liquid_json_template_joins_a_theme_through_an_ignored_settings_schema,
    liquid_json_template_leaves_once_an_ignored_settings_schema_goes,
    liquid_render_stays_in_a_folder_once_it_is_marked_a_theme,
    liquid_render_leaves_a_folder_theme_once_its_marker_goes,
    liquid_json_template_loses_its_own_themes_section,
    liquid_json_template_gains_its_own_themes_section,
    c_header_flips_to_cpp,
    pascal_include_flips_from_php_and_its_routine_is_called,
    pascal_include_flips_to_php_and_its_routine_leaves,
    javascript_file_gains_the_flow_pragma,
    typescript_tier_client_path_changes,
    typescript_tier_route_path_changes,
    typescript_tier_mount_prefix_changes,
    typescript_tier_nestjs_global_prefix_appears,
    typescript_tier_nestjs_global_prefix_goes,
    typescript_tier_second_route_ties_the_call,
    typescript_tier_second_route_goes,
    typescript_tier_imported_base_url_changes,
    typescript_tier_imported_instance_module_is_deleted,
    typescript_tier_import_alias_points_elsewhere,
    php_tier_laravel_api_prefix_moves_the_route,
    php_tier_request_helper_stops_requesting,
    javascript_tier_client_moves_under_tests,
    typescript_tier_queue_binding_names_another_queue,
    tsx_tier_chat_becomes_a_socket_server,
    typescript_tier_on_event_goes_and_the_emitter_pass_keeps_the_pair,
    java_tier_spring_test_imports_its_request_builders,
    typescript_tier_excluded_import_candidate_appears,
    typescript_tier_excluded_import_candidate_goes,
    python_excluded_import_candidate_appears,
    python_excluded_import_candidate_goes,
    rust_excluded_module_candidate_appears,
    rust_excluded_module_candidate_goes,
    c_excluded_include_candidate_appears,
    c_excluded_include_candidate_goes,
    php_excluded_include_candidate_appears,
    php_excluded_include_candidate_goes,
    typescript_indexed_import_candidate_appears,
    typescript_indexed_import_candidate_goes,
    typescript_indexed_import_candidate_without_the_binding_appears,
    typescript_indexed_import_candidate_without_the_binding_goes,
    python_indexed_import_candidate_appears,
    python_indexed_import_candidate_goes,
    rust_indexed_module_candidate_appears,
    rust_indexed_module_candidate_goes,
    php_indexed_include_candidate_appears,
    php_indexed_include_candidate_goes,
    php_indexed_include_of_a_bare_name_appears,
    php_indexed_include_of_a_bare_name_goes,
    c_indexed_include_candidate_appears,
    c_indexed_include_candidate_goes,
    c_indexed_include_candidate_appears_through_a_header,
    c_indexed_include_candidate_goes_through_a_header,
    c_indexed_include_candidate_appears_through_a_header_found_by_name,
    c_indexed_include_candidate_goes_through_a_header_found_by_name,
    c_header_shrinks_under_the_size_limit,
    c_header_grows_over_the_size_limit,
    c_header_shrinks_under_the_size_limit_through_a_header,
    c_header_grows_over_the_size_limit_through_a_header,
    typescript_import_candidate_shrinks_under_the_size_limit,
    typescript_import_candidate_grows_over_the_size_limit,
    // W7-23a: the modules a route lazily loads, and the values that load them.
    tsx_react_router_lazy_module_gains_a_default_named_unlike_its_file,
    javascript_vue_router_lazy_view_appears_in_its_folder,
    javascript_vue_router_lazy_module_gains_its_default,
    typescript_angular_lazy_component_gains_its_class,
    tsx_react_router_picked_export_module_appears_beside_the_router,
    tsx_react_router_picked_export_gains_its_export,
    tsx_react_router_barrel_pages_appear_below_their_barrels,
    tsx_react_router_barrel_pages_gain_their_export,
    tsx_react_router_upstream_barrel_pages_appear,
    tsx_react_router_barrel_pages_go,
    tsx_react_router_lazy_module_re_points_the_page_it_forwards,
    tsx_react_router_barrel_page_appears_one_level_below,
    tsx_react_router_upstream_lazy_modules_appear,
    javascript_vue_router_upstream_lazy_views_appear,
    typescript_angular_upstream_lazy_components_appear,
    typescript_angular_child_loads_its_layout_class,
    tsx_react_router_lazy_module_goes,
    tsx_react_lazy_value_module_appears_named_unlike_the_value,
    tsx_react_lazy_value_module_appears_beside_a_namesake,
    tsx_react_lazy_value_module_gains_its_default,
    tsx_react_lazy_value_barrel_page_appears,
    jsx_react_lazy_value_in_a_route_table_module_appears,
    tsx_react_lazy_value_barrel_re_points,
    tsx_react_lazy_value_upstream_modules_appear,
    tsx_react_lazy_value_module_moves_its_default,
    tsx_react_lazy_value_modules_go,
    tsx_react_lazy_value_barrel_page_moves_its_default,
    tsx_react_router_data_router_lazy_module_moves_its_default,
    tsx_react_router_501_lazy_routes_wait_for_one_module,
    // W7-23b: a navigation call relinks when a route appears, goes or moves.
    tsx_tanstack_route_appears_for_a_parked_call,
    tsx_tanstack_route_appears_for_501_parked_calls,
    tsx_tanstack_route_appears_in_a_new_folder,
    tsx_tanstack_upstream_route_appears,
    tsx_tanstack_route_file_becomes_a_layout,
    javascript_vue_router_route_gains_the_name_a_call_pushes,
    javascript_vue_router_route_loses_the_name_a_call_pushes,
    javascript_vue_router_route_appears_for_a_parked_push,
    javascript_vue_router_upstream_route_appears,
    jsx_react_router_table_route_appears_for_a_parked_navigation,
    tsx_react_router_route_constant_rename_rebinds_navigation,
    tsx_react_router_route_constant_names_a_parked_call,
    typescript_angular_second_route_at_a_path_makes_the_call_ambiguous,
    typescript_angular_competing_route_goes,
    typescript_angular_second_redirect_of_a_path_makes_the_call_ambiguous,
    typescript_angular_mount_only_file_redirect_moves,
    typescript_angular_route_constant_builds_another_path,
    typescript_angular_route_appears_where_a_navigate_points,
    typescript_angular_routes_file_appears_for_a_parked_navigate,
    typescript_angular_upstream_route_appears,
    typescript_angular_routes_file_goes,
    typescript_angular_router_link_routes_file_appears,
    tsx_nextjs_page_appears_for_a_parked_push,
    tsx_nextjs_upstream_page_appears,
    tsx_nextjs_static_page_takes_the_call_from_a_parameter_page,
    tsx_nextjs_static_page_goes,
    typescript_expo_screen_appears_for_a_parked_push,
    typescript_expo_screen_takes_the_call_from_a_catch_all,
    javascript_sveltekit_page_appears_beside_its_server_file,
    javascript_sveltekit_upstream_page_appears,
    javascript_react_router_markup_route_appears_for_a_parked_push,
    javascript_react_router_conditional_arm_appears,
    jsx_react_router_parameter_route_took_the_call,
    jsx_react_router_tie_goes_away,
    tsx_react_router_layout_default_import_moves,
    // W7-23c: angular.json and nx.json are JavaScript control inputs.
    typescript_angular_workspace_marker_appears,
    typescript_angular_cli_workspace_marker_appears,
    typescript_angular_workspace_marker_goes,
    typescript_angular_router_link_workspace_marker_appears,
    typescript_angular_workspace_marker_appears_in_a_subfolder,
    arkts_ohpm_dependency_appears,
    arkts_ohpm_dependency_goes,
    arkts_ohpm_dependency_retargets,
    arkts_ohpm_main_changes,
    arkts_ohpm_manifest_appears,
    arkts_ohpm_main_manifest_the_budget_refused_shrinks,
    arkts_ohpm_main_manifest_the_budget_refused_beside_an_index_shrinks,
    arkts_ohpm_main_manifest_the_budget_refused_keeps_its_module_and_shrinks,
    arkts_ohpm_main_manifest_grows_past_the_budget_and_keeps_its_module,
    arkts_relative_import_target_appears,
    arkts_extend_decorator_added_elsewhere,
    arkts_extend_decorator_removed_elsewhere,
    arkts_state_decorator_toggles,
    arkts_router_page_renamed,
    nix_directory_import_default_appears,
    nix_directory_import_default_goes,
    nix_option_declared_elsewhere_changes,
    terraform_module_source_changes,
    terraform_module_entry_file_appears,
    terraform_remote_state_default_changes,
    terraform_variable_declared_in_the_same_dir_appears,
    // W7-24 cost (OD-B73): one case per fact of the Terraform wiring gate.
    terraform_remote_state_component_literal_changes,
    terraform_remote_state_component_variable_changes,
    terraform_module_declared_in_another_directory_appears,
    terraform_module_declared_in_another_directory_goes,
    terraform_module_input_variable_appears,
    terraform_module_input_variable_renamed,
    terraform_module_output_appears,
    terraform_module_entry_file_goes,
    terraform_module_entry_file_without_wiring_appears,
    terraform_same_named_module_blocks_swap,
    terraform_comment_edit_keeps_every_bridge,
    terraform_module_source_changes_for_a_use_elsewhere,
    terraform_remote_state_component_literal_changes_for_a_use_elsewhere,
    terraform_remote_state_component_variable_changes_for_a_use_elsewhere,
    terraform_remote_state_default_changes_for_a_use_elsewhere,
    terraform_remote_state_component_variable_gets_a_twin,
    erlang_behaviour_added,
    erlang_behaviour_removed,
    erlang_callback_declared_elsewhere,
    erlang_callback_added,
    erlang_app_src_appears,
    erlang_app_src_goes,
    // W7-24 (OD-B57, OD-B58): an imported value's call reaches the class its
    // file means; an Erlang macro use binds only a `-define` of its name.
    typescript_imported_value_class_import_re_points,
    typescript_imported_value_class_changes,
    typescript_imported_value_file_comes_to_declare_its_class,
    typescript_imported_value_declaring_module_appears,
    typescript_imported_value_declaring_module_goes,
    javascript_imported_value_class_import_re_points,
    javascript_imported_value_declaring_module_appears,
    javascript_imported_value_declaring_module_goes,
    erlang_macro_use_binds_a_define_its_module_gains,
    erlang_macro_use_loses_its_header_define,
    erlang_macro_use_second_header_define_appears,
    erlang_parked_macro_use_ignores_an_added_type_alias,
    // W7-31 (OD-B69, OD-B71): a reference through an import binding follows
    // the module it binds (lane B).
    typescript_imported_value_annotation_changes,
    typescript_imported_object_literal_binding_re_points,
    typescript_imported_object_literal_binding_callback_re_points,
    typescript_imported_object_literal_member_re_binds,
    typescript_imported_value_commented_import_comes_first,
    typescript_imported_value_namesake_comes_ahead,
    tsx_imported_value_class_import_re_points,
    jsx_imported_value_class_import_re_points,
    vue_imported_value_class_import_re_points,
    arkts_imported_value_class_import_re_points,
    typescript_aliased_imported_value_class_import_re_points,
    typescript_default_imported_value_class_import_re_points,
    python_imported_value_class_changes,
    python_imported_value_assignments_trade_places,
    typescript_imported_value_class_barrel_re_points,
    typescript_imported_value_class_barrel_re_points_beside_a_body_edit,
    typescript_imported_value_501_calls_follow_a_class_change,
    typescript_imported_value_call_beside_a_shadowing_local,
    python_imported_value_module_goes,
    typescript_imported_value_module_goes,
    typescript_imported_value_module_appears,
    typescript_imported_value_module_body_edit,
    // W7-28: a JSX tag in a `.js` file renders as in `.jsx`.
    javascript_rendered_component_appears,
    javascript_rendered_component_file_deleted,
    javascript_tag_removed,
    javascript_tag_becomes_a_parameter_body_edit,
    javascript_jsx_tag_forwarding_index_re_points,
    javascript_react_lazy_value_module_gains_its_default,
    javascript_react_lazy_value_tag_after_a_namesake_reference,
    // W9-00 row 27: the steps a sync keeps.
    row27_go_method_contains_keeps_its_output,
    row27_go_implements_keeps_its_output,
    row27_field_edges_keeps_its_output,
    row27_closure_coll_edges_keeps_its_output,
    row27_tier_edges_keeps_its_output,
    row27_test_request_edges_keeps_its_output,
    row27_emitter_edges_keeps_its_output,
    row27_render_edges_keeps_its_output,
    row27_jsx_edges_keeps_its_output,
    row27_vue_edges_keeps_its_output,
    row27_svelte_kit_edges_keeps_its_output,
    row27_arkui_routes_keeps_its_output,
    row27_cpp_edges_keeps_its_output,
    row27_iface_edges_keeps_its_output,
    row27_kotlin_expect_actual_keeps_its_output,
    row27_fabric_native_edges_keeps_its_output,
    row27_expo_x_plat_edges_keeps_its_output,
    row27_mybatis_edges_keeps_its_output,
    row27_gin_edges_keeps_its_output,
    row27_thunk_edges_keeps_its_output,
    row27_registry_edges_keeps_its_output,
    row27_rtk_edges_keeps_its_output,
    row27_pinia_edges_keeps_its_output,
    row27_vuex_edges_keeps_its_output,
    row27_celery_edges_keeps_its_output,
    row27_spring_edges_keeps_its_output,
    row27_mediatr_edges_keeps_its_output,
    row27_sidekiq_edges_keeps_its_output,
    row27_erlang_behaviour_edges_keeps_its_output,
    row27_c_fn_ptr_edges_keeps_its_output,
    row27_goframe_edges_keeps_its_output,
    row27_go_func_field_edges_keeps_its_output,
    row27_expo_router_return_edges_keeps_its_output,
    row27_next_link_edges_keeps_its_output,
    row27_react_router_link_edges_keeps_its_output,
    row27_angular_template_edges_keeps_its_output,
    row27_svelte_kit_page_edges_keeps_its_output,
    row27_nix_option_edges_keeps_its_output,
    row27_typescript_comment_keeps_the_scans,
    row27_erlang_comment_keeps_the_behaviour_step,
    row27_nix_comment_keeps_the_option_step,
    row27_nix_cascaded_edge_is_written_back,
    row27_c_include_changes_after_a_tsx_edit,
    row27_angular_template_changes_after_another_edit,
    row27_a_new_language_runs_the_stage_whole,
    row27_a_control_input_runs_the_stage_whole,
    row27_a_file_starts_to_emit,
    row27_a_dispatcher_body_changes_its_field,
    row27_a_framework_change_runs_the_stage_whole,
    swift_operator_member_call_body_edit,
    swift_try_operator_member_call_body_edit,
    dart_constructor_invocation_body_edit,
    csharp_preprocessor_branch_body_edit,
    cfml_function_with_a_numeric_attribute_body_edit,
    erlang_local_call_body_edit,
    php_cast_and_clone_body_edit,
    tsx_same_folder_namesake_added,
    tsx_own_declaration_removed,
    vue_sibling_folder_component_added,
    tsx_folder_gains_a_second_namesake,
    tsx_dollar_named_wrapper_comes_to_wrap_a_link,
    tsx_route_layout_namesake_added,
    typescript_feature_arrives_in_src_build,
    typescript_feature_leaves_src_build,
    javascript_build_output_in_src_build_stays_out,
    godot_project_file_arrives_beside_addons,
    godot_project_file_leaves_beside_addons,
    c_cmake_build_tree_stays_out,
    c_header_gains_cpp_declaration_syntax,
    typescript_gitignore_globstar_of_three_asterisks_arrives,
    typescript_nested_worktree_arrives,
    typescript_nested_worktree_leaves,
    typescript_nested_worktree_pointer_goes,
    typescript_nested_worktree_pointer_arrives,
    javascript_block_local_moves_out_of_the_calling_block,
    typescript_param_renamed_unshadows_an_import,
    typescript_imported_class_choice_follows_the_import,
    typescript_imported_class_choice_follows_the_import_back,
    typescript_namespace_class_gains_the_method,
    typescript_namespace_class_loses_the_method,
    typescript_array_element_type_changes,
    typescript_indexed_property_leaves_its_type,
    typescript_element_receiver_past_the_tail_ceiling,
    typescript_element_receiver_inherits_past_the_tail_ceiling,
    typescript_namespace_typed_locals_link_when_the_module_is_added,
    typescript_namespace_typed_locals_link_when_the_module_is_restored,
    typescript_namespace_typed_locals_link_when_an_edit_gives_the_module_the_class,
    typescript_array_element_call_links_when_its_class_module_is_added,
    typescript_indexed_property_type_follows_its_barrels,
    typescript_indexed_property_type_follows_its_barrels_back,
    typescript_renamed_import_receivers_wake_past_the_tail_ceiling,
    typescript_renamed_import_receivers_lose_the_method,
    typescript_namespace_typed_receivers_through_barrels_wake_past_the_tail_ceiling,
    typescript_namespace_typed_receivers_through_barrels_lose_the_class,
    typescript_supertype_gains_the_method_past_the_tail_ceiling,
    typescript_supertype_loses_the_method_past_the_tail_ceiling,
    typescript_barrel_renamed_class_gains_the_method_past_the_tail_ceiling,
    typescript_barrel_renamed_class_loses_the_method_past_the_tail_ceiling,
    typescript_indexed_property_class_through_a_namespace_barrel_gains_the_method,
    typescript_indexed_property_class_through_a_namespace_barrel_loses_the_method,
    typescript_unseen_field_element_class_gets_a_namesake_without_the_method,
    typescript_unseen_field_element_class_loses_a_namesake_without_the_method,
    typescript_imported_values_class_gains_the_method,
    typescript_imported_values_class_loses_the_method,
    typescript_default_import_module_stops_stating_its_default,
    typescript_default_import_module_states_its_default_again,
    javascript_local_added_shadows_an_import,
    typescript_imported_function_becomes_an_object_with_the_member,
    typescript_namespace_renamed_merges_with_an_imported_function,
    typescript_namespace_renamed_off_an_imported_function,
    typescript_merged_namespace_moves_into_another,
    typescript_nested_namespace_moves_to_the_top_level,
    typescript_namespace_rename_takes_501_calls_through_an_import,
    typescript_scoped_package_module_appears_after_its_importer,
    component_import_target_appears,
    typescript_folder_index_appears_beside_and_above_its_importers,
    module_importers_of_a_barrel_converge_when_it_is_deleted,
    module_importers_of_a_barrel_converge_when_it_comes_back,
    module_importers_of_a_barrel_converge_when_it_appears,
    vue_project_barrel_is_added_after_its_importers,
    vue_project_barrel_is_deleted,
    javascript_modules_read_from_base_url_appear_after_their_importers,
    javascript_modules_read_from_base_url_gain_what_their_importers_import,
    javascript_rooted_modules_appear_after_their_importers,
    javascript_nearest_config_base_url_moves,
    javascript_base_url_only_config_appears,
    javascript_base_url_only_config_goes,
    javascript_import_of_a_typescript_module_meets_a_javascript_twin,
    javascript_import_of_a_typescript_module_loses_its_javascript_twin,
    typescript_module_imported_under_other_spellings_appears,
    typescript_paths_declaration_order_swaps,
    typescript_paths_declaration_order_swaps_back,
    typescript_barrel_gains_an_export_star_line,
    typescript_barrel_loses_an_export_star_line,
    typescript_renamed_forward_changes_its_name,
    typescript_named_reexport_module_appears,
    typescript_reexport_follows_an_inner_barrel_that_repoints_the_name,
    typescript_namespace_reexport_repoints_its_module,
    typescript_namespace_import_exported_by_clause_repoints_its_module,
    typescript_export_star_lines_swap_around_an_objects_member,
    typescript_aliased_imported_binding_repoints_its_module,
    typescript_aliased_imported_binding_stops_being_handed_on,
    #[ignore = "B-F14-CEIL: a failed module import whose name tail more than 500 failed imports share is not retried when its module appears (upstream 437b5c32, #2666, row B 42)"]
    typescript_barrel_appears_past_a_noisy_name_tail,
    typescript_barrel_of_barrels_repoints_a_name_past_a_noisy_name,
    typescript_side_effect_module_gains_an_export,
    typescript_side_effect_module_loses_its_export,
    typescript_namespace_imported_module_gains_an_export,
    typescript_namespace_imported_module_loses_its_export,
    typescript_clause_default_becomes_a_declaration,
    typescript_clause_default_becomes_an_expression,
    typescript_clause_default_after_a_comment_becomes_a_declaration,
    typescript_clause_default_after_a_comment_becomes_an_expression,
    typescript_clause_default_destructured_binding_becomes_a_constant,
    typescript_clause_default_constant_becomes_a_destructured_binding,
    typescript_clause_default_interface_becomes_a_class,
    typescript_clause_default_class_becomes_an_interface,
    typescript_clause_default_enum_becomes_a_function,
    typescript_clause_default_function_becomes_an_enum,
    typescript_clause_default_enum_becomes_a_function_beside_an_export,
    typescript_clause_default_function_becomes_an_enum_beside_an_export,
    typescript_clause_default_on_the_next_line_interface_becomes_a_class,
    typescript_clause_default_on_the_next_line_class_becomes_an_interface,
    javascript_clause_commonjs_default_destructured_binding_becomes_a_constant,
    javascript_clause_commonjs_default_constant_becomes_a_destructured_binding,
    typescript_default_import_interface_becomes_a_class,
    typescript_default_import_class_becomes_an_interface,
    typescript_default_import_destructured_binding_becomes_a_constant,
    typescript_default_import_constant_becomes_a_destructured_binding,
    typescript_default_import_of_a_clause_default_interface_becomes_a_class,
    typescript_default_import_of_a_clause_default_class_becomes_an_interface,
    typescript_clause_default_of_a_clause_form_interface_becomes_a_class,
    typescript_clause_default_of_a_clause_form_class_becomes_an_interface,
    typescript_default_beside_a_member_gains_a_top_level_declaration,
    typescript_default_beside_a_member_loses_its_top_level_declaration,
    typescript_default_moves_out_of_a_namespace,
    typescript_default_moves_into_a_namespace,
    typescript_default_gains_a_namespace_block_around_it,
    typescript_default_loses_the_namespace_block_around_it,
    typescript_default_gains_a_module_block_around_it,
    typescript_default_loses_the_module_block_around_it,
    typescript_namespace_around_a_default_gets_a_dotted_name,
    typescript_namespace_around_a_default_loses_its_dotted_name,
    typescript_module_beside_an_export_star_gains_a_clause_default,
    typescript_module_beside_an_export_star_loses_its_clause_default,
    vue_alias_read_by_a_typescript_and_a_vue_importer_meets_an_edit,
    vue_alias_read_by_a_vue_importer_alone_meets_an_edit,
    typescript_default_moves_out_of_an_iife,
    typescript_default_moves_into_an_iife,
    typescript_default_loses_the_if_block_around_it,
    typescript_default_gains_an_if_block_around_it,
    typescript_default_function_expression_becomes_a_declaration,
    typescript_default_declaration_becomes_a_function_expression,
    typescript_default_moves_from_a_function_body_into_a_block,
    typescript_default_moves_from_a_block_into_a_function_body,
    typescript_default_moves_from_a_block_into_an_iife,
    typescript_default_moves_from_an_iife_into_a_block,
    typescript_default_moves_from_an_iife_into_a_function_body,
    typescript_default_moves_from_a_function_body_into_an_iife,
    typescript_default_declaration_beside_an_iife_gains_a_body,
    typescript_default_declaration_beside_an_iife_loses_its_body,
    javascript_module_exports_moves_out_of_the_iife,
    javascript_module_exports_moves_into_the_iife,
    typescript_namespace_around_a_default_gets_a_non_ascii_name,
    typescript_namespace_around_a_default_loses_its_non_ascii_name,
    typescript_default_trades_places_with_a_signature,
    typescript_default_destructured_binding_becomes_a_constant,
    typescript_default_trades_places_with_a_destructured_binding,
    typescript_default_comes_out_of_a_misread_component,
    typescript_default_goes_into_a_misread_component,
    typescript_default_moves_out_of_an_object_returning_callback,
    typescript_default_moves_into_an_object_returning_callback,
    typescript_default_class_gains_a_decorator,
    typescript_default_class_loses_its_decorator,
    typescript_default_class_gains_a_decorator_line,
    typescript_default_class_loses_its_decorator_line,
    typescript_default_after_type_arguments_loses_a_semicolon,
    typescript_default_after_type_arguments_gains_a_semicolon,
    typescript_default_after_type_arguments_becomes_an_arrows_body,
    typescript_default_an_arrows_body_becomes_a_declaration,
    typescript_default_moves_out_of_a_function_type_returning_callback,
    typescript_default_moves_into_a_function_type_returning_callback,
    typescript_default_leaves_a_named_balanced_misread,
    typescript_default_enters_a_named_balanced_misread,
    typescript_default_beside_a_component_gains_an_apostrophe,
    typescript_default_beside_a_component_loses_its_apostrophe,
    typescript_default_gains_a_second_declaration,
    typescript_default_loses_its_second_declaration,
    typescript_param_default_call_added,
    typescript_param_default_call_removed,
    typescript_initializer_function_value_renamed,
    typescript_class_property_initializer_changes,
    rust_static_initializer_call_changes,
    java_field_initializer_function_value_renamed,
    kotlin_property_initializer_function_value_renamed,
    typescript_property_namesake_added_beside_a_wrapped_parameter_call,
    tsx_parent_param_stops_destructuring,
    tsx_top_level_destructure_removed,
    tsx_test_callback_local_renamed,
    jsx_wrapped_component_renamed,
    jsx_wrapped_component_file_appears,
    jsx_module_constant_renamed,
    python_module_file_added_later,
    python_module_file_removed,
    python_module_swapped_for_package,
    python_submodule_file_added_later,
    python_relative_module_file_removed,
    python_relative_module_swapped_for_package,
    python_relative_module_added,
    python_relative_module_added_past_the_tail_ceiling,
    python_relative_package_init_added,
    python_grandparent_package_init_added,
    python_aliased_submodule_added_later,
    python_aliased_submodule_removed,
    python_aliased_submodule_added_past_the_tail_ceiling,
    python_aliased_submodule_removed_past_the_tail_ceiling,
    python_aliased_submodule_added_beside_a_namesake,
    python_aliased_submodule_removed_beside_a_namesake,
    python_package_binding_added,
    python_package_binding_removed,
    python_package_reexport_added,
    python_package_reexport_removed,
    python_package_reexport_source_gains_the_name,
    python_package_reexport_source_loses_the_name,
    python_package_reexport_source_added,
    python_package_reexport_source_removed,
    python_package_reexport_chain_end_gains_the_name,
    python_package_reexport_chain_end_loses_the_name,
    python_package_star_alias_module_added,
    python_package_star_alias_package_added,
    python_package_star_chain_end_gains_the_name,
    python_package_star_chain_end_loses_the_name,
    python_package_star_then_named_reexport_end_gains_the_name,
    python_package_star_then_named_reexport_end_loses_the_name,
    python_package_star_chain_end_added,
    python_package_star_chain_end_removed,
    python_package_star_chain_end_gains_the_name_for_many_importers,
    python_package_star_chain_end_loses_the_name_for_many_importers,
    python_package_star_chain_end_gains_the_name_as_the_package_gains_an_import,
    python_package_star_chain_end_loses_the_name_as_the_package_drops_an_import,
    python_package_star_source_lists_the_name_as_the_package_is_touched,
    python_package_star_source_unlists_the_name_as_the_package_is_touched,
    python_package_star_import_added_beside_the_submodule,
    python_package_star_import_removed_beside_the_submodule,
    #[ignore = "B-F14-PYSYNC: a re-export chain that renames on the way wakes the package's importers by no name the change touched"]
    python_package_renaming_chain_end_gains_the_name,
    #[ignore = "B-F14-PYSYNC: a re-export chain that renames on the way wakes the package's importers by no name the change touched"]
    python_package_renaming_chain_end_gains_the_name_as_the_package_is_touched,
    #[ignore = "B-F14-PYSYNC: a re-export chain that renames on the way wakes the package's importers by no name the change touched"]
    python_package_renaming_chain_end_gains_the_name_as_a_package_value_changes,
    #[ignore = "B-F14-PYSYNC: a re-export chain link found by the module path's suffix has no edge sync can walk back"]
    python_package_chain_through_a_suffix_found_module_gains_the_name,
    #[ignore = "B-F14-PYSYNC: a name parked under its alias wakes by no name its module comes to bind"]
    python_aliased_name_parked_until_the_package_defines_it,
    #[ignore = "B-F14-PYSYNC: a name parked under its alias wakes by no name its module comes to bind"]
    python_aliased_name_parked_until_the_module_defines_it,
    #[ignore = "B-F14-PYSYNC: a name parked under its alias wakes by no name its module comes to bind"]
    python_aliased_name_parked_until_the_reexport_source_defines_it,
    #[ignore = "B-F14-CEIL: a module key more than 500 parked imports share"]
    python_module_file_added_past_the_import_retry_ceiling,
    python_import_moves_into_function,
    python_import_moves_to_module_level,
    python_imported_module_gains_used_name,
    python_module_level_rebinding_removed,
    python_base_binds_attribute_added,
    python_base_binds_attribute_removed,
    python_base_binds_attribute_value_changes,
    python_base_binds_attribute_parameter_shadows_value,
    python_base_binds_attribute_imported_value_added,
    python_base_binds_attribute_import_moves,
    python_base_binds_attribute_removed_past_the_ceiling,
    python_builtin_name_import_added,
    python_root_module_added_past_the_tail_ceiling,
    python_root_module_removed_past_the_tail_ceiling,
    python_package_global_gains_an_external_write,
    python_nested_package_global_gains_an_external_write,
    python_nested_module_global_retyped_in_its_module,
    python_overload_impl_added_later,
    python_overload_impl_removed,
    python_overload_decorator_added_in_place,
    python_overload_decorator_removed_in_place,
    python_overload_alias_flips,
}

// X08 (OD-B15): Unix-only cases outside the matrix, since a directory named
// `C:outside` exists only there. The `.rs` file under it appearing, then
// leaving: each sync must equal a fresh index.
#[cfg(unix)]
#[test]
fn rust_cargo_drive_letter_directory_source_appears() {
    run_case(
        "rust_cargo_drive_letter_directory_source_appears",
        &cases::rust_cargo_drive_letter_directory_source_appears(),
    );
}

#[cfg(unix)]
#[test]
fn rust_cargo_drive_letter_directory_source_leaves() {
    run_case(
        "rust_cargo_drive_letter_directory_source_leaves",
        &cases::rust_cargo_drive_letter_directory_source_leaves(),
    );
}

// The same for the JavaScript control inputs, Unix-only for the same
// reason: the `.ts` file under a directory named `C:web` appearing, then
// leaving, with the Angular workspace marker beside it never read. Each
// sync must equal a fresh index.
#[cfg(unix)]
#[test]
fn typescript_angular_drive_letter_directory_source_appears() {
    run_case(
        "typescript_angular_drive_letter_directory_source_appears",
        &cases::typescript_angular_drive_letter_directory_source_appears(),
    );
}

#[cfg(unix)]
#[test]
fn typescript_angular_drive_letter_directory_source_leaves() {
    run_case(
        "typescript_angular_drive_letter_directory_source_leaves",
        &cases::typescript_angular_drive_letter_directory_source_leaves(),
    );
}

// A workspace entry naming a directory `C:web`, Unix-only for the same
// reason: the workspace loader refuses it by the same lexical rule, so the
// manifest's edits, deletion and arrival move no member. Each sync must
// equal a fresh index.
#[cfg(unix)]
#[test]
fn typescript_drive_named_workspace_member_renames_its_package() {
    run_case(
        "typescript_drive_named_workspace_member_renames_its_package",
        &cases::typescript_drive_named_workspace_member_renames_its_package(),
    );
}

#[cfg(unix)]
#[test]
fn typescript_drive_named_workspace_glob_member_renames_its_package() {
    run_case(
        "typescript_drive_named_workspace_glob_member_renames_its_package",
        &cases::typescript_drive_named_workspace_glob_member_renames_its_package(),
    );
}

#[cfg(unix)]
#[test]
fn typescript_drive_named_workspace_member_manifest_is_deleted() {
    run_case(
        "typescript_drive_named_workspace_member_manifest_is_deleted",
        &cases::typescript_drive_named_workspace_member_manifest_is_deleted(),
    );
}

#[cfg(unix)]
#[test]
fn typescript_drive_named_workspace_member_manifest_appears() {
    run_case(
        "typescript_drive_named_workspace_member_manifest_appears",
        &cases::typescript_drive_named_workspace_member_manifest_appears(),
    );
}

// Unix-only cases outside the matrix (#363), since only there can a name
// hold a `\`; the `/proc` link is Linux's. Each sync must equal a fresh
// index, and no index may hold the name.
macro_rules! literal_cases {
    ($($(#[$attr:meta])* $name:ident,)*) => {
        $(
            $(#[$attr])*
            #[test]
            fn $name() {
                run_case(stringify!($name), &cases::$name());
            }
        )*
    };
}

literal_cases! {
    #[cfg(unix)]
    unstorable_dir_appears,
    #[cfg(unix)]
    unstorable_dir_leaves,
    #[cfg(unix)]
    unstorable_dir_leading_outside_appears,
    #[cfg(unix)]
    escaping_name_appears,
    #[cfg(unix)]
    alias_name_appears,
    #[cfg(target_os = "linux")]
    proc_link_appears,
}

/// An index built before the module-surface rows existed (W4a-F3) can hold
/// an edge an older sync left stale: such a sync re-extracted a barrel that
/// came to forward another module and never refreshed the barrel's importers.
/// The test fakes that index (the barrel indexed with its new text, its
/// importer's edges set back to go the old way, no marker and no rows), then
/// an unrelated edit is synced: both drivers must reconcile every
/// JavaScript-family file, match a fresh index, and leave the rows and marker
/// a fresh index writes. A re-export is an import node of its barrel since
/// upstream #2526, so the barrel is indexed with its new text rather than its
/// file row alone made to say it.
#[test]
fn surface_bootstrap_reconciles_an_index_built_before_the_rows() {
    const A: &str = "export function safeParse(value: unknown) {\n  return value;\n}\n";
    const B: &str = "export function safeParse(value: unknown) {\n  return [value];\n}\n";
    const USE: &str = "import { safeParse } from './index';\n\nexport function check() {\n  return safeParse(1);\n}\n";
    const TO_B: &str = "export * from './b';\n";
    const OTHER: &str = "export const other = 2;\n";
    let before = [
        ("src/a.ts", A),
        ("src/b.ts", B),
        ("src/index.ts", TO_B),
        ("src/use.ts", USE),
        ("src/other.ts", "export const other = 1;\n"),
    ];
    let index_stale = |label: &str| {
        let mut project = before
            .iter()
            .fold(
                support::Project::named(label),
                |project, (path, contents)| project.file(path, contents),
            )
            .index();
        let id_of = |selector: &str| {
            let nodes = project.graph().nodes_matching(selector);
            assert_eq!(nodes.len(), 1, "{selector}");
            nodes[0].id.clone()
        };
        let old_target = id_of("function safeParse @src/a.ts");
        let new_target = id_of("function safeParse @src/b.ts");
        let check = id_of("function check");
        let db = project.db();
        let conn = rusqlite::Connection::open(&db).unwrap();
        // The importer's call and its import binding, as the older sync
        // left them: on the module the barrel no longer forwards.
        let updated = conn
            .execute(
                "UPDATE edges SET target = ?1 WHERE target = ?2 AND source IN (?3, 'file:src/use.ts')",
                rusqlite::params![old_target, new_target, check],
            )
            .unwrap();
        assert_eq!(updated, 2);
        conn.execute(
            "DELETE FROM project_metadata WHERE substr(key, 1, 17) = 'js_module_surface'",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        project.reload();
        assert!(
            !project
                .graph()
                .edges_matching("function check", "calls", "function safeParse @src/a.ts")
                .is_empty(),
            "the faked index keeps the stale edge\n{}",
            project.graph().report()
        );
        project.write("src/other.ts", OTHER);
        project
    };

    let mut cli = index_stale("cli");
    cli.sync();
    let mut watch = index_stale("watch");
    watcher_sync(&watch, &["src/other.ts"]);
    watch.reload();

    let fresh = [
        ("src/a.ts", A),
        ("src/b.ts", B),
        ("src/index.ts", TO_B),
        ("src/use.ts", USE),
        ("src/other.ts", OTHER),
    ]
    .iter()
    .fold(
        support::Project::named("fresh"),
        |project, (path, contents)| project.file(path, contents),
    )
    .index();
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        let actual = canonicalize_db(&project.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            panic!(
                "[{driver}] the reconciled index differs from a fresh one\n{}{diff}",
                readable_difference(fresh.graph(), project.graph()),
            );
        }
    }
    let surface_rows = support::project_metadata_with_prefix(&fresh.db(), "js_module_surface");
    assert!(
        surface_rows
            .iter()
            .any(|(key, _)| key == "js_module_surface_version"),
        "{surface_rows:?}"
    );
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        assert_eq!(
            support::project_metadata_with_prefix(&project.db(), "js_module_surface"),
            surface_rows,
            "[{driver}] module-surface rows"
        );
    }
}

/// W7-20: an index whose synthesis marker is the last version's (17, before
/// the tier passes) recomputes the stage on its next sync, with nothing
/// changed: the test fakes that index (its tier edges deleted, the marker
/// set back), and both drivers must draw the tier edge, match a fresh
/// index and write this version's marker.
#[test]
fn tier_passes_recompute_an_index_of_the_last_synthesis_version() {
    const APP: &str = "import express from 'express';\nconst app = express();\napp.post('/api/users', createUser);\nfunction createUser(req, res) {}\n";
    const FORM: &str =
        "export function submit() {\n  return fetch('/api/users', { method: 'POST' });\n}\n";
    let tree = [
        (
            "package.json",
            "{\"name\":\"app\",\"private\":true,\"dependencies\":{\"express\":\"^4.0.0\"}}\n",
        ),
        ("apps/api/app.ts", APP),
        ("apps/web/form.ts", FORM),
    ];
    let edge = |graph: &Graph| {
        graph
            .edges_matching(
                "function submit",
                "calls",
                "route apps/api/app.ts::POST:/api/users",
            )
            .into_iter()
            .any(|edge| edge.metadata["synthesizedBy"] == "http-client")
    };
    let index_old = |label: &str| {
        let mut project = tree
            .iter()
            .fold(
                support::Project::named(label),
                |project, (path, contents)| project.file(path, contents),
            )
            .index();
        let conn = rusqlite::Connection::open(project.db()).unwrap();
        let deleted = conn
            .execute(
                "DELETE FROM edges WHERE metadata LIKE '%\"synthesizedBy\":\"http-client\"%'",
                [],
            )
            .unwrap();
        assert_eq!(deleted, 1, "the fresh index draws the tier edge");
        let updated = conn
            .execute(
                "UPDATE project_metadata SET value = '17' WHERE key = 'synthesis_version'",
                [],
            )
            .unwrap();
        assert_eq!(updated, 1);
        conn.close().unwrap();
        project.reload();
        assert!(!edge(project.graph()), "{}", project.graph().report());
        project
    };

    let mut cli = index_old("cli");
    cli.sync();
    let mut watch = index_old("watch");
    watcher_sync(&watch, &[]);
    watch.reload();

    let fresh = tree
        .iter()
        .fold(
            support::Project::named("fresh"),
            |project, (path, contents)| project.file(path, contents),
        )
        .index();
    assert!(edge(fresh.graph()), "{}", fresh.graph().report());
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        assert!(
            edge(project.graph()),
            "[{driver}]\n{}",
            project.graph().report()
        );
        let actual = canonicalize_db(&project.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            panic!(
                "[{driver}] the recomputed index differs from a fresh one\n{}{diff}",
                readable_difference(fresh.graph(), project.graph()),
            );
        }
        assert_eq!(
            support::project_metadata_with_prefix(&project.db(), "synthesis_version"),
            [("synthesis_version".to_string(), "25".to_string())],
            "[{driver}]"
        );
    }
}

/// The edges the tier passes synthesize (`http-client`, `queue-job`,
/// `event-bus`, `test-request`), each by its ends' natural keys, with its
/// line, column and metadata.
fn tier_edges(graph: &Graph) -> BTreeSet<String> {
    graph
        .edges
        .iter()
        .filter(|edge| {
            matches!(
                edge.metadata
                    .get("synthesizedBy")
                    .and_then(serde_json::Value::as_str),
                Some("http-client" | "queue-job" | "event-bus" | "test-request")
            )
        })
        .map(|edge| {
            format!(
                "{} -[{}]-> {} at {:?}:{:?} {}",
                graph.describe(&edge.source),
                edge.kind,
                graph.describe(&edge.target),
                edge.line,
                edge.col,
                edge.metadata
            )
        })
        .collect()
}

/// W7-20 (KEEP-RUST): the tier pass resolves a client's import among the
/// indexed files, so an excluded import candidate appearing beside the
/// indexed one, or going, leaves the tier passes' edges as a fresh index
/// draws them, through both drivers and in both directions. The whole index
/// converges there too (`typescript_tier_excluded_import_candidate_appears`
/// and `…_goes`), since base import resolution takes the indexed candidates
/// alone as well (W7-27).
#[test]
fn tier_edges_converge_beside_an_excluded_import_candidate() {
    for (name, case) in [
        (
            "appears",
            cases::typescript_tier_excluded_import_candidate_appears(),
        ),
        (
            "goes",
            cases::typescript_tier_excluded_import_candidate_goes(),
        ),
    ] {
        let final_tree = case.final_tree();
        let mut cli = case.index_before("cli");
        Case::apply(&mut cli, &case.edit);
        cli.sync();
        let mut watch = case.index_before("watch");
        let changed = Case::apply(&mut watch, &case.edit);
        watcher_sync(&watch, &changed);
        watch.reload();
        let fresh = final_tree
            .iter()
            .fold(Project::named("fresh"), |project, (path, contents)| {
                project.file(path, contents)
            })
            .index();
        let expected = tier_edges(fresh.graph());
        assert!(
            expected
                .iter()
                .any(|edge| edge.contains("route server/app.ts::GET:/api/users/:id")),
            "[{name}] the fresh index draws the client's edge: {expected:#?}"
        );
        for (driver, project) in [("cli", &cli), ("watch", &watch)] {
            assert_eq!(
                tier_edges(project.graph()),
                expected,
                "[{name}] [{driver}] the tier edges differ from a fresh index's"
            );
        }
    }
}

/// An index whose Rust module rows an earlier row format wrote (no
/// `nested_mods`, marker version 1) has them rebuilt before its next sync
/// reads them: the test fakes that index (the row of `src/o.rs` without
/// its `nested_mods`, the marker set back), moves the `mod x;` of the
/// inline module `inner` to the file's top level, which lets the `pub use
/// crate::a::x;` beside it bind `x` again, and both drivers must draw the
/// call a fresh index draws and match it, rows and marker included.
#[test]
fn rust_module_rows_of_an_earlier_format_are_rebuilt_as_a_mod_line_leaves_an_inline_module() {
    const BEFORE: &str = "pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n";
    const AFTER: &str = "mod x;\npub mod inner {\n    pub use crate::a::x;\n}\n";
    let tree = [
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/a.rs", "pub mod x;\n"),
        ("src/a/x.rs", "pub fn w() {}\n"),
        ("src/lib.rs", "pub mod a;\npub mod o;\npub mod p;\n"),
        ("src/o.rs", BEFORE),
        (
            "src/p.rs",
            "use crate::o::inner::*;\npub fn go_p() {\n    x::w();\n}\n",
        ),
    ];
    let call = |graph: &Graph| {
        !graph
            .edges_matching("function go_p", "calls", "function w @src/a/x.rs")
            .is_empty()
    };
    let index_old = |label: &str| {
        let mut project = tree
            .iter()
            .fold(Project::named(label), |project, (path, contents)| {
                project.file(path, contents)
            })
            .index();
        assert!(!call(project.graph()), "{}", project.graph().report());
        let conn = rusqlite::Connection::open(project.db()).unwrap();
        let key = "rust_module:src/o.rs";
        let value: String = conn
            .query_row(
                "SELECT value FROM project_metadata WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .unwrap();
        let mut row: serde_json::Value = serde_json::from_str(&value).unwrap();
        let nested = row.as_object_mut().unwrap().remove("nested_mods");
        assert_eq!(nested, Some(serde_json::json!(["inner|x"])), "{value}");
        let updated = conn
            .execute(
                "UPDATE project_metadata SET value = ?1 WHERE key = ?2",
                [row.to_string().as_str(), key],
            )
            .unwrap();
        assert_eq!(updated, 1);
        let updated = conn
            .execute(
                "UPDATE project_metadata SET value = '1' WHERE key = 'rust_modules_version'",
                [],
            )
            .unwrap();
        assert_eq!(updated, 1);
        conn.close().unwrap();
        project.reload();
        project
    };

    let mut cli = index_old("cli");
    cli.write("src/o.rs", AFTER);
    cli.sync();
    let mut watch = index_old("watch");
    watch.write("src/o.rs", AFTER);
    watcher_sync(&watch, &["src/o.rs"]);
    watch.reload();

    let fresh = tree
        .iter()
        .map(|&(path, contents)| (path, if path == "src/o.rs" { AFTER } else { contents }))
        .fold(Project::named("fresh"), |project, (path, contents)| {
            project.file(path, contents)
        })
        .index();
    assert!(call(fresh.graph()), "{}", fresh.graph().report());
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    let fresh_rows = comparable_rows(&fresh.db(), "rust_module");
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        let actual = canonicalize_db(&project.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            panic!(
                "[{driver}] the synced index differs from a fresh one\n{}{diff}",
                readable_difference(fresh.graph(), project.graph()),
            );
        }
        assert_eq!(
            comparable_rows(&project.db(), "rust_module"),
            fresh_rows,
            "[{driver}] the Rust module rows and marker"
        );
    }
}

/// An index whose Rust module rows the second row format wrote (no order
/// of a module's `use`s of one name, each restricted item as `name|reach`,
/// no block of a `#[path]` module; marker version 2) has them rebuilt
/// before its next sync reads them: the test fakes that index (every row
/// written so, the marker set back), swaps the two `use`s of `x` in
/// `src/o.rs`, so that `crate::o::x::v()` walks into `src/b/x.rs`, which
/// holds `v`, and both drivers must draw the call a fresh index draws and
/// match it, rows and marker included: the row of `src/q.rs`, which no
/// change touches, too.
#[test]
fn rust_module_rows_that_keep_no_order_of_uses_are_rebuilt_as_two_uses_of_one_name_swap() {
    use codegraph_resolve::rust_modules::ModuleRow;
    const BEFORE: &str =
        "#[cfg(unix)]\npub use crate::a::x;\n#[cfg(not(unix))]\npub use crate::b::x;\n";
    const AFTER: &str =
        "#[cfg(unix)]\npub use crate::b::x;\n#[cfg(not(unix))]\npub use crate::a::x;\n";
    let tree = [
        (
            "Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        ("src/a.rs", "pub mod x;\n"),
        ("src/a/x.rs", "pub fn w() {}\n"),
        ("src/b.rs", "pub mod x;\n"),
        ("src/b/x.rs", "pub fn v() {}\n"),
        (
            "src/lib.rs",
            "pub mod a;\npub mod b;\npub mod o;\npub mod p;\npub mod q;\n",
        ),
        ("src/o.rs", BEFORE),
        ("src/p.rs", "pub fn go_p() {\n    crate::o::x::v();\n}\n"),
        ("src/q.rs", "pub(crate) fn u() {}\n"),
    ];
    let call = |graph: &Graph| {
        !graph
            .edges_matching("function go_p", "calls", "function v @src/b/x.rs")
            .is_empty()
    };
    let index_old = |label: &str| {
        let mut project = tree
            .iter()
            .fold(Project::named(label), |project, (path, contents)| {
                project.file(path, contents)
            })
            .index();
        assert!(!call(project.graph()), "{}", project.graph().report());
        let conn = rusqlite::Connection::open(project.db()).unwrap();
        // The second format: a `use`'s local and an item's name without
        // their `#n`, a restricted item as `name|reach`, no blocks of
        // `#[path]` modules; written as the row encoder writes a row.
        let second = |value: &str| -> String {
            let unnumbered = |name: &str| {
                name.split_once('#')
                    .map_or(name, |(base, _)| base)
                    .to_string()
            };
            let mut row = ModuleRow::decode(value).expect("a Rust module row");
            row.nested_path_mods.clear();
            row.uses = row
                .uses
                .iter()
                .map(|entry| {
                    let (head, local) = entry.rsplit_once('|').unwrap();
                    format!("{head}|{}", unnumbered(local))
                })
                .collect();
            row.reaches = row
                .reaches
                .iter()
                .map(|entry| match entry.split('|').collect::<Vec<_>>()[..] {
                    [_, name, reach] => format!("{}|{reach}", unnumbered(name)),
                    _ => entry.clone(),
                })
                .collect();
            row.encode()
        };
        let rows: Vec<(String, String)> = conn
            .prepare("SELECT key, value FROM project_metadata WHERE key LIKE 'rust_module:%'")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let faked: BTreeMap<String, String> = rows
            .iter()
            .map(|(key, value)| (key.clone(), second(value)))
            .collect();
        let o = ModuleRow::decode(&faked["rust_module:src/o.rs"]).unwrap();
        assert_eq!(
            o.uses.iter().collect::<Vec<_>>(),
            ["1||crate::a::x|x", "1||crate::b::x|x"]
        );
        assert!(
            faked
                .get("rust_module:src/q.rs")
                .is_some_and(|row| row.contains("\"reaches\":[\"u|crate\"]")),
            "{faked:?}"
        );
        for (key, value) in &faked {
            let updated = conn
                .execute(
                    "UPDATE project_metadata SET value = ?1 WHERE key = ?2",
                    [value.as_str(), key.as_str()],
                )
                .unwrap();
            assert_eq!(updated, 1);
        }
        let updated = conn
            .execute(
                "UPDATE project_metadata SET value = '2' WHERE key = 'rust_modules_version'",
                [],
            )
            .unwrap();
        assert_eq!(updated, 1);
        conn.close().unwrap();
        project.reload();
        project
    };

    let mut cli = index_old("cli");
    cli.write("src/o.rs", AFTER);
    cli.sync();
    let mut watch = index_old("watch");
    watch.write("src/o.rs", AFTER);
    watcher_sync(&watch, &["src/o.rs"]);
    watch.reload();

    let fresh = tree
        .iter()
        .map(|&(path, contents)| (path, if path == "src/o.rs" { AFTER } else { contents }))
        .fold(Project::named("fresh"), |project, (path, contents)| {
            project.file(path, contents)
        })
        .index();
    assert!(call(fresh.graph()), "{}", fresh.graph().report());
    let expected = canonicalize_db(&fresh.db()).expect("canonicalize the fresh index");
    let fresh_rows = comparable_rows(&fresh.db(), "rust_module");
    for (driver, project) in [("cli", &cli), ("watch", &watch)] {
        let actual = canonicalize_db(&project.db()).expect("canonicalize the synced index");
        if let Err(diff) = diff_canonical(&expected, &actual, None) {
            panic!(
                "[{driver}] the synced index differs from a fresh one\n{}{diff}",
                readable_difference(fresh.graph(), project.graph()),
            );
        }
        assert_eq!(
            comparable_rows(&project.db(), "rust_module"),
            fresh_rows,
            "[{driver}] the Rust module rows and marker"
        );
    }
}

/// A `codegraph sync` whose edit moves a Dart library's parts prints on
/// stderr only what any sync prints there: its progress and, asked for, its
/// phase timings. Nothing names the library's files, with a pubspec.yaml or
/// without one.
#[test]
fn a_dart_library_losing_a_part_syncs_with_no_debug_output() {
    let name = "a_dart_library_losing_a_part_syncs_with_no_debug_output";
    for case in [
        cases::dart_part_leaves_its_library_with_its_private_name(),
        cases::dart_part_moves_to_another_library_with_its_private_name(),
    ] {
        run_case_observing(name, &case, &[], |syncs| {
            let stderr = syncs.cli_stderr;
            let noise: Vec<&str> = stderr
                .lines()
                .filter(|line| !line.starts_with("codegraph-phase\t"))
                .filter(|line| line.contains("DBG") || line.contains("lib/"))
                .collect();
            assert!(
                noise.is_empty(),
                "[{name}] `codegraph sync` printed debug lines {noise:?}\n--- stderr\n{stderr}"
            );
        });
    }
}

#[test]
fn sync_matrix_covers_every_extracted_language() {
    let mut running = BTreeMap::<&str, Vec<&str>>::new();
    for (name, gap, case) in registered() {
        if gap.is_none() {
            for language in case.languages {
                running.entry(language.as_str()).or_default().push(name);
            }
        }
    }
    let missing = extracted_languages()
        .into_iter()
        .map(Language::as_str)
        .filter(|language| !running.contains_key(language))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "languages with an extractor but no running sync convergence case: {missing:?}\n\
         add a case to tests/sync_convergence/cases.rs; covered so far: {running:#?}"
    );
}

#[test]
fn sync_matrix_covers_every_change_kind() {
    let running = registered()
        .into_iter()
        .filter(|(_, gap, _)| gap.is_none())
        .map(|(_, _, case)| case.change)
        .collect::<BTreeSet<_>>();
    let missing = Change::ALL
        .into_iter()
        .filter(|change| !running.contains(change))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "change kinds with no running sync convergence case: {missing:?}"
    );
}
