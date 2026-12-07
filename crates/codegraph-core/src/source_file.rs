//! Reading a project source file by path, the way every indexing pass does
//! (upstream v1.6.1 `file-limits.ts` and `grammars.ts`, #1910): never more than
//! the size limit plus one byte, with a size stamp standing in for a file over
//! it, and an MPEG transport stream named `.ts` recognised as video rather than
//! TypeScript before anything parses it. The limit never exceeds
//! [`MAX_FILE_SIZE_CEILING`], and a file that turns out, once opened, to live
//! on a kernel pseudo filesystem is refused before a byte of it is read.
//!
//! Also the readers for the other files a project or its index directory
//! supplies (configuration, manifests, index state): they read only a regular
//! file, never more than a limit plus one byte, and never wait. A FIFO,
//! device, socket or directory is refused before it is opened, the open does
//! not block, and the opened handle is checked again, so an entry swapped for
//! something else in between is refused too. On Windows, where a named pipe
//! or a device passes for a regular file until it is opened, that check
//! refuses it by the type of the handle.

use crate::config::MAX_FILE_SIZE_CEILING;
use crate::node_id::hash_content;
use crate::project_path::is_stored_form;
use std::borrow::Cow;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

/// The limit for a project input or configuration file read through
/// [`read_regular_file`] or [`read_regular_to_string`] that has no limit of its
/// own: far above any real manifest or config.
pub const CONFIG_READ_LIMIT: u64 = 4 * 1024 * 1024;

/// The limit for a state file codegraph publishes in the index directory
/// (`daemon.pid`, `writer.json`, a state slot): far above any it writes.
pub const STATE_READ_LIMIT: u64 = 64 * 1024;

/// MPEG transport stream: fixed 188-byte packets, each opening with 0x47.
const MPEG_TS_PACKET_SIZE: usize = 188;
const MPEG_TS_SYNC_BYTE: u8 = 0x47;
/// Consecutive packets whose sync byte must line up before a file counts as
/// video — 3 KB of head. A shorter stream is cheap to parse anyway.
const MPEG_TS_MIN_PACKETS: usize = 16;
/// How much of a file's head [`is_mpeg_transport_stream`] looks at.
const MPEG_TS_SNIFF_BYTES: usize = MPEG_TS_PACKET_SIZE * MPEG_TS_MIN_PACKETS;

/// A source file as an indexing pass sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceText {
    /// The file's text, within the limit. Bytes that are not UTF-8 become
    /// U+FFFD, as upstream's `toString('utf8')` decodes them, so a Latin-1 or
    /// binary file is indexed like any other instead of failing the pass.
    Text(String),
    /// A file over the limit, never read: its size in bytes stands in for it.
    Oversize(u64),
    /// An MPEG transport stream named `.ts`: video, not source.
    MpegTransportStream,
    /// A file that is there but could not be read (its mode, a directory's
    /// on its path, or another process's lock refused it): why the read
    /// failed stands in for its content. No reader here returns it; an
    /// indexing pass records a failed read as it ([`Self::of_failed_read`]),
    /// so the file keeps a row without content until a read succeeds.
    Unreadable(ReadFailure),
}

/// Why a file that is there could not be read ([`SourceText::Unreadable`]):
/// the kind of the error, and the code the operating system gave it, which
/// tells apart the failures whose kind Rust does not name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadFailure {
    /// The kind of the error.
    pub kind: io::ErrorKind,
    /// The operating system's code for the error
    /// ([`io::Error::raw_os_error`]); `None` for an error it did not report.
    pub raw_os_error: Option<i32>,
}

impl ReadFailure {
    /// The failure `error` reports.
    pub fn of(error: &io::Error) -> Self {
        Self {
            kind: error.kind(),
            raw_os_error: error.raw_os_error(),
        }
    }
}

impl SourceText {
    /// What an indexing pass records of a source file whose read failed with
    /// `error`: [`Self::Unreadable`], with the error's kind and OS code, when
    /// the file is there but could not be read, and `None` when the path names no regular file the scan admits,
    /// which then has no row, as a deleted file has none: the file is gone
    /// (removed, or a directory on its path replaced by a file), the path is
    /// a link that loops, or it is no regular file once opened (refused with
    /// `InvalidInput` here).
    pub fn of_failed_read(error: &io::Error) -> Option<Self> {
        match error.kind() {
            io::ErrorKind::NotFound
            | io::ErrorKind::NotADirectory
            | io::ErrorKind::InvalidInput => None,
            _ if is_link_loop(error) => None,
            _ => Some(Self::Unreadable(ReadFailure::of(error))),
        }
    }

    /// What the index hashes for this file: its text within the limit, its
    /// size stamp over it, and nothing for a file that is not source or was
    /// not read.
    pub fn hash_input(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::Text(text) => Some(Cow::Borrowed(text)),
            Self::Oversize(size) => Some(Cow::Owned(oversize_stamp(*size))),
            Self::MpegTransportStream | Self::Unreadable(_) => None,
        }
    }

    /// The content hash the index records for this file: the hash of
    /// [`Self::hash_input`], and an empty one for a file it could not read,
    /// which no content hashes to, so the row never passes for the file once
    /// a read succeeds. `None` for a file that is not source, which has no
    /// row.
    pub fn content_hash(&self) -> Option<String> {
        match self {
            Self::Unreadable(_) => Some(String::new()),
            _ => self.hash_input().map(|input| hash_content(&input)),
        }
    }
}

/// The size an index records for a file it could not read
/// ([`SourceText::Unreadable`]): no file has it, so a sync never takes the
/// row's stamp for the file's stat and reads the file again.
pub const UNREADABLE_SIZE: i64 = -1;

/// The modification time an index records beside [`UNREADABLE_SIZE`].
pub const UNREADABLE_MODIFIED_AT: i64 = 0;

/// Whether `error` reports a link that loops (ELOOP, or Windows'
/// `ERROR_CANT_RESOLVE_FILENAME`), a kind stable Rust does not name.
fn is_link_loop(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
    }
    #[cfg(windows)]
    {
        const ERROR_CANT_RESOLVE_FILENAME: i32 = 1921;
        error.raw_os_error() == Some(ERROR_CANT_RESOLVE_FILENAME)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

/// What stands in for the content of a file over the size limit. Such a file
/// is never parsed, so the stamp is a function of its size alone: a same-size
/// rewrite is not a change (nothing is indexed from it), while crossing the
/// limit in either direction is.
pub fn oversize_stamp(size: u64) -> String {
    format!("codegraph:oversize:{size}")
}

/// Read the source file at `path`, named `relative` in the project, without
/// ever holding more than `max_bytes` plus one byte. The size is checked by
/// `stat` before the file is opened, again on the open handle, and once more
/// after a read that itself stops one byte past the limit, so a file growing
/// meanwhile is still stamped rather than decoded. Returns the metadata the
/// file's record is built from. A path that is not a regular file is an error,
/// and so is one on a pseudo filesystem ([`reject_pseudo_filesystem`]).
/// `max_bytes` is clamped to [`MAX_FILE_SIZE_CEILING`].
///
/// The file is opened the way [`open_regular_file`] opens one, so a FIFO or a
/// device swapped in after the `stat` is refused instead of waited on; a file
/// the `stat` already shows over the limit is stamped without being opened.
pub fn read_source_file(
    path: &Path,
    relative: &str,
    max_bytes: u64,
) -> io::Result<(fs::Metadata, SourceText)> {
    let max_bytes = max_bytes.min(MAX_FILE_SIZE_CEILING);
    let initial = regular_entry(path)?;
    if initial.len() > max_bytes {
        let size = initial.len();
        return Ok((initial, SourceText::Oversize(size)));
    }
    let mut file = open_following(path, OpenOptions::new().read(true))?;
    let opened = check_opened_regular(&file)?;
    if opened.len() > max_bytes {
        let size = opened.len();
        return Ok((opened, SourceText::Oversize(size)));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(opened.len()).unwrap_or(0));
    (&mut file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    let read = file.metadata()?;
    let read_len = bytes.len() as u64;
    if read_len > max_bytes || read.len() > max_bytes {
        let size = read.len().max(read_len);
        return Ok((read, SourceText::Oversize(size)));
    }
    if has_mpeg_ts_extension(relative) && is_mpeg_transport_stream(&bytes) {
        return Ok((read, SourceText::MpegTransportStream));
    }
    let text = String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
    Ok((read, SourceText::Text(text)))
}

/// [`read_source_file`] for a path read back from the index: `stored` must be
/// in stored form ([`is_stored_form`]), or the read fails with `InvalidInput`
/// before touching the filesystem. For a stored-form path it reads exactly the
/// file `read_source_file(&root.join(stored), stored, max_bytes)` reads.
pub fn read_stored_source(
    root: &Path,
    stored: &str,
    max_bytes: u64,
) -> io::Result<(fs::Metadata, SourceText)> {
    if !is_stored_form(stored) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("stored path {stored:?} is not a path under the project root"),
        ));
    }
    read_source_file(&root.join(stored), stored, max_bytes)
}

/// Whether [`read_source_file`] would see source at `path`: everything except
/// an MPEG transport stream named `.ts` within the limit (a file over it is
/// still recorded, by its size stamp). Reads at most the head the check needs,
/// and only for a `.ts` name, so a pending-change scan stays cheap.
pub fn is_source_file(path: &Path, relative: &str, max_bytes: u64) -> io::Result<bool> {
    if !has_mpeg_ts_extension(relative) {
        return Ok(true);
    }
    let max_bytes = max_bytes.min(MAX_FILE_SIZE_CEILING);
    let metadata = regular_entry(path)?;
    if metadata.len() > max_bytes {
        return Ok(true);
    }
    let file = open_following(path, OpenOptions::new().read(true))?;
    let opened = check_opened_regular(&file)?;
    if opened.len() > max_bytes {
        return Ok(true);
    }
    let mut head = Vec::with_capacity(MPEG_TS_SNIFF_BYTES);
    file.take(MPEG_TS_SNIFF_BYTES as u64)
        .read_to_end(&mut head)?;
    Ok(!is_mpeg_transport_stream(&head))
}

/// Open the file at `path`, whose `stat` is `metadata`, the way
/// [`read_source_file`] opens it, and close it unread: whether a read would
/// get past its open. A change of mode or owner moves neither a file's size
/// nor its modification time, so a pass that takes an unchanged stat for an
/// unchanged file asks this first. A file the `stat` shows over the limit is
/// never opened, as the read stamps it unopened.
pub fn probe_source_file(path: &Path, metadata: &Metadata, max_bytes: u64) -> io::Result<()> {
    if metadata.len() > max_bytes.min(MAX_FILE_SIZE_CEILING) {
        return Ok(());
    }
    let file = open_following(path, OpenOptions::new().read(true))?;
    check_opened_regular(&file)?;
    Ok(())
}

/// Open `path` with `options` if it names a regular file, following links as
/// [`File::open`] does. A FIFO, device, socket or directory is refused from
/// its `stat` (InvalidInput, naming what it is) without being opened. The open
/// does not wait: on Unix it carries `O_NONBLOCK | O_NOCTTY`, replacing any
/// custom flags already set on `options`, so a FIFO swapped in meanwhile does
/// not block it (only a file under a write lease is waited for, as a plain
/// open waits). The opened handle must be a regular file as well; on Windows
/// that is where a named pipe or a device is refused, as its `stat` passes.
pub fn open_regular(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    regular_entry(path)?;
    let file = open_following(path, options)?;
    check_opened_regular(&file)?;
    Ok(file)
}

/// [`open_regular`] for reading, with the metadata of the opened handle.
pub fn open_regular_file(path: &Path) -> io::Result<(File, Metadata)> {
    regular_entry(path)?;
    let file = open_following(path, OpenOptions::new().read(true))?;
    let metadata = check_opened_regular(&file)?;
    Ok((file, metadata))
}

/// The bytes of the regular file at `path`, links followed, opened as
/// [`open_regular_file`] opens it. Never more than `max_bytes` plus one byte
/// is read, and reaching that byte is FileTooLarge, whatever size the file
/// reports (`/proc/self/pagemap` reports 0); a handle that already reports
/// more is refused unread. On Unix the handle stays non-blocking, so a read
/// that would wait fails with WouldBlock instead.
pub fn read_regular_file(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let (file, metadata) = open_regular_file(path)?;
    read_bounded(file, &metadata, max_bytes)
}

/// [`read_regular_file`] as text, as strict as [`fs::read_to_string`]: bytes
/// that are not UTF-8 are InvalidData.
pub fn read_regular_to_string(path: &Path, max_bytes: u64) -> io::Result<String> {
    String::from_utf8(read_regular_file(path, max_bytes)?).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

/// [`read_regular_to_string`] with no read limit, for a reader that has never
/// had one and whose result a limit would change: a file past any limit would
/// drop out of what it builds. It opens the file as [`open_regular_file`]
/// does, so a FIFO, device or socket is refused unread and a read that would
/// wait fails with WouldBlock, and reads it to its end. Prefer a limited
/// reader everywhere else.
pub fn read_regular_to_string_unlimited(path: &Path) -> io::Result<String> {
    let (mut file, metadata) = open_regular_file(path)?;
    let mut text = String::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.read_to_string(&mut text)?;
    Ok(text)
}

/// A state file that codegraph publishes in the index directory itself, and
/// that is therefore never a link, read as [`read_regular_file`] reads one,
/// except that a link, dangling or not, is refused (InvalidInput) instead of
/// followed. A missing entry is NotFound. On Unix the open carries
/// `O_NOFOLLOW`, so a link swapped in after the `lstat` is refused too; on
/// Windows a reparse point is refused and the file is opened as itself.
pub fn read_regular_file_nofollow(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let entry = fs::symlink_metadata(path)?;
    if !entry.file_type().is_file() || is_reparse_point(&entry) {
        return Err(not_regular(&entry));
    }
    let file = open_nofollow(path)?;
    let metadata = check_opened_regular(&file)?;
    read_bounded(file, &metadata, max_bytes)
}

/// What `path` names, links followed, if it is a regular file: the `stat`
/// every following open starts from, so nothing else is ever opened.
fn regular_entry(path: &Path) -> io::Result<Metadata> {
    let metadata = fs::metadata(path)?;
    if metadata.is_file() {
        Ok(metadata)
    } else {
        Err(not_regular(&metadata))
    }
}

/// The check every opened handle passes before it is read or handed out,
/// however it was opened, links followed or not: on Windows the handle must
/// be a disk file (`reject_non_disk_handle`), its own `fstat` must show a
/// regular file, and that file must not live on a pseudo filesystem
/// ([`reject_pseudo_filesystem`]).
pub(crate) fn check_opened_regular(file: &File) -> io::Result<Metadata> {
    #[cfg(windows)]
    reject_non_disk_handle(file)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(not_regular(&metadata));
    }
    reject_pseudo_filesystem(file)?;
    Ok(metadata)
}

/// Refuse an opened handle that Windows does not report as a disk file
/// (`GetFileType`), with `InvalidInput` naming what it is: a named pipe, or a
/// character device such as `NUL` or a console. There `FileType::is_file`
/// means only neither a directory nor a link, so a pipe's metadata passes for
/// a regular file's, and a read on a pipe can wait without end. The type is
/// asked before any metadata: the metadata query is not meant for a pipe.
#[cfg(windows)]
fn reject_non_disk_handle(file: &File) -> io::Result<()> {
    use std::os::windows::io::AsRawHandle as _;

    // GetFileType results (fileapi.h). Anything else, FILE_TYPE_UNKNOWN
    // included, is no disk file either.
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_TYPE_CHAR: u32 = 0x0002;
    const FILE_TYPE_PIPE: u32 = 0x0003;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileType(h_file: isize) -> u32;
    }

    // SAFETY: `file` owns a live handle for the whole call, and GetFileType
    // only reports the kind of object it refers to.
    let kind = match unsafe { GetFileType(file.as_raw_handle() as isize) } {
        FILE_TYPE_DISK => return Ok(()),
        FILE_TYPE_CHAR => "char device",
        FILE_TYPE_PIPE => "pipe",
        _ => "unknown file type",
    };
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("not a regular file ({kind})"),
    ))
}

/// Open `path`, which its `stat` showed to be a regular file, without waiting
/// on what may have replaced it since: a FIFO opens at once and then fails the
/// handle check. Only a file under a write lease is waited for.
#[cfg(unix)]
fn open_following(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt as _;

    let raw = |flags: OFlags| flags.bits().cast_signed();
    match options
        .custom_flags(raw(OFlags::NONBLOCK | OFlags::NOCTTY))
        .open(path)
    {
        // A file under a write lease (F_SETLEASE) refuses a non-blocking open
        // rather than wait for the holder; wait as a plain open would.
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            options.custom_flags(raw(OFlags::NOCTTY)).open(path)
        }
        opened => opened,
    }
}

#[cfg(not(unix))]
fn open_following(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    options.open(path)
}

/// Open the entry at `path` itself for reading, never what a link names.
fn open_nofollow(path: &Path) -> io::Result<File> {
    open_nofollow_with(path, OpenOptions::new().read(true))
}

/// Open the entry at `path` itself with `options`, never what a link names,
/// and without waiting. On Unix the open carries `O_NOFOLLOW | O_NONBLOCK |
/// O_NOCTTY`, replacing any custom flags already set on `options`, and a link
/// in the last component is InvalidInput naming it; on Windows the open
/// carries `FILE_FLAG_OPEN_REPARSE_POINT`, so a link or junction opens as
/// itself. The caller still checks the opened handle.
#[cfg(unix)]
pub(crate) fn open_nofollow_with(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt as _;

    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY;
    options
        .custom_flags(flags.bits().cast_signed())
        .open(path)
        .map_err(|error| {
            if error.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
                // A link in the last component, perhaps swapped in after the
                // caller's `lstat`.
                io::Error::new(io::ErrorKind::InvalidInput, "not a regular file (symlink)")
            } else {
                error
            }
        })
}

#[cfg(windows)]
pub(crate) fn open_nofollow_with(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt as _;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    options
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_nofollow_with(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    options.open(path)
}

/// Whether Windows marks the entry a reparse point: a junction or another
/// link form `FileType::is_symlink` misses.
pub(crate) fn is_reparse_point(metadata: &Metadata) -> bool {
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

/// Read the rest of `file`, whose handle reported `metadata`, never past
/// `max_bytes` plus one byte: reaching that byte is FileTooLarge.
fn read_bounded(file: File, metadata: &Metadata, max_bytes: u64) -> io::Result<Vec<u8>> {
    if metadata.len() > max_bytes {
        return Err(too_large(max_bytes));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(too_large(max_bytes));
    }
    Ok(bytes)
}

fn too_large(max_bytes: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        format!("larger than the read limit of {max_bytes} bytes"),
    )
}

/// The error for an entry that is not a regular file, naming what it is.
pub(crate) fn not_regular(metadata: &Metadata) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("not a regular file ({})", file_kind(metadata)),
    )
}

fn file_kind(metadata: &Metadata) -> &'static str {
    let file_type = metadata.file_type();
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        if file_type.is_fifo() {
            return "fifo";
        }
        if file_type.is_char_device() {
            return "char device";
        }
        if file_type.is_block_device() {
            return "block device";
        }
        if file_type.is_socket() {
            return "socket";
        }
    }
    if file_type.is_symlink() {
        "symlink"
    } else if file_type.is_dir() {
        "directory"
    } else if is_reparse_point(metadata) {
        "reparse point"
    } else {
        "special file"
    }
}

/// Kernel pseudo filesystems whose files a source read refuses: their content
/// is process or kernel state (environment, page maps, tunables), never
/// project source, and can be unbounded. `f_type` magic numbers from Linux
/// `include/uapi/linux/magic.h` (mainline, checked value by value 2026-12-01;
/// `CONFIGFS_MAGIC` moved there from `fs/configfs` after 6.8).
#[cfg(target_os = "linux")]
const PSEUDO_FILESYSTEMS: [(u32, &str); 13] = [
    (0x9fa0, "proc"),             // PROC_SUPER_MAGIC
    (0x6265_6572, "sysfs"),       // SYSFS_MAGIC
    (0x6462_6720, "debugfs"),     // DEBUGFS_MAGIC
    (0x7472_6163, "tracefs"),     // TRACEFS_MAGIC
    (0x7363_6673, "securityfs"),  // SECURITYFS_MAGIC
    (0x0027_e0eb, "cgroup"),      // CGROUP_SUPER_MAGIC
    (0x6367_7270, "cgroup2"),     // CGROUP2_SUPER_MAGIC
    (0xcafe_4a11, "bpf"),         // BPF_FS_MAGIC
    (0x6265_6570, "configfs"),    // CONFIGFS_MAGIC
    (0xde5e_81e4, "efivarfs"),    // EFIVARFS_MAGIC
    (0x6165_676c, "pstore"),      // PSTOREFS_MAGIC
    (0xf97c_ff8c, "selinuxfs"),   // SELINUX_MAGIC
    (0x4249_4e4d, "binfmt_misc"), // BINFMTFS_MAGIC
];

/// Refuse an opened file that lives on a kernel pseudo filesystem (procfs,
/// sysfs and the rest of [`PSEUDO_FILESYSTEMS`]) with `InvalidInput`. A stored
/// name can be a link into one even when the scan never admitted it (a
/// swapped-in index), so the check runs on the handle every read opens, in
/// [`check_opened_regular`]: no path is resolved again. A failing `fstatfs` refuses nothing, as before. Always
/// `Ok` on hosts other than Linux, which have no such filesystem to reach
/// through a regular-file read.
pub fn reject_pseudo_filesystem(file: &fs::File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    match rustix::fs::fstatfs(file) {
        Ok(stat) => {
            // `f_type` is a signed word whose width varies by architecture;
            // every magic number fits its low 32 bits.
            #[allow(clippy::unnecessary_cast)]
            let magic = stat.f_type as u32;
            if let Some((_, name)) = PSEUDO_FILESYSTEMS.iter().find(|(m, _)| *m == magic) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("file is on a pseudo filesystem ({name})"),
                ));
            }
        }
        Err(error) => tracing::debug!(%error, "fstatfs failed; not checking the filesystem"),
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
    Ok(())
}

/// Whether `relative` carries the one extension MPEG-TS shares with a language.
fn has_mpeg_ts_extension(relative: &str) -> bool {
    let bytes = relative.as_bytes();
    bytes.len() > 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b".ts")
}

/// Whether a file starting with `head` is an MPEG transport stream, the other
/// thing a `.ts` file can be: tree-sitter takes tens of seconds on a clip for
/// zero symbols. Both conditions are required:
///   1. the sync byte 0x47 opens each of the first [`MPEG_TS_MIN_PACKETS`]
///      188-byte packets, as it opens every packet of a stream;
///   2. the head is binary: at least 1/64 of it is control bytes other than
///      the whitespace ones, as any compressed payload carries.
///
/// 0x47 is `G`, so source could satisfy (1) by putting one at every stride;
/// no source carries the dozens of control bytes (2) asks for.
fn is_mpeg_transport_stream(head: &[u8]) -> bool {
    let head = &head[..head.len().min(MPEG_TS_SNIFF_BYTES)];
    let last_sync = MPEG_TS_PACKET_SIZE * (MPEG_TS_MIN_PACKETS - 1);
    if head.len() <= last_sync {
        return false;
    }
    if (0..=last_sync)
        .step_by(MPEG_TS_PACKET_SIZE)
        .any(|offset| head[offset] != MPEG_TS_SYNC_BYTE)
    {
        return false;
    }
    let control = head
        .iter()
        .filter(|&&byte| byte < 0x20 && !(0x09..=0x0d).contains(&byte))
        .count();
    control * 64 >= head.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codegraph-source-file-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// `packets` transport-stream packets with a deterministic binary payload.
    fn clip(packets: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9_u32;
        let mut payload = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        };
        (0..packets)
            .flat_map(|_| {
                std::iter::once(MPEG_TS_SYNC_BYTE)
                    .chain((0..187).map(|_| payload()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn a_transport_stream_needs_sixteen_aligned_packets_and_a_binary_head() {
        assert!(is_mpeg_transport_stream(&clip(16)));
        assert!(is_mpeg_transport_stream(&clip(64)));
        assert!(!is_mpeg_transport_stream(&clip(15)), "too short to judge");
        let mut misaligned = clip(64);
        misaligned[188 * 7] = b'x';
        assert!(!is_mpeg_transport_stream(&misaligned));

        // TypeScript with a `G` at every stride and one raw NUL is still text.
        let mut source = Vec::new();
        for _ in 0..16 {
            let mut line = b"G".to_vec();
            line.extend(std::iter::repeat_n(b'a', 186));
            line.push(b'\n');
            source.extend(line);
        }
        source[100] = 0;
        assert!(!is_mpeg_transport_stream(&source));
    }

    #[test]
    fn the_extension_check_is_the_last_three_characters_case_blind() {
        assert!(has_mpeg_ts_extension("clips/a.ts"));
        assert!(has_mpeg_ts_extension("CLIP.TS"));
        assert!(has_mpeg_ts_extension("types.d.ts"));
        assert!(!has_mpeg_ts_extension(".ts"));
        assert!(!has_mpeg_ts_extension("a.tsx"));
        assert!(!has_mpeg_ts_extension("a.mts"));
    }

    #[test]
    fn reads_text_lossily_stamps_oversize_and_recognises_clips() {
        let dir = temp_dir("read");
        fs::write(dir.join("app.ts"), "export const a = 1;\n").unwrap();
        fs::write(dir.join("latin1.c"), b"/* caf\xe9 */\n").unwrap();
        fs::write(dir.join("clip.ts"), clip(64)).unwrap();
        fs::write(dir.join("clip.bin.c"), clip(64)).unwrap();
        fs::write(dir.join("big.ts"), "a".repeat(65)).unwrap();
        fs::write(dir.join("edge.ts"), "a".repeat(64)).unwrap();
        fs::create_dir(dir.join("folder.ts")).unwrap();

        let read = |name: &str| read_source_file(&dir.join(name), name, 64).map(|(_, text)| text);
        assert_eq!(
            read("app.ts").unwrap(),
            SourceText::Text("export const a = 1;\n".to_string())
        );
        assert_eq!(
            read("latin1.c").unwrap(),
            SourceText::Text("/* caf\u{fffd} */\n".to_string())
        );
        assert_eq!(read("big.ts").unwrap(), SourceText::Oversize(65));
        assert_eq!(read("edge.ts").unwrap(), SourceText::Text("a".repeat(64)));
        assert!(read("folder.ts").is_err());
        assert!(read("missing.ts").is_err());

        let read_large =
            |name: &str| read_source_file(&dir.join(name), name, 1024 * 1024).map(|(_, text)| text);
        assert_eq!(
            read_large("clip.ts").unwrap(),
            SourceText::MpegTransportStream
        );
        // Only a `.ts` name can be a transport stream; other binaries decode.
        assert!(matches!(
            read_large("clip.bin.c").unwrap(),
            SourceText::Text(_)
        ));

        assert_eq!(
            SourceText::Oversize(65).hash_input().as_deref(),
            Some("codegraph:oversize:65")
        );
        assert_eq!(SourceText::MpegTransportStream.hash_input(), None);

        let is_source = |name: &str, max: u64| is_source_file(&dir.join(name), name, max).unwrap();
        assert!(!is_source("clip.ts", 1024 * 1024));
        assert!(
            is_source("clip.ts", 64),
            "an oversize clip is recorded by its stamp"
        );
        assert!(is_source("clip.bin.c", 1024 * 1024));
        assert!(is_source("app.ts", 1024 * 1024));
        fs::remove_dir_all(&dir).ok();
    }

    /// What a reader did with a path: the bytes it returned (none for an
    /// open), or the kind and message of its error.
    type Outcome = Result<Vec<u8>, (io::ErrorKind, String)>;

    fn outcome<T>(result: io::Result<T>, bytes: impl FnOnce(T) -> Vec<u8>) -> Outcome {
        result
            .map(bytes)
            .map_err(|error| (error.kind(), error.to_string()))
    }

    fn read_nofollow(path: &Path) -> Outcome {
        outcome(read_regular_file_nofollow(path, 64), |bytes| bytes)
    }

    /// One reader, reduced to its [`Outcome`].
    type Reader = fn(&Path) -> Outcome;

    /// Every reader that follows a link to its target, by name.
    fn following_readers() -> Vec<(&'static str, Reader)> {
        vec![
            ("read_regular_file", |path| {
                outcome(read_regular_file(path, 64), |bytes| bytes)
            }),
            ("read_regular_to_string", |path| {
                outcome(read_regular_to_string(path, 64), String::into_bytes)
            }),
            ("read_regular_to_string_unlimited", |path| {
                outcome(read_regular_to_string_unlimited(path), String::into_bytes)
            }),
            ("open_regular_file", |path| {
                outcome(open_regular_file(path), |_| Vec::new())
            }),
            ("open_regular for reading", |path| {
                outcome(open_regular(path, OpenOptions::new().read(true)), |_| {
                    Vec::new()
                })
            }),
            ("open_regular for reading and writing", |path| {
                let mut options = OpenOptions::new();
                options.read(true).write(true);
                outcome(open_regular(path, &mut options), |_| Vec::new())
            }),
            ("read_source_file", |path| {
                outcome(read_source_file(path, "entry.ts", 64), |(_, text)| {
                    format!("{text:?}").into_bytes()
                })
            }),
            ("is_source_file", |path| {
                outcome(is_source_file(path, "entry.ts", 64), |source| {
                    vec![u8::from(source)]
                })
            }),
        ]
    }

    /// `result` refused an entry that is not a regular file, saying what it is.
    fn assert_refused(what: &str, result: Outcome, kind: &str) {
        match result {
            Ok(bytes) => panic!(
                "{what}: returned {} bytes instead of refusing a {kind}",
                bytes.len()
            ),
            Err((error_kind, message)) => {
                assert_eq!(error_kind, io::ErrorKind::InvalidInput, "{what}: {message}");
                assert!(
                    message.contains(&format!("not a regular file ({kind})")),
                    "{what}: the error must name the {kind}: {message}"
                );
            }
        }
    }

    /// `result` failed with `kind`.
    fn assert_fails(what: &str, result: io::Result<()>, kind: io::ErrorKind) {
        match result {
            Ok(()) => panic!("{what}: succeeded instead of failing with {kind:?}"),
            Err(error) => assert_eq!(error.kind(), kind, "{what}: {error}"),
        }
    }

    #[test]
    fn a_regular_file_reads_as_fs_read_does() {
        let dir = temp_dir("regular");
        let json = dir.join("package.json");
        fs::write(&json, "{\"name\": \"caf\u{e9}\"}\n").unwrap();
        let latin1 = dir.join("latin1.txt");
        fs::write(&latin1, b"caf\xe9\n").unwrap();

        let expected = fs::read(&json).unwrap();
        assert_eq!(
            read_regular_file(&json, CONFIG_READ_LIMIT).unwrap(),
            expected
        );
        assert_eq!(
            read_regular_file_nofollow(&json, STATE_READ_LIMIT).unwrap(),
            expected
        );
        assert_eq!(
            read_regular_to_string(&json, CONFIG_READ_LIMIT).unwrap(),
            fs::read_to_string(&json).unwrap()
        );
        // Bytes are bytes; the string reader is as strict as fs::read_to_string.
        assert_eq!(
            read_regular_file(&latin1, CONFIG_READ_LIMIT).unwrap(),
            b"caf\xe9\n"
        );
        assert_eq!(
            read_regular_to_string(&latin1, CONFIG_READ_LIMIT)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_regular_to_string_unlimited(&json).unwrap(),
            fs::read_to_string(&json).unwrap()
        );
        assert_eq!(
            read_regular_to_string_unlimited(&latin1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        let (file, metadata) = open_regular_file(&json).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.len(), expected.len() as u64);
        drop(file);
        let rewritten = dir.join("rewritten");
        fs::write(&rewritten, "abc").unwrap();
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        std::io::Write::write_all(&mut open_regular(&rewritten, &mut options).unwrap(), b"X")
            .unwrap();
        assert_eq!(fs::read(&rewritten).unwrap(), b"Xbc");

        let missing = dir.join("missing.json");
        for (what, result) in [
            (
                "read_regular_file",
                read_regular_file(&missing, 64).map(drop),
            ),
            (
                "read_regular_to_string",
                read_regular_to_string(&missing, 64).map(drop),
            ),
            (
                "read_regular_to_string_unlimited",
                read_regular_to_string_unlimited(&missing).map(drop),
            ),
            (
                "read_regular_file_nofollow",
                read_regular_file_nofollow(&missing, 64).map(drop),
            ),
            ("open_regular_file", open_regular_file(&missing).map(drop)),
        ] {
            assert_fails(what, result, io::ErrorKind::NotFound);
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_read_stops_one_byte_past_the_limit() {
        let dir = temp_dir("limit");
        let edge = dir.join("edge");
        let over = dir.join("over");
        fs::write(&edge, "a".repeat(64)).unwrap();
        fs::write(&over, "a".repeat(65)).unwrap();

        assert_eq!(read_regular_file(&edge, 64).unwrap().len(), 64);
        assert_eq!(read_regular_to_string(&edge, 64).unwrap(), "a".repeat(64));
        assert_eq!(read_regular_file_nofollow(&edge, 64).unwrap().len(), 64);
        for (what, result) in [
            ("read_regular_file", read_regular_file(&over, 64).map(drop)),
            (
                "read_regular_to_string",
                read_regular_to_string(&over, 64).map(drop),
            ),
            (
                "read_regular_file_nofollow",
                read_regular_file_nofollow(&over, 64).map(drop),
            ),
            (
                "read_regular_file at limit 0",
                read_regular_file(&edge, 0).map(drop),
            ),
        ] {
            assert_fails(what, result, io::ErrorKind::FileTooLarge);
        }
        let empty = dir.join("empty");
        fs::write(&empty, "").unwrap();
        assert!(read_regular_file(&empty, 0).unwrap().is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    /// A handle whose `fstat` was small when checked but that holds more by
    /// the time it is read (a file growing between the check and the read)
    /// is still read only to the byte past the limit, then refused. The
    /// handle's own metadata stands in for the earlier `fstat`: here it comes
    /// from a small file while the bytes come from a large one.
    #[test]
    fn a_handle_holding_more_than_its_metadata_reads_one_byte_past_the_limit() {
        use std::io::Seek as _;

        const MAX: u64 = 64;
        let dir = temp_dir("bounded-handle");
        let small = dir.join("small");
        let large = dir.join("large");
        fs::write(&small, "a".repeat(16)).unwrap();
        fs::write(&large, "a".repeat(1 << 20)).unwrap();
        let small_metadata = fs::metadata(&small).unwrap();
        assert!(small_metadata.len() <= MAX);

        let file = File::open(&large).unwrap();
        // A duplicate shares the file offset, so after the read it tells how
        // far the read went.
        let mut position = file.try_clone().unwrap();
        let result = read_bounded(file, &small_metadata, MAX);
        assert_fails(
            "read_bounded",
            result.map(drop),
            io::ErrorKind::FileTooLarge,
        );
        assert_eq!(position.stream_position().unwrap(), MAX + 1);
        fs::remove_dir_all(&dir).ok();
    }

    /// The unlimited reader reads a file past every limit to its end.
    #[test]
    fn the_unlimited_reader_reads_past_every_limit() {
        let dir = temp_dir("unlimited");
        let big = dir.join("big.tscn");
        let text = "a".repeat(usize::try_from(CONFIG_READ_LIMIT).unwrap() + 1);
        fs::write(&big, &text).unwrap();
        assert_eq!(
            read_regular_to_string(&big, CONFIG_READ_LIMIT)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(read_regular_to_string_unlimited(&big).unwrap(), text);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_directory_is_refused() {
        let dir = temp_dir("directory");
        let sub = dir.join("sub.ts");
        fs::create_dir(&sub).unwrap();
        for (what, read) in following_readers() {
            assert_refused(what, read(&sub), "directory");
        }
        assert_refused(
            "read_regular_file_nofollow",
            read_nofollow(&sub),
            "directory",
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// Run `read` on `path` and assert it refuses a `kind` within a second,
    /// releasing the FIFO at `fifo` if the read blocks on it.
    #[cfg(unix)]
    fn assert_refused_in_time(what: &str, fifo: &Path, path: &Path, read: Reader, kind: &str) {
        let start = std::time::Instant::now();
        let path = path.to_path_buf();
        let result = crate::test_fifo::returns_without_blocking(what, fifo, move || read(&path));
        let elapsed = start.elapsed();
        assert_refused(what, result, kind);
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "{what}: took {elapsed:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = temp_dir("fifo");
        let fifo = dir.join("pipe.ts");
        crate::test_fifo::make_fifo(&fifo);
        let link = dir.join("link.ts");
        std::os::unix::fs::symlink(&fifo, &link).unwrap();

        for (what, read) in following_readers() {
            assert_refused_in_time(what, &fifo, &fifo, read, "fifo");
            assert_refused_in_time(&format!("{what} via a link"), &fifo, &link, read, "fifo");
        }
        let nofollow = "read_regular_file_nofollow";
        assert_refused_in_time(nofollow, &fifo, &fifo, read_nofollow, "fifo");
        let via_link = format!("{nofollow} via a link");
        assert_refused_in_time(&via_link, &fifo, &link, read_nofollow, "symlink");
        fs::remove_dir_all(&dir).ok();
    }

    /// A device is refused from its `stat`, never opened: `/dev/zero` would
    /// otherwise fill memory up to the limit.
    #[cfg(unix)]
    #[test]
    fn devices_are_refused_before_they_are_opened() {
        let dir = temp_dir("device");
        for device in ["/dev/zero", "/dev/null"] {
            let device = Path::new(device);
            let link = dir.join(device.file_name().unwrap());
            std::os::unix::fs::symlink(device, &link).unwrap();
            for (what, read) in following_readers() {
                assert_refused(what, read(device), "char device");
                let via_link = format!("{what} via a link");
                assert_refused(&via_link, read(&link), "char device");
            }
            assert_refused("nofollow", read_nofollow(device), "char device");
            assert_refused("nofollow via a link", read_nofollow(&link), "symlink");
        }
        fs::remove_dir_all(&dir).ok();
    }

    /// The state-file reader refuses every link, dangling or not, without
    /// reading its target; the other readers still follow a link to a regular
    /// file, as a project may link its sources.
    #[cfg(unix)]
    #[test]
    fn the_nofollow_reader_never_follows_a_link() {
        let dir = temp_dir("nofollow");
        let record = dir.join("record");
        fs::write(&record, "{\"pid\": 1}").unwrap();
        let link = dir.join("daemon.pid");
        std::os::unix::fs::symlink("record", &link).unwrap();
        let dangling = dir.join("dangling.pid");
        std::os::unix::fs::symlink(dir.join("absent"), &dangling).unwrap();
        let to_dir = dir.join("directory.pid");
        std::os::unix::fs::symlink(&dir, &to_dir).unwrap();

        for (what, path) in [
            ("a link to a regular file", &link),
            ("a dangling link", &dangling),
            ("a link to a directory", &to_dir),
        ] {
            let result = read_nofollow(path);
            if let Err((_, message)) = &result {
                assert!(!message.contains("pid"), "{what}: {message}");
            }
            assert_refused(what, result, "symlink");
        }
        assert_eq!(read_regular_file(&link, 64).unwrap(), b"{\"pid\": 1}");
        assert_eq!(
            read_source_file(&link, "daemon.pid", 64).unwrap().1,
            SourceText::Text("{\"pid\": 1}".to_string())
        );
        assert_eq!(
            read_regular_file(&dangling, 64).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(fs::read(&record).unwrap(), b"{\"pid\": 1}");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(windows)]
    #[test]
    fn the_nofollow_reader_refuses_a_file_link() {
        let dir = temp_dir("nofollow-windows");
        let record = dir.join("record");
        fs::write(&record, "record").unwrap();
        let link = dir.join("daemon.pid");
        if let Err(error) = std::os::windows::fs::symlink_file(&record, &link) {
            eprintln!("skipped: this host cannot create a file symlink ({error})");
            fs::remove_dir_all(&dir).ok();
            return;
        }
        let error = read_regular_file_nofollow(&link, STATE_READ_LIMIT).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(error.to_string().contains("not a regular file"), "{error}");
        assert_eq!(
            read_regular_file(&link, STATE_READ_LIMIT).unwrap(),
            b"record"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// A named pipe server of `instances` instances, each waiting for a
    /// client. Every open of its path takes one, a `stat` included, and keeps
    /// it: an instance whose client has closed takes no other.
    #[cfg(windows)]
    struct TestPipe {
        path: std::path::PathBuf,
        servers: Vec<std::os::windows::io::OwnedHandle>,
    }

    #[cfg(windows)]
    impl TestPipe {
        fn new(tag: &str, instances: usize) -> Self {
            use std::os::windows::ffi::OsStrExt as _;
            use std::os::windows::io::{FromRawHandle as _, OwnedHandle, RawHandle};

            const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
            const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
            const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
            const PIPE_UNLIMITED_INSTANCES: u32 = 255;
            const INVALID_HANDLE_VALUE: isize = -1;

            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn CreateNamedPipeW(
                    lp_name: *const u16,
                    dw_open_mode: u32,
                    dw_pipe_mode: u32,
                    n_max_instances: u32,
                    n_out_buffer_size: u32,
                    n_in_buffer_size: u32,
                    n_default_time_out: u32,
                    lp_security_attributes: *mut core::ffi::c_void,
                ) -> isize;
            }

            let path = std::path::PathBuf::from(format!(
                r"\\.\pipe\codegraph-source-file-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            ));
            let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
            name.push(0);
            let servers = (0..instances)
                .map(|instance| {
                    // The first instance claims the name: no other pipe answers it.
                    let first = if instance == 0 {
                        FILE_FLAG_FIRST_PIPE_INSTANCE
                    } else {
                        0
                    };
                    // SAFETY: `name` is a NUL-terminated UTF-16 name that
                    // outlives the call; no security attributes are passed.
                    let raw = unsafe {
                        CreateNamedPipeW(
                            name.as_ptr(),
                            PIPE_ACCESS_DUPLEX | first,
                            PIPE_REJECT_REMOTE_CLIENTS,
                            PIPE_UNLIMITED_INSTANCES,
                            512,
                            512,
                            0,
                            core::ptr::null_mut(),
                        )
                    };
                    assert_ne!(
                        raw,
                        INVALID_HANDLE_VALUE,
                        "create instance {instance} of {}: {}",
                        path.display(),
                        io::Error::last_os_error()
                    );
                    // SAFETY: CreateNamedPipeW succeeded, so `raw` is a handle
                    // nobody else owns.
                    unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) }
                })
                .collect();
            Self { path, servers }
        }

        /// Close every server end, which ends a read waiting on the pipe.
        fn close(&mut self) {
            self.servers.clear();
        }
    }

    /// Run `read` on a worker thread and return its result. A read still
    /// running after two seconds waits on the pipe: the test closes `pipe`,
    /// which ends that read, and fails.
    #[cfg(windows)]
    fn returns_without_waiting<T: Send + 'static>(
        what: &str,
        pipe: &mut TestPipe,
        read: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        use std::sync::mpsc::{self, RecvTimeoutError};
        use std::time::Duration;

        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read());
        });
        match receiver.recv_timeout(Duration::from_secs(2)) {
            Ok(value) => return value,
            Err(RecvTimeoutError::Disconnected) => panic!("{what}: the read panicked"),
            Err(RecvTimeoutError::Timeout) => {}
        }
        pipe.close();
        let after = match receiver.recv_timeout(Duration::from_secs(5)) {
            Err(RecvTimeoutError::Timeout) => "it was still waiting 5 s after the pipe closed",
            _ => "it returned only once the pipe closed",
        };
        panic!(
            "{what}: waited on the named pipe {} for 2 s; {after}",
            pipe.path.display()
        );
    }

    /// Every reader that follows links, `open_regular_file` among them,
    /// refuses a named pipe as what it is without waiting on it: on Windows a
    /// pipe's metadata passes for a regular file's, so only the type of the
    /// opened handle tells them apart.
    #[cfg(windows)]
    #[test]
    fn the_following_readers_refuse_a_named_pipe() {
        let readers = following_readers();
        // A reader's `stat` and its open take an instance apiece.
        let mut pipe = TestPipe::new("following", 2 * readers.len() + 2);
        for (what, read) in readers {
            let path = pipe.path.clone();
            let result = returns_without_waiting(what, &mut pipe, move || read(&path));
            assert_refused(what, result, "pipe");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_nofollow_reader_refuses_a_named_pipe() {
        // Its `lstat` and its open take an instance apiece.
        let mut pipe = TestPipe::new("nofollow", 4);
        let path = pipe.path.clone();
        let what = "read_regular_file_nofollow";
        let result = returns_without_waiting(what, &mut pipe, move || read_nofollow(&path));
        assert_refused(what, result, "pipe");
    }

    /// The check on an opened handle, without the `stat` the readers run
    /// before it: a named pipe and the NUL device are refused as what they are.
    #[cfg(windows)]
    #[test]
    fn the_handle_check_refuses_a_pipe_and_a_char_device() {
        let pipe = TestPipe::new("handle", 2);
        let file = OpenOptions::new()
            .read(true)
            .open(&pipe.path)
            .expect("open the pipe");
        let checked = outcome(check_opened_regular(&file), |_| Vec::new());
        assert_refused("a named pipe handle", checked, "pipe");
        let nul = OpenOptions::new()
            .read(true)
            .open(r"\\.\NUL")
            .expect("open the NUL device");
        let checked = outcome(check_opened_regular(&nul), |_| Vec::new());
        assert_refused("the NUL device", checked, "char device");
    }

    /// Bytes this thread has read from files, as the kernel counts them.
    #[cfg(target_os = "linux")]
    fn thread_rchar() -> u64 {
        fs::read_to_string("/proc/thread-self/io")
            .expect("read /proc/thread-self/io")
            .lines()
            .find_map(|line| line.strip_prefix("rchar:"))
            .and_then(|value| value.trim().parse().ok())
            .expect("an rchar line")
    }

    /// Run `read` on this thread; also return how many bytes it read, less the
    /// reads of `/proc/thread-self/io` that measure it (within a few bytes).
    #[cfg(target_os = "linux")]
    fn bytes_read_by<T>(read: impl FnOnce() -> T) -> (T, u64) {
        let first = thread_rchar();
        let second = thread_rchar();
        let value = read();
        let after = thread_rchar();
        (value, (after - second).saturating_sub(second - first))
    }

    /// `/proc/self/pagemap` is a regular file that reports size 0 and yields
    /// data far past any limit. It lives on procfs, so every reader refuses it
    /// once opened, before a byte is read. With only the regular-file checks
    /// of #360 it was read to the byte past the limit and then refused as
    /// FileTooLarge.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pseudo_file_reporting_size_zero_is_refused_before_a_read() {
        const MEASURING_SLACK: u64 = 64;
        let pagemap = Path::new("/proc/self/pagemap");
        assert_eq!(fs::metadata(pagemap).unwrap().len(), 0);
        // pagemap hands out 8-byte entries, so a limit one short of a multiple
        // of 8 would let a read reach the byte past it.
        let max = 4095;
        let (result, read) = bytes_read_by(|| read_regular_file(pagemap, max));
        assert_pseudo(result, "proc");
        assert!(read <= MEASURING_SLACK, "read {read} bytes");
        let (result, read) = bytes_read_by(|| read_regular_file_nofollow(pagemap, max));
        assert_pseudo(result, "proc");
        assert!(read <= MEASURING_SLACK, "read {read} bytes");
        let (result, read) = bytes_read_by(|| read_regular_to_string(pagemap, CONFIG_READ_LIMIT));
        assert_pseudo(result, "proc");
        assert!(read <= MEASURING_SLACK, "read {read} bytes");
    }

    /// A file over the limit is stamped from its `stat` before it is opened,
    /// so one this process may not read is still recorded by its size.
    #[cfg(unix)]
    #[test]
    fn an_oversize_file_is_stamped_without_being_opened() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("oversize-unreadable");
        let big = dir.join("big.ts");
        fs::write(&big, "a".repeat(65)).unwrap();
        fs::set_permissions(&big, fs::Permissions::from_mode(0o000)).unwrap();
        let read = read_source_file(&big, "big.ts", 64).map(|(_, text)| text);
        let is_source = is_source_file(&big, "big.ts", 64);
        fs::set_permissions(&big, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(read.unwrap(), SourceText::Oversize(65));
        assert!(is_source.unwrap());
        fs::remove_dir_all(&dir).ok();
    }

    /// A failed read is recorded as unreadable unless the path names no
    /// regular file the scan admits: gone, under a file, a looping link, or
    /// refused as no regular file.
    #[test]
    fn a_failed_read_is_unreadable_unless_the_path_names_no_regular_file() {
        let failed = |kind: io::ErrorKind| SourceText::of_failed_read(&io::Error::from(kind));
        for gone in [
            io::ErrorKind::NotFound,
            io::ErrorKind::NotADirectory,
            io::ErrorKind::InvalidInput,
        ] {
            assert_eq!(failed(gone), None, "{gone:?}");
        }
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::ResourceBusy,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::Other,
        ] {
            let unreadable = SourceText::Unreadable(ReadFailure {
                kind,
                raw_os_error: None,
            });
            assert_eq!(failed(kind), Some(unreadable), "{kind:?}");
        }
        let dir = temp_dir("failed-read");
        let missing = read_source_file(&dir.join("missing.ts"), "missing.ts", 64).unwrap_err();
        assert_eq!(SourceText::of_failed_read(&missing), None);
        let folder = dir.join("folder.ts");
        fs::create_dir(&folder).unwrap();
        let folder = read_source_file(&folder, "folder.ts", 64).unwrap_err();
        assert_eq!(SourceText::of_failed_read(&folder), None);
        fs::write(dir.join("file.ts"), "x").unwrap();
        let under = dir.join("file.ts").join("under.ts");
        let under = read_source_file(&under, "file.ts/under.ts", 64).unwrap_err();
        assert_eq!(SourceText::of_failed_read(&under), None, "{under}");
        #[cfg(unix)]
        {
            let link = dir.join("loop.ts");
            std::os::unix::fs::symlink(&link, &link).unwrap();
            let looped = read_source_file(&link, "loop.ts", 64).unwrap_err();
            assert_eq!(SourceText::of_failed_read(&looped), None, "{looped}");
        }
        fs::remove_dir_all(&dir).ok();
    }

    /// Two failed reads whose kind Rust does not name are told apart by the
    /// code the operating system gave each: a failure keeps it.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_failed_read_keeps_the_code_the_os_gave_it() {
        // An I/O error and a missing device on Unix, a sharing and a lock
        // violation on Windows: codes std decodes to no kind of its own.
        #[cfg(unix)]
        let (one, other) = (
            rustix::io::Errno::IO.raw_os_error(),
            rustix::io::Errno::NXIO.raw_os_error(),
        );
        #[cfg(windows)]
        let (one, other) = (32, 33);
        let error = io::Error::from_raw_os_error;
        assert_eq!(
            error(one).kind(),
            error(other).kind(),
            "{} and {} have one kind",
            error(one),
            error(other)
        );
        let failed = |code: i32| SourceText::of_failed_read(&error(code));
        assert!(
            matches!(failed(one), Some(SourceText::Unreadable(_))),
            "{:?}",
            failed(one)
        );
        assert_ne!(
            failed(one),
            failed(other),
            "only the OS code tells them apart"
        );
    }

    /// An unreadable file records no hash input and an empty content hash,
    /// which no content hashes to; a text and a size stamp record their hash.
    #[test]
    fn an_unreadable_file_records_an_empty_content_hash() {
        let unreadable = SourceText::Unreadable(ReadFailure {
            kind: io::ErrorKind::PermissionDenied,
            raw_os_error: None,
        });
        assert_eq!(unreadable.hash_input(), None);
        assert_eq!(unreadable.content_hash(), Some(String::new()));
        assert_ne!(hash_content(""), "", "an empty file still hashes");
        assert_eq!(
            SourceText::Text(String::new()).content_hash(),
            Some(hash_content(""))
        );
        assert_eq!(
            SourceText::Oversize(65).content_hash(),
            Some(hash_content("codegraph:oversize:65"))
        );
        assert_eq!(SourceText::MpegTransportStream.content_hash(), None);
    }

    /// The probe opens a file within the limit the way a read does, so a file
    /// whose mode denies the read fails it with the read's error; a file over
    /// the limit is not opened at all.
    #[cfg(unix)]
    #[test]
    fn the_probe_opens_a_file_the_way_a_read_does() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = temp_dir("probe");
        let small = dir.join("small.ts");
        let big = dir.join("big.ts");
        fs::write(&small, "a".repeat(64)).unwrap();
        fs::write(&big, "a".repeat(65)).unwrap();
        let probe = |path: &Path| probe_source_file(path, &fs::metadata(path).unwrap(), 64);
        probe(&small).expect("a readable file opens");
        probe(&big).expect("a file over the limit is not opened");
        for path in [&small, &big] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        let denied = File::open(&small).is_err();
        let small_probe = probe(&small);
        let big_probe = probe(&big);
        let small_read = read_source_file(&small, "small.ts", 64);
        for path in [&small, &big] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        fs::remove_dir_all(&dir).ok();
        if !denied {
            eprintln!("skipped: this process reads a file whatever its mode (root)");
            return;
        }
        let error = small_probe.expect_err("a file whose mode denies the read");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert_eq!(small_read.unwrap_err().kind(), error.kind());
        big_probe.expect("a file over the limit is not opened, whatever its mode");
        let pagemap = Path::new("/proc/self/pagemap");
        if cfg!(target_os = "linux") && pagemap.exists() {
            let error = probe(pagemap).expect_err("a pseudo filesystem file");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        }
    }

    const CEILING: u64 = MAX_FILE_SIZE_CEILING;

    /// No caller can lift the read limit past the ceiling: a file one byte
    /// over it is stamped even when the caller passes no limit at all.
    #[test]
    fn the_read_limit_is_clamped_to_the_ceiling() {
        let dir = temp_dir("ceiling");
        let over = dir.join("over.ts");
        fs::File::create(&over)
            .unwrap()
            .set_len(CEILING + 1)
            .unwrap();
        let at = dir.join("at.ts");
        fs::File::create(&at).unwrap().set_len(CEILING).unwrap();

        // Only the variant and a length, never 16 MiB of text, in a failure.
        let shape = |text: SourceText| match text {
            SourceText::Text(text) => format!("Text({} bytes)", text.len()),
            other => format!("{other:?}"),
        };
        let (_, text) = read_source_file(&over, "over.ts", u64::MAX).unwrap();
        assert_eq!(shape(text), format!("Oversize({})", CEILING + 1));
        let (_, text) = read_source_file(&at, "at.ts", u64::MAX).unwrap();
        assert_eq!(shape(text), format!("Text({CEILING} bytes)"));
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(target_os = "linux")]
    fn assert_pseudo(result: io::Result<impl std::fmt::Debug>, filesystem: &str) {
        let error = result.expect_err("a pseudo filesystem file is refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(
            error
                .to_string()
                .contains(&format!("pseudo filesystem ({filesystem})")),
            "{error}"
        );
    }

    /// A stored name linked into procfs or sysfs is refused once opened,
    /// whatever the limit, while regular files on tmpfs and disk still read.
    /// Every reader refuses it, links followed or not: the check is part of
    /// the handle check both kinds of open share.
    #[cfg(target_os = "linux")]
    #[test]
    fn pseudo_filesystem_files_are_refused_once_opened() {
        let samples = [
            ("/proc/self/status", "proc"),
            ("/proc/self/pagemap", "proc"),
            ("/sys/kernel/mm/transparent_hugepage/enabled", "sysfs"),
        ];
        for (path, filesystem) in samples {
            let path = Path::new(path);
            if !path.exists() {
                continue;
            }
            // A limit under the file's stat size stamps it unopened, as for
            // any file; nothing is read either way.
            for max in [1024 * 1024, u64::MAX] {
                assert_pseudo(read_source_file(path, "a.rb", max), filesystem);
                assert_pseudo(is_source_file(path, "a.ts", max), filesystem);
            }
            assert_pseudo(open_regular_file(path), filesystem);
            assert_pseudo(read_regular_to_string(path, CONFIG_READ_LIMIT), filesystem);
            // The entry itself, not a link to it: a link is refused before it
            // is opened (`the_nofollow_reader_never_follows_a_link`).
            assert_pseudo(
                read_regular_file_nofollow(path, STATE_READ_LIMIT),
                filesystem,
            );
        }

        let shm = Path::new("/dev/shm");
        let mut dirs = vec![temp_dir("pseudo-disk")];
        if shm.is_dir() {
            let dir = shm.join(format!("codegraph-source-file-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            dirs.push(dir);
        }
        for dir in &dirs {
            let path = dir.join("app.ts");
            fs::write(&path, "export const a = 1;\n").unwrap();
            let (_, text) = read_source_file(&path, "app.ts", 64).unwrap();
            assert_eq!(text, SourceText::Text("export const a = 1;\n".to_string()));
            assert!(is_source_file(&path, "app.ts", 64).unwrap());
            assert!(open_regular_file(&path).unwrap().1.is_file());
            assert_eq!(
                read_regular_to_string(&path, 64).unwrap(),
                "export const a = 1;\n"
            );
            assert_eq!(
                read_regular_file_nofollow(&path, 64).unwrap(),
                b"export const a = 1;\n"
            );
            fs::remove_dir_all(dir).ok();
        }
    }

    /// The check reads nothing: the refused handle is still at offset 0.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_pseudo_filesystem_check_runs_on_the_handle_before_any_read() {
        use std::io::Seek as _;
        for (path, filesystem) in [
            ("/proc/self/status", "proc"),
            ("/proc/self/pagemap", "proc"),
            ("/sys/kernel/mm/transparent_hugepage/enabled", "sysfs"),
        ] {
            let Ok(mut file) = fs::File::open(path) else {
                continue;
            };
            assert_pseudo(reject_pseudo_filesystem(&file), filesystem);
            assert_eq!(file.stream_position().unwrap(), 0, "{path}");
        }
        let dir = temp_dir("pseudo-handle");
        fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
        let file = fs::File::open(dir.join("a.rs")).unwrap();
        reject_pseudo_filesystem(&file).expect("a regular file on disk is not refused");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_stored_read_refuses_what_is_not_in_stored_form_without_touching_disk() {
        let missing = Path::new("/codegraph-source-file-test/does/not/exist");
        for stored in [
            "../outside/x.ts",
            "/etc/passwd",
            "a/../b.ts",
            "./a.ts",
            "a//b.ts",
            "",
        ] {
            let error = read_stored_source(missing, stored, 1024).expect_err(stored);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{stored:?}");
        }
        #[cfg(unix)]
        for stored in ["..\\outside\\x.ts", "a\\b.cs"] {
            let error = read_stored_source(missing, stored, 1024).expect_err(stored);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{stored:?}");
        }
        // A stored-form path does reach the filesystem, as `read_source_file`.
        let error = read_stored_source(missing, "src/a.ts", 1024).expect_err("missing");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_stored_read_of_a_stored_form_reads_what_read_source_file_reads() {
        let root = temp_dir("stored");
        let outside = temp_dir("stored-outside");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(outside.join("secret.ts"), "export const secret = 1;\n").unwrap();
        let relative = format!(
            "../{}/secret.ts",
            outside.file_name().unwrap().to_str().unwrap()
        );
        assert!(root.join(&relative).exists(), "the sentinel is readable");

        let stored = read_stored_source(&root, "src/a.ts", 1024).unwrap();
        let direct = read_source_file(&root.join("src/a.ts"), "src/a.ts", 1024).unwrap();
        assert_eq!(stored.1, direct.1);
        assert_eq!(stored.0.len(), direct.0.len());
        let error = read_stored_source(&root, &relative, 1024).expect_err("outside");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);

        // The ceiling applies to stored reads too.
        fs::File::create(root.join("big.ts"))
            .unwrap()
            .set_len(CEILING + 1)
            .unwrap();
        let (_, text) = read_stored_source(&root, "big.ts", u64::MAX).unwrap();
        assert_eq!(text, SourceText::Oversize(CEILING + 1));
        fs::remove_dir_all(&root).ok();
        fs::remove_dir_all(&outside).ok();
    }
}
