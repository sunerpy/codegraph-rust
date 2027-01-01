//! Git-stamped fast path for pending status (upstream #1829 / #1878).
//!
//! `status` reports the work the next whole-tree sync would do. The reference
//! answer is the full inventory: scan, stat every file, hash on a stat
//! mismatch. That costs a walk of the whole tree, so a full build or full sync
//! also records, under [`GIT_PENDING_KEY`], the commit it started at and every
//! path that may differ from that commit: the paths git reported dirty around
//! the build, rows whose stat moved while it ran, paths a fresh scan and the
//! database disagree on, and rows that commit does not hold. Git lists an
//! ignored path only while it exists, so a file git ignores but the scan keeps
//! (one under a nested `.gitignore`, say), deleted after it was indexed, is
//! named by the record alone. Incremental syncs add the paths they are handed.
//!
//! The fast path then asks git for the candidates — what changed between the
//! recorded commit and HEAD, plus what `git status` reports now — and
//! classifies only those, plus the recorded paths, exactly as the full
//! inventory would. Git supplies candidates, never the verdict. It declines,
//! leaving the full inventory to answer, whenever git might not see a change:
//!
//! - there is no record, or its scope fingerprint differs from now;
//! - the index was built through symlinks, or the repository has submodules.
//!   A symlink in the project that leads to a linked worktree counts too,
//!   though the scan leaves it out as it leaves the worktree, without walking
//!   it: the record lists it among those folders, and a link on the way to
//!   one declines;
//! - the repository is a partial clone, where git fetches an object it lacks,
//!   running programs the repository names;
//! - git is missing, slow (10 s, until it exits and its output ends), loud
//!   (64 MiB), or has no HEAD;
//! - the work tree and prefix git reports are not the project's folder: a
//!   line break in a folder's name splits the paths `git rev-parse` prints
//!   one per line, and `core.worktree` can name another folder;
//! - git writes anything on stderr while it walks the work tree (`git status`,
//!   the listing of ignored paths): it says there what it could not read, such
//!   as the files of a folder that lost its search bit, exits 0 and leaves them
//!   out. Only these two read stderr; every other git command sends it to the
//!   null device;
//! - the recorded commit is no longer in the repository;
//! - the repository ignores the project's own folder (upstream #2932): git
//!   lists nothing inside it;
//! - the sparse checkout differs from the one the record was made under
//!   (upstream #3177): a widening brings files in without a skip-worktree
//!   entry, a status line or a commit;
//! - an entry under the project hid its working-tree state (`skip-worktree`,
//!   `assume-unchanged`) when the record was made: a file a sparse checkout
//!   left out, or one git did not compare, can come back equal to the index
//!   with no status line or commit, so only a full sync that finds no such
//!   entry makes a record the fast path takes;
//! - an untracked nested repository, a directory or symlink candidate, an
//!   `assume-unchanged` or `skip-worktree` entry, or an ignored path the scan
//!   would keep;
//! - git may call changed bytes clean: `core.autocrlf`, any gitattributes
//!   source, or a case-insensitive or Unicode-precomposing name match;
//! - a Shopify theme marker among the candidates, one git may hide (an
//!   ignored marker, or an ignored `config/` or `layout/` beside a theme's
//!   JSON folders), or a theme the index records whose markers are all gone:
//!   a marker's coming or going makes the theme's unchanged JSON templates
//!   source or not (W4-LIQ-01);
//! - a folder's `.git` pointer came or went, making it a linked worktree the
//!   scan leaves out or one no more: a folder on the way to an indexed file
//!   is now one, one the record's scan left out is still there and is no
//!   longer one, or a `.git` below the root is among the candidates. Git
//!   never lists a path named `.git`, so the folder's unchanged files have no
//!   candidate; an incremental sync handed the `.git` keeps or drops them but
//!   records no folder, so its path stays in the record until a full sync.
//!
//! A full build or full sync in a partial clone, or where git may call changed
//! bytes clean, records nothing and runs no `git status`, which would run the
//! clean filters attributes name; one in a repository with submodules records
//! them without running it. Every git starts through
//! [`crate::git::git_command`], which turns fsmonitor hooks and lazy fetches
//! off.
//!
//! One change is known to get past it. A file that became unreadable with
//! its size and modification time unchanged is a candidate only when git
//! lists its mode change, which git misses under `core.trustctime=false` and
//! can miss within the second of the change time it recorded for the file.
//! The next sync still records it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Result;
use codegraph_core::IndexPaths;
use codegraph_core::index_paths::physical_identity_of;
use codegraph_core::node_id::hash_content;
use codegraph_core::project_path::is_stored_form;
use codegraph_core::source_file::{CONFIG_READ_LIMIT, read_regular_file_nofollow};
use codegraph_extract::ExtractOptions;
use codegraph_extract::engine::{Membership, scan_membership, scan_project_with_stats};
use codegraph_store::{CURRENT_EXTRACTION_VERSION, Store};
use serde::{Deserialize, Serialize};

use crate::sync::{
    PendingChange, PendingChanges, modified_millis, tracked_change, untracked_is_added,
};

/// `project_metadata` key holding the git record (one JSON value, so it can
/// never be read half-written).
pub const GIT_PENDING_KEY: &str = "git_pending_state";

/// 2 adds the sparse checkout and the hidden entries, 3 the stored rows the
/// recorded commit does not hold to `dirty`, 4 the folders the scan left out
/// as linked worktrees; a record of another version, or one missing a field,
/// proves nothing.
const RECORD_VERSION: u32 = 4;
pub(crate) const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_MAX_STDOUT: u64 = 64 * 1024 * 1024;
/// How much of git's stderr is kept for the log; the rest is read and dropped,
/// so git never waits on a full pipe.
const GIT_STDERR_KEPT: u64 = 64 * 1024;

/// Which computation answered a pending-changes query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingSource {
    GitFastPath,
    FullInventory,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    v: u32,
    commit: String,
    /// Project-relative paths that are always re-classified.
    dirty: Vec<String>,
    scope: String,
    links: bool,
    submodules: bool,
    /// The sparse checkout the build started from ([`sparse_checkout_stamp`]).
    sparse: String,
    /// Whether an entry under the project hid its working-tree state
    /// (`skip-worktree`, `assume-unchanged`) when the build started. Such a
    /// file can come back equal to the index with no status line or commit
    /// (git 2.36 and later drop the skip-worktree bit of a file they find in
    /// the work tree), so the record proves nothing about it.
    hidden: bool,
    /// The folders the record's scan left out as linked worktrees nested in
    /// the project
    /// ([`codegraph_extract::engine::ScanProjectResult::linked_worktrees`]),
    /// sorted.
    worktrees: Vec<String>,
}

/// A stable identity of everything that decides scan membership. A record
/// made under another scope (config, extension overrides, root `.gitignore`,
/// `.git/info/exclude`, index root, extraction rules, binary) proves nothing
/// about this one.
pub fn scope_fingerprint(root: &Path, options: &ExtractOptions) -> String {
    let gitignore = codegraph_extract::engine::read_root_gitignore(root).unwrap_or_default();
    let repository_exclude =
        codegraph_extract::engine::read_repository_exclude(root).unwrap_or_default();
    let reserved =
        IndexPaths::reserved_index_roots(root, std::env::var("CODEGRAPH_DIR").ok().as_deref());
    let identity = serde_json::json!({
        "ignore_dirs": options.ignore_dirs,
        "ignore_paths": options.ignore_paths,
        "include": options.include,
        "exclude": options.exclude,
        "max_file_size": options.max_file_size,
        "extensions": options
            .extensions
            .entries()
            .map(|(extension, language)| (extension.to_string(), format!("{language:?}")))
            .collect::<Vec<_>>(),
        "gitignore": hash_content(&String::from_utf8_lossy(&gitignore)),
        "repository_exclude": hash_content(&repository_exclude),
        "reserved": reserved
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        "extraction_version": CURRENT_EXTRACTION_VERSION,
        "version": env!("CARGO_PKG_VERSION"),
    });
    hash_content(&identity.to_string())
}

/// Run `git <args>` in `root`, started by [`crate::git::git_command`]. `None`
/// on any failure, a timeout, or output over the cap.
fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let run = run_git(root, args, Warnings::Discard)?;
    run.status.success().then_some(run.stdout)
}

/// [`git`] for a command that walks the work tree. Git reports a path it
/// cannot read there (a file in a folder that lost its search bit, say) on
/// stderr, exits 0 and leaves the path out, so anything on stderr fails the
/// command too. The text is not read for meaning: git translates it and words
/// it differently from one version to the next.
fn git_walk(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let run = run_git(root, args, Warnings::Read)?;
    if let Some(first_line) = run.stderr {
        tracing::debug!(
            command = args.first().copied().unwrap_or_default(),
            first_line = ?first_line,
            "git wrote on stderr while walking the work tree; the full inventory answers"
        );
        return None;
    }
    run.status.success().then_some(run.stdout)
}

/// What [`run_git`] does with git's stderr.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Warnings {
    /// Read it to the end within git's deadline and keep its first line: a
    /// command that walks the work tree reports there what it could not read.
    Read,
    /// Send it to the null device, as nothing reads it: a process git leaves
    /// behind holding it open then delays nothing.
    Discard,
}

/// What a git run that finished in time left.
struct GitRun {
    status: ExitStatus,
    stdout: Vec<u8>,
    /// The first line git wrote on stderr, when it wrote anything there and
    /// [`Warnings::Read`] asked for it; `None` otherwise.
    stderr: Option<String>,
}

/// [`git`] with the exit status and, under [`Warnings::Read`], stderr, for a
/// command whose failing status is an answer. `None` when git cannot start,
/// has not exited with the output it is read for ended by the timeout, or
/// writes more than the cap on stdout.
fn run_git(root: &Path, args: &[&str], on_stderr: Warnings) -> Option<GitRun> {
    let stderr_to = match on_stderr {
        Warnings::Read => Stdio::piped(),
        Warnings::Discard => Stdio::null(),
    };
    let mut command = crate::git::git_command(root);
    command.args(args).stdout(Stdio::piped()).stderr(stderr_to);
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take();
    let (output_sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = stdout
            .take(GIT_MAX_STDOUT + 1)
            .read_to_end(&mut out)
            .ok()
            .map(|_| out);
        let _ = output_sender.send(read);
    });
    // Read alongside stdout: a git that fills the stderr pipe stops until
    // someone reads it.
    let (warnings_sender, warnings) = mpsc::channel();
    if let Some(stderr) = stderr {
        std::thread::spawn(move || {
            let _ = warnings_sender.send(drain_stderr(stderr));
        });
    } else {
        let _ = warnings_sender.send(None);
    }
    let deadline = Instant::now() + test_hooks::git_timeout(GIT_TIMEOUT);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    // A pipe ends once every process holding it closes it, and one git leaves
    // behind (a hook, a wrapper's background job) may hold it for good: the
    // wait shares git's deadline, and a reader still blocked then is left to
    // finish on its own.
    let left = || deadline.saturating_duration_since(Instant::now());
    let out = output.recv_timeout(left()).ok()??;
    let stderr = match warnings.recv_timeout(left()) {
        Ok(stderr) => stderr,
        // A reader that panicked counts as a warning, as an unread one would.
        Err(RecvTimeoutError::Disconnected) => Some(String::new()),
        Err(RecvTimeoutError::Timeout) => return None,
    };
    (out.len() as u64 <= GIT_MAX_STDOUT).then_some(GitRun {
        status,
        stdout: out,
        stderr,
    })
}

/// Read git's stderr to the end, keeping [`GIT_STDERR_KEPT`] bytes: the first
/// line when git wrote anything, `None` when it wrote nothing. A read that
/// fails counts as something written.
fn drain_stderr(mut stderr: impl std::io::Read) -> Option<String> {
    let mut kept = Vec::new();
    let read = (&mut stderr)
        .take(GIT_STDERR_KEPT)
        .read_to_end(&mut kept)
        .and_then(|_| std::io::copy(&mut stderr, &mut std::io::sink()));
    match read {
        Ok(0) if kept.is_empty() => None,
        Ok(_) => {
            let line = kept.split(|byte| *byte == b'\n').next().unwrap_or_default();
            Some(
                String::from_utf8_lossy(line)
                    .trim_end_matches('\r')
                    .to_string(),
            )
        }
        Err(_) => Some(String::new()),
    }
}

/// HEAD and the project's prefix inside its work tree.
struct Repo {
    head: String,
    /// The project root relative to the work tree, with a trailing `/`, or
    /// empty at the top level.
    prefix: String,
    toplevel: String,
    /// The repository's common git directory (holding `info/attributes`).
    common_dir: PathBuf,
    /// This worktree's sparse-checkout patterns file, there or not: a linked
    /// worktree keeps its own in its own git directory, not the common one.
    sparse_checkout: PathBuf,
}

impl Repo {
    /// `None` when git fails, when its output is not exactly the fields
    /// asked for ([`rev_parse_fields`]), or when the work tree and prefix it
    /// reports are not `root` ([`names_root`]): every path below is then
    /// read from somewhere else, and an attributes file that marks a clean
    /// filter could go unseen.
    fn read(root: &Path) -> Option<Self> {
        let out = git(
            root,
            &[
                "rev-parse",
                "HEAD",
                "--show-prefix",
                "--show-toplevel",
                "--git-common-dir",
                "--git-path",
                "info/sparse-checkout",
            ],
        )?;
        let text = String::from_utf8(out).ok()?;
        let [head, prefix, toplevel, common_dir, sparse_checkout] = rev_parse_fields(&text)?;
        let head = head.trim();
        if head.is_empty() || !names_root(root, toplevel, prefix) {
            return None;
        }
        Some(Self {
            head: head.to_string(),
            prefix: prefix.to_string(),
            toplevel: toplevel.to_string(),
            // Both printed relative to the working directory unless they lie
            // elsewhere.
            common_dir: root.join(common_dir),
            sparse_checkout: root.join(sparse_checkout),
        })
    }

    /// A repo-root-relative git path as a project-relative one; `None` when it
    /// lies outside the project.
    fn rebase(&self, path: &str) -> Option<String> {
        path.strip_prefix(self.prefix.as_str())
            .filter(|rest| !rest.is_empty())
            .map(str::to_string)
    }
}

/// The five lines of the `git rev-parse` output [`Repo::read`] asks for:
/// HEAD, the prefix, the work-tree root, the common git directory and the
/// sparse-checkout file. Git prints each path exactly as its folders are
/// named, so a line break in a name adds a line and a carriage return at
/// the end of one is part of it: the text is split at `\n` alone, and
/// anything but five lines, each ended by `\n`, is `None`.
fn rev_parse_fields(text: &str) -> Option<[&str; 5]> {
    text.strip_suffix('\n')?
        .split('\n')
        .collect::<Vec<_>>()
        .try_into()
        .ok()
}

/// Whether the work-tree root `toplevel` with `prefix` below it, as
/// `git rev-parse` reports them, is `root`, the folder git ran in. They are
/// compared by physical identity ([`physical_identity_of`]: device and inode
/// on Unix, volume serial number and file id on Windows), so a link, another
/// spelling or git's forward slashes on Windows still name `root`, and a
/// path that cannot be read names nothing. A work tree configured elsewhere
/// (`core.worktree`) is another folder, whose status says nothing about the
/// project.
fn names_root(root: &Path, toplevel: &str, prefix: &str) -> bool {
    match (
        physical_identity_of(&Path::new(toplevel).join(prefix)),
        physical_identity_of(root),
    ) {
        (Some(reported), Some(root)) => reported == root,
        _ => false,
    }
}

fn nul_fields(out: &[u8]) -> impl Iterator<Item = String> + '_ {
    out.split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
        .map(|field| String::from_utf8_lossy(field).into_owned())
}

/// Project-relative paths `git status` reports. An untracked directory entry
/// (an embedded repository `-uall` cannot expand) keeps its trailing `/`.
/// `None` when git fails or writes on stderr ([`git_walk`]).
fn status_paths(root: &Path, repo: &Repo) -> Option<BTreeSet<String>> {
    let out = git_walk(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "-uall",
            "--ignore-submodules=none",
            "--",
            ".",
        ],
    )?;
    let mut paths = BTreeSet::new();
    for entry in nul_fields(&out) {
        let path = entry.get(3..)?;
        if let Some(relative) = repo.rebase(path) {
            paths.insert(relative);
        }
    }
    Some(paths)
}

/// Project-relative paths that differ between `commit` and HEAD. A name-only
/// diff runs no external diff or textconv program; the switches keep it so
/// should the output ever change.
fn committed_paths(root: &Path, repo: &Repo, commit: &str) -> Option<BTreeSet<String>> {
    let out = git(
        root,
        &[
            "diff",
            "--name-status",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            "-z",
            "--ignore-submodules=none",
            commit,
            "HEAD",
            "--",
            ".",
        ],
    )?;
    let fields = nul_fields(&out).collect::<Vec<_>>();
    let mut paths = BTreeSet::new();
    for pair in fields.chunks(2) {
        let [_, path] = pair else {
            return None;
        };
        if let Some(relative) = repo.rebase(path) {
            paths.insert(relative);
        }
    }
    Some(paths)
}

/// The config values git uses, keys lowercased, values trimmed and
/// lowercased. `None` when git fails.
fn effective_config(root: &Path) -> Option<BTreeMap<String, String>> {
    let config = git(root, &["config", "--list", "-z"])?;
    // `--list` prints every scope in precedence order (system, global, local,
    // worktree), so the last value of a key is the one git uses.
    let mut effective = BTreeMap::new();
    for entry in nul_fields(&config) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry.as_str(), ""));
        effective.insert(key.to_ascii_lowercase(), value.trim().to_ascii_lowercase());
    }
    Some(effective)
}

/// Whether the repository ignores the project's own folder, as a root
/// `.gitignore` naming `app/` ignores a project in `app/` (upstream #2932):
/// git then lists nothing inside it, so no change there is a candidate. A
/// folder that holds a tracked file is not ignored; git lists each ignored
/// path beside it that exists, which [`ignores_scanned_path`] judges, and a
/// deleted one nowhere, so the record names its row, which the recorded
/// commit does not hold. Asked only below the work-tree root, which no rule
/// ignores. `None` when git fails.
fn project_folder_ignored(root: &Path) -> Option<bool> {
    let run = run_git(root, &["check-ignore", "-q", "--", "."], Warnings::Discard)?;
    match run.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// The sparse checkout git applies to this worktree, as a stamp to compare:
/// its patterns file and the switches `core.sparseCheckout` and
/// `core.sparseCheckoutCone`, since `git sparse-checkout disable` leaves the
/// patterns as they were. A widening brings files in with no skip-worktree
/// entry left, no status line and no commit (upstream #3177), so a record made
/// under another checkout proves nothing. `None` when the patterns file is
/// there but no regular file (a link is not followed), unreadable, or over
/// [`CONFIG_READ_LIMIT`].
fn sparse_checkout_stamp(repo: &Repo, config: &BTreeMap<String, String>) -> Option<String> {
    let patterns = match read_regular_file_nofollow(&repo.sparse_checkout, CONFIG_READ_LIMIT) {
        // Escaped, so no two contents share a digest.
        Ok(bytes) => Some(hash_content(&bytes.escape_ascii().to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    let stamp = serde_json::json!({
        "patterns": patterns,
        "sparse_checkout": config.get("core.sparsecheckout"),
        "cone": config.get("core.sparsecheckoutcone"),
    });
    Some(hash_content(&stamp.to_string()))
}

/// Whether a lowercased config value is true, as git reads a boolean.
fn truthy(value: &str) -> bool {
    value.is_empty() || matches!(value, "true" | "yes" | "on" | "1")
}

/// Whether git may fetch an object the repository lacks, running programs
/// the repository names (the remote's upload-pack program, an ssh command):
/// a partial clone, which `extensions.partialClone` (any value) or a true
/// `remote.<name>.promisor` makes. Git 2.45 and later fetch nothing under
/// `GIT_NO_LAZY_FETCH`, which [`crate::git::git_command`] sets; older git
/// does, so no command that reads objects runs here.
fn lazy_fetch_possible(config: &BTreeMap<String, String>) -> bool {
    config.iter().any(|(key, value)| {
        key == "extensions.partialclone"
            || (key.starts_with("remote.") && key.ends_with(".promisor") && truthy(value))
    })
}

/// Whether git compares content after a conversion, or matches names in a
/// way, that can make it call a path clean although its bytes (or its exact
/// name) differ from what was indexed: `core.autocrlf`, any gitattributes
/// source (`text`, `eol`, `filter` such as LFS, `ident`, encodings), a
/// case-insensitive or Unicode-precomposing name match. A filter is also a
/// program the repository names, which `git status` runs, so a full build
/// that finds any of these runs no `git status` either. `None` when git
/// fails.
///
/// The attributes git reads come from the system, global and
/// `info/attributes` files, `attr.tree` (any value: git 2.43 and later read
/// the attributes from that tree), and every `.gitattributes` in the work
/// tree, ignored or not, in a folder that holds a tracked file or one below
/// it, and every one in git's index, which git reads where the work tree no
/// longer has it. A tracked path whose name is not UTF-8 counts too, as its
/// folder cannot be named here ([`IndexFlags::lossy_paths`]).
fn conversion_risk(
    root: &Path,
    repo: &Repo,
    config: &BTreeMap<String, String>,
    flags: &IndexFlags,
) -> Option<bool> {
    if flags.lossy_paths {
        return Some(true);
    }
    for (key, value) in config {
        let falsy = matches!(value.as_str(), "false" | "no" | "off" | "0");
        let risky = match key.as_str() {
            "core.autocrlf" => !falsy,
            "core.ignorecase" | "core.precomposeunicode" => truthy(value),
            "core.attributesfile" => !value.is_empty(),
            "attr.tree" => true,
            _ => false,
        };
        if risky {
            return Some(true);
        }
    }
    // The system (`$(prefix)/etc/gitattributes`) and global (`core.attributesFile`,
    // else the XDG default) attributes files, exactly as git resolves them.
    // `GIT_ATTR_NOSYSTEM` switches the system file off, as it does for git.
    let system_disabled = std::env::var_os("GIT_ATTR_NOSYSTEM")
        .is_some_and(|value| !matches!(value.to_str(), Some("" | "0" | "false" | "no" | "off")));
    if !system_disabled && attributes_file_applies(root, "GIT_ATTR_SYSTEM") {
        return Some(true);
    }
    if attributes_file_applies(root, "GIT_ATTR_GLOBAL")
        || repo.common_dir.join("info").join("attributes").exists()
        || ancestor_attributes_exist(repo)
    {
        return Some(true);
    }
    // `--cached` lists a `.gitattributes` the work tree no longer has, whose
    // index copy git still reads. The glob is rooted at the project; one in a
    // folder above it is asked about by its own path.
    let above = ancestor_attributes_pathspecs(&repo.prefix);
    let mut args = vec![
        "ls-files",
        "--full-name",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
        "--",
        ":(glob)**/.gitattributes",
    ];
    args.extend(above.iter().map(String::as_str));
    let attributes = git(root, &args)?;
    if nul_fields(&attributes).next().is_some() {
        return Some(true);
    }
    // The query leaves out what git ignores, but `git status` reads an
    // ignored `.gitattributes` beside a tracked file it compares; one in a
    // folder with nothing tracked (a package's own, under `node_modules/`)
    // applies to nothing git compares.
    let top = Path::new(&repo.toplevel);
    Some(flags.dirs.iter().any(|dir| {
        let file = dir
            .split('/')
            .filter(|segment| !segment.is_empty())
            .fold(top.to_path_buf(), |path, segment| path.join(segment))
            .join(".gitattributes");
        match fs::symlink_metadata(file) {
            Ok(_) => true,
            Err(error) => !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ),
        }
    }))
}

/// Whether a `.gitattributes` sits in a directory between the work-tree root
/// and the project root: git applies it to the project's files, and the
/// `ls-files` query, which names it, leaves it out when git ignores it. The
/// project root itself and everything below are covered by that query.
fn ancestor_attributes_exist(repo: &Repo) -> bool {
    let top = Path::new(&repo.toplevel);
    let segments = repo
        .prefix
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (0..segments.len()).any(|depth| {
        segments[..depth]
            .iter()
            .fold(top.to_path_buf(), |dir, segment| dir.join(segment))
            .join(".gitattributes")
            .exists()
    })
}

/// A pathspec naming the `.gitattributes` of each folder above the project
/// whose work-tree prefix is `prefix` (`a/b/`, or empty at the top level),
/// the work-tree root included: `:(top,literal).gitattributes`,
/// `:(top,literal)a/.gitattributes`.
fn ancestor_attributes_pathspecs(prefix: &str) -> Vec<String> {
    let segments = prefix
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    (0..segments.len())
        .map(|depth| {
            let folder = segments[..depth]
                .iter()
                .map(|segment| format!("{segment}/"))
                .collect::<String>();
            format!(":(top,literal){folder}.gitattributes")
        })
        .collect()
}

/// Whether the attributes file git names for `var` (`GIT_ATTR_SYSTEM`,
/// `GIT_ATTR_GLOBAL`, git 2.42+) exists. A git that cannot say counts as one
/// that applies it.
fn attributes_file_applies(root: &Path, var: &str) -> bool {
    let Some(out) = git(root, &["var", var]) else {
        return true;
    };
    let text = String::from_utf8_lossy(&out);
    let path = text.trim_end_matches(['\r', '\n']);
    !path.is_empty() && Path::new(path).exists()
}

/// What the index file says that `git status` cannot: a gitlink (submodule),
/// or an entry marked `assume-unchanged` or `skip-worktree`, whose working-tree
/// changes git hides; and where git reads attributes from for the entries
/// under the project.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct IndexFlags {
    submodules: bool,
    hidden_changes: bool,
    /// The folder of every entry under the project and each folder above it,
    /// relative to the work-tree root with `/`, which is `""`: where a
    /// `.gitattributes` applies to an entry.
    dirs: BTreeSet<String>,
    /// Whether an entry's name is not UTF-8: read with replacement characters
    /// it names another folder, so [`IndexFlags::dirs`] misses its own. Only
    /// Unix has such names; git on Windows writes UTF-8.
    lossy_paths: bool,
}

fn index_flags(root: &Path, repo: &Repo) -> Option<IndexFlags> {
    let out = git(
        root,
        &["ls-files", "-s", "-v", "-z", "--full-name", "--", "."],
    )?;
    parse_index_flags(&out, Path::new(&repo.toplevel).join(".gitmodules").exists())
}

/// [`IndexFlags`] from the output of `git ls-files -s -v -z --full-name`,
/// with `gitmodules` saying whether the work tree has a `.gitmodules`.
fn parse_index_flags(out: &[u8], gitmodules: bool) -> Option<IndexFlags> {
    let mut flags = IndexFlags {
        submodules: gitmodules,
        ..IndexFlags::default()
    };
    for field in out
        .split(|byte| *byte == 0)
        .filter(|field| !field.is_empty())
    {
        let exact = std::str::from_utf8(field).is_ok();
        flags.lossy_paths |= !exact;
        let entry = String::from_utf8_lossy(field);
        // `<tag> <mode> <object> <stage>\t<path>`.
        let mut fields = entry.split(' ');
        let tag = fields.next()?;
        let mode = fields.next()?;
        flags.submodules |= mode == "160000";
        flags.hidden_changes |= tag == "S" || tag.chars().all(|c| c.is_ascii_lowercase());
        let (_, path) = entry.split_once('\t')?;
        if exact {
            let mut below = path;
            while let Some((dir, _)) = below.rsplit_once('/') {
                // Its own folders above are in already.
                if !flags.dirs.insert(dir.to_string()) {
                    break;
                }
                below = dir;
            }
            flags.dirs.insert(String::new());
        }
    }
    Some(flags)
}

/// Whether a candidate is a `project.godot` while the default `ignore_dirs`
/// reads `addons` by it: its coming or going moves the unchanged files of
/// the `addons/` beside it in or out of scope (OD-B17).
fn moves_godot_addons(options: &ExtractOptions, candidates: &BTreeSet<String>) -> bool {
    codegraph_core::config::is_default_ignore_dirs(&options.ignore_dirs)
        && candidates
            .iter()
            .any(|path| path.rsplit('/').next() == Some(codegraph_core::config::GODOT_PROJECT_FILE))
}

/// Whether a candidate is a `.git` below the root. Git never lists one, so
/// it comes from the record: an incremental sync was handed it, and may have
/// moved the files of the folder holding it out of or into scope, while only
/// a full sync records the folder the scan leaves out as a linked worktree.
/// The pointer's later change then has no other candidate. The record keeps
/// the path until the next full sync, which records the folder.
fn moves_a_nested_worktree_pointer(candidates: &BTreeSet<String>) -> bool {
    candidates.iter().any(|path| path.ends_with("/.git"))
}

/// What one entry under the project is, read without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// A real directory.
    Folder,
    /// Nothing there, or a file: nothing can lie below it.
    Missing,
    /// A link, which is not followed.
    Link,
}

/// [`Entry`] for `path`; an error other than a missing entry is returned.
fn entry_at(path: &Path) -> std::io::Result<Entry> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Ok(Entry::Link),
        Ok(metadata) if metadata.is_dir() => Ok(Entry::Folder),
        Ok(_) => Ok(Entry::Missing),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Entry::Missing)
        }
        Err(error) => Err(error),
    }
}

/// [`Entry`] for the project-relative folder `dir`, read entry by entry from
/// the root: the first that is not a real directory answers.
fn folder_at(root: &Path, dir: &str) -> std::io::Result<Entry> {
    let mut path = root.to_path_buf();
    for name in dir.split('/') {
        path.push(name);
        match entry_at(&path)? {
            Entry::Folder => {}
            other => return Ok(other),
        }
    }
    Ok(Entry::Folder)
}

/// Whether a `.git` pointer may have come or gone since the record, making a
/// folder a linked worktree the scan leaves out
/// ([`codegraph_core::config::is_linked_worktree_dir`]) or one no more. Git
/// never lists a path named `.git`, and the folder's files may be unchanged
/// and tracked, so no candidate names them. Read only from the root down
/// through real directories, never through a link, and only at stored-form
/// paths, so nothing outside the project is probed:
///
/// - a folder the record's scan left out must still be one, or be gone with
///   all it held; a link on its way, a name that is not in stored form, or
///   an entry that cannot be read declines;
/// - no real directory on the way to a stored row may be one now. Below a
///   link or a missing entry nothing is read: a stored row there is gone or
///   behind a link, which git or the record names and the fast path then
///   classifies or declines. An entry that cannot be read declines.
///
/// Two `lstat`s a folder: the folder's own and its `.git`'s.
fn a_worktree_pointer_moved(root: &Path, store: &Store, recorded: &[String]) -> Result<bool> {
    Ok(a_recorded_worktree_changed(root, recorded)
        || stored_rows_reach_a_worktree(root, store.file_paths()?))
}

/// Whether a folder of `recorded` (relative to `root`) is still there and no
/// longer a linked worktree, has a link on its way, is not in stored form, or
/// cannot be read. One that is gone, with all it held, changes nothing.
fn a_recorded_worktree_changed(root: &Path, recorded: &[String]) -> bool {
    recorded.iter().any(|dir| {
        !is_stored_form(dir)
            || match folder_at(root, dir) {
                Ok(Entry::Missing) => false,
                Ok(Entry::Folder) => {
                    !codegraph_core::config::is_linked_worktree_dir(&root.join(dir), dir)
                }
                Ok(Entry::Link) | Err(_) => true,
            }
    })
}

/// Whether a real directory on the way to one of the `stored` rows (each
/// relative to `root`; one not in stored form is skipped) is a linked
/// worktree, or one of them cannot be read. A folder is read once, after its
/// parent (a parent sorts before its children), and nothing below a link or
/// a missing entry is read.
fn stored_rows_reach_a_worktree(root: &Path, stored: impl IntoIterator<Item = String>) -> bool {
    let mut folders = BTreeSet::new();
    for path in stored {
        if !is_stored_form(&path) {
            continue;
        }
        let mut end = 0;
        while let Some(at) = path[end..].find('/') {
            end += at;
            folders.insert(path[..end].to_string());
            end += 1;
        }
    }
    let mut unread = BTreeSet::<&str>::new();
    for dir in &folders {
        if dir
            .rsplit_once('/')
            .is_some_and(|(parent, _)| unread.contains(parent))
        {
            unread.insert(dir);
            continue;
        }
        match entry_at(&root.join(dir)) {
            Ok(Entry::Folder) => {
                if codegraph_core::config::is_linked_worktree_dir(&root.join(dir), dir) {
                    return true;
                }
            }
            Ok(Entry::Missing | Entry::Link) => {
                unread.insert(dir);
            }
            Err(_) => return true,
        }
    }
    false
}

/// The project-relative paths of the files under the project in the commit
/// [`Repo::read`] found at HEAD, the one a record names. A commit never
/// changes, so this holds however HEAD and git's index move while a build
/// reads the rest of git's state. `None` when git fails.
fn head_tree_paths(root: &Path, repo: &Repo) -> Option<BTreeSet<String>> {
    let out = git(
        root,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--full-name",
            "--name-only",
            &repo.head,
            "--",
            ".",
        ],
    )?;
    Some(
        nul_fields(&out)
            .filter_map(|path| repo.rebase(&path))
            .collect(),
    )
}

/// Whether git ignores a path the scan would keep, or one that may hold a
/// Shopify theme marker (which counts though ignored): a working-tree change
/// there is invisible to `git status`. `None` when git fails or writes on
/// stderr ([`git_walk`]).
fn ignores_scanned_path(root: &Path, repo: &Repo, options: &ExtractOptions) -> Option<bool> {
    let out = git_walk(
        root,
        &[
            "ls-files",
            "--full-name",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "--",
            ".",
        ],
    )?;
    for entry in nul_fields(&out) {
        let Some(relative) = repo.rebase(&entry) else {
            continue;
        };
        // An attributes file applies whether or not git ignores it, and so
        // does a theme marker (W4-LIQ-01).
        if Path::new(&relative).file_name() == Some(std::ffi::OsStr::new(".gitattributes"))
            || crate::shopify_themes::may_hide_a_marker(root, &relative)
        {
            return Some(true);
        }
        let membership = match relative.strip_suffix('/') {
            Some(dir) => scan_membership(root, options, dir, true),
            None => scan_membership(root, options, &relative, false),
        };
        if membership != Membership::Rejected {
            return Some(true);
        }
    }
    Some(false)
}

/// The git state a full build or full sync starts from, captured before it
/// scans or reads a file.
pub struct GitIndexCapture {
    repo: Repo,
    status: BTreeSet<String>,
    /// The project-relative paths of the files in the commit the record names.
    tracked: BTreeSet<String>,
    submodules: bool,
    scope: String,
    sparse: String,
    hidden: bool,
}

impl GitIndexCapture {
    /// `None` outside a git work tree, without a HEAD, when git fails, when
    /// the work tree git reports is not `root`'s ([`Repo::read`]), or when
    /// the sparse checkout cannot be read; such a build then leaves no
    /// record and the fast path stays declined.
    pub fn begin(root: &Path, options: &ExtractOptions) -> Option<Self> {
        let scope = scope_fingerprint(root, options);
        let repo = Repo::read(root)?;
        let config = effective_config(root)?;
        // `git status` and `git ls-tree` read objects, which a partial clone
        // may fetch; `git status` runs the clean filters attributes name.
        // The fast path declines in both cases, so no record is lost.
        if lazy_fetch_possible(&config) {
            return None;
        }
        let flags = index_flags(root, &repo)?;
        if !flags.submodules && conversion_risk(root, &repo, &config, &flags) != Some(false) {
            return None;
        }
        // Read before the scan, so a checkout that changes shape while the
        // build runs leaves a record the fast path declines.
        let sparse = sparse_checkout_stamp(&repo, &config)?;
        // With `--ignore-submodules=none`, `git status` runs `git status` in
        // each submodule, its filters included; a record with submodules is
        // one the fast path declines, so it needs no status.
        let status = if flags.submodules {
            BTreeSet::new()
        } else {
            status_paths(root, &repo)?
        };
        let tracked = head_tree_paths(root, &repo)?;
        let capture = Self {
            repo,
            status,
            tracked,
            submodules: flags.submodules,
            scope,
            sparse,
            hidden: flags.hidden_changes,
        };
        test_hooks::after_git_begin(root);
        Some(capture)
    }

    /// Write the record after every row is written. A scope that changed
    /// while the build ran, a submodule, a partial clone or a conversion risk
    /// that appeared meanwhile (whose programs `git status` could run), or
    /// any git failure, removes the record instead.
    pub fn record(
        self,
        store: &Store,
        root: &Path,
        options: &ExtractOptions,
        links_followed: bool,
    ) -> Result<()> {
        test_hooks::before_git_record(root);
        let after = if scope_fingerprint(root, options) != self.scope {
            None
        } else if self.submodules {
            Some(BTreeSet::new())
        } else {
            self.still_safe(root)
                .then(|| status_paths(root, &self.repo))
                .flatten()
        };
        let Some(after) = after else {
            store.delete_project_metadata(GIT_PENDING_KEY)?;
            return Ok(());
        };
        let mut dirty = self.status;
        dirty.extend(after);
        // A row whose file changed after it was read (and possibly back), a
        // row the recorded commit does not hold, and any path a fresh scan and
        // the database disagree on (a file the first scan missed while it was
        // briefly gone or excluded).
        let stored = store.all_files()?;
        let mut stored_paths = BTreeSet::new();
        for file in stored {
            // A stored row outside the root is never probed (S1f): it counts
            // as changed, as a missing file does.
            let unchanged = is_stored_form(&file.path)
                && fs::metadata(root.join(&file.path)).is_ok_and(|metadata| {
                    file.size == metadata.len() as i64
                        && file.modified_at == modified_millis(&metadata)
                });
            // Once deleted, a file is named by the diff from the recorded
            // commit when that commit or HEAD holds it, and by a status line
            // when the index does. A row the recorded commit does not hold may
            // end up in neither HEAD nor the index (an ignored file the scan
            // keeps, say), so only the record can name it.
            if !unchanged || !self.tracked.contains(&file.path) {
                dirty.insert(file.path.clone());
            }
            stored_paths.insert(file.path);
        }
        let scan = scan_project_with_stats(root, options)?;
        let fresh = scan.files.into_iter().collect::<BTreeSet<_>>();
        dirty.extend(fresh.symmetric_difference(&stored_paths).cloned());
        let record = Record {
            v: RECORD_VERSION,
            commit: self.repo.head,
            dirty: dirty.into_iter().collect(),
            scope: self.scope,
            links: links_followed,
            submodules: self.submodules,
            sparse: self.sparse,
            hidden: self.hidden,
            worktrees: scan.linked_worktrees,
        };
        store.set_project_metadata(GIT_PENDING_KEY, &serde_json::to_string(&record)?)?;
        Ok(())
    }

    /// Whether `git status` may run again as [`GitIndexCapture::begin`] let
    /// it: still no submodule, partial clone or conversion risk.
    fn still_safe(&self, root: &Path) -> bool {
        let Some(config) = effective_config(root) else {
            return false;
        };
        if lazy_fetch_possible(&config) {
            return false;
        }
        index_flags(root, &self.repo).is_some_and(|flags| {
            !flags.submodules && conversion_risk(root, &self.repo, &config, &flags) == Some(false)
        })
    }
}

/// Forget the record before a full sync rewrites rows, so an interrupted sync
/// leaves none rather than a stale one.
pub(crate) fn forget(store: &Store) -> Result<()> {
    store.delete_project_metadata(GIT_PENDING_KEY)?;
    Ok(())
}

/// Before an incremental sync writes a row: keep the record only if it was made
/// under the current scope, with every requested path added to `dirty`.
pub(crate) fn extend_for_incremental(
    store: &Store,
    root: &Path,
    options: &ExtractOptions,
    requested: &BTreeSet<String>,
) -> Result<()> {
    let record = store
        .get_project_metadata(GIT_PENDING_KEY)?
        .and_then(|value| serde_json::from_str::<Record>(&value).ok());
    match record {
        Some(mut record)
            if record.v == RECORD_VERSION && record.scope == scope_fingerprint(root, options) =>
        {
            let mut dirty = record.dirty.into_iter().collect::<BTreeSet<_>>();
            dirty.extend(requested.iter().cloned());
            record.dirty = dirty.into_iter().collect();
            store.set_project_metadata(GIT_PENDING_KEY, &serde_json::to_string(&record)?)?;
        }
        _ => forget(store)?,
    }
    test_hooks::after_incremental_extend(root);
    Ok(())
}

/// The pending changes from git's candidates, or `None` to defer to the full
/// inventory.
pub(crate) fn git_fast_pending(
    root: &Path,
    store: &Store,
    options: &ExtractOptions,
) -> Result<Option<PendingChanges>> {
    let Some(record) = store
        .get_project_metadata(GIT_PENDING_KEY)?
        .and_then(|value| serde_json::from_str::<Record>(&value).ok())
    else {
        return Ok(None);
    };
    if record.v != RECORD_VERSION
        || record.links
        || record.submodules
        || record.hidden
        || record.scope != scope_fingerprint(root, options)
    {
        return Ok(None);
    }
    let Some(repo) = Repo::read(root) else {
        return Ok(None);
    };
    if !repo.prefix.is_empty() && project_folder_ignored(root) != Some(false) {
        return Ok(None);
    }
    // Before `cat-file`, which fetches a commit a partial clone lacks.
    let Some(config) = effective_config(root) else {
        return Ok(None);
    };
    if lazy_fetch_possible(&config) {
        return Ok(None);
    }
    let exists = format!("{}^{{commit}}", record.commit);
    if git(root, &["cat-file", "-e", &exists]).is_none() {
        return Ok(None);
    }
    let Some(flags) = index_flags(root, &repo) else {
        return Ok(None);
    };
    if flags.submodules || flags.hidden_changes {
        return Ok(None);
    }
    if conversion_risk(root, &repo, &config, &flags) != Some(false)
        || sparse_checkout_stamp(&repo, &config).as_deref() != Some(record.sparse.as_str())
    {
        return Ok(None);
    }
    let (Some(status), Some(committed)) = (
        status_paths(root, &repo),
        committed_paths(root, &repo, &record.commit),
    ) else {
        return Ok(None);
    };
    if status.iter().any(|path| path.ends_with('/')) {
        return Ok(None);
    }
    if ignores_scanned_path(root, &repo, options) != Some(false) {
        return Ok(None);
    }

    let mut candidates = status;
    candidates.extend(committed);
    candidates.extend(record.dirty);
    if candidates
        .iter()
        .any(|path| codegraph_extract::embedded::shopify::is_shopify_theme_marker(path))
        || crate::shopify_themes::a_recorded_theme_lost_its_marker(store, root)?
        || moves_godot_addons(options, &candidates)
        || moves_a_nested_worktree_pointer(&candidates)
        || a_worktree_pointer_moved(root, store, &record.worktrees)?
    {
        return Ok(None);
    }
    let mut pending = PendingChanges::default();
    for relative in candidates {
        // A name the scan cannot store is pending nowhere (S1b-4); refuse it
        // before the first probe, so `..` or a rooted git path never reaches
        // the filesystem.
        if !is_stored_form(&relative) {
            tracing::debug!(path = ?relative, "git reports a name the index cannot store exactly");
            continue;
        }
        let full = root.join(&relative);
        if fs::symlink_metadata(&full)
            .is_ok_and(|metadata| metadata.file_type().is_symlink() || metadata.is_dir())
        {
            return Ok(None);
        }
        let membership = scan_membership(root, options, &relative, false);
        if membership == Membership::Unknown {
            return Ok(None);
        }
        let stored = store.file_by_path(&relative)?;
        match (stored, membership) {
            (None, Membership::Admitted) => {
                // As the full inventory decides it: an untracked video clip
                // named `.ts` is not source sync would add, and a file it
                // cannot read is added with the failure recorded.
                if untracked_is_added(&full, &relative, options.max_file_size) {
                    pending.added.push(relative);
                }
            }
            (None, _) => {}
            (Some(_), _) if membership != Membership::Admitted => pending.removed.push(relative),
            (Some(stored), _) => {
                // git lists a file whose mode changed, so a file that became
                // unreadable is a candidate: the inventory's own judgement
                // (an open behind a matching stat, the recorded failure of a
                // file still unreadable) decides it.
                match tracked_change(&full, &relative, &stored, options.max_file_size, false) {
                    Some(PendingChange::Modified) => pending.modified.push(relative),
                    Some(PendingChange::Removed) => pending.removed.push(relative),
                    None => {}
                }
            }
        }
    }
    pending.added.sort();
    pending.modified.sort();
    pending.removed.sort();
    Ok(Some(pending))
}

/// Seams for tests that race or break the writers: hooks right after
/// [`GitIndexCapture::begin`] captures git (before the build scans), right
/// before [`GitIndexCapture::record`] (after every file was read), and right
/// after an incremental sync updated the record (before any row moves). A
/// panicking hook must not poison the next test, so locks tolerate poison.
pub mod test_hooks {
    use std::path::Path;

    #[cfg(feature = "test-hooks")]
    type Hook = Box<dyn Fn(&Path) + Send + Sync>;

    #[cfg(feature = "test-hooks")]
    static AFTER_GIT_BEGIN: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);
    #[cfg(feature = "test-hooks")]
    static BEFORE_GIT_RECORD: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);
    #[cfg(feature = "test-hooks")]
    static AFTER_INCREMENTAL_EXTEND: std::sync::Mutex<Option<Hook>> = std::sync::Mutex::new(None);

    /// Runs once an incremental sync has extended (or forgotten) the record,
    /// before it writes a row.
    #[cfg(feature = "test-hooks")]
    pub fn set_after_incremental_extend(hook: Option<Hook>) {
        *AFTER_INCREMENTAL_EXTEND
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    pub(super) fn after_incremental_extend(root: &Path) {
        #[cfg(feature = "test-hooks")]
        if let Some(hook) = AFTER_INCREMENTAL_EXTEND
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            hook(root);
        }
        let _ = root;
    }

    #[cfg(feature = "test-hooks")]
    pub fn set_after_git_begin(hook: Option<Hook>) {
        *AFTER_GIT_BEGIN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    #[cfg(feature = "test-hooks")]
    pub fn set_before_git_record(hook: Option<Hook>) {
        *BEFORE_GIT_RECORD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    #[cfg(feature = "test-hooks")]
    static GIT_PROGRAM: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);
    /// Held for writing by a unit test that puts a stand-in in git's place,
    /// and for reading by one that runs the real git: every git this crate
    /// starts reads [`git_program`].
    #[cfg(test)]
    pub(crate) static GIT_PROGRAM_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());
    #[cfg(feature = "test-hooks")]
    static GIT_TIMEOUT: std::sync::Mutex<Option<std::time::Duration>> = std::sync::Mutex::new(None);

    /// Run this program instead of `git` (a stand-in that hangs, say).
    #[cfg(feature = "test-hooks")]
    pub fn set_git_program(program: Option<std::path::PathBuf>) {
        *GIT_PROGRAM
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = program;
    }

    /// Give up on git after this long instead of the default.
    #[cfg(feature = "test-hooks")]
    pub fn set_git_timeout(timeout: Option<std::time::Duration>) {
        *GIT_TIMEOUT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = timeout;
    }

    pub(crate) fn git_program() -> std::ffi::OsString {
        #[cfg(feature = "test-hooks")]
        if let Some(program) = GIT_PROGRAM
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            return program.clone().into_os_string();
        }
        "git".into()
    }

    pub(super) fn git_timeout(default: std::time::Duration) -> std::time::Duration {
        #[cfg(feature = "test-hooks")]
        if let Some(timeout) = *GIT_TIMEOUT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
        {
            return timeout;
        }
        default
    }

    pub(super) fn after_git_begin(root: &Path) {
        #[cfg(feature = "test-hooks")]
        if let Some(hook) = AFTER_GIT_BEGIN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            hook(root);
        }
        let _ = root;
    }

    pub(super) fn before_git_record(root: &Path) {
        #[cfg(feature = "test-hooks")]
        if let Some(hook) = BEFORE_GIT_RECORD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            hook(root);
        }
        let _ = root;
    }
}

#[cfg(test)]
mod worktree_pointer_tests {
    use super::*;

    /// A fresh directory for one case, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "cg-worktree-pointer-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// A `.git` file in `dir` naming a linked worktree.
        fn pointer(&self, dir: &str) {
            fs::create_dir_all(self.0.join(dir)).unwrap();
            fs::write(
                self.0.join(dir).join(".git"),
                "gitdir: /elsewhere/.git/worktrees/wt\n",
            )
            .unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn rows(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_string()).collect()
    }

    #[test]
    fn a_pointer_on_the_way_to_a_stored_row_is_found_at_any_depth() {
        let root = Scratch::new("found");
        fs::create_dir_all(root.0.join("src")).unwrap();
        assert!(!stored_rows_reach_a_worktree(
            &root.0,
            rows(&["src/a.ts", "a/b/c/d.ts", "top.ts"])
        ));
        root.pointer("a/b");
        assert!(stored_rows_reach_a_worktree(
            &root.0,
            rows(&["src/a.ts", "a/b/c/d.ts", "top.ts"])
        ));
    }

    /// A row not in stored form is never probed, and nor is a recorded
    /// folder, which declines instead.
    #[test]
    fn a_name_not_in_stored_form_is_not_probed() {
        let root = Scratch::new("stored-form");
        let project = root.0.join("project");
        fs::create_dir_all(&project).unwrap();
        root.pointer("outside");
        assert!(!stored_rows_reach_a_worktree(
            &project,
            rows(&["../outside/a.ts"])
        ));
        assert!(a_recorded_worktree_changed(
            &project,
            &rows(&["../outside"])
        ));
    }

    #[test]
    fn a_recorded_worktree_still_there_or_gone_changes_nothing() {
        let root = Scratch::new("recorded");
        root.pointer("wt");
        assert!(!a_recorded_worktree_changed(
            &root.0,
            &rows(&["wt", "gone/wt"])
        ));
        fs::remove_file(root.0.join("wt/.git")).unwrap();
        assert!(a_recorded_worktree_changed(&root.0, &rows(&["wt"])));
    }

    /// Nothing below a link is read: a pointer behind one is not found, and a
    /// recorded folder behind one declines.
    #[cfg(unix)]
    #[test]
    fn a_link_on_the_way_is_not_followed() {
        let root = Scratch::new("link");
        root.pointer("real/wt");
        std::os::unix::fs::symlink(root.0.join("real"), root.0.join("link")).unwrap();
        assert!(!stored_rows_reach_a_worktree(
            &root.0,
            rows(&["link/wt/a.ts"])
        ));
        assert!(a_recorded_worktree_changed(&root.0, &rows(&["link/wt"])));
        assert!(!a_recorded_worktree_changed(&root.0, &rows(&["real/wt"])));
    }

    /// A folder whose entries cannot be read declines, on the way to a stored
    /// row and to a recorded folder alike.
    #[cfg(unix)]
    #[test]
    fn an_entry_that_cannot_be_read_declines() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = Scratch::new("unreadable");
        root.pointer("locked/wt");
        let locked = root.0.join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::symlink_metadata(locked.join("wt")).is_ok();
        let found = stored_rows_reach_a_worktree(&root.0, rows(&["locked/wt/a.ts"]));
        let changed = a_recorded_worktree_changed(&root.0, &rows(&["locked/wt"]));
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        if readable {
            eprintln!("skipped: this user reads a folder without its search bit");
            return;
        }
        assert!(
            found,
            "an unreadable entry on the way to a stored row declines"
        );
        assert!(
            changed,
            "an unreadable entry on the way to a recorded folder declines"
        );
    }
}

#[cfg(all(test, unix, feature = "test-hooks"))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A stand-in git that answers only what `conversion_risk` asks.
    fn fake_git(dir: &Path, system_attributes: &Path) -> std::path::PathBuf {
        let script = dir.join("git");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in\n    GIT_ATTR_SYSTEM) echo '{}'; exit 0;;\n    GIT_ATTR_GLOBAL) echo '{}'; exit 0;;\n  esac\ndone\nexit 0\n",
                system_attributes.display(),
                dir.join("no-global-attributes").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        wait_until_executable(&script);
        script
    }

    /// Run a just-written executable once, retrying while the kernel reports it busy.
    ///
    /// Another thread of this test binary may fork while the script is still open for writing;
    /// the child holds the inherited descriptor until it execs, and running the script meanwhile
    /// fails with ETXTBSY, which `git` reports as a failed git (main's Coverage job on 81bd7c7).
    /// Once one run succeeds no writer is left, so the test's own runs cannot hit it.
    fn wait_until_executable(script: &Path) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // console-window-guard: test-only, runs a test's own stand-in script.
            match std::process::Command::new(script)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    let _ = child.wait();
                    return;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("cannot run {}: {error}", script.display()),
            }
        }
    }

    #[test]
    fn a_system_attributes_file_is_a_conversion_risk() {
        // The stand-in answers every git, `crate::git`'s too.
        let _stand_in = test_hooks::GIT_PROGRAM_LOCK
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = std::env::temp_dir().join(format!("cg_fake_git_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let system = dir.join("etc-gitattributes");
        let repo = Repo {
            head: "0".repeat(40),
            prefix: String::new(),
            toplevel: dir.to_string_lossy().into_owned(),
            common_dir: dir.join("dot-git"),
            sparse_checkout: dir.join("dot-git").join("info").join("sparse-checkout"),
        };
        test_hooks::set_git_program(Some(fake_git(&dir, &system)));
        let risk = || {
            effective_config(&dir)
                .and_then(|config| conversion_risk(&dir, &repo, &config, &IndexFlags::default()))
        };
        let without = risk();
        fs::write(&system, "* text=auto\n").unwrap();
        let with = risk();
        test_hooks::set_git_program(None);
        fs::remove_dir_all(&dir).ok();
        assert_eq!(without, Some(false), "no attributes anywhere");
        assert_eq!(
            with,
            Some(true),
            "git reads $(prefix)/etc/gitattributes too"
        );
    }

    /// A root `.gitignore` that is a FIFO reads as absent for the scope
    /// fingerprint, without waiting for a writer that never comes.
    #[test]
    fn scope_fingerprint_reads_a_fifo_gitignore_as_absent_without_blocking() {
        let root = std::env::temp_dir().join(format!(
            "cg-scope-fingerprint-fifo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let absent = scope_fingerprint(&root, &ExtractOptions::default());
        let fifo = root.join(".gitignore");
        crate::test_fifo::make_fifo(&fifo);

        let worker_root = root.clone();
        let fingerprint =
            crate::test_fifo::returns_without_blocking("scope_fingerprint", &fifo, move || {
                scope_fingerprint(&worker_root, &ExtractOptions::default())
            });
        assert_eq!(fingerprint, absent);
        fs::remove_dir_all(&root).ok();
    }
}

#[cfg(test)]
mod hardening_tests {
    use super::*;

    fn config(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn a_partial_clone_or_a_promisor_remote_may_fetch() {
        assert!(!lazy_fetch_possible(&config(&[])));
        assert!(!lazy_fetch_possible(&config(&[
            ("remote.origin.url", "/x"),
            ("core.repositoryformatversion", "1"),
        ])));
        for value in ["origin", ""] {
            assert!(lazy_fetch_possible(&config(&[(
                "extensions.partialclone",
                value
            )])));
        }
        for value in ["", "true", "yes", "on", "1"] {
            assert!(
                lazy_fetch_possible(&config(&[("remote.a.b.promisor", value)])),
                "{value:?}"
            );
        }
        for value in ["false", "no", "off", "0"] {
            assert!(
                !lazy_fetch_possible(&config(&[("remote.origin.promisor", value)])),
                "{value:?}"
            );
        }
    }

    #[test]
    fn the_index_flags_name_every_folder_above_an_entry() {
        let out = b"H 100644 aa 0\tsrc/deep/a.ts\0H 100644 bb 0\tsrc/b.ts\0H 100644 cc 0\ttop.ts\0";
        let flags = parse_index_flags(out, false).unwrap();
        assert_eq!(
            flags.dirs.iter().map(String::as_str).collect::<Vec<_>>(),
            ["", "src", "src/deep"]
        );
        assert!(!flags.lossy_paths && !flags.submodules && !flags.hidden_changes);

        let flags = parse_index_flags(b"", false).unwrap();
        assert!(flags.dirs.is_empty(), "no entry, no folder");
    }

    #[test]
    fn a_name_that_is_not_utf8_is_lossy_and_names_no_folder() {
        let out = b"H 100644 aa 0\td\xff/x.ts\0H 160000 bb 0\tsub\0S 100644 cc 0\tok/y.ts\0";
        let flags = parse_index_flags(out, false).unwrap();
        assert!(flags.lossy_paths);
        assert!(flags.submodules, "the gitlink still counts");
        assert!(flags.hidden_changes, "the skip-worktree entry still counts");
        assert_eq!(
            flags.dirs.iter().map(String::as_str).collect::<Vec<_>>(),
            ["", "ok"]
        );
        assert!(parse_index_flags(b"", true).unwrap().submodules);
    }

    #[test]
    fn rev_parse_output_holds_exactly_the_fields_asked_for() {
        assert_eq!(
            rev_parse_fields("h\n\n/w\n.git\n.git/info/sparse-checkout\n"),
            Some(["h", "", "/w", ".git", ".git/info/sparse-checkout"])
        );
        // A carriage return closing a folder's name is part of the path.
        assert_eq!(
            rev_parse_fields("h\napp/\n/w\r\n../.git\n../.git/s\n"),
            Some(["h", "app/", "/w\r", "../.git", "../.git/s"])
        );
        for (case, text) in [
            (
                "a line break in a folder above the project",
                "h\na\nb/app/\n/w\n../../.git\n../../.git/s\n",
            ),
            ("a field missing", "h\n\n/w\n.git\n"),
            ("no closing line break", "h\n\n/w\n.git\n.git/s"),
            ("an empty output", ""),
        ] {
            assert_eq!(rev_parse_fields(text), None, "{case}");
        }
    }

    /// A folder made for one test, removed when it ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "cg_git_pending_unit_{tag}_{}_{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(path.join("app")).unwrap();
            fs::create_dir_all(path.join("other")).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_reported_work_tree_and_prefix_must_be_the_folder_git_ran_in() {
        let scratch = Scratch::new("names_root");
        let top = scratch.0.to_str().expect("a UTF-8 temp path");
        let app = scratch.0.join("app");
        assert!(names_root(&app, top, "app/"));
        assert!(names_root(&scratch.0, top, ""));
        // Git on Windows prints forward slashes; elsewhere this is the same
        // spelling.
        assert!(names_root(&app, &top.replace('\\', "/"), "app/"));
        // Another spelling of the same folder.
        let around = scratch.0.join("other").join("..");
        assert!(names_root(&app, around.to_str().unwrap(), "app/"));
        assert!(!names_root(&app, top, ""), "the work-tree root");
        assert!(!names_root(&app, top, "other/"), "a sibling folder");
        assert!(
            !names_root(&app, top, "gone/"),
            "a folder that is not there"
        );
        let trimmed = top.trim_end_matches(|c| c != '/' && c != '\\');
        assert!(!names_root(&app, trimmed, "app/"), "the folder above");
    }

    #[test]
    fn every_folder_above_the_project_gets_an_attributes_pathspec() {
        assert!(
            ancestor_attributes_pathspecs("").is_empty(),
            "the top level"
        );
        assert_eq!(
            ancestor_attributes_pathspecs("app/"),
            [":(top,literal).gitattributes"]
        );
        assert_eq!(
            ancestor_attributes_pathspecs("a b/[c]/d/"),
            [
                ":(top,literal).gitattributes",
                ":(top,literal)a b/.gitattributes",
                ":(top,literal)a b/[c]/.gitattributes",
            ]
        );
    }
}
