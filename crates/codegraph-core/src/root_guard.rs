//! Which folders CodeGraph refuses to use as a project root.
//!
//! One guard shared by every entry that opens, serves, watches or indexes a
//! project. It answers four questions about a path:
//!
//! - [`too_broad_refusal`]: the filesystem root or the home directory itself,
//!   too broad for a watcher, a daemon or a catch-up sync.
//! - [`sensitive_refusal`]: a system folder itself (`/etc`, `C:\Windows`), a
//!   credential folder in the home directory (`~/.ssh`) or anything below it,
//!   and on Windows any path that is not on a drive letter.
//! - [`indexable_root_refusal`]: everything a new index must not be built in:
//!   the two above, a proper ancestor of the home directory, and a Windows
//!   drive as WSL mounts it.
//! - [`unparsed_share_refusal`]: on Windows, a path as given that starts with
//!   two separators and names no share, for a caller that makes the path
//!   absolute before it asks the other three.
//!
//! A path is compared in two forms. The lexical form is the path made absolute
//! against the current directory with `.` and `..` folded, without asking the
//! file system; on Windows a path that starts with two separators and has no
//! prefix `Path` can parse is taken exactly as given. The real form is the
//! folder the path really names: its `fs::canonicalize`, or for a path that
//! does not exist yet, the real path of its nearest existing ancestor with the
//! rest appended. On Windows an NT-namespace path (`\??\C:\x`) is read as the
//! `\\?\` path it names and a drive designator that is not a letter (`+:\x`) as
//! a device path, both forms are compared in their plain spelling (`\\?\C:\x`
//! and `\\.\C:\x` are `C:\x`, `\\?\UNC\server\share` is `\\server\share`), and
//! a path whose either form is not on a drive letter (UNC, device and volume
//! names) is refused as a network or device path. A path that starts with two
//! separators counts as a share even where `Path` finds no prefix in it
//! (`\\server\`, `\\server\\share`): Win32 opens it on the server it names.
//! Made absolute with `Path` it would read as a folder on the current drive
//! (`C:\server`), so a caller that makes a path it was given absolute first
//! asks [`unparsed_share_refusal`] about the path as given, and
//! [`reads_against_current_dir`] tells it which paths the checks read against
//! the current directory. The lexical form is judged before the file system is
//! asked anything.
//! Paths compare component by component, ignoring case on Windows and macOS,
//! whose file systems ignore it by default. The home credential folders are
//! also compared by physical identity, which catches an alias whose spelling
//! matches none of them (a bind mount). Every comparison can only add a
//! refusal.

use std::borrow::Cow;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Why a path cannot be a project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RootRefusal {
    /// The filesystem root: `/`, `C:\`, `\\server\share\`.
    FilesystemRoot,
    /// The home directory itself.
    HomeDirectory,
    /// A proper ancestor of the home directory: `/home`, `/Users`, `C:\Users`.
    HomeAncestor,
    /// A Windows drive as WSL mounts it, exactly `/mnt/<letter>`.
    WslDriveRoot,
    /// A system folder itself; the folders below it are not refused.
    SensitiveSystem,
    /// A credential folder in the home directory, or anything below it.
    SensitiveHome,
    /// On Windows, a path that is not on a drive letter: a UNC share, a device
    /// or a volume name. A share can lead back to any local folder, and the
    /// path alone does not show which.
    NetworkPath,
}

/// A refused path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// Why it is refused.
    pub kind: RootRefusal,
    /// The path as given, made absolute against the current directory, with
    /// `.` and `..` folded. On Windows a path that starts with two separators
    /// and has no prefix `Path` can parse is kept exactly as given.
    pub spelled: PathBuf,
    /// The form the refusal was decided on, when it differs from `spelled`:
    /// the real path behind a link, or the plain spelling of a `\\?\` path.
    pub resolved: Option<PathBuf>,
}

/// Credential and configuration folders in the home directory. Each is refused
/// together with everything below it.
const SENSITIVE_HOME_DIRS: [&str; 6] = [".ssh", ".gnupg", ".aws", ".config", ".kube", ".docker"];

/// System folders refused as a root themselves; the folders below them are not.
#[cfg(not(windows))]
const SENSITIVE_SYSTEM_DIRS: [&str; 15] = [
    "/", "/etc", "/usr", "/bin", "/sbin", "/var", "/tmp", "/dev", "/proc", "/sys", "/root",
    "/boot", "/lib", "/lib64", "/opt",
];

/// System folders refused as a root themselves; `%SystemRoot%` and its
/// `System32` are added when the variable names a drive path.
#[cfg(windows)]
const SENSITIVE_SYSTEM_DIRS: [&str; 3] = [r"C:\", r"C:\Windows", r"C:\Windows\System32"];

/// How long the home credential folders' real paths and identities are reused.
/// The viewer re-checks its root on every file it reads, so they are not read
/// again per check, but a folder linked somewhere new is noticed soon.
const HOME_TTL: Duration = Duration::from_secs(2);

/// Whether paths compare ignoring case: NTFS and APFS ignore it by default.
const FOLD_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// The user's home directory: `USERPROFILE` on Windows, `HOME` elsewhere,
/// and when that variable is unset or empty, the home the system records for
/// the account (`std::env::home_dir`: the password database on Unix, the
/// profile directory on Windows), so a process started without the variable
/// still has its credential folders refused. `None` only when neither gives
/// one.
pub fn home_dir() -> Option<PathBuf> {
    home_dir_from(
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }),
        std::env::home_dir,
    )
}

/// [`home_dir`] from the variable's value and the account's recorded home.
fn home_dir_from(
    variable: Option<std::ffi::OsString>,
    account: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    match variable.filter(|value| !value.is_empty()) {
        Some(value) => Some(PathBuf::from(value)),
        None => account().filter(|home| !home.as_os_str().is_empty()),
    }
}

/// Why `path` is too broad for background services: it is the filesystem root
/// or the home directory itself. A folder below the home directory is not.
///
/// Unlike the other checks this never refuses a network path; on Windows such
/// a path is compared as spelled, without asking the file system.
pub fn too_broad_refusal(path: &Path) -> Option<Refused> {
    check(path, Check::TooBroad)
}

/// Why `path` is, or is inside, a folder CodeGraph never opens as a project:
/// a system folder itself, a home credential folder or anything below it, or
/// on Windows a network or device path. The home directory itself is refused
/// here only when it is one of those system folders, such as `/root`. The path
/// does not have to exist.
pub fn sensitive_refusal(path: &Path) -> Option<Refused> {
    check(path, Check::Sensitive)
}

/// Why no index may be built in `path`: everything [`too_broad_refusal`] and
/// [`sensitive_refusal`] refuse, a proper ancestor of the home directory, and
/// under WSL a Windows drive root (`/mnt/c`; `/mnt/c/proj` is fine).
pub fn indexable_root_refusal(path: &Path) -> Option<Refused> {
    check(path, Check::Indexable)
}

/// On Windows, why `path`, as given, is refused before it is made absolute:
/// it starts with two separators and `Path` finds no prefix in it, a share
/// with no share name such as `\\server\` or `//server//share/x`. Win32 opens
/// it on the server it names, while joining it to the current directory reads
/// it as a folder on the current drive (`C:\server`). A caller that makes a
/// path absolute before the other checks asks this first. The refusal is the
/// network-path refusal the other checks give for the same spelling. `None`
/// for any other path, and on every other platform. Nothing is read.
pub fn unparsed_share_refusal(path: &Path) -> Option<Refused> {
    is_unparsed_share(path).then(|| Refused {
        kind: RootRefusal::NetworkPath,
        spelled: path.to_path_buf(),
        resolved: None,
    })
}

/// Whether the checks read `path`, as given, against the current directory:
/// it is relative, and on Windows Win32 does not read it as an absolute path
/// either. An NT-namespace path (`\??\C:\x`), a drive designator that is not
/// a letter (`+:\x`) and a share `Path` finds no prefix in (`\\server\`) are
/// relative to `Path`, but the checks read each as the absolute path Win32
/// opens; joined to a folder, one would name a folder below it instead. A
/// caller that reads a relative path against a folder of its own joins only
/// a path this is true of. Nothing is read.
#[must_use]
pub fn reads_against_current_dir(path: &Path) -> bool {
    !is_unparsed_share(path) && !as_win32_reads_it(path).is_absolute()
}

/// Which question a check answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    TooBroad,
    Sensitive,
    Indexable,
}

/// A check in this process: its current directory, its home directory and the
/// real file system.
fn check(path: &Path, check: Check) -> Option<Refused> {
    let cwd = std::env::current_dir().ok();
    let given = Given::new(path, cwd.as_deref());
    // A network or device spelling is refused before anything is read, the
    // home folders included.
    if check != Check::TooBroad
        && let Some(refused) = given.network_refusal()
    {
        return Some(refused);
    }
    let home = home_dir().map(|home| {
        let home = joined(&home, cwd.as_deref());
        HOME_CACHE.get(&home, Instant::now(), || {
            HomeSet::build(&home, &RealFs, FOLD_CASE)
        })
    });
    let probe = Probe {
        fold: FOLD_CASE,
        fs: &RealFs,
        system: system_set(),
        home: home.as_deref(),
        wsl: &crate::wsl::is_wsl,
    };
    probe.run(&given, check)
}

/// What the checks ask of the file system, so a test can answer instead.
trait Fs {
    /// The real path (`fs::canonicalize`); `None` when it cannot be resolved.
    fn canonicalize(&self, path: &Path) -> Option<PathBuf>;
    /// The physical identity: device and inode on Unix, volume serial number
    /// and file id on Windows. `None` when it cannot be read.
    fn identity(&self, path: &Path) -> Option<Vec<u8>>;
}

struct RealFs;

impl Fs for RealFs {
    fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
        std::fs::canonicalize(path).ok()
    }

    fn identity(&self, path: &Path) -> Option<Vec<u8>> {
        crate::index_paths::identity_payload(path).ok()
    }
}

/// The system folders, as spelled and as their real paths (macOS keeps `/etc`,
/// `/tmp` and `/var` under `/private`). Read once: these folders do not move.
fn system_set() -> &'static SystemSet {
    static SYSTEM: OnceLock<SystemSet> = OnceLock::new();
    SYSTEM.get_or_init(|| SystemSet::build(&system_dirs(), &RealFs, FOLD_CASE))
}

fn system_dirs() -> Vec<PathBuf> {
    let dirs = SENSITIVE_SYSTEM_DIRS.iter().map(PathBuf::from);
    #[cfg(windows)]
    let dirs = dirs.chain(system_root_dirs());
    dirs.collect()
}

/// `%SystemRoot%` and its `System32`, when the variable names a drive path.
#[cfg(windows)]
fn system_root_dirs() -> Vec<PathBuf> {
    let Some(root) = std::env::var_os("SystemRoot").filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    let root = PathBuf::from(root);
    if !root.is_absolute() || !is_drive_path(&plain(&root)) {
        return Vec::new();
    }
    vec![root.join("System32"), root]
}

/// The credential folders of the last home directory checked, reused for
/// [`HOME_TTL`].
static HOME_CACHE: HomeCache = HomeCache::new();

struct HomeCache {
    slot: Mutex<Option<CachedHome>>,
}

struct CachedHome {
    home: PathBuf,
    expires: Instant,
    set: Arc<HomeSet>,
}

impl HomeCache {
    const fn new() -> Self {
        Self {
            slot: Mutex::new(None),
        }
    }

    /// The set for `home`: the cached one while it is fresh and for the same
    /// home directory, otherwise a new one from `build`, which replaces it.
    fn get(&self, home: &Path, now: Instant, build: impl FnOnce() -> HomeSet) -> Arc<HomeSet> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cached) = slot.as_ref()
            && cached.home == home
            && now < cached.expires
        {
            return Arc::clone(&cached.set);
        }
        let set = Arc::new(build());
        *slot = now.checked_add(HOME_TTL).map(|expires| CachedHome {
            home: home.to_path_buf(),
            expires,
            set: Arc::clone(&set),
        });
        set
    }
}

/// The path being checked, before the file system is asked anything.
struct Given {
    /// Absolute, `.` and `..` left in: what the file system resolves, so a
    /// link followed by `..` means what it means on disk. A share spelling
    /// `Path` finds no prefix in ([`is_unparsed_share`]) is kept as given.
    joined: PathBuf,
    /// Absolute with `.` and `..` folded: what a refusal shows. A share
    /// spelling `Path` finds no prefix in is kept as given, nothing folded.
    spelled: PathBuf,
    /// The lexical form compared: `spelled` in its plain spelling.
    lexical: PathBuf,
}

impl Given {
    fn new(path: &Path, cwd: Option<&Path>) -> Self {
        let joined = joined(path, cwd);
        if is_unparsed_share(&joined) {
            // `Path` finds no prefix to fold around: judged as given.
            return Self {
                spelled: joined.clone(),
                lexical: joined.clone(),
                joined,
            };
        }
        Self {
            spelled: fold_dots(&joined),
            lexical: plain(&joined),
            joined,
        }
    }

    /// A refusal decided on `form`.
    fn refused(&self, kind: RootRefusal, form: &Path) -> Refused {
        Refused {
            kind,
            spelled: self.spelled.clone(),
            resolved: (form != self.spelled.as_path()).then(|| form.to_path_buf()),
        }
    }

    /// On Windows, a lexical form that is not on a drive letter.
    fn network_refusal(&self) -> Option<Refused> {
        (!is_drive_path(&self.lexical))
            .then(|| self.refused(RootRefusal::NetworkPath, &self.lexical))
    }
}

/// The forms of a path that the checks compare.
struct Forms<'a> {
    given: &'a Given,
    /// The real path as the file system returned it (`\\?\` on Windows), for
    /// the identity comparison.
    real: Option<PathBuf>,
    /// The lexical form, then the real form when it is spelled differently,
    /// each with its key.
    compared: Vec<(PathBuf, Vec<OsString>)>,
}

impl<'a> Forms<'a> {
    fn new(
        given: &'a Given,
        real: Option<PathBuf>,
        real_plain: Option<PathBuf>,
        fold: bool,
    ) -> Self {
        let mut compared = vec![(given.lexical.clone(), key(&given.lexical, fold))];
        if let Some(real_plain) = real_plain
            && real_plain != given.lexical
        {
            let real_key = key(&real_plain, fold);
            compared.push((real_plain, real_key));
        }
        Self {
            given,
            real,
            compared,
        }
    }

    /// The first compared form whose key satisfies `matches`.
    fn find(&self, matches: impl Fn(&[OsString]) -> bool) -> Option<&Path> {
        self.compared
            .iter()
            .find(|(_, key)| matches(key))
            .map(|(form, _)| form.as_path())
    }
}

/// What a check compares against, and the file system it asks.
struct Probe<'a> {
    fold: bool,
    fs: &'a dyn Fs,
    system: &'a SystemSet,
    home: Option<&'a HomeSet>,
    wsl: &'a dyn Fn() -> bool,
}

impl Probe<'_> {
    fn run(&self, given: &Given, check: Check) -> Option<Refused> {
        let on_drive = is_drive_path(&given.lexical);
        if check != Check::TooBroad && !on_drive {
            return given.network_refusal();
        }
        // The too-broad check compares a network spelling as it is, without
        // asking the file system to resolve it.
        let real = if on_drive {
            real_path(&given.joined, self.fs)
        } else {
            None
        };
        let real_plain = real.as_deref().map(plain);
        if check != Check::TooBroad
            && let Some(real_plain) = &real_plain
            && !is_drive_path(real_plain)
        {
            return Some(given.refused(RootRefusal::NetworkPath, real_plain));
        }
        let forms = Forms::new(given, real, real_plain, self.fold);
        if check != Check::Sensitive
            && let Some(refused) = self.too_broad(&forms)
        {
            return Some(refused);
        }
        if check == Check::Indexable
            && let Some(refused) = self
                .home_ancestor(&forms)
                .or_else(|| self.wsl_drive_root(&forms))
        {
            return Some(refused);
        }
        if check == Check::TooBroad {
            return None;
        }
        self.sensitive(&forms)
    }

    /// The filesystem root, then the home directory itself.
    fn too_broad(&self, forms: &Forms<'_>) -> Option<Refused> {
        if let Some((form, _)) = forms
            .compared
            .iter()
            .find(|(form, _)| is_filesystem_root(form))
        {
            return Some(forms.given.refused(RootRefusal::FilesystemRoot, form));
        }
        let home = self.home?;
        let form = forms.find(|key| home.keys.iter().any(|home| home.as_slice() == key))?;
        Some(forms.given.refused(RootRefusal::HomeDirectory, form))
    }

    /// A proper ancestor of the home directory.
    fn home_ancestor(&self, forms: &Forms<'_>) -> Option<Refused> {
        let home = self.home?;
        let form = forms.find(|key| {
            home.keys
                .iter()
                .any(|home| home.len() > key.len() && home.starts_with(key))
        })?;
        Some(forms.given.refused(RootRefusal::HomeAncestor, form))
    }

    /// Under WSL, a Windows drive root: exactly `/mnt/<letter>`.
    fn wsl_drive_root(&self, forms: &Forms<'_>) -> Option<Refused> {
        let (form, _) = forms
            .compared
            .iter()
            .find(|(form, _)| is_drive_mount_root(form))?;
        (self.wsl)().then(|| forms.given.refused(RootRefusal::WslDriveRoot, form))
    }

    /// A system folder itself, then a home credential folder or anything below
    /// it: by spelling first, then by physical identity.
    fn sensitive(&self, forms: &Forms<'_>) -> Option<Refused> {
        if let Some(form) =
            forms.find(|key| self.system.keys.iter().any(|dir| dir.as_slice() == key))
        {
            return Some(forms.given.refused(RootRefusal::SensitiveSystem, form));
        }
        let home = self.home?;
        if let Some(form) = forms.find(|key| home.trees.iter().any(|tree| key.starts_with(tree))) {
            return Some(forms.given.refused(RootRefusal::SensitiveHome, form));
        }
        self.identity_alias(forms, home)
    }

    /// The real path, or one of its ancestors, is physically a home credential
    /// folder under a spelling none of the forms above has (a bind mount).
    fn identity_alias(&self, forms: &Forms<'_>, home: &HomeSet) -> Option<Refused> {
        if home.identities.is_empty() {
            return None;
        }
        let real = forms.real.as_deref()?;
        real.ancestors().find_map(|ancestor| {
            let identity = self.fs.identity(ancestor)?;
            let (_, folder) = home
                .identities
                .iter()
                .find(|(known, _)| *known == identity)?;
            let below = real.strip_prefix(ancestor).unwrap_or(Path::new(""));
            let resolved = if below.as_os_str().is_empty() {
                folder.clone()
            } else {
                folder.join(below)
            };
            Some(Refused {
                kind: RootRefusal::SensitiveHome,
                spelled: forms.given.spelled.clone(),
                resolved: Some(resolved),
            })
        })
    }
}

/// The home directory and its credential folders, in the forms compared.
struct HomeSet {
    /// The home directory as spelled and as its real path.
    keys: Vec<Vec<OsString>>,
    /// Each credential folder as spelled under the home directory, under the
    /// home's real path, and as the folder's own real path (a `~/.ssh` that is
    /// itself a link into a dotfiles checkout).
    trees: Vec<Vec<OsString>>,
    /// The physical identity of each credential folder that exists, with the
    /// folder as spelled.
    identities: Vec<(Vec<u8>, PathBuf)>,
}

impl HomeSet {
    /// `home` is absolute. On Windows a home directory that is not on a drive
    /// letter is compared as spelled, without asking the file system.
    fn build(home: &Path, fs: &dyn Fs, fold: bool) -> Self {
        let spelled = plain(home);
        let on_drive = is_drive_path(&spelled);
        let real = if on_drive { real_path(home, fs) } else { None };
        let real = real.as_deref().map(plain);
        let mut keys = vec![key(&spelled, fold)];
        if let Some(real) = &real {
            push_new(&mut keys, key(real, fold));
        }
        let mut trees = Vec::new();
        let mut identities = Vec::new();
        for dir in SENSITIVE_HOME_DIRS {
            let folder = spelled.join(dir);
            push_new(&mut trees, key(&folder, fold));
            if let Some(real) = &real {
                push_new(&mut trees, key(&real.join(dir), fold));
            }
            if on_drive {
                let raw = home.join(dir);
                if let Some(own) = fs.canonicalize(&raw) {
                    push_new(&mut trees, key(&plain(&own), fold));
                }
                if let Some(identity) = fs.identity(&raw) {
                    identities.push((identity, folder));
                }
            }
        }
        Self {
            keys,
            trees,
            identities,
        }
    }
}

/// The system folders, in the forms compared.
struct SystemSet {
    keys: Vec<Vec<OsString>>,
}

impl SystemSet {
    /// Each of `dirs` as spelled and, when it exists, as its real path.
    fn build(dirs: &[PathBuf], fs: &dyn Fs, fold: bool) -> Self {
        let mut keys = Vec::new();
        for dir in dirs {
            push_new(&mut keys, key(&plain(dir), fold));
            if let Some(real) = fs.canonicalize(dir) {
                push_new(&mut keys, key(&plain(&real), fold));
            }
        }
        Self { keys }
    }
}

fn push_new<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

/// `path` made absolute against `cwd`, nothing folded. Unchanged when it is
/// already absolute or there is no current directory, except that on Windows
/// a spelling Win32 reads as a verbatim path is first written as one, and a
/// share `Path` finds no prefix in is never joined to the current drive.
fn joined(path: &Path, cwd: Option<&Path>) -> PathBuf {
    let path = as_win32_reads_it(path);
    match cwd {
        Some(cwd) if !path.is_absolute() && !is_unparsed_share(&path) => cwd.join(&path),
        _ => path.into_owned(),
    }
}

/// On Windows, whether `path` starts with two separators while `Path` finds
/// no prefix in it: a share with no share name, such as `\\server\`,
/// `\\server\\share\x` or `//server//share/x`. Win32 opens each of them on the
/// server it names, where `Path` would join it to the current drive.
#[cfg(windows)]
fn is_unparsed_share(path: &Path) -> bool {
    matches!(
        path.as_os_str().as_encoded_bytes(),
        [b'\\' | b'/', b'\\' | b'/', ..]
    ) && !matches!(path.components().next(), Some(Component::Prefix(_)))
}

/// Only Windows reads two leading separators as a share.
#[cfg(not(windows))]
fn is_unparsed_share(_path: &Path) -> bool {
    false
}

/// `path` written as the verbatim path Win32 reads it as, where `Path` finds
/// no prefix in it and would join it to the current drive: an NT-namespace
/// path, `\??\x` as `\\?\x`, and a drive designator that is not an ASCII
/// letter, such as one `subst` defines, `+:\x` as the device path `\\?\+:\x`.
/// Win32 opens each spelling as that path. Any other path is returned as it
/// is.
#[cfg(windows)]
fn as_win32_reads_it(path: &Path) -> Cow<'_, Path> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let mut units = path.as_os_str().encode_wide();
    let lead = (units.next(), units.next());
    let kept = if path.as_os_str().as_encoded_bytes().starts_with(br"\??\") {
        4
    } else if let (Some(first), Some(second)) = lead
        && second == u16::from(b':')
        && first != u16::from(b'\\')
        && first != u16::from(b'/')
        && !u8::try_from(first).is_ok_and(|unit| unit.is_ascii_alphabetic())
    {
        0
    } else {
        return Cow::Borrowed(path);
    };
    let mut verbatim: Vec<u16> = r"\\?\".encode_utf16().collect();
    verbatim.extend(path.as_os_str().encode_wide().skip(kept));
    Cow::Owned(PathBuf::from(OsString::from_wide(&verbatim)))
}

/// Only Windows reads a path past what `Path` parses.
#[cfg(not(windows))]
fn as_win32_reads_it(path: &Path) -> Cow<'_, Path> {
    Cow::Borrowed(path)
}

/// `path` with `.` dropped and `..` folded lexically, without asking the file
/// system; `..` at the root stays at the root. A relative path keeps a
/// leading `..`, and one that folds away entirely is empty. On Windows a
/// drive with no root after it stays drive-relative, as `PathBuf::push` and
/// Win32 read it: `C:x` is a folder below that drive's current folder, and
/// `C:..\x` keeps its `..`. This is the lexical form the checks compare, so
/// a caller that folds a path before it asks a check checks the path it goes
/// on to use.
#[must_use]
pub fn fold_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir) => {}
                Some(Component::Prefix(_)) if !is_bare_drive(&out) => {}
                _ => push_name(&mut out, component.as_os_str()),
            },
            Component::Normal(name) => push_name(&mut out, name),
            Component::Prefix(_) | Component::RootDir => out.push(component),
        }
    }
    out
}

/// Whether `path` is a drive and nothing else, no root after it (`C:` on
/// Windows): a path that goes on from that drive's current folder.
fn is_bare_drive(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Prefix(prefix)), None)
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    )
}

/// `out` with `name` appended as one more component, even a name that
/// `PathBuf::push` would take for a new root (`D:` on Windows). After a
/// drive with no root, as `PathBuf::push` does, no separator comes first.
fn push_name(out: &mut PathBuf, name: &std::ffi::OsStr) {
    let separate = !is_bare_drive(out);
    let mut path = std::mem::take(out).into_os_string();
    if separate
        && path
            .as_encoded_bytes()
            .last()
            .is_some_and(|last| *last != b'/' && !(cfg!(windows) && *last == b'\\'))
    {
        path.push(std::path::MAIN_SEPARATOR_STR);
    }
    path.push(name);
    *out = PathBuf::from(path);
}

/// The plain spelling the checks compare, `.` and `..` folded: on Windows a
/// `\\?\` or `\\.\` drive path is the drive path, and `\\?\UNC\server\share`
/// is `\\server\share`.
fn plain(path: &Path) -> PathBuf {
    fold_dots(&rewrite_prefix(path))
}

#[cfg(not(windows))]
fn rewrite_prefix(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// `\\?\C:\x` and `\\.\C:\x` as `C:\x`, `\\?\UNC\server\share\x` as
/// `\\server\share\x`. Any other prefix is left as it is: a device or volume
/// name is not on a drive letter either way.
#[cfg(windows)]
fn rewrite_prefix(path: &Path) -> PathBuf {
    use std::path::Prefix;

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path.to_path_buf();
    };
    let mut out = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => drive_root(drive),
        Prefix::DeviceNS(name) => match name.as_encoded_bytes() {
            [drive, b':'] if drive.is_ascii_alphabetic() => drive_root(*drive),
            _ => return path.to_path_buf(),
        },
        Prefix::VerbatimUNC(server, share) => {
            let mut unc = OsString::from(r"\\");
            unc.push(server);
            unc.push(r"\");
            unc.push(share);
            unc.push(r"\");
            unc
        }
        _ => return path.to_path_buf(),
    };
    let mut first = true;
    for component in components {
        if component == Component::RootDir {
            continue;
        }
        if !first {
            out.push(r"\");
        }
        out.push(component.as_os_str());
        first = false;
    }
    PathBuf::from(out)
}

#[cfg(windows)]
fn drive_root(drive: u8) -> OsString {
    OsString::from(format!(r"{}:\", char::from(drive)))
}

/// Whether `path`, in its plain spelling, is on a drive letter. Only Windows
/// has paths that are not.
#[cfg(windows)]
fn is_drive_path(path: &Path) -> bool {
    use std::path::Prefix;

    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    )
}

#[cfg(not(windows))]
fn is_drive_path(_path: &Path) -> bool {
    true
}

/// Whether `path` is a filesystem root: `/`, `C:\`, `\\server\share\`.
fn is_filesystem_root(path: &Path) -> bool {
    let mut components = path.components();
    match components.next() {
        Some(Component::RootDir) => components.next().is_none(),
        Some(Component::Prefix(_)) => {
            matches!(components.next(), None | Some(Component::RootDir))
                && components.next().is_none()
        }
        _ => false,
    }
}

/// `path` as the checks compare it: component by component, case-folded where
/// the file system ignores case.
fn key(path: &Path, fold: bool) -> Vec<OsString> {
    path.components()
        .map(|component| {
            let part = component.as_os_str();
            if fold {
                OsString::from(part.to_string_lossy().to_lowercase())
            } else {
                part.to_os_string()
            }
        })
        .collect()
}

/// The real path behind `path` (absolute, `..` not folded): its
/// `fs::canonicalize`, or for a path that does not exist yet, the real path of
/// its nearest existing ancestor with the rest appended, `..` folded lexically.
/// `None` when no ancestor resolves.
fn real_path(path: &Path, fs: &dyn Fs) -> Option<PathBuf> {
    let mut head = path.components();
    let mut rest = Vec::new();
    loop {
        if let Some(mut real) = fs.canonicalize(head.as_path()) {
            for component in rest.iter().rev() {
                match component {
                    Component::ParentDir => {
                        real.pop();
                    }
                    Component::Normal(name) => push_name(&mut real, name),
                    _ => {}
                }
            }
            return Some(real);
        }
        rest.push(head.next_back()?);
    }
}

/// Exactly `/mnt/<letter>`, a Windows drive as WSL mounts it.
fn is_drive_mount_root(path: &Path) -> bool {
    crate::wsl::is_windows_drive_mount(path) && path.components().count() == 3
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::RootRefusal::NetworkPath;
    #[cfg(unix)]
    use super::RootRefusal::WslDriveRoot;
    use super::RootRefusal::{
        FilesystemRoot, HomeAncestor, HomeDirectory, SensitiveHome, SensitiveSystem,
    };
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    /// The variable decides when it is set to something; when it is unset or
    /// empty, the account's recorded home does, and an empty one is none.
    #[test]
    fn the_home_falls_back_to_the_accounts_when_the_variable_is_unset_or_empty() {
        let account = || Some(PathBuf::from("/account/home"));
        assert_eq!(
            home_dir_from(Some("/variable/home".into()), account),
            Some(PathBuf::from("/variable/home"))
        );
        assert_eq!(
            home_dir_from(None, account),
            Some(PathBuf::from("/account/home"))
        );
        assert_eq!(
            home_dir_from(Some("".into()), account),
            Some(PathBuf::from("/account/home"))
        );
        assert_eq!(home_dir_from(None, || Some(PathBuf::new())), None);
        assert_eq!(home_dir_from(None, || None), None);
    }

    /// A file system that answers from maps and records every path it is asked
    /// about. Nothing exists unless added.
    #[derive(Default)]
    struct FakeFs {
        real: HashMap<PathBuf, PathBuf>,
        identities: HashMap<PathBuf, Vec<u8>>,
        asked: RefCell<Vec<PathBuf>>,
    }

    impl FakeFs {
        /// `path` exists and resolves to `real`.
        fn with_link(mut self, path: &Path, real: &Path) -> Self {
            self.real.insert(path.to_path_buf(), real.to_path_buf());
            self
        }

        /// `path` exists, as itself unless linked, with the identity `id`.
        fn with_identity(mut self, path: &Path, id: u8) -> Self {
            self.identities.insert(path.to_path_buf(), vec![id]);
            self.real
                .entry(path.to_path_buf())
                .or_insert_with(|| path.to_path_buf());
            self
        }
    }

    impl Fs for FakeFs {
        fn canonicalize(&self, path: &Path) -> Option<PathBuf> {
            self.asked.borrow_mut().push(path.to_path_buf());
            self.real.get(path).cloned()
        }

        fn identity(&self, path: &Path) -> Option<Vec<u8>> {
            self.asked.borrow_mut().push(path.to_path_buf());
            self.identities.get(path).cloned()
        }
    }

    /// The inputs of a check: the home directory, the system folders, the file
    /// system, the case rule, and whether this is WSL. The current directory
    /// is `/work`.
    struct Setup {
        home: PathBuf,
        system: Vec<PathBuf>,
        fs: FakeFs,
        fold: bool,
        wsl: bool,
    }

    impl Setup {
        /// Home `/home/u` on a file system where nothing exists, with this
        /// platform's case rule.
        fn new() -> Self {
            Self {
                home: at("/home/u"),
                system: ["/", "/etc", "/usr", "/var", "/tmp", "/opt"]
                    .map(at)
                    .to_vec(),
                fs: FakeFs::default(),
                fold: FOLD_CASE,
                wsl: false,
            }
        }

        /// Runs `check` on `path`; `fs.asked` then holds only what the check
        /// itself asked.
        fn run(&self, path: &Path, check: Check) -> Option<Refused> {
            let home = HomeSet::build(&self.home, &self.fs, self.fold);
            let system = SystemSet::build(&self.system, &self.fs, self.fold);
            self.fs.asked.borrow_mut().clear();
            let wsl = || self.wsl;
            let probe = Probe {
                fold: self.fold,
                fs: &self.fs,
                system: &system,
                home: Some(&home),
                wsl: &wsl,
            };
            probe.run(&Given::new(path, Some(&at("/work"))), check)
        }

        /// The refusal kind for the test path `path` (see [`at`]).
        fn kind(&self, path: &str, check: Check) -> Option<RootRefusal> {
            self.run(&at(path), check).map(|refused| refused.kind)
        }
    }

    /// A test path: `/a/b` as written on Unix, `C:\a\b` on Windows.
    fn at(path: &str) -> PathBuf {
        if cfg!(windows) && path.starts_with('/') {
            PathBuf::from(format!("C:{}", path.replace('/', r"\")))
        } else {
            PathBuf::from(path)
        }
    }

    const ALL: [Check; 3] = [Check::TooBroad, Check::Sensitive, Check::Indexable];

    #[test]
    fn credential_folders_and_everything_below_them_are_refused() {
        let setup = Setup::new();
        for path in [
            "/home/u/.ssh",
            "/home/u/.ssh/",
            "/home/u/.ssh/keys",
            "/home/u/.config/nvim",
            "/home/u/.config/no-such",
            "/home/u/.gnupg",
            "/home/u/.aws/credentials",
            "/home/u/.kube",
            "/home/u/.docker/config.json",
        ] {
            assert_eq!(
                setup.kind(path, Check::Sensitive),
                Some(SensitiveHome),
                "{path}"
            );
            assert_eq!(
                setup.kind(path, Check::Indexable),
                Some(SensitiveHome),
                "{path}"
            );
            assert_eq!(setup.kind(path, Check::TooBroad), None, "{path}");
        }
    }

    #[test]
    fn a_system_folder_is_refused_but_not_the_folders_below_it() {
        let setup = Setup::new();
        assert_eq!(setup.kind("/etc", Check::Sensitive), Some(SensitiveSystem));
        assert_eq!(setup.kind("/etc/", Check::Indexable), Some(SensitiveSystem));
        assert_eq!(setup.kind("/", Check::Sensitive), Some(SensitiveSystem));
        assert_eq!(setup.kind("/", Check::Indexable), Some(FilesystemRoot));
        for path in ["/etc/x", "/tmp/proj", "/opt/x", "/usr/local/src/app"] {
            for check in ALL {
                assert_eq!(setup.kind(path, check), None, "{path} {check:?}");
            }
        }
    }

    #[test]
    fn the_home_directory_is_too_broad_but_not_sensitive() {
        let setup = Setup::new();
        assert_eq!(setup.kind("/home/u", Check::Sensitive), None);
        assert_eq!(setup.kind("/home/u", Check::TooBroad), Some(HomeDirectory));
        assert_eq!(
            setup.kind("/home/u/.", Check::TooBroad),
            Some(HomeDirectory)
        );
        assert_eq!(setup.kind("/home/u", Check::Indexable), Some(HomeDirectory));
        assert_eq!(setup.kind("/", Check::TooBroad), Some(FilesystemRoot));
        for path in ["/home/u/workspace/proj", "/home/u/projects/app"] {
            for check in ALL {
                assert_eq!(setup.kind(path, check), None, "{path} {check:?}");
            }
        }
    }

    #[test]
    fn an_ancestor_of_the_home_directory_cannot_be_indexed() {
        let setup = Setup::new();
        assert_eq!(setup.kind("/home", Check::Indexable), Some(HomeAncestor));
        assert_eq!(setup.kind("/home/", Check::Indexable), Some(HomeAncestor));
        assert_eq!(setup.kind("/home", Check::TooBroad), None);
        assert_eq!(setup.kind("/home", Check::Sensitive), None);
        // A sibling, or a name the home path merely starts with, is no ancestor.
        assert_eq!(setup.kind("/home/user", Check::Indexable), None);
        assert_eq!(setup.kind("/hom", Check::Indexable), None);
    }

    #[test]
    fn names_compare_by_whole_components() {
        let setup = Setup::new();
        for path in [
            "/home/u/.sshx",
            "/home/u/.ssh-old/keys",
            "/home/u/.config2/x",
            "/home/u/dotfiles/.ssh",
            "/etcetera",
            "/tmpdir",
        ] {
            assert_eq!(setup.kind(path, Check::Sensitive), None, "{path}");
        }
    }

    #[test]
    fn case_is_folded_only_where_the_file_system_ignores_it() {
        let mut setup = Setup::new();
        setup.fold = true;
        assert_eq!(
            setup.kind("/home/u/.SSH", Check::Sensitive),
            Some(SensitiveHome)
        );
        assert_eq!(
            setup.kind("/HOME/U/.Config/nvim", Check::Sensitive),
            Some(SensitiveHome)
        );
        assert_eq!(setup.kind("/ETC", Check::Sensitive), Some(SensitiveSystem));
        assert_eq!(setup.kind("/HOME/U", Check::TooBroad), Some(HomeDirectory));
        assert_eq!(setup.kind("/Home", Check::Indexable), Some(HomeAncestor));
        setup.fold = false;
        assert_eq!(setup.kind("/home/u/.SSH", Check::Sensitive), None);
        assert_eq!(setup.kind("/ETC", Check::Sensitive), None);
        assert_eq!(setup.kind("/HOME/U", Check::TooBroad), None);
    }

    #[test]
    fn relative_paths_are_judged_from_the_current_directory() {
        let setup = Setup::new();
        assert_eq!(
            setup.kind("../home/u/.ssh", Check::Sensitive),
            Some(SensitiveHome)
        );
        let refused = setup
            .run(&at("../home/u/./.ssh/keys/.."), Check::Sensitive)
            .unwrap();
        assert_eq!(refused.spelled, at("/home/u/.ssh"));
        assert_eq!(refused.resolved, None);
        assert_eq!(setup.kind("proj", Check::Indexable), None);
    }

    #[test]
    fn a_link_is_judged_by_the_folder_it_names() {
        let mut setup = Setup::new();
        setup.fs = FakeFs::default()
            .with_link(&at("/home/u/settings"), &at("/home/u/.config"))
            .with_link(&at("/work/sys"), &at("/etc"))
            .with_link(&at("/work/me"), &at("/home/u"));
        let refused = setup
            .run(&at("/home/u/settings"), Check::Sensitive)
            .unwrap();
        assert_eq!(refused.kind, SensitiveHome);
        assert_eq!(refused.spelled, at("/home/u/settings"));
        assert_eq!(refused.resolved, Some(at("/home/u/.config")));
        // `tool` does not exist yet: its nearest existing ancestor resolves.
        let refused = setup
            .run(&at("/home/u/settings/tool"), Check::Sensitive)
            .unwrap();
        assert_eq!(refused.resolved, Some(at("/home/u/.config/tool")));
        assert_eq!(
            setup.kind("/work/sys", Check::Sensitive),
            Some(SensitiveSystem)
        );
        assert_eq!(setup.kind("/work/sys/x", Check::Sensitive), None);
        assert_eq!(setup.kind("/work/me", Check::TooBroad), Some(HomeDirectory));
    }

    #[test]
    fn a_link_followed_by_dot_dot_resolves_as_the_file_system_does() {
        // `~/up` links to `~/.ssh/sub`, so `~/up/../keys` is `~/.ssh/keys` on
        // disk although it reads as `~/keys`.
        let mut setup = Setup::new();
        setup.fs = FakeFs::default().with_link(&at("/home/u/up/.."), &at("/home/u/.ssh"));
        let refused = setup
            .run(&at("/home/u/up/../keys"), Check::Sensitive)
            .unwrap();
        assert_eq!(refused.spelled, at("/home/u/keys"));
        assert_eq!(refused.resolved, Some(at("/home/u/.ssh/keys")));
    }

    #[test]
    fn a_credential_folder_linked_elsewhere_refuses_its_target() {
        // `~/.ssh` links into a dotfiles checkout.
        let mut setup = Setup::new();
        setup.fs = FakeFs::default().with_link(&at("/home/u/.ssh"), &at("/home/u/dotfiles/ssh"));
        let refused = setup
            .run(&at("/home/u/dotfiles/ssh/x"), Check::Sensitive)
            .unwrap();
        assert_eq!((refused.kind, refused.resolved), (SensitiveHome, None));
        assert_eq!(setup.kind("/home/u/dotfiles", Check::Sensitive), None);
        assert_eq!(setup.kind("/home/u/dotfiles/sshx", Check::Sensitive), None);
    }

    #[test]
    fn a_linked_home_directory_is_compared_by_its_real_path_too() {
        let mut setup = Setup::new();
        setup.fs = FakeFs::default().with_link(&at("/home/u"), &at("/data/u"));
        assert_eq!(
            setup.kind("/data/u/.ssh/keys", Check::Sensitive),
            Some(SensitiveHome)
        );
        assert_eq!(setup.kind("/data/u", Check::TooBroad), Some(HomeDirectory));
        assert_eq!(setup.kind("/data", Check::Indexable), Some(HomeAncestor));
        assert_eq!(setup.kind("/data/u/src", Check::Indexable), None);
    }

    #[test]
    fn an_alias_with_the_identity_of_a_credential_folder_is_refused() {
        // `/mnt/b` is `~/.ssh` bind-mounted: no spelling matches, the identity does.
        let mut setup = Setup::new();
        setup.fs = FakeFs::default()
            .with_identity(&at("/home/u/.ssh"), 7)
            .with_identity(&at("/mnt/b"), 7)
            .with_identity(&at("/mnt/c"), 8);
        let refused = setup.run(&at("/mnt/b/keys"), Check::Sensitive).unwrap();
        assert_eq!(refused.kind, SensitiveHome);
        assert_eq!(refused.resolved, Some(at("/home/u/.ssh/keys")));
        let refused = setup.run(&at("/mnt/b"), Check::Indexable).unwrap();
        assert_eq!(refused.resolved, Some(at("/home/u/.ssh")));
        assert_eq!(setup.kind("/mnt/c", Check::Sensitive), None);
        assert_eq!(setup.kind("/mnt", Check::Sensitive), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_wsl_drive_root_cannot_be_indexed() {
        let mut setup = Setup::new();
        setup.wsl = true;
        assert_eq!(setup.kind("/mnt/c", Check::Indexable), Some(WslDriveRoot));
        assert_eq!(setup.kind("/mnt/c/", Check::Indexable), Some(WslDriveRoot));
        assert_eq!(setup.kind("/mnt/c/proj", Check::Indexable), None);
        assert_eq!(setup.kind("/mnt/abc", Check::Indexable), None);
        assert_eq!(setup.kind("/mnt/c", Check::Sensitive), None);
        assert_eq!(setup.kind("/mnt/c", Check::TooBroad), None);
        setup.wsl = false;
        assert_eq!(setup.kind("/mnt/c", Check::Indexable), None);
    }

    #[test]
    fn the_home_folders_are_reused_for_two_seconds_per_home_directory() {
        let cache = HomeCache::new();
        let builds = Cell::new(0);
        let build = || {
            builds.set(builds.get() + 1);
            HomeSet {
                keys: Vec::new(),
                trees: Vec::new(),
                identities: Vec::new(),
            }
        };
        let start = Instant::now();
        let home = at("/home/u");
        let first = cache.get(&home, start, build);
        let again = cache.get(&home, start + Duration::from_millis(1_999), build);
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(builds.get(), 1);
        let fresh = cache.get(&home, start + HOME_TTL, build);
        assert!(!Arc::ptr_eq(&first, &fresh));
        assert_eq!(builds.get(), 2);
        cache.get(&at("/home/v"), start + HOME_TTL, build);
        assert_eq!(builds.get(), 3);
    }

    #[test]
    fn is_filesystem_root_recognizes_unix_root_only() {
        assert!(is_filesystem_root(Path::new("/")));
        assert!(!is_filesystem_root(Path::new("/usr")));
        assert!(!is_filesystem_root(Path::new("/home/user")));
    }

    /// A temporary directory, removed on drop.
    #[cfg(unix)]
    struct TempDir(PathBuf);

    #[cfg(unix)]
    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "cg-root-guard-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `check` on `path` against the real file system, with `home` as the
    /// home directory and no system folders.
    #[cfg(unix)]
    fn on_disk(home: &Path, path: &Path, check: Check) -> Option<Refused> {
        let home = HomeSet::build(home, &RealFs, FOLD_CASE);
        let system = SystemSet { keys: Vec::new() };
        let no_wsl = || false;
        let probe = Probe {
            fold: FOLD_CASE,
            fs: &RealFs,
            system: &system,
            home: Some(&home),
            wsl: &no_wsl,
        };
        probe.run(&Given::new(path, None), check)
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_credential_folder_is_refused_on_disk() {
        let temp = TempDir::new("link");
        let home = temp.0.join("home");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::os::unix::fs::symlink(home.join(".config"), home.join("settings")).unwrap();
        let refused = on_disk(&home, &home.join("settings"), Check::Sensitive).unwrap();
        assert_eq!(refused.kind, SensitiveHome);
        let real = home.join(".config").canonicalize().unwrap();
        assert_eq!(refused.resolved, Some(real));
        assert!(on_disk(&home, &home.join("settings/nvim"), Check::Sensitive).is_some());
        assert_eq!(
            on_disk(&home, &home.join("projects"), Check::Indexable),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_and_dot_dot_into_a_credential_folder_is_refused_on_disk() {
        let temp = TempDir::new("dotdot");
        let home = temp.0.join("home");
        std::fs::create_dir_all(home.join(".ssh/sub")).unwrap();
        std::os::unix::fs::symlink(home.join(".ssh/sub"), home.join("up")).unwrap();
        let refused = on_disk(&home, &home.join("up/../keys"), Check::Sensitive).unwrap();
        assert_eq!(refused.kind, SensitiveHome);
        assert_eq!(refused.spelled, home.join("keys"));
    }

    #[cfg(unix)]
    #[test]
    fn a_credential_folder_linked_into_dotfiles_refuses_its_target_on_disk() {
        let temp = TempDir::new("dotfiles");
        let home = temp.0.join("home");
        std::fs::create_dir_all(home.join("dotfiles/ssh")).unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/ssh"), home.join(".ssh")).unwrap();
        let refused = on_disk(&home, &home.join("dotfiles/ssh/x"), Check::Sensitive);
        assert_eq!(refused.map(|refused| refused.kind), Some(SensitiveHome));
        assert_eq!(
            on_disk(&home, &home.join("dotfiles"), Check::Sensitive),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ignores_case_and_finds_the_system_folders_under_private() {
        let temp = TempDir::new("macos");
        let home = temp.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let refused = on_disk(&home, &home.join(".SSH"), Check::Sensitive);
        assert_eq!(refused.map(|refused| refused.kind), Some(SensitiveHome));
        let system = SystemSet::build(&system_dirs(), &RealFs, FOLD_CASE);
        let no_wsl = || false;
        let probe = Probe {
            fold: FOLD_CASE,
            fs: &RealFs,
            system: &system,
            home: None,
            wsl: &no_wsl,
        };
        let kind = |path: &str| {
            probe
                .run(&Given::new(Path::new(path), None), Check::Sensitive)
                .map(|refused| refused.kind)
        };
        for path in [
            "/private/etc",
            "/etc",
            "/ETC",
            "/private/tmp",
            "/private/var",
        ] {
            assert_eq!(kind(path), Some(SensitiveSystem), "{path}");
        }
        assert_eq!(kind("/private/etc/x"), None);
    }

    /// Home `C:\Users\u` and the Windows system folders.
    #[cfg(windows)]
    fn windows_setup() -> Setup {
        let mut setup = Setup::new();
        setup.home = PathBuf::from(r"C:\Users\u");
        setup.system = [r"C:\", r"C:\Windows", r"C:\Windows\System32"]
            .map(PathBuf::from)
            .to_vec();
        setup
    }

    #[cfg(windows)]
    #[test]
    fn windows_spellings_of_sensitive_folders_are_refused() {
        let setup = windows_setup();
        let refused = setup
            .run(Path::new(r"\\?\C:\Users\u\.ssh"), Check::Sensitive)
            .unwrap();
        assert_eq!(refused.kind, SensitiveHome);
        assert_eq!(refused.resolved, Some(PathBuf::from(r"C:\Users\u\.ssh")));
        for (path, kind) in [
            (r"C:\USERS\U\.SSH", SensitiveHome),
            (r"c:\users\u\.config\nvim", SensitiveHome),
            (r"\\.\C:\Users\u\.aws", SensitiveHome),
            (r"\??\C:\Users\u\.ssh", SensitiveHome),
            (r"\??\c:\users\u\.config\tool", SensitiveHome),
            (r"\\?\C:\Windows", SensitiveSystem),
            (r"C:\WINDOWS\system32", SensitiveSystem),
            (r"\\.\C:\Windows", SensitiveSystem),
            (r"\??\C:\Windows\System32", SensitiveSystem),
        ] {
            assert_eq!(setup.kind(path, Check::Sensitive), Some(kind), "{path}");
        }
        assert_eq!(
            setup.kind(r"C:\Users", Check::Indexable),
            Some(HomeAncestor)
        );
        assert_eq!(
            setup.kind(r"c:\USERS\u", Check::TooBroad),
            Some(HomeDirectory)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_network_and_device_paths_are_refused_before_the_file_system_is_asked() {
        let setup = windows_setup();
        for path in [
            r"\\?\UNC\localhost\C$\Users\u\.ssh",
            r"\\localhost\C$\Users\u\.ssh",
            r"\\127.0.0.1\C$\x",
            "//localhost/C$/x",
            r"\\server\share\proj",
            r"\\wsl$\Ubuntu\home\u\proj",
            r"\\wsl.localhost\Ubuntu\mnt\c\Users\u\.ssh",
            r"\\.\UNC\localhost\C$\x",
            r"\\?\GLOBALROOT\Device\Mup\localhost\C$\x",
            r"\\?\Volume{00000000-0000-0000-0000-000000000000}\x",
            r"\??\UNC\localhost\C$\Users\u\.ssh",
            r"\??\GLOBALROOT\Device\Mup\localhost\C$\x",
            r"\??\Volume{00000000-0000-0000-0000-000000000000}\x",
            r"\??\",
            r"+:\Users\u\.ssh",
            "+:x",
            "\u{20ac}:\\x",
            r"1:\x",
            // Two separators and no share name: `Path` finds no prefix, Win32
            // opens a share on the server all the same.
            r"\\server\",
            r"\\server\\share\proj",
            "//server/",
            "//server//share/proj",
            "///server/share/proj",
            r"\/server\\share",
            r"\\127.0.0.1\\C$\Users\u\.ssh",
            r"\\",
        ] {
            for check in [Check::Sensitive, Check::Indexable] {
                let kind = setup
                    .run(Path::new(path), check)
                    .map(|refused| refused.kind);
                assert_eq!(kind, Some(NetworkPath), "{path} {check:?}");
                let asked = setup.fs.asked.borrow();
                assert!(asked.is_empty(), "{path}: asked the file system {asked:?}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_share_spelling_with_no_share_prefix_is_refused_as_given() {
        let setup = windows_setup();
        for path in [
            r"\\server",
            r"\\server\",
            r"\\server\\share\proj",
            r"\\server\\share\..\x",
            "//server//share/proj",
            r"\\",
        ] {
            for check in [Check::Sensitive, Check::Indexable] {
                let refused = setup.run(Path::new(path), check).expect(path);
                assert_eq!(refused.kind, NetworkPath, "{path} {check:?}");
                // Byte for byte: `PathBuf` equality compares components,
                // which cannot tell `\\server\` from `\server`.
                assert_eq!(
                    refused.spelled.as_os_str(),
                    std::ffi::OsStr::new(path),
                    "{path} {check:?}"
                );
                assert_eq!(refused.resolved, None, "{path} {check:?}");
                let asked = setup.fs.asked.borrow();
                assert!(asked.is_empty(), "{path}: asked the file system {asked:?}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_mapped_network_drive_is_refused_by_its_real_path() {
        let mut setup = windows_setup();
        setup.fs = FakeFs::default().with_link(
            Path::new(r"Z:\proj"),
            Path::new(r"\\?\UNC\server\share\proj"),
        );
        let refused = setup.run(Path::new(r"Z:\proj"), Check::Sensitive).unwrap();
        assert_eq!(refused.kind, NetworkPath);
        assert_eq!(
            refused.resolved,
            Some(PathBuf::from(r"\\server\share\proj"))
        );
        let refused = setup.run(Path::new(r"Z:\proj"), Check::Indexable);
        assert_eq!(refused.map(|refused| refused.kind), Some(NetworkPath));
        assert_eq!(setup.run(Path::new(r"Z:\proj"), Check::TooBroad), None);
    }

    #[cfg(windows)]
    #[test]
    fn ordinary_windows_folders_and_their_spellings_are_served() {
        let setup = windows_setup();
        for path in [
            r"C:\proj",
            r"\\?\C:\proj",
            r"\\.\C:\proj",
            r"\??\C:\proj",
            r"c:\PROJ",
            r"C:\Users\u\projects\app",
            r"C:\Users\u\AppData\Local\Temp\app",
            r"D:\work\app",
        ] {
            for check in ALL {
                assert_eq!(setup.run(Path::new(path), check), None, "{path} {check:?}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_share_root_is_too_broad_without_asking_the_file_system() {
        let setup = windows_setup();
        let kind = |path: &str| {
            setup
                .run(Path::new(path), Check::TooBroad)
                .map(|refused| refused.kind)
        };
        assert_eq!(kind(r"\\server\share"), Some(FilesystemRoot));
        assert!(setup.fs.asked.borrow().is_empty());
        assert_eq!(kind(r"\\server\share\proj"), None);
        assert_eq!(kind(r"C:\"), Some(FilesystemRoot));
        assert_eq!(kind(r"\\?\C:\"), Some(FilesystemRoot));
    }

    /// Two separators with no prefix `Path` can parse, refused as given and
    /// as the other checks refuse the same spelling, on Windows only.
    const UNPARSED_SHARES: [&str; 9] = [
        r"\\server",
        r"\\server\",
        r"\\server\\share\proj",
        r"\\server\\share\..\x",
        "//server/",
        "//server//share/proj",
        "///server/share/proj",
        r"\/server\\share",
        r"\\",
    ];

    /// Spellings with a prefix `Path` parses, or with no two leading
    /// separators: not this refusal's business.
    const PARSED_OR_LOCAL: [&str; 12] = [
        r"\\?\C:\proj",
        r"\\.\C:\proj",
        "//./C:/proj",
        r"\\?\UNC\server\share\proj",
        r"\\server\share\proj",
        r"\\server\share",
        r"\??\C:\proj",
        r"C:\proj",
        r"\proj",
        "/proj",
        "proj",
        "",
    ];

    #[cfg(windows)]
    #[test]
    fn a_two_separator_spelling_with_no_share_is_refused_before_it_is_made_absolute() {
        let setup = windows_setup();
        for path in UNPARSED_SHARES {
            let refused = unparsed_share_refusal(Path::new(path)).expect(path);
            assert_eq!(refused.kind, NetworkPath, "{path}");
            // Byte for byte: `PathBuf` equality compares components, which
            // cannot tell `\\server\` from `\server`.
            assert_eq!(
                refused.spelled.as_os_str(),
                std::ffi::OsStr::new(path),
                "{path}"
            );
            assert_eq!(refused.resolved, None, "{path}");
            for check in [Check::Sensitive, Check::Indexable] {
                let guarded = setup.run(Path::new(path), check).expect(path);
                assert_eq!(guarded, refused, "{path} {check:?}");
                assert_eq!(guarded.spelled.as_os_str(), refused.spelled.as_os_str());
            }
        }
        for path in PARSED_OR_LOCAL {
            assert_eq!(unparsed_share_refusal(Path::new(path)), None, "{path}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn only_windows_reads_two_separators_as_a_share() {
        for path in UNPARSED_SHARES.iter().chain(&PARSED_OR_LOCAL) {
            assert_eq!(unparsed_share_refusal(Path::new(path)), None, "{path}");
        }
    }

    /// A path is read against the current directory only when it is relative
    /// as Win32 reads it too: on Windows an NT-namespace path, a drive
    /// designator that is not a letter and a share `Path` finds no prefix in
    /// are read as given, while a rooted path with no drive and a drive with
    /// no root are read against the current directory, as Win32 reads them.
    #[test]
    fn only_a_path_win32_reads_as_relative_is_read_against_the_current_dir() {
        let (against, as_given): (&[&str], &[&str]) = if cfg!(windows) {
            (
                &["proj", r"x\..\y", "", r"\proj", r"C:proj", r"C:..\x"],
                &[
                    r"\??\C:\proj",
                    r"\??\UNC\server\share\x",
                    r"+:\proj",
                    r"+:proj",
                    r"\\server\",
                    "//server//share/proj",
                    r"C:\proj",
                    r"\\?\C:\proj",
                    r"\\.\pipe\x",
                    r"\\server\share\x",
                ],
            )
        } else {
            (
                &["proj", "x/../y", "", r"\??\C:\proj", r"+:\proj"],
                &["/proj", "/"],
            )
        };
        for path in against {
            assert!(reads_against_current_dir(Path::new(path)), "{path}");
        }
        for path in as_given {
            assert!(!reads_against_current_dir(Path::new(path)), "{path}");
        }
    }

    /// A drive with no root after it (`C:x`) names a folder below that
    /// drive's current folder, as `PathBuf::push` and Win32 read it: folded,
    /// it stays drive-relative, and a `..` above that folder is kept, while a
    /// `..` at a drive's root stays at the root.
    #[cfg(windows)]
    #[test]
    fn a_drive_relative_path_folds_to_a_drive_relative_path() {
        for (path, folded) in [
            (r"C:x", r"C:x"),
            (r"C:x\y", r"C:x\y"),
            (r"C:.\x", r"C:x"),
            (r"C:..\x", r"C:..\x"),
            (r"C:..\..\x", r"C:..\..\x"),
            (r"C:a\..\..\x", r"C:..\x"),
            (r"C:x\..", r"C:"),
            (r"C:\..\x", r"C:\x"),
            (r"C:\a\..\x", r"C:\x"),
        ] {
            assert_eq!(
                fold_dots(Path::new(path)).as_os_str(),
                std::ffi::OsStr::new(folded),
                "{path}"
            );
        }
    }
}
