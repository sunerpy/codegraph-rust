//! `codegraph init --local-only`: the index folder's `.gitignore` becomes a
//! lone `*`, which ignores the file itself too, so nothing of CodeGraph's
//! shows in `git status` and nothing asks to be committed (upstream
//! `makeGitignoreLocalOnly`, `src/directory.ts` @461a5d87).
//!
//! A new index folder already gets that file (`codegraph_store`'s
//! `INITIAL_GITIGNORE_BYTES`), but one that existed before is never
//! backfilled: one built before CodeGraph wrote the file, one holding the
//! shareable default upstream CodeGraph generates, one holding only its
//! config. This converts those. Only a file that is missing or that upstream
//! generated is replaced; one with the user's own rules, one a repository
//! has committed to share the rule, and an entry that is not a regular file
//! (a link above all, which is never written through) stay as they are.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use codegraph_core::IndexPaths;
use codegraph_watch::GitTracking;

/// The `.gitignore` that ignores itself too: no header, nothing else.
const LOCAL_ONLY: &[u8] = b"*\n";

/// The shareable default upstream generates (`GITIGNORE_CONTENT`), meant to
/// be committed.
const UPSTREAM_DEFAULT: &str = "# CodeGraph data files \u{2014} local to each machine, not for committing.\n\
# Ignore everything in .codegraph/ except this file itself, so transient\n\
# files (the database, daemon.pid, sockets, logs) never show up in git.\n\
*\n\
!.gitignore\n";

/// The first line of every `.gitignore` upstream has generated
/// (`GITIGNORE_MARKER`).
const UPSTREAM_MARKER: &str = "# CodeGraph data files";

/// A `.gitignore` larger than this is not one CodeGraph generated, and is
/// left as it is without being read through.
const READ_LIMIT: u64 = 64 * 1024;

/// What [`make_local_only`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The file is a lone `*` now.
    Written,
    /// It already was.
    Unchanged,
    /// It holds rules CodeGraph did not write; left as it is.
    Customized,
    /// A link, or another entry that is not a regular file; left as it is.
    NotRegular,
    /// Git tracks it, so rewriting it would show up as a change; left as it
    /// is.
    Tracked,
    /// Git could not say whether it tracks it; left as it is, as if it did.
    Unknown,
}

/// What a `.gitignore` holds, its line endings set aside.
enum Content {
    /// A lone `*` already.
    LocalOnly,
    /// A default upstream generated.
    Generated,
    /// Anything else.
    Custom,
}

/// Make the index folder's `.gitignore` local-only, unless it is the user's
/// own, a link, or tracked by git (fail closed: a git that cannot say counts
/// as tracking it). The entry is read without following a link, and the new
/// file is created in the index folder under a name of its own and renamed
/// over the old one, so nothing a link names is ever written.
pub(crate) fn make_local_only(paths: &IndexPaths) -> io::Result<Outcome> {
    let path = paths.gitignore();
    match codegraph_core::source_file::read_regular_file_nofollow(&path, READ_LIMIT) {
        Ok(bytes) => match classify(&bytes) {
            Content::LocalOnly => return Ok(Outcome::Unchanged),
            Content::Custom => return Ok(Outcome::Customized),
            Content::Generated => {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or(".gitignore");
                match codegraph_watch::git_tracks(paths.current_root(), name) {
                    GitTracking::Untracked => {}
                    GitTracking::Tracked => return Ok(Outcome::Tracked),
                    GitTracking::Unknown => return Ok(Outcome::Unknown),
                }
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        // A link (dangling or not), junction, FIFO, folder or device.
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
            return Ok(Outcome::NotRegular);
        }
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            return Ok(Outcome::Customized);
        }
        Err(error) => return Err(error),
    }
    write_local_only(paths)?;
    Ok(Outcome::Written)
}

fn classify(bytes: &[u8]) -> Content {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Content::Custom;
    };
    let text = text.replace("\r\n", "\n");
    if text == "*\n" || text == "*" {
        Content::LocalOnly
    } else if text == UPSTREAM_DEFAULT || is_stale_upstream_default(&text) {
        Content::Generated
    } else {
        Content::Custom
    }
}

/// Upstream's `isStaleDefaultGitignore`: its header first, and no `*` line,
/// as each explicit list it generated before the wildcard, both judged after
/// JavaScript's `trim` ([`js_blank`]).
fn is_stale_upstream_default(text: &str) -> bool {
    text.trim_start_matches(js_blank)
        .starts_with(UPSTREAM_MARKER)
        && !text
            .split('\n')
            .any(|line| line.trim_matches(js_blank) == "*")
}

/// What JavaScript's `trim` drops: its WhiteSpace (tab, vertical tab, form
/// feed, the byte order mark and the space separators) and LineTerminator
/// (LF, CR, U+2028, U+2029). Unlike `char::is_whitespace` it holds the byte
/// order mark and not NEL (U+0085).
fn js_blank(c: char) -> bool {
    // The space separators U+2000 to U+200A.
    ('\u{2000}'..='\u{200a}').contains(&c)
        || matches!(
            c,
            '\t' | '\n'
                | '\u{b}'
                | '\u{c}'
                | '\r'
                | ' '
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
}

/// Write the lone `*` to a new file in the index folder, then rename it over
/// the `.gitignore`: a rename replaces a link put there in between rather
/// than writing through it. The new file has a name no other process uses
/// ([`staging_path`]), so two inits converting one folder at once never
/// remove each other's, and only the file this one created is removed when
/// the write fails.
fn write_local_only(paths: &IndexPaths) -> io::Result<()> {
    let staging = staging_path(&paths.gitignore());
    // Created exclusively: whatever already holds the name, a link included,
    // is neither followed nor removed.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    let written = file.write_all(LOCAL_ONLY).and_then(|()| file.sync_all());
    drop(file);
    let renamed = written.and_then(|()| std::fs::rename(&staging, paths.gitignore()));
    if renamed.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    renamed
}

/// A sibling of `target` to stage its new content in:
/// `<target>.<pid>.<random>.tmp`, unique to this process and hard to guess.
/// The random part comes from std's `RandomState`, keyed from the operating
/// system's random source, as the daemon's `writer.pid` staging name is.
fn staging_path(target: &Path) -> PathBuf {
    use std::hash::{BuildHasher as _, Hasher as _};

    let random = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(".{}.{random:016x}.tmp", std::process::id()));
    PathBuf::from(name)
}

/// The `.gitignore` as init names it: `<index folder>/.gitignore`.
pub(crate) fn shown(paths: &IndexPaths) -> String {
    let folder = paths
        .current_root()
        .file_name()
        .map_or_else(|| ".codegraph".into(), |name| name.to_string_lossy());
    format!("{folder}/.gitignore")
}

/// What init says about `outcome`.
pub(crate) fn message(file: &str, outcome: Outcome) -> String {
    let left = format!("Left {file} as it is because");
    match outcome {
        Outcome::Written => {
            format!("{file} now ignores itself, so nothing of CodeGraph's shows in git.")
        }
        Outcome::Unchanged => format!("{file} already ignores itself."),
        Outcome::Customized => format!(
            "{left} it has your own rules. A lone * in it would keep the whole folder out of git."
        ),
        Outcome::NotRegular => format!(
            "{left} it is a link or not a regular file, which CodeGraph does not write through. \
             A regular file holding a lone * would keep the whole folder out of git."
        ),
        Outcome::Tracked => format!(
            "{left} it is committed to this repository, so changing it would show up in git."
        ),
        Outcome::Unknown => format!(
            "{left} git could not say whether it is committed, and changing a committed one \
             would show up in git."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(text: &str) -> &'static str {
        match classify(text.as_bytes()) {
            Content::LocalOnly => "local-only",
            Content::Generated => "generated",
            Content::Custom => "custom",
        }
    }

    #[test]
    fn a_lone_wildcard_is_local_only_with_any_line_ending() {
        for text in ["*\n", "*\r\n", "*"] {
            assert_eq!(kind(text), "local-only", "{text:?}");
        }
    }

    #[test]
    fn upstreams_defaults_are_generated_with_any_line_ending() {
        let stale = "# CodeGraph data files\n*.db\n*.db-wal\n*.db-shm\ncache/\n.dirty\n";
        for text in [
            UPSTREAM_DEFAULT.to_string(),
            UPSTREAM_DEFAULT.replace('\n', "\r\n"),
            stale.to_string(),
            stale.replace('\n', "\r\n"),
            format!("\u{feff}{stale}"),
        ] {
            assert_eq!(kind(&text), "generated", "{text:?}");
        }
    }

    #[test]
    fn anything_else_is_the_users_own() {
        for text in [
            "codegraph.db\n".to_string(),
            format!("{UPSTREAM_DEFAULT}!shared-notes.md\n"),
            // The header with a wildcard of its own is current, not stale.
            "# CodeGraph data files\n*\n".to_string(),
            "**\n".to_string(),
            String::new(),
        ] {
            assert_eq!(kind(&text), "custom", "{text:?}");
        }
        assert!(matches!(classify(b"*\n\xff"), Content::Custom));
    }

    /// Upstream trims with JavaScript's `trim`, which drops U+3000 and the
    /// byte order mark but keeps NEL (U+0085), unlike `char::is_whitespace`.
    #[test]
    fn blank_is_what_javascripts_trim_drops() {
        let stale = "# CodeGraph data files\n*.db\n";
        assert_eq!(kind(&format!("\u{3000}{stale}")), "generated");
        assert_eq!(kind(&format!("\u{85}{stale}")), "custom");
        // A `*` between two NELs is not a `*` line, so the header without
        // one is a stale default.
        assert_eq!(kind("# CodeGraph data files\n\u{85}*\u{85}\n"), "generated");
        assert_eq!(kind("# CodeGraph data files\n\u{2028}*\u{a0}\n"), "custom");
    }
}
