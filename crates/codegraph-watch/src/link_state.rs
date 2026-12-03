//! The symlinks an index was built through, and which files must be re-read.
//!
//! The scan follows symlinks (upstream #935), so retargeting a link can point
//! an indexed logical path at a different file with the same size and mtime.
//! Sync's stat pre-filter would then keep the old graph although
//! `index --force` reads the new target. Every full build therefore records
//! the links it followed under [`FOLLOWED_LINKS_KEY`], and a full sync (and
//! the pending inventory) bypasses the stat pre-filter at or under each
//! current link whose identity is new or changed. A missing or malformed
//! record means the identity is unknown — any index built before this record
//! existed, including one that tracked a regular path later replaced by a
//! link — so every current link is re-read until a full sync records it.
//!
//! The record also tells a sync which entries are links where a directory
//! that lost its search bit refuses to look them up, so that a sync drops a
//! path behind a link the scan cannot follow, as the scan does
//! ([`behind_an_unfollowable_link`]). It is as old as the last full build:
//! an entry it names that the directory now lists as anything but a link,
//! such as a regular file that has taken a link's place, is no link.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use codegraph_extract::engine::{FollowedLink, LinkKind};
use codegraph_store::Store;

/// `project_metadata` key holding the links the index was built through: a
/// JSON array of `[relative, canonical, "file" | "dir"]`, sorted by path.
pub const FOLLOWED_LINKS_KEY: &str = "followed_links";

fn kind_name(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::File => "file",
        LinkKind::Dir => "dir",
    }
}

/// The canonical record: one row per link, sorted by logical path.
fn encode(links: &[FollowedLink]) -> String {
    let mut links = links.iter().collect::<Vec<_>>();
    links.sort_by(|left, right| left.relative.cmp(&right.relative));
    links.dedup_by(|left, right| left.relative == right.relative);
    let rows = links
        .into_iter()
        .map(|link| {
            serde_json::json!([
                link.relative,
                link.canonical.to_string_lossy(),
                kind_name(link.kind)
            ])
        })
        .collect::<Vec<_>>();
    serde_json::Value::Array(rows).to_string()
}

/// `None` for anything that is not exactly the format [`encode`] writes,
/// including rows out of order or a logical path recorded twice: an ambiguous
/// record proves no link identity, so it counts as missing.
fn decode(value: &str) -> Option<BTreeMap<String, (PathBuf, LinkKind)>> {
    let rows: Vec<(String, String, String)> = serde_json::from_str(value).ok()?;
    let mut links = BTreeMap::new();
    let mut previous: Option<String> = None;
    for (relative, canonical, kind) in rows {
        if previous
            .as_ref()
            .is_some_and(|previous| *previous >= relative)
        {
            return None;
        }
        let kind = match kind.as_str() {
            "file" => LinkKind::File,
            "dir" => LinkKind::Dir,
            _ => return None,
        };
        previous = Some(relative.clone());
        links.insert(relative, (PathBuf::from(canonical), kind));
    }
    Some(links)
}

/// Record the links a full build or full sync just indexed through.
pub fn record_followed_links(store: &Store, links: &[FollowedLink]) -> Result<()> {
    store
        .set_project_metadata(FOLLOWED_LINKS_KEY, &encode(links))
        .context("record followed links")?;
    Ok(())
}

/// Whether a full scan passes `relative` by because a symlink on its path
/// cannot be followed: the file is itself such a link, or a directory link
/// above it leads to nothing the scan can list. Asked once a stat of
/// `relative` failed for a reason other than its absence. The scan skips a
/// file link it cannot stat and a directory link it cannot list, so a fresh
/// index holds no row for such a path: it is gone, not unreadable. An entry
/// counts as a link as the scan, which takes entry types from the listing,
/// sees it: by its own `lstat`, or, when a directory above refuses that
/// lookup too, by the record of the links the index was built through,
/// unless the listing of its directory shows it as no link any more.
pub(crate) fn behind_an_unfollowable_link(
    project_root: &Path,
    store: &Store,
    relative: &str,
) -> Result<bool> {
    let recorded = recorded_links(store)?;
    let mut path = project_root.to_path_buf();
    let mut logical = String::new();
    let mut components = relative.split('/').peekable();
    while let Some(component) = components.next() {
        path.push(component);
        if !logical.is_empty() {
            logical.push('/');
        }
        logical.push_str(component);
        let is_link = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata.file_type().is_symlink(),
            Err(_) => recorded.contains_key(&logical) && !listed_as_no_link(&path),
        };
        // The file's own stat was refused already; a directory link is
        // followed only into a directory the scan can list.
        if is_link && (components.peek().is_none() || fs::read_dir(&path).is_err()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the directory holding `path` lists it as an entry that is no
/// symlink, by the type the listing gives, which is the type the scan takes.
/// False when the directory cannot be listed, lists no such name, or cannot
/// give the entry's type without the lookup the directory refused.
fn listed_as_no_link(path: &Path) -> bool {
    let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    entries
        .filter_map(Result::ok)
        .find(|entry| entry.file_name() == name)
        .and_then(|entry| entry.file_type().ok())
        .is_some_and(|kind| !kind.is_symlink())
}

/// The record's links by logical path; none when it is missing or malformed.
fn recorded_links(store: &Store) -> Result<BTreeMap<String, (PathBuf, LinkKind)>> {
    Ok(store
        .get_project_metadata(FOLLOWED_LINKS_KEY)
        .context("read followed links")?
        .as_deref()
        .and_then(decode)
        .unwrap_or_default())
}

/// The logical paths whose stored stat proves nothing because the link that
/// reaches them is new, retargeted, or of unknown identity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct RehashUnder {
    links: Vec<(String, LinkKind)>,
}

impl RehashUnder {
    /// Compare the current scan's links with the record in `store`.
    pub(crate) fn for_scan(store: &Store, current: &[FollowedLink]) -> Result<Self> {
        let recorded = store
            .get_project_metadata(FOLLOWED_LINKS_KEY)
            .context("read followed links")?
            .as_deref()
            .and_then(decode);
        Ok(Self::compare(recorded.as_ref(), current))
    }

    fn compare(
        recorded: Option<&BTreeMap<String, (PathBuf, LinkKind)>>,
        current: &[FollowedLink],
    ) -> Self {
        let links = current
            .iter()
            .filter(|link| {
                recorded.is_none_or(|recorded| {
                    recorded.get(&link.relative) != Some(&(link.canonical.clone(), link.kind))
                })
            })
            .map(|link| (link.relative.clone(), link.kind))
            .collect();
        Self { links }
    }

    /// Whether `relative` must be re-read regardless of its stored stat.
    pub(crate) fn covers(&self, relative: &str) -> bool {
        self.links.iter().any(|(link, kind)| match kind {
            LinkKind::File => relative == link,
            LinkKind::Dir => {
                relative == link
                    || relative
                        .strip_prefix(link.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(relative: &str, canonical: &str, kind: LinkKind) -> FollowedLink {
        FollowedLink {
            relative: relative.to_string(),
            canonical: PathBuf::from(canonical),
            kind,
        }
    }

    #[test]
    fn the_record_round_trips_and_rejects_anything_else() {
        let links = vec![
            link("a.ts", "/x/a.ts", LinkKind::File),
            link("lib", "/x/lib", LinkKind::Dir),
        ];
        let decoded = decode(&encode(&links)).expect("round trip");
        assert_eq!(
            decoded.get("lib"),
            Some(&(PathBuf::from("/x/lib"), LinkKind::Dir))
        );
        assert_eq!(decoded.len(), 2);
        for malformed in ["", "{}", "[[\"a\",\"/x\"]]", "[[\"a\",\"/x\",\"socket\"]]"] {
            assert_eq!(decode(malformed), None, "{malformed:?}");
        }
        // A duplicated or reordered path is ambiguous, so it proves nothing.
        let duplicated = r#"[["lib","/old","dir"],["lib","/new","dir"]]"#;
        let reordered = r#"[["z","/z","dir"],["a","/a","dir"]]"#;
        assert_eq!(decode(duplicated), None);
        assert_eq!(decode(reordered), None);
    }

    #[test]
    fn an_ambiguous_record_rehashes_every_current_link() {
        // The last duplicate matches the current target; a decoder that kept it
        // would skip the rehash the earlier, different identity demands.
        let duplicated = r#"[["lib","/old","dir"],["lib","/new","dir"]]"#;
        let current = [link("lib", "/new", LinkKind::Dir)];
        let rehash = RehashUnder::compare(decode(duplicated).as_ref(), &current);
        assert!(rehash.covers("lib/a.ts"));
    }

    #[test]
    fn only_new_retargeted_or_retyped_links_are_rehashed() {
        let recorded = decode(&encode(&[
            link("same", "/t/same", LinkKind::Dir),
            link("moved", "/t/old", LinkKind::Dir),
            link("retyped", "/t/retyped", LinkKind::Dir),
        ]))
        .unwrap();
        let current = [
            link("same", "/t/same", LinkKind::Dir),
            link("moved", "/t/new", LinkKind::Dir),
            link("retyped", "/t/retyped", LinkKind::File),
            link("fresh", "/t/fresh", LinkKind::Dir),
        ];
        let rehash = RehashUnder::compare(Some(&recorded), &current);
        assert!(!rehash.covers("same/a.ts"));
        assert!(rehash.covers("moved/a.ts"));
        assert!(rehash.covers("retyped"));
        assert!(
            !rehash.covers("retyped/a.ts"),
            "a file link covers itself only"
        );
        assert!(rehash.covers("fresh/deep/b.ts"));
        assert!(
            !rehash.covers("freshly.ts"),
            "a prefix match needs a segment boundary"
        );
    }

    #[test]
    fn an_entry_is_listed_as_no_link_only_by_the_type_its_directory_gives() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("a time after the epoch")
            .as_nanos();
        let scratch = Scratch(std::env::temp_dir().join(format!(
            "cg-link-state-listed-{}-{nanos}",
            std::process::id()
        )));
        let dir = &scratch.0;
        fs::create_dir(dir).expect("create a scratch directory");
        fs::write(dir.join("file.ts"), "export {};\n").expect("write a file");
        assert!(listed_as_no_link(&dir.join("file.ts")), "a regular file");
        assert!(
            !listed_as_no_link(&dir.join("absent.ts")),
            "a name the directory does not list"
        );
        assert!(
            !listed_as_no_link(&dir.join("missing").join("file.ts")),
            "a directory that cannot be listed"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("file.ts"), dir.join("link.ts"))
                .expect("create a link");
            assert!(!listed_as_no_link(&dir.join("link.ts")), "a symlink");
        }
    }

    #[test]
    fn an_unknown_record_rehashes_under_every_current_link() {
        let current = [
            link("lib", "/t/lib", LinkKind::Dir),
            link("x.ts", "/t/x.ts", LinkKind::File),
        ];
        let rehash = RehashUnder::compare(None, &current);
        assert!(rehash.covers("lib/a.ts"));
        assert!(rehash.covers("x.ts"));
        assert!(!rehash.covers("src/plain.ts"));
    }
}
