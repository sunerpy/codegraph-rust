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
//! A sync whose stat of a stored path is refused, as one in a directory that
//! lost its search bit is, removes the path's row when a full scan would
//! admit no file there ([`scan_admits_no_file`]). Such a directory refuses a
//! lookup of every entry in it but still lists them with the types the scan
//! goes by, so the sync takes the types from the same listing, reading each
//! directory once ([`ListingCache`]). Only where a directory cannot be
//! listed does it tell a link by the record, which is as old as the last
//! full build.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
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

/// Whether a full scan admits no file at `relative`, a stored path whose
/// stat failed for a reason other than its absence, as a stat in a directory
/// that lost its search bit does. The scan takes each entry's type from its
/// directory's listing: it descends into a directory, admits a regular file,
/// follows a file link whose target it can stat and a directory link it can
/// list, and passes by anything else. A path that runs through anything else
/// on the way, ends at anything but a regular file, or names an entry its
/// directory does not list has no row in a fresh index: it is gone, not
/// unreadable. Each entry is told by its own `lstat`, or, where a directory
/// above refuses that lookup too, by the listing of its directory, which
/// such a directory still gives. Only where the directory cannot be listed,
/// or gives the entry no type without the lookup it refuses, is the entry a
/// link by the record of the links the index was built through; no scan can
/// get past such a directory.
pub(crate) fn scan_admits_no_file(
    project_root: &Path,
    store: &Store,
    relative: &str,
    listings: &mut ListingCache,
) -> Result<bool> {
    let mut path = project_root.to_path_buf();
    let mut logical = String::new();
    let mut components = relative.split('/').peekable();
    while let Some(component) = components.next() {
        path.push(component);
        if !logical.is_empty() {
            logical.push('/');
        }
        logical.push_str(component);
        let last = components.peek().is_none();
        let is_link = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata.file_type().is_symlink(),
            Err(_) => match listings.listed(&path) {
                Listed::Type(kind) if kind.is_symlink() => true,
                Listed::Type(kind) if kind.is_dir() && !last => false,
                Listed::Type(kind) if kind.is_file() && last => false,
                Listed::Type(_) | Listed::Absent => return Ok(true),
                Listed::Unknown => listings.recorded(store)?.contains_key(&logical),
            },
        };
        // The file's own stat was refused already; a directory link is
        // followed only into a directory the scan can list.
        if is_link && (last || fs::read_dir(&path).is_err()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What one sync has read to judge the stored paths whose lookup a directory
/// refuses: the listing of each directory it asked about, read once however
/// many of the directory's entries it asks about, and the record of the
/// links the index was built through, read once. Each sync makes its own and
/// drops it at its end, so the next one reads them again.
#[derive(Debug, Default)]
pub(crate) struct ListingCache {
    /// Each directory's entries by name, with the type its listing gives
    /// (`None` when it gives none without a lookup); `None` for a directory
    /// that cannot be listed whole.
    listings: HashMap<PathBuf, Option<HashMap<OsString, Option<fs::FileType>>>>,
    /// The record of followed links, once read.
    recorded: Option<BTreeMap<String, (PathBuf, LinkKind)>>,
}

/// What the listing of an entry's directory says of the entry.
#[derive(Debug)]
enum Listed {
    /// The directory lists the entry with this type.
    Type(fs::FileType),
    /// The directory lists no entry of that name.
    Absent,
    /// The directory cannot be listed, or gives the entry no type without
    /// the lookup it refuses.
    Unknown,
}

impl ListingCache {
    /// What the listing of the directory holding `path` says of it.
    fn listed(&mut self, path: &Path) -> Listed {
        let (Some(directory), Some(name)) = (path.parent(), path.file_name()) else {
            return Listed::Unknown;
        };
        let listing = self
            .listings
            .entry(directory.to_path_buf())
            .or_insert_with(|| list(directory));
        match listing.as_ref().map(|entries| entries.get(name)) {
            None | Some(Some(None)) => Listed::Unknown,
            Some(None) => Listed::Absent,
            Some(Some(Some(kind))) => Listed::Type(*kind),
        }
    }

    /// The record of the links the index was built through.
    fn recorded(&mut self, store: &Store) -> Result<&BTreeMap<String, (PathBuf, LinkKind)>> {
        Ok(match &mut self.recorded {
            Some(recorded) => recorded,
            slot => slot.insert(recorded_links(store)?),
        })
    }
}

/// Every entry of `directory` by name, with the type the listing gives;
/// `None` when the directory cannot be listed whole.
fn list(directory: &Path) -> Option<HashMap<OsString, Option<fs::FileType>>> {
    fs::read_dir(directory)
        .ok()?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry.file_type().ok())))
        .collect::<std::io::Result<_>>()
        .ok()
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
    fn a_listing_gives_each_entry_its_type_and_is_read_once_a_sync() {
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
        fs::write(dir.join("later.ts"), "export {};\n").expect("write a file");
        fs::create_dir(dir.join("sub")).expect("create a directory");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("file.ts"), dir.join("link.ts"))
            .expect("create a link");
        let mut listings = ListingCache::default();
        let mut listed = |name: &str| listings.listed(&dir.join(name));
        assert!(
            matches!(listed("file.ts"), Listed::Type(kind) if kind.is_file()),
            "a regular file"
        );
        assert!(
            matches!(listed("sub"), Listed::Type(kind) if kind.is_dir()),
            "a directory"
        );
        #[cfg(unix)]
        assert!(
            matches!(listed("link.ts"), Listed::Type(kind) if kind.is_symlink()),
            "a symlink"
        );
        assert!(
            matches!(listed("absent.ts"), Listed::Absent),
            "a name the directory does not list"
        );
        assert!(
            matches!(listed("missing/file.ts"), Listed::Unknown),
            "a directory that cannot be listed"
        );
        // The directory was listed once, so an entry removed since is still
        // listed; the next sync's listings read it again.
        fs::remove_file(dir.join("later.ts")).expect("remove a file");
        assert!(
            matches!(listed("later.ts"), Listed::Type(kind) if kind.is_file()),
            "an entry of the listing this sync read"
        );
        assert!(
            matches!(
                ListingCache::default().listed(&dir.join("later.ts")),
                Listed::Absent
            ),
            "an entry a later listing no longer gives"
        );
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
