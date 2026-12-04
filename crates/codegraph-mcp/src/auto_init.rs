//! Opt-in automatic initialization of a stdio session's launch folder
//! (sunerpy/codegraph-rust#269, option B).
//!
//! It is off unless the stdio front end hands the session an
//! [`AutoInitPolicy`], which it does when the user set
//! `CODEGRAPH_MCP_AUTO_INIT=1` in the MCP host's server configuration. This
//! crate never reads that variable, so a daemon's sessions, `serve --http` and
//! the hand-rolled server never build an index. A tool call that finds no
//! index builds one for the folder the session started in, `L`, and for no
//! other folder, when all of these hold:
//!
//! - the call has no `projectPath` and the default project is `L`, or its
//!   `projectPath` names `L` itself (the same physical directory);
//! - a client that declared roots finished reporting them, `L` is one of them
//!   (a root the root guard refuses is not compared with it), and none it
//!   reported was an indexed root the session adopted instead;
//! - the session serves no other indexed project and found no indexed
//!   sub-project below its root;
//! - `L` is not a folder no index may be built in
//!   ([`root_guard::indexable_root_refusal`]), nor under WSL a Windows user
//!   folder, which that guard allows ([`windows_user_folder`]);
//! - `L` is the root of a main git checkout ([`git_root_refusal`]);
//! - its index namespace is plainly missing, and no other process holds it;
//! - the installation the session runs from was not replaced;
//! - this session has not built or failed to build it before.
//!
//! Otherwise the not-indexed answer says why before its consent sentence. Only
//! a call about `L` waits for the client's roots, at most [`ROOTS_WAIT`] in
//! the whole session and never past one second before its tool timeout. The
//! build runs in a detached `codegraph init` process that the CLI starts
//! ([`AutoInitializer`]), told the identity of the folder these checks were
//! about so that it builds nothing in a folder that resolves to another
//! directory by then; a thread waits for it and feeds the outcome to a
//! watch channel. The call that started it waits for that outcome up to the
//! policy's wait, and every other call answers at once. A call that finds the
//! launch folder's index `building`, as a build has it once it created the
//! database, is answered without opening it
//! ([`AutoInitSession::unfinished_index`]).

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use codegraph_core::IndexPaths;
use codegraph_core::display::{escape_name, escape_path};
use codegraph_core::root_guard::{self, Refused, RootRefusal};
use codegraph_store::{ExtractionStatus, IndexLease, IndexLeaseError, Store};
use tokio::sync::watch;

use crate::roots::Guard;

/// The automatic initialization a stdio session's host turned on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoInitPolicy {
    /// The folder the session started in (`--path`, or the current
    /// directory), made absolute: the only folder a build may run for.
    pub launch_root: PathBuf,
    /// How long the call that starts a build waits for it before it answers
    /// that the build is running. The tool timeout less one second bounds it.
    pub wait: Duration,
}

/// How a build an [`AutoInitializer`] started ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildExit {
    /// The build exited successfully.
    Succeeded,
    /// Another process held or was creating the index namespace, so the
    /// build stepped aside. Nothing is remembered: a later call checks again.
    Busy,
    /// Any other end. `detail` says how, as in `exit status 1`.
    Failed {
        /// How the build ended.
        detail: String,
    },
}

/// Blocks until a build that was started exits, and says how it ended.
pub type BuildWaiter = Box<dyn FnOnce() -> BuildExit + Send + 'static>;

/// Builds an index for automatic initialization. The indexing pipeline lives
/// in the CLI binary, and `codegraph-daemon` depends on this crate, so the CLI
/// supplies the implementation, as it supplies a
/// [`crate::ProjectServiceStarter`].
pub trait AutoInitializer: Send + Sync + 'static {
    /// Whether the installation this session runs from was replaced since the
    /// session started. A build would then run a release this session may not
    /// be able to read.
    fn install_replaced(&self) -> bool;

    /// Start building the index of `project`, the canonical launch folder, in
    /// a detached process, and return what waits for that process.
    /// `identity` is the folder's [`IndexPaths::project_identity`] as the
    /// session checked it: the build builds nothing unless the folder it
    /// resolves has that identity.
    fn start(&self, project: &Path, identity: &str) -> io::Result<BuildWaiter>;
}

/// Automatic initialization for one stdio session: what builds the index, and
/// the policy when the host turned the feature on. Without a policy the
/// initializer is never called.
#[derive(Clone)]
pub struct AutoInit {
    /// The policy, when the host turned automatic initialization on.
    pub policy: Option<AutoInitPolicy>,
    /// What starts a build.
    pub initializer: Arc<dyn AutoInitializer>,
}

impl std::fmt::Debug for AutoInit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AutoInit")
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// How long a call waits, once per session, for a client that declared roots
/// to finish reporting them.
pub(crate) const ROOTS_WAIT: Duration = Duration::from_secs(3);

/// The most of `HEAD` the git-root check reads.
const HEAD_MAX_BYTES: u64 = 256;

/// How long the namespace check waits for a shared lease on the index lock:
/// the bound `codegraph status` uses to tell a running build from one that
/// ended.
const LEASE_PROBE: Duration = Duration::from_millis(100);

/// How a message shows `path`: its control characters escaped, and on Windows
/// without the `\\?\` prefix a canonical drive path carries.
pub(crate) fn shown(path: &Path) -> String {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();
        if let Some(Component::Prefix(prefix)) = components.next()
            && let Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            let mut plain = PathBuf::from(format!("{}:\\", char::from(drive)));
            plain.extend(components.filter(|part| matches!(part, Component::Normal(_))));
            return escape_path(&plain).into_owned();
        }
    }
    escape_path(path).into_owned()
}

/// How a message shows `text`, an error or a state it quotes, which may name
/// a path: with its control characters escaped as [`shown`] escapes a path's.
/// What is escaped already stays as it is.
pub(crate) fn shown_text(text: &impl std::fmt::Display) -> String {
    escape_name(&text.to_string()).into_owned()
}

/// Whether `left` and `right` name the same physical directory, by the
/// identity an index is keyed by ([`IndexPaths::project_identity`]): a link,
/// a case-insensitive spelling or an 8.3 short name of a directory is that
/// directory. A path that cannot be resolved names none.
pub(crate) fn same_directory(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (
        IndexPaths::resolve(left, None),
        IndexPaths::resolve(right, None),
    ) {
        (Ok(left), Ok(right)) => left.project_identity() == right.project_identity(),
        _ => false,
    }
}

/// The sentence a not-indexed answer says before its consent sentence when
/// automatic initialization did not run for the call.
pub(crate) fn did_not_run(reason: &str) -> String {
    format!("Automatic initialization did not run: {reason}.")
}

/// The answer while a build this session started runs.
pub(crate) fn building_message(project: &Path, started: Instant) -> String {
    format!(
        "CodeGraph is building the index for {} because automatic initialization is on (CODEGRAPH_MCP_AUTO_INIT=1). It started {} s ago. Retry this call shortly; codegraph_status reports when it is ready.",
        shown(project),
        started.elapsed().as_secs()
    )
}

/// The answer while the namespace's lock is held, as a build holds it. It
/// does not say who holds it: the lock probe cannot tell another process
/// from this session's own catch-up upgrading an index an older release
/// wrote.
pub(crate) fn busy_message(project: &Path) -> String {
    format!(
        "The CodeGraph index for {} is being built or changed now, so this session did not start a build. Retry this call shortly; codegraph_status reports when it is ready.",
        shown(project)
    )
}

/// The answer to the call whose own build stepped aside because the
/// namespace's lock was held, as [`busy_message`] says it without naming who
/// holds it.
pub(crate) fn stepped_aside_message(project: &Path) -> String {
    format!(
        "The CodeGraph index for {} is being built or changed now, so the build this session started stepped aside. Retry this call shortly; codegraph_status reports when it is ready.",
        shown(project)
    )
}

/// The sentence, said before the consent sentence, after a build this
/// session started failed.
pub(crate) fn failed_note(project: &Path, detail: &str) -> String {
    format!(
        "Automatic initialization of {} did not finish ({}); it is not retried in this session.",
        shown(project),
        escape_name(detail)
    )
}

/// Why no index is built in the folder `refused` names, for [`did_not_run`].
pub(crate) fn root_refusal_reason(refused: &Refused) -> String {
    let mut folder = shown(&refused.spelled);
    if let Some(resolved) = &refused.resolved {
        folder.push_str(&format!(" (resolves to {})", shown(resolved)));
    }
    let what = match refused.kind {
        RootRefusal::FilesystemRoot => "is a filesystem root",
        RootRefusal::HomeDirectory => "is the home directory",
        RootRefusal::HomeAncestor => "contains the home directory",
        RootRefusal::WslDriveRoot => "is a Windows drive as WSL mounts it",
        RootRefusal::SensitiveSystem => "is a system folder",
        RootRefusal::SensitiveHome => "is or is inside a credential folder of the home directory",
        RootRefusal::NetworkPath => "is a network or device path",
    };
    format!("{folder} {what}")
}

/// A Windows user folder as WSL mounts a drive, told by its spelling
/// ([`windows_user_folder`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowsUserFolder {
    /// `/mnt/<letter>/Users`, which holds the user folders.
    Users,
    /// A folder directly in it, such as `/mnt/c/Users/me`.
    User,
}

/// Which Windows user folder `path` spells as WSL mounts a drive:
/// `/mnt/<letter>/Users` itself, or a folder directly in it, as the
/// `%USERPROFILE%` of a Windows account is. A folder below one
/// (`/mnt/c/Users/me/proj`) is none. `Users` is compared ignoring ASCII
/// case, as Windows compares it, after `.` and `..` are folded. A pure path
/// check: it reads nothing and does not ask whether this is WSL.
pub(crate) fn windows_user_folder(path: &Path) -> Option<WindowsUserFolder> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let mut names: Vec<&OsStr> = Vec::new();
    for component in components {
        match component {
            Component::Normal(name) => names.push(name),
            Component::ParentDir => {
                names.pop();
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    let [mnt, drive, users, rest @ ..] = names.as_slice() else {
        return None;
    };
    let drive_letter = drive
        .to_str()
        .is_some_and(|drive| drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic());
    if mnt.to_str() != Some("mnt") || !drive_letter || !users.eq_ignore_ascii_case("Users") {
        return None;
    }
    match rest {
        [] => Some(WindowsUserFolder::Users),
        [_] => Some(WindowsUserFolder::User),
        _ => None,
    }
}

/// Why no index is built in `path`, the Windows user folder `folder`, for
/// [`did_not_run`].
fn windows_user_folder_reason(path: &Path, folder: WindowsUserFolder) -> String {
    match folder {
        WindowsUserFolder::Users => format!(
            "{} contains the Windows user folders as WSL mounts them",
            shown(path)
        ),
        WindowsUserFolder::User => {
            format!("{} is a Windows user folder as WSL mounts it", shown(path))
        }
    }
}

/// What an entry the git-root check looks at is, never what a link names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Missing,
    Directory,
    File,
    /// A symbolic link, or on Windows any reparse point (a junction too).
    Link,
    Other,
}

/// The file system as the git-root check sees it, so a test can record every
/// call the check makes.
pub(crate) trait GitFs {
    /// What the entry at `path` is, from `fs::symlink_metadata`.
    fn entry(&self, path: &Path) -> io::Result<EntryKind>;
    /// The regular file at `path`, never through a link, if it holds at most
    /// `max_bytes` bytes.
    fn read(&self, path: &Path, max_bytes: u64) -> io::Result<Vec<u8>>;
}

/// The real file system.
pub(crate) struct RealGitFs;

impl GitFs for RealGitFs {
    fn entry(&self, path: &Path) -> io::Result<EntryKind> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(EntryKind::Missing);
            }
            Err(error) => return Err(error),
        };
        let kind = metadata.file_type();
        Ok(if kind.is_symlink() || is_reparse_point(&metadata) {
            EntryKind::Link
        } else if kind.is_dir() {
            EntryKind::Directory
        } else if kind.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        })
    }

    fn read(&self, path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
        codegraph_core::source_file::read_regular_file_nofollow(path, max_bytes)
    }
}

/// Whether Windows marks the entry a reparse point, which
/// `FileType::is_symlink` misses for a junction.
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

/// Why `project` is not the root of a main git checkout, or `None` when it is:
/// `project/.git` is a real directory (not a link or a reparse point) with no
/// `commondir` entry, real `objects` and `refs` directories, and a regular
/// `HEAD` file that names a branch under `refs/` or a 40- or 64-digit object
/// id.
///
/// It looks only at those fixed names below `project/.git`, each through a
/// directory the step before showed to be real, so nothing leads it out of
/// `project`; it reads one file, at most 256 bytes of `HEAD`, writes nothing,
/// runs no git and never walks up. A gitfile (a linked worktree's, a
/// submodule's, a `--separate-git-dir` checkout's) is refused before anything
/// reads it or what it names: reading the target could reach a network share
/// or hang on a stalled mount. A subdirectory of a checkout, a bare
/// repository and a linked `.git` are refused too.
pub(crate) fn git_root_refusal(project: &Path, fs: &dyn GitFs) -> Option<String> {
    let git = project.join(".git");
    match fs.entry(&git) {
        Ok(EntryKind::Directory) => {}
        Ok(EntryKind::Missing) => {
            return Some(format!(
                "{} is not the root of a git checkout (it has no .git directory)",
                shown(project)
            ));
        }
        Ok(EntryKind::File) => {
            return Some(format!(
                "{} is a .git file, as in a linked worktree or a submodule, not the .git directory of a main checkout",
                shown(&git)
            ));
        }
        Ok(EntryKind::Link) => return Some(format!("{} is a link", shown(&git))),
        Ok(EntryKind::Other) => return Some(format!("{} is not a directory", shown(&git))),
        Err(error) => return Some(cannot_inspect(&git, &error)),
    }
    // A linked worktree's administrative directory has `commondir`; the `.git`
    // of a main checkout never has one, and it is not followed.
    let commondir = git.join("commondir");
    match fs.entry(&commondir) {
        Ok(EntryKind::Missing) => {}
        Ok(_) => {
            return Some(format!(
                "{} has a commondir entry, which only a linked worktree's git directory has",
                shown(&git)
            ));
        }
        Err(error) => return Some(cannot_inspect(&commondir, &error)),
    }
    for name in ["objects", "refs"] {
        let dir = git.join(name);
        match fs.entry(&dir) {
            Ok(EntryKind::Directory) => {}
            Ok(EntryKind::Missing) => {
                return Some(format!("{} has no {name} directory", shown(&git)));
            }
            Ok(_) => return Some(format!("{} is not a directory", shown(&dir))),
            Err(error) => return Some(cannot_inspect(&dir, &error)),
        }
    }
    let head = git.join("HEAD");
    match fs.entry(&head) {
        Ok(EntryKind::File) => {}
        Ok(EntryKind::Missing) => return Some(format!("{} has no HEAD file", shown(&git))),
        Ok(_) => return Some(format!("{} is not a regular file", shown(&head))),
        Err(error) => return Some(cannot_inspect(&head, &error)),
    }
    match fs.read(&head, HEAD_MAX_BYTES) {
        Ok(bytes) if is_valid_head(&bytes) => None,
        Ok(_) => Some(format!(
            "{} names neither a branch nor a commit",
            shown(&head)
        )),
        Err(error) => Some(format!(
            "cannot read {}: {}",
            shown(&head),
            shown_text(&error)
        )),
    }
}

fn cannot_inspect(path: &Path, error: &io::Error) -> String {
    format!("cannot inspect {}: {}", shown(path), shown_text(error))
}

/// Whether `head` is what a `HEAD` file holds: `ref:`, optional blanks and a
/// name under `refs/`, or an object id of 40 or 64 hex digits, each followed
/// by nothing but white space.
pub(crate) fn is_valid_head(head: &[u8]) -> bool {
    if let Some(target) = head.strip_prefix(b"ref:") {
        let target = target.trim_ascii();
        return target
            .strip_prefix(b"refs/")
            .is_some_and(|name| !name.is_empty() && !name.iter().any(u8::is_ascii_whitespace));
    }
    let digits = head
        .iter()
        .take_while(|byte| byte.is_ascii_hexdigit())
        .count();
    (digits == 40 || digits == 64) && head[digits..].iter().all(u8::is_ascii_whitespace)
}

/// What the namespace check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Namespace {
    /// No state, no database and nobody holding the lock: a build may start.
    Missing,
    /// Another process holds the namespace's lock exclusively, as a build or
    /// an uninit does; a later call checks again.
    Busy,
    /// A current index with its database, as another process published it
    /// after the call found none: the call resolves again and reads it.
    Ready,
    /// Anything else, and why no build starts.
    Refused(String),
}

/// Whether the index namespace `paths` names may be built, judged by its
/// state first. A missing namespace may be when it holds no database file or
/// sidecar, as `codegraph sync` requires, no tombstone `codegraph uninit
/// --force` leaves, and nobody holds its lock. A missing or building
/// namespace whose lock another process holds is [`Namespace::Busy`]: a build
/// creates the database right after it publishes `building`. A current one
/// with its database is [`Namespace::Ready`]. Every other state is refused in
/// its own words. Reads the state slots and probes the lock without creating
/// anything.
pub(crate) fn namespace_check(paths: &IndexPaths) -> Namespace {
    let root = paths.current_root();
    let lock_unusable = |error: IndexLeaseError| {
        Namespace::Refused(format!(
            "the index lock in {} cannot be used: {}",
            shown(root),
            shown_text(&error)
        ))
    };
    match Store::extraction_status(paths) {
        ExtractionStatus::Missing => {
            if let Some(reason) = residue_without_state(paths) {
                return Namespace::Refused(reason);
            }
            match held_by_another_process(paths) {
                Ok(true) => Namespace::Busy,
                Ok(false) => Namespace::Missing,
                Err(error) => lock_unusable(error),
            }
        }
        ExtractionStatus::Building { .. } => match held_by_another_process(paths) {
            Ok(true) => Namespace::Busy,
            Ok(false) => Namespace::Refused(format!(
                "a build of the index in {} did not finish",
                shown(root)
            )),
            Err(error) => lock_unusable(error),
        },
        ExtractionStatus::Current if paths.current_db().is_file() => Namespace::Ready,
        ExtractionStatus::Current => Namespace::Refused(format!(
            "the index state in {} is current, but its database is missing",
            shown(root)
        )),
        ExtractionStatus::Uninitialized => Namespace::Refused(removed_by_uninit(root)),
        status => Namespace::Refused(format!(
            "the index in {} is {}",
            shown(root),
            shown_text(&status)
        )),
    }
}

/// Why a namespace without state is not plainly missing: a database file or
/// sidecar is there without it, or the tombstone `codegraph uninit --force`
/// leaves. `None` when there is neither.
fn residue_without_state(paths: &IndexPaths) -> Option<String> {
    let db = paths.current_db();
    let mut artifacts = vec![db.clone()];
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = db.clone().into_os_string();
        sidecar.push(suffix);
        artifacts.push(PathBuf::from(sidecar));
    }
    for artifact in &artifacts {
        match fs::symlink_metadata(artifact) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Some(cannot_inspect(artifact, &error)),
            Ok(_) => {
                return Some(format!(
                    "{} is a database file without a complete index",
                    shown(artifact)
                ));
            }
        }
    }
    let tombstone = paths.tombstone();
    match fs::symlink_metadata(&tombstone) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => Some(cannot_inspect(&tombstone, &error)),
        Ok(_) => Some(removed_by_uninit(paths.current_root())),
    }
}

/// Why no index is built where `codegraph uninit --force` removed one.
fn removed_by_uninit(root: &Path) -> String {
    format!(
        "the index in {} was removed with `codegraph uninit --force`",
        shown(root)
    )
}

/// Whether another process holds the namespace's lock exclusively now: a
/// shared lease is not granted within [`LEASE_PROBE`]. A root that does not
/// exist yet, or has no lock yet, is held by nobody. The lock belongs to an
/// open file, not a process, so an exclusive lease this process holds, as
/// its catch-up does while it upgrades the index, counts too.
fn held_by_another_process(paths: &IndexPaths) -> Result<bool, IndexLeaseError> {
    match fs::symlink_metadata(paths.current_root()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        _ => {}
    }
    match IndexLease::acquire_shared_existing(paths, Instant::now() + LEASE_PROBE, || false) {
        Ok(_lease) => Ok(false),
        Err(IndexLeaseError::TimedOut { .. }) => Ok(true),
        Err(IndexLeaseError::LockNotFound { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// How a build ended, as the session judged it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Finished {
    /// The build exited successfully and the index is current.
    Built,
    /// Another process held the namespace; nothing was built.
    Busy,
    /// The build failed; `detail` says how.
    Failed(String),
}

/// What a call that found the launch folder's index `building` gets instead
/// of opening it ([`AutoInitSession::unfinished_index`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Unfinished {
    /// Another process holds the index lock of `project`, as a build does.
    Busy(PathBuf),
    /// No process holds it, and a build this session started failed; the
    /// sentence says how, for the not-indexed answer.
    Failed(String),
}

/// What this session's automatic initialization has done.
#[derive(Debug)]
enum Attempt {
    /// Nothing yet, or the last build stepped aside for another process.
    None,
    /// A build this session started is running.
    Running { project: PathBuf, started: Instant },
    /// A build this session started published the index.
    Built { project: PathBuf },
    /// A build this session started failed; it is not retried.
    Failed { project: PathBuf, detail: String },
}

/// The session's roots exchange as one call found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RootsSeen {
    /// Nothing to wait for: the client declared no roots, the session did not
    /// ask for them, or the call came without a handshake (a stateless
    /// request).
    Settled,
    /// The client reported these folders, the roots of its answer that name
    /// one, out of `reported` roots in all.
    Reported {
        roots: Vec<PathBuf>,
        reported: usize,
    },
    /// The client did not finish reporting its roots in [`ROOTS_WAIT`].
    Unanswered,
    /// The client had not finished reporting its roots when the call stopped
    /// waiting for them, one second before its tool timeout, which came
    /// before the session's [`ROOTS_WAIT`] ended.
    OutOfTime,
    /// The request for the client's roots failed.
    Failed,
}

impl RootsSeen {
    /// Why the roots do not allow a build in `launch`, if they do not, with
    /// two folders compared by `same`. A root the root guard refuses
    /// ([`root_guard::sensitive_refusal`]), as adoption refuses it, is not
    /// compared, so it is not resolved either: on Windows the guard refuses
    /// a network or device path before it asks the file system anything.
    fn refusal(&self, launch: &Path, same: &dyn Fn(&Path, &Path) -> bool) -> Option<String> {
        match self {
            Self::Settled => None,
            Self::Reported { roots, .. }
                if roots.iter().any(|root| {
                    root_guard::sensitive_refusal(root).is_none() && same(root, launch)
                }) =>
            {
                None
            }
            Self::Reported { reported: 0, .. } => {
                Some("the client reported no workspace roots".to_string())
            }
            // Roots of another scheme, or `file:` URIs without a path.
            Self::Reported { roots, .. } if roots.is_empty() => Some(
                "none of the workspace roots the client reported names a folder".to_string(),
            ),
            Self::Reported { .. } => Some(format!(
                "the workspace roots the client reported do not include {}",
                shown(launch)
            )),
            Self::Unanswered => Some(format!(
                "the client did not report its workspace roots within {} s",
                ROOTS_WAIT.as_secs()
            )),
            Self::OutOfTime => Some(
                "the client had not reported its workspace roots when this call stopped waiting for them, one second before its tool timeout"
                    .to_string(),
            ),
            Self::Failed => {
                Some("the client did not answer the request for its workspace roots".to_string())
            }
        }
    }
}

/// What a tool call that found no index brings to the decision.
#[derive(Debug, Clone)]
pub(crate) struct CallFacts {
    /// The folder the call is about: the candidate its `projectPath` names,
    /// or the default project.
    pub(crate) target: Option<PathBuf>,
    /// Whether the call named a `projectPath`.
    pub(crate) explicit: bool,
    /// The roots exchange, after the call waited for it.
    pub(crate) roots: RootsSeen,
    /// The default project, when it is an indexed one.
    pub(crate) indexed_default: Option<PathBuf>,
    /// The folder the search for indexed sub-projects started from.
    pub(crate) search_from: Option<PathBuf>,
    /// The indexed sub-projects that search found.
    pub(crate) candidates: Vec<PathBuf>,
}

/// What a call that found no index gets from automatic initialization.
#[derive(Debug)]
pub(crate) enum Admission {
    /// The answer stays as it is.
    Unchanged,
    /// The not-indexed answer, with this sentence before its consent sentence.
    Note(String),
    /// This answer instead of the not-indexed one.
    Answer(String),
    /// An index is there now: the call resolves its project again.
    Resolve,
    /// The call started a build of `project` at `started`; `finished`
    /// carries how it ends.
    Started {
        project: PathBuf,
        started: Instant,
        finished: watch::Receiver<Option<Finished>>,
    },
}

/// One stdio session's automatic initialization.
pub(crate) struct AutoInitSession {
    policy: AutoInitPolicy,
    initializer: Arc<dyn AutoInitializer>,
    /// Held while a call decides and starts a build, so the calls of a
    /// session start one build at most.
    attempt: Mutex<Attempt>,
    /// When calls stop waiting for the client's roots: set by the first call
    /// that waits, so a client that never answers costs the session one wait.
    roots_deadline: OnceLock<Instant>,
    /// Whether a failure to start live services for the built index was
    /// reported on stderr already.
    services_failure_reported: AtomicBool,
    /// The tool timeout the session's calls run under; `None` when it is off.
    tool_timeout: Option<Duration>,
    /// Whether this process runs under WSL ([`codegraph_core::wsl::is_wsl`]),
    /// asked only about a folder spelled like a Windows user folder; a test
    /// can answer instead.
    wsl: fn() -> bool,
}

impl AutoInitSession {
    pub(crate) fn new(
        policy: AutoInitPolicy,
        initializer: Arc<dyn AutoInitializer>,
        tool_timeout: Option<Duration>,
    ) -> Arc<Self> {
        Arc::new(Self {
            policy,
            initializer,
            attempt: Mutex::new(Attempt::None),
            roots_deadline: OnceLock::new(),
            services_failure_reported: AtomicBool::new(false),
            tool_timeout,
            wsl: codegraph_core::wsl::is_wsl,
        })
    }

    pub(crate) fn policy(&self) -> &AutoInitPolicy {
        &self.policy
    }

    /// How long one call may spend on automatic initialization: its tool
    /// timeout less one second, so it answers before the timeout ends it.
    /// `None` without a tool timeout.
    pub(crate) fn call_budget(&self) -> Option<Duration> {
        self.tool_timeout
            .map(|timeout| timeout.saturating_sub(Duration::from_secs(1)))
    }

    /// When a call that began at `asked` stops waiting for the client's
    /// roots, and whether its [`Self::call_budget`] rather than the
    /// session's wait set that moment. The session waits at most
    /// [`ROOTS_WAIT`] in all, counted from the first call that waits.
    pub(crate) fn roots_deadline(&self, asked: Instant) -> (Instant, bool) {
        let session = *self
            .roots_deadline
            .get_or_init(|| Instant::now() + ROOTS_WAIT);
        match self
            .call_budget()
            .and_then(|budget| asked.checked_add(budget))
        {
            Some(call) if call < session => (call, true),
            _ => (session, false),
        }
    }

    /// The note for a call about `target` that cannot start a build whatever
    /// the client's roots are: the launch folder is one no index may be
    /// built in, or the call is about no folder or another one. `None` when
    /// it is about the launch folder.
    pub(crate) fn launch_refusal(&self, target: Option<&Path>) -> Option<String> {
        self.launch_refusal_with(target, root_guard::indexable_root_refusal, &same_directory)
    }

    /// [`Self::launch_refusal`] with the root guard and the comparison given.
    fn launch_refusal_with(
        &self,
        target: Option<&Path>,
        guard: Guard,
        same: &dyn Fn(&Path, &Path) -> bool,
    ) -> Option<String> {
        let launch = &self.policy.launch_root;
        // Asked before anything is read there: a network path is not touched.
        if let Some(refused) = guard(launch) {
            return Some(did_not_run(&root_refusal_reason(&refused)));
        }
        if let Some(reason) = self.windows_user_folder_refusal(launch) {
            return Some(did_not_run(&reason));
        }
        let Some(target) = target else {
            return Some(did_not_run(&format!(
                "this session has no default project, and it runs only for the folder the session started in, {}",
                shown(launch)
            )));
        };
        if !same(target, launch) {
            return Some(did_not_run(&format!(
                "it runs only for the folder this session started in, {}",
                shown(launch)
            )));
        }
        None
    }

    /// Why no index is built in `path`, when this process runs under WSL and
    /// `path` is a Windows user folder ([`windows_user_folder`]): an index
    /// there would be as large as one of a home directory. The shared root
    /// guard allows these folders, so `codegraph init` still indexes one
    /// when the user runs it there.
    fn windows_user_folder_refusal(&self, path: &Path) -> Option<String> {
        let folder = windows_user_folder(path)?;
        (self.wsl)().then(|| windows_user_folder_reason(path, folder))
    }

    fn attempt(&self) -> std::sync::MutexGuard<'_, Attempt> {
        self.attempt.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The project a build this session started is building, and when it
    /// started, while it runs.
    pub(crate) fn running(&self) -> Option<(PathBuf, Instant)> {
        match &*self.attempt() {
            Attempt::Running { project, started } => Some((project.clone(), *started)),
            _ => None,
        }
    }

    /// The project a build this session started built.
    pub(crate) fn built(&self) -> Option<PathBuf> {
        match &*self.attempt() {
            Attempt::Built { project } => Some(project.clone()),
            _ => None,
        }
    }

    /// What a call that resolved to the index of `project` gets instead of
    /// opening it, when `project` is the launch folder and its index is
    /// `building`, as it is from the moment a build creates the database
    /// until it publishes the index. While another process holds the index
    /// lock, opening the index would wait for the lock:
    /// [`Unfinished::Busy`]. When nobody does and a build this session
    /// started failed, opening it would refuse the unfinished index without
    /// saying how that build ended: [`Unfinished::Failed`]. Every other call
    /// opens the index as before.
    pub(crate) fn unfinished_index(&self, project: &Path) -> Option<Unfinished> {
        if !same_directory(project, &self.policy.launch_root) {
            return None;
        }
        let codegraph_dir = std::env::var("CODEGRAPH_DIR").ok();
        let paths = IndexPaths::resolve(project, codegraph_dir.as_deref()).ok()?;
        if !matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building { .. }
        ) {
            return None;
        }
        if matches!(held_by_another_process(&paths), Ok(true)) {
            return Some(Unfinished::Busy(paths.project().to_path_buf()));
        }
        match &*self.attempt() {
            Attempt::Failed { project, detail } => {
                Some(Unfinished::Failed(failed_note(project, detail)))
            }
            _ => None,
        }
    }

    /// Say once on stderr that live services for the built index did not
    /// start; the calls keep their answers.
    pub(crate) fn report_services_failure(&self, project: &Path, error: &anyhow::Error) {
        if !self.services_failure_reported.swap(true, Ordering::Relaxed) {
            eprintln!(
                "[CodeGraph MCP] Live synchronization for the index automatic initialization built in {} did not start: {error:#}",
                shown(project)
            );
        }
    }

    /// Decide what the call `call`, which found no index, gets, and start
    /// the build when everything allows it.
    pub(crate) fn admit(self: &Arc<Self>, call: &CallFacts) -> Admission {
        self.admit_with(call, root_guard::indexable_root_refusal, &RealGitFs)
    }

    /// [`Self::admit`] with the root guard and the file system the git-root
    /// check uses given, so a test can refuse a folder or record every read.
    pub(crate) fn admit_with(
        self: &Arc<Self>,
        call: &CallFacts,
        guard: Guard,
        git: &dyn GitFs,
    ) -> Admission {
        self.admit_comparing(call, guard, git, &same_directory)
    }

    /// [`Self::admit_with`] with how two folders are compared given
    /// ([`same_directory`]), so a test can see which folders are compared and
    /// when.
    pub(crate) fn admit_comparing(
        self: &Arc<Self>,
        call: &CallFacts,
        guard: Guard,
        git: &dyn GitFs,
        same: &dyn Fn(&Path, &Path) -> bool,
    ) -> Admission {
        if let Some(note) = self.launch_refusal_with(call.target.as_deref(), guard, same) {
            return Admission::Note(note);
        }
        let launch = &self.policy.launch_root;
        // Compared before the attempt is held: resolving a root can be slow,
        // and every call of the session takes the attempt.
        let roots_refusal = call.roots.refusal(launch, same);
        let mut attempt = self.attempt();
        match &*attempt {
            Attempt::None => {}
            Attempt::Running { project, started } => {
                return Admission::Answer(building_message(project, *started));
            }
            Attempt::Built { project } => {
                return Admission::Note(did_not_run(&format!(
                    "this session built the index of {} once and does not build it again",
                    shown(project)
                )));
            }
            Attempt::Failed { project, detail } => {
                return Admission::Note(failed_note(project, detail));
            }
        }
        if let Some(reason) = roots_refusal {
            return Admission::Note(did_not_run(&reason));
        }
        if let Some(default) = &call.indexed_default {
            return Admission::Note(did_not_run(&format!(
                "this session already serves the indexed project {}",
                shown(default)
            )));
        }
        if !call.candidates.is_empty() {
            // Without `projectPath` the answer lists them, and that stays
            // the answer.
            if !call.explicit {
                return Admission::Unchanged;
            }
            return Admission::Note(did_not_run(&format!(
                "indexed sub-projects were found below {}: {}",
                shown(launch),
                shown_text(&crate::roots::format_subproject_candidates(
                    call.search_from.as_deref(),
                    &call.candidates
                ))
            )));
        }
        let codegraph_dir = std::env::var("CODEGRAPH_DIR").ok();
        let paths = match IndexPaths::resolve(launch, codegraph_dir.as_deref()) {
            Ok(paths) => paths,
            Err(error) => {
                return Admission::Note(did_not_run(&format!(
                    "the index location of {} cannot be resolved: {}",
                    shown(launch),
                    shown_text(&error)
                )));
            }
        };
        let project = paths.project();
        if let Some(refused) = guard(project) {
            return Admission::Note(did_not_run(&root_refusal_reason(&refused)));
        }
        // The real folder too, when the launch folder is a link to one.
        if let Some(reason) = self.windows_user_folder_refusal(project) {
            return Admission::Note(did_not_run(&reason));
        }
        if let Some(reason) = git_root_refusal(project, git) {
            return Admission::Note(did_not_run(&reason));
        }
        match namespace_check(&paths) {
            Namespace::Missing => {}
            Namespace::Busy => return Admission::Answer(busy_message(project)),
            Namespace::Ready => return Admission::Resolve,
            Namespace::Refused(reason) => return Admission::Note(did_not_run(&reason)),
        }
        if self.initializer.install_replaced() {
            return Admission::Note(did_not_run(
                "the CodeGraph installation this session runs from was replaced after the session started",
            ));
        }
        self.start(&mut attempt, paths)
    }
}

impl AutoInitSession {
    /// Start the build of the namespace `paths` names, with the attempt held,
    /// and a thread that waits for it.
    fn start(self: &Arc<Self>, attempt: &mut Attempt, paths: IndexPaths) -> Admission {
        let project = paths.project().to_path_buf();
        // The folder these checks were about, by identity: the build refuses
        // a folder that resolves to another one by the time it runs.
        let waiter = match self.initializer.start(&project, paths.project_identity()) {
            Ok(waiter) => waiter,
            Err(error) => {
                let detail = format!("it could not be started: {error}");
                eprintln!(
                    "[CodeGraph MCP] Automatic initialization of {} did not start: {}; it is not retried in this session.",
                    shown(&project),
                    shown_text(&error)
                );
                let note = failed_note(&project, &detail);
                *attempt = Attempt::Failed { project, detail };
                return Admission::Note(note);
            }
        };
        let started = Instant::now();
        eprintln!(
            "[CodeGraph MCP] Automatic initialization: building the index for {} in a background `codegraph init`.",
            shown(&project)
        );
        let (sender, finished) = watch::channel(None);
        let session = Arc::clone(self);
        let waiting = std::thread::Builder::new()
            .name("codegraph-auto-init".to_string())
            .spawn(move || {
                let exit = waiter();
                let finished = session.finish(&paths, exit);
                sender.send_replace(Some(finished));
            });
        if let Err(error) = waiting {
            // The build runs on, but nothing here can learn how it ends.
            let detail = format!("its exit could not be awaited: {error}");
            let note = failed_note(&project, &detail);
            *attempt = Attempt::Failed { project, detail };
            return Admission::Note(note);
        }
        *attempt = Attempt::Running {
            project: project.clone(),
            started,
        };
        Admission::Started {
            project,
            started,
            finished,
        }
    }

    /// Judge how the build of `paths` ended and record it: only a build that
    /// exited successfully and left the index current built it.
    fn finish(&self, paths: &IndexPaths, exit: BuildExit) -> Finished {
        let project = paths.project().to_path_buf();
        let finished = match exit {
            BuildExit::Succeeded => match Store::extraction_status(paths) {
                ExtractionStatus::Current => Finished::Built,
                status => Finished::Failed(format!("exit status 0, but the index is {status}")),
            },
            BuildExit::Busy => Finished::Busy,
            BuildExit::Failed { detail } => Finished::Failed(detail),
        };
        match &finished {
            Finished::Built => eprintln!(
                "[CodeGraph MCP] Automatic initialization built the index for {}.",
                shown(&project)
            ),
            Finished::Busy => eprintln!(
                "[CodeGraph MCP] Automatic initialization stepped aside: another process holds the index of {}.",
                shown(&project)
            ),
            Finished::Failed(detail) => {
                eprintln!("[CodeGraph MCP] {}", failed_note(&project, detail));
            }
        }
        *self.attempt() = match &finished {
            Finished::Built => Attempt::Built { project },
            Finished::Busy => Attempt::None,
            Finished::Failed(detail) => Attempt::Failed {
                project,
                detail: detail.clone(),
            },
        };
        finished
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Fixtures shared by the tests of automatic initialization.

    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{EntryKind, GitFs, RealGitFs};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A temporary directory, removed on drop.
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "cg-mcp-autoinit-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// What `git init` leaves in a main checkout's `.git` that the root check
    /// reads: `HEAD` naming a branch, `objects/` and `refs/`.
    pub(crate) fn synthetic_git_dir(git: &Path) {
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs")).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// `dir`, created, as the root of a synthetic main checkout.
    pub(crate) fn git_root(dir: &Path) -> PathBuf {
        synthetic_git_dir(&dir.join(".git"));
        dir.to_path_buf()
    }

    /// A build of `project`'s new index as it runs once it created the
    /// database: its exclusive lease held, `building` published, the
    /// database file there. Dropping the lease leaves the build unfinished.
    pub(crate) fn building_with_database(
        project: &Path,
    ) -> (codegraph_core::IndexPaths, codegraph_store::IndexLease) {
        let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let lease = codegraph_store::IndexLease::create_exclusive(&paths, deadline, || false)
            .expect("create the index and hold its exclusive lease");
        codegraph_store::publish_index_state(&paths, &lease, codegraph_store::StatePhase::Building)
            .unwrap();
        std::fs::write(paths.current_db(), b"").unwrap();
        (paths, lease)
    }

    /// One call the git-root check made.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Access {
        Entry(PathBuf),
        Read(PathBuf),
    }

    /// The real file system, recording every call made through it.
    #[derive(Default)]
    pub(crate) struct Recorder {
        pub(crate) calls: RefCell<Vec<Access>>,
    }

    impl Recorder {
        pub(crate) fn calls(&self) -> Vec<Access> {
            self.calls.borrow().clone()
        }

        pub(crate) fn reads(&self) -> Vec<PathBuf> {
            self.calls()
                .into_iter()
                .filter_map(|call| match call {
                    Access::Read(path) => Some(path),
                    Access::Entry(_) => None,
                })
                .collect()
        }
    }

    impl GitFs for Recorder {
        fn entry(&self, path: &Path) -> std::io::Result<EntryKind> {
            self.calls
                .borrow_mut()
                .push(Access::Entry(path.to_path_buf()));
            RealGitFs.entry(path)
        }

        fn read(&self, path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
            self.calls
                .borrow_mut()
                .push(Access::Read(path.to_path_buf()));
            RealGitFs.read(path, max_bytes)
        }
    }
}

#[cfg(test)]
mod git_root_tests {
    use std::fs;
    use std::path::Path;

    use super::test_support::{Access, Recorder, TempDir, git_root};
    use super::{git_root_refusal, is_valid_head};

    fn refusal(project: &Path) -> (Option<String>, Recorder) {
        let recorder = Recorder::default();
        let refusal = git_root_refusal(project, &recorder);
        (refusal, recorder)
    }

    #[test]
    fn a_main_checkout_root_passes_reading_only_its_head() {
        let dir = TempDir::new("git-ok");
        let project = git_root(dir.path());
        let (refused, recorder) = refusal(&project);
        assert_eq!(refused, None);
        let git = project.join(".git");
        assert_eq!(
            recorder.calls(),
            vec![
                Access::Entry(git.clone()),
                Access::Entry(git.join("commondir")),
                Access::Entry(git.join("objects")),
                Access::Entry(git.join("refs")),
                Access::Entry(git.join("HEAD")),
                Access::Read(git.join("HEAD")),
            ],
            "only fixed names below .git, and one read"
        );
        for head in [
            "ref: refs/heads/main".to_string(),
            "ref:refs/heads/feature/x\n".to_string(),
            format!("{}\n", "a".repeat(40)),
            format!("{}\n", "0123456789abcdef".repeat(4)),
        ] {
            fs::write(project.join(".git/HEAD"), &head).unwrap();
            assert_eq!(refusal(&project).0, None, "HEAD {head:?}");
        }
    }

    #[test]
    fn a_head_that_names_neither_a_branch_nor_a_commit_is_refused() {
        let dir = TempDir::new("git-head");
        let project = git_root(dir.path());
        let long = format!("ref: refs/heads/{}\n", "b".repeat(300));
        for head in [
            "",
            "\n",
            "garbage\n",
            "ref:",
            "ref: ",
            "ref: refs/",
            "ref: heads/main\n",
            "ref: refs/heads/a b\n",
            &"a".repeat(39),
            &format!("{}x", "a".repeat(40)),
            &"c".repeat(41),
            &long,
        ] {
            fs::write(project.join(".git/HEAD"), head).unwrap();
            let (refused, _) = refusal(&project);
            assert!(refused.is_some(), "HEAD {head:?} passed");
        }
        // Refused for its size: no more than 256 bytes of HEAD are read.
        assert!(is_valid_head(long.as_bytes()));
        fs::write(project.join(".git/HEAD"), &long).unwrap();
        assert!(refusal(&project).0.unwrap().starts_with("cannot read"));
        fs::remove_file(project.join(".git/HEAD")).unwrap();
        let (refused, recorder) = refusal(&project);
        assert!(refused.unwrap().contains("has no HEAD file"));
        assert!(recorder.reads().is_empty(), "a missing HEAD is not read");
    }

    #[test]
    fn head_contents_follow_what_git_writes() {
        assert!(is_valid_head(b"ref: refs/heads/main\n"));
        assert!(is_valid_head(b"ref:\trefs/heads/main"));
        assert!(is_valid_head(format!("{}\n", "f".repeat(64)).as_bytes()));
        assert!(!is_valid_head(b"refs/heads/main\n"));
        assert!(!is_valid_head(format!("{}\n", "f".repeat(63)).as_bytes()));
        assert!(!is_valid_head(format!("{} x\n", "f".repeat(40)).as_bytes()));
    }

    #[test]
    fn a_git_directory_with_commondir_is_refused_unread() {
        let dir = TempDir::new("git-commondir");
        let project = git_root(dir.path());
        fs::write(project.join(".git/commondir"), "../..\n").unwrap();
        let (refused, recorder) = refusal(&project);
        assert!(refused.unwrap().contains("commondir"));
        assert!(
            recorder.reads().is_empty(),
            "commondir is not followed or read"
        );
        fs::remove_file(project.join(".git/commondir")).unwrap();
        fs::create_dir(project.join(".git/commondir")).unwrap();
        assert!(refusal(&project).0.unwrap().contains("commondir"));
    }

    #[test]
    fn objects_and_refs_must_be_real_directories() {
        for name in ["objects", "refs"] {
            let dir = TempDir::new("git-dirs");
            let project = git_root(dir.path());
            let entry = project.join(".git").join(name);
            fs::remove_dir(&entry).unwrap();
            let (refused, recorder) = refusal(&project);
            assert!(refused.unwrap().contains(&format!("no {name} directory")));
            assert!(recorder.reads().is_empty());
            fs::write(&entry, "").unwrap();
            assert!(refusal(&project).0.unwrap().contains("is not a directory"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_inside_the_git_directory_are_refused_and_not_followed() {
        use super::test_support::synthetic_git_dir;
        use std::os::unix::fs::symlink;
        for name in ["objects", "refs", "HEAD"] {
            let dir = TempDir::new("git-links");
            let project = git_root(&dir.path().join("repo"));
            let elsewhere = dir.path().join("elsewhere");
            synthetic_git_dir(&elsewhere);
            let entry = project.join(".git").join(name);
            if entry.is_dir() {
                fs::remove_dir(&entry).unwrap();
            } else {
                fs::remove_file(&entry).unwrap();
            }
            symlink(elsewhere.join(name), &entry).unwrap();
            let (refused, recorder) = refusal(&project);
            assert!(refused.is_some(), "a linked {name} passed");
            assert!(recorder.reads().is_empty(), "a linked {name} was read");
        }
    }
}

#[cfg(test)]
mod gitfile_tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::git_root_refusal;
    use super::test_support::{Access, Recorder, TempDir, git_root, synthetic_git_dir};

    /// Refused after one look at `project/.git` and nothing else: not its
    /// contents, not what it names.
    fn refused_at_once(project: &Path, case: &str) -> String {
        let recorder = Recorder::default();
        let refused = git_root_refusal(project, &recorder)
            .unwrap_or_else(|| panic!("{case}: {} passed", project.display()));
        assert_eq!(
            recorder.calls(),
            vec![Access::Entry(project.join(".git"))],
            "{case}: the check went past .git itself"
        );
        refused
    }

    /// A checkout at `dir` whose `.git` is the file `gitfile`.
    fn gitfile_checkout(dir: &Path, gitfile: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(".git"), gitfile).unwrap();
        dir.to_path_buf()
    }

    /// Every gitfile is refused before anything reads it or what it names,
    /// on every platform, whatever it names: nothing, an empty folder, a
    /// folder with only HEAD, a linked worktree's or a submodule's git
    /// directory, a drive letter or a network share, or nothing a gitfile
    /// holds at all.
    #[test]
    fn every_gitfile_is_refused_unread() {
        let dir = TempDir::new("gitfiles");
        let base = dir.path();
        fs::create_dir_all(base.join("empty")).unwrap();
        fs::create_dir_all(base.join("headonly")).unwrap();
        fs::write(base.join("headonly/HEAD"), "ref: refs/heads/main\n").unwrap();
        // `git worktree add` lays a linked worktree's git directory out so.
        let main = git_root(&base.join("main"));
        let admin = main.join(".git/worktrees/wt");
        synthetic_git_dir(&admin);
        fs::write(admin.join("commondir"), "../..\n").unwrap();
        // A submodule's git directory lives in the superproject's .git.
        let superproject = git_root(&base.join("super"));
        synthetic_git_dir(&superproject.join(".git/modules/sub"));

        let cases = [
            (
                "dangling",
                base.join("dangling"),
                "gitdir: ../x\n".to_string(),
            ),
            (
                "empty-target",
                base.join("to-empty"),
                "gitdir: ../empty\n".into(),
            ),
            (
                "head-only",
                base.join("to-headonly"),
                "gitdir: ../headonly\n".into(),
            ),
            (
                "worktree-absolute",
                base.join("wt-abs"),
                format!("gitdir: {}\n", admin.display()),
            ),
            (
                "worktree-relative",
                base.join("wt-rel"),
                "gitdir: ../main/.git/worktrees/wt\n".into(),
            ),
            (
                "submodule",
                superproject.join("sub"),
                "gitdir: ../.git/modules/sub\n".into(),
            ),
            (
                "not-a-gitfile",
                base.join("bad"),
                "this is no gitfile\n".into(),
            ),
            ("empty-file", base.join("blank"), String::new()),
            ("drive", base.join("drive"), "gitdir: Z:\\repo.git\n".into()),
            (
                "share",
                base.join("share"),
                "gitdir: \\\\host\\share\\repo.git\n".into(),
            ),
        ];
        for (case, dir, gitfile) in cases {
            let checkout = gitfile_checkout(&dir, &gitfile);
            let refused = refused_at_once(&checkout, case);
            assert!(refused.contains(".git file"), "{case}: {refused}");
        }
    }

    #[test]
    fn a_subdirectory_of_a_checkout_is_refused_without_walking_up() {
        let dir = TempDir::new("git-sub");
        let project = git_root(dir.path());
        let sub = project.join("src");
        fs::create_dir_all(&sub).unwrap();
        let refused = refused_at_once(&sub, "subdirectory");
        assert!(
            refused.contains("not the root of a git checkout"),
            "{refused}"
        );
    }

    #[test]
    fn a_bare_repository_is_refused() {
        let dir = TempDir::new("git-bare");
        synthetic_git_dir(dir.path());
        let refused = refused_at_once(dir.path(), "bare");
        assert!(refused.contains("no .git directory"), "{refused}");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_git_directory_is_refused_unfollowed() {
        let dir = TempDir::new("git-linked");
        let real = dir.path().join("real.git");
        synthetic_git_dir(&real);
        let project = dir.path().join("repo");
        fs::create_dir_all(&project).unwrap();
        std::os::unix::fs::symlink(&real, project.join(".git")).unwrap();
        let refused = refused_at_once(&project, "linked .git");
        assert!(refused.contains("is a link"), "{refused}");
    }
}

#[cfg(test)]
mod real_git_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::test_support::{Access, Recorder, TempDir};
    use super::{RealGitFs, git_root_refusal, same_directory};

    /// git with no system or user configuration, so nothing configured on
    /// the machine runs; `None`, with the reason printed, when git cannot run.
    struct Git {
        global: PathBuf,
    }

    impl Git {
        fn new(scratch: &Path) -> Option<Self> {
            let global = scratch.join("gitconfig");
            fs::write(&global, "").unwrap();
            let git = Self { global };
            match git.command(scratch).arg("--version").output() {
                Ok(output) if output.status.success() => Some(git),
                Ok(output) => {
                    eprintln!("skipping: `git --version` exited with {}", output.status);
                    None
                }
                Err(error) => {
                    eprintln!("skipping: git is not available: {error}");
                    None
                }
            }
        }

        fn command(&self, dir: &Path) -> Command {
            let mut command = Command::new("git");
            command
                .current_dir(dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &self.global)
                .env("GIT_TERMINAL_PROMPT", "0")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .args([
                    "-c",
                    "core.fsmonitor=false",
                    "-c",
                    "init.defaultBranch=main",
                ]);
            command
        }

        fn run(&self, dir: &Path, args: &[&str]) {
            let output = self.command(dir).args(args).output().unwrap();
            assert!(
                output.status.success(),
                "git {args:?} in {}: {}",
                dir.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        /// Whether git names `dir` itself the top of its working tree.
        fn is_toplevel(&self, dir: &Path) -> bool {
            let output = self
                .command(dir)
                .args(["rev-parse", "--show-toplevel"])
                .output()
                .unwrap();
            output.status.success()
                && same_directory(
                    Path::new(String::from_utf8_lossy(&output.stdout).trim()),
                    dir,
                )
        }
    }

    #[test]
    fn a_repository_root_passes_and_its_subdirectory_does_not_as_git_says() {
        let scratch = TempDir::new("real-git");
        let Some(git) = Git::new(scratch.path()) else {
            return;
        };
        let repo = scratch.path().join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        git.run(&repo, &["init", "-q"]);
        for dir in [repo.clone(), repo.join("src")] {
            let passes = git_root_refusal(&dir, &RealGitFs).is_none();
            assert_eq!(
                passes,
                git.is_toplevel(&dir),
                "{}: the check and git disagree",
                dir.display()
            );
        }
        assert!(git_root_refusal(&repo, &RealGitFs).is_none());
    }

    /// Linked worktrees are refused, unlike git, which serves them: a fresh
    /// one, a copy of one, and one whose administrative directory is gone.
    #[test]
    fn linked_worktrees_are_refused_where_git_serves_them() {
        let scratch = TempDir::new("real-worktree");
        let Some(git) = Git::new(scratch.path()) else {
            return;
        };
        let main = scratch.path().join("main");
        fs::create_dir_all(&main).unwrap();
        git.run(&main, &["init", "-q"]);
        git.run(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        let worktree = scratch.path().join("wt");
        git.run(
            &main,
            &["worktree", "add", "-q", worktree.to_str().unwrap()],
        );
        assert!(git.is_toplevel(&worktree), "git serves the worktree");
        let copy = scratch.path().join("wt-copy");
        fs::create_dir_all(&copy).unwrap();
        fs::copy(worktree.join(".git"), copy.join(".git")).unwrap();
        let pruned = scratch.path().join("wt-pruned");
        git.run(&main, &["worktree", "add", "-q", pruned.to_str().unwrap()]);
        fs::remove_dir_all(main.join(".git/worktrees/wt-pruned")).unwrap();
        for dir in [&worktree, &copy, &pruned] {
            let recorder = Recorder::default();
            assert!(
                git_root_refusal(dir, &recorder).is_some(),
                "{} passed",
                dir.display()
            );
            assert_eq!(recorder.calls(), vec![Access::Entry(dir.join(".git"))]);
        }
        assert!(git_root_refusal(&main, &RealGitFs).is_none());
    }
}

#[cfg(test)]
mod refusal_tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use codegraph_core::root_guard::{self, Refused, RootRefusal};
    use codegraph_store::{IndexLease, StatePhase, publish_index_state};

    use super::test_support::{Recorder, TempDir, building_with_database, git_root};
    use super::{
        Admission, Attempt, AutoInitPolicy, AutoInitSession, AutoInitializer, BuildExit,
        BuildWaiter, CallFacts, RootsSeen, Unfinished, WindowsUserFolder, failed_note,
        root_refusal_reason, same_directory, windows_user_folder,
    };

    /// Counts the builds it is asked to start, and starts none.
    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl AutoInitializer for Counting {
        fn install_replaced(&self) -> bool {
            false
        }

        fn start(&self, _project: &Path, _identity: &str) -> std::io::Result<BuildWaiter> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(|| BuildExit::Failed {
                detail: "a test build".to_string(),
            }))
        }
    }

    fn session(launch: &Path, init: &Arc<Counting>) -> Arc<AutoInitSession> {
        let policy = AutoInitPolicy {
            launch_root: launch.to_path_buf(),
            wait: Duration::ZERO,
        };
        AutoInitSession::new(policy, Arc::clone(init) as Arc<dyn AutoInitializer>, None)
    }

    fn bare_call(target: &Path) -> CallFacts {
        CallFacts {
            target: Some(target.to_path_buf()),
            explicit: false,
            roots: RootsSeen::Settled,
            indexed_default: None,
            search_from: Some(target.to_path_buf()),
            candidates: Vec::new(),
        }
    }

    /// The note `launch` gets, with the real root guard, and that nothing in
    /// it was looked at for git and no build started.
    fn note_for(launch: &Path) -> String {
        let init = Arc::new(Counting::default());
        let recorder = Recorder::default();
        let admission = session(launch, &init).admit_with(
            &bare_call(launch),
            root_guard::indexable_root_refusal,
            &recorder,
        );
        assert!(
            recorder.calls().is_empty(),
            "{}: git was looked at",
            launch.display()
        );
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
        match admission {
            Admission::Note(note) => note,
            other => panic!("{}: {other:?}", launch.display()),
        }
    }

    /// The home directory, every proper ancestor of it and the filesystem
    /// root are refused before anything in them is read, with the user's
    /// real home (the variable is not changed: other tests read it).
    #[test]
    fn the_home_directory_its_ancestors_and_the_filesystem_root_are_refused() {
        let Some(home) = root_guard::home_dir() else {
            eprintln!("skipping: no home directory");
            return;
        };
        if home.parent().is_none() {
            eprintln!("skipping: the home directory is a filesystem root");
            return;
        }
        assert!(note_for(&home).contains("is the home directory"));
        let mut ancestor = home.parent();
        while let Some(dir) = ancestor {
            let note = note_for(dir);
            if dir.parent().is_none() {
                assert!(note.contains("is a filesystem root"), "{note}");
            } else {
                assert!(note.contains("contains the home directory"), "{note}");
            }
            ancestor = dir.parent();
        }
    }

    /// Under WSL `/mnt/<letter>` is a Windows drive. CI is not WSL, so the
    /// guard is given: its verdict is refused before anything else is asked.
    #[test]
    fn a_wsl_drive_root_is_refused_in_its_own_words() {
        fn wsl_guard(path: &Path) -> Option<Refused> {
            (codegraph_core::wsl::is_windows_drive_mount(path) && path.components().count() == 3)
                .then(|| Refused {
                    kind: RootRefusal::WslDriveRoot,
                    spelled: path.to_path_buf(),
                    resolved: None,
                })
        }
        let init = Arc::new(Counting::default());
        let recorder = Recorder::default();
        let drive = Path::new("/mnt/c");
        let admission = session(drive, &init).admit_with(&bare_call(drive), wsl_guard, &recorder);
        let Admission::Note(note) = admission else {
            panic!("{admission:?}")
        };
        assert_eq!(
            note,
            "Automatic initialization did not run: /mnt/c is a Windows drive as WSL mounts it."
        );
        assert!(recorder.calls().is_empty());
        assert!(wsl_guard(Path::new("/mnt/c/proj")).is_none());
    }

    /// A session whose process answers `wsl` when asked whether it runs
    /// under WSL.
    fn session_asking(
        launch: &Path,
        init: &Arc<Counting>,
        wsl: fn() -> bool,
    ) -> Arc<AutoInitSession> {
        let mut session = session(launch, init);
        Arc::get_mut(&mut session).expect("a new session").wsl = wsl;
        session
    }

    /// A root guard that refuses nothing: the shared guard does not refuse
    /// a Windows user folder.
    fn refuses_nothing(_: &Path) -> Option<Refused> {
        None
    }

    /// `/mnt/<letter>/Users` and a folder directly in it are told by their
    /// spelling: `Users` in any case, `.` and `..` folded first. A drive
    /// root, a folder deeper in a user folder and look-alikes elsewhere are
    /// none.
    #[test]
    fn windows_user_folders_are_told_by_their_spelling() {
        use WindowsUserFolder::{User, Users};
        let cases = [
            ("/mnt/c/Users", Some(Users)),
            ("/mnt/c/Users/", Some(Users)),
            ("/mnt/d/users", Some(Users)),
            ("/mnt/c/Users/me/proj/../..", Some(Users)),
            ("/mnt/c/Users/me", Some(User)),
            ("/mnt/c/USERS/me/", Some(User)),
            ("/mnt/C/Users/Public", Some(User)),
            ("/mnt/c/Users/./me", Some(User)),
            ("/mnt/c/Users/me/proj/..", Some(User)),
            ("/mnt/c/proj/../Users/me", Some(User)),
            ("/../mnt/c/Users/me", Some(User)),
            ("/mnt/c/Users/me/proj", None),
            ("/mnt/c", None),
            ("/mnt/c/proj", None),
            ("/mnt/c/Userss/me", None),
            ("/mnt/cd/Users/me", None),
            ("/mnt/1/Users/me", None),
            ("/mnt/wsl/Users/me", None),
            ("/mnt/Users/me", None),
            ("/home/me/mnt/c/Users/me", None),
            ("mnt/c/Users/me", None),
            ("/Users/me", None),
        ];
        for (path, expected) in cases {
            assert_eq!(windows_user_folder(Path::new(path)), expected, "{path}");
        }
    }

    /// Under WSL a session started in a Windows user folder, or in the
    /// folder that holds them, says so in its own words before it waits for
    /// the client's roots, and admission says the same before anything is
    /// looked at for git; no build starts.
    #[test]
    fn a_windows_user_folder_under_wsl_is_refused_before_anything_is_read() {
        let cases = [
            (
                "/mnt/c/Users/me",
                "Automatic initialization did not run: /mnt/c/Users/me is a Windows user folder as WSL mounts it.",
            ),
            (
                "/mnt/c/Users",
                "Automatic initialization did not run: /mnt/c/Users contains the Windows user folders as WSL mounts them.",
            ),
        ];
        for (launch, expected) in cases {
            let launch = Path::new(launch);
            let init = Arc::new(Counting::default());
            let recorder = Recorder::default();
            let session = session_asking(launch, &init, || true);
            let before =
                session.launch_refusal_with(Some(launch), refuses_nothing, &same_directory);
            assert_eq!(before.as_deref(), Some(expected), "before the roots wait");
            let admission = session.admit_with(&bare_call(launch), refuses_nothing, &recorder);
            let Admission::Note(note) = admission else {
                panic!("{admission:?}")
            };
            assert_eq!(note, expected);
            assert!(recorder.calls().is_empty(), "{:?}", recorder.calls());
            assert_eq!(init.0.load(Ordering::SeqCst), 0);
        }
    }

    /// Off WSL the same spelling is not refused for it, and a folder not
    /// spelled like a Windows user folder does not ask whether this is WSL.
    #[test]
    fn a_windows_user_folder_is_refused_only_under_wsl() {
        let launch = Path::new("/mnt/c/Users/me");
        let init = Arc::new(Counting::default());
        let session = session_asking(launch, &init, || false);
        let before = session.launch_refusal_with(Some(launch), refuses_nothing, &same_directory);
        assert_eq!(before, None);
        match session.admit_with(&bare_call(launch), refuses_nothing, &Recorder::default()) {
            Admission::Note(note) => assert!(!note.contains("Windows user"), "{note}"),
            other => panic!("{other:?}"),
        }

        let dir = TempDir::new("not-wsl-shaped");
        let launch = git_root(&dir.path().join("launch"));
        let session = session_asking(&launch, &init, || -> bool {
            panic!(
                "asked whether this is WSL about a folder not spelled like a Windows user folder"
            )
        });
        let admission = session.admit_with(
            &bare_call(&launch),
            root_guard::indexable_root_refusal,
            &Recorder::default(),
        );
        assert!(
            matches!(admission, Admission::Started { .. }),
            "{admission:?}"
        );
        assert_eq!(init.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn every_root_refusal_has_its_reason() {
        let refused = |kind, resolved: Option<&str>| Refused {
            kind,
            spelled: PathBuf::from("/x"),
            resolved: resolved.map(PathBuf::from),
        };
        let cases = [
            (RootRefusal::FilesystemRoot, "/x is a filesystem root"),
            (RootRefusal::HomeDirectory, "/x is the home directory"),
            (RootRefusal::HomeAncestor, "/x contains the home directory"),
            (
                RootRefusal::WslDriveRoot,
                "/x is a Windows drive as WSL mounts it",
            ),
            (RootRefusal::SensitiveSystem, "/x is a system folder"),
            (
                RootRefusal::SensitiveHome,
                "/x is or is inside a credential folder of the home directory",
            ),
            (RootRefusal::NetworkPath, "/x is a network or device path"),
        ];
        for (kind, reason) in cases {
            assert_eq!(root_refusal_reason(&refused(kind, None)), reason);
        }
        assert_eq!(
            root_refusal_reason(&refused(RootRefusal::NetworkPath, Some("//s/share"))),
            "/x (resolves to //s/share) is a network or device path"
        );
        for (kind, _) in cases {
            assert!(!root_refusal_reason(&refused(kind, None)).contains("codegraph init"));
        }
    }

    /// What follows `says` in `note`, a path it quotes from an error or a
    /// state, holds the escaped escape sequence and no raw one.
    #[cfg(unix)]
    fn assert_quotes_escaped(note: &str, says: &str) {
        let quoted = note
            .find(says)
            .map(|at| &note[at + says.len()..])
            .unwrap_or_else(|| panic!("{says:?} is not in {note:?}"));
        assert!(!note.contains('\u{1b}'), "a raw ESC in {note:?}");
        assert!(quoted.contains("\\u{001B}[2J"), "{note:?}");
    }

    /// The paths a note quotes from an error, from the index state or from
    /// how a build ended, rather than formatting them itself, are escaped as
    /// the ones it formats are: an index in a folder named with an escape
    /// sequence reaches the answer as text. Unix: Windows refuses the name.
    #[cfg(unix)]
    #[test]
    fn notes_escape_the_paths_errors_and_states_name() {
        let dir = TempDir::new("escaped-notes");
        // A malformed state slot and no database: the index is corrupt.
        let corrupt = git_root(&dir.path().join("corrupt\u{1b}[2J"));
        let paths = codegraph_core::IndexPaths::resolve(&corrupt, None).unwrap();
        std::fs::create_dir(paths.current_root()).unwrap();
        std::fs::write(&paths.state_slots()[0], b"{").unwrap();
        // A directory where the index lock belongs.
        let lockdir = git_root(&dir.path().join("lockdir\u{1b}[2J"));
        let lock_paths = codegraph_core::IndexPaths::resolve(&lockdir, None).unwrap();
        std::fs::create_dir_all(lock_paths.permanent_lock()).unwrap();
        for (launch, says) in [(&corrupt, " is corrupt: "), (&lockdir, " cannot be used: ")] {
            let init = Arc::new(Counting::default());
            let admission = session(launch, &init).admit_with(
                &bare_call(launch),
                root_guard::indexable_root_refusal,
                &Recorder::default(),
            );
            let Admission::Note(note) = admission else {
                panic!("{}: {admission:?}", launch.display());
            };
            assert_quotes_escaped(&note, says);
            assert_eq!(init.0.load(Ordering::SeqCst), 0);
        }

        // A build that exited successfully but left the index corrupt.
        let init = Arc::new(Counting::default());
        let failed = session(&corrupt, &init);
        let finished = failed.finish(&paths, BuildExit::Succeeded);
        assert!(
            matches!(finished, super::Finished::Failed(_)),
            "{finished:?}"
        );
        let admission = failed.admit_with(
            &bare_call(&corrupt),
            root_guard::indexable_root_refusal,
            &Recorder::default(),
        );
        let Admission::Note(note) = admission else {
            panic!("{admission:?}");
        };
        assert_quotes_escaped(&note, " did not finish (");
    }

    /// How a failed build ended, as the build reported it, and the indexed
    /// sub-projects a note lists are quoted with their control characters
    /// escaped.
    #[test]
    fn notes_escape_what_builds_report_and_the_sub_projects_they_list() {
        let note = failed_note(
            Path::new("/work/app"),
            "it could not be started: /work/bin\u{1b}[2J/codegraph is gone",
        );
        assert!(
            !note.contains('\u{1b}') && note.contains("/work/bin\\u{001B}[2J/codegraph"),
            "{note:?}"
        );

        let dir = TempDir::new("escaped-sub-projects");
        let launch = git_root(&dir.path().join("launch"));
        let init = Arc::new(Counting::default());
        let mut call = bare_call(&launch);
        call.explicit = true;
        call.candidates = vec![launch.join("sub\u{1b}[2J")];
        let admission = session(&launch, &init).admit_with(
            &call,
            root_guard::indexable_root_refusal,
            &Recorder::default(),
        );
        let Admission::Note(note) = admission else {
            panic!("{admission:?}");
        };
        assert!(
            note.contains("indexed sub-projects were found below "),
            "{note:?}"
        );
        assert!(
            !note.contains('\u{1b}') && note.contains("sub\\u{001B}[2J"),
            "{note:?}"
        );
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
    }

    /// The text of an error the git-root check meets, as one naming a folder
    /// whose name holds an escape sequence would hold it.
    const ESCAPED_ERROR: &str = "denied by \u{1b}[2J";

    /// The real file system, except that inspecting a `.git` entry fails
    /// when `entry` is set, and reading a file fails when `read` is, each
    /// with [`ESCAPED_ERROR`].
    struct Failing {
        entry: bool,
        read: bool,
    }

    impl super::GitFs for Failing {
        fn entry(&self, path: &Path) -> std::io::Result<super::EntryKind> {
            if self.entry && path.file_name() == Some(std::ffi::OsStr::new(".git")) {
                return Err(std::io::Error::other(ESCAPED_ERROR));
            }
            super::RealGitFs.entry(path)
        }

        fn read(&self, path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
            if self.read {
                return Err(std::io::Error::other(ESCAPED_ERROR));
            }
            super::RealGitFs.read(path, max_bytes)
        }
    }

    /// The note `launch` gets from a session whose git-root check sees the
    /// file system through `git`, with no build started.
    fn note_seeing(launch: &Path, git: &dyn super::GitFs) -> String {
        let init = Arc::new(Counting::default());
        let admission = session(launch, &init).admit_with(&bare_call(launch), refuses_nothing, git);
        let Admission::Note(note) = admission else {
            panic!("{}: {admission:?}", launch.display());
        };
        assert_eq!(init.0.load(Ordering::SeqCst), 0, "{note}");
        note
    }

    /// `note` says `says` and quotes [`ESCAPED_ERROR`] after it escaped.
    fn assert_quotes_the_error_escaped(note: &str, says: &str) {
        let quoted = note
            .find(says)
            .map(|at| &note[at + says.len()..])
            .unwrap_or_else(|| panic!("{says:?} is not in {note:?}"));
        assert!(!note.contains('\u{1b}'), "a raw ESC in {note:?}");
        assert!(quoted.contains("denied by \\u{001B}[2J"), "{note:?}");
    }

    /// An error inspecting the launch folder's `.git` is quoted with its
    /// control characters escaped.
    #[test]
    fn an_error_inspecting_the_git_directory_is_quoted_escaped() {
        let dir = TempDir::new("escaped-inspect");
        let launch = git_root(&dir.path().join("launch"));
        let note = note_seeing(
            &launch,
            &Failing {
                entry: true,
                read: false,
            },
        );
        assert_quotes_the_error_escaped(&note, "cannot inspect ");
    }

    /// An error reading the launch folder's `HEAD` is quoted with its
    /// control characters escaped.
    #[test]
    fn an_error_reading_head_is_quoted_escaped() {
        let dir = TempDir::new("escaped-head");
        let launch = git_root(&dir.path().join("launch"));
        let note = note_seeing(
            &launch,
            &Failing {
                entry: false,
                read: true,
            },
        );
        assert_quotes_the_error_escaped(&note, "cannot read ");
    }

    /// The error that leaves the launch folder's index location unresolved,
    /// here that a folder named with an escape sequence is gone, is quoted
    /// with its control characters escaped.
    #[test]
    fn an_index_location_that_cannot_be_resolved_is_quoted_escaped() {
        let dir = TempDir::new("escaped-location");
        let launch = dir.path().join("gone\u{1b}[2J");
        let note = note_seeing(&launch, &Recorder::default());
        let says = " cannot be resolved: ";
        let quoted = note
            .find(says)
            .map(|at| &note[at + says.len()..])
            .unwrap_or_else(|| panic!("{says:?} is not in {note:?}"));
        assert!(!note.contains('\u{1b}'), "a raw ESC in {note:?}");
        assert!(quoted.contains("gone\\u{001B}[2J"), "{note:?}");
    }

    /// The launch folder reached through another spelling is the launch
    /// folder: a link on Unix, a case-insensitive spelling where the file
    /// system ignores case. Another folder is not.
    #[test]
    fn the_launch_folder_is_compared_by_identity() {
        let dir = TempDir::new("identity");
        let launch = git_root(&dir.path().join("Launch"));
        let other = git_root(&dir.path().join("other"));
        assert!(same_directory(&launch, &launch));
        assert!(!same_directory(&other, &launch));
        assert!(!same_directory(&dir.path().join("missing"), &launch));
        #[cfg(unix)]
        {
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&launch, &alias).unwrap();
            assert!(
                same_directory(&alias, &launch),
                "a link to the launch folder"
            );
            let init = Arc::new(Counting::default());
            let mut call = bare_call(&alias);
            call.explicit = true;
            let admission = session(&launch, &init).admit_with(
                &call,
                root_guard::indexable_root_refusal,
                &Recorder::default(),
            );
            assert!(
                matches!(admission, Admission::Started { .. }),
                "{admission:?}"
            );
            assert_eq!(init.0.load(Ordering::SeqCst), 1);
        }
        #[cfg(any(windows, target_os = "macos"))]
        {
            let upper = dir.path().join("LAUNCH");
            assert!(same_directory(&upper, &launch), "another case of the name");
        }
    }

    /// A call about another folder, a session without a default project, a
    /// session that serves an indexed project, and a root with indexed
    /// sub-projects build nothing; without `projectPath` the sub-projects stay
    /// the whole answer.
    #[test]
    fn calls_outside_the_launch_folder_or_beside_an_index_build_nothing() {
        let dir = TempDir::new("scope");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let init = Arc::new(Counting::default());
        let session = session(&launch, &init);
        let admit = |call: &CallFacts| {
            session.admit_with(
                call,
                root_guard::indexable_root_refusal,
                &Recorder::default(),
            )
        };
        let note = |admission: Admission| match admission {
            Admission::Note(note) => note,
            other => panic!("{other:?}"),
        };

        let mut call = bare_call(&other);
        call.explicit = true;
        let refused = note(admit(&call));
        assert!(
            refused.contains("runs only for the folder this session started in"),
            "{refused}"
        );
        let mut call = bare_call(&launch);
        call.target = None;
        assert!(note(admit(&call)).contains("no default project"));
        let mut call = bare_call(&launch);
        call.indexed_default = Some(other.clone());
        assert!(note(admit(&call)).contains("already serves the indexed project"));
        let mut call = bare_call(&launch);
        call.candidates = vec![launch.join("service")];
        assert!(matches!(admit(&call), Admission::Unchanged));
        call.explicit = true;
        let refused = note(admit(&call));
        assert!(
            refused.contains("indexed sub-projects were found below"),
            "{refused}"
        );
        assert!(refused.contains("service"), "{refused}");
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
        assert!(!launch.join(".codegraph").exists());
    }

    /// A call that found no index, about a launch folder whose index another
    /// process published since, resolves again: nothing is built, and no
    /// note says the index is incomplete.
    #[test]
    fn an_index_published_after_the_call_found_none_is_resolved_again() {
        let dir = TempDir::new("published");
        let launch = git_root(&dir.path().join("launch"));
        let (paths, lease) = building_with_database(&launch);
        publish_index_state(&paths, &lease, StatePhase::Current).unwrap();
        drop(lease);
        let init = Arc::new(Counting::default());
        let admission = session(&launch, &init).admit_with(
            &bare_call(&launch),
            root_guard::indexable_root_refusal,
            &Recorder::default(),
        );
        assert!(matches!(admission, Admission::Resolve), "{admission:?}");
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
    }

    /// A call that resolved to the launch folder's `building` index does not
    /// open it. While another process holds the index lock the call hears
    /// so, even after a build of this session failed; once nobody holds it,
    /// the call hears how this session's build failed. A call about another
    /// folder, in a session whose build did not fail, or about a current
    /// index opens the index as before.
    #[test]
    fn a_building_launch_index_is_answered_without_opening_it() {
        let dir = TempDir::new("unfinished");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let init = Arc::new(Counting::default());
        let session = session(&launch, &init);
        let (paths, lease) = building_with_database(&launch);
        let _other = building_with_database(&other);
        let project = paths.project().to_path_buf();
        let busy = Some(Unfinished::Busy(project.clone()));
        assert_eq!(session.unfinished_index(&launch), busy);
        assert_eq!(session.unfinished_index(&other), None, "another folder");
        #[cfg(unix)]
        {
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&launch, &alias).unwrap();
            assert_eq!(session.unfinished_index(&alias), busy, "a link to it");
        }
        let failed = || Attempt::Failed {
            project: project.clone(),
            detail: "exit status 101".to_string(),
        };
        *session.attempt() = failed();
        assert_eq!(session.unfinished_index(&launch), busy, "held first");
        drop(lease);
        assert_eq!(
            session.unfinished_index(&launch),
            Some(Unfinished::Failed(failed_note(&project, "exit status 101")))
        );
        *session.attempt() = Attempt::None;
        assert_eq!(session.unfinished_index(&launch), None, "no failure");
        let deadline = Instant::now() + Duration::from_secs(10);
        let lease = IndexLease::acquire_exclusive_existing(&paths, deadline, || false).unwrap();
        publish_index_state(&paths, &lease, StatePhase::Current).unwrap();
        drop(lease);
        *session.attempt() = failed();
        assert_eq!(session.unfinished_index(&launch), None, "current");
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
    }

    /// A root the client reports that the root guard refuses, as it refuses
    /// a system folder and, on Windows, a network or device path before it
    /// asks the file system anything, is not resolved to be compared with
    /// the launch folder, as adoption does not probe it. No folder is
    /// compared while the session's attempt is held, so a slow comparison
    /// keeps no other call of the session waiting.
    #[test]
    fn refused_roots_are_not_resolved_and_no_root_is_compared_under_the_attempt() {
        let dir = TempDir::new("roots-refused");
        let launch = git_root(&dir.path().join("launch"));
        let mut refused = vec![PathBuf::from(if cfg!(windows) {
            r"C:\Windows"
        } else {
            "/etc"
        })];
        if cfg!(windows) {
            refused.extend(
                [
                    r"\\fileserver\share\repo",
                    "//fileserver/share/repo",
                    r"\\?\UNC\fileserver\share\repo",
                    r"\\.\pipe\repo",
                ]
                .map(PathBuf::from),
            );
        }
        for root in &refused {
            assert!(
                root_guard::sensitive_refusal(root).is_some(),
                "{}",
                root.display()
            );
        }
        let init = Arc::new(Counting::default());
        let session = session(&launch, &init);
        let compared = Mutex::new(Vec::new());
        let probe = |left: &Path, right: &Path| {
            let attempt_free = session.attempt.try_lock().is_ok();
            compared
                .lock()
                .unwrap()
                .push((left.to_path_buf(), attempt_free));
            same_directory(left, right)
        };
        let admit = |roots: &[PathBuf]| {
            let mut call = bare_call(&launch);
            call.roots = RootsSeen::Reported {
                roots: roots.to_vec(),
                reported: roots.len(),
            };
            session.admit_comparing(
                &call,
                root_guard::indexable_root_refusal,
                &Recorder::default(),
                &probe,
            )
        };
        match admit(&refused) {
            Admission::Note(note) => assert!(
                note.contains("the workspace roots the client reported do not include"),
                "{note}"
            ),
            other => panic!("{other:?}"),
        }
        let mut with_launch = refused.clone();
        with_launch.push(launch.clone());
        let admission = admit(&with_launch);
        assert!(
            matches!(admission, Admission::Started { .. }),
            "{admission:?}"
        );
        let compared = compared.lock().unwrap().clone();
        for (folder, attempt_free) in &compared {
            assert!(
                !refused.contains(folder),
                "a refused root was resolved: {}",
                folder.display()
            );
            assert!(
                attempt_free,
                "{} was compared while the attempt was held",
                folder.display()
            );
        }
        assert!(
            compared.iter().any(|(folder, _)| folder == &launch),
            "{compared:?}"
        );
        assert_eq!(init.0.load(Ordering::SeqCst), 1);
    }

    /// The check a call makes before it waits for the client's roots gives
    /// the note admission gives a call about another folder, a call about
    /// none, and any call in a session whose launch folder is refused, and
    /// lets a call about the launch folder go on to wait.
    #[test]
    fn the_check_before_the_roots_wait_answers_as_admission_does() {
        let dir = TempDir::new("pre-wait");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let system = PathBuf::from(if cfg!(windows) { r"C:\Windows" } else { "/etc" });
        let init = Arc::new(Counting::default());
        for (start, target) in [
            (&launch, Some(&other)),
            (&launch, None),
            (&system, Some(&other)),
            (&system, Some(&system)),
        ] {
            let session = session(start, &init);
            let mut call = bare_call(&other);
            call.target = target.cloned();
            let before = session.launch_refusal(call.target.as_deref());
            let admitted = match session.admit_with(
                &call,
                root_guard::indexable_root_refusal,
                &Recorder::default(),
            ) {
                Admission::Note(note) => note,
                other => panic!("{other:?}"),
            };
            assert_eq!(
                before.as_deref(),
                Some(admitted.as_str()),
                "{} {target:?}",
                start.display()
            );
        }
        assert_eq!(
            session(&launch, &init).launch_refusal(Some(launch.as_path())),
            None
        );
        assert_eq!(init.0.load(Ordering::SeqCst), 0);
    }
}

#[cfg(test)]
mod namespace_tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use codegraph_core::IndexPaths;
    use codegraph_store::{IndexLease, StatePhase, publish_index_state};

    use super::test_support::TempDir;
    use super::{Namespace, namespace_check};

    fn index_paths(dir: &TempDir) -> IndexPaths {
        IndexPaths::resolve(dir.path(), None).unwrap()
    }

    fn refused(paths: &IndexPaths) -> String {
        match namespace_check(paths) {
            Namespace::Refused(reason) => reason,
            other => panic!("{other:?}"),
        }
    }

    fn exclusive(paths: &IndexPaths) -> IndexLease {
        let deadline = Instant::now() + Duration::from_secs(10);
        if paths.permanent_lock().exists() {
            IndexLease::acquire_exclusive_existing(paths, deadline, || false).unwrap()
        } else {
            IndexLease::create_exclusive(paths, deadline, || false).unwrap()
        }
    }

    #[test]
    fn a_missing_namespace_may_be_built_unless_another_process_holds_it() {
        let dir = TempDir::new("ns-missing");
        let paths = index_paths(&dir);
        assert_eq!(namespace_check(&paths), Namespace::Missing, "no index root");
        let lease = exclusive(&paths);
        assert_eq!(namespace_check(&paths), Namespace::Busy, "a held lock");
        drop(lease);
        assert_eq!(namespace_check(&paths), Namespace::Missing, "a free lock");

        // An index root with nothing in it, as a daemon start that failed
        // leaves it.
        let dir = TempDir::new("ns-lockless");
        let paths = index_paths(&dir);
        fs::create_dir(paths.current_root()).unwrap();
        assert_eq!(
            namespace_check(&paths),
            Namespace::Missing,
            "a lockless root"
        );
    }

    #[test]
    fn a_build_that_runs_is_busy_and_one_that_ended_is_refused() {
        let dir = TempDir::new("ns-building");
        let paths = index_paths(&dir);
        let lease = exclusive(&paths);
        publish_index_state(&paths, &lease, StatePhase::Building).unwrap();
        assert_eq!(namespace_check(&paths), Namespace::Busy);
        drop(lease);
        assert!(refused(&paths).contains("did not finish"));
    }

    /// The `-wal` and `-shm` files beside the database.
    fn sidecars(paths: &IndexPaths) -> [std::path::PathBuf; 2] {
        ["-wal", "-shm"].map(|suffix| {
            let mut sidecar = paths.current_db().into_os_string();
            sidecar.push(suffix);
            sidecar.into()
        })
    }

    /// A build creates the database right after it publishes `building`, so
    /// a running build is a `building` state with its database: busy while
    /// its process holds the lock, an unfinished build once nobody does.
    #[test]
    fn a_build_that_created_its_database_is_busy_while_it_runs_and_refused_once_it_ended() {
        let dir = TempDir::new("ns-building-db");
        let paths = index_paths(&dir);
        let lease = exclusive(&paths);
        publish_index_state(&paths, &lease, StatePhase::Building).unwrap();
        fs::write(paths.current_db(), b"").unwrap();
        assert_eq!(namespace_check(&paths), Namespace::Busy, "its database");
        for sidecar in sidecars(&paths) {
            fs::write(sidecar, b"").unwrap();
        }
        assert_eq!(namespace_check(&paths), Namespace::Busy, "and sidecars");
        drop(lease);
        let reason = refused(&paths);
        assert!(
            reason.contains("did not finish") && !reason.contains("database file"),
            "{reason}"
        );
    }

    /// A current index with its database, as another process published it
    /// after the call found none, is ready: with its builder still holding
    /// the lock, and beside the sidecars a live reader leaves.
    #[test]
    fn a_current_index_with_its_database_is_ready() {
        let dir = TempDir::new("ns-current");
        let paths = index_paths(&dir);
        let lease = exclusive(&paths);
        publish_index_state(&paths, &lease, StatePhase::Building).unwrap();
        fs::write(paths.current_db(), b"").unwrap();
        publish_index_state(&paths, &lease, StatePhase::Current).unwrap();
        assert_eq!(namespace_check(&paths), Namespace::Ready, "lock held");
        drop(lease);
        assert_eq!(namespace_check(&paths), Namespace::Ready, "lock free");
        for sidecar in sidecars(&paths) {
            fs::write(sidecar, b"").unwrap();
        }
        assert_eq!(namespace_check(&paths), Namespace::Ready, "sidecars");
    }

    #[test]
    fn database_files_without_state_the_tombstone_and_lost_databases_are_refused() {
        for artifact in ["codegraph.db", "codegraph.db-wal", "codegraph.db-shm"] {
            let dir = TempDir::new("ns-stray");
            let paths = index_paths(&dir);
            fs::create_dir(paths.current_root()).unwrap();
            fs::write(paths.current_root().join(artifact), b"").unwrap();
            let reason = refused(&paths);
            assert!(
                reason.contains("database file without a complete index"),
                "{reason}"
            );
            assert!(reason.contains(artifact), "{reason}");
        }
        let dir = TempDir::new("ns-tombstone");
        let paths = index_paths(&dir);
        fs::create_dir(paths.current_root()).unwrap();
        fs::write(paths.tombstone(), b"uninitialized\n").unwrap();
        assert!(refused(&paths).contains("codegraph uninit --force"));

        let dir = TempDir::new("ns-lost-db");
        let paths = index_paths(&dir);
        let lease = exclusive(&paths);
        publish_index_state(&paths, &lease, StatePhase::Building).unwrap();
        publish_index_state(&paths, &lease, StatePhase::Current).unwrap();
        drop(lease);
        assert!(refused(&paths).contains("database is missing"));
    }
}

#[cfg(test)]
pub(crate) mod session_support {
    //! A stdio handler with automatic initialization, a client over an
    //! in-memory stream, and an initializer whose builds end when a test
    //! says.

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;
    use serde_json::Value;

    use super::{AutoInit, AutoInitPolicy, AutoInitializer, BuildExit, BuildWaiter};
    use crate::rmcp_handler::CodeGraphHandler;

    pub(crate) const ASK_BEFORE_INIT: &str = "If the project has no CodeGraph index yet, tell the user so, offer to run `codegraph init .` in the project directory, and do not run it without the user's consent.";
    pub(crate) const BUILDING: &str = "CodeGraph is building the index for ";
    /// The answer while the index lock is held, after the folder.
    pub(crate) const BUSY: &str = " is being built or changed now, so this session did not start a build. Retry this call shortly; codegraph_status reports when it is ready.";
    /// The answer to the call whose own build stepped aside for the holder
    /// of the index lock, after the folder.
    pub(crate) const STEPPED_ASIDE: &str = " is being built or changed now, so the build this session started stepped aside. Retry this call shortly; codegraph_status reports when it is ready.";

    /// Builds that end when the test sends an exit; a build waiting when the
    /// test drops its sender fails.
    pub(crate) struct FakeInit {
        pub(crate) starts: AtomicUsize,
        pub(crate) projects: Mutex<Vec<PathBuf>>,
        /// The identity each build was started with, in order.
        pub(crate) identities: Mutex<Vec<String>>,
        pub(crate) replaced: AtomicBool,
        /// What a build does when it starts, as `codegraph init` writes.
        pub(crate) on_start: Option<fn(&Path)>,
        exits: Arc<Mutex<mpsc::Receiver<BuildExit>>>,
    }

    impl FakeInit {
        pub(crate) fn new(on_start: Option<fn(&Path)>) -> (Arc<Self>, mpsc::Sender<BuildExit>) {
            let (sender, exits) = mpsc::channel();
            let init = Arc::new(Self {
                starts: AtomicUsize::new(0),
                projects: Mutex::new(Vec::new()),
                identities: Mutex::new(Vec::new()),
                replaced: AtomicBool::new(false),
                on_start,
                exits: Arc::new(Mutex::new(exits)),
            });
            (init, sender)
        }

        pub(crate) fn starts(&self) -> usize {
            self.starts.load(Ordering::SeqCst)
        }
    }

    impl AutoInitializer for FakeInit {
        fn install_replaced(&self) -> bool {
            self.replaced.load(Ordering::SeqCst)
        }

        fn start(&self, project: &Path, identity: &str) -> std::io::Result<BuildWaiter> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            self.projects.lock().unwrap().push(project.to_path_buf());
            self.identities.lock().unwrap().push(identity.to_string());
            if let Some(on_start) = self.on_start {
                on_start(project);
            }
            let exits = Arc::clone(&self.exits);
            Ok(Box::new(move || {
                exits.lock().unwrap().recv().unwrap_or(BuildExit::Failed {
                    detail: "the test ended".to_string(),
                })
            }))
        }
    }

    /// A stdio handler started in `launch`, with the policy when `wait` is
    /// given.
    pub(crate) fn handler(
        launch: &Path,
        wait: Option<Duration>,
        init: &Arc<FakeInit>,
    ) -> CodeGraphHandler {
        let auto_init = AutoInit {
            policy: wait.map(|wait| AutoInitPolicy {
                launch_root: launch.to_path_buf(),
                wait,
            }),
            initializer: Arc::clone(init) as Arc<dyn AutoInitializer>,
        };
        CodeGraphHandler::serve_with_roots_and_auto_init(
            Some(launch.to_path_buf()),
            Some(launch.to_path_buf()),
            None,
            auto_init,
        )
    }

    /// [`handler`] with the policy, whose automatic initialization counts on
    /// the tool timeout `tool_timeout`.
    pub(crate) fn handler_under(
        launch: &Path,
        wait: Duration,
        init: &Arc<FakeInit>,
        tool_timeout: Option<Duration>,
    ) -> CodeGraphHandler {
        let auto_init = AutoInit {
            policy: Some(AutoInitPolicy {
                launch_root: launch.to_path_buf(),
                wait,
            }),
            initializer: Arc::clone(init) as Arc<dyn AutoInitializer>,
        };
        CodeGraphHandler::serve_with_auto_init_under(
            Some(launch.to_path_buf()),
            Some(launch.to_path_buf()),
            None,
            auto_init,
            tool_timeout,
        )
    }

    pub(crate) fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Serve `handler` to a client `client` over an in-memory stream.
    pub(crate) async fn connect<C: rmcp::ClientHandler>(
        handler: CodeGraphHandler,
        client: C,
    ) -> (
        rmcp::service::RunningService<rmcp::RoleClient, C>,
        tokio::task::JoinHandle<()>,
    ) {
        let (client_io, server_io) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(async move {
            if let Ok(running) = handler.serve(server_io).await {
                let _ = running.waiting().await;
            }
        });
        let client = client.serve(client_io).await.expect("client handshake");
        (client, server)
    }

    pub(crate) fn params(tool: &str, arguments: Value) -> CallToolRequestParams {
        CallToolRequestParams::new(tool.to_string())
            .with_arguments(arguments.as_object().cloned().unwrap_or_default())
    }

    /// A call's text and whether it is a tool error.
    pub(crate) async fn call(
        peer: &rmcp::service::Peer<rmcp::RoleClient>,
        tool: &str,
        arguments: Value,
    ) -> (String, bool) {
        let result = peer
            .call_tool(params(tool, arguments))
            .await
            .expect("a tool result");
        let text = result
            .content
            .iter()
            .filter_map(|content| content.as_text().map(|text| text.text.clone()))
            .collect::<String>();
        (text, result.is_error == Some(true))
    }
}

#[cfg(test)]
mod session_tests {
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use rmcp::model::ClientConfig;
    use serde_json::json;

    use super::session_support::{
        ASK_BEFORE_INIT, BUILDING, BUSY, FakeInit, STEPPED_ASIDE, call, connect, handler,
        handler_under, runtime,
    };
    use super::test_support::{TempDir, building_with_database, git_root};
    use super::{BuildExit, shown};

    /// What a build that failed after it created the database leaves: the
    /// index `building` with its database, and nobody holding its lock.
    fn leave_an_unfinished_build(project: &Path) {
        drop(building_with_database(project));
    }

    /// What `codegraph init` leaves: a current index of the mini corpus.
    pub(super) fn write_mini_index(project: &Path) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let paths = codegraph_core::IndexPaths::resolve(project, None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::copy(
            root.join("reference/golden/mini/colby.db"),
            paths.current_db(),
        )
        .unwrap();
        let fixtures = root.join("crates/codegraph-bench/fixtures/mini");
        for relative in ["src/app.ts", "src/math.ts"] {
            let to = project.join(relative);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(fixtures.join(relative), &to).unwrap();
        }
        codegraph_store::test_support::finalize_current_test_fixture(&paths).unwrap();
    }

    #[test]
    fn concurrent_calls_start_one_build() {
        let dir = TempDir::new("one-build");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::ZERO), &init),
                ClientConfig::default(),
            )
            .await;
            let mut calls = tokio::task::JoinSet::new();
            for _ in 0..8 {
                let peer = client.peer().clone();
                calls.spawn(async move { call(&peer, "codegraph_status", json!({})).await });
            }
            while let Some(answer) = calls.join_next().await {
                let (text, is_error) = answer.unwrap();
                assert!(text.starts_with(BUILDING) && !is_error, "{text}");
            }
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1, "one build for eight calls");
        drop(exits);
    }

    /// The build is started for the canonical launch folder, with the
    /// identity of the folder the session checked, so the build can refuse a
    /// folder that resolves to another one by the time it runs.
    #[test]
    fn a_build_is_started_with_the_identity_of_the_folder_the_session_checked() {
        let dir = TempDir::new("identity");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::ZERO), &init),
                ClientConfig::default(),
            )
            .await;
            let (text, is_error) = call(client.peer(), "codegraph_status", json!({})).await;
            assert!(text.starts_with(BUILDING) && !is_error, "{text}");
            let _ = client.cancel().await;
            let _ = server.await;
        });
        let checked = codegraph_core::IndexPaths::resolve(&launch, None).unwrap();
        assert_eq!(
            *init.projects.lock().unwrap(),
            [checked.project().to_path_buf()]
        );
        assert_eq!(
            *init.identities.lock().unwrap(),
            [checked.project_identity().to_string()]
        );
        drop(exits);
    }

    #[test]
    fn a_build_that_does_not_finish_is_answered_within_the_wait() {
        let dir = TempDir::new("wait");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        let wait = Duration::from_millis(1000);
        runtime().block_on(async {
            let (client, server) =
                connect(handler(&launch, Some(wait), &init), ClientConfig::default()).await;
            let asked = Instant::now();
            let (text, is_error) =
                call(client.peer(), "codegraph_search", json!({ "query": "add" })).await;
            let took = asked.elapsed();
            assert!(text.starts_with(BUILDING) && !is_error, "{text}");
            assert!(took >= wait, "the first call waits for the build: {took:?}");
            assert!(
                took <= wait + Duration::from_millis(500),
                "it took {took:?}"
            );
            let asked = Instant::now();
            let arguments = json!({ "query": "add", "projectPath": launch.to_str().unwrap() });
            let (text, is_error) = call(client.peer(), "codegraph_search", arguments).await;
            assert!(text.contains(BUILDING) && is_error, "{text}");
            assert!(asked.elapsed() < wait, "a later call answers at once");
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1);
        drop(exits);
    }

    /// The call that starts a build stops waiting for it one second before
    /// the session's tool timeout, however long the policy lets it wait.
    #[test]
    fn a_short_tool_timeout_ends_the_wait_for_the_build_a_second_early() {
        let dir = TempDir::new("build-timeout");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        let timeout = Duration::from_secs(2);
        runtime().block_on(async {
            let handler = handler_under(&launch, Duration::from_secs(15), &init, Some(timeout));
            let (client, server) = connect(handler, ClientConfig::default()).await;
            let asked = Instant::now();
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            let took = asked.elapsed();
            assert!(text.starts_with(BUILDING), "{text}");
            assert!(took < timeout, "answered after {took:?}");
            assert!(
                took + Duration::from_millis(100) >= timeout - Duration::from_secs(1),
                "answered after {took:?}"
            );
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1);
        drop(exits);
    }

    #[test]
    fn a_failed_build_is_not_retried_in_the_session() {
        let dir = TempDir::new("failed");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        exits
            .send(BuildExit::Failed {
                detail: "exit status 1".to_string(),
            })
            .unwrap();
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::from_secs(30)), &init),
                ClientConfig::default(),
            )
            .await;
            for id in 0..2 {
                let (text, is_error) = call(client.peer(), "codegraph_status", json!({})).await;
                assert!(
                    text.contains(
                        "did not finish (exit status 1); it is not retried in this session."
                    ) && text.ends_with(ASK_BEFORE_INIT)
                        && !is_error,
                    "call {id}: {text}"
                );
            }
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1, "a failure is not retried");
    }

    /// A build that failed after it created the database leaves an index
    /// every later call resolves to; those calls still get the not-indexed
    /// answer that says how the build ended, not a failure to open it.
    #[test]
    fn a_failed_build_that_left_its_database_keeps_its_answer() {
        let dir = TempDir::new("failed-db");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(Some(leave_an_unfinished_build));
        exits
            .send(BuildExit::Failed {
                detail: "exit status 101".to_string(),
            })
            .unwrap();
        let failed = "did not finish (exit status 101); it is not retried in this session.";
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::from_secs(30)), &init),
                ClientConfig::default(),
            )
            .await;
            for id in 0..2 {
                let (text, is_error) = call(client.peer(), "codegraph_status", json!({})).await;
                assert!(
                    text.starts_with("No indexed project resolved.")
                        && text.contains(failed)
                        && text.ends_with(ASK_BEFORE_INIT)
                        && !is_error,
                    "call {id}: {text}"
                );
            }
            let arguments = json!({ "query": "add", "projectPath": launch.to_str().unwrap() });
            let (text, is_error) = call(client.peer(), "codegraph_search", arguments).await;
            assert!(
                text.contains("No indexed project found for projectPath")
                    && text.contains(failed)
                    && text.ends_with(ASK_BEFORE_INIT)
                    && is_error,
                "{text}"
            );
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1, "a failure is not retried");
    }

    /// While another process builds the index, past creating its database,
    /// a call about the launch folder says so at once instead of waiting for
    /// the index lock, and starts nothing.
    #[test]
    fn a_build_another_process_runs_is_answered_at_once() {
        let dir = TempDir::new("elsewhere");
        let launch = git_root(dir.path());
        let (init, _exits) = FakeInit::new(None);
        let handler = handler(&launch, Some(Duration::from_secs(30)), &init);
        let (paths, lease) = building_with_database(&launch);
        let busy = format!("The CodeGraph index for {}{BUSY}", shown(paths.project()));
        runtime().block_on(async {
            let (client, server) = connect(handler, ClientConfig::default()).await;
            let asked = Instant::now();
            let (text, is_error) =
                call(client.peer(), "codegraph_search", json!({ "query": "add" })).await;
            assert!(text == busy && !is_error, "{text}");
            let arguments = json!({ "query": "add", "projectPath": launch.to_str().unwrap() });
            let (text, is_error) = call(client.peer(), "codegraph_search", arguments).await;
            assert!(text == format!("Error: {busy}") && is_error, "{text}");
            let took = asked.elapsed();
            assert!(
                took < Duration::from_secs(2),
                "both answered at once: {took:?}"
            );
            let _ = client.cancel().await;
            let _ = server.await;
        });
        drop(lease);
        assert_eq!(init.starts(), 0);
    }

    #[test]
    fn without_a_policy_the_initializer_is_never_called() {
        let dir = TempDir::new("no-policy");
        let launch = git_root(dir.path());
        let (init, _exits) = FakeInit::new(None);
        runtime().block_on(async {
            let (client, server) =
                connect(handler(&launch, None, &init), ClientConfig::default()).await;
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert!(
                text.starts_with("No indexed project resolved.")
                    && text.ends_with(ASK_BEFORE_INIT)
                    && !text.contains("Automatic initialization"),
                "{text}"
            );
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 0);
        assert!(!dir.path().join(".codegraph").exists());
    }

    #[test]
    fn a_build_that_succeeds_is_answered_from_its_index() {
        let dir = TempDir::new("built");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(Some(write_mini_index));
        exits.send(BuildExit::Succeeded).unwrap();
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::from_secs(30)), &init),
                ClientConfig::default(),
            )
            .await;
            for _ in 0..2 {
                let (text, is_error) =
                    call(client.peer(), "codegraph_search", json!({ "query": "add" })).await;
                assert!(!is_error && !text.contains(BUILDING), "{text}");
                assert!(text.contains("add"), "{text}");
            }
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1);
    }

    #[test]
    fn the_index_a_running_build_writes_is_not_read() {
        let dir = TempDir::new("running");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(Some(write_mini_index));
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::ZERO), &init),
                ClientConfig::default(),
            )
            .await;
            for _ in 0..2 {
                let (text, _) =
                    call(client.peer(), "codegraph_search", json!({ "query": "add" })).await;
                assert!(text.starts_with(BUILDING), "{text}");
            }
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 1);
        drop(exits);
    }

    #[test]
    fn a_build_that_stepped_aside_is_tried_again_and_a_replaced_install_builds_nothing() {
        let dir = TempDir::new("busy");
        let launch = git_root(dir.path());
        let (init, exits) = FakeInit::new(None);
        exits.send(BuildExit::Busy).unwrap();
        runtime().block_on(async {
            let (client, server) = connect(
                handler(&launch, Some(Duration::from_secs(30)), &init),
                ClientConfig::default(),
            )
            .await;
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert!(text.ends_with(STEPPED_ASIDE), "{text}");
            init.replaced.store(true, Ordering::SeqCst);
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert!(
                text.contains("was replaced") && text.ends_with(ASK_BEFORE_INIT),
                "{text}"
            );
            init.replaced.store(false, Ordering::SeqCst);
            exits.send(BuildExit::Busy).unwrap();
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert!(text.ends_with(STEPPED_ASIDE), "{text}");
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(
            init.starts(),
            2,
            "a build that stepped aside is tried again"
        );
    }

    /// A call whose checks panicked on their blocking thread hears that they
    /// failed, with the panic's message quoted without raw control
    /// characters.
    fn assert_checks_failed_escaped(text: &str) {
        assert!(
            text.contains("Automatic initialization did not run: its checks failed: "),
            "{text}"
        );
        assert!(!text.contains('\u{1b}'), "a raw ESC in {text:?}");
        assert!(
            text.contains("broke: "),
            "the panic's message is quoted: {text}"
        );
    }

    /// Panics when asked whether the process runs under WSL, with a message
    /// that holds an escape sequence.
    #[cfg(unix)]
    fn panics_when_asked_about_wsl() -> bool {
        panic!("the WSL check broke: \u{1b}[0m")
    }

    /// The check that a call is about the launch folder, which asks whether
    /// the process runs under WSL for a folder spelled as a Windows user
    /// folder, panics there.
    #[cfg(unix)]
    #[test]
    fn a_launch_check_that_panics_is_quoted_escaped() {
        let launch = Path::new("/mnt/c/Users/codegraph-escaped-panic");
        let (init, exits) = FakeInit::new(None);
        let mut served = handler(launch, Some(Duration::ZERO), &init);
        let session = served.auto_init_session_mut().expect("a policy");
        std::sync::Arc::get_mut(session).expect("a new session").wsl = panics_when_asked_about_wsl;
        runtime().block_on(async {
            let (client, server) = connect(served, ClientConfig::default()).await;
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert_checks_failed_escaped(&text);
            let _ = client.cancel().await;
            let _ = server.await;
        });
        assert_eq!(init.starts(), 0);
        drop(exits);
    }

    /// Checks the installation the session runs from by panicking, with a
    /// message that holds an escape sequence.
    struct PanickingInstallCheck;

    impl super::AutoInitializer for PanickingInstallCheck {
        fn install_replaced(&self) -> bool {
            panic!("the installation check broke: \u{1b}[0m")
        }

        fn start(&self, _project: &Path, _identity: &str) -> std::io::Result<super::BuildWaiter> {
            panic!("no build starts after the checks panicked")
        }
    }

    /// The checks before a build, which ask whether the installation was
    /// replaced, panic there.
    #[test]
    fn an_admission_check_that_panics_is_quoted_escaped() {
        let dir = TempDir::new("escaped-admission-panic");
        let launch = git_root(dir.path());
        let served = crate::rmcp_handler::CodeGraphHandler::serve_with_roots_and_auto_init(
            Some(launch.clone()),
            Some(launch.clone()),
            None,
            super::AutoInit {
                policy: Some(super::AutoInitPolicy {
                    launch_root: launch.clone(),
                    wait: Duration::ZERO,
                }),
                initializer: std::sync::Arc::new(PanickingInstallCheck),
            },
        );
        runtime().block_on(async {
            let (client, server) = connect(served, ClientConfig::default()).await;
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            assert_checks_failed_escaped(&text);
            let _ = client.cancel().await;
            let _ = server.await;
        });
    }
}

#[cfg(test)]
mod roots_tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rmcp::handler::client::ClientHandler;
    #[allow(deprecated)] // ListRootsResult/Root: SEP-2577 roots wire types.
    use rmcp::model::{
        ClientCapabilities, ClientConfig, Implementation, ListRootsResult, ProtocolVersion, Root,
    };
    use rmcp::service::{RequestContext, RoleClient};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    use tokio::sync::Notify;

    use super::ROOTS_WAIT;
    use super::session_support::{
        ASK_BEFORE_INIT, BUILDING, FakeInit, call, connect, handler, handler_under, runtime,
    };
    use super::session_tests::write_mini_index;
    use super::test_support::{TempDir, git_root};
    use crate::rmcp_handler::CodeGraphHandler;

    /// A client that declares roots and answers `roots/list` with `roots`,
    /// or never answers when `roots` is `None`.
    #[derive(Clone)]
    struct RootsClient {
        roots: Option<Vec<PathBuf>>,
    }

    impl ClientHandler for RootsClient {
        fn get_info(&self) -> ClientConfig {
            #[allow(deprecated)]
            let capabilities = ClientCapabilities::builder().enable_roots().build();
            ClientConfig::new(capabilities, Implementation::new("roots-client", "0"))
                .with_protocol_version(ProtocolVersion::V_2024_11_05)
        }

        #[allow(deprecated)]
        async fn list_roots(
            &self,
            _context: RequestContext<RoleClient>,
        ) -> Result<ListRootsResult, rmcp::ErrorData> {
            let Some(roots) = &self.roots else {
                return std::future::pending().await;
            };
            Ok(ListRootsResult::new(
                roots
                    .iter()
                    .map(|root| Root::new(format!("file://{}", root.display())).with_name("root"))
                    .collect(),
            ))
        }
    }

    /// What a call without `projectPath` gets from a session started in
    /// `launch` whose client reports `roots`, and how long it took.
    fn bare_answer(
        launch: &Path,
        roots: Option<Vec<PathBuf>>,
        init: &std::sync::Arc<FakeInit>,
    ) -> (String, Duration) {
        runtime().block_on(async {
            let (client, server) = connect(
                handler(launch, Some(Duration::ZERO), init),
                RootsClient { roots },
            )
            .await;
            let asked = Instant::now();
            let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
            let took = asked.elapsed();
            let _ = client.cancel().await;
            server.abort();
            (text, took)
        })
    }

    #[test]
    fn roots_that_include_the_launch_folder_allow_the_build() {
        let dir = TempDir::new("roots-in");
        let launch = git_root(&dir.path().join("launch"));
        let (init, _exits) = FakeInit::new(None);
        let (text, _) = bare_answer(&launch, Some(vec![launch.clone()]), &init);
        assert!(text.starts_with(BUILDING), "{text}");
        assert_eq!(init.starts(), 1);
    }

    /// What a session started in `launch` whose client reports `roots`
    /// answers a search without `projectPath` and then one whose
    /// `projectPath` is `launch`, each with whether it is a tool error.
    fn bare_and_launch_answers(
        launch: &Path,
        roots: Vec<PathBuf>,
        init: &std::sync::Arc<FakeInit>,
    ) -> [(String, bool); 2] {
        served_bare_and_launch_answers(
            handler(launch, Some(Duration::ZERO), init),
            RootsClient { roots: Some(roots) },
            launch,
        )
    }

    /// [`bare_and_launch_answers`] from `served`, a session started in
    /// `launch`, served to `client`.
    fn served_bare_and_launch_answers<C: ClientHandler>(
        served: CodeGraphHandler,
        client: C,
        launch: &Path,
    ) -> [(String, bool); 2] {
        runtime().block_on(async {
            let (client, server) = connect(served, client).await;
            let bare = call(client.peer(), "codegraph_search", json!({ "query": "add" })).await;
            let arguments = json!({ "query": "add", "projectPath": launch.to_str().unwrap() });
            let named = call(client.peer(), "codegraph_search", arguments).await;
            let _ = client.cancel().await;
            server.abort();
            [bare, named]
        })
    }

    /// A session that adopted the indexed root its client reported answers
    /// a call without `projectPath` from that root, and tells a call about
    /// the launch folder, which stays unindexed, that the adoption is why no
    /// index was built there. When the reported root is not indexed, nothing
    /// is adopted, and the same call hears that the roots leave the launch
    /// folder out.
    #[test]
    fn a_call_about_the_launch_folder_hears_that_the_clients_root_was_adopted() {
        let dir = TempDir::new("roots-adopted");
        let launch = git_root(&dir.path().join("launch"));
        let indexed = git_root(&dir.path().join("indexed"));
        write_mini_index(&indexed);
        let (init, _exits) = FakeInit::new(None);
        let [(bare, bare_error), (named, named_error)] =
            bare_and_launch_answers(&launch, vec![indexed.clone()], &init);
        assert!(!bare_error && bare.contains("### add ("), "{bare}");
        assert!(named_error, "{named}");
        assert!(
            named.contains(&format!(
                "Automatic initialization did not run: this session adopted the indexed workspace root the client reported, {}, ",
                super::shown(&indexed)
            )) && named.ends_with(ASK_BEFORE_INIT),
            "{named}"
        );

        let unindexed = git_root(&dir.path().join("unindexed"));
        let [(bare, _), (named, named_error)] =
            bare_and_launch_answers(&launch, vec![unindexed.clone()], &init);
        for text in [&bare, &named] {
            assert!(
                text.contains("Automatic initialization did not run: the workspace roots the client reported do not include ")
                    && !text.contains("this session adopted")
                    && text.ends_with(ASK_BEFORE_INIT),
                "{text}"
            );
        }
        assert!(named_error, "{named}");
        assert_eq!(init.starts(), 0);
        assert!(!launch.join(".codegraph").exists() && !unindexed.join(".codegraph").exists());
    }

    /// A client that reports its roots as `inner` does, once `gate` opens.
    struct GatedRootsClient {
        inner: RootsClient,
        gate: Arc<Notify>,
    }

    impl ClientHandler for GatedRootsClient {
        fn get_info(&self) -> ClientConfig {
            self.inner.get_info()
        }

        #[allow(deprecated)]
        async fn list_roots(
            &self,
            context: RequestContext<RoleClient>,
        ) -> Result<ListRootsResult, rmcp::ErrorData> {
            self.gate.notified().await;
            self.inner.list_roots(context).await
        }
    }

    /// The session adopts the indexed root its client reported after a
    /// call without `projectPath` found the launch folder unindexed, before
    /// automatic initialization takes up that call. The call is still
    /// answered from the adopted root, not told that automatic
    /// initialization runs only for the launch folder, and a call about the
    /// launch folder still hears that the adoption is why no index was built
    /// there. Each call is held after its resolution until the client
    /// answered `roots/list` and the session adopted the root.
    #[test]
    fn a_call_that_resolved_before_the_clients_root_was_adopted_is_answered_from_it() {
        let dir = TempDir::new("roots-adopted-mid-call");
        let launch = git_root(&dir.path().join("launch"));
        let indexed = git_root(&dir.path().join("indexed"));
        write_mini_index(&indexed);
        let (init, _exits) = FakeInit::new(None);
        let gate = Arc::new(Notify::new());
        let mut served = handler(&launch, Some(Duration::ZERO), &init);
        served.hold_calls_after_resolution(Arc::clone(&gate));
        let client = GatedRootsClient {
            inner: RootsClient {
                roots: Some(vec![indexed.clone()]),
            },
            gate,
        };
        let [(bare, bare_error), (named, named_error)] =
            served_bare_and_launch_answers(served, client, &launch);
        assert!(!bare_error && bare.contains("### add ("), "{bare}");
        assert!(named_error, "{named}");
        assert!(
            named.contains(&format!(
                "Automatic initialization did not run: this session adopted the indexed workspace root the client reported, {}, ",
                super::shown(&indexed)
            )) && named.ends_with(ASK_BEFORE_INIT),
            "{named}"
        );
        assert_eq!(init.starts(), 0);
        assert!(!launch.join(".codegraph").exists());
    }

    /// A client that declares roots and answers `roots/list` with roots of
    /// these URIs, whatever they name.
    struct UriRootsClient {
        uris: Vec<String>,
    }

    impl ClientHandler for UriRootsClient {
        fn get_info(&self) -> ClientConfig {
            #[allow(deprecated)]
            let capabilities = ClientCapabilities::builder().enable_roots().build();
            ClientConfig::new(capabilities, Implementation::new("uri-roots-client", "0"))
                .with_protocol_version(ProtocolVersion::V_2024_11_05)
        }

        #[allow(deprecated)]
        async fn list_roots(
            &self,
            _context: RequestContext<RoleClient>,
        ) -> Result<ListRootsResult, rmcp::ErrorData> {
            Ok(ListRootsResult::new(
                self.uris
                    .iter()
                    .map(|uri| Root::new(uri.clone()).with_name("root"))
                    .collect(),
            ))
        }
    }

    /// Roots whose URIs name no folder on this machine, as a remote
    /// workspace's do, refuse the build, and the answer says that none of
    /// them names a folder, not that the client reported none. One root that
    /// names another folder makes it the usual answer about the launch
    /// folder; an empty answer still says that there were none.
    #[test]
    fn roots_that_name_no_folder_refuse_the_build_and_say_so() {
        let dir = TempDir::new("roots-pathless");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let other_uri = format!("file://{}", other.display());
        let remote = "vscode-vfs://github/acme/app".to_string();
        let bare_file = "file://".to_string();
        let (init, _exits) = FakeInit::new(None);
        let none_names_a_folder = "Automatic initialization did not run: none of the workspace roots the client reported names a folder.";
        for (uris, says) in [
            (vec![remote.clone()], none_names_a_folder),
            (vec![bare_file.clone()], none_names_a_folder),
            (vec![remote.clone(), bare_file], none_names_a_folder),
            (
                vec![remote, other_uri],
                "Automatic initialization did not run: the workspace roots the client reported do not include ",
            ),
            (
                Vec::new(),
                "Automatic initialization did not run: the client reported no workspace roots.",
            ),
        ] {
            let text = runtime().block_on(async {
                let (client, server) = connect(
                    handler(&launch, Some(Duration::ZERO), &init),
                    UriRootsClient { uris: uris.clone() },
                )
                .await;
                let (text, _) = call(client.peer(), "codegraph_status", json!({})).await;
                let _ = client.cancel().await;
                server.abort();
                text
            });
            assert!(
                text.contains(says) && text.ends_with(ASK_BEFORE_INIT),
                "{uris:?}: {text}"
            );
        }
        assert_eq!(init.starts(), 0);
        assert!(!launch.join(".codegraph").exists());
    }

    #[test]
    fn roots_that_leave_the_launch_folder_out_refuse_the_build() {
        let dir = TempDir::new("roots-out");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let (init, _exits) = FakeInit::new(None);
        for roots in [vec![other.clone()], Vec::new()] {
            let (text, _) = bare_answer(&launch, Some(roots), &init);
            assert!(
                text.contains("Automatic initialization did not run: ")
                    && text.contains("workspace roots")
                    && text.ends_with(ASK_BEFORE_INIT),
                "{text}"
            );
        }
        assert_eq!(init.starts(), 0);
        assert!(!launch.join(".codegraph").exists() && !other.join(".codegraph").exists());
    }

    #[test]
    fn a_client_that_never_reports_its_roots_is_refused_after_the_wait() {
        let dir = TempDir::new("roots-never");
        let launch = git_root(dir.path());
        let (init, _exits) = FakeInit::new(None);
        let (text, took) = bare_answer(&launch, None, &init);
        assert!(
            text.contains("did not report its workspace roots") && text.ends_with(ASK_BEFORE_INIT),
            "{text}"
        );
        assert!(took >= ROOTS_WAIT - Duration::from_millis(100), "{took:?}");
        assert!(took <= ROOTS_WAIT + Duration::from_secs(2), "{took:?}");
        assert_eq!(init.starts(), 0);
    }

    /// What `tool` with `arguments` gets from `handler`, served to a client
    /// that reports `roots`, or never answers for `None`: its text, whether
    /// it is a tool error, and how long it took.
    fn timed_call(
        handler: CodeGraphHandler,
        roots: Option<Vec<PathBuf>>,
        tool: &str,
        arguments: Value,
    ) -> (String, bool, Duration) {
        runtime().block_on(async {
            let (client, server) = connect(handler, RootsClient { roots }).await;
            let asked = Instant::now();
            let (text, is_error) = call(client.peer(), tool, arguments).await;
            let took = asked.elapsed();
            let _ = client.cancel().await;
            server.abort();
            (text, is_error, took)
        })
    }

    /// A call stops waiting for the client's roots one second before its
    /// tool timeout when that comes before the session's wait ends, so it
    /// answers within the timeout.
    #[test]
    fn a_short_tool_timeout_ends_the_wait_for_the_roots_a_second_early() {
        for secs in [2, 1] {
            let timeout = Duration::from_secs(secs);
            let dir = TempDir::new("roots-timeout");
            let launch = git_root(dir.path());
            let (init, _exits) = FakeInit::new(None);
            let handler = handler_under(&launch, Duration::ZERO, &init, Some(timeout));
            let (text, _, took) = timed_call(handler, None, "codegraph_status", json!({}));
            assert!(
                took < timeout,
                "a {secs} s timeout, answered after {took:?}"
            );
            assert!(
                took + Duration::from_millis(100) >= timeout - Duration::from_secs(1),
                "a {secs} s timeout, answered after {took:?}"
            );
            assert!(
                text.contains("had not reported its workspace roots")
                    && text.ends_with(ASK_BEFORE_INIT),
                "{text}"
            );
            assert_eq!(init.starts(), 0);
        }
    }

    /// A call about another folder cannot start a build, so it does not wait
    /// for the client's roots: it is answered at once, and says why.
    #[test]
    fn a_call_about_another_folder_does_not_wait_for_the_roots() {
        let dir = TempDir::new("roots-elsewhere");
        let launch = git_root(&dir.path().join("launch"));
        let other = git_root(&dir.path().join("other"));
        let (init, _exits) = FakeInit::new(None);
        let arguments = json!({ "query": "add", "projectPath": other.to_str().unwrap() });
        let handler = handler(&launch, Some(Duration::ZERO), &init);
        let (text, is_error, took) = timed_call(handler, None, "codegraph_search", arguments);
        assert!(took < Duration::from_secs(1), "answered after {took:?}");
        assert!(
            is_error
                && text.contains("runs only for the folder this session started in")
                && text.ends_with(ASK_BEFORE_INIT),
            "{text}"
        );
        assert_eq!(init.starts(), 0);
        assert!(!other.join(".codegraph").exists());
    }

    /// A 2026-07-28 request has no handshake and no roots exchange.
    #[test]
    fn a_stateless_call_builds_without_a_roots_exchange() {
        let dir = TempDir::new("roots-stateless");
        let launch = git_root(dir.path());
        let (init, _exits) = FakeInit::new(None);
        let reply: Value = runtime().block_on(async {
            use rmcp::ServiceExt;
            let (client_io, server_io) = tokio::io::duplex(1 << 20);
            let served = handler(&launch, Some(Duration::ZERO), &init);
            let server = tokio::spawn(async move {
                if let Ok(running) = served.serve(server_io).await {
                    let _ = running.waiting().await;
                }
            });
            let (read, mut write) = tokio::io::split(client_io);
            let request = json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "codegraph_status",
                    "arguments": {},
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientCapabilities": { "roots": {} }
                    }
                }
            });
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            write.flush().await.unwrap();
            let mut lines = tokio::io::BufReader::new(read).lines();
            let reply = loop {
                let line = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
                    .await
                    .expect("a reply")
                    .unwrap()
                    .expect("the session stays open");
                let value: Value = serde_json::from_str(&line).unwrap();
                if value["id"] == json!(7) {
                    break value;
                }
            };
            server.abort();
            reply
        });
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.starts_with(BUILDING), "{reply}");
        assert_eq!(init.starts(), 1);
    }
}

#[cfg(test)]
mod shown_tests {
    use std::path::Path;

    use super::{busy_message, shown, stepped_aside_message};

    /// The answer while the index lock is held names no holder: it is
    /// another process, or this session's own catch-up upgrading the index.
    #[test]
    fn the_busy_answer_names_no_holder() {
        assert_eq!(
            busy_message(Path::new("/work/app")),
            "The CodeGraph index for /work/app is being built or changed now, so this session did not start a build. Retry this call shortly; codegraph_status reports when it is ready."
        );
    }

    /// The answer to the call whose build stepped aside says that this
    /// session started the build, and names no holder either.
    #[test]
    fn the_stepped_aside_answer_says_the_session_started_a_build() {
        assert_eq!(
            stepped_aside_message(Path::new("/work/app")),
            "The CodeGraph index for /work/app is being built or changed now, so the build this session started stepped aside. Retry this call shortly; codegraph_status reports when it is ready."
        );
    }

    /// A message shows a path with its control characters escaped and, on
    /// Windows, a canonical drive path without its `\\?\` prefix.
    #[test]
    fn messages_show_paths_escaped_and_without_the_verbatim_prefix() {
        assert_eq!(shown(Path::new("/a\nb")), "/a\\u{000A}b");
        assert_eq!(shown(Path::new("/plain/dir")), "/plain/dir");
        #[cfg(windows)]
        {
            assert_eq!(shown(Path::new(r"\\?\C:\Users\x")), r"C:\Users\x");
            assert_eq!(
                shown(Path::new(r"\\?\UNC\host\share\x")),
                r"\\?\UNC\host\share\x"
            );
        }
    }
}
