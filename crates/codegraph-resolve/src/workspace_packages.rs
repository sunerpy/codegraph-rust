//! JS/TS workspace (monorepo) package resolution.
//!
//! Ports `upstream resolution/workspace-packages.ts`. Maps each
//! monorepo member package's declared `name` to its directory so the import
//! resolver can rewrite `@scope/ui/widgets` → `packages/ui/widgets` instead of
//! flagging it as an external npm specifier (`workspace-packages.ts:1-25`).
//! Scope mirrors the upstream v1: reads `workspaces` (array OR `{ packages: [...] }`)
//! from package.json plus a minimal `pnpm-workspace.yaml`, directory-based
//! subpath resolution (`workspace-packages.ts:17-24`).
//!
//! Globs match folder by folder (upstream `8ed02020`, #2638): `*`, `?` and
//! `{a,b}` within a name, `**` across folders, breadth-first in name order so
//! a member nearer the root keeps a name a deeper copy also declares; a
//! wildcard never matches a dot folder, `node_modules` or `bower_components`,
//! a `**` no `test` or `tests` either, and a folder the glob names literally
//! is always entered. What a negated glob (`!**/example`) matches is no
//! member. One load reads each entry once, lists each folder once and reads
//! each folder's manifest once, its globs together at most 10,000 folders
//! (KEEP-RUST: upstream gives each glob 10,000), none more than eight levels
//! below its glob's literal prefix, and counts its work against one budget
//! of 200,000 steps (KEEP-RUST: upstream has no such bound): a glob matching
//! a folder's name, each place a negated glob may be at matching a folder of
//! a member's path, and an exact entry, or a `**` that matches no folder,
//! naming its folder each take one; a wildcard match takes one for each 32
//! of its byte pairs, the segment's bytes times the name's, the first of
//! them that step; compiling a wildcard segment takes 500 for each 32 of its
//! bytes; and probing a member folder's manifest, or an ohpm member's for
//! its `main`, takes 18, its first 4 KiB included, and each further 4 KiB
//! it reads 220. A charge past those first steps is taken only when the
//! budget holds it whole, and the work it would pay for is not done: a walk
//! stops there, keeping the members it found, and no later walk of the load
//! lists a folder; a folder whose negation check, probe or read the budget
//! refuses is no member, no import of an ohpm name whose `main` probe or
//! read it refuses resolves, though the folder its `file:` dependency names
//! is still a member's, and later entries go on with the steps left. Once a budget is
//! spent, the load finds no member past the point it stopped. A run of `**`
//! is read as one.
//!
//! A member is a folder of the project (upstream `d2facd72`, #3351): an entry
//! is read with `\` as `/` and normalized lexically (`./packages/*` is
//! `packages/*`), and one that could leave the root (`../x`, `../*`,
//! `packages/../../x`, an absolute, drive or UNC path) names none, so nothing
//! outside the project is read for it. Every folder the loader reads is
//! joined to the root under the same rule
//! ([`crate::pathutil::lexical_path_within_root`]), which also refuses a
//! drive-shaped first segment (`C:web`) on every host. A member folder an
//! entry writes out, or a glob's literal prefix before its first wildcard,
//! that is a link inside the project to a folder outside it still counts:
//! the rule is lexical, as indexing follows such a link. A wildcard, and the
//! literal segments after it, never step into a link, as upstream's walk
//! does not.
//!
//! HarmonyOS / OpenHarmony (ArkTS) modules are members too (W7-24a1, upstream
//! #1186, `b635dd46` `workspace-packages.ts:67-198`): a bounded walk finds
//! every `oh-package.json5`, and each `file:` dependency it declares names a
//! member directory; the member's own manifest's `main` is its entry, read
//! under the load's step budget and once a load for each file, however many
//! paths links inside the project give it. The walk is breadth-first in
//! name order (KEEP-RUST: upstream walks in `readdir` order, which decides
//! what the directory budget cuts), reads no link, directory or manifest,
//! and keeps every target and entry inside the project lexically.

use serde_json::Value;
use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// What [`load_workspace_packages`] read: a file, or a directory it listed
/// for a glob's members (W5-06).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum WorkspaceInput {
    File(PathBuf),
    MemberListing(PathBuf),
}

thread_local! {
    /// While [`read_workspace`] runs, what the loader reads and lists.
    static READS: RefCell<Option<Reads>> = const { RefCell::new(None) };
}

/// What one load read and listed, each once, in the order it first did, and
/// whether a budget stopped it: the folder budget, or the step budget, which
/// also refuses a charge it cannot hold whole. A member past the point a walk
/// stopped is not found, a folder whose negation check, manifest probe or
/// read the budget refused is no member, and no import of an ohpm name whose
/// `main` probe or read it refused resolves.
#[derive(Default)]
struct Reads {
    inputs: Vec<WorkspaceInput>,
    seen: HashSet<WorkspaceInput>,
    truncated: bool,
}

/// Record `input` once: a repeat is dropped as it is read.
fn note_read(input: WorkspaceInput) {
    READS.with(|reads| {
        if let Some(reads) = reads.borrow_mut().as_mut()
            && reads.seen.insert(input.clone())
        {
            reads.inputs.push(input);
            #[cfg(test)]
            tests::note_recorded();
        }
    });
}

/// Record that a budget stopped the load: the folder budget, or the step
/// budget, which also refuses a charge it cannot hold whole. A member past
/// the point a walk stopped is not found, a folder whose negation check,
/// manifest probe or read the budget refused is no member, and no import of
/// an ohpm name whose `main` probe or read it refused resolves.
fn note_truncated() {
    READS.with(|reads| {
        if let Some(reads) = reads.borrow_mut().as_mut() {
            reads.truncated = true;
        }
    });
}

/// Every file [`load_workspace_packages`] reads for `project_root` and every
/// directory it lists for a glob's members, once each, in the order it first
/// does: the root `package.json` and `pnpm-workspace.yaml`, each member's
/// `package.json`, a missing one included, every `oh-package.json5` the
/// ohpm walk reads (W7-24a1), and each one an ohpm member's `main` is read
/// from, once for each file however many paths name it, or missing. Each is
/// inside the project lexically: an entry that leaves it is read for
/// nothing. What a sync reads again to know when the workspace may have
/// moved (W5-06); [`read_workspace`] also gives the members that load found.
pub fn workspace_inputs(project_root: &str) -> Vec<WorkspaceInput> {
    read_workspace(project_root).inputs
}

/// What one [`load_workspace_packages`] read, and what it found.
#[derive(Debug, Default)]
pub struct WorkspaceRead {
    /// What it read and listed ([`workspace_inputs`]).
    pub inputs: Vec<WorkspaceInput>,
    /// The members it found.
    pub packages: Option<WorkspacePackages>,
    /// Whether a budget stopped it: the folder budget ([`GLOB_DIR_BUDGET`]),
    /// or the step budget ([`GLOB_STEP_BUDGET`]), which also refuses a charge
    /// it cannot hold whole. A member past the point a walk stopped is not
    /// found, a folder whose negation check, manifest probe or read the
    /// budget refused is no member, and no import of an ohpm name whose
    /// `main` probe or read it refused resolves
    /// ([`WorkspacePackages::refused_by_name`]).
    pub truncated: bool,
}

/// [`load_workspace_packages`] for `project_root`, with what it read: a
/// sync compares the members one load found, and reads again what that
/// load read to know when to compare them.
pub fn read_workspace(project_root: &str) -> WorkspaceRead {
    READS.with(|reads| *reads.borrow_mut() = Some(Reads::default()));
    let packages = load_workspace_packages(project_root);
    let reads = READS
        .with(|reads| reads.borrow_mut().take())
        .unwrap_or_default();
    WorkspaceRead {
        inputs: reads.inputs,
        packages,
        truncated: reads.truncated,
    }
}

/// The names a glob's wildcards can match among the folders a glob's walk
/// lists in `dir`: its directories, but no dot directory, no `node_modules`
/// or `bower_components` and no name the index cannot store (S1b-6),
/// sorted. A folder the glob names literally may be one of those left out;
/// the walk then reads it as a member or lists it too, so it is an input of
/// its own.
pub fn member_listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = folder_entries(dir)
        .into_iter()
        .filter(|name| !hidden_from_wildcards(name))
        .collect();
    names.sort();
    names
}

/// Member package `name` → directory relative to project root (posix)
/// (`WorkspacePackages`, `workspace-packages.ts:31-34`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePackages {
    /// Ordered map keeps deterministic iteration (the upstream relies only on
    /// first-declaration-wins + longest-match, both order-independent).
    pub by_name: BTreeMap<String, String>,
    /// Member `name` → the entry file its ohpm manifest's `main` names,
    /// relative to the project root (posix): a bare import of the member
    /// resolves straight to it, whatever the importer's language
    /// (`entryByName`, upstream `b635dd46` `workspace-packages.ts:36-43`).
    pub entry_by_name: BTreeMap<String, String>,
    /// Each ohpm name whose manifest's `main` probe or read the load's
    /// step budget refused → the member folder its `file:` dependency
    /// names, which is known without the read: no import of the name
    /// resolves, bare or into the folder ([`resolve_workspace_import`]),
    /// and the folder is a member's as it is when the read fits
    /// ([`Self::member_dirs`]). No name of [`Self::by_name`] is one.
    pub refused_by_name: BTreeMap<String, String>,
}

impl WorkspacePackages {
    /// The member map as one digest (upstream `workspaceFingerprint`,
    /// `461a5d87` `workspace-packages.ts:820-838`): each member's name and
    /// folder, then each entry an ohpm manifest names, in name order, and
    /// after them each refused ohpm name and its folder when the budget
    /// refused one (a load that refused none digests what it did before
    /// refusals were kept). Two loads that agree on it resolve every
    /// workspace import alike and have the same member folders.
    pub fn fingerprint(&self) -> String {
        let canonical = if self.refused_by_name.is_empty() {
            serde_json::to_string(&(&self.by_name, &self.entry_by_name))
        } else {
            serde_json::to_string(&(&self.by_name, &self.entry_by_name, &self.refused_by_name))
        }
        .unwrap_or_default();
        codegraph_core::node_id::hash_content(&canonical)
    }

    /// Every member folder: each member's, then each refused ohpm name's,
    /// in name order (a folder two names share comes twice). What scopes
    /// files by the module they are in reads these, so a refused name's
    /// folder is a module as it is when the read fits.
    pub fn member_dirs(&self) -> impl Iterator<Item = &String> {
        self.by_name.values().chain(self.refused_by_name.values())
    }
}

/// Load workspace member packages for `project_root`
/// (`loadWorkspacePackages`, `workspace-packages.ts:45-61`), and the ohpm
/// members (`b635dd46` 67-78).
///
/// Returns `None` when the project declares no workspaces and no ohpm
/// `file:` dependencies (single-package case).
pub fn load_workspace_packages(project_root: &str) -> Option<WorkspacePackages> {
    let patterns = read_workspace_globs(project_root);
    let mut walk = GlobWalk::new(|relative: &str| list_folder(project_root, relative));
    let mut by_name = members_of_globs(&mut walk, &patterns, |dir, charge| {
        within_root(project_root, dir).and_then(|dir_abs| read_package_name(&dir_abs, charge))
    });

    // HarmonyOS/OpenHarmony (ArkTS) modular projects: every module's
    // oh-package.json5 declares its local siblings as `"data": "file:../../
    // core/data"` dependencies, and code imports the bare name. A workspace
    // member of the same name keeps its directory.
    let root = Path::new(project_root);
    let mut entry_by_name: BTreeMap<String, String> = BTreeMap::new();
    let mut refused_by_name: BTreeMap<String, String> = BTreeMap::new();
    // Each member folder's entry, once a load however many names point at
    // the folder, and each manifest's `main`, once a load however many
    // folder paths name the file; a refusal is kept as a read is.
    let mut entries: HashMap<String, OhpmMain> = HashMap::new();
    let mut mains: HashMap<Vec<u8>, OhpmMain> = HashMap::new();
    for (name, dir) in collect_ohpm_file_deps(root) {
        if by_name.contains_key(&name) {
            continue;
        }
        let main = entries.entry(dir.clone()).or_insert_with(|| {
            read_ohpm_main(root, &dir, &mut mains, &mut |steps| walk.charge(steps))
        });
        // No import of a name whose `main` probe or read the budget
        // refused resolves, as a folder whose manifest probe or read it
        // refused is no member: its bare import names nothing rather than a
        // guess in its folder. The folder, which the `file:` dependency
        // names without the read, is still a member's.
        let Ok(entry) = main else {
            refused_by_name.insert(name, dir);
            continue;
        };
        if let Some(entry) = entry {
            entry_by_name.insert(name.clone(), entry.clone());
        }
        by_name.insert(name, dir);
    }
    if walk.truncated {
        note_truncated();
    }

    if by_name.is_empty() && refused_by_name.is_empty() {
        return None;
    }
    Some(WorkspacePackages {
        by_name,
        entry_by_name,
        refused_by_name,
    })
}

/// One distinct entry of a load's workspace globs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Entry {
    /// A glob, normalized ([`contained_entry`]), whose folders are members.
    Glob(String),
    /// A negated glob, `\` read as `/`, whose matches are no member.
    Negated(String),
}

/// `patterns` as one load reads them: each entry once, by the text it is
/// read as, in the order it is first written. One that could leave the
/// project names no member and is dropped.
fn distinct_entries(patterns: &[String]) -> Vec<Entry> {
    let mut seen = HashSet::new();
    patterns
        .iter()
        .filter_map(|pattern| match pattern.strip_prefix('!') {
            Some(negated) => Some(Entry::Negated(negated.replace('\\', "/"))),
            None => contained_entry(pattern).map(Entry::Glob),
        })
        .filter(|entry| seen.insert(entry.clone()))
        .collect()
}

/// The members `patterns` name, by package name (`loadWorkspacePackages`,
/// upstream `8ed02020`): each glob's member folders in walk order, `name_of`
/// giving a folder's package name, once a load for each folder, and the
/// first folder to declare a name keeping it. What a negated glob (`!examples/with-nx`, pnpm's
/// `!**/example`) matches is no member, wherever the glob is listed; a
/// negation reads nothing, and its matching and its expressions take their
/// steps of `walk`'s budget ([`glob_matches`]), so a folder the budget leaves
/// a negated glob unmatched against is no member either. Probing a folder's
/// manifest takes [`MANIFEST_PROBE_STEPS`] first, and `name_of` reads it
/// through the charge it is handed ([`read_member_manifest`]), so a folder
/// whose probe or read the budget refuses is no member.
fn members_of_globs<L: FnMut(&str) -> Vec<String>>(
    walk: &mut GlobWalk<L>,
    patterns: &[String],
    mut name_of: impl FnMut(&str, &mut dyn FnMut(usize) -> bool) -> Option<String>,
) -> BTreeMap<String, String> {
    let entries = distinct_entries(patterns);
    let excluded: Vec<Vec<GlobSegment>> = entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Negated(glob) => Some(compile_glob(glob)),
            Entry::Glob(_) => None,
        })
        .collect();
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    // Each folder's package name, once a load: a negated glob leaves it
    // out (and one the budget leaves unmatched against it), or its
    // manifest names it, unless the budget refuses the probe or a piece.
    let mut decided: HashMap<String, Option<String>> = HashMap::new();
    for entry in &entries {
        let Entry::Glob(normalized) = entry else {
            continue;
        };
        for dir in expand_in(walk, normalized) {
            let name = match decided.get(&dir) {
                Some(name) => name.clone(),
                None => {
                    let name = if excluded
                        .iter()
                        .any(|glob| glob_matches(glob, &dir, walk) != Some(false))
                    {
                        None
                    } else if walk.charge(MANIFEST_PROBE_STEPS) {
                        name_of(&dir, &mut |steps| walk.charge(steps))
                    } else {
                        None
                    };
                    decided.insert(dir.clone(), name.clone());
                    name
                }
            };
            if let Some(pkg_name) = name {
                // First declaration wins (workspace-packages.ts:54).
                by_name.entry(pkg_name).or_insert(dir);
            }
        }
    }
    by_name
}

/// The ohpm manifest's file name.
pub const OHPM_MANIFEST: &str = "oh-package.json5";
/// How deep the walk descends below the project root (upstream
/// `OHPM_WALK_MAX_DEPTH`).
const OHPM_WALK_MAX_DEPTH: usize = 6;
/// How many directories the walk reads at most (upstream
/// `OHPM_WALK_DIR_BUDGET`).
const OHPM_WALK_DIR_BUDGET: usize = 8000;
/// The directories the walk never enters, besides every dot directory
/// (upstream `OHPM_SKIP_DIRS`).
const OHPM_SKIP_DIRS: [&str; 10] = [
    "node_modules",
    "oh_modules",
    ".git",
    ".codegraph",
    ".hvigor",
    ".preview",
    "build",
    "dist",
    "out",
    "oh-package-lock.json5",
];

/// Scan the project for `oh-package.json5` manifests and collect their
/// `file:` dependencies as members: dependency name → target directory
/// (project-relative posix) (`collectOhpmFileDeps`, `b635dd46` 106-177). A
/// name two manifests point at different directories is dropped entirely; a
/// target outside the project is no member.
fn collect_ohpm_file_deps(project_root: &Path) -> BTreeMap<String, String> {
    collect_ohpm_file_deps_within(project_root, OHPM_WALK_DIR_BUDGET)
}

/// [`collect_ohpm_file_deps`] reading at most `budget` directories.
fn collect_ohpm_file_deps_within(project_root: &Path, budget: usize) -> BTreeMap<String, String> {
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    let mut ambiguous: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::from([(String::new(), 0)]);
    let mut visited = 0usize;
    while let Some((relative, depth)) = queue.pop_front() {
        visited += 1;
        if visited > budget {
            break;
        }
        let dir = if relative.is_empty() {
            project_root.to_path_buf()
        } else {
            project_root.join(&relative)
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        // `DirEntry::file_type` does not follow links: a linked directory is
        // never entered and a linked manifest never read.
        let mut entries: Vec<(String, std::fs::FileType)> = entries
            .flatten()
            .filter_map(|entry| {
                // A name the index cannot store is skipped, as the scan
                // skips it (S1b-6).
                let name = codegraph_core::project_path::stored_name(&entry.file_name())
                    .ok()?
                    .to_string();
                Some((name, entry.file_type().ok()?))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, file_type) in entries {
            if file_type.is_dir() {
                if depth >= OHPM_WALK_MAX_DEPTH
                    || name.starts_with('.')
                    || OHPM_SKIP_DIRS.contains(&name.as_str())
                {
                    continue;
                }
                let child = if relative.is_empty() {
                    name
                } else {
                    format!("{relative}/{name}")
                };
                queue.push_back((child, depth + 1));
                continue;
            }
            if name != OHPM_MANIFEST || !file_type.is_file() {
                continue;
            }
            for (dependency, target) in read_ohpm_file_deps(&dir.join(&name)) {
                let Some(target) = project_relative(&relative, &target) else {
                    continue; // escapes the project
                };
                match by_name.get(&dependency) {
                    None => {
                        if !ambiguous.contains(&dependency) {
                            by_name.insert(dependency, target);
                        }
                    }
                    Some(existing) if *existing != target => {
                        by_name.remove(&dependency);
                        ambiguous.insert(dependency);
                    }
                    Some(_) => {}
                }
            }
        }
    }
    by_name
}

/// `relative` (a manifest's project-relative directory) joined with `path`,
/// normalized, or `None` when the result leaves the project lexically. The
/// project root itself is `""`, as upstream's `path.relative` gives it.
fn project_relative(relative: &str, path: &str) -> Option<String> {
    let joined = if relative.is_empty() {
        path.to_string()
    } else {
        format!("{relative}/{path}")
    };
    let normalized = crate::pathutil::lexical_relative(&joined)?;
    Some(if normalized == "." {
        String::new()
    } else {
        normalized
    })
}

/// The JSON of the ohpm manifest at `path`, read only when it is a regular
/// file, no link, within the default file-size limit (stat first), with its
/// JSON5 comments and trailing commas stripped; `None` otherwise or when it
/// does not parse (KEEP-RUST: upstream's jsonc-parser recovers a partial
/// value from a malformed file, this reads nothing).
fn read_ohpm_manifest(path: &Path) -> Option<Value> {
    #[cfg(test)]
    tests::note_ohpm_read();
    note_read(WorkspaceInput::File(path.to_path_buf()));
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > codegraph_core::config::DEFAULT_MAX_FILE_SIZE {
        return None;
    }
    let text = codegraph_core::source_file::read_regular_to_string(
        path,
        codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
    )
    .ok()?;
    serde_json::from_str(&crate::path_aliases::strip_jsonc(&text)).ok()
}

/// One manifest's `file:` dependencies as `(name, target)` pairs
/// (`readOhpmFileDeps`, `b635dd46` 179-198).
fn read_ohpm_file_deps(manifest: &Path) -> Vec<(String, String)> {
    let Some(Value::Object(dependencies)) =
        read_ohpm_manifest(manifest).and_then(|json| json.get("dependencies").cloned())
    else {
        return Vec::new();
    };
    dependencies
        .into_iter()
        .filter_map(|(name, value)| {
            let target = value.as_str()?.strip_prefix("file:")?.trim();
            (!target.is_empty()).then(|| (name, target.to_string()))
        })
        .collect()
}

/// The load's step budget refused a charge it could not hold whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Refused;

/// What reading an ohpm member's manifest for its `main` gave: the entry,
/// or none, or [`Refused`] when the budget refused its probe or a piece of
/// its read, which leaves no import of the name resolving
/// ([`WorkspacePackages::refused_by_name`]).
type OhpmMain = Result<Option<String>, Refused>;

/// The entry file member directory `dir`'s manifest names in `main`,
/// project-relative, or `Ok(None)` when the manifest, the field or a target
/// inside the project is missing (`readOhpmMain`, `b635dd46` 86-104), and
/// [`Refused`] when the load's budget refuses the probe or a piece of the
/// read. Probing the manifest takes [`MANIFEST_PROBE_STEPS`] through
/// `charge` first, and reading it each piece past its first
/// [`MANIFEST_PIECE_STEPS`], as a member's `package.json` does
/// ([`read_member_manifest`]).
fn read_ohpm_main(
    project_root: &Path,
    dir: &str,
    mains: &mut HashMap<Vec<u8>, OhpmMain>,
    charge: &mut dyn FnMut(usize) -> bool,
) -> OhpmMain {
    let manifest = if dir.is_empty() {
        project_root.join(OHPM_MANIFEST)
    } else {
        project_root.join(dir).join(OHPM_MANIFEST)
    };
    if !charge(MANIFEST_PROBE_STEPS) {
        return Err(Refused);
    }
    let main = ohpm_main_of(&manifest, mains, charge)?;
    Ok(main
        .and_then(|main| project_relative(dir, &main))
        .filter(|entry| !entry.is_empty()))
}

/// The `main` the ohpm manifest at `path` names, trimmed, or `Ok(None)`,
/// read as [`read_ohpm_manifest`] reads one (a regular file, no link,
/// within the default file-size limit), a piece at a time through
/// `charge`, and [`Refused`] once `charge` refuses a piece. A file more
/// than one path names, through links inside the project, is read once a
/// load, by its identity ([`codegraph_core::index_paths::physical_identity_of`]),
/// kept in `mains`, a refusal too, and recorded as an input for the first
/// path only. One the loader does not read, a link or a file past the
/// limit, is no input, as a sync digests each input: only a missing one
/// is, whose digest reads nothing.
fn ohpm_main_of(
    path: &Path,
    mains: &mut HashMap<Vec<u8>, OhpmMain>,
    charge: &mut dyn FnMut(usize) -> bool,
) -> OhpmMain {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        note_read(WorkspaceInput::File(path.to_path_buf()));
        return Ok(None);
    };
    if !meta.file_type().is_file() || meta.len() > codegraph_core::config::DEFAULT_MAX_FILE_SIZE {
        return Ok(None);
    }
    let identity = codegraph_core::index_paths::physical_identity_of(path);
    if let Some(main) = identity.as_ref().and_then(|identity| mains.get(identity)) {
        return main.clone();
    }
    #[cfg(test)]
    tests::note_ohpm_read();
    note_read(WorkspaceInput::File(path.to_path_buf()));
    let mut refused = false;
    let text = read_charged(
        path,
        codegraph_core::config::DEFAULT_MAX_FILE_SIZE,
        &mut |steps| {
            let held = charge(steps);
            refused |= !held;
            held
        },
    );
    let main = if refused {
        Err(Refused)
    } else {
        Ok(text
            .and_then(|text| {
                serde_json::from_str::<Value>(&crate::path_aliases::strip_jsonc(&text)).ok()
            })
            .and_then(|json| Some(json.get("main")?.as_str()?.trim().to_string()))
            .filter(|main| !main.is_empty()))
    };
    if let Some(identity) = identity {
        mains.insert(identity, main.clone());
    }
    main
}

/// Rewrite a bare workspace import to a project-relative path WITHOUT extension
/// (`resolveWorkspaceImport`, `workspace-packages.ts:70-86`).
///
/// Longest matching package name wins, a refused ohpm name too
/// ([`WorkspacePackages::refused_by_name`]), which resolves to nothing, so a
/// shorter member's folder never takes its imports. Returns `None` when no
/// member matches.
pub fn resolve_workspace_import(import_path: &str, ws: &WorkspacePackages) -> Option<String> {
    let mut best_name: Option<&str> = None;
    for name in ws.by_name.keys().chain(ws.refused_by_name.keys()) {
        if import_path == name || import_path.starts_with(&format!("{name}/")) {
            if best_name.is_none_or(|b| name.len() > b.len()) {
                best_name = Some(name);
            }
        }
    }
    let best_name = best_name?;
    // A refused name is no key of `by_name`: none of its imports resolves.
    let dir = ws.by_name.get(best_name)?;
    let subpath = &import_path[best_name.len()..]; // '' or '/widgets'
    // A bare member import resolves straight to the entry its manifest
    // names (ohpm `main`, upstream `b635dd46` 220-227): the caller's
    // as-written check hits it without extension or index guessing.
    if subpath.is_empty()
        && let Some(entry) = ws.entry_by_name.get(best_name)
    {
        return Some(entry.clone());
    }
    Some(collapse_slashes(&format!("{dir}{subpath}")))
}

fn collapse_slashes(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut prev_slash = false;
    for ch in path.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push(ch);
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// Read workspace glob patterns from package.json + pnpm-workspace.yaml
/// (`readWorkspaceGlobs`, `workspace-packages.ts:89-118`).
fn read_workspace_globs(project_root: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();

    note_read(WorkspaceInput::File(
        Path::new(project_root).join("package.json"),
    ));
    if let Ok(text) = codegraph_core::source_file::read_regular_to_string(
        &Path::new(project_root).join("package.json"),
        codegraph_core::source_file::CONFIG_READ_LIMIT,
    ) {
        if let Ok(pkg) = serde_json::from_str::<Value>(&text) {
            match pkg.get("workspaces") {
                Some(Value::Array(ws)) => {
                    out.extend(ws.iter().filter_map(Value::as_str).map(str::to_string));
                }
                Some(Value::Object(obj)) => {
                    if let Some(Value::Array(pkgs)) = obj.get("packages") {
                        out.extend(pkgs.iter().filter_map(Value::as_str).map(str::to_string));
                    }
                }
                _ => {}
            }
        }
    }

    note_read(WorkspaceInput::File(
        Path::new(project_root).join("pnpm-workspace.yaml"),
    ));
    if let Ok(yaml) = codegraph_core::source_file::read_regular_to_string(
        &Path::new(project_root).join("pnpm-workspace.yaml"),
        codegraph_core::source_file::CONFIG_READ_LIMIT,
    ) {
        out.extend(parse_pnpm_packages(&yaml));
    }

    out
}

/// Minimal pnpm-workspace.yaml `packages:` extractor
/// (`parsePnpmPackages`, `workspace-packages.ts:128-148`).
fn parse_pnpm_packages(yaml: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut in_packages = false;
    for line in yaml.lines() {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("packages") && line.trim_start().contains(':') {
            // Match `^\s*packages\s*:`.
            let after = trimmed_start.trim_start_matches("packages");
            if after.trim_start().starts_with(':') {
                in_packages = true;
                continue;
            }
        }
        if in_packages {
            let t = line.trim_start();
            if let Some(rest) = t.strip_prefix('-') {
                let item = rest.trim();
                let item = item.trim_matches(|c| c == '\'' || c == '"');
                out.push(item.to_string());
                continue;
            }
            // A non-list, non-blank, non-indented line ends the block.
            if !line.trim().is_empty() && !line.starts_with(char::is_whitespace) {
                in_packages = false;
            }
        }
    }
    out
}

/// A workspace entry as the project-relative pattern it names: `\` read as
/// `/`, `.` segments, repeated and trailing `/` dropped, `..` folded
/// (`./packages/*/` is `packages/*`, the root itself `.`); `None` for one
/// that could leave the project lexically, which names no member
/// (`expandWorkspaceGlob`'s guard, upstream `d2facd72`, #3351). A trailing
/// `/` is dropped as normalization does, after the root check, so `/` alone
/// stays an absolute path.
fn contained_entry(pattern: &str) -> Option<String> {
    crate::pathutil::lexical_relative(pattern)
}

/// `relative`, a project path the loader reads (a member folder or a folder
/// a glob lists), joined to `project_root`, or `None` when it could leave
/// the root lexically (`lexical_path_within_root`). The root is `""` or
/// `.`.
fn within_root(project_root: &str, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() || relative == "." {
        return Some(PathBuf::from(project_root));
    }
    crate::pathutil::lexical_path_within_root(project_root, relative)
}

/// Folders no wildcard matches while a glob walks: installed packages
/// (upstream `GLOB_SKIP_DIRS`), besides every dot folder.
const GLOB_SKIP_DIRS: [&str; 2] = ["node_modules", "bower_components"];
/// Folders a `**` does not descend into either, as pnpm's default ignores do
/// not: their fixture packages are no members, and their names (`react`,
/// `lodash`) would make imports of the real package the project's (upstream
/// `GLOBSTAR_SKIP_DIRS`).
const GLOBSTAR_SKIP_DIRS: [&str; 2] = ["test", "tests"];
/// How many levels below its literal prefix a glob's walk lists (upstream
/// `GLOBSTAR_MAX_DEPTH`): the prefix itself is level 0.
const GLOBSTAR_MAX_DEPTH: usize = 8;
/// How many distinct folders one load's glob walks list at most, together
/// (upstream `GLOB_DIR_BUDGET`, which is each glob's).
pub const GLOB_DIR_BUDGET: usize = 10_000;
/// How many steps one load's work takes at most, its walks, exact entries,
/// negated globs, member manifests and ohpm members' `main` reads together
/// (KEEP-RUST: upstream has no such bound): a step is one glob matching one
/// folder's name, one place a negated glob may be at matching one folder of
/// a member's path, or an exact entry, or a `**` that matches no folder,
/// naming its folder. A wildcard match takes `match_steps`, the first of
/// them that step; compiling a wildcard segment's expression, a negated
/// glob's too, `compile_steps`; and probing a member folder's manifest, or
/// an ohpm member's for its `main`, `MANIFEST_PROBE_STEPS`, each piece it
/// reads past the first `MANIFEST_PIECE_STEPS` more. Each glob walks the
/// folders it reaches whatever another glob walked, so distinct entries
/// over the same folders cost entries times folders; the bound leaves room
/// for a glob that matches every one of the [`GLOB_DIR_BUDGET`] folders a
/// load may list and probes each one's small manifest (190,000 steps).
pub const GLOB_STEP_BUDGET: usize = 200_000;
/// How many of [`GLOB_STEP_BUDGET`]'s steps compiling each
/// [`GLOB_COMPILE_BYTES`] bytes of a wildcard segment's expression takes
/// (KEEP-RUST): at the worst rate measured, compiling that many bytes costs
/// about this many steps, so one load compiles at most 400 expressions,
/// however few names each glob matches, and at most 12,800 bytes of
/// segment.
const GLOB_COMPILE_STEPS: usize = 500;
/// How many bytes of a wildcard segment each [`GLOB_COMPILE_STEPS`] pays
/// for: a compile takes [`compile_steps`].
const GLOB_COMPILE_BYTES: usize = 32;
/// How many byte pairs of one wildcard match, its segment's bytes times the
/// name's, each of [`GLOB_STEP_BUDGET`]'s steps pays for (KEEP-RUST): at
/// the worst rate measured, matching about this many costs a step, so a
/// match takes [`match_steps`].
const GLOB_MATCH_PAIRS: usize = 32;
/// The steps probing a member folder's manifest takes (KEEP-RUST), its
/// first [`MANIFEST_PIECE`] bytes read and parsed included: at the rate
/// measured, a probe of a small manifest costs about this many, so a load
/// probes at most about 10,500 member manifests (each after the step that
/// names its folder) and, with ohpm members', which take no such step, at
/// most 11,111 (200,000 / 18).
const MANIFEST_PROBE_STEPS: usize = 18;
/// The bytes of a member manifest one piece holds: a probe reads the first
/// for [`MANIFEST_PROBE_STEPS`].
const MANIFEST_PIECE: usize = 4_096;
/// The steps each piece of a member manifest past its first takes as it is
/// read (KEEP-RUST): at the worst rate measured, reading and parsing a
/// piece of JSON costs about this many, so one load reads at most about
/// 3.6 MiB of member manifests past their first pieces.
const MANIFEST_PIECE_STEPS: usize = 220;

/// Whether a wildcard skips the folder `name` while a glob walks: a dot
/// folder or one of [`GLOB_SKIP_DIRS`].
fn hidden_from_wildcards(name: &str) -> bool {
    name.starts_with('.') || GLOB_SKIP_DIRS.contains(&name)
}

/// What one folder segment of a workspace glob matches.
#[derive(Debug)]
enum SegmentKind {
    /// A folder of exactly the segment's text.
    Literal,
    /// `**`: any number of folders, none included.
    Globstar,
    /// `*`, `?` or `{a,b}` within one name: a name the expression matches,
    /// none when it does not compile. The expression is compiled the first
    /// time a name is matched against the segment, so a glob that matches
    /// no name compiles none, and the compile takes its steps of the load's
    /// budget ([`compile_steps`]).
    Wildcard(OnceCell<Option<regex::Regex>>),
}

/// One folder segment of a workspace glob (upstream `GlobSegment`).
#[derive(Debug)]
struct GlobSegment {
    text: String,
    kind: SegmentKind,
}

impl GlobSegment {
    /// Whether the segment can match more than one name.
    fn is_wildcard(&self) -> bool {
        !matches!(self.kind, SegmentKind::Literal)
    }
}

/// A glob's folder segments, `.` and empty ones dropped (upstream
/// `compileGlob`): `**` alone across folders, and a segment holding `*`,
/// `?` or `{` a wildcard within one name. A run of `**` is one segment, as
/// it matches what one does (`a/**/**/b` is `a/**/b`): each step of a walk
/// would otherwise step over every `**` of the run after every place in it.
fn compile_glob(pattern: &str) -> Vec<GlobSegment> {
    let mut glob: Vec<GlobSegment> = Vec::new();
    for text in pattern
        .split('/')
        .filter(|text| !text.is_empty() && *text != ".")
    {
        let kind = if text == "**" {
            if glob
                .last()
                .is_some_and(|segment| matches!(segment.kind, SegmentKind::Globstar))
            {
                continue;
            }
            SegmentKind::Globstar
        } else if text.contains(['*', '?', '{']) {
            SegmentKind::Wildcard(OnceCell::new())
        } else {
            SegmentKind::Literal
        };
        glob.push(GlobSegment {
            text: text.to_string(),
            kind,
        });
    }
    glob
}

/// The expression a wildcard segment matches a whole folder name with, as
/// upstream's `compileGlob` builds it: `*` any run of characters, `?` one,
/// a `{a,b}` holding no other brace one of its comma-separated choices,
/// which may hold `*` and `?` too, and any other character, a brace
/// included, itself. `None` when the expression would exceed the regex
/// engine's size limit.
fn segment_regex(text: &str) -> Option<regex::Regex> {
    /// `text`'s characters, with `*` and `?` as wildcards.
    fn push_wildcards(source: &mut String, text: &str) {
        for character in text.chars() {
            match character {
                '*' => source.push_str("[^/]*"),
                '?' => source.push_str("[^/]"),
                other => source.push_str(&regex::escape(other.encode_utf8(&mut [0; 4]))),
            }
        }
    }
    #[cfg(test)]
    tests::note_compile(text.len());
    let characters: Vec<char> = text.chars().collect();
    let mut source = String::from("^");
    let mut at = 0;
    while at < characters.len() {
        if characters[at] == '{' {
            let close = characters[at + 1..]
                .iter()
                .position(|&character| character == '{' || character == '}')
                .map(|offset| at + 1 + offset)
                .filter(|&close| characters[close] == '}');
            if let Some(close) = close {
                let choices: String = characters[at + 1..close].iter().collect();
                source.push_str("(?:");
                for (index, choice) in choices.split(',').enumerate() {
                    if index > 0 {
                        source.push('|');
                    }
                    push_wildcards(&mut source, choice);
                }
                source.push(')');
                at = close + 1;
                continue;
            }
        }
        push_wildcards(&mut source, &characters[at].to_string());
        at += 1;
    }
    source.push('$');
    regex::Regex::new(&source).ok()
}

/// The states a folder named `name` leads to from `states` (upstream
/// `globStep`). While a glob `walking` lists folders, a wildcard skips what
/// [`hidden_from_wildcards`] names and a `**` also [`GLOBSTAR_SKIP_DIRS`]; a
/// segment written out matches its folder whatever the name. A wildcard
/// segment matched for the first time compiles its expression for
/// [`compile_steps`], and each match takes [`match_steps`], the first
/// of them the step the caller took for the name or the place: `charge` is
/// asked for each before the work is done, and `None` when it refuses one.
fn glob_step(
    glob: &[GlobSegment],
    states: &BTreeSet<usize>,
    name: &str,
    walking: bool,
    charge: &mut impl FnMut(usize) -> bool,
) -> Option<BTreeSet<usize>> {
    #[cfg(test)]
    tests::note_places(states.len());
    let hidden = walking && hidden_from_wildcards(name);
    let mut next = BTreeSet::new();
    for &state in states {
        let Some(segment) = glob.get(state) else {
            continue;
        };
        match &segment.kind {
            SegmentKind::Globstar => {
                if !hidden && !(walking && GLOBSTAR_SKIP_DIRS.contains(&name)) {
                    next.insert(state);
                }
            }
            SegmentKind::Wildcard(regex) => {
                if hidden {
                    continue;
                }
                if regex.get().is_none() && !charge(compile_steps(&segment.text)) {
                    return None;
                }
                let Some(expression) = regex.get_or_init(|| segment_regex(&segment.text)) else {
                    continue;
                };
                let more = match_steps(&segment.text, name) - 1;
                if more > 0 && !charge(more) {
                    return None;
                }
                #[cfg(test)]
                tests::note_match(segment.text.len(), name.len());
                if expression.is_match(name) {
                    next.insert(state + 1);
                }
            }
            SegmentKind::Literal => {
                if segment.text == name {
                    next.insert(state + 1);
                }
            }
        }
    }
    Some(glob_closure(glob, next))
}

/// The steps compiling the expression of the wildcard segment `text`
/// takes: [`GLOB_COMPILE_STEPS`] for each [`GLOB_COMPILE_BYTES`] of its
/// bytes.
fn compile_steps(text: &str) -> usize {
    GLOB_COMPILE_STEPS.saturating_mul(text.len().div_ceil(GLOB_COMPILE_BYTES))
}

/// The steps matching the wildcard segment `text` against `name` takes:
/// one for each [`GLOB_MATCH_PAIRS`] of their byte pairs, at least one.
fn match_steps(text: &str, name: &str) -> usize {
    text.len()
        .saturating_mul(name.len())
        .div_ceil(GLOB_MATCH_PAIRS)
        .max(1)
}

/// `states` with each `**` that can match no folder at all stepped over
/// (upstream `globClosure`).
fn glob_closure(glob: &[GlobSegment], mut states: BTreeSet<usize>) -> BTreeSet<usize> {
    for state in states.clone() {
        let mut at = state;
        while glob
            .get(at)
            .is_some_and(|segment| matches!(segment.kind, SegmentKind::Globstar))
        {
            #[cfg(test)]
            tests::note_closure_step();
            at += 1;
            states.insert(at);
        }
    }
    states
}

/// Whether a negated workspace glob (`**/example`, `examples/with-*`)
/// matches the member folder `dir` (upstream `workspaceGlobMatches`):
/// matching each folder of `dir` takes a step of `walk`'s budget for each
/// place the glob may be at, as the work grows with them, and a wildcard
/// match and an expression it compiles their steps ([`glob_step`]); `None`
/// when the budget refuses one.
fn glob_matches<L: FnMut(&str) -> Vec<String>>(
    glob: &[GlobSegment],
    dir: &str,
    walk: &mut GlobWalk<L>,
) -> Option<bool> {
    let mut states = glob_closure(glob, BTreeSet::from([0]));
    for name in dir
        .split('/')
        .filter(|name| !name.is_empty() && *name != ".")
    {
        if !walk.take(states.len()) {
            return None;
        }
        states = glob_step(glob, &states, name, false, &mut |steps| walk.charge(steps))?;
        if states.is_empty() {
            return Some(false);
        }
    }
    Some(states.contains(&glob.len()))
}

/// The names of the folders in `dir` a glob's walk steps through, as the
/// file system lists them: each entry that is a directory itself, no link,
/// with a name the index can store (S1b-6).
fn folder_entries(dir: &Path) -> Vec<String> {
    #[cfg(test)]
    tests::note_listing();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            codegraph_core::project_path::stored_name(&entry.file_name())
                .ok()
                .map(str::to_string)
        })
        .collect()
}

/// [`folder_entries`] of `relative`, a project path (`""` the root), whose
/// listing is a workspace input; none for one that could leave the root.
fn list_folder(project_root: &str, relative: &str) -> Vec<String> {
    let Some(dir) = within_root(project_root, relative) else {
        return Vec::new();
    };
    note_read(WorkspaceInput::MemberListing(dir.clone()));
    folder_entries(&dir)
}

/// The folders one load's globs walk (KEEP-RUST: upstream gives each glob
/// a budget of its own and lists a folder for each glob that reaches it):
/// each folder is listed once, its names put in name order, and at most
/// [`GLOB_DIR_BUDGET`] distinct folders are queued for listing across the
/// load's globs, the first in the order the globs walk them. A folder is
/// queued when a walk is to list it, as upstream counts only the folders it
/// reads; a walk that stops, at the step budget or at a charge the budget
/// refuses, leaves the folders it queued unlisted, and after it no walk of
/// the load lists a folder, so those places take none from a later glob.
/// The load's walks, exact entries, negated globs, member manifests and
/// ohpm members' `main` reads together take at most [`GLOB_STEP_BUDGET`]
/// steps, charged as that constant says.
struct GlobWalk<L> {
    /// The names of the folders in a folder, by project path (`""` the
    /// root), in any order.
    lister: L,
    /// Each folder listed so far, with those names in name order.
    listed: HashMap<String, Vec<String>>,
    /// Each folder queued for listing so far.
    admitted: HashSet<String>,
    /// The steps the load took ([`GLOB_STEP_BUDGET`]), its matches,
    /// compiles and manifest reads included.
    steps: usize,
    /// Whether a budget left a folder unqueued, or a name unmatched, an
    /// expression uncompiled or a manifest unread.
    truncated: bool,
    /// Whether a walk stopped at a charge the budget refused: no walk of
    /// the load lists a folder after it.
    stopped: bool,
}

impl<L: FnMut(&str) -> Vec<String>> GlobWalk<L> {
    fn new(lister: L) -> Self {
        Self {
            lister,
            listed: HashMap::new(),
            admitted: HashSet::new(),
            steps: 0,
            truncated: false,
            stopped: false,
        }
    }

    /// Whether the load's walks may take one more matching step, which it
    /// then takes: once [`GLOB_STEP_BUDGET`] are taken, every walk stops
    /// where it is.
    fn step(&mut self) -> bool {
        self.take(1)
    }

    /// Whether the budget holds `steps` whole, which are then taken: the
    /// steps of a wildcard match past its first, or of a compile. A charge
    /// the budget cannot hold takes none, the work it pays for is not done,
    /// and the load says it stopped.
    fn charge(&mut self, steps: usize) -> bool {
        if self.steps.saturating_add(steps) <= GLOB_STEP_BUDGET {
            self.steps += steps;
            return true;
        }
        self.truncated = true;
        false
    }

    /// Whether a walk may list a folder and copy its names, taking no step:
    /// none may once the budget is spent, or once a walk of the load
    /// stopped at a charge the budget refused ([`Self::stop`]).
    fn may_list(&mut self) -> bool {
        if self.stopped {
            self.truncated = true;
            return false;
        }
        self.take(0)
    }

    /// A walk stopped at a charge the budget refused, after it listed the
    /// folder whose name needed it: no later walk lists a folder, as none
    /// does once the budget is spent, so the listings and the names they
    /// copy stay within the budget's worth and that one folder's.
    fn stop(&mut self) {
        self.stopped = true;
        self.truncated = true;
    }

    /// Whether the budget has a step left, `steps` of which are then taken.
    fn take(&mut self, steps: usize) -> bool {
        if self.steps < GLOB_STEP_BUDGET {
            self.steps += steps;
            return true;
        }
        self.truncated = true;
        false
    }

    /// Whether `relative` may be listed: it is queued already, or the
    /// budget has room for it, which it then takes.
    fn admit(&mut self, relative: &str) -> bool {
        if self.admitted.contains(relative) {
            return true;
        }
        if self.admitted.len() < GLOB_DIR_BUDGET {
            self.admitted.insert(relative.to_string());
            return true;
        }
        self.truncated = true;
        false
    }

    /// The names of the folders in `relative`, in name order, listed the
    /// first time a glob asks.
    fn names(&mut self, relative: &str) -> &[String] {
        if !self.listed.contains_key(relative) {
            let mut names = (self.lister)(relative);
            names.sort();
            self.listed.insert(relative.to_string(), names);
        }
        &self.listed[relative]
    }
}

/// Expand the workspace glob `normalized`, an entry [`contained_entry`]
/// keeps, to the member folders it matches, nearest first
/// (`expandWorkspaceGlob`, upstream `8ed02020`, #2638, with `d2facd72`'s
/// guard): `packages/*`, `packages/plugin-*`, `apps/*/web`, `{apps,libs}/*`,
/// and the nested members of pnpm's `packages/**/*` or npm's `libs/**/*`.
/// An exact entry is the folder it names, for a step of `walk`'s budget,
/// as is the folder before a `**` that matches no folder (`tools/**`).
///
/// The walk lists the glob's literal prefix and goes breadth-first, each
/// folder's names in name order, so a member nearer the root comes before
/// a deeper one and a sync and a fresh index see the same order whatever
/// the file system lists. It lists no folder more than
/// [`GLOBSTAR_MAX_DEPTH`] levels below the prefix, and none past `walk`'s
/// budget; each folder it lists is a workspace input. A folder the last
/// level matches is a member or nothing, and takes no place in the budget.
/// It stops where it is, keeping the members it found, at a match or a
/// compile the budget cannot hold whole, after which no walk of the load
/// lists a folder, or once the load has taken [`GLOB_STEP_BUDGET`] steps,
/// after which none lists one either.
fn expand_in<L: FnMut(&str) -> Vec<String>>(
    walk: &mut GlobWalk<L>,
    normalized: &str,
) -> Vec<String> {
    let glob = compile_glob(normalized);
    let Some(first) = glob.iter().position(GlobSegment::is_wildcard) else {
        // An exact entry names its folder for a step, so a load decides a
        // bounded number of folders however many entries it reads.
        if !walk.step() {
            return Vec::new();
        }
        return vec![normalized.to_string()]; // exact directory
    };

    let base = glob[..first]
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join("/");
    let start = glob_closure(&glob, BTreeSet::from([first]));
    let mut out = Vec::new();
    // `tools/**` is `tools` too, as npm and pnpm match `tools/**/package.json`;
    // naming it takes a step, as an exact entry's folder does.
    if start.contains(&glob.len()) {
        if !walk.step() {
            return out;
        }
        out.push(if base.is_empty() {
            ".".to_string()
        } else {
            base.clone()
        });
    }
    if !walk.admit(&base) {
        return out;
    }
    let mut level = vec![(base, start)];
    for depth in 0..=GLOBSTAR_MAX_DEPTH {
        if level.is_empty() {
            break;
        }
        // The folders the last level matches are members or nothing: no
        // level lists them, so none takes a place in the budget.
        let last = depth == GLOBSTAR_MAX_DEPTH;
        let mut next = Vec::new();
        for (relative, states) in level {
            // A folder is listed and its names copied only while the
            // load has a step left for them and no walk has stopped at a
            // charge the budget refused.
            if !walk.may_list() {
                return out;
            }
            #[cfg(test)]
            tests::note_names_copied(walk.names(&relative).len());
            for name in walk.names(&relative).to_vec() {
                if !walk.step() {
                    return out;
                }
                let Some(advanced) =
                    glob_step(&glob, &states, &name, true, &mut |steps| walk.charge(steps))
                else {
                    walk.stop();
                    return out;
                };
                if advanced.is_empty() {
                    continue;
                }
                let child = if relative.is_empty() {
                    name
                } else {
                    format!("{relative}/{name}")
                };
                if advanced.contains(&glob.len()) {
                    out.push(child.clone());
                }
                if !last && advanced.iter().any(|&state| state < glob.len()) && walk.admit(&child) {
                    next.push((child, advanced));
                }
            }
        }
        level = next;
    }
    out
}

/// `pattern` expanded by a load of its own ([`expand_in`]); an entry that
/// could leave the project names none ([`contained_entry`]).
#[cfg(test)]
fn expand_workspace_glob(project_root: &str, pattern: &str) -> Vec<String> {
    let Some(normalized) = contained_entry(pattern) else {
        return Vec::new();
    };
    expand_in(
        &mut GlobWalk::new(|relative: &str| list_folder(project_root, relative)),
        &normalized,
    )
}

/// Read the `name` field from a member directory's package.json
/// (`readPackageName`, `workspace-packages.ts:173-180`), each piece past
/// its first taking its steps through `charge` ([`read_member_manifest`]).
fn read_package_name(dir_abs: &Path, charge: &mut dyn FnMut(usize) -> bool) -> Option<String> {
    #[cfg(test)]
    tests::note_manifest_read();
    let path = dir_abs.join("package.json");
    note_read(WorkspaceInput::File(path.clone()));
    let text = read_member_manifest(&path, charge)?;
    let pkg: Value = serde_json::from_str(&text).ok()?;
    pkg.get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The text of the member manifest at `path`, read as
/// [`codegraph_core::source_file::read_regular_to_string`] reads it under
/// [`codegraph_core::source_file::CONFIG_READ_LIMIT`], a piece at a time
/// ([`read_charged`]).
fn read_member_manifest(path: &Path, charge: &mut dyn FnMut(usize) -> bool) -> Option<String> {
    read_charged(path, codegraph_core::source_file::CONFIG_READ_LIMIT, charge)
}

/// The text of the manifest at `path`, read as
/// [`codegraph_core::source_file::read_regular_to_string`] reads it under
/// `limit`, a piece at a time: the first [`MANIFEST_PIECE`] bytes come with
/// the probe, and each further piece takes [`MANIFEST_PIECE_STEPS`] through
/// `charge` as it is read, before the next is read or the text parsed.
/// `None` for no regular file, one past the limit or not UTF-8, and once
/// `charge` refuses a piece.
fn read_charged(path: &Path, limit: u64, charge: &mut dyn FnMut(usize) -> bool) -> Option<String> {
    use std::io::Read as _;
    let (file, metadata) = codegraph_core::source_file::open_regular_file(path).ok()?;
    if metadata.len() > limit {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    let mut file = file.take(limit + 1);
    loop {
        let read = (&mut file)
            .take(MANIFEST_PIECE as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if read == 0 {
            break;
        }
        if bytes.len() > MANIFEST_PIECE {
            #[cfg(test)]
            tests::note_manifest_pieces(1);
            if !charge(MANIFEST_PIECE_STEPS) {
                return None;
            }
        }
        if read < MANIFEST_PIECE {
            break;
        }
    }
    if bytes.len() as u64 > limit {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::PathBuf;

    thread_local! {
        /// Folder listings, manifest reads, recorded inputs, compiled
        /// expressions, the places of a glob matched against a name, the
        /// `**` a closure stepped over, the names a walk copied out of its
        /// listings, the ohpm manifests read, the byte pairs wildcard
        /// matches took, the bytes of segment compiled and the 4 KiB pieces
        /// member manifest reads took in past their first on this thread.
        static LISTINGS: Cell<usize> = const { Cell::new(0) };
        static MANIFESTS: Cell<usize> = const { Cell::new(0) };
        static RECORDED: Cell<usize> = const { Cell::new(0) };
        static COMPILES: Cell<usize> = const { Cell::new(0) };
        static PLACES: Cell<usize> = const { Cell::new(0) };
        static CLOSURE: Cell<usize> = const { Cell::new(0) };
        static COPIED: Cell<usize> = const { Cell::new(0) };
        static OHPM_READS: Cell<usize> = const { Cell::new(0) };
        static PAIRS: Cell<usize> = const { Cell::new(0) };
        static COMPILED_BYTES: Cell<usize> = const { Cell::new(0) };
        static PIECES: Cell<usize> = const { Cell::new(0) };
    }

    /// The loader lists a folder.
    pub(super) fn note_listing() {
        LISTINGS.with(|count| count.set(count.get() + 1));
    }

    /// The loader reads a member folder's `package.json`.
    pub(super) fn note_manifest_read() {
        MANIFESTS.with(|count| count.set(count.get() + 1));
    }

    /// A member manifest read takes in `pieces` pieces of 4 KiB past its
    /// first.
    pub(super) fn note_manifest_pieces(pieces: usize) {
        PIECES.with(|count| count.set(count.get() + pieces));
    }

    /// The recorder of [`workspace_inputs`] keeps an input.
    pub(super) fn note_recorded() {
        RECORDED.with(|count| count.set(count.get() + 1));
    }

    /// The loader compiles the expression of a wildcard segment of `bytes`
    /// bytes.
    pub(super) fn note_compile(bytes: usize) {
        COMPILES.with(|count| count.set(count.get() + 1));
        COMPILED_BYTES.with(|count| count.set(count.get() + bytes));
    }

    /// The loader matches `places` places a glob may be at against a name.
    pub(super) fn note_places(places: usize) {
        PLACES.with(|count| count.set(count.get() + places));
    }

    /// A closure steps over a `**` after a place.
    pub(super) fn note_closure_step() {
        CLOSURE.with(|count| count.set(count.get() + 1));
    }

    /// A walk copies `names` names out of a folder's listing.
    pub(super) fn note_names_copied(names: usize) {
        COPIED.with(|count| count.set(count.get() + names));
    }

    /// The loader reads an `oh-package.json5`.
    pub(super) fn note_ohpm_read() {
        OHPM_READS.with(|count| count.set(count.get() + 1));
    }

    /// The loader matches a wildcard segment of `segment` bytes against a
    /// name of `name` bytes.
    pub(super) fn note_match(segment: usize, name: usize) {
        PAIRS.with(|count| count.set(count.get() + segment * name));
    }

    /// What `run` returns, with how many folders it listed and how many
    /// member manifests it read.
    fn counted<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
        LISTINGS.with(|count| count.set(0));
        MANIFESTS.with(|count| count.set(0));
        let out = run();
        (out, LISTINGS.with(Cell::get), MANIFESTS.with(Cell::get))
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let mut p = std::env::temp_dir();
        p.push(format!("cg-ws-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).expect("mkdir temp");
        p
    }

    fn write_pkg(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("package.json"),
            format!("{{ \"name\": \"{name}\" }}"),
        )
        .unwrap();
    }

    #[test]
    fn workspace_inputs_are_every_file_read_and_folder_listed() {
        let root = temp_dir("inputs");
        std::fs::write(
            root.join("package.json"),
            "{ \"workspaces\": [\"packages/*\"] }",
        )
        .unwrap();
        write_pkg(&root.join("packages/ui"), "@acme/ui");
        std::fs::create_dir_all(root.join("packages/bare")).unwrap();
        std::fs::create_dir_all(root.join("packages/node_modules")).unwrap();
        std::fs::write(root.join("packages/README.md"), "members\n").unwrap();
        assert_eq!(
            workspace_inputs(&root.to_string_lossy()),
            [
                WorkspaceInput::File(root.join("package.json")),
                WorkspaceInput::File(root.join("pnpm-workspace.yaml")),
                WorkspaceInput::MemberListing(root.join("packages")),
                WorkspaceInput::File(root.join("packages/bare/package.json")),
                WorkspaceInput::File(root.join("packages/ui/package.json")),
            ]
        );
        // The listing is the member folders: no file, no `node_modules`.
        assert_eq!(member_listing(&root.join("packages")), ["bare", "ui"]);
        // No workspace: only the two root files are read.
        std::fs::write(root.join("package.json"), "{ \"name\": \"solo\" }").unwrap();
        assert_eq!(
            workspace_inputs(&root.to_string_lossy()),
            [
                WorkspaceInput::File(root.join("package.json")),
                WorkspaceInput::File(root.join("pnpm-workspace.yaml")),
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn collapse_slashes_dedupes() {
        assert_eq!(collapse_slashes("a//b///c"), "a/b/c");
        assert_eq!(collapse_slashes("a/b"), "a/b");
        assert_eq!(collapse_slashes("/a//"), "/a/");
    }

    #[test]
    fn parse_pnpm_packages_extracts_list() {
        let yaml = "packages:\n  - 'packages/*'\n  - \"apps/*\"\n  - libs/one\nother: x\n";
        let out = parse_pnpm_packages(yaml);
        assert_eq!(out, vec!["packages/*", "apps/*", "libs/one"]);
    }

    #[test]
    fn parse_pnpm_packages_block_ends_on_dedent() {
        let yaml = "packages:\n  - a/*\nnextkey:\n  - b/*\n";
        let out = parse_pnpm_packages(yaml);
        assert_eq!(out, vec!["a/*"]);
    }

    #[test]
    fn parse_pnpm_packages_no_packages_key() {
        assert!(parse_pnpm_packages("foo:\n  - bar\n").is_empty());
    }

    #[test]
    fn expand_workspace_glob_exact_dir_no_star() {
        let root = temp_dir("exact");
        let out = expand_workspace_glob(root.to_str().unwrap(), "packages/ui");
        assert_eq!(out, vec!["packages/ui"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn expand_workspace_glob_expands_star() {
        let root = temp_dir("star");
        write_pkg(&root.join("packages/a"), "@s/a");
        write_pkg(&root.join("packages/b"), "@s/b");
        std::fs::create_dir_all(root.join("packages/node_modules")).unwrap();
        std::fs::create_dir_all(root.join("packages/.hidden")).unwrap();
        let mut out = expand_workspace_glob(root.to_str().unwrap(), "packages/*");
        out.sort();
        assert_eq!(out, vec!["packages/a", "packages/b"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn expand_workspace_glob_star_at_root() {
        let root = temp_dir("rootstar");
        write_pkg(&root.join("alpha"), "alpha");
        let mut out = expand_workspace_glob(root.to_str().unwrap(), "*");
        out.sort();
        assert!(out.contains(&"alpha".to_string()));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn expand_workspace_glob_missing_dir_empty() {
        let root = temp_dir("missing");
        let out = expand_workspace_glob(root.to_str().unwrap(), "nope/*");
        assert!(out.is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn read_package_name_reads_and_filters_empty() {
        let root = temp_dir("readname");
        write_pkg(&root.join("p"), "mypkg");
        assert_eq!(
            read_package_name(&root.join("p"), &mut |_| true),
            Some("mypkg".to_string())
        );
        std::fs::write(root.join("p").join("package.json"), r#"{ "name": "" }"#).unwrap();
        assert!(read_package_name(&root.join("p"), &mut |_| true).is_none());
        std::fs::write(root.join("p").join("package.json"), r#"{ }"#).unwrap();
        assert!(read_package_name(&root.join("p"), &mut |_| true).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_from_package_json_array() {
        let root = temp_dir("wsarr");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["packages/*"] }"#,
        )
        .unwrap();
        write_pkg(&root.join("packages/ui"), "@app/ui");
        write_pkg(&root.join("packages/core"), "@app/core");
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("ws");
        assert_eq!(ws.by_name.get("@app/ui"), Some(&"packages/ui".to_string()));
        assert_eq!(
            ws.by_name.get("@app/core"),
            Some(&"packages/core".to_string())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_from_object_form() {
        let root = temp_dir("wsobj");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": { "packages": ["libs/*"] } }"#,
        )
        .unwrap();
        write_pkg(&root.join("libs/x"), "x");
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("ws");
        assert_eq!(ws.by_name.get("x"), Some(&"libs/x".to_string()));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_from_pnpm_yaml() {
        let root = temp_dir("wspnpm");
        std::fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'apps/*'\n",
        )
        .unwrap();
        write_pkg(&root.join("apps/web"), "web");
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("ws");
        assert_eq!(ws.by_name.get("web"), Some(&"apps/web".to_string()));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_none_for_single_repo() {
        let root = temp_dir("single");
        std::fs::write(root.join("package.json"), r#"{ "name": "solo" }"#).unwrap();
        assert!(load_workspace_packages(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_none_when_members_have_no_name() {
        let root = temp_dir("noname");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["packages/*"] }"#,
        )
        .unwrap();
        std::fs::create_dir_all(root.join("packages/nada")).unwrap();
        assert!(load_workspace_packages(root.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// A root `package.json` that is a FIFO reads as absent, without waiting
    /// for a writer that never comes.
    #[cfg(unix)]
    #[test]
    fn a_fifo_root_package_json_is_absent_without_blocking() {
        let root = temp_dir("fifo-root-pkg");
        let fifo = root.join("package.json");
        crate::test_fifo::make_fifo(&fifo);
        let project = root.to_string_lossy().into_owned();
        let ws = crate::test_fifo::returns_without_blocking(
            "load_workspace_packages (root package.json)",
            &fifo,
            move || load_workspace_packages(&project),
        );
        assert!(ws.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same for `pnpm-workspace.yaml`.
    #[cfg(unix)]
    #[test]
    fn a_fifo_pnpm_workspace_yaml_is_absent_without_blocking() {
        let root = temp_dir("fifo-pnpm");
        let fifo = root.join("pnpm-workspace.yaml");
        crate::test_fifo::make_fifo(&fifo);
        write_pkg(&root.join("apps/web"), "web");
        let project = root.to_string_lossy().into_owned();
        let ws = crate::test_fifo::returns_without_blocking(
            "load_workspace_packages (pnpm-workspace.yaml)",
            &fifo,
            move || load_workspace_packages(&project),
        );
        assert!(ws.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    /// The same for a member's `package.json`: that member has no name, and
    /// the others are still found.
    #[cfg(unix)]
    #[test]
    fn a_fifo_member_package_json_is_absent_without_blocking() {
        let root = temp_dir("fifo-member");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["packages/*"] }"#,
        )
        .unwrap();
        write_pkg(&root.join("packages/core"), "@app/core");
        std::fs::create_dir_all(root.join("packages/ui")).unwrap();
        let fifo = root.join("packages/ui/package.json");
        crate::test_fifo::make_fifo(&fifo);
        let project = root.to_string_lossy().into_owned();
        let ws = crate::test_fifo::returns_without_blocking(
            "load_workspace_packages (member package.json)",
            &fifo,
            move || load_workspace_packages(&project),
        )
        .expect("the readable member still forms a workspace");
        assert_eq!(
            ws.by_name.into_iter().collect::<Vec<_>>(),
            [("@app/core".to_string(), "packages/core".to_string())]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn load_workspace_packages_first_declaration_wins() {
        let root = temp_dir("dup");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["packages/*"] }"#,
        )
        .unwrap();
        write_pkg(&root.join("packages/aaa"), "dup");
        write_pkg(&root.join("packages/bbb"), "dup");
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("ws");
        // BTreeMap iteration + `or_insert` = first key alphabetically wins.
        assert_eq!(ws.by_name.get("dup"), Some(&"packages/aaa".to_string()));
        std::fs::remove_dir_all(&root).ok();
    }

    fn sample_ws() -> WorkspacePackages {
        let mut by_name = BTreeMap::new();
        by_name.insert("@app/ui".to_string(), "packages/ui".to_string());
        by_name.insert("@app/ui-core".to_string(), "packages/ui-core".to_string());
        WorkspacePackages {
            by_name,
            entry_by_name: BTreeMap::new(),
            refused_by_name: BTreeMap::new(),
        }
    }

    #[test]
    fn resolve_workspace_import_exact_name() {
        assert_eq!(
            resolve_workspace_import("@app/ui", &sample_ws()),
            Some("packages/ui".to_string())
        );
    }

    #[test]
    fn resolve_workspace_import_subpath() {
        assert_eq!(
            resolve_workspace_import("@app/ui/widgets", &sample_ws()),
            Some("packages/ui/widgets".to_string())
        );
    }

    #[test]
    fn resolve_workspace_import_longest_match_wins() {
        assert_eq!(
            resolve_workspace_import("@app/ui-core/x", &sample_ws()),
            Some("packages/ui-core/x".to_string())
        );
    }

    #[test]
    fn resolve_workspace_import_no_match() {
        assert!(resolve_workspace_import("react", &sample_ws()).is_none());
        // Prefix but not a full segment boundary.
        assert!(resolve_workspace_import("@app/uixyz", &sample_ws()).is_none());
    }

    #[test]
    fn workspace_packages_derive_debug_clone_eq() {
        let ws = sample_ws();
        assert_eq!(ws.clone(), ws);
        assert!(format!("{ws:?}").contains("WorkspacePackages"));
    }

    /// The member map's digest (upstream `workspaceFingerprint`) is that of
    /// each member's name and folder, then each entry an ohpm manifest
    /// names, in name order, as JSON; a member that moves changes it.
    #[test]
    fn the_member_map_digest_is_each_name_and_folder_then_each_entry_in_name_order() {
        let mut ws = sample_ws();
        ws.entry_by_name
            .insert("@app/ui".to_string(), "packages/ui/Index.ets".to_string());
        assert_eq!(
            ws.fingerprint(),
            codegraph_core::node_id::hash_content(
                r#"[{"@app/ui":"packages/ui","@app/ui-core":"packages/ui-core"},{"@app/ui":"packages/ui/Index.ets"}]"#
            )
        );
        let mut moved = ws.clone();
        moved
            .by_name
            .insert("@app/ui".to_string(), "libs/ui".to_string());
        assert_ne!(moved.fingerprint(), ws.fingerprint());
    }

    fn write(root: &Path, relative: &str, contents: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// The two modules of upstream's ohpm test (`arkts-resolution.test.ts`
    /// 113-153): `core/data` names its entry, `feature/goods` depends on it
    /// by a `file:` path; both manifests are JSON5 with a comment and
    /// trailing commas.
    fn ohpm_project(tag: &str) -> PathBuf {
        let root = temp_dir(tag);
        write(
            &root,
            "core/data/oh-package.json5",
            "{\n  // ohpm module manifest\n  \"name\": \"data\",\n  \"main\": \"Index.ets\",\n}\n",
        );
        write(
            &root,
            "feature/goods/oh-package.json5",
            "{\n  \"name\": \"goods\",\n  \"dependencies\": {\n    \"data\": \"file:../../core/data\", // local module\n    \"@ohos/axios\": \"^2.0.0\",\n  },\n}\n",
        );
        root
    }

    /// W7-24a1, upstream `b635dd46` `workspace-packages.ts:67-78,106-198`: a
    /// `file:` dependency of an ohpm manifest is a workspace member, named
    /// by the dependency, and a bare import of it resolves to the entry its
    /// own manifest's `main` names. A registry dependency stays external.
    #[test]
    fn w724a1_ohpm_file_dependencies_are_members_with_their_main_entry() {
        let root = ohpm_project("ohpm-members");
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("ohpm members");
        assert_eq!(ws.by_name.get("data"), Some(&"core/data".to_string()));
        assert_eq!(ws.by_name.get("@ohos/axios"), None);
        assert_eq!(
            resolve_workspace_import("data", &ws),
            Some("core/data/Index.ets".to_string())
        );
        // A subpath is under the member's directory, not under its entry.
        assert_eq!(
            resolve_workspace_import("data/src/x", &ws),
            Some("core/data/src/x".to_string())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Upstream's precision rule: a name two manifests point at different
    /// directories is dropped, not guessed; a target or an entry outside the
    /// project is no member and no entry.
    #[test]
    fn w724a1_ohpm_ambiguous_or_escaping_dependencies_are_dropped() {
        let root = temp_dir("ohpm-drop");
        write(
            &root,
            "app1/oh-package.json5",
            "{ \"dependencies\": { \"common\": \"file:../libs/common1\", \"kept\": \"file:../libs/kept\" } }",
        );
        write(
            &root,
            "app2/oh-package.json5",
            "{ \"dependencies\": { \"common\": \"file:../libs/common2\", \"kept\": \"file:../libs/kept\", \"out\": \"file:../../elsewhere\" } }",
        );
        write(
            &root,
            "libs/kept/oh-package.json5",
            "{ \"name\": \"kept\", \"main\": \"../../../escape/Index.ets\" }",
        );
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("one member");
        assert_eq!(ws.by_name.get("common"), None, "{ws:?}");
        assert_eq!(ws.by_name.get("out"), None, "{ws:?}");
        assert_eq!(ws.by_name.get("kept"), Some(&"libs/kept".to_string()));
        // `main` escapes the project: the bare import names the directory.
        assert_eq!(
            resolve_workspace_import("kept", &ws),
            Some("libs/kept".to_string())
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The walk prunes dot, build and dependency directories and stops six
    /// levels down (upstream `OHPM_SKIP_DIRS`, `OHPM_WALK_MAX_DEPTH`).
    #[test]
    fn w724a1_ohpm_walk_prunes_build_and_dependency_dirs_and_stops_at_depth_six() {
        let root = temp_dir("ohpm-prune");
        let manifest =
            |name: &str| format!("{{ \"dependencies\": {{ \"{name}\": \"file:./m\" }} }}");
        for skipped in [
            "node_modules",
            "oh_modules",
            ".hvigor",
            ".preview",
            "build",
            "dist",
            "out",
            ".git",
        ] {
            write(
                &root,
                &format!("{skipped}/oh-package.json5"),
                &manifest(skipped),
            );
        }
        write(&root, "a/b/c/d/e/f/oh-package.json5", &manifest("depth6"));
        write(&root, "a/b/c/d/e/f/g/oh-package.json5", &manifest("depth7"));
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("the depth-6 member");
        assert_eq!(ws.by_name.keys().collect::<Vec<_>>(), ["depth6"], "{ws:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    /// KEEP-RUST: the walk is breadth-first in name order, so the directory
    /// budget cuts the same place on every file system (upstream walks in
    /// `readdir` order).
    #[test]
    fn w724a1_ohpm_walk_is_in_name_order_under_the_budget() {
        let root = temp_dir("ohpm-order");
        write(
            &root,
            "a0000/oh-package.json5",
            "{ \"dependencies\": { \"first\": \"file:../t1\" } }",
        );
        for index in 1..8000 {
            std::fs::create_dir_all(root.join(format!("a{index:04}"))).unwrap();
        }
        write(
            &root,
            "zz/oh-package.json5",
            "{ \"dependencies\": { \"last\": \"file:../t2\" } }",
        );
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("the first member");
        assert_eq!(ws.by_name.get("first"), Some(&"t1".to_string()));
        assert_eq!(
            ws.by_name.get("last"),
            None,
            "past the 8000-directory budget"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// The walk never follows a link out of the project, whether to a
    /// directory or to a manifest file, reads no manifest over the default
    /// file-size limit, and takes no entry from a member's linked manifest.
    #[cfg(unix)]
    #[test]
    fn w724a1_ohpm_walk_reads_no_link_and_no_oversize_manifest() {
        let root = temp_dir("ohpm-links");
        let outside = temp_dir("ohpm-links-outside");
        write(
            &outside,
            "oh-package.json5",
            "{ \"dependencies\": { \"linked\": \"file:./sub\" } }",
        );
        std::os::unix::fs::symlink(&outside, root.join("linkdir")).unwrap();
        std::fs::create_dir_all(root.join("m")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("oh-package.json5"),
            root.join("m/oh-package.json5"),
        )
        .unwrap();
        let padding = " ".repeat(codegraph_core::config::DEFAULT_MAX_FILE_SIZE as usize);
        write(
            &root,
            "big/oh-package.json5",
            &format!("{{ \"dependencies\": {{ \"big\": \"file:./x\" }} }}{padding}"),
        );
        write(
            &root,
            "real/oh-package.json5",
            "{ \"dependencies\": { \"real\": \"file:./x\" } }",
        );
        write(
            &outside,
            "member/oh-package.json5",
            "{ \"main\": \"Index.ets\" }",
        );
        std::fs::create_dir_all(root.join("real/x")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("member/oh-package.json5"),
            root.join("real/x/oh-package.json5"),
        )
        .unwrap();
        let ws = load_workspace_packages(root.to_str().unwrap()).expect("the real member");
        assert_eq!(ws.by_name.keys().collect::<Vec<_>>(), ["real"], "{ws:?}");
        assert!(ws.entry_by_name.is_empty(), "{ws:?}");
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    /// Every manifest the walk reads is a workspace input, so a sync whose
    /// manifests moved re-resolves the JavaScript family.
    #[test]
    fn w724a1_workspace_inputs_record_each_ohpm_manifest() {
        let root = ohpm_project("ohpm-inputs");
        let inputs = workspace_inputs(&root.to_string_lossy());
        for manifest in [
            "core/data/oh-package.json5",
            "feature/goods/oh-package.json5",
        ] {
            assert!(
                inputs.contains(&WorkspaceInput::File(root.join(manifest))),
                "{manifest} missing from {inputs:?}"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    /// On Linux and macOS a backslash is an ordinary byte of a name. The
    /// member listing and the ohpm walk skip a directory whose name the index
    /// cannot store, as the scan does, rather than read it as a path.
    #[cfg(unix)]
    #[test]
    fn walks_skip_names_the_index_cannot_store() {
        let root = temp_dir("unstorable");
        std::fs::create_dir_all(root.join("packages/ui")).unwrap();
        std::fs::create_dir_all(root.join("packages/a\\b")).unwrap();
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            let lossy = std::ffi::OsStr::from_bytes(b"bad\xff");
            std::fs::create_dir_all(root.join("packages").join(lossy)).unwrap();
        }
        write(
            &root,
            "app/oh-package.json5",
            "{ \"dependencies\": { \"kept\": \"file:./kept\" } }",
        );
        write(
            &root,
            "x\\..\\app/oh-package.json5",
            "{ \"dependencies\": { \"aliased\": \"file:./lib\" } }",
        );
        let listing = member_listing(&root.join("packages"));
        let ws = load_workspace_packages(root.to_str().unwrap());
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(listing, ["ui"]);
        let ws = ws.expect("one member");
        assert_eq!(ws.by_name.get("kept"), Some(&"app/kept".to_string()));
        assert_eq!(ws.by_name.get("aliased"), None, "{ws:?}");
    }

    /// The layout of upstream's `workspace-outside-project.test.ts` (#3351,
    /// at `461a5d87`): the project is the `app/` folder of a temporary
    /// folder, and `sibling/` beside it, outside the project, holds a
    /// package named like the one the app imports. `workspaces` is the root
    /// manifest's field, when given; `extra` files are written last. Returns
    /// the project root and the folder holding both.
    fn outside_layout(
        tag: &str,
        workspaces: Option<Value>,
        extra: &[(&str, &str)],
    ) -> (PathBuf, PathBuf) {
        let root = temp_dir(tag);
        let mut manifest = serde_json::json!({
            "name": "app",
            "dependencies": { "left-pad2": "^1.0.0" },
        });
        if let Some(workspaces) = workspaces {
            manifest["workspaces"] = workspaces;
        }
        write(&root, "app/package.json", &manifest.to_string());
        write(
            &root,
            "app/src/util.ts",
            "export function pad(s: string) { return s; }\n",
        );
        write(
            &root,
            "app/src/main.ts",
            "import { pad } from 'left-pad2';\nexport function run() { return pad('x'); }\n",
        );
        write(
            &root,
            "sibling/package.json",
            r#"{"name":"left-pad2","main":"index.ts"}"#,
        );
        write(
            &root,
            "sibling/index.ts",
            "export function pad(s: string) { return s; }\n",
        );
        for (relative, text) in extra {
            write(&root, relative, text);
        }
        (root.join("app"), root)
    }

    /// The member map of `project`, as `name -> dir` lines in name order
    /// (upstream's `members` helper).
    fn members_of(project: &Path) -> Vec<String> {
        load_workspace_packages(&project.to_string_lossy())
            .map(|ws| {
                ws.by_name
                    .into_iter()
                    .map(|(name, dir)| format!("{name} -> {dir}"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// `path` with `.` dropped and each `..` taking the component before it,
    /// lexically.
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

    /// What [`workspace_inputs`] reports for `project` that is not
    /// lexically inside it.
    fn inputs_outside(project: &Path) -> Vec<WorkspaceInput> {
        let inside = lexical(project);
        workspace_inputs(&project.to_string_lossy())
            .into_iter()
            .filter(|input| {
                let (WorkspaceInput::File(path) | WorkspaceInput::MemberListing(path)) = input;
                !lexical(path).starts_with(&inside)
            })
            .collect()
    }

    /// One shape of [`outside_layout`]: its tag, the root manifest's
    /// `workspaces` field and the extra files.
    type OutsideShape = (
        &'static str,
        Option<Value>,
        &'static [(&'static str, &'static str)],
    );

    /// #3351 (`workspace-outside-project.test.ts`): an entry that leaves the
    /// project names no member: `../sibling`, a glob over the parent folder,
    /// a path that climbs back out through a folder that exists, Yarn's
    /// object form, `pnpm-workspace.yaml` and an absolute path. The loader
    /// reads nothing outside the project for one: neither the sibling's
    /// `package.json` nor a listing of the parent folder.
    #[test]
    fn pr3351_an_entry_that_leaves_the_project_names_no_member() {
        let shapes: [OutsideShape; 5] = [
            ("dotdot", Some(serde_json::json!(["../sibling"])), &[]),
            ("parent-glob", Some(serde_json::json!(["../*"])), &[]),
            (
                "climb-out",
                Some(serde_json::json!(["packages/../../sibling"])),
                &[("app/packages/README.md", "members\n")],
            ),
            (
                "yarn-object",
                Some(serde_json::json!({ "packages": ["../sibling"] })),
                &[],
            ),
            (
                "pnpm-yaml",
                None,
                &[("app/pnpm-workspace.yaml", "packages:\n  - '../sibling'\n")],
            ),
        ];
        let mut wrong = Vec::new();
        for (tag, workspaces, extra) in shapes {
            let (project, root) = outside_layout(tag, workspaces, extra);
            let members = members_of(&project);
            let outside = inputs_outside(&project);
            std::fs::remove_dir_all(&root).ok();
            if !members.is_empty() {
                wrong.push(format!("{tag}: members {members:?}"));
            }
            if !outside.is_empty() {
                wrong.push(format!("{tag}: read outside the project {outside:?}"));
            }
        }
        // The sibling by its absolute path (on Windows, a drive path).
        let (project, root) = outside_layout("absolute", None, &[]);
        let sibling = root.join("sibling");
        write(
            &root,
            "app/package.json",
            &serde_json::json!({ "name": "app", "workspaces": [sibling.to_string_lossy()] })
                .to_string(),
        );
        let members = members_of(&project);
        let outside = inputs_outside(&project);
        std::fs::remove_dir_all(&root).ok();
        if !members.is_empty() {
            wrong.push(format!("absolute: members {members:?}"));
        }
        if !outside.is_empty() {
            wrong.push(format!("absolute: read outside the project {outside:?}"));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Plan 3.42: an entry written with a drive (`C:/x`, `C:x`, `c:\x`) or
    /// as a UNC share (`//server/share`, `\\server\share`) names no member
    /// and is not read, on any host. On Windows each leaves the project; on
    /// Linux and macOS a drive-shaped first segment is an ordinary folder
    /// name, and the loader refuses it as the lexical rule the other project
    /// readers apply does (`pathutil::lexical_relative`). The folders exist
    /// there, so a loader that still followed an entry would name them.
    #[test]
    fn pr3351_a_drive_or_share_entry_names_no_member() {
        let entries = [
            "C:/outside",
            "C:outside",
            "c:\\outside",
            "//server/share",
            "\\\\server\\share",
        ];
        let (project, root) = outside_layout("drive", Some(serde_json::json!(entries)), &[]);
        if cfg!(unix) {
            for dir in ["C:/outside", "C:outside", "c:/outside"] {
                write_pkg(&project.join(dir), "left-pad2");
            }
        }
        let members = members_of(&project);
        let read: Vec<WorkspaceInput> = workspace_inputs(&project.to_string_lossy())
            .into_iter()
            .filter(|input| {
                let (WorkspaceInput::File(path) | WorkspaceInput::MemberListing(path)) = input;
                let text = path.to_string_lossy().replace('\\', "/");
                text.contains("outside") || text.contains("server")
            })
            .collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(members, Vec::<String>::new());
        assert_eq!(read, []);
    }

    /// #3351: a member inside the project stays one beside an entry that
    /// leaves it, written with or without `./`, as a glob or exactly, with
    /// `\` or a trailing `/`, and its folder is named the same way each time.
    #[test]
    fn pr3351_members_inside_the_project_are_kept_written_with_or_without_dot_slash() {
        let shapes = [
            serde_json::json!(["./packages/*", "../sibling"]),
            serde_json::json!(["./packages/*"]),
            serde_json::json!(["packages/*"]),
            serde_json::json!(["./packages/left-pad2"]),
            serde_json::json!(["packages\\left-pad2\\"]),
            serde_json::json!(["./packages/./left-pad2/"]),
        ];
        let mut wrong = Vec::new();
        for (index, workspaces) in shapes.into_iter().enumerate() {
            let shown = workspaces.to_string();
            let (project, root) = outside_layout(
                &format!("inside-{index}"),
                Some(workspaces),
                &[
                    (
                        "app/packages/left-pad2/package.json",
                        r#"{"name":"left-pad2","main":"index.ts"}"#,
                    ),
                    (
                        "app/packages/left-pad2/index.ts",
                        "export function pad(s: string) { return s; }\n",
                    ),
                    ("sibling/package.json", r#"{"name":"outside-pkg"}"#),
                ],
            );
            let members = members_of(&project);
            std::fs::remove_dir_all(&root).ok();
            if members != ["left-pad2 -> packages/left-pad2"] {
                wrong.push(format!("{shown}: {members:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Plan 3.42: a folder at the project root whose name starts like a
    /// drive (`C:web`, an ordinary name on Linux and macOS) is no member a
    /// glob finds either, and the walk lists nothing below it: the loader
    /// joins every folder it reads to the root under the lexical rule, which
    /// refuses that shape on every host. A folder below another may hold a
    /// `:` (`apps/C:web`).
    #[cfg(unix)]
    #[test]
    fn a_root_folder_named_like_a_drive_is_no_member_a_glob_finds() {
        let root = temp_dir("drive-named-glob");
        std::fs::write(
            root.join("package.json"),
            r#"{ "workspaces": ["*", "*/*"] }"#,
        )
        .unwrap();
        write_pkg(&root.join("C:web"), "@acme/web");
        write_pkg(&root.join("C:web/inner"), "@acme/inner");
        write_pkg(&root.join("apps/C:web"), "@acme/apps-web");
        write_pkg(&root.join("kit"), "@acme/kit");
        let members = members_of(&root);
        let listed: Vec<WorkspaceInput> = workspace_inputs(&root.to_string_lossy())
            .into_iter()
            .filter(|input| {
                let (WorkspaceInput::File(path) | WorkspaceInput::MemberListing(path)) = input;
                path.strip_prefix(&root)
                    .is_ok_and(|relative| relative.starts_with("C:web"))
            })
            .collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            ["@acme/apps-web -> apps/C:web", "@acme/kit -> kit"]
        );
        assert_eq!(listed, []);
    }

    /// A temporary project holding `files`, for upstream's
    /// `workspace-nested-globs.test.ts` (#2638, at `461a5d87`).
    fn glob_workspace(tag: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = temp_dir(tag);
        for (relative, text) in files {
            write(&root, relative, text);
        }
        root
    }

    fn named(name: &str) -> String {
        serde_json::json!({ "name": name }).to_string()
    }

    /// `pnpm-workspace.yaml` listing `globs`, quoted.
    fn pnpm(globs: &[&str]) -> String {
        let mut yaml = String::from("packages:\n");
        for glob in globs {
            yaml.push_str(&format!("  - '{glob}'\n"));
        }
        yaml
    }

    /// #2638: pnpm's `packages/**/*` reaches members at any depth below
    /// `packages/`; a folder holding a member but no manifest is none.
    #[test]
    fn pr2638_globs_reach_pnpms_nested_members_through_a_globstar() {
        let root = glob_workspace(
            "nested-pnpm",
            &[
                ("package.json", &named("root")),
                ("pnpm-workspace.yaml", &pnpm(&["apps/*", "packages/**/*"])),
                ("apps/web/package.json", &named("@acme/web")),
                ("packages/cli/package.json", &named("@acme/cli")),
                (
                    "packages/internal/utils/package.json",
                    &named("@acme/utils"),
                ),
                ("packages/internal/ui/package.json", &named("@acme/ui")),
                ("packages/internal/AGENTS.md", "# not a package\n"),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            [
                "@acme/cli -> packages/cli",
                "@acme/ui -> packages/internal/ui",
                "@acme/utils -> packages/internal/utils",
                "@acme/web -> apps/web",
            ]
        );
    }

    /// #2638: npm's `libs/**/*` reaches nested members too, and `**` alone
    /// counts the folder itself (`tools/**` is `tools` and what is below).
    #[test]
    fn pr2638_globs_reach_npms_nested_members_and_a_globstar_counts_its_folder() {
        let root = glob_workspace(
            "nested-npm",
            &[
                (
                    "package.json",
                    r#"{ "name": "root", "workspaces": ["libs/**/*", "tools/**"] }"#,
                ),
                ("libs/common/package.json", &named("@bw/common")),
                (
                    "libs/tools/generator/core/package.json",
                    &named("@bw/generator-core"),
                ),
                ("tools/package.json", &named("@bw/tools")),
                ("tools/lint/package.json", &named("@bw/lint")),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            [
                "@bw/common -> libs/common",
                "@bw/generator-core -> libs/tools/generator/core",
                "@bw/lint -> tools/lint",
                "@bw/tools -> tools",
            ]
        );
    }

    /// #2638: a glob matches part of a folder name (`plugin-*`), a choice of
    /// names (`{apps,sites}`) and folders below the wildcard (`*/web`); `?`
    /// is one character (plan 3.42).
    #[test]
    fn pr2638_globs_match_part_of_a_name_a_choice_of_names_and_folders_below_the_wildcard() {
        let root = glob_workspace(
            "partial-names",
            &[
                (
                    "package.json",
                    r#"{ "name": "root", "workspaces": ["packages/plugin-*", "{apps,sites}/*/web", "libs/v?"] }"#,
                ),
                ("packages/plugin-a/package.json", &named("plugin-a")),
                ("packages/core/package.json", &named("core")),
                ("apps/shop/web/package.json", &named("shop-web")),
                ("apps/shop/package.json", &named("shop")),
                ("sites/blog/web/package.json", &named("blog-web")),
                ("libs/v1/package.json", &named("v1")),
                ("libs/v10/package.json", &named("v10")),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            [
                "blog-web -> sites/blog/web",
                "plugin-a -> packages/plugin-a",
                "shop-web -> apps/shop/web",
                "v1 -> libs/v1",
            ]
        );
    }

    /// #2638: what a negated glob matches is no member, wherever the glob is
    /// listed; folo writes them quoted both ways and bare.
    #[test]
    fn pr2638_a_negated_glob_leaves_out_what_it_matches_wherever_it_is_listed() {
        let root = glob_workspace(
            "negated",
            &[
                ("package.json", &named("root")),
                (
                    "pnpm-workspace.yaml",
                    "packages:\n  - '!packages/legacy'\n  - packages/*\n  - \"apps/**\"\n  - \"!**/example\"\n  - '!examples/with-*'\n  - examples/*\n",
                ),
                ("packages/core/package.json", &named("core")),
                ("packages/legacy/package.json", &named("legacy")),
                ("apps/mobile/package.json", &named("mobile")),
                (
                    "apps/mobile/native/example/package.json",
                    &named("mobile-example"),
                ),
                ("examples/basic/package.json", &named("example-basic")),
                ("examples/with-nx/package.json", &named("example-nx")),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            [
                "core -> packages/core",
                "example-basic -> examples/basic",
                "mobile -> apps/mobile",
            ]
        );
    }

    /// #2638: a glob takes no installed package, hidden folder or a `**`
    /// walk's test fixture for a member, unless it names the folder: a
    /// wildcard skips dot folders, `node_modules` and `bower_components`, a
    /// `**` also `test` and `tests`, and a folder written literally is
    /// entered whatever its name (`e2e/tests/*`, `apps/*/.web`).
    #[test]
    fn pr2638_globs_skip_installed_hidden_and_test_folders_unless_they_name_them() {
        let root = glob_workspace(
            "skipped",
            &[
                (
                    "package.json",
                    r#"{ "name": "root", "workspaces": ["packages/**", "e2e/tests/*", "apps/*/.web"] }"#,
                ),
                ("packages/core/package.json", &named("core")),
                (
                    "packages/core/test/fixtures/react/package.json",
                    &named("react"),
                ),
                (
                    "packages/core/node_modules/lodash/package.json",
                    &named("lodash"),
                ),
                (
                    "packages/core/bower_components/jquery/package.json",
                    &named("jquery"),
                ),
                ("packages/.cache/stale/package.json", &named("stale")),
                ("e2e/tests/smoke/package.json", &named("smoke")),
                ("apps/shop/.web/package.json", &named("shop-web")),
                ("apps/.hidden/.web/package.json", &named("hidden-web")),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            members,
            [
                "core -> packages/core",
                "shop-web -> apps/shop/.web",
                "smoke -> e2e/tests/smoke",
            ]
        );
    }

    /// #2638: the member nearest the root keeps a name a deeper copy also
    /// declares (`packages/a-build/core` sorts first, but `packages/core` is
    /// a level up).
    #[test]
    fn pr2638_the_member_nearest_the_root_keeps_a_name_a_deeper_copy_declares() {
        let root = glob_workspace(
            "nearest",
            &[
                ("package.json", &named("root")),
                ("pnpm-workspace.yaml", &pnpm(&["packages/**"])),
                ("packages/a-build/core/package.json", &named("@acme/core")),
                ("packages/core/package.json", &named("@acme/core")),
            ],
        );
        let members = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(members, ["@acme/core -> packages/core"]);
    }

    /// Plan 3.42: of two members that declare one name, the one nearer the
    /// root wins, and of two at one depth, the first in name order, whichever
    /// of the folders is made first. Making them in the other order need not
    /// change the order a file system lists them in (ext4 orders a listing by
    /// a hash of each name), so
    /// `same_name_members_go_the_same_way_whatever_order_a_listing_gives`
    /// feeds the listings in both orders, with no file system.
    #[test]
    fn same_name_members_go_to_the_nearer_then_the_first_by_name_whichever_folder_is_made_first() {
        let members = [
            ("packages/a-build/group/core", "@acme/core"),
            ("packages/group/core", "@acme/core"),
            ("packages/x/zeta", "dup"),
            ("packages/x/alpha", "dup"),
        ];
        for reversed in [false, true] {
            let root = temp_dir(&format!("same-name-{reversed}"));
            write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**"]));
            let mut made = members.to_vec();
            if reversed {
                made.reverse();
            }
            for (dir, name) in made {
                write_pkg(&root.join(dir), name);
            }
            let got = members_of(&root);
            std::fs::remove_dir_all(&root).ok();
            assert_eq!(
                got,
                [
                    "@acme/core -> packages/group/core",
                    "dup -> packages/x/alpha"
                ],
                "folders made in {} order",
                if reversed { "reverse" } else { "forward" }
            );
        }
    }

    /// Plan 3.42: the choice between members that declare one name, with no
    /// file system: each folder's names fed in name order and reversed, as a
    /// file system may list them, give the same members, the one nearer the
    /// root, then the first by name.
    #[test]
    fn same_name_members_go_the_same_way_whatever_order_a_listing_gives() {
        let listings: BTreeMap<&str, Vec<&str>> = BTreeMap::from([
            ("packages", vec!["a-build", "group", "x"]),
            ("packages/a-build", vec!["group"]),
            ("packages/a-build/group", vec!["core"]),
            ("packages/group", vec!["core"]),
            ("packages/x", vec!["alpha", "zeta"]),
        ]);
        let declared: BTreeMap<&str, &str> = BTreeMap::from([
            ("packages/a-build/group/core", "@acme/core"),
            ("packages/group/core", "@acme/core"),
            ("packages/x/alpha", "dup"),
            ("packages/x/zeta", "dup"),
        ]);
        let patterns = ["packages/**".to_string()];
        for reversed in [false, true] {
            let mut walk = GlobWalk::new(|relative: &str| {
                let mut names: Vec<String> = listings
                    .get(relative)
                    .into_iter()
                    .flatten()
                    .map(|name| name.to_string())
                    .collect();
                if reversed {
                    names.reverse();
                }
                names
            });
            let members = members_of_globs(&mut walk, &patterns, |dir, _| {
                declared.get(dir).map(|name| name.to_string())
            });
            assert_eq!(
                members
                    .into_iter()
                    .map(|(name, dir)| format!("{name} -> {dir}"))
                    .collect::<Vec<_>>(),
                [
                    "@acme/core -> packages/group/core",
                    "dup -> packages/x/alpha"
                ],
                "listings {}",
                if reversed {
                    "reversed"
                } else {
                    "in name order"
                }
            );
        }
    }

    /// Plan 3.42: a glob's walk reads each folder's names in name order and
    /// goes level by level, so its members come out nearest first, then by
    /// name, whatever order the file system lists them in.
    #[test]
    fn a_globs_members_come_out_nearest_first_then_in_name_order() {
        let root = temp_dir("walk-order");
        let mut names: Vec<String> = (0..40)
            .map(|index| format!("m{:02}", (index * 17) % 40))
            .collect();
        for name in &names {
            std::fs::create_dir_all(root.join("packages").join(name)).unwrap();
        }
        std::fs::create_dir_all(root.join("packages/m07/deep")).unwrap();
        std::fs::create_dir_all(root.join("packages/m01/deep")).unwrap();
        let out = expand_workspace_glob(&root.to_string_lossy(), "packages/**/*");
        std::fs::remove_dir_all(&root).ok();
        names.sort();
        let mut expected: Vec<String> = names
            .iter()
            .map(|name| format!("packages/{name}"))
            .collect();
        expected.push("packages/m01/deep".to_string());
        expected.push("packages/m07/deep".to_string());
        assert_eq!(out, expected);
    }

    /// Plan 3.42 and upstream `GLOB_DIR_BUDGET`: one glob's walk lists at
    /// most 10,000 folders. `packages/**` lists `packages`, then each folder
    /// in it in name order: with 9,998 folders before `zz`, `zz` is the
    /// 10,000th folder listed, so its member `zz/deep` is found; with one
    /// more, it would be the 10,001st, and is not listed.
    #[test]
    fn a_globs_walk_lists_at_most_ten_thousand_folders() {
        let root = temp_dir("glob-budget");
        write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**"]));
        for index in 0..9_998 {
            std::fs::create_dir_all(root.join(format!("packages/f{index:05}"))).unwrap();
        }
        write_pkg(&root.join("packages/zz/deep"), "deep");
        let within = load_workspace_packages(&root.to_string_lossy())
            .is_some_and(|ws| ws.by_name.contains_key("deep"));
        std::fs::create_dir_all(root.join("packages/f09998")).unwrap();
        let past = load_workspace_packages(&root.to_string_lossy())
            .is_some_and(|ws| ws.by_name.contains_key("deep"));
        std::fs::remove_dir_all(&root).ok();
        assert!(within, "the 10,000th folder listed holds a member");
        assert!(!past, "the 10,001st folder is not listed");
    }

    /// Upstream `GLOBSTAR_MAX_DEPTH`: a glob's walk lists folders at most
    /// eight levels below its literal prefix, so a member nine levels below
    /// `packages/` is found and one ten levels below is not.
    #[test]
    fn a_globs_walk_stops_eight_levels_below_its_prefix() {
        let root = temp_dir("glob-depth");
        write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**"]));
        write_pkg(&root.join("packages/1/2/3/4/5/6/7/8/nine"), "nine");
        write_pkg(&root.join("packages/a/b/c/d/e/f/g/h/i/ten"), "ten");
        let ws = load_workspace_packages(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = ws.expect("the members");
        assert!(ws.by_name.contains_key("nine"), "{ws:?}");
        assert!(!ws.by_name.contains_key("ten"), "{ws:?}");
    }

    /// Plan 3.42: `workspace_inputs` records each folder a glob's walk
    /// lists, the levels below its literal prefix included, so a member
    /// folder coming in at any depth moves a listing a sync compares.
    #[test]
    fn workspace_inputs_record_each_folder_a_globs_walk_lists() {
        let root = temp_dir("walk-inputs");
        write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**/*"]));
        write_pkg(&root.join("packages/internal/utils"), "@acme/utils");
        let listed: Vec<PathBuf> = workspace_inputs(&root.to_string_lossy())
            .into_iter()
            .filter_map(|input| match input {
                WorkspaceInput::MemberListing(dir) => Some(dir),
                WorkspaceInput::File(_) => None,
            })
            .collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            listed,
            [
                root.join("packages"),
                root.join("packages/internal"),
                root.join("packages/internal/utils"),
            ]
        );
    }

    /// The folders of a pnpm monorepo of 30 packages, without the sources,
    /// which no walk reads: `pnpm-workspace.yaml` names `packages/**`, and
    /// each package holds `src/` with four folders of five folders each
    /// (782 folders with the root).
    fn big_workspace(tag: &str) -> PathBuf {
        let root = temp_dir(tag);
        write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**"]));
        for package in 0..30 {
            write(
                &root,
                &format!("packages/p{package}/package.json"),
                &format!("{{\"name\":\"@acme/p{package}\",\"main\":\"src/index.ts\"}}\n"),
            );
            for outer in ["a", "b", "c", "d"] {
                for inner in ["d", "e", "f", "g", "h"] {
                    std::fs::create_dir_all(
                        root.join(format!("packages/p{package}/src/{outer}/{inner}")),
                    )
                    .unwrap();
                }
            }
        }
        root
    }

    /// The members of `root` with the root manifest's `workspaces` set to
    /// `globs` (the manifest names no package, so the root is no member),
    /// with the folders listed and manifests read for them.
    fn counted_members(root: &Path, globs: &[&str]) -> (Vec<String>, usize, usize) {
        write(
            root,
            "package.json",
            &serde_json::json!({ "workspaces": globs }).to_string(),
        );
        counted(|| members_of(root))
    }

    /// An entry written 2,000 times is walked as it is written once: one
    /// load lists the same folders and reads the same member manifests,
    /// however often the root manifest repeats `**` beside the
    /// `packages/**` of `pnpm-workspace.yaml`.
    #[test]
    fn an_entry_written_two_thousand_times_lists_and_reads_as_it_does_once() {
        let root = big_workspace("dup-globs");
        let once = counted_members(&root, &["**"]);
        let many = counted_members(&root, &["**"; 2_000]);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(once.0.len(), 30, "{:?}", once.0);
        assert_eq!(many.0, once.0);
        assert_eq!(
            (many.1, many.2),
            (once.1, once.2),
            "folders listed and manifests read, 2,000 entries against one"
        );
    }

    /// One load lists each folder once, however many globs reach it: `**`
    /// and `**/*` walk every folder, `packages/**` every one below
    /// `packages`, and each of the 782 is listed once.
    #[test]
    fn one_load_lists_each_folder_once_however_many_globs_reach_it() {
        let root = big_workspace("globs-share-listings");
        let (members, listed, _) = counted_members(&root, &["**", "**/*"]);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(members.len(), 30, "{members:?}");
        assert_eq!(listed, 782, "folder listings of one load");
    }

    /// The globs of one load share one budget of 10,000 folders, which
    /// stops the walk where it stops a single glob: `a/**` takes the first
    /// 5,001, `b/**` the next 4,999, so `b`'s last folder, `zz`, is never
    /// listed and the member below it is not found, while the one below its
    /// first is. Each load finds the same members.
    #[test]
    fn the_globs_of_one_load_share_one_folder_budget() {
        let root = temp_dir("shared-budget");
        write(&root, "pnpm-workspace.yaml", &pnpm(&["a/**", "b/**"]));
        for index in 0..5_000 {
            std::fs::create_dir_all(root.join(format!("a/f{index:05}"))).unwrap();
        }
        write_pkg(&root.join("b/f00000/deep"), "first-deep");
        for index in 1..4_998 {
            std::fs::create_dir_all(root.join(format!("b/f{index:05}"))).unwrap();
        }
        write_pkg(&root.join("b/zz/deep"), "last-deep");
        let first = members_of(&root);
        let again = members_of(&root);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(first, ["first-deep -> b/f00000/deep"]);
        assert_eq!(again, first);
    }

    /// The recorder keeps each input once, as it is read: two globs that
    /// both name `packages/ui` and list `packages` give the inputs each
    /// once.
    #[test]
    fn each_input_is_recorded_once_as_it_is_read() {
        let root = temp_dir("recorded-once");
        write(
            &root,
            "package.json",
            r#"{ "workspaces": ["packages/*", "packages/**"] }"#,
        );
        write_pkg(&root.join("packages/ui"), "@acme/ui");
        RECORDED.with(|count| count.set(0));
        let inputs = workspace_inputs(&root.to_string_lossy());
        let recorded = RECORDED.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        let distinct: HashSet<&WorkspaceInput> = inputs.iter().collect();
        assert_eq!(distinct.len(), inputs.len(), "{inputs:?}");
        assert_eq!(
            recorded,
            inputs.len(),
            "inputs kept, repeats included: {inputs:?}"
        );
    }

    /// The recorder keeps an input once however often the loader reads it:
    /// the ohpm walk reads a module's manifest, and the member a dependency
    /// names has its manifest read again for its `main`.
    #[test]
    fn an_input_the_loader_reads_twice_is_recorded_once() {
        let root = ohpm_project("ohpm-read-twice");
        let inputs = workspace_inputs(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let manifest = WorkspaceInput::File(root.join("core/data/oh-package.json5"));
        assert_eq!(
            inputs.iter().filter(|input| **input == manifest).count(),
            1,
            "{inputs:?}"
        );
    }

    /// A load reads each entry once, by the text it is read as: a glob's
    /// normalized text, a negated glob's with `\` as `/`, in the order each
    /// is first written; one that could leave the project is dropped.
    #[test]
    fn a_load_reads_each_entry_once_by_the_text_it_is_read_as() {
        let patterns: Vec<String> = [
            "**",
            "./**",
            "**/",
            "!x\\y",
            "!x/y",
            "../out",
            "packages/*",
            "**",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(
            distinct_entries(&patterns),
            [
                Entry::Glob("**".to_string()),
                Entry::Negated("x/y".to_string()),
                Entry::Glob("packages/*".to_string()),
            ]
        );
    }

    /// A load says when its globs' walks stop at the folder budget, which
    /// may leave a member unfound; one that lists every folder does not.
    /// `packages/ui` is in the first listing either way.
    #[test]
    fn a_load_says_when_its_walks_stop_at_the_folder_budget() {
        let root = temp_dir("budget-flag");
        write(&root, "pnpm-workspace.yaml", &pnpm(&["packages/**"]));
        write_pkg(&root.join("packages/ui"), "@acme/ui");
        let whole = read_workspace(&root.to_string_lossy());
        for index in 0..GLOB_DIR_BUDGET {
            std::fs::create_dir_all(root.join(format!("packages/f{index:05}"))).unwrap();
        }
        let cut = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        assert!(!whole.truncated, "every folder was listed");
        assert!(cut.truncated, "10,001 folders below `packages`");
        let members = |read: &WorkspaceRead| read.packages.clone().map(|ws| ws.by_name);
        assert_eq!(members(&cut), members(&whole));
    }

    /// A lister over an in-memory tree: each folder's names by project path
    /// (`""` the root), as given or reversed, as a file system may list
    /// them; none for a folder the tree does not hold.
    fn tree_lister(
        tree: &BTreeMap<String, Vec<String>>,
        reversed: bool,
    ) -> impl FnMut(&str) -> Vec<String> + '_ {
        move |relative: &str| {
            let mut names = tree.get(relative).cloned().unwrap_or_default();
            if reversed {
                names.reverse();
            }
            names
        }
    }

    /// A tree whose `a` holds 9,986 folders and the chain `c1/…/c8`, its
    /// last folder eight levels below `a`, holding `level_nine` folders
    /// nine levels below `a`; `b` holds `x`. `a/**` lists `a`, the 9,987
    /// folders in it and the seven below `c1`: 9,995 folders.
    fn level_nine_tree(level_nine: usize) -> BTreeMap<String, Vec<String>> {
        let mut tree = BTreeMap::new();
        tree.insert(String::new(), vec!["a".to_string(), "b".to_string()]);
        let mut in_a: Vec<String> = (0..9_986).map(|index| format!("f{index:05}")).collect();
        in_a.push("c1".to_string());
        tree.insert("a".to_string(), in_a);
        let mut chain = "a/c1".to_string();
        for level in 2..=8 {
            tree.insert(chain.clone(), vec![format!("c{level}")]);
            chain = format!("{chain}/c{level}");
        }
        tree.insert(
            chain,
            (0..level_nine).map(|index| format!("n{index}")).collect(),
        );
        tree.insert("b".to_string(), vec!["x".to_string()]);
        tree
    }

    /// Upstream `GLOBSTAR_MAX_DEPTH` and `GLOB_DIR_BUDGET`: a walk lists
    /// folders at most eight levels below its literal prefix, and only a
    /// folder it lists takes the load's budget. The ten folders nine levels
    /// below `a`, which `a/**` matches but never lists, leave room for `b`,
    /// so `b/*` still finds `b/x`, whatever order the listings give.
    #[test]
    fn folders_a_walk_never_lists_leave_the_budget_to_a_later_glob() {
        let tree = level_nine_tree(10);
        let patterns = ["a/**".to_string(), "b/*".to_string()];
        for reversed in [false, true] {
            let mut walk = GlobWalk::new(tree_lister(&tree, reversed));
            let members = members_of_globs(&mut walk, &patterns, |dir, _| {
                (dir == "b/x").then(|| "@acme/bx".to_string())
            });
            assert_eq!(
                members.get("@acme/bx").map(String::as_str),
                Some("b/x"),
                "listings reversed: {reversed}"
            );
            assert!(!walk.truncated, "listings reversed: {reversed}");
        }
    }

    /// A walk whose last level holds members finds them all, and has
    /// stopped at no budget: it took a share of the budget only for the
    /// 9,995 folders it listed.
    #[test]
    fn a_walk_that_finds_its_last_levels_members_stops_at_no_budget() {
        let tree = level_nine_tree(10);
        let mut walk = GlobWalk::new(tree_lister(&tree, false));
        let members = members_of_globs(&mut walk, &["a/**".to_string()], |dir, _| {
            dir.rsplit('/')
                .next()
                .filter(|name| name.starts_with('n'))
                .map(str::to_string)
        });
        assert_eq!(members.len(), 10, "{members:?}");
        assert_eq!(
            (walk.listed.len(), walk.admitted.len()),
            (9_995, 9_995),
            "folders listed, and folders taken from the budget"
        );
        assert!(!walk.truncated);
    }

    /// Distinct entries that match the same folders probe each folder's
    /// manifest once a load: 200 globs `**/{*,zN}`, each matching every
    /// folder of the tree, beside the `packages/**` of
    /// `pnpm-workspace.yaml`, probe no more manifests than the tree has
    /// folders, and find the members one `**` finds.
    #[test]
    fn distinct_entries_over_the_same_folders_probe_each_manifest_once() {
        let root = big_workspace("distinct-globs");
        let once = counted_members(&root, &["**"]);
        let globs: Vec<String> = (0..200).map(|index| format!("**/{{*,z{index}}}")).collect();
        let entries: Vec<&str> = globs.iter().map(String::as_str).collect();
        let many = counted_members(&root, &entries);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(many.0, once.0);
        assert!(
            many.2 <= 782,
            "{} manifests probed for 200 distinct entries over 782 folders",
            many.2
        );
    }

    /// [`big_workspace`]'s folders in memory, beside `.extra/x`, which no
    /// wildcard enters: only an entry that names `.extra` finds it.
    fn big_tree() -> BTreeMap<String, Vec<String>> {
        let mut tree: BTreeMap<String, Vec<String>> = BTreeMap::new();
        tree.insert(
            String::new(),
            vec!["packages".to_string(), ".extra".to_string()],
        );
        tree.insert(".extra".to_string(), vec!["x".to_string()]);
        tree.insert(
            "packages".to_string(),
            (0..30).map(|package| format!("p{package}")).collect(),
        );
        for package in 0..30 {
            tree.insert(format!("packages/p{package}"), vec!["src".to_string()]);
            let outer = ["a", "b", "c", "d"].map(str::to_string).to_vec();
            tree.insert(format!("packages/p{package}/src"), outer.clone());
            for name in outer {
                tree.insert(
                    format!("packages/p{package}/src/{name}"),
                    ["d", "e", "f", "g", "h"].map(str::to_string).to_vec(),
                );
            }
        }
        tree
    }

    /// The globs of one load match folder names a bounded number of times
    /// together, as they list a bounded number of folders: 2,000 distinct
    /// globs that each match all 782 folders of the tree stop at that
    /// bound. The members the first globs find are kept, the entry after
    /// them (`.extra/*`) is never walked, the load says it stopped, and it
    /// finds the same whatever order the listings give.
    #[test]
    fn distinct_entries_past_the_matching_budget_stop_the_load_the_same_way_every_time() {
        let tree = big_tree();
        let mut patterns: Vec<String> = (0..2_000)
            .map(|index| format!("**/{{*,z{index}}}"))
            .collect();
        patterns.push(".extra/*".to_string());
        let mut loads = Vec::new();
        for reversed in [false, true] {
            let mut walk = GlobWalk::new(tree_lister(&tree, reversed));
            let members = members_of_globs(&mut walk, &patterns, |dir, _| {
                if dir == ".extra/x" {
                    return Some("@acme/extra".to_string());
                }
                dir.strip_prefix("packages/")
                    .filter(|package| !package.contains('/'))
                    .map(|package| format!("@acme/{package}"))
            });
            loads.push((members, walk.truncated));
        }
        let (members, truncated) = &loads[0];
        assert!(
            *truncated,
            "2,000 entries over 782 folders: {} members",
            members.len()
        );
        assert_eq!(members.len(), 30, "{members:?}");
        assert!(!members.contains_key("@acme/extra"), "{members:?}");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// One load's members, whether it said it stopped, and how many
    /// expressions it compiled.
    type CompilingLoad = (BTreeMap<String, String>, bool, usize);

    /// The [`CompilingLoad`] of `patterns` over `tree`, with each folder's
    /// names as given, then reversed.
    fn compiling_loads(
        tree: &BTreeMap<String, Vec<String>>,
        patterns: &[String],
        name_of: impl Fn(&str) -> Option<String>,
    ) -> Vec<CompilingLoad> {
        [false, true]
            .into_iter()
            .map(|reversed| {
                COMPILES.with(|count| count.set(0));
                let mut walk = GlobWalk::new(tree_lister(tree, reversed));
                let members = members_of_globs(&mut walk, patterns, |dir, _| name_of(dir));
                (members, walk.truncated, COMPILES.with(Cell::get))
            })
            .collect()
    }

    /// A root holding the member `a` beside `src` and `.codegraph`, which
    /// declare none.
    fn one_member_root() -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([(
            String::new(),
            [".codegraph", "a", "src"].map(str::to_string).to_vec(),
        )])
    }

    /// The package name of [`one_member_root`]'s member.
    fn acme_a(dir: &str) -> Option<String> {
        (dir == "a").then(|| "@acme/a".to_string())
    }

    /// Compiling a wildcard's expression takes its share of the load's
    /// matching budget, however few names a glob matches: 20,000 distinct
    /// globs `{*,zN}`, each taking three steps over the root's three
    /// folders, compile at most 400 expressions in one load. The load keeps
    /// the member the first glob finds, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn distinct_one_step_globs_compile_at_most_400_expressions_a_load() {
        let patterns: Vec<String> = (0..20_000).map(|index| format!("{{*,z{index}}}")).collect();
        let loads = compiling_loads(&one_member_root(), &patterns, acme_a);
        for (_, _, compiles) in &loads {
            assert!(
                *compiles <= 400,
                "{compiles} expressions compiled for 20,000 one-step globs"
            );
        }
        let (members, truncated, _) = &loads[0];
        assert_eq!(
            members,
            &BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(*truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A negated glob's expression takes its share of the same budget: `*`
    /// beside 20,000 distinct `!{*,zN}/x`, each compiling its expression to
    /// tell whether it leaves `a` out, compile at most 400 expressions in
    /// one load. A folder the budget leaves a negated glob unmatched against
    /// is no member, so the load finds none; it says it stopped, and finds
    /// the same whatever order the listings give.
    #[test]
    fn distinct_negated_globs_compile_at_most_400_expressions_a_load() {
        let mut patterns = vec!["*".to_string()];
        patterns.extend((0..20_000).map(|index| format!("!{{*,z{index}}}/x")));
        let loads = compiling_loads(&one_member_root(), &patterns, acme_a);
        for (_, _, compiles) in &loads {
            assert!(
                *compiles <= 400,
                "{compiles} expressions compiled for 20,000 negated globs"
            );
        }
        let (members, truncated, _) = &loads[0];
        assert!(members.is_empty(), "{members:?}");
        assert!(*truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// The matching budget counts the steps of globs that compile nothing
    /// as well: after `packages/*`, 2,000 distinct `**/zN`, which match no
    /// folder and compile no expression, each walk the tree's 782 folders
    /// until the budget is spent, so `.extra/*` after them is never walked.
    /// The load keeps the members `packages/*` found, says it stopped, and
    /// finds the same whatever order the listings give.
    #[test]
    fn distinct_entries_that_compile_nothing_stop_at_the_matching_budget() {
        let mut patterns = vec!["packages/*".to_string()];
        patterns.extend((0..2_000).map(|index| format!("**/z{index}")));
        patterns.push(".extra/*".to_string());
        let loads = compiling_loads(&big_tree(), &patterns, |dir| {
            if dir == ".extra/x" {
                return Some("@acme/extra".to_string());
            }
            dir.strip_prefix("packages/")
                .filter(|package| !package.contains('/'))
                .map(|package| format!("@acme/{package}"))
        });
        let (members, truncated, _) = &loads[0];
        assert!(
            *truncated,
            "2,000 entries over 782 folders: {} members",
            members.len()
        );
        assert_eq!(members.len(), 30, "{members:?}");
        assert!(!members.contains_key("@acme/extra"), "{members:?}");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// What one load found, and the work it did for it.
    #[derive(Debug, PartialEq)]
    struct BudgetLoad {
        /// The members it found.
        members: BTreeMap<String, String>,
        /// Whether the load said it stopped.
        truncated: bool,
        /// The places of a glob it matched against a name.
        places: usize,
        /// The folders whose manifest it read.
        reads: usize,
        /// The names its walks copied out of the listings.
        copied: usize,
    }

    /// The [`BudgetLoad`] of `patterns` over `tree`, `name_of` reading a
    /// folder's manifest, with each folder's names as given, then reversed.
    fn budget_loads(
        tree: &BTreeMap<String, Vec<String>>,
        patterns: &[String],
        name_of: impl Fn(&str) -> Option<String>,
    ) -> Vec<BudgetLoad> {
        [false, true]
            .into_iter()
            .map(|reversed| {
                PLACES.with(|count| count.set(0));
                COPIED.with(|count| count.set(0));
                let reads = Cell::new(0);
                let mut walk = GlobWalk::new(tree_lister(tree, reversed));
                let members = members_of_globs(&mut walk, patterns, |dir, _| {
                    reads.set(reads.get() + 1);
                    name_of(dir)
                });
                BudgetLoad {
                    members,
                    truncated: walk.truncated,
                    places: PLACES.with(Cell::get),
                    reads: reads.get(),
                    copied: COPIED.with(Cell::get),
                }
            })
            .collect()
    }

    /// Each folder's package name, `@acme/` then its path.
    fn acme_any(dir: &str) -> Option<String> {
        Some(format!("@acme/{dir}"))
    }

    /// Matching a negated glob against a member folder takes its steps of the
    /// load's matching budget, as a walk's matching does: 10,000 exact
    /// entries beside 10,000 negated names would otherwise match every
    /// folder against every negation, 100 million times a load. The load
    /// matches at most the budget's worth, keeps the members the first
    /// entries name, says it stopped, and finds the same whatever order the
    /// listings give.
    #[test]
    fn negated_globs_match_member_folders_within_the_matching_budget() {
        let mut patterns: Vec<String> = (0..10_000).map(|index| format!("p{index}")).collect();
        patterns.extend((0..10_000).map(|index| format!("!q{index}")));
        let loads = budget_loads(&one_member_root(), &patterns, acme_any);
        for load in &loads {
            assert!(
                load.places <= GLOB_STEP_BUDGET,
                "{} names matched for 10,000 folders and 10,000 negated globs",
                load.places
            );
        }
        let load = &loads[0];
        assert!(load.members.contains_key("@acme/p0"), "{:?}", load.members);
        assert!(load.truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// An exact entry names its folder for a step of the load's matching
    /// budget: 250,000 distinct exact entries would otherwise each read their
    /// folder's manifest, however many the budget allows a walk. The load
    /// reads at most the budget's worth, keeps the members the first entries
    /// name, says it stopped, and finds the same whatever order the listings
    /// give.
    #[test]
    fn exact_entries_name_their_folders_within_the_matching_budget() {
        let patterns: Vec<String> = (0..250_000).map(|index| format!("p{index}")).collect();
        let loads = budget_loads(&one_member_root(), &patterns, acme_any);
        for load in &loads {
            assert!(
                load.reads <= GLOB_STEP_BUDGET,
                "{} manifests read for 250,000 exact entries",
                load.reads
            );
        }
        let load = &loads[0];
        assert!(
            load.members.contains_key("@acme/p0"),
            "{} members",
            load.members.len()
        );
        assert!(load.truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A tree for the globstar tests: `x` at the root, in `a` and in
    /// `a/lib`, beside `.codegraph` and `src`.
    fn globstar_tree() -> BTreeMap<String, Vec<String>> {
        BTreeMap::from([
            (
                String::new(),
                [".codegraph", "a", "src", "x"].map(str::to_string).to_vec(),
            ),
            ("a".to_string(), ["lib", "x"].map(str::to_string).to_vec()),
            ("a/lib".to_string(), vec!["x".to_string()]),
        ])
    }

    /// A run of `**` costs a walk what one `**` does: `**/` written 10,000
    /// times, then `x`, finds the members `**/x` finds for the same steps,
    /// and its closures step over at most twice the `**` that `**/x`'s do,
    /// where each step would otherwise step over every `**` after every
    /// place of the run, 50 million a step.
    #[test]
    fn a_run_of_globstars_costs_a_walk_what_one_globstar_does() {
        let tree = globstar_tree();
        let load = |pattern: String| {
            CLOSURE.with(|count| count.set(0));
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            let members = members_of_globs(&mut walk, &[pattern], |dir, _| Some(dir.to_string()));
            (members, walk.steps, CLOSURE.with(Cell::get))
        };
        let (one_members, one_steps, one) = load("**/x".to_string());
        let (run_members, run_steps, run) = load(format!("{}x", "**/".repeat(10_000)));
        assert_eq!(one_members.len(), 3, "{one_members:?}");
        assert_eq!((run_members, run_steps), (one_members, one_steps));
        assert!(
            run <= 2 * one,
            "{run} globstars stepped over for a run of 10,000, {one} for one"
        );
    }

    /// A run of `**` matches the folders one `**` does, as a walk and as a
    /// negated glob, and two `**` a name stands between stay two: each pair
    /// finds the same folders written either way, and `a/**/**/b` and
    /// `a/**/b/**/c` find what one `**` in each place allows.
    #[test]
    fn a_run_of_globstars_matches_the_folders_one_globstar_does() {
        let tree: BTreeMap<String, Vec<String>> = [
            ("", vec!["a", "b", "x"]),
            ("a", vec!["b", "c", "x"]),
            ("a/b", vec!["c", "z"]),
            ("a/b/z", vec!["c"]),
            ("a/x", vec!["b", "y"]),
            ("a/x/y", vec!["b"]),
            ("b", vec!["x"]),
        ]
        .into_iter()
        .map(|(dir, names)| {
            (
                dir.to_string(),
                names.into_iter().map(str::to_string).collect(),
            )
        })
        .collect();
        let mut folders: Vec<String> = vec![".".to_string()];
        for (dir, names) in &tree {
            for name in names {
                folders.push(if dir.is_empty() {
                    name.clone()
                } else {
                    format!("{dir}/{name}")
                });
            }
        }
        let expand = |pattern: &str| {
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            expand_in(&mut walk, pattern)
        };
        let negated = |pattern: &str| {
            let glob = compile_glob(pattern);
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            folders
                .iter()
                .filter(|dir| glob_matches(&glob, dir, &mut walk) == Some(true))
                .cloned()
                .collect::<Vec<_>>()
        };
        for (one, run) in [
            ("a/**/b", "a/**/**/b"),
            ("**/x", "**/**/**/x"),
            ("a/**", "a/**/**"),
            ("**", "**/**/**"),
            ("a/**/b/**/c", "a/**/**/b/**/**/c"),
            ("**/b/**", "**/**/b/**/**/**"),
        ] {
            assert_eq!(expand(run), expand(one), "walked: {run} against {one}");
            assert_eq!(negated(run), negated(one), "negated: {run} against {one}");
        }
        assert_eq!(expand("a/**/**/b"), ["a/b", "a/x/b", "a/x/y/b"]);
        assert_eq!(expand("a/**/b/**/c"), ["a/b/c", "a/b/z/c"]);
        assert_eq!(
            negated("**/**/b/**/**/**"),
            [
                "b", "a/b", "a/b/c", "a/b/z", "a/b/z/c", "a/x/b", "a/x/y/b", "b/x"
            ]
        );
    }

    /// Matching a negated glob takes a step for each place the glob may be
    /// at, as its work grows with them: a folder 2,000 levels deep against a
    /// negation that alternates `**` and `a` 1,000 times matches about 3
    /// million places for its 2,000 folders. The load stops at the budget,
    /// leaves the folder out, says it stopped, and finds the same whatever
    /// order the listings give.
    #[test]
    fn a_negated_glob_takes_a_step_for_each_place_it_may_be_at() {
        let patterns = [
            vec!["a"; 2_000].join("/"),
            format!("!{}b", "**/a/".repeat(1_000)),
        ];
        let loads = budget_loads(&one_member_root(), &patterns, acme_any);
        for load in &loads {
            assert!(
                load.places <= GLOB_STEP_BUDGET + 2_002,
                "{} places matched for a folder 2,000 levels deep",
                load.places
            );
        }
        let load = &loads[0];
        assert!(load.members.is_empty(), "{:?}", load.members.keys());
        assert!(load.truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A folder an entry names by matching no folder at all, as `qN/**`
    /// names `qN`, takes a step, as an exact entry's does: 250,000 distinct
    /// `qN/**` would otherwise each read their folder's manifest. The load
    /// reads at most the budget's worth, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn a_folder_a_globstar_names_by_matching_none_takes_a_step() {
        let patterns: Vec<String> = (0..250_000).map(|index| format!("q{index}/**")).collect();
        let loads = budget_loads(&one_member_root(), &patterns, acme_any);
        for load in &loads {
            assert!(
                load.reads <= GLOB_STEP_BUDGET,
                "{} manifests read for 250,000 entries",
                load.reads
            );
        }
        assert!(
            loads[0].members.contains_key("@acme/q0"),
            "{} members",
            loads[0].members.len()
        );
        assert!(loads[0].truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A walk lists a folder and copies its names only while the load has a
    /// step left: 20,000 distinct `{*,zN}` over a root of 1,003 folders
    /// would otherwise each copy the root's names once the budget is spent,
    /// 20 million copies for the steps the budget allows. The load keeps the
    /// member the first glob finds, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn a_walk_past_the_matching_budget_copies_no_folders_names() {
        let mut root: Vec<String> = (0..1_000).map(|index| format!("d{index:03}")).collect();
        root.extend([".codegraph", "a", "src"].map(str::to_string));
        let tree = BTreeMap::from([(String::new(), root)]);
        let patterns: Vec<String> = (0..20_000).map(|index| format!("{{*,z{index}}}")).collect();
        let loads = budget_loads(&tree, &patterns, acme_a);
        for load in &loads {
            assert!(
                load.copied <= GLOB_STEP_BUDGET + 1_003,
                "{} names copied for 20,000 globs over 1,003 folders",
                load.copied
            );
        }
        let load = &loads[0];
        assert_eq!(
            load.members,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(load.truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// An ohpm member folder's manifest is read once a load, however many
    /// names point at the folder: 1,000 `file:` dependencies on `core` read
    /// its manifest twice (as the walk finds it, then for its `main`), not
    /// 1,001 times, and every name resolves to the entry it names.
    #[test]
    fn an_ohpm_member_folders_manifest_is_read_once_a_load() {
        let root = temp_dir("ohpm-shared-member");
        let dependencies: Vec<String> = (0..1_000)
            .map(|index| format!("\"d{index}\": \"file:./core\""))
            .collect();
        write(
            &root,
            "oh-package.json5",
            &format!("{{ \"dependencies\": {{ {} }} }}", dependencies.join(", ")),
        );
        write(
            &root,
            "core/oh-package.json5",
            "{ \"name\": \"core\", \"main\": \"Index.ets\" }",
        );
        OHPM_READS.with(|count| count.set(0));
        let ws = load_workspace_packages(&root.to_string_lossy());
        let reads = OHPM_READS.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        let ws = ws.expect("the ohpm members");
        assert_eq!(ws.by_name.len(), 1_000, "{:?}", ws.by_name.keys().take(3));
        assert_eq!(
            resolve_workspace_import("d999", &ws),
            Some("core/Index.ets".to_string())
        );
        assert!(
            reads <= 3,
            "{reads} ohpm manifests read for 1,000 names on one folder"
        );
    }

    /// `count` distinct names of `len` bytes of `a` and `b`, in name order,
    /// the same on every run (a xorshift from `seed`).
    fn ab_names(count: usize, len: usize, seed: u64) -> Vec<String> {
        let mut state = seed;
        let mut names = BTreeSet::new();
        while names.len() < count {
            let name: String = (0..len)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    if state & 1 == 0 { 'a' } else { 'b' }
                })
                .collect();
            names.insert(name);
        }
        names.into_iter().collect()
    }

    /// One load's members, whether it said it stopped, and the byte pairs
    /// its wildcard matches took, a segment's bytes times the name's.
    type PairLoad = (BTreeMap<String, String>, bool, usize);

    /// The [`PairLoad`] of `patterns` over `tree`, with each folder's names
    /// as given, then reversed.
    fn pair_loads(
        tree: &BTreeMap<String, Vec<String>>,
        patterns: &[String],
        name_of: impl Fn(&str) -> Option<String>,
    ) -> Vec<PairLoad> {
        [false, true]
            .into_iter()
            .map(|reversed| {
                PAIRS.with(|count| count.set(0));
                let mut walk = GlobWalk::new(tree_lister(tree, reversed));
                let members = members_of_globs(&mut walk, patterns, |dir, _| name_of(dir));
                (members, walk.truncated, PAIRS.with(Cell::get))
            })
            .collect()
    }

    /// One wildcard match takes a step for each 32 of its byte pairs, the
    /// segment's bytes times the name's, the first of them the step its name
    /// takes: `*` over 30 short names takes the 30 steps of their names
    /// beside its compile, as a match always did, and over one name of 255
    /// bytes 8.
    #[test]
    fn a_wildcard_match_takes_a_step_for_each_32_of_its_byte_pairs() {
        let tree = BTreeMap::from([
            (
                String::new(),
                vec!["packages".to_string(), "wide".to_string()],
            ),
            (
                "packages".to_string(),
                (0..30).map(|index| format!("p{index}")).collect(),
            ),
            ("wide".to_string(), vec!["x".repeat(255)]),
        ]);
        let walked = |pattern: &str| {
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            (expand_in(&mut walk, pattern).len(), walk.steps)
        };
        assert_eq!(walked("packages/*"), (30, 30 + 500), "folders, steps");
        assert_eq!(walked("wide/*"), (1, 8 + 500), "folders, steps");
    }

    /// The wildcard matches of one load take steps for their bytes, so it
    /// matches at most the budget's worth of byte pairs, 32 a step: `*a`
    /// then 62 `?` (64 bytes) over 2,000 distinct names of 255 bytes would
    /// otherwise match 32.6 million pairs for 2,000 steps, each match costing
    /// hundreds of steps' worth. The load says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn wildcard_matches_take_steps_for_their_byte_pairs() {
        let tree = BTreeMap::from([(String::new(), ab_names(2_000, 255, 0x9e37_79b9_7f4a_7c15))]);
        let patterns = vec![format!("*a{}", "?".repeat(62))];
        let loads = pair_loads(&tree, &patterns, acme_any);
        for (_, _, pairs) in &loads {
            assert!(
                *pairs <= GLOB_STEP_BUDGET * 32,
                "{pairs} byte pairs matched for 2,000 names of 255 bytes"
            );
        }
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A negated glob's wildcard match takes steps for its bytes as well:
    /// `*a` then 254 `?` against an exact entry whose one segment is 64 KiB
    /// would otherwise match 16.8 million byte pairs for one place's step.
    /// The load matches at most the budget's worth, leaves out the folder
    /// whose check the budget cannot hold (the glob does not match it, so it
    /// would be a member), keeps `a`, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn a_negated_wildcard_match_takes_steps_for_its_byte_pairs() {
        let mut long = ab_names(1, 64 * 1024, 0x2545_f491_4f6c_dd1d).remove(0);
        // The one character the glob's `a` must be: no match.
        long.replace_range(long.len() - 255..long.len() - 254, "b");
        let patterns = vec!["a".to_string(), long, format!("!*a{}", "?".repeat(254))];
        let loads = pair_loads(&one_member_root(), &patterns, acme_any);
        for (_, _, pairs) in &loads {
            assert!(
                *pairs <= GLOB_STEP_BUDGET * 32,
                "{pairs} byte pairs matched against a segment of 64 KiB"
            );
        }
        assert_eq!(
            loads[0].0,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A segment of 5,000 alternatives, `**/{*a0,…,*a4999}` (34 KB), over
    /// 1,000 folders `a0`…`a999` would otherwise match 130 million byte
    /// pairs for 1,000 steps. The load matches at most the budget's worth,
    /// says it stopped, and finds the same whatever order the listings give.
    #[test]
    fn a_segment_of_5000_alternatives_matches_at_most_the_budgets_worth_of_byte_pairs() {
        let alternatives: Vec<String> = (0..5_000).map(|index| format!("*a{index}")).collect();
        let tree = BTreeMap::from([(
            String::new(),
            (0..1_000).map(|index| format!("a{index}")).collect(),
        )]);
        let patterns = vec![format!("**/{{{}}}", alternatives.join(","))];
        let loads = pair_loads(&tree, &patterns, acme_any);
        for (_, _, pairs) in &loads {
            assert!(
                *pairs <= GLOB_STEP_BUDGET * 32,
                "{pairs} byte pairs matched for 5,000 alternatives over 1,000 folders"
            );
        }
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// One load's members, whether it said it stopped, and the bytes of the
    /// wildcard segments whose expressions it compiled.
    type CompiledBytesLoad = (BTreeMap<String, String>, bool, usize);

    /// The [`CompiledBytesLoad`] of `patterns` over `tree`, with each
    /// folder's names as given, then reversed.
    fn compiled_bytes_loads(
        tree: &BTreeMap<String, Vec<String>>,
        patterns: &[String],
        name_of: impl Fn(&str) -> Option<String>,
    ) -> Vec<CompiledBytesLoad> {
        [false, true]
            .into_iter()
            .map(|reversed| {
                COMPILED_BYTES.with(|count| count.set(0));
                let mut walk = GlobWalk::new(tree_lister(tree, reversed));
                let members = members_of_globs(&mut walk, patterns, |dir, _| name_of(dir));
                (members, walk.truncated, COMPILED_BYTES.with(Cell::get))
            })
            .collect()
    }

    /// Compiling a wildcard segment takes 500 steps for each 32 of its
    /// bytes: a segment of 32 bytes takes 500, one of 33 bytes 1,000, beside
    /// the step of the one name each glob matches and, for the 33 bytes, the
    /// second step of that match.
    #[test]
    fn a_compile_takes_500_steps_for_each_32_bytes_of_its_segment() {
        let tree = BTreeMap::from([(String::new(), vec!["a".to_string()])]);
        let walked = |pattern: String| {
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            (expand_in(&mut walk, &pattern), walk.steps)
        };
        let short = format!("{{a,{}}}", "z".repeat(28));
        let long = format!("{{a,{}}}", "z".repeat(29));
        assert_eq!((short.len(), long.len()), (32, 33));
        assert_eq!(walked(short), (vec!["a".to_string()], 1 + 500));
        assert_eq!(walked(long), (vec!["a".to_string()], 2 + 1_000));
    }

    /// A segment whose compile the budget cannot hold whole is never
    /// compiled: one of 64 KiB would take 1,024,000 steps. Its walk stops
    /// there and finds nothing, an entry after it still finds its member, as
    /// the refused compile took no step, and the load says it stopped.
    #[test]
    fn a_segment_the_budget_cannot_compile_whole_is_never_compiled() {
        let mut big = String::from("{*a0");
        let mut index = 1;
        while big.len() < 64 * 1024 - 16 {
            big.push_str(&format!(",*a{index}"));
            index += 1;
        }
        big.push('}');
        let patterns = vec![big, "a".to_string()];
        let loads = compiled_bytes_loads(&one_member_root(), &patterns, acme_a);
        for (_, _, bytes) in &loads {
            assert_eq!(*bytes, 0, "bytes of segment compiled");
        }
        assert_eq!(
            loads[0].0,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// The compiles of one load take steps for their bytes, so it compiles at
    /// most the budget's worth of segment bytes, 32 for each 500 steps:
    /// 400 distinct segments of 1 KiB, which at 500 steps a compile would
    /// compile 317 times, compile at most 12,800 bytes. The load keeps the
    /// member the first glob finds, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn distinct_long_segments_compile_at_most_the_budgets_worth_of_bytes() {
        let patterns: Vec<String> = (0..400)
            .map(|index| {
                let head = format!("{{z{index},a,");
                format!("{head}{}}}", "q".repeat(1_024 - head.len() - 1))
            })
            .collect();
        assert!(patterns.iter().all(|pattern| pattern.len() == 1_024));
        let loads = compiled_bytes_loads(&one_member_root(), &patterns, acme_a);
        for (_, _, bytes) in &loads {
            assert!(
                *bytes <= GLOB_STEP_BUDGET / 500 * 32,
                "{bytes} bytes of segment compiled for 400 distinct segments of 1 KiB"
            );
        }
        assert_eq!(
            loads[0].0,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// A member manifest of `size` bytes declaring `name`, its padding a
    /// string.
    fn padded_manifest(name: &str, size: usize) -> String {
        let head = format!("{{\"name\":\"{name}\",\"pad\":\"");
        let tail = "\"}";
        let text = format!("{head}{}{tail}", "x".repeat(size - head.len() - tail.len()));
        assert_eq!(text.len(), size);
        text
    }

    /// The members the entry `entry` names in `root`, their manifests read
    /// from disk, and the steps the load took.
    fn disk_load(root: &Path, entry: &str) -> (BTreeMap<String, String>, usize) {
        let root = root.to_string_lossy().to_string();
        let mut walk = GlobWalk::new(|relative: &str| list_folder(&root, relative));
        let members = members_of_globs(&mut walk, &[entry.to_string()], |dir, charge| {
            within_root(&root, dir).and_then(|dir_abs| read_package_name(&dir_abs, charge))
        });
        (members, walk.steps)
    }

    /// Probing a member folder's manifest takes 18 steps, its first 4 KiB
    /// included, and each further 4 KiB it reads 220 more: an exact entry
    /// whose folder holds a manifest of 4,096 bytes takes its own step and
    /// 18, one of 4,097 bytes 220 more, and one whose folder holds none 18.
    #[test]
    fn a_member_manifest_probe_takes_18_steps_and_each_4_kib_past_the_first_220() {
        let root = temp_dir("manifest-steps");
        write(
            &root,
            "p4096/package.json",
            &padded_manifest("@acme/p4096", 4_096),
        );
        write(
            &root,
            "p4097/package.json",
            &padded_manifest("@acme/p4097", 4_097),
        );
        std::fs::create_dir_all(root.join("bare")).unwrap();
        let got: Vec<(usize, usize)> = ["p4096", "p4097", "bare"]
            .into_iter()
            .map(|entry| {
                let (members, steps) = disk_load(&root, entry);
                (members.len(), steps)
            })
            .collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            got,
            [(1, 1 + 18), (1, 1 + 18 + 220), (0, 1 + 18)],
            "members and steps: 4,096 bytes, 4,097 bytes, no manifest"
        );
    }

    /// Probing a member folder's manifest takes its share of the load's
    /// budget, 18 steps, about what a probe of a small manifest costs:
    /// 380,000 exact entries would otherwise probe 200,000 manifests a load
    /// for a step each. The load probes at most the budget's worth at that
    /// share, keeps the members the first entries name, says it stopped, and
    /// finds the same whatever order the listings give.
    #[test]
    fn member_manifest_probes_take_their_share_of_the_matching_budget() {
        let patterns: Vec<String> = (0..380_000).map(|index| format!("p{index}")).collect();
        let loads = budget_loads(&one_member_root(), &patterns, acme_any);
        for load in &loads {
            assert!(
                load.reads * (1 + 18) <= GLOB_STEP_BUDGET,
                "{} manifests probed for 380,000 exact entries",
                load.reads
            );
        }
        assert!(
            loads[0].members.contains_key("@acme/p0"),
            "{} members",
            loads[0].members.len()
        );
        assert!(loads[0].truncated, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// The bytes of member manifests one load reads take their steps, 220
    /// for each 4 KiB past a manifest's first, so it reads at most the
    /// budget's worth: of four members whose manifests are 1 MiB each (255
    /// pieces past the first, 56,100 steps), three are read whole, and the
    /// fourth read stops at the piece the budget cannot hold, which leaves
    /// that folder no member. The load says it stopped.
    #[test]
    fn member_manifest_reads_take_steps_for_each_4_kib_past_the_first() {
        let root = temp_dir("manifest-pieces");
        let names = ["p1", "p2", "p3", "p4"];
        for name in names {
            write(
                &root,
                &format!("{name}/package.json"),
                &padded_manifest(&format!("@acme/{name}"), 1 << 20),
            );
        }
        write(
            &root,
            "package.json",
            &serde_json::json!({ "workspaces": names }).to_string(),
        );
        PIECES.with(|count| count.set(0));
        let read = read_workspace(&root.to_string_lossy());
        let pieces = PIECES.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        assert!(
            pieces * 220 <= GLOB_STEP_BUDGET + 220,
            "{pieces} pieces of 4 KiB read past the first of four manifests of 1 MiB"
        );
        let members: Vec<String> = read
            .packages
            .map(|ws| ws.by_name.into_keys().collect())
            .unwrap_or_default();
        assert_eq!(members, ["@acme/p1", "@acme/p2", "@acme/p3"]);
        assert!(read.truncated, "the load says it stopped");
    }

    /// The folder a `**` names by matching none takes a step beside its
    /// manifest probe, as an exact entry's folder does: `q/**` over a `q`
    /// that holds no folder takes the step that names `q` and the probe's
    /// 18, and the exact entry `q` the same.
    #[test]
    fn a_globstar_base_folder_takes_a_step_beside_its_probe() {
        let tree = BTreeMap::from([
            (String::new(), vec!["q".to_string()]),
            ("q".to_string(), Vec::new()),
        ]);
        let walked = |pattern: &str| {
            let mut walk = GlobWalk::new(tree_lister(&tree, false));
            let members = members_of_globs(&mut walk, &[pattern.to_string()], |dir, _| {
                Some(format!("@acme/{dir}"))
            });
            (members.len(), walk.steps)
        };
        assert_eq!(walked("q/**"), (1, 1 + 18), "members, steps");
        assert_eq!(walked("q"), (1, 1 + 18), "members, steps");
    }

    /// One load's members, whether it said it stopped, the names its walks
    /// copied out of the listings, and how many folders and names it listed.
    type ListingLoad = (BTreeMap<String, String>, bool, usize, usize, usize);

    /// The [`ListingLoad`] of `patterns`, `names_in` giving the names of the
    /// folders in a folder by project path, as given, then reversed.
    fn listing_loads(
        names_in: impl Fn(&str) -> Vec<String>,
        patterns: &[String],
        name_of: impl Fn(&str) -> Option<String>,
    ) -> Vec<ListingLoad> {
        [false, true]
            .into_iter()
            .map(|reversed| {
                COPIED.with(|count| count.set(0));
                let listings = Cell::new(0);
                let listed = Cell::new(0);
                let mut walk = GlobWalk::new(|relative: &str| {
                    let mut names = names_in(relative);
                    if reversed {
                        names.reverse();
                    }
                    listings.set(listings.get() + 1);
                    listed.set(listed.get() + names.len());
                    names
                });
                let members = members_of_globs(&mut walk, patterns, |dir, _| name_of(dir));
                let truncated = walk.truncated;
                (
                    members,
                    truncated,
                    COPIED.with(Cell::get),
                    listings.get(),
                    listed.get(),
                )
            })
            .collect()
    }

    /// The root of the refused-walk tests: 10,000 folders `dNNNNN` beside
    /// the member `a` and `src`.
    fn wide_root() -> Vec<String> {
        let mut root: Vec<String> = (0..10_000).map(|index| format!("d{index:05}")).collect();
        root.extend(["a", "src"].map(str::to_string));
        root
    }

    /// A wildcard segment of 708 bytes, `{a…aN,zz}`: compiling it takes
    /// 11,500 steps.
    fn refused_segment(index: usize) -> String {
        format!("{{{}{index},zz}}", "a".repeat(700))
    }

    /// A walk a charge the budget cannot hold stops ends the load's
    /// listings: `*` over a root of 10,002 folders leaves about 9,500 steps,
    /// so each of the 5,600 entries after it, whose compile takes 11,500,
    /// stops at its first name, and would otherwise copy the root's names
    /// out of its listing for that one step, 56 million copies a load. The
    /// load copies at most the budget's worth of names and one folder's,
    /// keeps the member `*` finds, says it stopped, and finds the same
    /// whatever order the listings give.
    #[test]
    fn a_walk_a_refused_charge_stops_ends_the_loads_copies() {
        let root = wide_root();
        let mut patterns = vec!["*".to_string()];
        patterns.extend((0..5_600).map(refused_segment));
        let loads = listing_loads(
            |relative| {
                if relative.is_empty() {
                    root.clone()
                } else {
                    Vec::new()
                }
            },
            &patterns,
            acme_a,
        );
        for (_, _, copied, _, listed) in &loads {
            assert!(
                *copied <= GLOB_STEP_BUDGET + 10_002,
                "{copied} names copied for `*` then 5,600 refused entries over 10,002 folders"
            );
            assert!(
                *listed <= GLOB_STEP_BUDGET + 10_002,
                "{listed} names listed"
            );
        }
        assert_eq!(
            loads[0].0,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// Entries under distinct literal prefixes, as links inside the project
    /// can give one folder (`la/lb/lc` the root again), each list their own
    /// prefix: after `*` over the root's 10,002 folders, 2,000 such entries
    /// whose compiles the budget refuses at their first name would otherwise
    /// list 2,000 folders of 10,002 names each, 20 million names a load.
    /// The load lists and copies at most the budget's worth of names and one
    /// folder's, so at most 20 of these folders, keeps the member `*` finds,
    /// says it stopped, and finds the same whatever order the listings give.
    #[test]
    fn a_walk_a_refused_charge_stops_ends_the_loads_listings() {
        let root = wide_root();
        let letters: Vec<char> = ('a'..='z').collect();
        let mut prefixes: Vec<String> = Vec::new();
        for x in &letters {
            for y in &letters {
                for z in &letters {
                    prefixes.push(format!("l{x}/l{y}/l{z}"));
                }
            }
        }
        prefixes.truncate(2_000);
        let mut patterns = vec!["*".to_string()];
        patterns.extend(
            prefixes
                .iter()
                .enumerate()
                .map(|(index, prefix)| format!("{prefix}/{}", refused_segment(index))),
        );
        let loads = listing_loads(
            |relative| {
                if relative.is_empty() || relative.starts_with('l') {
                    root.clone()
                } else {
                    Vec::new()
                }
            },
            &patterns,
            acme_a,
        );
        for (_, _, copied, listings, listed) in &loads {
            assert!(
                *listed <= GLOB_STEP_BUDGET + 10_002,
                "{listed} names listed in {listings} folders for `*` then 2,000 refused entries"
            );
            assert!(
                *listings <= (GLOB_STEP_BUDGET + 10_002) / 10_002,
                "{listings} folders of 10,002 names listed"
            );
            assert!(
                *copied <= GLOB_STEP_BUDGET + 10_002,
                "{copied} names copied"
            );
        }
        assert_eq!(
            loads[0].0,
            BTreeMap::from([("@acme/a".to_string(), "a".to_string())])
        );
        assert!(loads[0].1, "the load says it stopped");
        assert_eq!(loads[0], loads[1], "listings in name order and reversed");
    }

    /// An ohpm manifest of `size` bytes naming the entry `main`, its
    /// padding a string.
    fn padded_ohpm_manifest(main: &str, size: usize) -> String {
        let head = format!("{{\"main\":\"{main}\",\"pad\":\"");
        let tail = "\"}";
        let text = format!("{head}{}{tail}", "x".repeat(size - head.len() - tail.len()));
        assert_eq!(text.len(), size);
        text
    }

    /// Reading an ohpm member's manifest for its `main` takes the steps a
    /// member manifest's probe and pieces take, of the load's budget: 40
    /// members under `out/`, which the ohpm walk does not enter, each with a
    /// manifest of 256 KiB (63 pieces past the first, 13,878 steps), would
    /// otherwise each be read whole. The load keeps as many members, each
    /// with its entry, as the budget holds whole, in name order; a member
    /// whose probe or read it refuses is none, its name and folder kept as
    /// refused; and it says it stopped.
    #[test]
    fn ohpm_main_reads_take_steps_of_the_loads_budget() {
        let root = temp_dir("ohpm-main-steps");
        let names: Vec<String> = (0..40).map(|index| format!("m{index:02}")).collect();
        let dependencies: Vec<String> = names
            .iter()
            .map(|name| format!("\"{name}\": \"file:./out/{name}\""))
            .collect();
        write(
            &root,
            "oh-package.json5",
            &format!("{{ \"dependencies\": {{ {} }} }}", dependencies.join(", ")),
        );
        for name in &names {
            write(
                &root,
                &format!("out/{name}/oh-package.json5"),
                &padded_ohpm_manifest("Index.ets", 256 * 1024),
            );
        }
        PIECES.with(|count| count.set(0));
        let read = read_workspace(&root.to_string_lossy());
        let pieces = PIECES.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        let whole = GLOB_STEP_BUDGET / (MANIFEST_PROBE_STEPS + 63 * MANIFEST_PIECE_STEPS);
        let members: Vec<&String> = ws.by_name.keys().collect();
        assert_eq!(
            members,
            names[..whole].iter().collect::<Vec<_>>(),
            "members of 40"
        );
        let entries: Vec<&String> = ws.entry_by_name.keys().collect();
        assert_eq!(entries, names[..whole].iter().collect::<Vec<_>>());
        let refused: Vec<&String> = ws.refused_by_name.keys().collect();
        assert_eq!(
            refused,
            names[whole..].iter().collect::<Vec<_>>(),
            "the refused names, their folders kept"
        );
        // Each read the budget refuses takes in the piece it could not
        // charge, and after the first only probes fit in the steps left:
        // at most 1 + 220 / 18 such reads.
        let refused = 1 + MANIFEST_PIECE_STEPS / MANIFEST_PROBE_STEPS;
        assert!(
            pieces * MANIFEST_PIECE_STEPS <= GLOB_STEP_BUDGET + refused * MANIFEST_PIECE_STEPS,
            "{pieces} pieces of 4 KiB read past the first"
        );
        assert!(read.truncated, "the load says it stopped");
    }

    /// An ohpm member's manifest that paths through links inside the
    /// project name more than once is read once a load, and recorded once,
    /// whichever path names it; one the loader does not read, over the
    /// file-size limit, is neither read nor recorded for any path. 676
    /// names on `lX/lY/core` and 676 on `lX/lY/big`, each `lX` a link to
    /// the root, would otherwise read `core`'s manifest 676 times and
    /// record 1,352 inputs, each of which a sync digests again. Every name
    /// on `core` resolves to its own path's entry.
    #[cfg(unix)]
    #[test]
    fn ohpm_main_manifests_that_many_paths_name_are_read_once_a_file() {
        let root = temp_dir("ohpm-main-links");
        let links: Vec<String> = ('a'..='z').map(|letter| format!("l{letter}")).collect();
        for link in &links {
            std::os::unix::fs::symlink(".", root.join(link)).unwrap();
        }
        let mut dependencies = Vec::new();
        for (first_index, first) in links.iter().enumerate() {
            for (second_index, second) in links.iter().enumerate() {
                for target in ["core", "big"] {
                    dependencies.push(format!(
                        "\"{target}{first_index}_{second_index}\": \"file:{first}/{second}/{target}\""
                    ));
                }
            }
        }
        write(
            &root,
            "oh-package.json5",
            &format!("{{ \"dependencies\": {{ {} }} }}", dependencies.join(", ")),
        );
        write(
            &root,
            "core/oh-package.json5",
            "{ \"name\": \"core\", \"main\": \"Index.ets\" }",
        );
        let over = codegraph_core::config::DEFAULT_MAX_FILE_SIZE as usize + 1_024;
        write(
            &root,
            "big/oh-package.json5",
            &padded_ohpm_manifest("Index.ets", over),
        );
        OHPM_READS.with(|count| count.set(0));
        let read = read_workspace(&root.to_string_lossy());
        let reads = OHPM_READS.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        let manifests = read
            .inputs
            .iter()
            .filter(|input| {
                matches!(input, WorkspaceInput::File(path) if path.ends_with(OHPM_MANIFEST))
            })
            .count();
        // The walk's three: the root's, `core`'s and `big`'s, unread.
        assert!(
            reads <= 3 + 1,
            "{reads} ohpm manifests read for 1,352 names through links"
        );
        assert!(
            manifests <= 3 + 1,
            "{manifests} ohpm manifests recorded for 1,352 names through links"
        );
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(ws.by_name.len(), 1_352);
        assert_eq!(
            resolve_workspace_import("core25_24", &ws),
            Some("lz/ly/core/Index.ets".to_string())
        );
        assert_eq!(
            ws.entry_by_name.len(),
            676,
            "only `core`'s names have entries"
        );
        assert!(!read.truncated, "1,352 probes take 24,336 steps");
    }

    /// Reading an ohpm member's `main` takes 18 steps for the probe, its
    /// first 4 KiB included, and 220 for each further 4 KiB, as a member's
    /// `package.json` does: a manifest of 4,096 bytes takes 18, one of 4,097
    /// bytes 220 more, a folder without one 18, and one over the file-size
    /// limit, which is not read, 18.
    #[test]
    fn an_ohpm_main_read_takes_18_steps_and_each_4_kib_past_the_first_220() {
        let root = temp_dir("ohpm-main-read-steps");
        write(
            &root,
            "p4096/oh-package.json5",
            &padded_ohpm_manifest("Index.ets", 4_096),
        );
        write(
            &root,
            "p4097/oh-package.json5",
            &padded_ohpm_manifest("Index.ets", 4_097),
        );
        std::fs::create_dir_all(root.join("bare")).unwrap();
        let over = codegraph_core::config::DEFAULT_MAX_FILE_SIZE as usize + 1;
        write(
            &root,
            "over/oh-package.json5",
            &padded_ohpm_manifest("Index.ets", over),
        );
        let got: Vec<(OhpmMain, usize)> = ["p4096", "p4097", "bare", "over"]
            .into_iter()
            .map(|dir| {
                let mut steps = 0;
                let entry = read_ohpm_main(&root, dir, &mut HashMap::new(), &mut |charged| {
                    steps += charged;
                    true
                });
                (entry, steps)
            })
            .collect();
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(
            got,
            [
                (Ok(Some("p4096/Index.ets".to_string())), 18),
                (Ok(Some("p4097/Index.ets".to_string())), 18 + 220),
                (Ok(None), 18),
                (Ok(None), 18),
            ],
            "entries and steps: 4,096 bytes, 4,097 bytes, no manifest, over the limit"
        );
    }

    /// Each path to an ohpm member's manifest takes its probe's steps,
    /// whichever file it names, so a load looks at a bounded number of
    /// paths: 17,576 names on `lX/lY/lZ/core`, through three levels of
    /// links to the root, read `core`'s manifest once and stop at the
    /// budget's worth of probes, the first names in name order members
    /// with their entries, a name whose probe the budget refuses none (its
    /// name and folder kept as refused), and the load says it stopped.
    #[cfg(unix)]
    #[test]
    fn ohpm_main_probes_take_their_steps_whichever_file_they_name() {
        let root = temp_dir("ohpm-main-probes");
        let links: Vec<String> = ('a'..='z').map(|letter| format!("l{letter}")).collect();
        for link in &links {
            std::os::unix::fs::symlink(".", root.join(link)).unwrap();
        }
        let mut dependencies = Vec::new();
        for first in &links {
            for second in &links {
                for third in &links {
                    dependencies.push(format!(
                        "\"{first}{second}{third}\": \"file:{first}/{second}/{third}/core\""
                    ));
                }
            }
        }
        write(
            &root,
            "oh-package.json5",
            &format!("{{ \"dependencies\": {{ {} }} }}", dependencies.join(", ")),
        );
        write(
            &root,
            "core/oh-package.json5",
            "{ \"name\": \"core\", \"main\": \"Index.ets\" }",
        );
        OHPM_READS.with(|count| count.set(0));
        let read = read_workspace(&root.to_string_lossy());
        let reads = OHPM_READS.with(Cell::get);
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(
            ws.by_name.len(),
            GLOB_STEP_BUDGET / MANIFEST_PROBE_STEPS,
            "members of 17,576 names"
        );
        assert_eq!(
            ws.entry_by_name.len(),
            GLOB_STEP_BUDGET / MANIFEST_PROBE_STEPS,
            "names with an entry"
        );
        assert_eq!(
            ws.entry_by_name.get("lalala"),
            Some(&"la/la/la/core/Index.ets".to_string())
        );
        assert_eq!(
            resolve_workspace_import("lzlzlz", &ws),
            None,
            "the last name, its probe refused"
        );
        assert_eq!(
            ws.refused_by_name.len(),
            17_576 - GLOB_STEP_BUDGET / MANIFEST_PROBE_STEPS,
            "the names whose probes were refused"
        );
        assert_eq!(
            ws.refused_by_name.get("lzlzlz"),
            Some(&"lz/lz/lz/core".to_string())
        );
        assert!(reads <= 2 + 1, "{reads} ohpm manifests read");
        assert!(read.truncated, "the load says it stopped");
    }

    /// Names on one ohpm member folder take one probe of it, as its entry is
    /// read once a load for the folder: 12,000 `file:` dependencies on
    /// `core` would otherwise probe its manifest 12,000 times at 18 steps,
    /// more than the budget holds, though the file is read once. Every name
    /// resolves to the folder's entry, and the load does not stop.
    #[test]
    fn ohpm_names_on_one_folder_take_one_probe_of_it() {
        let root = temp_dir("ohpm-one-probe");
        let dependencies: Vec<String> = (0..12_000)
            .map(|index| format!("\"d{index}\": \"file:./core\""))
            .collect();
        write(
            &root,
            "oh-package.json5",
            &format!("{{ \"dependencies\": {{ {} }} }}", dependencies.join(", ")),
        );
        write(
            &root,
            "core/oh-package.json5",
            "{ \"name\": \"core\", \"main\": \"Index.ets\" }",
        );
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(ws.by_name.len(), 12_000);
        assert_eq!(ws.entry_by_name.len(), 12_000, "names with an entry");
        assert_eq!(
            resolve_workspace_import("d11999", &ws),
            Some("core/Index.ets".to_string())
        );
        assert!(!read.truncated, "one probe of `core` takes 18 steps");
    }

    /// The ohpm project of four members `data1` to `data4` under `core/`,
    /// each with a manifest of 1,024,000 bytes naming `src/entry.ets`, and
    /// an `Index.ets` in `data4`'s folder: one load reads the first three
    /// whole (54,798 steps each) and refuses `data4`'s read part way.
    fn refused_ohpm_main_project(tag: &str, extra: &[(&str, &str)]) -> PathBuf {
        let root = temp_dir(tag);
        let mut dependencies: Vec<String> = (1..=4)
            .map(|index| format!("\"data{index}\": \"file:../../core/data{index}\""))
            .collect();
        dependencies.extend(
            extra
                .iter()
                .map(|(name, target)| format!("\"{name}\": \"file:../../{target}\"")),
        );
        write(
            &root,
            "feature/goods/oh-package.json5",
            &format!(
                "{{ \"name\": \"goods\", \"dependencies\": {{ {} }} }}",
                dependencies.join(", ")
            ),
        );
        for index in 1..=4 {
            write(
                &root,
                &format!("core/data{index}/oh-package.json5"),
                &padded_ohpm_manifest("src/entry.ets", 1_024_000),
            );
        }
        write(
            &root,
            "core/data4/Index.ets",
            "export class CartRepository {}\n",
        );
        root
    }

    /// An ohpm member whose `main` read the budget refuses is no member, as
    /// a member folder whose manifest read it refuses is none: a bare import
    /// of `data4` names nothing, rather than its folder, where the resolver
    /// would guess `Index.ets` though the manifest names `src/entry.ets`.
    /// Its folder, which the `file:` dependency names without the read, is
    /// still a member's. The members read whole keep their entries, and the
    /// load says it stopped.
    #[test]
    fn an_ohpm_member_whose_main_read_the_budget_refuses_is_no_member() {
        let root = refused_ohpm_main_project("ohpm-main-refused", &[]);
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(ws.by_name.get("data4"), None, "the refused member");
        assert_eq!(resolve_workspace_import("data4", &ws), None);
        let members: Vec<&String> = ws.by_name.keys().collect();
        assert_eq!(members, ["data1", "data2", "data3"]);
        assert_eq!(
            ws.member_dirs().collect::<Vec<_>>(),
            ["core/data1", "core/data2", "core/data3", "core/data4"],
            "the refused name's folder is still a member's"
        );
        assert_eq!(
            resolve_workspace_import("data3", &ws),
            Some("core/data3/src/entry.ets".to_string())
        );
        assert!(read.truncated, "the load says it stopped");
    }

    /// A refused `main` read leaves the file's other paths no member too:
    /// `data5` names `data4`'s folder through the link `la` to `core`, its
    /// probe fits in the steps left, and the file, read once a load by its
    /// identity, was refused, so `data5` does not fall back to `la/data4`;
    /// each refused name keeps its own folder.
    #[cfg(unix)]
    #[test]
    fn a_refused_ohpm_main_read_leaves_no_member_through_another_path() {
        let root = refused_ohpm_main_project("ohpm-main-refused-link", &[("data5", "la/data4")]);
        std::os::unix::fs::symlink("core", root.join("la")).unwrap();
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(
            ws.by_name.get("data5"),
            None,
            "the refused file's other path"
        );
        assert_eq!(resolve_workspace_import("data5", &ws), None);
        assert_eq!(ws.by_name.get("data4"), None, "the refused member");
        assert_eq!(
            ws.refused_by_name.clone().into_iter().collect::<Vec<_>>(),
            [
                ("data4".to_string(), "core/data4".to_string()),
                ("data5".to_string(), "la/data4".to_string()),
            ],
            "each refused name's own folder"
        );
        assert!(read.truncated, "the load says it stopped");
    }

    /// A folder's entry is read once a load and a refusal is kept as a read
    /// is, so every name on a folder whose `main` read the budget refused
    /// is refused with it: `data4b`, which names `data4`'s folder after
    /// `data4` does, finds no entry there and no folder to fall back to.
    #[test]
    fn every_name_on_a_refused_ohpm_folder_resolves_to_nothing() {
        let root =
            refused_ohpm_main_project("ohpm-main-refused-names", &[("data4b", "core/data4")]);
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        for name in ["data4", "data4b"] {
            assert_eq!(ws.by_name.get(name), None, "{name}");
            assert_eq!(resolve_workspace_import(name, &ws), None, "{name}");
        }
        assert_eq!(
            ws.by_name.keys().collect::<Vec<_>>(),
            ["data1", "data2", "data3"]
        );
        assert_eq!(
            ws.refused_by_name.keys().collect::<Vec<_>>(),
            ["data4", "data4b"],
            "both names on the refused folder"
        );
        assert!(read.truncated, "the load says it stopped");
    }

    /// No import of a name whose `main` read the budget refused resolves:
    /// neither the bare name nor a path into its folder, which a member read
    /// whole resolves to the path in its folder.
    #[test]
    fn no_import_into_a_refused_ohpm_folder_resolves() {
        let root = refused_ohpm_main_project("ohpm-main-refused-paths", &[]);
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        for import in ["data4", "data4/Index", "data4/src/main/ets/CartRepository"] {
            assert_eq!(resolve_workspace_import(import, &ws), None, "{import}");
        }
        assert_eq!(
            resolve_workspace_import("data3/src/main/ets/CartRepository", &ws),
            Some("core/data3/src/main/ets/CartRepository".to_string())
        );
        assert!(read.truncated, "the load says it stopped");
    }

    /// A name whose `main` read the budget refused moves the member map's
    /// digest: its folder is still a module, which it is not once no
    /// manifest names it, so the load that refused `data4` and the load of
    /// the same tree without the `data4` dependency give two fingerprints,
    /// though they find the same members and entries.
    #[test]
    fn a_refused_ohpm_name_moves_the_member_maps_fingerprint() {
        let root = refused_ohpm_main_project("ohpm-main-refused-fingerprint", &[]);
        let refused = load_workspace_packages(&root.to_string_lossy()).expect("the members");
        write(
            &root,
            "feature/goods/oh-package.json5",
            "{ \"name\": \"goods\", \"dependencies\": { \"data1\": \"file:../../core/data1\", \
             \"data2\": \"file:../../core/data2\", \"data3\": \"file:../../core/data3\" } }",
        );
        let undeclared = load_workspace_packages(&root.to_string_lossy()).expect("the members");
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(refused.by_name, undeclared.by_name, "the same members");
        assert_eq!(
            refused.entry_by_name, undeclared.entry_by_name,
            "the same entries"
        );
        assert_eq!(
            refused.refused_by_name.get("data4"),
            Some(&"core/data4".to_string())
        );
        assert!(undeclared.refused_by_name.is_empty());
        assert_ne!(refused.fingerprint(), undeclared.fingerprint());
    }

    /// The longest name an import starts with decides it, a refused one
    /// too: `kit/four`, whose folder's `main` read the budget refused, is
    /// not read as the path `four` in the folder of the member `kit`, whose
    /// small manifest fits in the steps left, and neither is a path below
    /// it.
    #[test]
    fn a_refused_ohpm_name_is_no_path_into_a_shorter_members_folder() {
        let root = refused_ohpm_main_project(
            "ohpm-main-refused-nested",
            &[("kit", "core/kit"), ("kit/four", "core/data4")],
        );
        write(
            &root,
            "core/kit/oh-package.json5",
            "{ \"name\": \"kit\", \"main\": \"Index.ets\" }",
        );
        let read = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let ws = read.packages.expect("the ohpm members");
        assert_eq!(ws.by_name.get("kit"), Some(&"core/kit".to_string()));
        assert_eq!(
            resolve_workspace_import("kit/src/util", &ws),
            Some("core/kit/src/util".to_string())
        );
        for import in ["kit/four", "kit/four/src/entry"] {
            assert_eq!(resolve_workspace_import(import, &ws), None, "{import}");
        }
        assert!(read.truncated, "the load says it stopped");
    }

    /// A load whose every ohpm name the budget refused still finds their
    /// folders: four nameless member manifests of 1 MiB under `packages/*`
    /// take the steps a small ohpm manifest's probe still fits in, so
    /// `data1` is a member when its manifest is small, and when it is
    /// 1,024,000 bytes its read is refused, which leaves the load no member
    /// whose imports resolve but `data1`'s folder.
    #[test]
    fn a_load_whose_every_ohpm_name_is_refused_keeps_their_folders() {
        let root = temp_dir("ohpm-main-refused-only");
        write(
            &root,
            "package.json",
            "{\"name\":\"root\",\"workspaces\":[\"packages/*\"]}",
        );
        for index in 1..=4 {
            write(
                &root,
                &format!("packages/p{index}/package.json"),
                &padded_ohpm_manifest("index.js", 1 << 20),
            );
        }
        write(
            &root,
            "feature/goods/oh-package.json5",
            "{ \"name\": \"goods\", \"dependencies\": { \"data1\": \"file:../../core/data1\" } }",
        );
        write(
            &root,
            "core/data1/oh-package.json5",
            "{ \"name\": \"data1\", \"main\": \"src/entry.ets\" }",
        );
        let small = read_workspace(&root.to_string_lossy());
        write(
            &root,
            "core/data1/oh-package.json5",
            &padded_ohpm_manifest("src/entry.ets", 1_024_000),
        );
        let large = read_workspace(&root.to_string_lossy());
        std::fs::remove_dir_all(&root).ok();
        let members = small.packages.expect("the small manifest's member");
        assert_eq!(
            members.by_name.keys().collect::<Vec<_>>(),
            ["data1"],
            "the nameless manifests name no member"
        );
        assert!(small.truncated, "the fourth manifest's read is refused");
        let ws = large.packages.expect("the refused name's folder");
        assert!(ws.by_name.is_empty(), "{ws:?}");
        assert_eq!(
            ws.member_dirs().collect::<Vec<_>>(),
            ["core/data1"],
            "{ws:?}"
        );
        assert_eq!(resolve_workspace_import("data1", &ws), None);
        assert!(large.truncated, "the load says it stopped");
    }
}
