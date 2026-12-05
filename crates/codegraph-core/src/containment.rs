//! Whether a path stored relative to a project root stays inside the root,
//! first lexically and then through the links on disk.
//!
//! The MCP engine asks [`containment`] before it serves a stored file's
//! source, and the installer before it writes an agent's file in a project.
//! Each keeps its own wording for a path it refuses.

use std::fs;
use std::path::Path;

use crate::project_path::join_within_root;

/// Why a stored path leads outside the project root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideReason {
    /// The stored path itself leaves the root: a parent component, an absolute
    /// path, or a platform prefix. Decided without touching the filesystem.
    Lexical,
    /// The stored path is inside the root, but a link on disk takes it out.
    Link,
}

/// Where a stored path leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Containment {
    /// Inside the root, through every link on the way.
    Inside,
    /// Outside the root.
    Outside(OutsideReason),
    /// Inside the root lexically, but the path does not resolve on disk (it
    /// is missing or unreadable).
    Unresolved,
}

/// Where `stored` leads from `root`, whose canonical form is `canonical_root`.
///
/// The lexical check runs first and makes no filesystem call. The real path
/// is compared with the canonical root component by component, so a sibling
/// such as `/a/proj2` is not inside `/a/proj`; both sides come from
/// `canonicalize`, so on Windows both carry the case stored on disk.
pub fn containment(root: &Path, canonical_root: &Path, stored: &str) -> Containment {
    let Ok(joined) = join_within_root(root, stored) else {
        return Containment::Outside(OutsideReason::Lexical);
    };
    match fs::canonicalize(&joined) {
        Ok(real) if real.starts_with(canonical_root) => Containment::Inside,
        Ok(_) => Containment::Outside(OutsideReason::Link),
        Err(_) => Containment::Unresolved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_escapes_are_decided_without_the_filesystem() {
        let root = Path::new("/nonexistent-cg-root/repo");
        for stored in ["../x.rs", "a/../../x.rs", "/etc/passwd", ""] {
            assert_eq!(
                containment(root, root, stored),
                Containment::Outside(OutsideReason::Lexical),
                "{stored:?}"
            );
        }
        assert_eq!(containment(root, root, "src/x.rs"), Containment::Unresolved);
    }

    #[test]
    fn a_sibling_with_the_root_as_its_prefix_is_outside() {
        let base = std::env::temp_dir().join(format!("cg-core-sibling-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("proj/src")).unwrap();
        fs::create_dir_all(base.join("proj2")).unwrap();
        fs::write(base.join("proj/src/in.rs"), "").unwrap();
        fs::write(base.join("proj2/out.rs"), "").unwrap();
        let root = base.join("proj");
        let canonical = root.canonicalize().unwrap();
        assert_eq!(
            containment(&root, &canonical, "src/in.rs"),
            Containment::Inside
        );
        // The sibling's canonical path starts with the root's as a string.
        let sibling = base.join("proj2").canonicalize().unwrap();
        assert!(
            sibling
                .to_string_lossy()
                .starts_with(&*canonical.to_string_lossy())
        );
        assert!(!sibling.starts_with(&canonical));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../proj2", root.join("up")).unwrap();
            std::os::unix::fs::symlink("src", root.join("here")).unwrap();
            assert_eq!(
                containment(&root, &canonical, "up/out.rs"),
                Containment::Outside(OutsideReason::Link)
            );
            assert_eq!(
                containment(&root, &canonical, "here/in.rs"),
                Containment::Inside
            );
        }
        let _ = fs::remove_dir_all(&base);
    }
}
