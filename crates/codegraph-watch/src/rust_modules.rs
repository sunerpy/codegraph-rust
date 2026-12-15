//! What a Rust name reads of other files' module structure (upstream #3014,
//! [`codegraph_resolve::rust_modules`]), so that a sync re-resolves an
//! unchanged file as a fresh index would.
//!
//! A `use` and a module path walk the crate's modules: another file's
//! `mod` declarations (and their `#[path]` attributes), its inline modules,
//! its module-level `use`s and globs, and how far each `pub` reaches decide
//! what a name in an unchanged file means, though no node of that name
//! changes. Every full index and migration writes a row per Rust file
//! ([`ModuleRow`]: its module-level `use`s with their reach, the second and
//! later of one name in one module, and of its globs, by their order
//! (`x#2`, `*#2`: a path from another file walks the first `use` of a name
//! that names a module and links the first item they bring in), the names
//! its `use`s rename, its `mod` declarations and those that reach outside
//! their module, with the block of each `mod` line, and of each `#[path]`
//! module, of a name an inline module declares by one, its inline modules
//! (the second and later of one name in one module, cfg alternatives, as
//! `name#2`, …: a path from another file reads the first), its module-level
//! items and those whose `pub` is restricted, each by its block and its
//! place among its namesakes there, whether its braces close and its `use`s
//! read). A sync compares a changed file's row before and after the change
//! and touches the names whose reach moved; a `mod` line that moved between
//! the file's top level and an inline module, or between two, counts as one
//! that came or went at either block in each rule below that reads one. It re-resolves whole the files below a
//! module where a glob's modules can't be read and below a Rust file that
//! came or went, and every Rust file for a `#[path]` set that moved (as for
//! a manifest edit):
//!
//! - a module-level `use` that came or went (one that moved past another
//!   `use` of its name in its module, or a glob past another glob, came and
//!   went, by the row's order): the name it binds and the item
//!   its path ends in, and what a path finds in the module of that name the
//!   module's globs bring in, which the `use` shadows or no longer does
//!   (`use std::q;` beside `pub use crate::c::*;`); a module name such a
//!   `use` binds from the standard library or an outside crate is no module
//!   of the project to a step past a path's head or to another module's
//!   glob or `use`, so the files that reach it so need no touch; for one
//!   that binds a
//!   module (`pub use crate::a as m;`), whose paths end in the module's
//!   items or walk on into the modules it holds (`m::r::take` for
//!   `src/a/r.rs`), what the modules it may name pass on and what each
//!   holds below it: the modules named like
//!   the path's last segment or like a name a `use` renames to it, a
//!   file's own (a file named `lib.rs` or `main.rs` for `lib` or `main`)
//!   or an inline module of any file (whose file's items all count);
//! - a glob that came or went, `pub` or not, at any level: what it brings in
//!   (the items and the names the `use`s and globs of the modules it may
//!   name give it, all of a module it is written inside, the part that
//!   reaches it of any other, in turn), and what a path finds through the
//!   modules it brings in: what each module it may name holds below it, in
//!   turn through the modules its `use`s bind and its own globs bring in, the
//!   names of those modules (from inside a library's module, every module it
//!   holds by its file alone, `mod` line or not, as the resolver reads it; a
//!   root of another target holds only those its `mod` lines declare), and
//!   the namesakes of those names the module's other globs bring in, and
//!   those the other globs of a module that sees what the glob brings in
//!   through a glob of its own bring in there (one whose glob may name the
//!   module, from inside it, or from anywhere where what it sees passes on
//!   by `pub`, in turn), or of a module that binds one of those modules by
//!   a `use` through the glob's module (`use super::q;`, in turn through a
//!   module that passes it on), which two of one name leave to name
//!   matching and a `use` takes ahead of a glob.
//!   For a private glob that no module passes on by `pub` (none of those
//!   modules globs it by `pub`), a path's head or step finds the modules it
//!   brings in only where it reads the glob's module, in the files that
//!   module holds: what a path's head or step finds through them
//!   re-resolves at its sites in those files alone (the edges to those
//!   names, the unresolved references by their tails, the names a rename or
//!   a `let` written there takes from them), and those files re-resolve
//!   whole where the lane can't read a module the glob may name. These are
//!   touched everywhere, a superset of the files the module holds, where
//!   alone a path reads its private glob: the names the glob brings in,
//!   those of its modules, and what a `use` or another glob written in the
//!   module or below it gives whose walk reads them (its head one of them in
//!   a module that sees them, or a step to one past a part that may name
//!   such a module): a `use`'s name, its last segment and, for one that
//!   binds a module, what that module passes on
//!   and holds; for a glob (`pub use q::*;`, a child's `use super::q::*;`),
//!   what each module it may name passes on and holds.
//!   For any other glob, where the lane can't read a module the glob may
//!   name, a path through it may fall back to
//!   name matching for any name, so the files below the glob's module
//!   re-resolve whole as well, beside what the rest of the walk tells,
//!   which reads on past that module: a glob path from the standard
//!   library or an outside crate, through a `#[path]` module, through a
//!   step that names no module of the project, or whose head the module
//!   binds by such a `use`;
//!   no module the lane knows by the path's last segment; a module whose
//!   braces don't close or a `use` of which doesn't read, or that declares a
//!   `#[path]` module; a `use` it passes on that binds a module from outside
//!   the project. A path or a glob written outside the glob's module finds
//!   no item of the project there that only such a glob of the standard
//!   library or an outside crate may bring in, and no path, wherever it is
//!   written, finds a module past its head, or through another module's
//!   glob, that only such a glob may fill
//!   ([`codegraph_resolve::rust_modules`]), so the files outside need no
//!   touch for one. A `pub` glob also passes those modules on to a path
//!   through its module from elsewhere: what a path finds in them;
//! - a `#[path]` attribute or a `cfg_attr` path that came or went (on a
//!   `mod` line, or with a `mod` line or a file that holds one), or such a
//!   module that moved between the file's top level and an inline module, or
//!   between two (a glob from outside reads the block of a private one): a
//!   walk through such a module can't be followed, so what any Rust name
//!   reaches through it may move; every Rust file re-resolves whole, as it
//!   does where the walks below would read past their limit
//!   ([`LANE_READS_PER_ENTRY`]);
//! - a module declared `pub` that came or went, or whose reach changed (a
//!   `mod` line turning `pub`, `pub(…)` or private, or its inline module):
//!   what its file passes on and what it and the files below it hold;
//! - a module that came or went in a module with a glob (an inline module, a
//!   Rust file, a `pub` declaration, or a `mod` line in a file with a glob):
//!   it shadows, or no longer shadows, the module of its name the glob
//!   brings in, so what a path finds in that one; and so it does in a module
//!   that reaches it otherwise, beside that module's own glob of a
//!   namesake: one whose glob may name the module it came or went in, from
//!   inside or outside (in turn, one whose glob may name such a one), or one
//!   whose `use` path ends in the name past a path that may name that module
//!   (`use crate::c::q;`, `use super::q;`, by the `use`'s name), in turn
//!   through those that pass it on. With no other
//!   module of its name in the project (a file, `lib.rs` or `main.rs` for
//!   `lib` or `main`, an inline module, a module a `use` renames to the
//!   name), no glob brings in a namesake, and none of these is read;
//! - a module that came or went (an inline module, a `pub` declaration, a
//!   `mod` line, a Rust file) in a module whose `use` binds its name: a
//!   path finds the declared module ahead of the import (`use
//!   crate::a::x;` beside `mod x {}`), so what the `use` binds, as for a
//!   `use` that came or went; for a `mod` line, what each `use` of the name
//!   in its file binds, at the top level or in an inline module, in a file
//!   with a glob or without;
//! - a `mod` line that came or went in the root of a binary, a test, an
//!   example, a bench or a build script (`src/main.rs` too, and one named
//!   `lib.rs` or `mod.rs`: `tests/lib.rs`, `[[test]] path =
//!   "tests/mod.rs"`), whose modules the resolver reads by those lines
//!   alone: the file it names becomes a module of it, or stops being one,
//!   as if it came or went (below), in the root's own directory and, for a
//!   root not named `mod.rs`, in the directory of its name, where the
//!   modules of the module another file makes of the root live
//!   (`tests/lib/` for `tests/lib.rs` under `mod lib;` in `tests/it.rs`);
//! - an item whose restricted `pub` changed reach (`pub(super)` to `pub`),
//!   beside a namesake of the same reach or not (in another inline module,
//!   or at the same level, which the row tells apart by block and place):
//!   its name, which a glob from outside its module sees in other places;
//! - an inline module that came or went, or braces that stopped closing or a
//!   `use` that stopped reading: the file's own items, and those of the file
//!   the module shadows; for the braces or the `use`, the names its `use`s
//!   bind, the items they rename and what its globs' modules pass on, which
//!   a path through it, or through a module that globs it, reaches only
//!   while the walk follows it;
//! - a Rust file that came or went, which a module path walks through or
//!   no longer can (`crate::a::b::take` and `src/a.rs`): what each Rust
//!   file below its module's directory passes on; those files re-resolve
//!   whole, since a walk up out of them (`super::super`) climbs through it.
//!
//! Wherever a rule above reads what a module passes on, or what it and the
//! files below it hold, it reads what a path through the module finds
//! there, as the resolver reads it for the paths the rule moves: for a
//! `use` or a glob that came or went with no `pub`, the paths written in
//! its module (or a module inside it), which alone see it, unless an
//! import with a `pub` written there reads it and passes it on (`pub use
//! super::q;` in a child for `use super::q;`, in turn through imports with
//! none) or a module that globs it from inside passes it on by `pub`; for
//! one with a `pub` of any form, for one so passed on and for the other
//! rules, a path written anywhere. That
//! is the module's items, the names its module-level `use`s bind, what each
//! of its globs brings in from where it is written (all of a module it is
//! inside, the `pub` part of any other), and in turn the same of the
//! modules such a glob may name, of a module such a `use` binds (`pub use
//! crate::z as zz;`, `use crate::zz;`), which a path through it walks on
//! into, and of the files below it. A `use` or a glob with no `pub` gives
//! them only to the paths written inside its module, as Rust keeps a
//! private import there ([`Readers`]): nothing for the others, so a
//! `use` coming in `src/sync/mutex.rs` that binds `crate::runtime::task`
//! reads `task`'s `pub` imports alone, and a path from outside a module
//! never steps on through its private module `use` (`super::q::zz::w`
//! below a glob that brings `q` in names nothing). Where only some of a
//! rule's paths are written inside the module (those of a rule whose paths
//! may be written anywhere, or inside a module around it), the names the
//! `use` or glob binds count, and in place of a walk through what it binds
//! or brings in the files the module holds re-resolve whole, which holds
//! every path that reads it (`crate::p::m::q::zz::w()` in `src/p/q/r.rs`
//! through `q`'s `use crate::zz;`, as `src/p/m.rs` gains `pub use
//! super::*;`), unless the walk reads every file it would go on to past
//! the import for those paths anyway (a test module's `use super::*;`):
//! what they find there is among the names already.
//!
//! A module holds, and has inside it, the Rust files below the directory
//! the resolver places its modules in ([`Roots`]): the directory of its
//! name for a file's own module (`src/sync/` for `src/sync.rs` and
//! `src/sync/mod.rs`), a Cargo target's root's own directory whatever the
//! file is named (`src/` for `src/lib.rs`, `lib/` for `[lib] path =
//! "lib/root.rs"`, `tools/` for `[[bin]] path = "tools/x.rs"`). Such a
//! root not named `mod.rs` is also the module of its name that another
//! file makes of it: another root's `mod` line (`mod cli;` in
//! `src/bin/tool.rs` for `src/bin/cli.rs`, `mod lib;` in `tests/it.rs` for
//! `tests/lib.rs`, `mod main;` in `src/bin/tool.rs` for `src/bin/main.rs`,
//! `mod lib;` in `src/main.rs` for the library's `src/lib.rs`) or the
//! library's file (`crate::main` for `src/main.rs`), whose modules live in
//! the directory of its name (`src/bin/cli/`, `tests/lib/`, `src/lib/`):
//! every rule that places a root's modules ([`Roots::alt_dir`]) reads both
//! directories. For a root named `lib.rs` or `main.rs` the directory of
//! its name is below its own, so a rule that reads the files below a
//! directory finds the files there inside the root either way; a rule that
//! looks for a module's file at its place (`tests/lib/x.rs` for a `pub mod
//! x;` that came in `tests/lib.rs`, `src/lib/x.rs` for an inline module
//! `x` that came over it) finds it only by looking in the directory of the
//! name. A root named `mod.rs` has no second directory: its own is that of
//! its name.
//! A `lib.rs` or a `main.rs` that is no target's root is a module of that
//! name (`src/util/lib.rs` under `pub mod lib;` in `src/util.rs`). Every
//! rule that looks a module up by its name (the modules a path may name,
//! whether a step of a glob's path names a module of the project, the
//! namesakes of a module that comes or goes, the module a Rust file that
//! comes or goes shadows) knows a file so named by `lib` or `main`, a
//! target root or not ([`named_module`]). The
//! root of a test, a bench, an example, a build script or a binary the
//! manifest doesn't place (`tests/it.rs`, `src/bin/tool.rs`, `build.rs`)
//! has inside it only the files below the directory of its name
//! (`tests/it/`), whose paths alone reach it, by `super`: no other file's
//! path names it as its crate. A path through such a root walks into the
//! modules its `mod` lines declare, in its own directory, and those below
//! the directory of its name. Such a root named `lib.rs`, `main.rs` or
//! `mod.rs` (`tests/lib.rs`, `tests/it/main.rs`, `[[test]] path =
//! "tests/mod.rs"`) has its whole directory inside it: `super` from below
//! that directory names it, as the resolver reads a directory's `mod.rs`
//! first.
//!
//! A name a `use` renames (`use crate::util::take as consume`), or a local
//! that holds an item by its path (`let f = crate::util::take;`), waits on
//! its path's item: when that item's name is touched, by this lane or by a
//! node that came or went, so is the rename's or the local's. The unresolved module-path
//! references (`crate::util::take`) whose tail is a touched name re-resolve
//! at their sites, uncapped by the name lane's per-tail ceiling. A bare
//! name the Rust framework resolver's module convention links to the file
//! of a module of its name (`z()` to `src/z.rs`, `src/z/mod.rs` or a
//! project crate's root) waits on that name too: when it is touched, by
//! this lane or by the sync, the edges into those files from the unchanged
//! Rust files re-resolve at their sites. The rows
//! are written last, with the other rows; an index without the marker at
//! [`VERSION`] re-resolves every Rust file once and rebuilds the rows.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use anyhow::Result;
use codegraph_core::source_file::{SourceText, read_stored_source};
use codegraph_core::types::{Language, Node};
use codegraph_resolve::rust_modules::{
    MODULE_ROW_KEY_PREFIX, ModuleRow, RustCrateGraph, STD_ROOTS, module_row_key, unnumbered,
};
use codegraph_store::Store;
use codegraph_store::queries::{FileReferenceSite, ReferenceSite};

/// Metadata key present when no sync left a Rust module dependent
/// unrefreshed.
pub const VERSION_KEY: &str = "rust_modules_version";
/// Value of [`VERSION_KEY`]. 2: a row records the block of each `mod` line of
/// a name an inline module declares by one (`nested_mods`) and keys the
/// second and later inline modules of one name in one module apart
/// (`name#2`). 3: it keeps the order of a module's `use`s of one name and of
/// its globs (`x#2`, `*#2`), records each restricted item by its block and
/// its place among its namesakes (`block|name#n|reach`) and the block of
/// each `#[path]` module of a name an inline module declares with one
/// (`nested_path_mods`). The rows an earlier format wrote are rebuilt.
pub const VERSION: &str = "3";

/// How deep the walk through globs' modules goes, as the resolver's does.
const MAX_GLOB_DEPTH: usize = 8;

/// How many row entries the lane's walks may read per entry of the rows
/// they can read (every stored row, and a changed file's before and after
/// its change), past [`LANE_READS_BASE`], each row they read counted
/// whole, with the globs and files their scans of the project go through.
/// A sync whose walks would read more re-resolves every Rust file whole
/// instead, as for a `#[path]` that moved: what a fresh index would give
/// them, however its walks would have gone. A glob that comes in the root
/// of the whole tokio checkout reads about 119 per entry.
const LANE_READS_PER_ENTRY: usize = 256;

/// The row entries the lane's walks may read beside
/// [`LANE_READS_PER_ENTRY`] per entry: room for a small project's walks.
const LANE_READS_BASE: usize = 1 << 22;

/// The entries of `row`, by its sets: what reading it costs the lane.
fn row_size(row: &ModuleRow) -> usize {
    1 + row.uses.len()
        + row.renames.len()
        + row.held.len()
        + row.mods.len()
        + row.nested_mods.len()
        + row.path_mods.len()
        + row.nested_path_mods.len()
        + row.pub_mods.len()
        + row.reaches.len()
        + row.blocks.len()
        + row.items.len()
        + row.nested.len()
}

/// `source`'s module row, `None` when it records nothing: a file that is no
/// Rust file, holds no module structure, or is not text.
pub fn row_of(language: Language, source: &SourceText, nodes: &[Node]) -> Option<ModuleRow> {
    match source {
        SourceText::Text(text) if language == Language::Rust => {
            let row = ModuleRow::of(text, nodes);
            (row != empty_row()).then_some(row)
        }
        _ => None,
    }
}

/// The row of a file with no module structure: what a missing row reads as.
fn empty_row() -> ModuleRow {
    ModuleRow {
        balanced: true,
        ..ModuleRow::default()
    }
}

/// Write the rows of a full index or a migration (any order).
pub fn write_index_rows(store: &Store, rows: &mut [(String, ModuleRow)]) -> Result<()> {
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (path, row) in rows.iter() {
        store.set_project_metadata(&module_row_key(path), &row.encode())?;
    }
    Ok(())
}

/// Whether this index needs every Rust file re-resolved and its rows
/// rebuilt.
pub(crate) fn needs_bootstrap(store: &Store) -> Result<bool> {
    Ok(store.get_project_metadata(VERSION_KEY)?.as_deref() != Some(VERSION))
}

/// Record that every Rust module dependent is current: a full index, a
/// migration, or a sync whose resolution is persisted.
pub fn write_marker(store: &Store) -> Result<()> {
    store.set_project_metadata(VERSION_KEY, VERSION)?;
    Ok(())
}

/// Withdraw the marker before a sync's first change.
pub(crate) fn withdraw_marker(store: &Store) -> Result<()> {
    store.delete_project_metadata(VERSION_KEY)?;
    Ok(())
}

fn read_row(store: &Store, path: &str) -> Result<Option<ModuleRow>> {
    Ok(store
        .get_project_metadata(&module_row_key(path))?
        .and_then(|value| ModuleRow::decode(&value)))
}

/// What one sync recorded of a changed file.
#[derive(Debug, Default)]
struct Change {
    old_row: Option<ModuleRow>,
    new_row: Option<ModuleRow>,
}

/// What a sync's changed files held for the Rust module lane.
#[derive(Debug, Default)]
pub(crate) struct RustModuleChanges {
    changes: BTreeMap<String, Change>,
}

impl RustModuleChanges {
    /// `path` changed (its old row still in the store) to `new` (its
    /// language, text and nodes), or left the index (`None`).
    pub(crate) fn note(
        &mut self,
        store: &Store,
        path: &str,
        new: Option<(Language, &SourceText, &[Node])>,
    ) -> Result<()> {
        let old_row = read_row(store, path)?;
        let new_row = new.and_then(|(language, source, nodes)| row_of(language, source, nodes));
        if old_row.is_none() && new_row.is_none() {
            return Ok(());
        }
        // A file changed twice in one sync keeps what it held before the
        // first change.
        let change = self
            .changes
            .entry(path.to_string())
            .or_insert_with(|| Change {
                old_row,
                ..Change::default()
            });
        change.new_row = new_row;
        Ok(())
    }
}

/// What a sync's Rust module lane calls for.
#[derive(Debug, Default)]
pub(crate) struct RustModuleRefresh {
    /// Unchanged files to re-resolve whole: every Rust file, for a
    /// bootstrap; the files below a Rust file that came or went.
    pub(crate) files: BTreeSet<String>,
    /// Unresolved module-path references to re-resolve at their sites.
    pub(crate) sites: Vec<FileReferenceSite>,
    /// Names to touch for the name lane.
    pub(crate) names: BTreeSet<String>,
    /// Rows to write once the sync's resolution is persisted (`None`
    /// deletes).
    rows: BTreeMap<String, Option<ModuleRow>>,
    /// Whether every row was rebuilt, so the prefix is cleared first.
    rebuilt: bool,
}

impl RustModuleRefresh {
    /// Write the rows. Called after the sync's resolution is persisted.
    pub(crate) fn write_rows(&self, store: &Store) -> Result<()> {
        if self.rebuilt {
            store.delete_project_metadata_with_prefix(MODULE_ROW_KEY_PREFIX)?;
        }
        for (path, row) in &self.rows {
            let key = module_row_key(path);
            match row {
                Some(row) => {
                    store.set_project_metadata(&key, &row.encode())?;
                }
                None if !self.rebuilt => {
                    store.delete_project_metadata(&key)?;
                }
                None => {}
            }
        }
        Ok(())
    }
}

fn read_text(project_root: &Path, path: &str, max_file_size: u64) -> Option<SourceText> {
    read_stored_source(project_root, path, max_file_size)
        .ok()
        .map(|(_, source)| source)
}

/// The Rust files that are a Cargo target's root
/// ([`RustCrateGraph::is_target_root`]), read once. A root's modules live in
/// its own directory, as the resolver's module tree places them, whatever
/// the file is named: `lib/` for `[lib] path = "lib/root.rs"`, `tools/` for
/// `[[bin]] path = "tools/x.rs"`, as `src/` for `src/lib.rs`.
///
/// A root of a test, a bench, an example, a build script or a binary the
/// manifest doesn't place (`tests/it.rs`, `src/bin/tool.rs`, `build.rs`) is
/// narrow: no other file's path names it as its crate (theirs is their
/// own, or none), and only a path from below the directory of its name
/// (`tests/it/`) climbs up to it by `super`, so only those are inside it;
/// and as the root of a target other than the library, its modules are
/// those its `mod` lines declare, which alone a path through it walks
/// into. Such a root named `lib.rs`, `main.rs` or `mod.rs` (`tests/mod.rs`
/// for `[[test]] path = "tests/mod.rs"`) is not narrow: `super` from below
/// its own directory names it (the resolver's `super_module` reads a
/// directory's `mod.rs` first), so all of that directory is inside it.
#[derive(Debug, Default)]
struct Roots {
    all: BTreeSet<String>,
    narrow: BTreeSet<String>,
}

impl Roots {
    fn of(graph: &RustCrateGraph, files: &[String]) -> Self {
        let mut roots = Self::default();
        for file in files {
            if !graph.is_target_root(file) {
                continue;
            }
            let base = file.rsplit('/').next().unwrap_or(file);
            if !matches!(base, "lib.rs" | "main.rs" | "mod.rs")
                && graph.is_other_root(file)
                && !graph.crate_roots_of(file).contains(file)
            {
                roots.narrow.insert(file.clone());
            }
            roots.all.insert(file.clone());
        }
        roots
    }

    /// The directory the modules a Rust file declares live in, as the
    /// resolver reads a file's module: `src/sync` for `src/sync/mod.rs` and
    /// `src/sync.rs` alike, a target root's own directory (`src` for
    /// `src/lib.rs`, `lib` for a library root the manifest places at
    /// `lib/root.rs`).
    fn module_dir(&self, path: &str) -> String {
        let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
        if base == "mod.rs" || self.all.contains(path) {
            dir.to_string()
        } else {
            path.strip_suffix(".rs").unwrap_or(path).to_string()
        }
    }

    /// The other directory a target root not named `mod.rs` places its
    /// modules in: that of its name (`src/bin/cli` for `src/bin/cli.rs`,
    /// `tests/lib` for `tests/lib.rs`, `src/main` for `src/main.rs`), as the
    /// module another root's `mod cli;` (`mod lib;` in `tests/it.rs`) or a
    /// library's file (`crate::main`) makes of it, which the resolver reads
    /// apart from the root; none for a root named `mod.rs`, whose directory
    /// is that of its name, nor for any other file.
    fn alt_dir(&self, path: &str) -> Option<String> {
        let base = path.rsplit('/').next().unwrap_or(path);
        (self.all.contains(path) && base != "mod.rs")
            .then(|| path.strip_suffix(".rs").unwrap_or(path).to_string())
    }

    /// The directories a Rust file's modules live in: [`Self::module_dir`],
    /// and [`Self::alt_dir`] for a root that has one.
    fn module_dirs(&self, path: &str) -> Vec<String> {
        let mut dirs = vec![self.module_dir(path)];
        dirs.extend(self.alt_dir(path));
        dirs
    }

    /// The directory the files inside a Rust file's module are below: its
    /// module directory ([`Self::module_dir`]), but for a narrow root the
    /// directory of its name (`tests/it` for `tests/it.rs`).
    fn inside_dir(&self, path: &str) -> String {
        if self.narrow.contains(path) {
            path.strip_suffix(".rs").unwrap_or(path).to_string()
        } else {
            self.module_dir(path)
        }
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The module name a Rust file is known by in a path: `glob` for
/// `src/glob.rs`, `walk` for `src/walk/mod.rs`; none for a file named
/// `lib.rs` or `main.rs`, which a lookup by name reads by
/// [`named_module`].
fn module_name(path: &str) -> Option<&str> {
    let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
    match base {
        "lib.rs" | "main.rs" => None,
        "mod.rs" => Some(dir.rsplit('/').next().unwrap_or(dir)).filter(|name| !name.is_empty()),
        _ => base.strip_suffix(".rs"),
    }
}

/// The name a lookup of a module by its name knows a Rust file's module
/// by: [`module_name`], and `lib` or `main` for a file named `lib.rs` or
/// `main.rs`, which is the module of that name to the file that declares
/// it (`pub mod lib;` in `src/util.rs` for `src/util/lib.rs`) or reads a
/// target root so (`mod lib;` in `src/main.rs` for the library's
/// `src/lib.rs`, the library's `crate::main` for `src/main.rs`). Every
/// file so named counts, a target root or not, as a module the lookup may
/// name.
fn named_module(path: &str) -> Option<&str> {
    module_name(path).or_else(|| match path.rsplit('/').next().unwrap_or(path) {
        "lib.rs" => Some("lib"),
        "main.rs" => Some("main"),
        _ => None,
    })
}

/// Whether the file `inner` is the module of the file `outer` or one inside
/// it: a glob written in `inner` over `outer`'s module sees what `outer`
/// keeps private, as the resolver's lookup does.
fn is_within(inner: &str, outer: &str, roots: &Roots) -> bool {
    let dir = roots.inside_dir(outer);
    inner == outer || dir.is_empty() || inner.starts_with(&format!("{dir}/"))
}

/// A module a `use` path may name: a file's own (`block` empty), or an
/// inline module of the file, by its path of names from the file's top
/// level (`outer/inner`). Of the inline modules of one name in one module,
/// a path walks into the first; a row's entries of the others (`inner#2`)
/// name no module a path walks into.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Target {
    file: String,
    block: String,
}

/// Where the paths a lane rule reads for may be written, as the resolver
/// reads an import's privacy ([`codegraph_resolve::rust_modules`]): a `use`
/// or a glob with no `pub` only from inside its module, one with a `pub` of
/// any form from anywhere. `module` is the module those paths are written
/// in (`None`: anywhere).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Readers {
    module: Option<Target>,
}

/// Which of a rule's readers see a `use` or a glob of a module
/// ([`Readers::of`]).
enum Seen {
    /// All of them, or those inside a module around theirs: the readers
    /// given.
    By(Readers),
    /// Only those inside the module, which some of them are not: the files
    /// it holds re-resolve whole ([`Rows::whole_modules`]).
    Inside,
    /// None of them.
    Hidden,
}

impl Readers {
    /// Paths written anywhere.
    const ANYWHERE: Self = Self { module: None };

    /// Paths written in `module` or a module inside it.
    fn inside(module: &Target) -> Self {
        Self {
            module: Some(module.clone()),
        }
    }

    /// Which of these see a `use` or a glob of `module`: all for one with a
    /// `pub` (`public`) or where they are all inside `module`, those inside
    /// it alone where some are elsewhere (written anywhere, or inside a
    /// module around `module`), none where none is inside it.
    fn of(&self, module: &Target, public: bool, roots: &Roots) -> Seen {
        if public {
            return Seen::By(self.clone());
        }
        match &self.module {
            Some(at) if within(at, module, roots) => Seen::By(self.clone()),
            Some(at) if !within(module, at, roots) => Seen::Hidden,
            _ => Seen::Inside,
        }
    }
}

impl Target {
    fn file(file: String) -> Self {
        Self {
            file,
            block: String::new(),
        }
    }

    /// Whether a glob written in the file `path` sees all of this module:
    /// `path` is its file, or a file of a module inside it.
    fn holds(&self, path: &str, roots: &Roots) -> bool {
        if self.block.is_empty() {
            return is_within(path, &self.file, roots);
        }
        path == self.file
            || module_block_dirs(&self.file, &self.block, roots)
                .iter()
                .any(|dir| path.starts_with(&format!("{dir}/")))
    }

    /// The directories the files of the modules this one declares live
    /// in, at any depth: its file's module directories, or those of its
    /// inline module ([`module_block_dirs`]).
    fn tree_dirs(&self, roots: &Roots) -> Vec<String> {
        module_block_dirs(&self.file, &self.block, roots)
    }
}

/// The directories the files inside the module at `block` of the file
/// `path` (its top level for an empty `block`) are below
/// ([`Roots::inside_dir`], [`module_block_dirs`]).
fn held_dirs(path: &str, block: &str, roots: &Roots) -> Vec<String> {
    if block.is_empty() {
        vec![roots.inside_dir(path)]
    } else {
        module_block_dirs(path, block, roots)
    }
}

/// The directories the files of the modules declared at `block` of the
/// file `path` (its top level for an empty `block`) live in, one for each
/// directory the file's modules live in ([`Roots::module_dirs`]).
fn module_block_dirs(path: &str, block: &str, roots: &Roots) -> Vec<String> {
    roots
        .module_dirs(path)
        .into_iter()
        .map(|dir| {
            if block.is_empty() {
                dir
            } else {
                join(&dir, block)
            }
        })
        .collect()
}

/// Whether the module `inner` is `outer` or one declared inside it, inline
/// or in a file below its directory.
fn within(inner: &Target, outer: &Target, roots: &Roots) -> bool {
    if inner.file == outer.file {
        return outer.block.is_empty()
            || inner.block == outer.block
            || inner.block.starts_with(&format!("{}/", outer.block));
    }
    outer.holds(&inner.file, roots)
}

/// Whether `name` is a reference written through a module path
/// (`crate::util::take`, `util::take`): one the resolver's module walk
/// parks, never a type's member (`Widget::new`).
fn is_module_path(name: &str) -> bool {
    let segs: Vec<&str> = name.trim_start_matches("::").split("::").collect();
    segs.len() >= 2
        && segs[segs.len() - 2]
            .chars()
            .next()
            .is_some_and(|first| !first.is_ascii_uppercase())
}

/// The rows the lane reads: every stored row, a changed file's both
/// before and after its change.
struct Rows {
    stored: BTreeMap<String, ModuleRow>,
    changed: BTreeMap<String, Vec<ModuleRow>>,
    files: Vec<String>,
    /// The Rust files that came or went in this sync.
    moved: BTreeSet<String>,
    graph: Option<RustCrateGraph>,
    /// The target roots among `files`, whose modules live in their own
    /// directory ([`Roots`]).
    roots: Roots,
    /// Each name a `use` renames something to → the names it renames.
    renamed: Option<BTreeMap<String, BTreeSet<String>>>,
    /// Each name an inline module is declared by → those modules.
    inline: Option<BTreeMap<String, Vec<Target>>>,
    /// The names of the crates from outside the project its manifests
    /// depend on.
    outside: Option<BTreeSet<String>>,
    /// Every module name a `#[path]` or a `cfg_attr` path places, in any
    /// row.
    path_named: Option<BTreeSet<String>>,
    /// Every module-level glob, before or after this sync: its module, its
    /// path and whether it is `pub` (of any reach).
    globs: Option<Vec<(Target, Vec<String>, bool)>>,
    /// The modules a path written inside reads through a `use` or a glob
    /// with no `pub` that a rule's other readers don't see: the files each
    /// holds re-resolve whole ([`Seen::Inside`]).
    whole_modules: BTreeSet<Target>,
    /// [`Self::exposed`]'s answers for a binding, each module's own imports
    /// and those of the modules inside it, and the modules that glob it from
    /// inside ([`Self::glob_viewers`]), read once.
    exposed_memo: BTreeMap<(Target, String), bool>,
    held_uses: BTreeMap<Target, std::rc::Rc<Vec<HeldUse>>>,
    inner_viewers: BTreeMap<Target, std::rc::Rc<Vec<(Target, bool)>>>,
    /// Whether every `use` written in a file's module of a name binds a
    /// path [`Self::follows_path`] follows, by the file, the module's block
    /// and the name, read once.
    bound_heads: BTreeMap<(String, String, String), bool>,
    /// [`Self::names_a_module`]'s answers, read once.
    module_named: BTreeMap<String, bool>,
    /// The row entries the walks have read, and how many they may read
    /// ([`LANE_READS_PER_ENTRY`]): past it [`Self::of`] reads no row and the
    /// sync re-resolves every Rust file whole.
    read: Cell<usize>,
    limit: usize,
}

/// An import written in a module or one inside it: the module it is written
/// in, its path, the name it binds (`None` for a glob) and whether it has a
/// `pub` of any form.
type HeldUse = (Target, Vec<String>, Option<String>, bool);

impl Rows {
    fn load(store: &Store, changes: &RustModuleChanges, project_root: &Path) -> Result<Self> {
        let stored: BTreeMap<String, ModuleRow> = store
            .project_metadata_with_prefix(MODULE_ROW_KEY_PREFIX)?
            .into_iter()
            .filter_map(|(key, value)| {
                Some((
                    key.strip_prefix(MODULE_ROW_KEY_PREFIX)?.to_string(),
                    ModuleRow::decode(&value)?,
                ))
            })
            .collect();
        let changed: BTreeMap<String, Vec<ModuleRow>> = changes
            .changes
            .iter()
            .map(|(path, change)| {
                (
                    path.clone(),
                    change
                        .old_row
                        .iter()
                        .chain(&change.new_row)
                        .cloned()
                        .collect(),
                )
            })
            .collect();
        let files = store
            .file_paths_of_language(Language::Rust)?
            .into_iter()
            .chain(changes.changes.keys().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let graph = RustCrateGraph::load(&project_root.to_string_lossy(), &files);
        let roots = Roots::of(&graph, &files);
        let entries = stored.values().map(row_size).sum::<usize>()
            + changed.values().flatten().map(row_size).sum::<usize>()
            + files.len();
        let limit = entries
            .saturating_mul(LANE_READS_PER_ENTRY)
            .saturating_add(LANE_READS_BASE);
        #[cfg(test)]
        let limit = tests::LANE_READ_LIMIT.with(Cell::get).unwrap_or(limit);
        Ok(Self {
            stored,
            changed,
            files,
            moved: BTreeSet::new(),
            graph: Some(graph),
            roots,
            renamed: None,
            inline: None,
            outside: None,
            path_named: None,
            globs: None,
            whole_modules: BTreeSet::new(),
            exposed_memo: BTreeMap::new(),
            held_uses: BTreeMap::new(),
            inner_viewers: BTreeMap::new(),
            bound_heads: BTreeMap::new(),
            module_named: BTreeMap::new(),
            read: Cell::new(0),
            limit,
        })
    }

    /// Whether the walks have read more row entries than they may
    /// ([`LANE_READS_PER_ENTRY`]): what they found since is not all there
    /// is.
    fn past_limit(&self) -> bool {
        self.read.get() > self.limit
    }

    /// Counts `entries` more toward the walks' limit: the files, globs or
    /// modules a scan goes through, as [`Self::of`] counts a row's entries.
    fn charge(&self, entries: usize) {
        self.read.set(self.read.get().saturating_add(entries));
        #[cfg(test)]
        tests::LANE_READS.with(|reads| reads.set(reads.get() + entries));
    }

    /// Whether the lane can tell which modules a `use` path `segs` written
    /// in `path` (at `block`) walks: not one from the standard library or
    /// from a crate outside the project (whose modules a walk can't follow,
    /// so a head a glob of theirs may bring in falls back to name matching),
    /// nor one whose head the module binds by such a `use` (`use std::io;`
    /// beside `use io::*;`), nor one through a module a `#[path]` or a
    /// `cfg_attr` path places.
    fn follows(&mut self, path: &str, block: &str, segs: &[String], project_root: &Path) -> bool {
        let Some(head) = segs.first() else {
            return false;
        };
        if !matches!(head.as_str(), "crate" | "self" | "super") {
            let key = (path.to_string(), block.to_string(), head.clone());
            let followed = match self.bound_heads.get(&key) {
                Some(followed) => *followed,
                None => {
                    let mut bound = BTreeSet::new();
                    for row in self.of(path) {
                        for (_, at, segs, local) in row.use_entries() {
                            if at == block && local == Some(head.as_str()) {
                                bound.insert(
                                    segs.iter()
                                        .map(|seg| (*seg).to_string())
                                        .collect::<Vec<_>>(),
                                );
                            }
                        }
                    }
                    let followed = bound
                        .iter()
                        .all(|segs| self.follows_path(segs, project_root));
                    self.bound_heads.insert(key, followed);
                    followed
                }
            };
            if !followed {
                return false;
            }
        }
        self.follows_path(segs, project_root)
    }

    /// [`Self::follows`] for the path alone, whatever binds its head.
    fn follows_path(&mut self, segs: &[String], project_root: &Path) -> bool {
        let Some(head) = segs.first() else {
            return false;
        };
        if STD_ROOTS.contains(&head.as_str()) {
            return false;
        }
        if !matches!(head.as_str(), "crate" | "self" | "super") {
            let files = &self.files;
            let outside = self.outside.get_or_insert_with(|| {
                codegraph_resolve::rust_scope::load_rust_crates(
                    &project_root.to_string_lossy(),
                    files,
                )
                .dependencies
            });
            if outside.contains(head) {
                return false;
            }
        }
        if self.path_named.is_none() {
            let mut named = BTreeSet::new();
            for path in &self.files {
                for row in self.of(path) {
                    named.extend(row.path_mods.iter().cloned());
                }
            }
            self.path_named = Some(named);
        }
        let named = self.path_named.as_ref().expect("the path modules are read");
        if segs.iter().any(|seg| named.contains(seg)) {
            return false;
        }
        // A step between the head and the last segment that names no module
        // of the project (a file's own, an inline module, a crate) walks
        // through one a `use` or a glob binds, which the lane doesn't follow.
        segs.iter()
            .take(segs.len().saturating_sub(1))
            .skip(1)
            .filter(|seg| !matches!(seg.as_str(), "crate" | "self" | "super"))
            .all(|seg| self.names_a_module(seg, project_root))
    }

    /// Whether a module of the project is known by `name`: a file's own
    /// (`lib` and `main` for a file named `lib.rs` or `main.rs`,
    /// [`named_module`]), an inline module of any file, a crate's library,
    /// or one a `use` renames to it.
    fn names_a_module(&mut self, name: &str, project_root: &Path) -> bool {
        if let Some(named) = self.module_named.get(name) {
            return *named;
        }
        let named = self.module_names(name).len() > 1
            || self
                .files
                .iter()
                .any(|file| named_module(file) == Some(name))
            || !self.inline_named(name).is_empty()
            || !self.graph(project_root).lib_roots_named(name).is_empty();
        self.module_named.insert(name.to_string(), named);
        named
    }

    /// The names a glob over `segs` written in `path` (at `block`) moves
    /// for a path that reads the module it is written in, when the lane can
    /// read every module the glob may name: what a path finds through the
    /// modules it brings in (what each module it may name holds below it,
    /// [`Self::tree_names`]), and through the modules its `use`s bind and
    /// its own globs bring in, in turn; the names of the modules it brings
    /// in go to `brought`, from inside a library's module those it holds by
    /// their files alone too. `false` when it can't read one: a path from
    /// outside the project, through a `#[path]` module or through a step
    /// that names no module of the project ([`Self::follows`]), no module
    /// it knows by the path's last segment, a module whose braces don't
    /// close or a `use` of which doesn't read, or that declares a `#[path]`
    /// module, a `use` it passes on that binds a module from outside the
    /// project, or too deep a chain. A path through such a module may fall
    /// back to name matching for any name, which no name set tells. It
    /// reads on past such a module, so the names are all that the rest of
    /// the walk tells either way.
    #[allow(clippy::too_many_arguments)]
    fn glob_reach_names(
        &mut self,
        path: &str,
        block: &str,
        segs: &[String],
        readers: &Readers,
        project_root: &Path,
        depth: usize,
        seen: &mut BTreeSet<(String, String)>,
        out: &mut BTreeSet<String>,
        brought: &mut BTreeSet<String>,
    ) -> bool {
        if depth > MAX_GLOB_DEPTH || !self.follows(path, block, segs, project_root) {
            return false;
        }
        let targets = self.glob_targets(path, block, segs, project_root);
        // No module the lane knows of: the walk may reach one it can't read.
        if targets.is_empty() {
            return false;
        }
        let mut readable = true;
        for target in targets {
            if !seen.insert((target.file.clone(), target.block.clone())) {
                continue;
            }
            // From inside the module the glob sees all of it, from outside
            // what it makes `pub` (of any reach).
            let inside = target.holds(path, &self.roots);
            let rows = self.of(&target.file);
            if rows
                .iter()
                .any(|row| !row.balanced || !row.path_mods.is_empty())
            {
                readable = false;
                continue;
            }
            // The module's imports in order, each once: a repeat finds nothing
            // the first did not.
            let mut next: Vec<(Vec<String>, Option<String>, bool)> = Vec::new();
            let mut listed = HashSet::new();
            for row in rows {
                for inline in &row.blocks {
                    let (outer, name) = inline.rsplit_once('/').unwrap_or(("", inline));
                    if outer == target.block {
                        brought.insert(name.to_string());
                    }
                }
                for entry in &row.pub_mods {
                    if let Some((at, name)) = pub_mod_entry(entry)
                        && at == target.block
                    {
                        brought.insert(name.to_string());
                    }
                }
                brought.extend(row.mods.iter().cloned());
                for (is_pub, at, segs, local) in row.use_entries() {
                    if at == target.block && listed.insert((segs.clone(), local, is_pub || inside))
                    {
                        next.push((
                            segs.iter().map(|seg| (*seg).to_string()).collect(),
                            local.map(str::to_string),
                            is_pub || inside,
                        ));
                    }
                }
            }
            // From inside, a library's module holds a module by its file
            // alone, `mod` line or not, as the resolver reads it; a root of
            // another target, only those its `mod` lines declare.
            if inside && !self.graph(project_root).is_other_root(&target.file) {
                for dir in target.tree_dirs(&self.roots) {
                    brought.extend(self.file_modules(&dir));
                }
            }
            self.tree_names(&target, readers, project_root, out);
            for (segs, local, visible) in next {
                match local {
                    // A glob the walk doesn't read here brings nothing in.
                    None if !visible => {}
                    None => {
                        if !self.glob_reach_names(
                            &target.file,
                            &target.block,
                            &segs,
                            readers,
                            project_root,
                            depth + 1,
                            seen,
                            out,
                            brought,
                        ) {
                            readable = false;
                        }
                    }
                    Some(local) => {
                        let module_like = local
                            .chars()
                            .next()
                            .is_some_and(|first| !first.is_ascii_uppercase());
                        if visible && module_like {
                            if !self.follows(&target.file, &target.block, &segs, project_root) {
                                readable = false;
                            }
                            brought.insert(local.clone());
                        }
                        out.insert(local);
                        // A path walks on into the module that `use` binds
                        // only where the glob brings the name in.
                        if visible {
                            for bound in
                                self.glob_targets(&target.file, &target.block, &segs, project_root)
                            {
                                self.path_tree(&bound, readers, project_root, out);
                            }
                        }
                    }
                }
            }
        }
        readable
    }

    /// The modules that reach the module `name` of the module `target`
    /// other than through `target`'s own globs, each with the name it
    /// knows that module by there: a module whose `use` path ends in it
    /// (`use crate::c::q;`, `use super::q;`, by the `use`'s own name), and
    /// every module whose glob may name `target`, and in turn every module
    /// whose `use` path ends in it past a path that may name one of these,
    /// or whose glob may name one, which passes it on. A module of that name that comes or goes in
    /// `target` shadows, or no longer shadows, there the module of the
    /// name that their other globs bring in. With no other module of the
    /// name in the project (a file named so elsewhere, `lib.rs` or
    /// `main.rs` for `lib` or `main` ([`named_module`]), an inline module
    /// named so, or one a `use` renames to it), no glob brings in a
    /// namesake: none.
    fn reachers(
        &mut self,
        target: &Target,
        name: &str,
        project_root: &Path,
    ) -> Vec<(Target, String)> {
        let own_dirs: Vec<String> = target
            .tree_dirs(&self.roots)
            .iter()
            .map(|dir| join(dir, name))
            .collect();
        let own_block = if target.block.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", target.block)
        };
        self.charge(self.files.len());
        let namesake = self.files.iter().any(|file| {
            named_module(file) == Some(name)
                && own_dirs
                    .iter()
                    .any(|own| self.roots.module_dir(file) != *own)
        }) || self
            .inline_named(name)
            .iter()
            .any(|inline| inline.file != target.file || inline.block != own_block)
            || self.module_names(name).len() > 1;
        if !namesake {
            return Vec::new();
        }
        // The `use`s whose path ends in one of `known`, by module, path
        // before the last segment, last segment and name.
        let mut known: BTreeSet<String> = BTreeSet::new();
        let mut uses: Vec<(Target, Vec<String>, String, String)> = Vec::new();
        let mut out: Vec<(Target, String)> = Vec::new();
        let mut at: Vec<(Target, String)> = vec![(target.clone(), name.to_string())];
        for _ in 0..=MAX_GLOB_DEPTH {
            for (_, known_as) in &at {
                if known.insert(known_as.clone()) {
                    for path in &self.files {
                        for row in self.of(path) {
                            for (_, block, segs, local) in row.use_entries() {
                                if let Some(local) = local
                                    && segs.len() >= 2
                                    && segs.last() == Some(&known_as.as_str())
                                {
                                    uses.push((
                                        Target {
                                            file: path.clone(),
                                            block: block.to_string(),
                                        },
                                        segs[..segs.len() - 1]
                                            .iter()
                                            .map(|seg| (*seg).to_string())
                                            .collect::<Vec<_>>(),
                                        known_as.clone(),
                                        local.to_string(),
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let mut next = Vec::new();
            for (module, known_as) in &at {
                for (user, prefix, last, local) in &uses {
                    if last == known_as && self.may_name(user, prefix, module, project_root) {
                        let reacher = (user.clone(), local.clone());
                        if !out.contains(&reacher) {
                            out.push(reacher.clone());
                            next.push(reacher);
                        }
                    }
                }
                for globber in self.globbers_of(module, project_root) {
                    let reacher = (globber, known_as.clone());
                    if !out.contains(&reacher) {
                        out.push(reacher.clone());
                        next.push(reacher);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            at = next;
        }
        out
    }

    /// Whether the path `segs` written in `module` may name the module
    /// `target` ([`Self::glob_targets`]). Only a path that may end at it is
    /// walked: one of `self`s and `super`s alone, one whose last segment is
    /// the module's name or a name a `use` renames to it, and for a file
    /// named `lib.rs` or `main.rs`, a crate's root or not, any path, which
    /// [`Self::glob_targets`] then tells.
    fn may_name(
        &mut self,
        module: &Target,
        segs: &[String],
        target: &Target,
        project_root: &Path,
    ) -> bool {
        let Some(last) = segs.last() else {
            return false;
        };
        let known = if target.block.is_empty() {
            module_name(&target.file).map(str::to_string)
        } else {
            target.block.rsplit('/').next().map(str::to_string)
        };
        let may = segs.iter().all(|seg| seg == "self" || seg == "super")
            || match &known {
                Some(name) => self.module_names(last).contains(name),
                None => true,
            };
        may && self
            .glob_targets(&module.file, &module.block, segs, project_root)
            .contains(target)
    }

    /// Every module-level glob, before or after this sync, read once.
    fn load_globs(&mut self) -> usize {
        if self.globs.is_none() {
            let mut globs = Vec::new();
            for path in &self.files {
                for row in self.of(path) {
                    for (is_pub, block, segs, local) in row.use_entries() {
                        if local.is_none() {
                            globs.push((
                                Target {
                                    file: path.clone(),
                                    block: block.to_string(),
                                },
                                segs.iter()
                                    .map(|seg| (*seg).to_string())
                                    .collect::<Vec<_>>(),
                                is_pub,
                            ));
                        }
                    }
                }
            }
            self.globs = Some(globs);
        }
        self.globs.as_ref().map_or(0, Vec::len)
    }

    /// The modules whose module-level globs may name `module`, before or
    /// after this sync ([`Self::may_name`]).
    fn globbers_of(&mut self, module: &Target, project_root: &Path) -> Vec<Target> {
        let count = self.load_globs();
        self.charge(count);
        let mut out = Vec::new();
        let mut listed = BTreeSet::new();
        for at in 0..count {
            if self.past_limit() {
                break;
            }
            #[cfg(test)]
            tests::LANE_SCANS.with(|scans| scans.set(scans.get() + 1));
            let (globber, segs, _) = self.globs.as_ref().expect("the globs are read")[at].clone();
            if !listed.contains(&globber) && self.may_name(&globber, &segs, module, project_root) {
                listed.insert(globber.clone());
                out.push(globber);
            }
        }
        out
    }

    /// The modules that see what a glob written in `module` brings in
    /// through globs of their own, in turn: one whose glob may name a module
    /// that sees it ([`Self::may_name`]) from inside that module, or from
    /// anywhere where it passes on by `pub` there (`public` for the glob in
    /// `module`; for the others, the glob that brought it in), as the
    /// resolver's glob view reads a module from inside and from outside.
    /// Each with whether it passes what it sees on by `pub`.
    fn glob_viewers(
        &mut self,
        module: &Target,
        public: bool,
        project_root: &Path,
    ) -> Vec<(Target, bool)> {
        let count = self.load_globs();
        let mut out: Vec<(Target, bool)> = Vec::new();
        let mut at: Vec<(Target, bool)> = vec![(module.clone(), public)];
        for _ in 0..=MAX_GLOB_DEPTH {
            let mut next = Vec::new();
            for (seen, public) in &at {
                self.charge(count.saturating_mul(1 + out.len()));
                if self.past_limit() {
                    return out;
                }
                for index in 0..count {
                    #[cfg(test)]
                    tests::LANE_SCANS.with(|scans| scans.set(scans.get() + 1));
                    let (globber, segs, is_pub) =
                        self.globs.as_ref().expect("the globs are read")[index].clone();
                    if globber == *module
                        || out
                            .iter()
                            .any(|(known, passes)| *known == globber && (*passes || !is_pub))
                        || !(*public || within(&globber, seen, &self.roots))
                        || !self.may_name(&globber, &segs, seen, project_root)
                    {
                        continue;
                    }
                    out.retain(|(known, _)| *known != globber);
                    out.push((globber.clone(), is_pub));
                    next.push((globber, is_pub));
                }
            }
            if next.is_empty() {
                break;
            }
            at = next;
        }
        out
    }

    /// The Rust files of `module` and of the modules inside it: its file,
    /// and every Rust file below its directory.
    fn held_files(&self, module: &Target) -> Vec<String> {
        let mut files = vec![module.file.clone()];
        let mut candidates = BTreeSet::new();
        for dir in held_dirs(&module.file, &module.block, &self.roots) {
            candidates.extend(self.below(&dir));
        }
        for file in candidates {
            if file != module.file && module.holds(&file, &self.roots) {
                files.push(file);
            }
        }
        files
    }

    /// The names a `use` or a glob binds whose walk reads what a glob
    /// written in `module` brings in (`brought`, the names of its modules):
    /// one written in `module` or in a module inside it whose path's head is
    /// one of them in one of the modules that see them (`seeing`:
    /// `module`, and those that glob it from inside,
    /// [`Self::glob_viewers`]), or whose path steps to one of them past a
    /// part that may name one of those ([`Self::may_name`]). A lookup of the
    /// `use`'s name, or of a path's last segment through the glob, walks its
    /// path where it is written: the `use`'s name, its path's last segment
    /// and, for one that binds a module, what that module passes on and holds
    /// below it for the paths that see the `use` (written anywhere for one
    /// with a `pub`, else inside the module it is written in); for a glob,
    /// what each module it may name passes on and holds below it.
    fn uses_through(
        &mut self,
        module: &Target,
        seeing: &[Target],
        brought: &BTreeSet<String>,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let mut found = Vec::new();
        for file in self.held_files(module) {
            for row in self.of(&file) {
                for (is_pub, block, segs, local) in row.use_entries() {
                    let writer = Target {
                        file: file.clone(),
                        block: block.to_string(),
                    };
                    if within(&writer, module, &self.roots) {
                        found.push((
                            writer,
                            segs.iter()
                                .map(|seg| (*seg).to_string())
                                .collect::<Vec<_>>(),
                            local.map(str::to_string),
                            is_pub,
                        ));
                    }
                }
            }
        }
        for (writer, segs, local, is_pub) in found {
            let mut reads = segs.first().is_some_and(|head| brought.contains(head))
                && seeing.contains(&writer)
                && !self.shadows_globs(&writer, &segs[0], project_root);
            for at in 1..segs.len() {
                if reads {
                    break;
                }
                if brought.contains(&segs[at]) {
                    for seen in seeing {
                        if self.may_name(&writer, &segs[..at], seen, project_root)
                            && !self.shadows_globs(seen, &segs[at], project_root)
                        {
                            reads = true;
                            break;
                        }
                    }
                }
            }
            if !reads {
                continue;
            }
            // A glob (`pub use q::*;`, `use super::q::*;`) gives what it
            // brings in from where it is written, and what a path finds in
            // the modules it may name and below them, to a lookup of a
            // path's last segment that sees it.
            let binds_module = match &local {
                None => {
                    self.glob_names(&writer.file, &writer.block, &segs, project_root, out);
                    true
                }
                Some(local) => {
                    out.insert(local.clone());
                    if let Some(last) = segs.last() {
                        out.insert(last.clone());
                    }
                    local
                        .chars()
                        .next()
                        .is_some_and(|first| !first.is_ascii_uppercase())
                }
            };
            // What a path through the module it binds finds, for the paths
            // that see it: written anywhere for a `pub` one, else inside the
            // module it is written in.
            if binds_module {
                let exposed = match &local {
                    Some(local) => {
                        self.exposed(&writer, local, project_root, 0, &mut BTreeSet::new())
                    }
                    None => self.writes_pub_import(&writer),
                };
                let readers = if is_pub || exposed {
                    Readers::ANYWHERE
                } else {
                    Readers::inside(&writer)
                };
                for bound in self.glob_targets(&writer.file, &writer.block, &segs, project_root) {
                    self.path_tree(&bound, &readers, project_root, out);
                }
            }
        }
    }

    /// Whether a path written outside `module` may read its binding `name`
    /// that has no `pub`: through a `use` or a glob written in `module` or a
    /// module inside it whose path reads that binding there (its head `name`
    /// in a module that sees it, or a step to `name` past a part that may
    /// name one: `pub use super::q;` in a child for `use super::q;`) and has
    /// a `pub` of any form; in turn through one with none that binds a name a
    /// path from outside may read so, or that brings names in for a module
    /// writing a `pub` import; or through a module that globs `module` from
    /// inside it and passes what it sees on by `pub`.
    fn exposed(
        &mut self,
        module: &Target,
        name: &str,
        project_root: &Path,
        depth: usize,
        seen: &mut BTreeSet<(Target, String)>,
    ) -> bool {
        let key = (module.clone(), name.to_string());
        if let Some(known) = self.exposed_memo.get(&key) {
            return *known;
        }
        if depth > MAX_GLOB_DEPTH {
            return true;
        }
        if !seen.insert(key.clone()) {
            return false;
        }
        let viewers = match self.inner_viewers.get(module) {
            Some(known) => std::rc::Rc::clone(known),
            None => {
                let found = std::rc::Rc::new(self.glob_viewers(module, false, project_root));
                self.inner_viewers
                    .insert(module.clone(), std::rc::Rc::clone(&found));
                found
            }
        };
        let mut answer = viewers.iter().any(|(_, passes)| *passes);
        let mut seeing = vec![module.clone()];
        seeing.extend(viewers.iter().map(|(viewer, _)| viewer.clone()));
        let found = self.held_uses(module);
        for (writer, segs, local, is_pub) in found.iter() {
            if answer {
                break;
            }
            let mut reads =
                segs.first().is_some_and(|head| head == name) && seeing.contains(writer);
            for at in 1..segs.len() {
                if reads {
                    break;
                }
                if segs[at] == name {
                    for seen_at in &seeing {
                        if self.may_name(writer, &segs[..at], seen_at, project_root) {
                            reads = true;
                            break;
                        }
                    }
                }
            }
            if !reads {
                continue;
            }
            answer = *is_pub
                || match local {
                    Some(local) => self.exposed(writer, local, project_root, depth + 1, seen),
                    None => self.writes_pub_import(writer),
                };
        }
        // An answer under way inside another's walk may stop at a binding
        // that walk is reading; only a walk's own answer is kept.
        if depth == 0 {
            self.exposed_memo.insert(key, answer);
        }
        answer
    }

    /// The imports written in `module` or a module inside it, read once.
    fn held_uses(&mut self, module: &Target) -> std::rc::Rc<Vec<HeldUse>> {
        if let Some(known) = self.held_uses.get(module) {
            return std::rc::Rc::clone(known);
        }
        let mut found = Vec::new();
        for file in self.held_files(module) {
            for row in self.of(&file) {
                for (is_pub, block, segs, local) in row.use_entries() {
                    let writer = Target {
                        file: file.clone(),
                        block: block.to_string(),
                    };
                    if within(&writer, module, &self.roots) {
                        found.push((
                            writer,
                            segs.iter()
                                .map(|seg| (*seg).to_string())
                                .collect::<Vec<_>>(),
                            local.map(str::to_string),
                            is_pub,
                        ));
                    }
                }
            }
        }
        let found = std::rc::Rc::new(found);
        self.held_uses
            .insert(module.clone(), std::rc::Rc::clone(&found));
        found
    }

    /// Whether a `use` or a glob with a `pub` of any form is written in
    /// `module` or a module inside it.
    fn writes_pub_import(&mut self, module: &Target) -> bool {
        self.held_uses(module)
            .iter()
            .any(|(_, _, _, is_pub)| *is_pub)
    }

    /// Whether `module` holds a module `name` of its own, before and after
    /// this sync, which a step finds ahead of what its globs bring in: an
    /// inline module, a file in its directory (in another target's root, one
    /// its `mod` line declares), or one a `#[path]` or a `cfg_attr` path
    /// places, which can't be followed either way.
    fn shadows_globs(&mut self, module: &Target, name: &str, project_root: &Path) -> bool {
        let file = module.tree_dirs(&self.roots).iter().all(|dir| {
            let at = join(dir, name);
            [format!("{at}.rs"), join(&at, "mod.rs")]
                .into_iter()
                .any(|file| self.files.binary_search(&file).is_ok() && !self.moved.contains(&file))
        });
        let other_root = file && self.graph(project_root).is_other_root(&module.file);
        let inline = if module.block.is_empty() {
            name.to_string()
        } else {
            format!("{}/{name}", module.block)
        };
        let rows = self.of(&module.file);
        !rows.is_empty()
            && rows.iter().all(|row| {
                row.path_mods.contains(name)
                    || row.blocks.contains(&inline)
                    || (file && (!other_root || row.mods.contains(name)))
            })
    }

    /// The Rust files below the module `target` that a path through it may
    /// walk into: those below the directory its modules live in; for a
    /// narrow root ([`Roots`]), whose modules are those its `mod` lines
    /// declare, the files of those modules and those below the directory of
    /// its name.
    fn tree_files(&self, target: &Target) -> Vec<String> {
        if !target.block.is_empty() || !self.roots.narrow.contains(&target.file) {
            let mut files = BTreeSet::new();
            for dir in target.tree_dirs(&self.roots) {
                files.extend(self.below(&dir));
            }
            return files.into_iter().collect();
        }
        let dirs = self.roots.module_dirs(&target.file);
        let mut names: BTreeSet<&str> = BTreeSet::new();
        for row in self.of(&target.file) {
            names.extend(row.mods.iter().map(String::as_str));
            names.extend(
                row.blocks
                    .iter()
                    .map(|block| block.split('/').next().unwrap_or(block)),
            );
        }
        let mut files: BTreeSet<String> = self
            .below(&self.roots.inside_dir(&target.file))
            .into_iter()
            .collect();
        for name in names {
            for dir in &dirs {
                let at = join(dir, name);
                for file in [format!("{at}.rs"), join(&at, "mod.rs")] {
                    if self.files.binary_search(&file).is_ok() {
                        files.insert(file);
                    }
                }
                files.extend(self.below(&at));
            }
        }
        files.into_iter().collect()
    }

    /// The Rust files below the directory `dir`, at any depth.
    fn below(&self, dir: &str) -> Vec<String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let start = self.files.partition_point(|file| *file < prefix);
        let found: Vec<String> = self.files[start..]
            .iter()
            .take_while(|file| file.starts_with(&prefix))
            .cloned()
            .collect();
        self.charge(found.len());
        found
    }

    /// The names of the modules whose files sit right in the directory
    /// `dir`, before or after this sync: `name` for `{dir}/name.rs` and for
    /// `{dir}/name/mod.rs`.
    fn file_modules(&self, dir: &str) -> Vec<String> {
        let skip = if dir.is_empty() { 0 } else { dir.len() + 1 };
        self.below(dir)
            .iter()
            .filter_map(|file| {
                let rest = &file[skip..];
                match rest.split_once('/') {
                    None => rest.strip_suffix(".rs"),
                    Some((name, "mod.rs")) => Some(name),
                    Some(_) => None,
                }
                .map(str::to_string)
            })
            .collect()
    }

    /// The rows `path` held before and after this sync.
    fn of(&self, path: &str) -> Vec<&ModuleRow> {
        let rows: Vec<&ModuleRow> = match self.changed.get(path) {
            Some(rows) => rows.iter().collect(),
            None => self.stored.get(path).into_iter().collect(),
        };
        let size = rows.iter().map(|row| row_size(row)).sum::<usize>();
        #[cfg(test)]
        tests::LANE_READS.with(|reads| reads.set(reads.get() + size));
        self.read.set(self.read.get().saturating_add(size));
        if self.past_limit() {
            return Vec::new();
        }
        rows
    }

    /// The names a path written where `readers` say finds in the modules of
    /// `files`, and in turn through them, as the resolver reads a module for
    /// a path: each file's items, the names its module-level `use`s bind and
    /// what each of its globs brings in from where it is written
    /// ([`Self::glob_names`]: all of a module it is inside, the `pub` part of
    /// any other), and in turn what the files give so of each module such a
    /// glob may name, and of each module such a `use` may bind and every Rust
    /// file below its directory. A `use` or a glob with no `pub` counts only
    /// for the readers inside its module ([`Readers::of`]): for none
    /// elsewhere; where only some readers are inside it, its names count and
    /// the module's files re-resolve whole in place of a walk through what
    /// it binds or brings in ([`Self::whole_modules`]), unless the walk
    /// reads every file it would go on to there for the same readers anyway
    /// (`use super::*;` in a file's test module): then what a path finds
    /// through it is among the names already, as for an import they all see.
    fn path_names(
        &mut self,
        files: Vec<String>,
        readers: &Readers,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let mut seen: BTreeSet<(String, Readers)> = BTreeSet::new();
        let mut at: Vec<(String, Readers)> = files
            .into_iter()
            .map(|file| (file, readers.clone()))
            .collect();
        // Each import read as `Seen::Inside`: its module, and the files the
        // walk would go on to past it for the readers it was reached for.
        let mut inside: Vec<(String, String, Vec<String>, Readers)> = Vec::new();
        while let Some((file, readers)) = at.pop() {
            if !seen.insert((file.clone(), readers.clone())) {
                continue;
            }
            let mut globs: Vec<(String, Vec<String>, Option<Readers>)> = Vec::new();
            let mut modules: Vec<(String, Vec<String>, Option<Readers>)> = Vec::new();
            for row in self.of(&file) {
                out.extend(row.items.iter().cloned());
                for (is_pub, block, segs, local) in row.use_entries() {
                    let module = Target {
                        file: file.clone(),
                        block: block.to_string(),
                    };
                    let seen_by = match readers.of(&module, is_pub, &self.roots) {
                        Seen::By(seen_by) => Some(seen_by),
                        Seen::Inside => None,
                        Seen::Hidden => continue,
                    };
                    let segs: Vec<String> = segs.iter().map(|seg| (*seg).to_string()).collect();
                    match local {
                        Some(local) => {
                            out.insert(local.to_string());
                            if local
                                .chars()
                                .next()
                                .is_some_and(|first| !first.is_ascii_uppercase())
                            {
                                modules.push((block.to_string(), segs, seen_by));
                            }
                        }
                        None => globs.push((block.to_string(), segs, seen_by)),
                    }
                }
            }
            for (block, segs, seen_by) in globs {
                self.glob_names(&file, &block, &segs, project_root, out);
                let targets = self.glob_targets(&file, &block, &segs, project_root);
                match seen_by {
                    Some(seen_by) => {
                        for target in targets {
                            at.push((target.file, seen_by.clone()));
                        }
                    }
                    None if !targets.is_empty() => inside.push((
                        file.clone(),
                        block,
                        targets.into_iter().map(|target| target.file).collect(),
                        readers.clone(),
                    )),
                    None => {}
                }
            }
            for (block, segs, seen_by) in modules {
                let targets = self.glob_targets(&file, &block, &segs, project_root);
                match seen_by {
                    Some(seen_by) => {
                        for target in targets {
                            for next in
                                std::iter::once(target.file.clone()).chain(self.tree_files(&target))
                            {
                                at.push((next, seen_by.clone()));
                            }
                        }
                    }
                    None if !targets.is_empty() => {
                        let mut next = Vec::new();
                        for target in targets {
                            next.extend(self.tree_files(&target));
                            next.push(target.file);
                        }
                        inside.push((file.clone(), block, next, readers.clone()));
                    }
                    None => {}
                }
            }
        }
        // Past an import only some readers see, the walk goes on for them
        // all where it reads each of those files for them anyway: what a path
        // finds there is among the names. Else the module's files re-resolve
        // whole. (The walk's files are read once it ends, so the order it
        // takes them in tells nothing.)
        for (file, block, next, readers) in inside {
            if !next
                .into_iter()
                .all(|next| seen.contains(&(next, readers.clone())))
            {
                self.read_whole(&file, &block);
            }
        }
    }

    /// The module at `block` of the file `path` is read through a `use` or
    /// a glob with no `pub` by the paths written inside it alone: its files
    /// re-resolve whole.
    fn read_whole(&mut self, path: &str, block: &str) {
        self.whole_modules.insert(Target {
            file: path.to_string(),
            block: block.to_string(),
        });
    }

    /// [`Self::path_names`] of the module `target` and every Rust file below
    /// its directory: what a path through it finds there and past it.
    fn path_tree(
        &mut self,
        target: &Target,
        readers: &Readers,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let mut files = vec![target.file.clone()];
        files.extend(self.tree_files(target));
        self.path_names(files, readers, project_root, out);
    }

    /// The names a glob written in the file `path` (in its inline module
    /// `block`, or at its top level) over `segs` brings in: what the modules
    /// it may name give it ([`Self::glob_view`]), all of a module `path` is
    /// inside, the `pub` part of any other.
    fn glob_names(
        &mut self,
        path: &str,
        block: &str,
        segs: &[String],
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        for target in self.glob_targets(path, block, segs, project_root) {
            let public_only = !target.holds(path, &self.roots);
            self.glob_view(
                &target,
                public_only,
                project_root,
                0,
                &mut BTreeSet::new(),
                out,
            );
        }
    }

    /// The names a glob over the module `target` finds there: the items of
    /// its file, the names its `use`s bind and, through its globs, in turn,
    /// what their modules give; with `public_only` (a glob from outside the
    /// module), its `pub` `use`s and globs only. Only the module's own
    /// `use`s and globs give names, not those of an inline module inside
    /// it or around it: a lookup through a glob reads the module's own
    /// level.
    fn glob_view(
        &mut self,
        target: &Target,
        public_only: bool,
        project_root: &Path,
        depth: usize,
        seen: &mut BTreeSet<(String, String, bool)>,
        out: &mut BTreeSet<String>,
    ) {
        if depth > MAX_GLOB_DEPTH
            || !seen.insert((target.file.clone(), target.block.clone(), public_only))
        {
            return;
        }
        let path = target.file.clone();
        let mut globs = Vec::new();
        for row in self.of(&path) {
            out.extend(row.items.iter().cloned());
            for (is_pub, block, segs, local) in row.use_entries() {
                if block != target.block || (public_only && !is_pub) {
                    continue;
                }
                match local {
                    Some(local) => {
                        out.insert(local.to_string());
                    }
                    None => globs.push(
                        segs.iter()
                            .map(|seg| (*seg).to_string())
                            .collect::<Vec<_>>(),
                    ),
                }
            }
        }
        for segs in globs {
            for next in self.glob_targets(&path, &target.block, &segs, project_root) {
                let public_only = !next.holds(&path, &self.roots);
                self.glob_view(&next, public_only, project_root, depth + 1, seen, out);
            }
        }
    }

    /// The names a path finds through the module `target` and below it: the
    /// items written in its inline modules, and what a path finds in each
    /// Rust file below its directory, at any depth ([`Self::path_names`]).
    fn tree_names(
        &mut self,
        target: &Target,
        readers: &Readers,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let prefix = if target.block.is_empty() {
            String::new()
        } else {
            format!("{}/", target.block)
        };
        for row in self.of(&target.file) {
            for entry in &row.nested {
                if entry.starts_with(&prefix)
                    && let Some((_, name)) = entry.rsplit_once('/')
                {
                    out.insert(name.to_string());
                }
            }
        }
        let below: Vec<String> = self
            .tree_files(target)
            .into_iter()
            .filter(|below| *below != target.file)
            .collect();
        self.path_names(below, readers, project_root, out);
    }

    /// The names a path finds past a `pub` glob over `segs` written in
    /// `path` (in its inline module `block`, or at its top level), from
    /// anywhere: through each module the glob may name, the modules that
    /// one declares and, through its `pub` `use`s and globs, passes on, at
    /// any depth below them ([`Self::tree_names`]).
    #[allow(clippy::too_many_arguments)]
    fn brought_names(
        &mut self,
        path: &str,
        block: &str,
        segs: &[String],
        project_root: &Path,
        depth: usize,
        seen: &mut BTreeSet<(String, String)>,
        out: &mut BTreeSet<String>,
    ) {
        if depth > MAX_GLOB_DEPTH {
            return;
        }
        for target in self.glob_targets(path, block, segs, project_root) {
            if !seen.insert((target.file.clone(), target.block.clone())) {
                continue;
            }
            self.tree_names(&target, &Readers::ANYWHERE, project_root, out);
            let mut passed = Vec::new();
            for row in self.of(&target.file) {
                for (is_pub, at, segs, _) in row.use_entries() {
                    if is_pub && at == target.block {
                        passed.push(
                            segs.iter()
                                .map(|seg| (*seg).to_string())
                                .collect::<Vec<_>>(),
                        );
                    }
                }
            }
            for segs in passed {
                self.brought_names(
                    &target.file,
                    &target.block,
                    &segs,
                    project_root,
                    depth + 1,
                    seen,
                    out,
                );
            }
        }
    }

    /// The names a path finds in the modules named `name` that the globs
    /// of the module at `block` of the file `path` bring in, which a module
    /// of that name declared there shadows, or no longer does
    /// ([`Self::named_through`]).
    fn shadowed_names(
        &mut self,
        path: &str,
        block: &str,
        name: &str,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let mut globs = Vec::new();
        for row in self.of(path) {
            for (is_pub, at, segs, local) in row.use_entries() {
                if at == block && local.is_none() {
                    globs.push((
                        segs.iter()
                            .map(|seg| (*seg).to_string())
                            .collect::<Vec<_>>(),
                        is_pub,
                    ));
                }
            }
        }
        let module = Target {
            file: path.to_string(),
            block: block.to_string(),
        };
        let mut seen = BTreeSet::new();
        // A path looks the name up through a glob written anywhere for a
        // `pub` one or where the module passes the name on, else inside its
        // module.
        let exposed = globs.iter().any(|(_, is_pub)| !is_pub)
            && self.exposed(&module, name, project_root, 0, &mut BTreeSet::new());
        for (segs, is_pub) in globs {
            let readers = if is_pub || exposed {
                Readers::ANYWHERE
            } else {
                Readers::inside(&module)
            };
            self.named_through(
                path,
                block,
                &segs,
                name,
                &readers,
                project_root,
                0,
                &mut seen,
                out,
            );
        }
    }

    /// What a module-level `use` of the module at `block` of the file `path`
    /// that binds `name` gives a path, which a module of that name declared
    /// there shadows, or no longer does, as a path finds a declared module
    /// ahead of an import (`pub use crate::a::x;` beside an inline `mod x
    /// {}` that came): as for a `use` that came or went, the name, the item
    /// its path ends in and, for one that binds a module, what each module
    /// it may name holds below it, for the paths that see the `use`.
    fn bound_names(
        &mut self,
        path: &str,
        block: &str,
        name: &str,
        project_root: &Path,
        out: &mut BTreeSet<String>,
    ) {
        let mut bound = Vec::new();
        for row in self.of(path) {
            for (is_pub, at, segs, local) in row.use_entries() {
                if at == block && local == Some(name) {
                    let segs: Vec<String> = segs.iter().map(|seg| (*seg).to_string()).collect();
                    if !bound.contains(&(is_pub, segs.clone())) {
                        bound.push((is_pub, segs));
                    }
                }
            }
        }
        let writer = Target {
            file: path.to_string(),
            block: block.to_string(),
        };
        for (is_pub, segs) in bound {
            out.insert(name.to_string());
            if let Some(last) = segs.last() {
                out.insert(last.clone());
            }
            let readers =
                if !is_pub && !self.exposed(&writer, name, project_root, 0, &mut BTreeSet::new()) {
                    Readers::inside(&writer)
                } else {
                    Readers::ANYWHERE
                };
            for target in self.glob_targets(path, block, &segs, project_root) {
                self.path_tree(&target, &readers, project_root, out);
            }
        }
    }

    /// The names a path finds in the module `name` that a glob over `segs`
    /// written in `path` (at `block`) may bring in: in each module the glob
    /// may name, the module of that name it declares (inline or as a file)
    /// and what it and the files below it hold, and in turn the modules of
    /// that name its own globs and its `use`s of that name bring in.
    #[allow(clippy::too_many_arguments)]
    fn named_through(
        &mut self,
        path: &str,
        block: &str,
        segs: &[String],
        name: &str,
        readers: &Readers,
        project_root: &Path,
        depth: usize,
        seen: &mut BTreeSet<(String, String)>,
        out: &mut BTreeSet<String>,
    ) {
        if depth > MAX_GLOB_DEPTH {
            return;
        }
        for target in self.glob_targets(path, block, segs, project_root) {
            if !seen.insert((target.file.clone(), target.block.clone())) {
                continue;
            }
            for dir in target.tree_dirs(&self.roots) {
                let at = join(&dir, name);
                for file in [format!("{at}.rs"), join(&at, "mod.rs")] {
                    if self.files.binary_search(&file).is_ok() {
                        self.path_names(vec![file], readers, project_root, out);
                    }
                }
            }
            let inline = Target {
                file: target.file.clone(),
                block: if target.block.is_empty() {
                    name.to_string()
                } else {
                    format!("{}/{name}", target.block)
                },
            };
            self.tree_names(&inline, readers, project_root, out);
            let mut next = Vec::new();
            for row in self.of(&target.file) {
                for (is_pub, at, segs, local) in row.use_entries() {
                    if at == target.block && local.is_none_or(|local| local == name) {
                        next.push((
                            segs.iter()
                                .map(|seg| (*seg).to_string())
                                .collect::<Vec<_>>(),
                            local.is_none(),
                            is_pub,
                        ));
                    }
                }
            }
            // The glob sees the module's `use`s and globs with no `pub` only
            // from inside it.
            let inside = target.holds(path, &self.roots);
            for (segs, glob, is_pub) in next {
                if !(is_pub || inside) {
                    continue;
                }
                if glob {
                    self.named_through(
                        &target.file,
                        &target.block,
                        &segs,
                        name,
                        readers,
                        project_root,
                        depth + 1,
                        seen,
                        out,
                    );
                    continue;
                }
                for bound in self.glob_targets(&target.file, &target.block, &segs, project_root) {
                    self.path_tree(&bound, readers, project_root, out);
                }
            }
        }
    }

    /// The modules a `use` path `segs` written in `path` (in its inline
    /// module `block`, or at its top level) may name, so a glob over it may
    /// bring names in from: for a path of `self`s and `super`s alone, the
    /// module that many levels up from the one it is written in; else the
    /// modules named like its last segment, or like a name a `use` renames
    /// to that one (`a` for `m` under `pub use crate::a as m;`, in turn),
    /// wherever they are, a file's own (every file named `lib.rs` or
    /// `main.rs` for `lib` or `main`, [`named_module`]) or an inline module
    /// of a file, and the library of a crate of that name. None for a path
    /// from the standard library, which walks no module of the project.
    fn glob_targets(
        &mut self,
        path: &str,
        block: &str,
        segs: &[String],
        project_root: &Path,
    ) -> Vec<Target> {
        if segs
            .first()
            .is_some_and(|root| STD_ROOTS.contains(&root.as_str()))
        {
            return Vec::new();
        }
        let Some(last) = segs.last() else {
            return Vec::new();
        };
        if segs.iter().all(|seg| seg == "self" || seg == "super") {
            let mut at = vec![Target {
                file: path.to_string(),
                block: block.to_string(),
            }];
            for seg in segs {
                if seg == "super" {
                    at = at.iter().flat_map(|target| self.parent(target)).collect();
                }
            }
            return at;
        }
        if last == "crate" {
            let roots = self.graph(project_root).crate_roots_of(path);
            return roots
                .into_iter()
                .filter(|file| self.files.binary_search(file).is_ok())
                .map(Target::file)
                .collect();
        }
        let mut targets: Vec<Target> = Vec::new();
        let mut listed = BTreeSet::new();
        for name in self.module_names(last) {
            self.charge(self.files.len());
            #[cfg(test)]
            tests::LANE_SCANS.with(|scans| scans.set(scans.get() + self.files.len()));
            for file in &self.files {
                if named_module(file) == Some(name.as_str()) {
                    let target = Target::file(file.clone());
                    if listed.insert(target.clone()) {
                        targets.push(target);
                    }
                }
            }
            for target in self.inline_named(&name) {
                if listed.insert(target.clone()) {
                    targets.push(target);
                }
            }
            for root in self.graph(project_root).lib_roots_named(&name) {
                let target = Target::file(root);
                if self.files.binary_search(&target.file).is_ok() && listed.insert(target.clone()) {
                    targets.push(target);
                }
            }
        }
        targets
    }

    /// The module `target` is declared in: an inline module's enclosing
    /// one in its file, a file's module the file of its directory's
    /// module (`src/sync/mod.rs` or `src/sync.rs` for `src/sync/mutex.rs`,
    /// the crate root for `src/sync.rs`).
    fn parent(&self, target: &Target) -> Vec<Target> {
        if !target.block.is_empty() {
            let outer = target.block.rsplit_once('/').map_or("", |(outer, _)| outer);
            return vec![Target {
                file: target.file.clone(),
                block: outer.to_string(),
            }];
        }
        let mut parents = Vec::new();
        for dir in self.roots.module_dirs(&target.file) {
            let parent = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
            for file in [
                join(parent, "mod.rs"),
                format!("{parent}.rs"),
                join(parent, "lib.rs"),
                join(parent, "main.rs"),
            ] {
                let found = Target::file(file);
                if self.files.binary_search(&found.file).is_ok() && !parents.contains(&found) {
                    parents.push(found);
                }
            }
        }
        parents
    }

    /// The inline modules declared by `name`, in any file, before or after
    /// this sync.
    fn inline_named(&mut self, name: &str) -> Vec<Target> {
        if self.inline.is_none() {
            let mut inline: BTreeMap<String, Vec<Target>> = BTreeMap::new();
            let mut listed = BTreeSet::new();
            for path in &self.files {
                for row in self.of(path) {
                    for block in &row.blocks {
                        let target = Target {
                            file: path.clone(),
                            block: block.clone(),
                        };
                        let named = block.rsplit('/').next().unwrap_or(block);
                        if listed.insert(target.clone()) {
                            inline.entry(named.to_string()).or_default().push(target);
                        }
                    }
                }
            }
            self.inline = Some(inline);
        }
        let named = self
            .inline
            .as_ref()
            .expect("the inline modules are read")
            .get(name)
            .cloned()
            .unwrap_or_default();
        self.charge(named.len());
        named
    }

    /// `name`, and the names a `use` renames to it, in turn (any file's,
    /// before or after this sync): what a module bound as `name` may be
    /// known by in its own path.
    fn module_names(&mut self, name: &str) -> Vec<String> {
        if self.renamed.is_none() {
            let mut renamed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for path in &self.files {
                for row in self.of(path) {
                    for (leaf, local) in &row.renames {
                        renamed
                            .entry(local.clone())
                            .or_default()
                            .insert(leaf.clone());
                    }
                }
            }
            self.renamed = Some(renamed);
        }
        let renamed = self.renamed.as_ref().expect("the renames are read");
        let mut out = vec![name.to_string()];
        let mut at = 0;
        while at < out.len() && at <= MAX_GLOB_DEPTH {
            for leaf in renamed.get(&out[at]).into_iter().flatten() {
                if !out.contains(leaf) {
                    out.push(leaf.clone());
                }
            }
            at += 1;
        }
        out
    }

    /// The file nodes the Rust framework resolver's module convention may
    /// link a bare name of `names` to (upstream `resolveModule`): the
    /// root's `src/{name}.rs` and `src/{name}/mod.rs`, and the roots of a
    /// project crate of that name (`src/lib.rs`, `src/main.rs`), for a name
    /// of lowercase letters and `_` alone, as the convention reads one.
    fn module_file_nodes<'n>(
        &mut self,
        names: impl IntoIterator<Item = &'n str>,
        project_root: &Path,
    ) -> Vec<String> {
        let mut files = BTreeSet::new();
        for name in names {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                continue;
            }
            files.insert(format!("src/{name}.rs"));
            files.insert(format!("src/{name}/mod.rs"));
            for root in self.graph(project_root).lib_roots_named(name) {
                for file in self.graph(project_root).crate_roots_of(&root) {
                    if let Some(dir) = file.strip_suffix("main.rs") {
                        files.insert(format!("{dir}lib.rs"));
                    }
                    files.insert(file);
                }
                files.insert(root);
            }
        }
        files
            .into_iter()
            .filter(|file| self.files.binary_search(file).is_ok())
            .map(|file| format!("file:{file}"))
            .collect()
    }

    fn graph(&mut self, project_root: &Path) -> &RustCrateGraph {
        let files = &self.files;
        self.graph
            .get_or_insert_with(|| RustCrateGraph::load(&project_root.to_string_lossy(), files))
    }
}

/// The names one changed file's rows move: `names` everywhere, `scoped` in
/// the files a module holds alone ([`Rows::held_files`]).
#[allow(clippy::too_many_arguments)]
fn seeds(
    path: &str,
    old: &ModuleRow,
    new: &ModuleRow,
    rows: &mut Rows,
    project_root: &Path,
    names: &mut BTreeSet<String>,
    scoped: &mut Vec<(Target, BTreeSet<String>)>,
    whole: &mut BTreeSet<String>,
) {
    let dirs = rows.roots.module_dirs(path);
    // A module-level `use` that came or went: the name it binds, the item
    // its path ends in and, for one that binds a module, what that module
    // passes on; a glob, what it brings in.
    let mut seeded = HashSet::new();
    for entry in old.uses.symmetric_difference(&new.uses) {
        // Walks past their limit: the sync sends every Rust file whole.
        if rows.past_limit() {
            return;
        }
        let mut parts = entry.splitn(4, '|');
        let (Some(is_pub), Some(block), Some(segs), Some(local)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // The second and later of one name in one module (`x#2`, `*#2`)
        // bind that name, as the first does: one walk reads what all of
        // those of one path and reach move.
        let local = unnumbered(local);
        if !seeded.insert((is_pub, block, segs, local)) {
            continue;
        }
        let segs: Vec<String> = segs.split("::").map(str::to_string).collect();
        if local == "*" {
            rows.glob_names(path, block, &segs, project_root, names);
            // A path's head, here and in every module inside this one under
            // its own `use super::*;`, finds the modules the glob brings in,
            // and so does a step past the head through this module written
            // inside it: what a path finds through those modules, and the
            // namesakes the module's other globs bring in, which two of a
            // name leave to name matching. When the lane can't read a module
            // the glob may name, the files below this module re-resolve
            // whole as well, and the rest of the walk is read past it.
            let mut brought = BTreeSet::new();
            let mut reached = BTreeSet::new();
            let module = Target {
                file: path.to_string(),
                block: block.to_string(),
            };
            // A module that sees what the glob brings in through a glob of
            // its own (`use super::*;` below it) has the namesakes its other
            // globs bring in beside those: what a path finds in them there.
            let viewers = rows.glob_viewers(&module, is_pub != "0", project_root);
            // What the glob brings in is read by a path written inside its
            // module, and anywhere for a `pub` one or one a module that
            // globs it passes on by `pub`.
            let readers = if is_pub == "0" && viewers.iter().all(|(_, passes)| !passes) {
                Readers::inside(&module)
            } else {
                Readers::ANYWHERE
            };
            let readable = rows.glob_reach_names(
                path,
                block,
                &segs,
                &readers,
                project_root,
                0,
                &mut BTreeSet::new(),
                &mut reached,
                &mut brought,
            );
            for name in &brought {
                rows.shadowed_names(path, block, name, project_root, &mut reached);
                for (viewer, _) in &viewers {
                    rows.shadowed_names(
                        &viewer.file,
                        &viewer.block,
                        name,
                        project_root,
                        &mut reached,
                    );
                }
                // And so does a module that binds one of those modules by a
                // `use` through the glob's module, beside its own globs.
                for (reacher, known_as) in rows.reachers(&module, name, project_root) {
                    rows.shadowed_names(
                        &reacher.file,
                        &reacher.block,
                        &known_as,
                        project_root,
                        &mut reached,
                    );
                }
            }
            names.extend(brought.iter().cloned());
            // A private glob that no module passes on by `pub`: a step or a
            // head finds the modules it brings in only where it reads the
            // glob's module, in the files that module holds, so what a path
            // finds through them re-resolves there alone (all of them, where
            // the lane can't read a module the glob may name). The names it
            // brings in, those of its modules and what a `use` binds whose
            // walk reads them are touched everywhere, a superset of those
            // files, where alone a lookup of a path's last segment or of a
            // `use`'s name reads the glob.
            if is_pub == "0" && viewers.iter().all(|(_, passes)| !passes) {
                let mut seeing = vec![module.clone()];
                seeing.extend(viewers.into_iter().map(|(viewer, _)| viewer));
                rows.uses_through(&module, &seeing, &brought, project_root, names);
                if readable {
                    scoped.push((module, reached));
                } else {
                    whole.extend(held_dirs(path, block, &rows.roots));
                }
            } else {
                names.extend(reached);
                if !readable {
                    whole.extend(held_dirs(path, block, &rows.roots));
                }
            }
            // A `pub` glob (of any reach) passes those modules on to a path
            // through this module from elsewhere: what a path finds in them.
            if is_pub != "0" {
                rows.brought_names(
                    path,
                    block,
                    &segs,
                    project_root,
                    0,
                    &mut BTreeSet::new(),
                    names,
                );
            }
        } else {
            names.insert(local.to_string());
            if let Some(last) = segs.last() {
                names.insert(last.clone());
            }
            // It shadows, or no longer shadows, the module of its name the
            // module's globs bring in (`use std::q;` beside `pub use
            // crate::c::*;`): what a path finds in that one.
            rows.shadowed_names(path, block, local, project_root, names);
            // A `use` that binds a module (`pub use crate::a as m;`): a
            // path written through it ends in what the module passes on, or
            // walks on into the modules it holds (`m::r::take` for
            // `src/a/r.rs`): what they hold too.
            let writer = Target {
                file: path.to_string(),
                block: block.to_string(),
            };
            let readers = if is_pub == "0"
                && !rows.exposed(&writer, local, project_root, 0, &mut BTreeSet::new())
            {
                Readers::inside(&writer)
            } else {
                Readers::ANYWHERE
            };
            for target in rows.glob_targets(path, block, &segs, project_root) {
                rows.path_tree(&target, &readers, project_root, names);
            }
        }
    }
    // An inline module that came or went shadows, or no longer shadows, the
    // file of its name at its place below the inline modules around it
    // (`src/inner/x.rs` for `mod x {}` in the inline `inner` of
    // `src/lib.rs`, as when it takes the place of `mod x;` there): the
    // items of that file, and of the file of the outermost one's name.
    // (A `#[path]` that came or went re-resolves every Rust file before
    // this runs; a plain `mod name;` moves no module of a library, which
    // reads its modules by their files: the rules below read it in a
    // module with a glob and in a root of another target.)
    let blocks_moved: BTreeSet<&String> = old.blocks.symmetric_difference(&new.blocks).collect();
    let shadowed: BTreeSet<String> = blocks_moved
        .iter()
        .flat_map(|block| [block.split('/').next().unwrap_or(block), block.as_str()])
        .map(str::to_string)
        .collect();
    // A module that came or went in a module with a glob shadows, or no
    // longer shadows, the module of its name the glob brings in, which a
    // path whose head finds it through the glob walks: what a path finds
    // there. (A `#[path]` that came or went re-resolves every Rust file
    // before this runs.)
    let declared_moved: BTreeSet<(String, String)> = blocks_moved
        .iter()
        .map(|block| match block.rsplit_once('/') {
            Some((outer, name)) => (outer.to_string(), name.to_string()),
            None => (String::new(), (*block).clone()),
        })
        .chain(
            old.pub_mods
                .symmetric_difference(&new.pub_mods)
                .filter_map(|entry| pub_mod_entry(entry))
                .map(|(block, name)| (block.to_string(), name.to_string())),
        )
        .chain(moved_mod_names(old, new).into_iter().flat_map(|name| {
            [old, new]
                .into_iter()
                .flat_map(|row| row.use_entries())
                .filter(|(_, _, _, local)| local.is_none())
                .map(|(_, block, _, _)| (block.to_string(), name.clone()))
                .collect::<Vec<_>>()
        }))
        .collect();
    for (block, name) in &declared_moved {
        if rows.past_limit() {
            return;
        }
        rows.shadowed_names(path, block, name, project_root, names);
    }
    // And so it does in a module that reaches it other than through this
    // module's globs: one that globs this module (or, in turn, one that
    // globs such a module) or binds the module by a `use`, beside its own
    // glob that brings in a namesake. A `mod` line moves a library's
    // module only as a `pub` declaration, a root of another target's
    // always.
    let moved_here: BTreeSet<(String, String)> = blocks_moved
        .iter()
        .map(|block| match block.rsplit_once('/') {
            Some((outer, name)) => (outer.to_string(), name.to_string()),
            None => (String::new(), (*block).clone()),
        })
        .chain(
            old.pub_mods
                .symmetric_difference(&new.pub_mods)
                .filter_map(|entry| pub_mod_entry(entry))
                .map(|(block, name)| (block.to_string(), name.to_string())),
        )
        // A `mod` line that came, went or moved: at the file's top level,
        // at its block where the row records one (a name an inline module
        // declares by a `mod` line), and in each module of the file whose
        // `use` binds the name (an inline module's `pub use crate::a::x;`
        // beside its `mod x;`).
        .chain(mod_line_moves(old, new))
        .chain(moved_mod_names(old, new).into_iter().flat_map(|name| {
            std::iter::once((String::new(), name.clone()))
                .chain(
                    [old, new]
                        .into_iter()
                        .flat_map(|row| row.use_entries())
                        .filter(|(_, _, _, local)| *local == Some(name.as_str()))
                        .map(|(_, block, _, _)| (block.to_string(), name.clone()))
                        .collect::<Vec<_>>(),
                )
                .collect::<Vec<_>>()
        }))
        .collect();
    for (block, name) in &moved_here {
        if rows.past_limit() {
            return;
        }
        // It shadows, or no longer shadows, what this module's `use` of its
        // name binds.
        rows.bound_names(path, block, name, project_root, names);
        let target = Target {
            file: path.to_string(),
            block: block.clone(),
        };
        for (reacher, known_as) in rows.reachers(&target, name, project_root) {
            rows.shadowed_names(
                &reacher.file,
                &reacher.block,
                &known_as,
                project_root,
                names,
            );
        }
    }
    for name in shadowed {
        for dir in &dirs {
            for file in [
                format!("{}.rs", join(dir, &name)),
                join(&join(dir, &name), "mod.rs"),
            ] {
                if rows.files.binary_search(&file).is_ok() {
                    rows.path_names(vec![file], &Readers::ANYWHERE, project_root, names);
                }
            }
        }
    }
    // A `mod` line that came, went or moved between the root's top level
    // and its inline modules in a target's root other than the library's:
    // the resolver reads such a root's modules by its `mod` lines alone, so the file it names becomes a module of it, or stops
    // being one, as if that file came or went: what it and the files below
    // it pass on, and those files re-resolve whole. Such a root's modules
    // live in its own directory (`src/bin/helper.rs` for `mod helper;` in
    // `src/bin/other.rs`), and in that of its name as the module another
    // root's `mod other;` makes of it (`alt_dir`), a root named lib.rs or
    // main.rs too (`tests/lib/` for the test root `tests/lib.rs` that
    // `tests/it.rs` declares as `mod lib;`, `src/main/` for `src/main.rs`
    // read by the library as its module `main`); a root named mod.rs has
    // none.
    let moved_mods = moved_mod_names(old, new);
    if !moved_mods.is_empty() && rows.graph(project_root).is_other_root(path) {
        let root_dir = path.rsplit_once('/').map_or("", |(dir, _)| dir).to_string();
        let mut dirs: Vec<String> = Vec::new();
        for dir in std::iter::once(root_dir).chain(rows.roots.alt_dir(path)) {
            dirs.push(dir.clone());
            dirs.extend(old.blocks.union(&new.blocks).map(|block| join(&dir, block)));
        }
        for name in &moved_mods {
            for at in &dirs {
                let at = join(at, name);
                let files = [format!("{at}.rs"), join(&at, "mod.rs")];
                if !files
                    .iter()
                    .any(|file| rows.files.binary_search(file).is_ok())
                {
                    continue;
                }
                let held: Vec<String> = rows
                    .below(&at)
                    .into_iter()
                    .chain(files)
                    .filter(|file| rows.files.binary_search(file).is_ok())
                    .collect();
                rows.path_names(held, &Readers::ANYWHERE, project_root, names);
                whole.insert(at);
            }
        }
    }
    // A module declared `pub` that came or went (a `mod` line, `pub` or
    // not, or its inline module): a glob of this module from outside it
    // brings it in or no longer does, so a path through it finds what it
    // and the modules below it hold, or no longer does.
    for entry in old.pub_mods.symmetric_difference(&new.pub_mods) {
        if rows.past_limit() {
            return;
        }
        let Some((block, name)) = pub_mod_entry(entry) else {
            continue;
        };
        let inline = if block.is_empty() {
            name.to_string()
        } else {
            format!("{block}/{name}")
        };
        for dir in module_block_dirs(path, block, &rows.roots) {
            let at = join(&dir, name);
            for file in [format!("{at}.rs"), join(&at, "mod.rs")] {
                if rows.files.binary_search(&file).is_ok() {
                    rows.path_names(vec![file], &Readers::ANYWHERE, project_root, names);
                }
            }
        }
        let target = Target {
            file: path.to_string(),
            block: inline,
        };
        rows.tree_names(&target, &Readers::ANYWHERE, project_root, names);
    }
    // Braces that stopped or started closing, or a `use` that stopped or
    // started reading: the walk stops or starts following the globs of the
    // row that closes, `pub` or not, so a path through the file's module
    // stops or starts reaching what they bring in, and one through a module
    // that globs it in turn. What they bring in, as for a glob that came or
    // went; a glob only the other row holds came or went.
    if old.balanced != new.balanced {
        let followed = if old.balanced { old } else { new };
        for (_, block, segs, local) in followed.use_entries() {
            if local.is_some() {
                continue;
            }
            let segs: Vec<String> = segs.into_iter().map(str::to_string).collect();
            rows.glob_names(path, block, &segs, project_root, names);
        }
    }
}

/// The name of a `reaches` entry (`block|name|reach`, the second and later
/// of one name in one module `block|name#n|reach`).
fn reach_entry_name(entry: &str) -> Option<&str> {
    let mut parts = entry.splitn(3, '|');
    let (_, name, _) = (parts.next()?, parts.next()?, parts.next()?);
    Some(unnumbered(name))
}

/// The block path and the name of a `pub_mods` entry (`block|name`, a
/// restricted one `block|name|reach`).
fn pub_mod_entry(entry: &str) -> Option<(&str, &str)> {
    let mut parts = entry.splitn(3, '|');
    Some((parts.next()?, parts.next()?))
}

/// Whether `row` records a module-level glob.
fn has_glob(row: &ModuleRow) -> bool {
    row.use_entries().any(|(_, _, _, local)| local.is_none())
}

/// The `mod` lines that came, went or moved between the file's top level and
/// its inline modules, or between two of them, each by its block and its
/// name: the row records a `mod` line by its name (at the top level here),
/// and by its block for a name an inline module declares by one.
fn mod_line_moves(old: &ModuleRow, new: &ModuleRow) -> BTreeSet<(String, String)> {
    old.mods
        .symmetric_difference(&new.mods)
        .map(|name| (String::new(), name.clone()))
        .chain(
            old.nested_mods
                .symmetric_difference(&new.nested_mods)
                .filter_map(|entry| entry.split_once('|'))
                .map(|(block, name)| (block.to_string(), name.to_string())),
        )
        .collect()
}

/// The names of [`mod_line_moves`].
fn moved_mod_names(old: &ModuleRow, new: &ModuleRow) -> BTreeSet<String> {
    mod_line_moves(old, new)
        .into_iter()
        .map(|(_, name)| name)
        .collect()
}

/// Whether what one changed file's rows move takes the other rows to tell:
/// a module-level `use`, a `#[path]`, an inline module or a module declared
/// `pub` that came or went, in a file with a glob, braces that stopped or
/// started closing or a `mod` line that came, went or moved, and a `mod`
/// line that came, went or moved of a name a `use` of the file binds, which
/// a path finds ahead of the import.
fn walks_other_rows(old: &ModuleRow, new: &ModuleRow) -> bool {
    let moved = moved_mod_names(old, new);
    old.uses != new.uses
        || old.path_mods != new.path_mods
        || old.blocks != new.blocks
        || old.pub_mods != new.pub_mods
        || ((old.balanced != new.balanced || !moved.is_empty()) && (has_glob(old) || has_glob(new)))
        || moved.iter().any(|name| {
            [old, new].into_iter().any(|row| {
                row.use_entries()
                    .any(|(_, _, _, local)| local == Some(name.as_str()))
            })
        })
}

/// The names one changed file's rows move by themselves: for an inline
/// module that came or went, or braces that stopped closing or a `use` that
/// stopped reading, the file's own items (and, for the braces or the `use`,
/// the names its `use`s bind and the items they rename, which a path
/// through a rename links by their own names); an item whose restricted
/// `pub` changed reach, which a glob from outside its module sees in other
/// places, though its node stays the same.
fn own_seeds(old: &ModuleRow, new: &ModuleRow, names: &mut BTreeSet<String>) {
    names.extend(
        old.reaches
            .symmetric_difference(&new.reaches)
            .filter_map(|entry| reach_entry_name(entry))
            .map(str::to_string),
    );
    if old.blocks != new.blocks || old.balanced != new.balanced {
        names.extend(old.items.iter().cloned());
        names.extend(new.items.iter().cloned());
        if old.balanced != new.balanced {
            for row in [old, new] {
                names.extend(
                    row.use_entries()
                        .filter_map(|(_, _, _, local)| local.map(str::to_string)),
                );
                names.extend(row.renames.iter().map(|(leaf, _)| leaf.clone()));
            }
        }
    }
}

/// What the lane calls for when it can't tell what a change moves: every
/// unchanged Rust file re-resolves whole, as after a manifest edit, and
/// the changed files' rows are written.
fn every_rust_file_whole(
    store: &Store,
    changes: &RustModuleChanges,
    unchanged: impl Fn(&str) -> bool,
) -> Result<RustModuleRefresh> {
    let mut refresh = RustModuleRefresh::default();
    for (path, change) in &changes.changes {
        refresh.rows.insert(path.clone(), change.new_row.clone());
    }
    for file in store.all_files()? {
        if file.language == Language::Rust && unchanged(&file.path) {
            refresh.files.insert(file.path);
        }
    }
    Ok(refresh)
}

/// [`every_rust_file_whole`], for walks that read past their limit
/// ([`LANE_READS_PER_ENTRY`]).
fn past_the_read_limit(
    store: &Store,
    changes: &RustModuleChanges,
    unchanged: impl Fn(&str) -> bool,
) -> Result<RustModuleRefresh> {
    #[cfg(test)]
    tests::WENT_WHOLE.with(|whole| whole.set(true));
    every_rust_file_whole(store, changes, unchanged)
}

/// Read what the Rust module lane calls for, after every changed file is
/// re-extracted (the store holds the new nodes; the rows are still the old
/// ones). `touched` holds the names this sync touched so far. With
/// `bootstrap`, every row is rebuilt from disk instead and every Rust file
/// re-resolves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rust_module_refresh(
    store: &Store,
    project_root: &Path,
    max_file_size: u64,
    changes: &RustModuleChanges,
    touched: &HashSet<String>,
    reindexed: &HashSet<String>,
    added: &BTreeSet<String>,
    removed: &BTreeSet<String>,
    bootstrap: bool,
) -> Result<RustModuleRefresh> {
    let mut refresh = RustModuleRefresh::default();
    let unchanged = |path: &str| !reindexed.contains(path) && !removed.contains(path);
    if bootstrap {
        refresh.rebuilt = true;
        for file in store.all_files()? {
            if file.language != Language::Rust || removed.contains(&file.path) {
                continue;
            }
            if unchanged(&file.path) {
                refresh.files.insert(file.path.clone());
            }
            let row = match changes.changes.get(&file.path) {
                Some(change) => change.new_row.clone(),
                None => read_text(project_root, &file.path, max_file_size).and_then(|source| {
                    let nodes = store.nodes_by_file_path(&file.path).unwrap_or_default();
                    row_of(file.language, &source, &nodes)
                }),
            };
            refresh.rows.insert(file.path, row);
        }
        return Ok(refresh);
    }
    let came_or_went: Vec<&String> = added
        .iter()
        .chain(removed)
        .filter(|path| path.ends_with(".rs"))
        .collect();
    if changes.changes.is_empty() && came_or_went.is_empty() {
        return Ok(refresh);
    }
    let empty = empty_row();
    // A `#[path]` set that moved (an attribute or a `cfg_attr` path, or a
    // `mod` line or a file that holds one, came or went, or such a module
    // moved between the file's top level and an inline module, or between
    // two): a walk through such a module can't be followed, so what any
    // Rust name reaches through it may move. Every Rust file re-resolves
    // whole, as for a manifest edit.
    if changes.changes.values().any(|change| {
        let (old, new) = (
            change.old_row.as_ref().unwrap_or(&empty),
            change.new_row.as_ref().unwrap_or(&empty),
        );
        old.path_mods != new.path_mods || old.nested_path_mods != new.nested_path_mods
    }) {
        return every_rust_file_whole(store, changes, unchanged);
    }
    // The other rows are read only when a change takes them to tell what it
    // moves, or a moved name may have a rename waiting on it: a `mod` line
    // of a target's root other than the library's among them, whatever the
    // root is named (`tests/mod.rs`, `tests/lib.rs`), which the crate graph
    // tells, read only when a `mod` line moved.
    let mut walks = !came_or_went.is_empty()
        || changes.changes.values().any(|change| {
            walks_other_rows(
                change.old_row.as_ref().unwrap_or(&empty),
                change.new_row.as_ref().unwrap_or(&empty),
            )
        });
    if !walks {
        let mod_lines: Vec<&String> = changes
            .changes
            .iter()
            .filter(|(_, change)| {
                !moved_mod_names(
                    change.old_row.as_ref().unwrap_or(&empty),
                    change.new_row.as_ref().unwrap_or(&empty),
                )
                .is_empty()
            })
            .map(|(path, _)| path)
            .collect();
        if !mod_lines.is_empty() {
            // Whether a Rust file is the root of a target other than the
            // library reads only the manifests at or above it, the deepest
            // of them its crate's: for files the index holds as Rust files,
            // those manifests alone are read.
            let mut held = Vec::new();
            for path in &mod_lines {
                if store
                    .file_by_path(path)?
                    .is_some_and(|file| file.language == Language::Rust)
                {
                    held.push((*path).clone());
                }
            }
            let files = if held.len() == mod_lines.len() {
                held
            } else {
                store.file_paths_of_language(Language::Rust)?
            };
            let graph = RustCrateGraph::load(&project_root.to_string_lossy(), &files);
            walks = mod_lines.iter().any(|path| graph.is_other_root(path));
        }
    }
    let mut rows = if walks {
        let mut rows = Rows::load(store, changes, project_root)?;
        rows.moved = came_or_went.iter().map(|file| (*file).clone()).collect();
        Some(rows)
    } else {
        None
    };
    let mut names = BTreeSet::new();
    let mut moved_items = BTreeSet::new();
    let mut scoped = Vec::new();
    let mut whole = BTreeSet::new();
    for (path, change) in &changes.changes {
        if rows.as_ref().is_some_and(Rows::past_limit) {
            break;
        }
        refresh.rows.insert(path.clone(), change.new_row.clone());
        let old = change.old_row.as_ref().unwrap_or(&empty);
        let new = change.new_row.as_ref().unwrap_or(&empty);
        moved_items.extend(old.items.symmetric_difference(&new.items).cloned());
        // An item that moved into or out of an inline module, or between
        // two, moves what a path through them finds, though the file's
        // items stay the same.
        names.extend(
            old.nested
                .symmetric_difference(&new.nested)
                .filter_map(|entry| entry.rsplit_once('/'))
                .map(|(_, name)| name.to_string()),
        );
        if let Some(rows) = rows.as_mut() {
            seeds(
                path,
                old,
                new,
                rows,
                project_root,
                &mut names,
                &mut scoped,
                &mut whole,
            );
        }
        own_seeds(old, new, &mut names);
    }
    // Walks that read past their limit found only some of what moved.
    if rows.as_ref().is_some_and(Rows::past_limit) {
        return past_the_read_limit(store, changes, unchanged);
    }
    if let Some(rows) = rows.as_ref() {
        for dir in &whole {
            for below in rows.below(dir) {
                if unchanged(&below) {
                    refresh.files.insert(below);
                }
            }
        }
    }
    // A Rust file that came or went is a step a module path walks through,
    // or no longer can, whatever it declares: what the files below its
    // module's directory pass on. A walk up out of one of those files
    // (`super::super::helper`) climbs through it too, so they re-resolve
    // whole.
    if let Some(rows) = rows.as_mut() {
        for file in came_or_went {
            // It shadows, or no longer shadows, the module of its name that
            // its parent module's globs bring in (`lib` for a `lib.rs`).
            if let Some(name) = named_module(file) {
                for parent in rows.parent(&Target::file(file.clone())) {
                    rows.shadowed_names(
                        &parent.file,
                        &parent.block,
                        name,
                        project_root,
                        &mut names,
                    );
                    // And what the parent's `use` of its name binds.
                    rows.bound_names(&parent.file, &parent.block, name, project_root, &mut names);
                    // And in a module that reaches it other than through
                    // the parent's globs.
                    for (reacher, known_as) in rows.reachers(&parent, name, project_root) {
                        rows.shadowed_names(
                            &reacher.file,
                            &reacher.block,
                            &known_as,
                            project_root,
                            &mut names,
                        );
                    }
                }
            }
            let below: Vec<String> = rows
                .below(&rows.roots.inside_dir(file))
                .into_iter()
                .filter(|below| below != file)
                .collect();
            for file in &below {
                if unchanged(file) {
                    refresh.files.insert(file.clone());
                }
            }
            rows.path_names(below, &Readers::ANYWHERE, project_root, &mut names);
        }
    }
    // A module whose `use` or glob with no `pub` a rule read for the paths
    // written inside it alone: the files it holds re-resolve whole.
    if let Some(rows) = rows.as_mut() {
        for module in std::mem::take(&mut rows.whole_modules) {
            for file in rows.held_files(&module) {
                if unchanged(&file) {
                    refresh.files.insert(file);
                }
            }
        }
    }
    if rows.as_ref().is_some_and(Rows::past_limit) {
        return past_the_read_limit(store, changes, unchanged);
    }
    // What a private glob brings in that a path finds only where it reads
    // the glob's module: the references to those names in the files that
    // module holds re-resolve at their sites, the edges to them (into
    // other files or their own) and the unresolved ones by their tails (a
    // bare name's tail is the name), with the names a rename or a local
    // written there takes from them.
    if let Some(rows) = rows.as_mut() {
        for (module, reached) in scoped {
            let readers: BTreeSet<String> = rows
                .held_files(&module)
                .into_iter()
                .filter(|file| unchanged(file))
                .collect();
            if readers.is_empty() {
                continue;
            }
            let mut wanted = reached;
            let mut waiting = Vec::new();
            for file in &readers {
                for row in rows.of(file) {
                    for (leaf, local) in row.renames.iter().chain(&row.held) {
                        if wanted.contains(leaf) {
                            waiting.push(local.clone());
                        }
                    }
                }
            }
            wanted.extend(waiting);
            let list: Vec<String> = wanted
                .iter()
                .filter(|name| !names.contains(*name))
                .cloned()
                .collect();
            if list.is_empty() {
                continue;
            }
            for affected in store
                .reference_sites_of_edges_to_named_targets(&list)?
                .into_iter()
                .chain(store.reference_sites_of_same_file_edges_to_named_targets(&list)?)
            {
                if readers.contains(&affected.file_path) {
                    refresh.sites.push(affected);
                }
            }
            let wanted: HashSet<&str> = list.iter().map(String::as_str).collect();
            let files: Vec<String> = readers.iter().cloned().collect();
            for reference in store.unresolved_refs_by_files(&files)? {
                let name = reference.reference_name.as_str();
                if wanted.contains(name.rsplit([':', '.']).next().unwrap_or(name)) {
                    refresh.sites.push(FileReferenceSite {
                        file_path: reference.file_path,
                        site: Some(ReferenceSite {
                            from_node_id: reference.from_node_id,
                            line: reference.line,
                            col: reference.col,
                        }),
                    });
                }
            }
        }
    }
    // A rename waits on its path's item: touched with it. So does a local
    // that holds the item by its path (`let f = crate::a::take; f()`).
    if !names.is_empty() || !moved_items.is_empty() || !touched.is_empty() {
        let mut rows = match rows {
            Some(rows) => rows,
            None => Rows::load(store, changes, project_root)?,
        };
        let mut renamed = BTreeSet::new();
        for path in &rows.files {
            for row in rows.of(path) {
                for (leaf, local) in row.renames.iter().chain(&row.held) {
                    if names.contains(leaf) || moved_items.contains(leaf) || touched.contains(leaf)
                    {
                        renamed.insert(local.clone());
                    }
                }
            }
        }
        names.extend(renamed);
        if rows.past_limit() {
            return past_the_read_limit(store, changes, unchanged);
        }
        // A reference that reaches an item of its own file through another
        // module (`crate::helper()` in the file that holds `helper`, through
        // the root's glob) moves with the names this lane touches, though
        // its edge stays inside one unchanged file, which the name lane's
        // edges into other files leave alone.
        if !names.is_empty() {
            let list: Vec<String> = names.iter().cloned().collect();
            for affected in store.reference_sites_of_same_file_edges_to_named_targets(&list)? {
                if unchanged(&affected.file_path)
                    && rows.files.binary_search(&affected.file_path).is_ok()
                {
                    refresh.sites.push(affected);
                }
            }
        }
        // A bare name no walk finds may link to the file of a module of its
        // name, by the Rust framework resolver's module convention (`z()`
        // to `src/z.rs`): that edge's target is the file, not a node of the
        // name, which the name lane's lookup by a target's name reads. The
        // edges into those files from the unchanged Rust files re-resolve
        // at their sites with the name, touched here or by the sync.
        let mut wanted: BTreeSet<&str> = names
            .iter()
            .chain(&moved_items)
            .map(String::as_str)
            .collect();
        wanted.extend(touched.iter().map(String::as_str));
        let module_files = rows.module_file_nodes(wanted, project_root);
        if rows.past_limit() {
            return past_the_read_limit(store, changes, unchanged);
        }
        if !module_files.is_empty() {
            for affected in store.reference_sites_of_edges_to_targets(&module_files)? {
                if unchanged(&affected.file_path)
                    && rows.files.binary_search(&affected.file_path).is_ok()
                {
                    refresh.sites.push(affected);
                }
            }
        }
    }
    // A module-path reference waits on its tail, which the name lane
    // retries only up to a per-tail ceiling: those of the unchanged files
    // re-resolve at their sites, however many there are.
    let retry: Vec<String> = names.union(&moved_items).cloned().collect();
    if !retry.is_empty() {
        for (language, site) in
            store.unresolved_path_ref_sites_by_name_tails(&retry, is_module_path)?
        {
            if language == Language::Rust && unchanged(&site.file_path) {
                refresh.sites.push(site);
            }
        }
    }
    refresh.names = names;
    Ok(refresh)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sync::tests::TestDir;
    use crate::sync::{default_db_path, sync_changed_paths};
    use std::fs;

    std::thread_local! {
        /// The row entries the lane's walks have read on this thread, each
        /// row they read counted whole.
        pub(crate) static LANE_READS: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
        /// A limit on the row entries the walks may read in place of
        /// [`LANE_READS_PER_ENTRY`]'s.
        pub(crate) static LANE_READ_LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
        /// Whether a lane on this thread sent every Rust file whole for
        /// walks past their limit.
        pub(crate) static WENT_WHOLE: Cell<bool> = const { Cell::new(false) };
        /// The globs and files the lane's scans of the project's globs and
        /// files on this thread have gone through.
        pub(crate) static LANE_SCANS: Cell<usize> = const { Cell::new(0) };
    }

    /// The row entries the lane reads in a sync of `src/user.rs` from a
    /// small file to `text`, in a crate whose root declares it.
    fn lane_reads_of_a_sync_into(label: &str, text: &str) -> usize {
        let dir = TestDir::new(&format!("watch-rust-lane-reads-{label}"));
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("src/lib.rs"),
            "pub mod user;\npub mod run;\n",
        )
        .unwrap();
        fs::write(dir.path().join("src/user.rs"), "pub struct Z;\n").unwrap();
        fs::write(
            dir.path().join("src/run.rs"),
            "use crate::user::Z;\npub fn go(_: Z) {}\n",
        )
        .unwrap();
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(
            dir.path(),
            &db,
            ["Cargo.toml", "src/lib.rs", "src/user.rs", "src/run.rs"],
        )
        .unwrap();
        fs::write(dir.path().join("src/user.rs"), text).unwrap();
        LANE_READS.with(|reads| reads.set(0));
        sync_changed_paths(dir.path(), &db, ["src/user.rs"]).unwrap();
        LANE_READS.with(std::cell::Cell::get)
    }

    /// The edges and unresolved references of the index at `db`, sorted.
    fn index_state(db: &Path) -> Vec<String> {
        let store = Store::open(db).unwrap();
        let mut out = Vec::new();
        for query in [
            "SELECT 'edge ' || source || ' > ' || target || ' ' || kind || ' ' || \
             IFNULL(line, '') || ':' || IFNULL(col, '') FROM edges",
            "SELECT 'ref ' || IFNULL(from_node_id, '') || ' ' || reference_name || ' ' || \
             IFNULL(line, '') || ':' || IFNULL(col, '') FROM unresolved_refs",
        ] {
            let mut stmt = store.connection().prepare(query).unwrap();
            out.extend(
                stmt.query_map([], |row| row.get::<_, String>(0))
                    .unwrap()
                    .map(Result::unwrap),
            );
        }
        out.sort();
        out
    }

    /// A crate whose `src/user.rs` is `user` and whose `src/run.rs` calls
    /// `make` through `crate::user::a`, synced whole into a fresh index.
    fn glob_crate(name: &str, user: &str) -> (TestDir, std::path::PathBuf) {
        let dir = TestDir::new(name);
        fs::create_dir_all(dir.path().join("src")).unwrap();
        for (path, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "src/lib.rs",
                "pub mod types;\npub mod user;\npub mod run;\n",
            ),
            ("src/types.rs", "pub fn make() {}\n"),
            ("src/user.rs", user),
            (
                "src/run.rs",
                "pub fn go() {\n    crate::user::a::make();\n}\n",
            ),
        ] {
            fs::write(dir.path().join(path), text).unwrap();
        }
        let db = default_db_path(dir.path()).unwrap();
        sync_changed_paths(
            dir.path(),
            &db,
            [
                "Cargo.toml",
                "src/lib.rs",
                "src/types.rs",
                "src/user.rs",
                "src/run.rs",
            ],
        )
        .unwrap();
        (dir, db)
    }

    /// A sync whose walks read past their limit re-resolves every Rust file
    /// whole: a glob that comes in `crate::user::a` links `src/run.rs`'s
    /// call through it, as a fresh index does, with the walks cut at once
    /// and with the limit of the lane.
    #[test]
    fn a_sync_whose_walks_read_past_their_limit_resolves_every_rust_file_whole() {
        const GLOB: &str = "pub mod a {\n    pub use crate::types::*;\n}\n";
        let (_fresh_dir, fresh) = glob_crate("watch-rust-lane-limit-fresh", GLOB);
        for limit in [Some(0), None] {
            let (dir, db) = glob_crate("watch-rust-lane-limit", "pub mod a {}\n");
            fs::write(dir.path().join("src/user.rs"), GLOB).unwrap();
            LANE_READ_LIMIT.with(|cell| cell.set(limit));
            WENT_WHOLE.with(|whole| whole.set(false));
            sync_changed_paths(dir.path(), &db, ["src/user.rs"]).unwrap();
            LANE_READ_LIMIT.with(|cell| cell.set(None));
            assert_eq!(
                WENT_WHOLE.with(Cell::get),
                limit.is_some(),
                "limit {limit:?}"
            );
            assert_eq!(index_state(&db), index_state(&fresh), "limit {limit:?}");
        }
        assert!(
            index_state(&fresh)
                .iter()
                .any(|row| row.starts_with("edge function:") && row.contains(" calls ")),
            "{:?}",
            index_state(&fresh)
        );
    }

    /// A sync into a chain of 2,000 inline modules each globbing the next
    /// (`pub mod m0 {pub use super::m1::*;} …`, 80 KB) or into 2,000 globs
    /// of distinct modules (`pub mod m {use a::{b0::*, …};}`), with the
    /// walks' limit at 64 row entries per entry of the file's rows: the
    /// walks stop near the limit, scans of the project's globs and files
    /// counted, and the sync sends every Rust file whole. Each glob's seed
    /// scanned every glob of the project once per module that sees it, so
    /// the scans grew with the square of the globs past any limit on the
    /// rows read.
    #[test]
    fn a_sync_into_many_globs_stops_its_scans_at_the_walks_limit() {
        let mut past = Vec::new();
        for (label, text) in [
            (
                "chain",
                (0..2_000)
                    .map(|i| format!("pub mod m{i} {{pub use super::m{}::*;}}\n", i + 1))
                    .collect::<String>(),
            ),
            (
                "distinct",
                format!(
                    "pub mod m {{use a::{{{}}};}}\n",
                    (0..2_000).map(|i| format!("b{i}::*, ")).collect::<String>()
                ),
            ),
        ] {
            let limit = 64 * 2_000;
            LANE_READ_LIMIT.with(|cell| cell.set(Some(limit)));
            WENT_WHOLE.with(|whole| whole.set(false));
            LANE_SCANS.with(|scans| scans.set(0));
            let reads = lane_reads_of_a_sync_into(label, &text);
            LANE_READ_LIMIT.with(|cell| cell.set(None));
            let scans = LANE_SCANS.with(Cell::get);
            if reads + scans > 2 * limit || !WENT_WHOLE.with(Cell::get) {
                past.push(format!(
                    "{label}: {reads} row entries read and {scans} globs and files scanned past a limit of {limit}, whole {}",
                    WENT_WHOLE.with(Cell::get)
                ));
            }
        }
        assert!(past.is_empty(), "{}", past.join("\n"));
    }

    /// A sync into a module of 200 globs of itself (`pub mod a {use a::{*,
    /// *, …};}`) or into 2,000 bindings of one name (`use a::{b, b, …};`)
    /// reads the rows a bounded number of times: no more than 64 times the
    /// entries the file's rows hold. Each glob or binding was a seed, and
    /// each seed's walk read the module's every glob and, for each, every
    /// entry of the file.
    #[test]
    fn the_lane_reads_a_sync_into_many_namesakes_a_bounded_number_of_times() {
        let mut past = Vec::new();
        for (label, text, entries) in [
            (
                "self-globs",
                format!("pub mod a {{use a::{{{}}};}}\n", "*,".repeat(200)),
                200,
            ),
            (
                "one-name",
                format!("use a::{{{}}};\n", "b,".repeat(2_000)),
                2_000,
            ),
        ] {
            let reads = lane_reads_of_a_sync_into(label, &text);
            if reads > 64 * (entries + 16) {
                past.push(format!("{label}: the lane read {reads} row entries"));
            }
        }
        assert!(past.is_empty(), "{}", past.join("\n"));
    }

    /// The target roots of `files` in a project no manifest describes: its
    /// `lib.rs` and `main.rs` files.
    fn roots_of(files: &[&str]) -> Roots {
        let files: Vec<String> = files.iter().map(|file| (*file).to_string()).collect();
        Roots::of(&RustCrateGraph::default(), &files)
    }

    #[test]
    fn a_file_is_known_by_its_module_name() {
        let roots = roots_of(&["src/lib.rs", "lib.rs"]);
        assert_eq!(module_name("src/glob.rs"), Some("glob"));
        assert_eq!(module_name("src/walk/mod.rs"), Some("walk"));
        assert_eq!(module_name("src/lib.rs"), None);
        assert_eq!(module_name("mod.rs"), None);
        assert_eq!(roots.module_dir("src/sync/mod.rs"), "src/sync");
        assert_eq!(roots.module_dir("src/sync.rs"), "src/sync");
        assert_eq!(roots.module_dir("src/lib.rs"), "src");
        assert!(is_within("src/sync/mod.rs", "src/lib.rs", &roots));
        assert!(is_within("src/sync/child.rs", "src/sync/mod.rs", &roots));
        assert!(is_within("src/sync/mod.rs", "src/sync/mod.rs", &roots));
        assert!(!is_within("src/sync/mod.rs", "src/sync/mutex.rs", &roots));
        assert!(!is_within("src/run.rs", "src/sync/mod.rs", &roots));
        assert!(is_within("src/a.rs", "lib.rs", &roots));
    }

    #[test]
    fn a_lookup_by_name_knows_a_lib_rs_or_main_rs_file_by_that_name() {
        assert_eq!(named_module("src/glob.rs"), Some("glob"));
        assert_eq!(named_module("src/walk/mod.rs"), Some("walk"));
        assert_eq!(named_module("src/util/lib.rs"), Some("lib"));
        assert_eq!(named_module("src/util/main.rs"), Some("main"));
        assert_eq!(named_module("src/lib.rs"), Some("lib"));
        assert_eq!(named_module("main.rs"), Some("main"));
        assert_eq!(named_module("mod.rs"), None);
    }

    /// A target root holds the modules of its own directory whatever the
    /// file is named, as the resolver places them; a `lib.rs` or a
    /// `main.rs` that is no root is a module named so, whose modules live
    /// in the directory of its name.
    #[test]
    fn a_target_root_holds_its_own_directory_whatever_its_name() {
        let roots = Roots {
            all: BTreeSet::from(["lib/root.rs".to_string(), "tools/x.rs".to_string()]),
            narrow: BTreeSet::new(),
        };
        assert_eq!(roots.module_dir("lib/root.rs"), "lib");
        assert_eq!(roots.module_dir("tools/x.rs"), "tools");
        assert_eq!(roots.module_dirs("tools/x.rs"), ["tools", "tools/x"]);
        assert_eq!(roots.module_dirs("src/a/lib.rs"), ["src/a/lib"]);
        assert!(is_within("lib/t.rs", "lib/root.rs", &roots));
        assert!(is_within("lib/t/k.rs", "lib/root.rs", &roots));
        assert!(!is_within("src/t.rs", "lib/root.rs", &roots));
        let root = Target::file("lib/root.rs".to_string());
        assert_eq!(root.tree_dirs(&roots), ["lib", "lib/root"]);
        assert!(root.holds("lib/t/k.rs", &roots));
        assert!(within(
            &Target::file("tools/t/k.rs".to_string()),
            &Target::file("tools/x.rs".to_string()),
            &roots
        ));
        assert_eq!(roots.module_dir("src/a/lib.rs"), "src/a/lib");
        assert!(!is_within("src/a/b.rs", "src/a/lib.rs", &roots));
    }

    /// A test's root (a narrow one) places its modules in its own
    /// directory but has inside it only the files below the directory of
    /// its name.
    #[test]
    fn a_narrow_root_holds_the_directory_of_its_name() {
        let roots = Roots {
            all: BTreeSet::from(["tests/it.rs".to_string()]),
            narrow: BTreeSet::from(["tests/it.rs".to_string()]),
        };
        assert_eq!(roots.module_dir("tests/it.rs"), "tests");
        assert_eq!(roots.inside_dir("tests/it.rs"), "tests/it");
        assert!(is_within("tests/it/y.rs", "tests/it.rs", &roots));
        assert!(!is_within("tests/other.rs", "tests/it.rs", &roots));
        assert_eq!(held_dirs("tests/it.rs", "", &roots), ["tests/it"]);
        assert_eq!(
            held_dirs("tests/it.rs", "m", &roots),
            ["tests/m", "tests/it/m"]
        );
        assert_eq!(roots.module_dirs("tests/it.rs"), ["tests", "tests/it"]);
    }

    /// A change of `mod` lines of names no `use` of the file binds, or of the
    /// braces alone, takes no other row to tell what it moves; a `use`, a
    /// `#[path]` or an inline module that came or went does. The braces move the file's items, the names its
    /// `use`s bind and the items they rename.
    #[test]
    fn only_a_use_a_path_or_an_inline_module_takes_the_other_rows() {
        let row = |text: &str| ModuleRow::of(text, &[]);
        let base = row("mod a;\npub use crate::a::take;\n");
        assert!(!walks_other_rows(
            &base,
            &row("mod a;\nmod b;\npub use crate::a::take;\n")
        ));
        let unclosed = row("mod a;\npub use crate::a::take;\nfn broken() {\n");
        assert!(!walks_other_rows(&base, &unclosed));
        assert!(walks_other_rows(
            &base,
            &row("mod a;\npub use crate::b::take;\n")
        ));
        assert!(walks_other_rows(
            &base,
            &row("#[path = \"x.rs\"]\nmod a;\npub use crate::a::take;\n")
        ));
        assert!(walks_other_rows(
            &base,
            &row("mod a;\npub use crate::a::take;\nmod inner {}\n")
        ));
        let mut names = BTreeSet::new();
        own_seeds(
            &base,
            &row("mod a;\nmod b;\npub use crate::a::take;\n"),
            &mut names,
        );
        assert!(names.is_empty(), "{names:?}");
        own_seeds(&base, &unclosed, &mut names);
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["take"]);
        let mut names = BTreeSet::new();
        own_seeds(
            &row("pub(crate) use crate::blocking::spawn_blocking as run;\n"),
            &row("pub(crate) use crate::blocking::spawn_blocking as run;\nfn broken() {\n"),
            &mut names,
        );
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["run", "spawn_blocking"]
        );
    }

    /// Braces that stop closing in a file with a glob, `pub` or not, take
    /// the other rows to tell what the glob brings in, which the file's own
    /// row doesn't name; a glob in a function's `use` is no module-level
    /// glob.
    #[test]
    fn a_brace_flip_takes_the_other_rows_where_the_file_has_a_glob() {
        let row = |text: &str| ModuleRow::of(text, &[]);
        let globbed = row("mod mutex;\npub use mutex::*;\n");
        let unclosed = row("mod mutex;\npub use mutex::*;\nfn broken() {\n");
        assert!(has_glob(&globbed));
        assert!(walks_other_rows(&globbed, &unclosed));
        assert!(walks_other_rows(&unclosed, &globbed));
        let private = row("mod mutex;\nuse mutex::*;\n");
        assert!(walks_other_rows(
            &private,
            &row("mod mutex;\nuse mutex::*;\nfn broken() {\n")
        ));
        let in_block = row("mod mutex;\nfn f() {\n    use mutex::*;\n}\n");
        assert!(!has_glob(&in_block));
    }

    /// A `mod` line that comes or goes of a name a `use` of the file binds,
    /// at its top level or in an inline module, in a file with no glob,
    /// takes the other rows to tell what the `use` binds, which a path finds
    /// behind the declared module; one of another name doesn't.
    #[test]
    fn a_mod_line_of_a_name_a_use_binds_takes_the_other_rows() {
        let row = |text: &str| ModuleRow::of(text, &[]);
        let bound = row("pub use crate::a::x;\npub fn of() {}\n");
        let declared = row("pub use crate::a::x;\nmod x;\npub fn of() {}\n");
        assert!(!has_glob(&bound) && !has_glob(&declared));
        assert!(walks_other_rows(&bound, &declared));
        assert!(walks_other_rows(&declared, &bound));
        assert!(walks_other_rows(
            &row("use crate::a::y as x;\n"),
            &row("use crate::a::y as x;\nmod x;\n")
        ));
        assert!(walks_other_rows(
            &row("pub mod inner {\n    pub use crate::a::x;\n}\n"),
            &row("pub mod inner {\n    pub use crate::a::x;\n    mod x;\n}\n")
        ));
        assert!(!walks_other_rows(
            &row("pub use crate::a::y;\n"),
            &row("pub use crate::a::y;\nmod x;\n")
        ));
    }

    /// A glob sees all of an inline module from its own file and from a
    /// file of a module declared inside it, the `pub` part from anywhere
    /// else.
    #[test]
    fn an_inline_module_holds_its_file_and_the_files_below_it() {
        let inner = Target {
            file: "src/a.rs".to_string(),
            block: "outer/inner".to_string(),
        };
        let roots = roots_of(&["src/lib.rs"]);
        assert!(inner.holds("src/a.rs", &roots));
        assert!(inner.holds("src/a/outer/inner/child.rs", &roots));
        assert!(!inner.holds("src/a/outer.rs", &roots));
        assert!(!inner.holds("src/prelude.rs", &roots));
        let own = Target::file("src/sync/mod.rs".to_string());
        assert!(own.holds("src/sync/child.rs", &roots));
        assert!(!own.holds("src/run.rs", &roots));
    }

    /// The files below a module are those of the modules it declares, at
    /// any depth: below its file's module directory, or below that of its
    /// inline module; a crate root's are its directory's.
    #[test]
    fn a_module_tree_is_the_directory_below_it() {
        let roots = roots_of(&["src/lib.rs"]);
        assert_eq!(
            Target::file("src/lib.rs".to_string()).tree_dirs(&roots),
            ["src", "src/lib"]
        );
        assert_eq!(
            module_block_dirs("src/lib.rs", "tests", &roots),
            ["src/tests", "src/lib/tests"]
        );
        assert_eq!(
            Target::file("src/util/mod.rs".to_string()).tree_dirs(&roots),
            ["src/util"]
        );
        assert_eq!(
            Target::file("src/util.rs".to_string()).tree_dirs(&roots),
            ["src/util"]
        );
        assert_eq!(
            module_block_dirs("src/util/mod.rs", "inner", &roots),
            ["src/util/inner"]
        );
        let inner = Target {
            file: "src/a.rs".to_string(),
            block: "outer/inner".to_string(),
        };
        assert_eq!(inner.tree_dirs(&roots), ["src/a/outer/inner"]);
        assert!(inner.holds("src/a/outer/inner/child.rs", &roots));
        assert!(!inner.holds("src/a/outerx/inner/child.rs", &roots));
    }

    #[test]
    fn a_module_path_is_no_types_member() {
        assert!(is_module_path("crate::util::take"));
        assert!(is_module_path("util::take"));
        assert!(is_module_path("::std::mem::take"));
        assert!(!is_module_path("Widget::new"));
        assert!(!is_module_path("take"));
    }
}
