//! Literal names for the Unix-only cases: a file or directory name holding a
//! `\`, which on Linux and macOS is an ordinary byte of a name, and symbolic
//! links to targets outside the project.
//!
//! [`crate::support::checked_relative`] refuses a `\` in a fixture path, so
//! every other case keeps that guard; only the builders of this module's
//! operations reach these writers. The names are created at run time: the
//! repository commits none, as a Windows checkout could not hold them.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::support;

/// A fixture path named literally: `/`-separated components, each non-empty,
/// neither `.` nor `..`, with no NUL. Unlike
/// [`support::checked_relative`], a component may hold a `\`, so
/// `..\outside\x.cs` is one name in the project root.
#[track_caller]
pub fn relative(literal: &str) -> PathBuf {
    let plain = !literal.is_empty()
        && !literal.contains('\0')
        && literal
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    assert!(
        plain,
        "literal fixture path `{literal}` must be relative `/`-separated names inside the project"
    );
    literal.split('/').collect()
}

/// Writes `contents` to `root/literal`, creating parent directories, and
/// stamps the file with `mtime`.
#[track_caller]
pub fn write(root: &Path, literal: &str, contents: &str, mtime: SystemTime) {
    let path = root.join(relative(literal));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|err| panic!("create {}: {err}", parent.display()));
    }
    fs::write(&path, contents).unwrap_or_else(|err| panic!("write {}: {err}", path.display()));
    support::set_mtime(&path, mtime);
}

/// Removes the file `root/literal`.
#[track_caller]
pub fn remove(root: &Path, literal: &str) {
    let path = root.join(relative(literal));
    fs::remove_file(&path).unwrap_or_else(|err| panic!("remove {}: {err}", path.display()));
}

/// Creates a symbolic link at the plain fixture path `at` that points to
/// `target`, taken as written.
#[track_caller]
pub fn link(root: &Path, at: &str, target: &str) {
    let path = root.join(support::checked_relative(at));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|err| panic!("create {}: {err}", parent.display()));
    }
    std::os::unix::fs::symlink(target, &path)
        .unwrap_or_else(|err| panic!("link {} to {target}: {err}", path.display()));
}
