//! Source of a stored file that lies outside the project root is never served.
//!
//! [`crate::CodeGraphEngine`] reads source for every view through one probe;
//! before it reads, [`containment`] decides whether the stored path stays
//! inside the root, first lexically and then through the links on disk. The
//! wording every view uses for a refused file is kept here, so the views, their
//! tests and the documentation quote one text.

use std::fs;
use std::path::Path;

use codegraph_core::project_path::join_within_root;

/// Why a stored file's source is not served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutsideReason {
    /// The stored path itself leaves the root: a parent component, an absolute
    /// path, or a platform prefix. Decided without touching the filesystem.
    Lexical,
    /// The stored path is inside the root, but a link on disk takes it out.
    Link,
}

/// The reason a refused file is not served, after `not served: `.
pub const NOT_SERVED_LEXICAL: &str =
    "its stored path leads outside the project root, so CodeGraph does not read it.";

/// The reason a file reached through a link out of the root is not served.
pub const NOT_SERVED_LINK: &str = "it resolves through a link to a location outside the project root, so CodeGraph does not serve its source.";

/// The start of the `codegraph context` notice naming the refused files.
pub const CONTEXT_NOTICE_PREFIX: &str =
    "left out the code of symbols in files outside the project root: ";

impl OutsideReason {
    /// The sentence that follows `not served: ` for this reason.
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Lexical => NOT_SERVED_LEXICAL,
            Self::Link => NOT_SERVED_LINK,
        }
    }

    /// `not served: <explanation>`, the note every view prints for the file.
    pub fn note(self) -> String {
        format!("not served: {}", self.explanation())
    }
}

/// Where a stored path leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Containment {
    /// Inside the root, through every link on the way.
    Inside,
    /// Outside the root; its source is not served.
    Outside(OutsideReason),
    /// Inside the root lexically, but the path does not resolve on disk (it
    /// is missing or unreadable). Its source is unreadable as well.
    Unresolved,
}

/// Where `stored` leads from `root`, whose canonical form is `canonical_root`.
///
/// The lexical check runs first and makes no filesystem call. The real path
/// is compared with the canonical root component by component, so a sibling
/// such as `/a/proj2` is not inside `/a/proj`; both sides come from
/// `canonicalize`, so on Windows both carry the case stored on disk.
pub(crate) fn containment(root: &Path, canonical_root: &Path, stored: &str) -> Containment {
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
        let base = std::env::temp_dir().join(format!("cg-mcp-sibling-{}", std::process::id()));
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
