//! Project-relative paths as the index stores them, and the lexical check
//! that keeps a path inside the project root.
//!
//! Everything here is lexical: no function touches the filesystem, and none
//! translates `\` to `/`. A stored path (`files.path`, `nodes.file_path`) is a
//! sequence of stored names joined by `/`; a stored name is a directory-entry
//! name the index can hold exactly on every host. Resolution candidates follow
//! different rules (`codegraph-resolve`'s `pathutil` folds `..` and translates
//! `\`), so they do not use this module.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Why a relative path does not stay inside the project root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutsideRoot {
    /// No normal component: `""`, `.`.
    Empty,
    /// A NUL byte, which no filesystem path can carry.
    Nul,
    /// A root, a prefix, or (on Windows) drive or stream syntax: `/x`, `C:x`,
    /// `\\?\x`, `a.cs:s`.
    Rooted,
    /// A `..` component anywhere, `a/../b` included.
    Parent,
}

/// Check that `relative`, parsed by this host's path rules, names something
/// under the project root: only normal components, after at most one leading
/// `.`. Never touches the filesystem.
pub fn check_within_root(relative: &str) -> Result<(), OutsideRoot> {
    if relative.contains('\0') {
        return Err(OutsideRoot::Nul);
    }
    let mut normal = false;
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => {
                if cfg!(windows) && part.as_encoded_bytes().contains(&b':') {
                    return Err(OutsideRoot::Rooted);
                }
                normal = true;
            }
            // `components()` yields `.` only first; interior ones are dropped.
            Component::CurDir => {}
            Component::ParentDir => return Err(OutsideRoot::Parent),
            Component::RootDir | Component::Prefix(_) => return Err(OutsideRoot::Rooted),
        }
    }
    if normal {
        Ok(())
    } else {
        Err(OutsideRoot::Empty)
    }
}

/// `root.join(relative)` once [`check_within_root`] accepts `relative`.
pub fn join_within_root(root: &Path, relative: &str) -> Result<PathBuf, OutsideRoot> {
    check_within_root(relative)?;
    Ok(root.join(relative))
}

/// Why a name or path cannot be stored exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstorable {
    /// Not valid Unicode (non-UTF-8 bytes on Unix, a lone surrogate on Windows).
    NotUnicode,
    /// A separator inside one name: `/`, `\` on any host, `:` on Windows.
    Separator,
    /// Not a name at all: empty, `.`, `..`, a NUL, or a root or prefix component.
    NotAName,
}

/// The stored form of one directory-entry name: valid Unicode, not `""`, `.`
/// or `..`, and free of `/`, NUL and `\` (and `:` on Windows).
pub fn stored_name(name: &OsStr) -> Result<&str, Unstorable> {
    let name = name.to_str().ok_or(Unstorable::NotUnicode)?;
    if matches!(name, "" | "." | "..") || name.contains('\0') {
        return Err(Unstorable::NotAName);
    }
    let separator = |c: char| c == '/' || c == '\\' || (cfg!(windows) && c == ':');
    if name.contains(separator) {
        return Err(Unstorable::Separator);
    }
    Ok(name)
}

/// Whether `name` is a stored name ([`stored_name`]).
pub fn is_stored_name(name: &str) -> bool {
    stored_name(OsStr::new(name)).is_ok()
}

/// The stored form of `relative`, a path under the project root parsed by
/// this host's rules: every component a normal, stored name, joined by `/`.
/// `Path::components` already drops interior `.` and repeated separators, so
/// an ordinary path is spelled exactly as before.
pub fn stored_relative(relative: &Path) -> Result<String, Unstorable> {
    let mut stored = String::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(Unstorable::NotAName);
        };
        let name = stored_name(part)?;
        if !stored.is_empty() {
            stored.push('/');
        }
        stored.push_str(name);
    }
    if stored.is_empty() {
        return Err(Unstorable::NotAName);
    }
    Ok(stored)
}

/// Whether `stored` is in the one form `files.path` and `nodes.file_path`
/// may take: non-empty, and every `/`-separated segment a stored name.
pub fn is_stored_form(stored: &str) -> bool {
    !stored.is_empty() && stored.split('/').all(is_stored_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_relative_paths_stay_inside() {
        for path in [
            "a",
            "a.ts",
            "src/a.ts",
            "./src/a.ts",
            "a/b/c/d.rs",
            ".github/x.yml",
        ] {
            assert_eq!(check_within_root(path), Ok(()), "{path}");
        }
    }

    #[test]
    fn escaping_rooted_empty_and_nul_paths_are_refused_with_their_reason() {
        let cases = [
            ("..", OutsideRoot::Parent),
            ("../x", OutsideRoot::Parent),
            ("a/../b", OutsideRoot::Parent),
            ("a/b/..", OutsideRoot::Parent),
            ("/abs", OutsideRoot::Rooted),
            ("/", OutsideRoot::Rooted),
            ("", OutsideRoot::Empty),
            (".", OutsideRoot::Empty),
            ("./", OutsideRoot::Empty),
            ("a\0b", OutsideRoot::Nul),
            ("../a\0", OutsideRoot::Nul),
        ];
        for (path, reason) in cases {
            assert_eq!(check_within_root(path), Err(reason), "{path:?}");
            assert_eq!(
                join_within_root(Path::new("/root"), path),
                Err(reason),
                "{path:?}"
            );
        }
    }

    /// Lexical only: a root that does not exist joins like any other.
    #[test]
    fn joining_never_touches_the_filesystem() {
        let root = Path::new("/codegraph-project-path-test/does/not/exist");
        assert!(!root.exists());
        assert_eq!(
            join_within_root(root, "src/a.ts"),
            Ok(root.join("src/a.ts"))
        );
        assert_eq!(join_within_root(root, "../a.ts"), Err(OutsideRoot::Parent));
    }

    #[test]
    fn stored_names_exclude_separators_and_non_names() {
        for name in ["a", "a.ts", ".hidden", "...", "a b", "名前.rs", "C:web"] {
            if cfg!(windows) && name.contains(':') {
                continue;
            }
            assert_eq!(stored_name(OsStr::new(name)), Ok(name), "{name}");
            assert!(is_stored_name(name), "{name}");
        }
        for (name, reason) in [
            ("", Unstorable::NotAName),
            (".", Unstorable::NotAName),
            ("..", Unstorable::NotAName),
            ("a\0", Unstorable::NotAName),
            ("a/b", Unstorable::Separator),
            ("a\\b", Unstorable::Separator),
            ("..\\x", Unstorable::Separator),
        ] {
            assert_eq!(stored_name(OsStr::new(name)), Err(reason), "{name:?}");
            assert!(!is_stored_name(name), "{name:?}");
        }
    }

    #[test]
    fn stored_relative_spells_ordinary_paths_as_today() {
        let cases = [
            ("src/a.ts", "src/a.ts"),
            ("src//a.ts", "src/a.ts"),
            ("src/./a.ts", "src/a.ts"),
            ("src/a.ts/", "src/a.ts"),
            ("a", "a"),
        ];
        for (path, stored) in cases {
            assert_eq!(
                stored_relative(Path::new(path)).as_deref(),
                Ok(stored),
                "{path}"
            );
        }
        for path in ["", ".", "./a", "../a", "a/../b", "/a", "a\0b"] {
            assert_eq!(
                stored_relative(Path::new(path)),
                Err(Unstorable::NotAName),
                "{path:?}"
            );
        }
    }

    #[test]
    fn stored_form_is_slash_joined_stored_names() {
        for stored in ["a", "src/a.ts", ".github/workflows/ci.yml"] {
            assert!(is_stored_form(stored), "{stored}");
        }
        for stored in [
            "", "/", "/a", "a/", "a//b", "./a", "a/./b", "../a", "a/..", "a\\b", "a\0",
        ] {
            assert!(!is_stored_form(stored), "{stored:?}");
        }
    }

    /// On Unix `\` is an ordinary byte: these stay inside the root, but no
    /// name carrying one is stored, so no host reads it differently.
    #[cfg(unix)]
    #[test]
    fn backslash_names_stay_inside_on_unix_but_are_not_stored() {
        for path in ["..\\x", "\\rooted\\x", "C:\\x", "a\\..\\..\\x"] {
            assert_eq!(check_within_root(path), Ok(()), "{path}");
            assert_eq!(
                stored_relative(Path::new(path)),
                Err(Unstorable::Separator),
                "{path}"
            );
            assert!(!is_stored_form(path), "{path}");
        }
        assert!(is_stored_form("C:web/a.ts"));
        assert_eq!(check_within_root("C:web/a.ts"), Ok(()));
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_utf8_are_not_stored() {
        use std::os::unix::ffi::OsStrExt as _;
        let name = OsStr::from_bytes(b"caf\xe9.cs");
        assert_eq!(stored_name(name), Err(Unstorable::NotUnicode));
        let path = Path::new(OsStr::from_bytes(b"src/caf\xe9/a.cs"));
        assert_eq!(stored_relative(path), Err(Unstorable::NotUnicode));
    }

    #[cfg(windows)]
    #[test]
    fn windows_prefixes_streams_and_parents_are_refused() {
        let cases = [
            ("C:x", OutsideRoot::Rooted),
            ("C:\\x", OutsideRoot::Rooted),
            ("C:/x", OutsideRoot::Rooted),
            ("\\x", OutsideRoot::Rooted),
            ("/x", OutsideRoot::Rooted),
            ("\\\\h\\s\\x", OutsideRoot::Rooted),
            ("//h/s/x", OutsideRoot::Rooted),
            ("\\\\?\\x", OutsideRoot::Rooted),
            ("\\\\?\\C:\\x", OutsideRoot::Rooted),
            ("\\\\?\\UNC\\h\\s\\x", OutsideRoot::Rooted),
            ("\\\\.\\pipe\\x", OutsideRoot::Rooted),
            ("\\\\.\\C:\\x", OutsideRoot::Rooted),
            ("a.cs:s", OutsideRoot::Rooted),
            ("a\\..\\..\\x", OutsideRoot::Parent),
        ];
        for (path, reason) in cases {
            assert_eq!(check_within_root(path), Err(reason), "{path}");
            assert!(!is_stored_form(path), "{path}");
        }
        assert_eq!(
            stored_relative(Path::new("src\\a.ts")).as_deref(),
            Ok("src/a.ts")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_lone_surrogate_is_not_stored() {
        use std::os::windows::ffi::OsStringExt as _;
        let name = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]);
        assert_eq!(stored_name(&name), Err(Unstorable::NotUnicode));
        let path = Path::new("src").join(&name);
        assert_eq!(stored_relative(&path), Err(Unstorable::NotUnicode));
    }

    /// Every string up to five characters over an alphabet that covers
    /// names, dots, both separators, drive and stream syntax, and NUL.
    fn every_short_string() -> Vec<String> {
        const ALPHABET: [char; 6] = ['a', '.', '/', '\\', ':', '\0'];
        let mut all = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..5 {
            frontier = frontier
                .iter()
                .flat_map(|prefix| {
                    ALPHABET.iter().map(move |c| {
                        let mut next = prefix.clone();
                        next.push(*c);
                        next
                    })
                })
                .collect();
            all.extend(frontier.iter().cloned());
        }
        all.extend(
            ["src/a.ts", "C:web/a.ts", "a/b/c", "//h/s/x", "\\\\?\\C:\\x"].map(String::from),
        );
        all
    }

    #[test]
    fn a_stored_form_always_stays_inside_the_root() {
        for s in every_short_string() {
            if is_stored_form(&s) {
                assert_eq!(check_within_root(&s), Ok(()), "{s:?}");
            }
        }
    }

    #[test]
    fn the_stored_form_is_exactly_the_fixed_point_of_stored_relative() {
        for s in every_short_string() {
            let fixed = stored_relative(Path::new(&s)).as_deref() == Ok(s.as_str());
            assert_eq!(is_stored_form(&s), fixed, "{s:?}");
        }
    }
}
