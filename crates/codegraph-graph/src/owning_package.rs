//! The package that owns a file: the nearest manifest above it that names
//! one (upstream #3090, `src/graph/owning-package.ts`).
//!
//! `package.json` and `composer.json` are not source, so the index holds
//! nothing about them, and "which package owns this file" is answered from
//! disk when it is asked. That also keeps the answer current without a
//! re-index. The nearest manifest that names a package is the whole rule: a
//! workspace member's own manifest sits closer to its files than the root's,
//! so a monorepo needs no configuration, and a `package.json` that names
//! nothing (`{"type":"module"}` in a build folder, a private root) does not
//! stop the walk. `Cargo.toml` and `pyproject.toml` are left out, as upstream
//! leaves them out: reading a name from them needs a TOML parser.
//!
//! A manifest is read only once it is proven to be in the project (hard
//! constraint 5): its path is first checked lexically against the project
//! root ([`join_within_root`]), then its real path must lie under the
//! canonical root ([`containment`]), and it must be a regular file no larger
//! than the read limit. A manifest reached through a link out of the project
//! is therefore not read, and its folder is judged by the manifests above it.
//! A manifest that cannot be read, is not valid JSON once a byte-order mark
//! is dropped, or has no non-blank string `name` names nothing.
//!
//! `codegraph files --format package` and `codegraph_files` with `format:
//! "package"` both render this, so the grouping and its wording live here.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use codegraph_core::collation::locale_compare;
use codegraph_core::containment::{Containment, containment};
use codegraph_core::display::escape_name;
use codegraph_core::project_path::join_within_root;
use codegraph_core::source_file::read_regular_to_string;

/// A manifest that can name the package owning the files below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Manifest {
    PackageJson,
    ComposerJson,
}

impl Manifest {
    /// The manifests read, in the order that settles a folder holding both.
    pub const ALL: [Manifest; 2] = [Manifest::PackageJson, Manifest::ComposerJson];

    /// The manifest's file name.
    pub fn file_name(self) -> &'static str {
        match self {
            Manifest::PackageJson => "package.json",
            Manifest::ComposerJson => "composer.json",
        }
    }
}

/// The package a manifest names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwningPackage {
    /// The manifest's `name`, trimmed.
    pub name: String,
    /// The project-relative folder of the manifest, `/`-separated; `.` is the
    /// project root.
    pub dir: String,
    /// Which manifest named it.
    pub manifest: Manifest,
}

/// The files one package owns, or the files no package owns.
#[derive(Debug)]
pub struct PackageGroup<'f, F> {
    /// `None` for the files no manifest above them names a package for.
    pub owner: Option<OwningPackage>,
    /// The files, by path.
    pub files: Vec<&'f F>,
}

/// The owner of each folder of one listing. Each folder is resolved once and
/// shares its parent's answer, so a listing costs at most one probe per
/// manifest per folder, however many files it holds. Nothing is kept between
/// listings: the next one reads the disk again.
pub struct PackageLookup {
    root: PathBuf,
    canonical_root: PathBuf,
    max_bytes: u64,
    owners: Vec<OwningPackage>,
    owner_of_dir: HashMap<String, Option<usize>>,
}

impl PackageLookup {
    /// A lookup in the project at `root`, whose canonical form is
    /// `canonical_root`, reading no manifest larger than `max_bytes`.
    pub fn new(root: &Path, canonical_root: &Path, max_bytes: u64) -> Self {
        Self {
            root: root.to_path_buf(),
            canonical_root: canonical_root.to_path_buf(),
            max_bytes,
            owners: Vec::new(),
            owner_of_dir: HashMap::new(),
        }
    }

    /// The package that owns the stored path `file_path`.
    pub fn owner_of(&mut self, file_path: &str) -> Option<&OwningPackage> {
        let owner = self.owner_of_dir(dir_of(file_path))?;
        Some(&self.owners[owner])
    }

    /// `files` grouped by owning package: packages by name, then by folder
    /// when two share a name, files by path. The unowned group comes last and
    /// is a group of its own, never folded into a package. `path_of` gives a
    /// file's stored path.
    pub fn group<'f, F>(
        mut self,
        files: &'f [F],
        path_of: impl Fn(&F) -> &str,
    ) -> Vec<PackageGroup<'f, F>> {
        let mut files_of: HashMap<Option<usize>, Vec<&'f F>> = HashMap::new();
        for file in files {
            let owner = self.owner_of_dir(dir_of(path_of(file)));
            files_of.entry(owner).or_default().push(file);
        }
        let mut groups: Vec<PackageGroup<'f, F>> = files_of
            .into_iter()
            .map(|(owner, mut files)| {
                files.sort_by(|a, b| locale_compare(path_of(a), path_of(b)));
                PackageGroup {
                    owner: owner.map(|owner| self.owners[owner].clone()),
                    files,
                }
            })
            .collect();
        groups.sort_by(|a, b| match (&a.owner, &b.owner) {
            (Some(a), Some(b)) => {
                locale_compare(&a.name, &b.name).then_with(|| locale_compare(&a.dir, &b.dir))
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        });
        groups
    }

    /// The owner of the folder `dir`, walking up to the project root. Every
    /// folder on the way is recorded with the answer.
    fn owner_of_dir(&mut self, dir: &str) -> Option<usize> {
        let mut unsettled: Vec<String> = Vec::new();
        let mut current = dir.to_string();
        let owner = loop {
            if let Some(known) = self.owner_of_dir.get(&current) {
                break *known;
            }
            if let Some(found) = self.named_in(&current) {
                self.owners.push(found);
                let owner = self.owners.len() - 1;
                self.owner_of_dir.insert(current, Some(owner));
                break Some(owner);
            }
            let parent = parent_of(&current).map(str::to_string);
            unsettled.push(current);
            match parent {
                Some(parent) => current = parent,
                None => break None,
            }
        };
        for dir in unsettled {
            self.owner_of_dir.insert(dir, owner);
        }
        owner
    }

    /// The package a manifest in the folder `dir` names, `package.json`
    /// first.
    fn named_in(&self, dir: &str) -> Option<OwningPackage> {
        Manifest::ALL.into_iter().find_map(|manifest| {
            let relative = if dir == "." {
                manifest.file_name().to_string()
            } else {
                format!("{dir}/{}", manifest.file_name())
            };
            self.manifest_name(&relative).map(|name| OwningPackage {
                name,
                dir: dir.to_string(),
                manifest,
            })
        })
    }

    /// The name the manifest at the stored path `relative` declares, or
    /// `None` when it is absent, leaves the project, cannot be read within
    /// the limit, or names nothing.
    fn manifest_name(&self, relative: &str) -> Option<String> {
        let path = join_within_root(&self.root, relative).ok()?;
        // Most folders hold no manifest: one lstat answers them before the
        // real path is resolved.
        fs::symlink_metadata(&path).ok()?;
        if containment(&self.root, &self.canonical_root, relative) != Containment::Inside {
            return None;
        }
        let text = read_regular_to_string(&path, self.max_bytes).ok()?;
        declared_name(&text)
    }
}

/// The non-blank `name` the manifest text `text` declares, trimmed. A
/// byte-order mark is dropped first; text that is not JSON, or a `name` that
/// is missing, blank or not a string, names nothing.
pub fn declared_name(text: &str) -> Option<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let manifest: serde_json::Value = serde_json::from_str(text).ok()?;
    let name = manifest.get("name")?.as_str()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The heading of a by-package listing:
/// `Files by Package (3 files, 2 packages)`.
pub fn listing_title<F>(groups: &[PackageGroup<'_, F>]) -> String {
    let files = groups.iter().map(|group| group.files.len()).sum();
    let packages = groups.iter().filter(|group| group.owner.is_some()).count();
    format!(
        "Files by Package ({}, {})",
        count_of(files, "file"),
        count_of(packages, "package")
    )
}

/// The heading of one group: `<name> (n files)` for the project root's
/// package, `<name> in <dir> (n files)` for another, and
/// `no owning package (n files)`. The name and the folder are written through
/// [`escape_name`], as every stored name is.
pub fn group_title<F>(group: &PackageGroup<'_, F>) -> String {
    let size = count_of(group.files.len(), "file");
    match &group.owner {
        None => format!("no owning package ({size})"),
        Some(owner) if owner.dir == "." => format!("{} ({size})", escape_name(&owner.name)),
        Some(owner) => format!(
            "{} in {} ({size})",
            escape_name(&owner.name),
            escape_name(&owner.dir)
        ),
    }
}

fn count_of(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// The folder of the stored path `file_path`; `.` for a file at the root.
fn dir_of(file_path: &str) -> &str {
    file_path.rsplit_once('/').map_or(".", |(dir, _)| dir)
}

/// The folder above `dir`, or `None` above the project root.
fn parent_of(dir: &str) -> Option<&str> {
    (dir != ".").then(|| dir.rsplit_once('/').map_or(".", |(parent, _)| parent))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project folder that is removed when the test ends.
    struct Project {
        dir: tempfile::TempDir,
    }

    impl Project {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.root().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn lookup_limited(&self, max_bytes: u64) -> PackageLookup {
            let canonical = fs::canonicalize(self.root()).unwrap();
            PackageLookup::new(self.root(), &canonical, max_bytes)
        }

        fn lookup(&self) -> PackageLookup {
            self.lookup_limited(1_048_576)
        }

        fn owner_name(&self, file_path: &str) -> Option<String> {
            self.lookup()
                .owner_of(file_path)
                .map(|owner| owner.name.clone())
        }
    }

    #[test]
    fn takes_the_nearest_manifest_however_deep_the_file_is() {
        let project = Project::new();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        project.write("apps/api/package.json", r#"{"name":"@acme/api"}"#);

        assert_eq!(
            project.owner_name("apps/api/src/deep/er/a.ts").as_deref(),
            Some("@acme/api")
        );
        assert_eq!(
            project.owner_name("apps/api/b.ts").as_deref(),
            Some("@acme/api")
        );
        assert_eq!(
            project.owner_name("apps/web/c.ts").as_deref(),
            Some("workspace-root")
        );
        assert_eq!(
            project.owner_name("d.ts").as_deref(),
            Some("workspace-root")
        );
    }

    #[test]
    fn walks_past_a_manifest_that_names_nothing() {
        let project = Project::new();
        project.write("apps/api/package.json", r#"{"name":"@acme/api"}"#);
        project.write("apps/api/dist/esm/package.json", r#"{"type":"module"}"#);

        assert_eq!(
            project.owner_name("apps/api/dist/esm/index.js").as_deref(),
            Some("@acme/api")
        );
    }

    #[test]
    fn says_so_when_nothing_above_a_file_names_a_package() {
        let project = Project::new();
        project.write("package.json", r#"{"private":true}"#);

        assert_eq!(project.owner_name("scripts/a.ts"), None);
        assert_eq!(project.owner_name("b.ts"), None);
    }

    #[test]
    fn settles_a_folder_holding_both_manifests_in_favour_of_package_json() {
        let project = Project::new();
        project.write("lib/composer.json", r#"{"name":"acme/lib"}"#);
        project.write("lib/package.json", r#"{"name":"@acme/lib"}"#);

        assert_eq!(
            project.lookup().owner_of("lib/a.ts"),
            Some(&OwningPackage {
                name: "@acme/lib".to_string(),
                dir: "lib".to_string(),
                manifest: Manifest::PackageJson,
            })
        );
    }

    #[test]
    fn uses_composer_json_when_package_json_beside_it_names_nothing() {
        let project = Project::new();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        project.write("lib/package.json", r#"{"private":true}"#);
        project.write("lib/composer.json", r#"{"name":"acme/lib"}"#);

        assert_eq!(
            project.lookup().owner_of("lib/a.php"),
            Some(&OwningPackage {
                name: "acme/lib".to_string(),
                dir: "lib".to_string(),
                manifest: Manifest::ComposerJson,
            })
        );
    }

    #[test]
    fn reads_a_bad_manifest_as_naming_nothing() {
        for (label, bytes) in [
            ("malformed JSON", &br#"{ "name": "#[..]),
            ("an empty file", b""),
            ("a blank name", br#"{ "name": "   " }"#),
            (
                "a name that is not a string",
                br#"{ "name": { "first": "x" } }"#,
            ),
            ("a top-level array", br#"["name"]"#),
            ("a top-level null", b"null"),
            ("bytes that are not UTF-8", b"{\"name\":\"\xff\"}"),
        ] {
            let project = Project::new();
            project.write("package.json", r#"{"name":"workspace-root"}"#);
            fs::create_dir_all(project.root().join("lib")).unwrap();
            fs::write(project.root().join("lib/package.json"), bytes).unwrap();
            assert_eq!(
                project.owner_name("lib/a.ts").as_deref(),
                Some("workspace-root"),
                "{label}"
            );
        }
    }

    #[test]
    fn reads_a_manifest_saved_with_a_byte_order_mark_and_trims_the_name() {
        let project = Project::new();
        project.write("lib/composer.json", "\u{feff}{ \"name\": \"acme/lib\" }");
        project.write("app/package.json", r#"{"name":"  @acme/app "}"#);

        assert_eq!(project.owner_name("lib/a.php").as_deref(), Some("acme/lib"));
        assert_eq!(project.owner_name("app/a.ts").as_deref(), Some("@acme/app"));
    }

    #[test]
    fn skips_a_manifest_over_the_read_limit() {
        let project = Project::new();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        let huge = format!(r#"{{"name":"huge","pad":"{}"}}"#, "x".repeat(64));
        project.write("lib/package.json", &huge);

        let limit = huge.len() as u64 - 1;
        assert_eq!(
            project
                .lookup_limited(limit)
                .owner_of("lib/a.ts")
                .map(|owner| owner.name.as_str()),
            Some("workspace-root")
        );
        assert_eq!(
            project
                .lookup_limited(limit + 1)
                .owner_of("lib/a.ts")
                .map(|owner| owner.name.as_str()),
            Some("huge")
        );
    }

    #[test]
    fn a_folder_named_like_a_manifest_names_nothing() {
        let project = Project::new();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        fs::create_dir_all(project.root().join("lib/package.json")).unwrap();

        assert_eq!(
            project.owner_name("lib/a.ts").as_deref(),
            Some("workspace-root")
        );
    }

    /// A manifest linked out of the project, and one in a folder linked out
    /// of it, are not read; a link that stays inside is followed.
    #[cfg(unix)]
    #[test]
    fn does_not_read_a_manifest_reached_through_a_link_out_of_the_project() {
        let project = Project::new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            outside.path().join("package.json"),
            r#"{"name":"from-outside"}"#,
        )
        .unwrap();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        project.write("inside/real/package.json", r#"{"name":"@acme/inside"}"#);
        fs::create_dir_all(project.root().join("file")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("package.json"),
            project.root().join("file/package.json"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), project.root().join("folder")).unwrap();
        fs::create_dir_all(project.root().join("within")).unwrap();
        std::os::unix::fs::symlink(
            project.root().join("inside/real/package.json"),
            project.root().join("within/package.json"),
        )
        .unwrap();

        assert_eq!(
            project.owner_name("file/a.ts").as_deref(),
            Some("workspace-root")
        );
        assert_eq!(
            project.owner_name("folder/a.ts").as_deref(),
            Some("workspace-root")
        );
        assert_eq!(
            project.owner_name("within/a.ts").as_deref(),
            Some("@acme/inside")
        );
    }

    /// The same through a directory junction, which Windows follows without
    /// a symbolic-link privilege.
    #[cfg(windows)]
    #[test]
    fn does_not_read_a_manifest_behind_a_junction_out_of_the_project() {
        let project = Project::new();
        let outside = tempfile::tempdir().unwrap();
        fs::write(
            outside.path().join("package.json"),
            r#"{"name":"from-outside"}"#,
        )
        .unwrap();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        let linked = project.root().join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&linked)
            .arg(outside.path())
            .output()
            .expect("run mklink");
        assert!(status.status.success(), "mklink /J: {status:?}");

        let owner = project.owner_name("linked/a.ts");
        // The junction goes first: removing the project through it would
        // empty the outside folder.
        fs::remove_dir(&linked).unwrap();
        assert_eq!(owner.as_deref(), Some("workspace-root"));
    }

    #[test]
    fn shares_one_answer_across_a_package_and_reads_the_disk_again_next_time() {
        let project = Project::new();
        project.write("lib/package.json", r#"{"name":"@acme/lib"}"#);

        let mut lookup = project.lookup();
        let first = lookup.owner_of("lib/a.ts").cloned();
        project.write("lib/package.json", r#"{"name":"@acme/renamed"}"#);
        assert_eq!(lookup.owner_of("lib/src/b.ts").cloned(), first);
        assert_eq!(
            project.owner_name("lib/a.ts").as_deref(),
            Some("@acme/renamed")
        );
    }

    #[test]
    fn orders_packages_by_name_then_folder_with_the_unowned_group_last() {
        let project = Project::new();
        project.write("z/package.json", r#"{"name":"alpha"}"#);
        project.write("a/package.json", r#"{"name":"alpha"}"#);
        project.write("m/package.json", r#"{"name":"beta"}"#);
        project.write("n/package.json", r#"{"name":"@scope/gamma"}"#);
        let files = [
            "orphan.ts",
            "m/b.ts",
            "z/b.ts",
            "z/a.ts",
            "a/a.ts",
            "n/c.ts",
        ];

        let groups = project.lookup().group(&files, |file| file);
        let owners: Vec<Option<String>> = groups
            .iter()
            .map(|group| {
                group
                    .owner
                    .as_ref()
                    .map(|owner| format!("{}@{}", owner.name, owner.dir))
            })
            .collect();
        assert_eq!(
            owners,
            [
                Some("@scope/gamma@n".to_string()),
                Some("alpha@a".to_string()),
                Some("alpha@z".to_string()),
                Some("beta@m".to_string()),
                None,
            ]
        );
        assert_eq!(groups[2].files, [&"z/a.ts", &"z/b.ts"]);
        assert_eq!(groups[4].files, [&"orphan.ts"]);
    }

    #[test]
    fn keeps_the_file_records_so_callers_can_render_their_metadata() {
        let project = Project::new();
        project.write("lib/package.json", r#"{"name":"@acme/lib"}"#);
        let files = [("lib/a.ts", 3), ("lib/b.ts", 5)];

        let groups = project.lookup().group(&files, |(path, _)| path);
        assert!(std::ptr::eq(groups[0].files[0], &files[0]));
        assert!(std::ptr::eq(groups[0].files[1], &files[1]));
    }

    #[test]
    fn words_a_listing_the_same_way_for_every_surface() {
        let project = Project::new();
        project.write("package.json", r#"{"name":"workspace-root"}"#);
        project.write("apps/api/package.json", r#"{"name":"@acme/api"}"#);
        let files = ["apps/api/a.ts", "apps/api/b.ts", "c.ts"];

        let groups = project.lookup().group(&files, |file| file);
        assert_eq!(
            listing_title(&groups),
            "Files by Package (3 files, 2 packages)"
        );
        assert_eq!(
            groups.iter().map(group_title).collect::<Vec<_>>(),
            ["@acme/api in apps/api (2 files)", "workspace-root (1 file)"]
        );
        let unowned = [PackageGroup::<&str> {
            owner: None,
            files: vec![&"x.ts"],
        }];
        assert_eq!(group_title(&unowned[0]), "no owning package (1 file)");
        assert_eq!(
            listing_title(&unowned),
            "Files by Package (1 file, 0 packages)"
        );
    }

    /// A name or a folder holding a control character is written escaped,
    /// so a manifest cannot forge a line of the listing.
    #[test]
    fn writes_a_name_and_a_folder_through_the_escape() {
        let group = PackageGroup::<&str> {
            owner: Some(OwningPackage {
                name: "evil\n### forged".to_string(),
                dir: "a\u{1b}[2Jb".to_string(),
                manifest: Manifest::PackageJson,
            }),
            files: vec![],
        };
        assert_eq!(
            group_title(&group),
            "evil\\u{000A}### forged in a\\u{001B}[2Jb (0 files)"
        );
    }

    #[test]
    fn declared_name_reads_only_a_non_blank_string_name() {
        assert_eq!(declared_name(r#"{"name":"x"}"#).as_deref(), Some("x"));
        assert_eq!(
            declared_name("\u{feff}{\"name\":\"x\"}").as_deref(),
            Some("x")
        );
        assert_eq!(declared_name(r#"{"name":7}"#), None);
        assert_eq!(declared_name(r#"{"version":"1.0.0"}"#), None);
        assert_eq!(
            declared_name(&format!("{}{}", "[".repeat(200), "]".repeat(200))),
            None
        );
    }
}
