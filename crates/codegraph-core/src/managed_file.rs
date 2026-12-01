//! Writing the files codegraph manages inside an index directory without
//! following a link planted there.
//!
//! A repository can commit entries under `.codegraph/`, and a pull can swap
//! them, so an entry codegraph is about to write may be a link to a file or
//! directory outside the project, a dangling link, or a FIFO. Each helper here
//! writes the entry itself and never what a link names: a fresh file replaces
//! whatever held its name, an appended log must already be a regular file,
//! and a directory must be a real one. A directory where a file belongs is
//! refused rather than removed, and so is a Windows directory link or
//! junction, which cannot be removed as a file. Handles opened here are
//! non-blocking on Unix, which changes nothing for a regular file.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use crate::source_file::{check_opened_regular, is_reparse_point, not_regular, open_nofollow_with};

/// A new, empty regular file at `path`, open for reading and writing. Whatever
/// held the name before is removed first: a file, a link (dangling or not,
/// removed itself, so what it names is untouched) or a FIFO. A directory, or
/// a link to one that cannot be removed as a file, is refused. The file is
/// then created exclusively, so an entry that reappears in between is
/// AlreadyExists rather than followed.
pub fn create_fresh(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(entry) if entry.file_type().is_dir() && !is_link(&entry) => {
            return Err(not_regular(&entry));
        }
        Ok(_) => match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let file = open_nofollow_with(
        path,
        OpenOptions::new().read(true).write(true).create_new(true),
    )?;
    checked(file)
}

/// The regular file at `path` opened for appending, created if no entry has
/// the name. An existing entry must be a regular file itself: a link
/// (dangling or not), FIFO, device, socket or directory is refused unopened
/// (InvalidInput, naming what it is). The open never follows a link and does
/// not wait, and the opened handle is checked again.
pub fn open_append_regular(path: &Path) -> io::Result<File> {
    match fs::symlink_metadata(path) {
        Ok(entry) if !entry.file_type().is_file() || is_link(&entry) => {
            return Err(not_regular(&entry));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let file = open_nofollow_with(path, OpenOptions::new().append(true).create(true))?;
    checked(file)
}

/// Make sure `path` is a real directory: create it, one level only, if no
/// entry has the name. An existing entry must be a directory and not a link
/// or junction; anything else is refused (InvalidInput, naming what it is).
pub fn ensure_real_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(entry) => real_dir(&entry),
        Err(error) if error.kind() == io::ErrorKind::NotFound => match fs::create_dir(path) {
            Ok(()) => Ok(()),
            // Created by someone else in between: judge what is there now.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                real_dir(&fs::symlink_metadata(path)?)
            }
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    }
}

fn real_dir(entry: &fs::Metadata) -> io::Result<()> {
    if entry.file_type().is_dir() && !is_link(entry) {
        Ok(())
    } else {
        Err(not_regular_dir(entry))
    }
}

/// Whether the entry is a link: a symlink, or on Windows any reparse point,
/// which covers a junction (`index_paths.rs` judges an index root alike).
fn is_link(entry: &fs::Metadata) -> bool {
    entry.file_type().is_symlink() || is_reparse_point(entry)
}

/// The opened handle must be a regular file, and on Windows not a reparse
/// point opened as itself.
fn checked(file: File) -> io::Result<File> {
    let metadata = check_opened_regular(&file)?;
    if is_reparse_point(&metadata) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file (reparse point)",
        ));
    }
    Ok(file)
}

fn not_regular_dir(entry: &fs::Metadata) -> io::Error {
    let kind = if entry.file_type().is_symlink() {
        "symlink"
    } else if is_reparse_point(entry) {
        "reparse point"
    } else if entry.file_type().is_file() {
        "regular file"
    } else {
        "special file"
    };
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("not a real directory ({kind})"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "codegraph-managed-file-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    /// A directory beside the index directory holding one sentinel file, as
    /// the outside of the project a planted link points into.
    fn outside(dir: &Path) -> (PathBuf, PathBuf) {
        let outside = dir.join("outside");
        fs::create_dir(&outside).unwrap();
        let sentinel = outside.join("sentinel");
        fs::write(&sentinel, b"sentinel").unwrap();
        (outside, sentinel)
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn assert_refused<T: std::fmt::Debug>(what: &str, result: io::Result<T>, kind: &str) {
        let error = result.expect_err(what);
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{what}: {error}");
        assert!(error.to_string().contains(kind), "{what}: {error}");
    }

    /// `path` is a regular file of its own, not a link, holding `bytes`.
    fn assert_own_file(path: &Path, bytes: &[u8]) {
        let entry = fs::symlink_metadata(path).unwrap();
        assert!(entry.file_type().is_file(), "{}: {entry:?}", path.display());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    /// Write `bytes` through `file`, then read them back through the same
    /// handle, as the spill files are read back.
    fn write_and_read_back(mut file: File, bytes: &[u8]) {
        file.write_all(bytes).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut back = Vec::new();
        file.read_to_end(&mut back).unwrap();
        assert_eq!(back, bytes);
    }

    #[cfg(unix)]
    #[test]
    fn create_fresh_replaces_a_link_and_never_writes_through_it() {
        let dir = temp_dir("fresh-link");
        let (outside, sentinel) = outside(&dir);
        let to_file = dir.join(".index-edges.spill");
        std::os::unix::fs::symlink(&sentinel, &to_file).unwrap();
        let dangling = dir.join(".index-refs.spill");
        let absent = outside.join("absent");
        std::os::unix::fs::symlink(&absent, &dangling).unwrap();
        let to_dir = dir.join("daemon.pid.1.tmp");
        std::os::unix::fs::symlink(&outside, &to_dir).unwrap();

        for path in [&to_file, &dangling, &to_dir] {
            write_and_read_back(create_fresh(path).unwrap(), b"fresh");
            assert_own_file(path, b"fresh");
        }
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert!(
            fs::symlink_metadata(&absent).is_err(),
            "dangling target created"
        );
        assert_eq!(entries(&outside), ["sentinel"]);
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn create_fresh_replaces_a_fifo_or_a_file_and_refuses_a_directory() {
        let dir = temp_dir("fresh-other");
        let fifo = dir.join("pipe.spill");
        crate::test_fifo::make_fifo(&fifo);
        let path = fifo.clone();
        let file = crate::test_fifo::returns_without_blocking("create_fresh", &fifo, move || {
            create_fresh(&path)
        });
        write_and_read_back(file.unwrap(), b"fresh");
        assert_own_file(&fifo, b"fresh");

        let old = dir.join("old.spill");
        fs::write(&old, b"stale contents").unwrap();
        write_and_read_back(create_fresh(&old).unwrap(), b"new");
        assert_own_file(&old, b"new");

        let sub = dir.join("occupied");
        fs::create_dir(&sub).unwrap();
        fs::write(sub.join("kept"), b"kept").unwrap();
        assert_refused("a directory", create_fresh(&sub), "directory");
        assert_eq!(fs::read(sub.join("kept")).unwrap(), b"kept");
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn open_append_regular_appends_to_its_own_file_only() {
        let dir = temp_dir("append");
        let log = dir.join("daemon.log");
        open_append_regular(&log)
            .unwrap()
            .write_all(b"one\n")
            .unwrap();
        open_append_regular(&log)
            .unwrap()
            .write_all(b"two\n")
            .unwrap();
        assert_own_file(&log, b"one\ntwo\n");

        let (outside, sentinel) = outside(&dir);
        let to_file = dir.join("linked.log");
        std::os::unix::fs::symlink(&sentinel, &to_file).unwrap();
        let dangling = dir.join("dangling.log");
        let absent = outside.join("absent.log");
        std::os::unix::fs::symlink(&absent, &dangling).unwrap();
        assert_refused("a link to a file", open_append_regular(&to_file), "symlink");
        assert_refused("a dangling link", open_append_regular(&dangling), "symlink");
        assert_refused("a directory", open_append_regular(&outside), "directory");
        for device in ["/dev/zero", "/dev/null"] {
            assert_refused(
                device,
                open_append_regular(Path::new(device)),
                "char device",
            );
        }

        let fifo = dir.join("pipe.log");
        crate::test_fifo::make_fifo(&fifo);
        let path = fifo.clone();
        let result =
            crate::test_fifo::returns_without_blocking("open_append_regular", &fifo, move || {
                open_append_regular(&path)
            });
        assert_refused("a fifo", result, "fifo");

        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert!(
            fs::symlink_metadata(&absent).is_err(),
            "dangling target created"
        );
        assert_eq!(entries(&outside), ["sentinel"]);
        assert!(
            fs::symlink_metadata(&to_file)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn ensure_real_dir_creates_one_level_and_refuses_links_and_files() {
        let dir = temp_dir("dir");
        let diagnostics = dir.join("diagnostics");
        ensure_real_dir(&diagnostics).unwrap();
        ensure_real_dir(&diagnostics).unwrap();
        assert!(fs::symlink_metadata(&diagnostics).unwrap().is_dir());
        let deep = dir.join("missing").join("diagnostics");
        assert_eq!(
            ensure_real_dir(&deep).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(fs::symlink_metadata(dir.join("missing")).is_err());

        let (outside, sentinel) = outside(&dir);
        let to_dir = dir.join("linked");
        std::os::unix::fs::symlink(&outside, &to_dir).unwrap();
        let dangling = dir.join("dangling");
        let absent = outside.join("absent");
        std::os::unix::fs::symlink(&absent, &dangling).unwrap();
        let file = dir.join("file");
        fs::write(&file, b"file").unwrap();
        assert_refused("a link to a directory", ensure_real_dir(&to_dir), "symlink");
        assert_refused("a dangling link", ensure_real_dir(&dangling), "symlink");
        assert_refused("a regular file", ensure_real_dir(&file), "regular file");
        let fifo = dir.join("pipe");
        crate::test_fifo::make_fifo(&fifo);
        assert_refused("a fifo", ensure_real_dir(&fifo), "special file");

        assert!(
            fs::symlink_metadata(&absent).is_err(),
            "dangling target created"
        );
        assert_eq!(entries(&outside), ["sentinel"]);
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        fs::remove_dir_all(&dir).ok();
    }

    /// Runs only where this host may create a file symlink.
    #[cfg(windows)]
    #[test]
    fn windows_links_and_junctions_are_never_written_through() {
        let dir = temp_dir("windows");
        let (outside, sentinel) = outside(&dir);
        let to_file = dir.join("daemon.log");
        if let Err(error) = std::os::windows::fs::symlink_file(&sentinel, &to_file) {
            eprintln!("skipped: this host cannot create a file symlink ({error})");
            fs::remove_dir_all(&dir).ok();
            return;
        }
        assert_refused("a file link", open_append_regular(&to_file), "symlink");

        let junction = dir.join("diagnostics");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .status()
            .expect("run mklink /J");
        assert!(status.success(), "mklink /J failed");
        let error = open_append_regular(&junction).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        let error = ensure_real_dir(&junction).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
        assert!(
            create_fresh(&junction).is_err(),
            "a junction is not removed"
        );

        let dangling = dir.join(".index-refs.spill");
        let absent = outside.join("absent");
        std::os::windows::fs::symlink_file(&absent, &dangling).unwrap();
        write_and_read_back(create_fresh(&dangling).unwrap(), b"fresh");
        assert_own_file(&dangling, b"fresh");
        assert!(
            fs::symlink_metadata(&absent).is_err(),
            "dangling target created"
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
        assert_eq!(entries(&outside), ["sentinel"]);
        fs::remove_dir(&junction).ok();
        fs::remove_dir_all(&dir).ok();
    }
}
