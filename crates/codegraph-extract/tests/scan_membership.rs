//! `scan_membership` judges one path exactly as the scan walk does: for every
//! file on disk, it is `Admitted` iff `scan_project` yields that file.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use codegraph_extract::ExtractOptions;
use codegraph_extract::engine::{Membership, ScanScope, scan_membership, scan_project};

fn sandbox(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "cg_scan_membership_{tag}_{}_{nanos}_{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create sandbox");
    dir
}

fn touch(root: &Path, relative: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "export const value = 1;\n").unwrap();
}

/// Every regular file under `root`, root-relative.
fn files_on_disk(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                let relative = entry.path().strip_prefix(root).unwrap().to_path_buf();
                out.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn membership_matches_the_walk_for_every_file_on_disk() {
    let root = sandbox("parity");
    fs::write(root.join(".gitignore"), "gen/\n!gen/keep.ts\nlogs/*.ts\n").unwrap();
    for file in [
        "src/app.ts",
        "src/util.ts",
        "gen/out.ts",
        "gen/keep.ts",
        "logs/run.ts",
        "node_modules/pkg/index.ts",
        "build/out.ts",
        "src/main/java/com/build/Builder.java",
        ".cache/cached.ts",
        ".codegraph/stray.ts",
        ".codegraph-sources/kept.ts",
        "src/.codegraph/nested.ts",
        ".git/hooks/hook.ts",
        "docs/notes.txt",
        "assets/blob.bin",
    ] {
        touch(&root, file);
    }

    for options in [
        ExtractOptions::default(),
        ExtractOptions {
            include: vec!["gen/keep.ts".to_string()],
            ..ExtractOptions::default()
        },
        ExtractOptions {
            exclude: vec!["src/util.ts".to_string(), "logs/".to_string()],
            ..ExtractOptions::default()
        },
    ] {
        let scanned = scan_project(&root, &options).expect("scan");
        for file in files_on_disk(&root) {
            let membership = scan_membership(&root, &options, &file, false);
            assert_ne!(membership, Membership::Unknown, "{file}: no symlinks here");
            assert_eq!(
                membership == Membership::Admitted,
                scanned.contains(&file),
                "{file}: membership {membership:?} vs scan {scanned:?} (include {:?}, exclude {:?})",
                options.include,
                options.exclude
            );
        }
    }
    fs::remove_dir_all(&root).ok();
}

#[test]
fn directories_missing_paths_and_symlinks() {
    let root = sandbox("dirs");
    fs::write(root.join(".gitignore"), "gen/\n").unwrap();
    touch(&root, "src/app.ts");
    touch(&root, "gen/keep.ts");
    touch(&root, "node_modules/pkg/index.ts");
    let default = ExtractOptions::default();
    assert_eq!(
        scan_membership(&root, &default, "src", true),
        Membership::Admitted
    );
    assert_eq!(
        scan_membership(&root, &default, "node_modules", true),
        Membership::Rejected
    );
    assert_eq!(
        scan_membership(&root, &default, "gen", true),
        Membership::Rejected
    );
    let include = ExtractOptions {
        include: vec!["gen/keep.ts".to_string()],
        ..ExtractOptions::default()
    };
    assert_eq!(
        scan_membership(&root, &include, "gen", true),
        Membership::Admitted,
        "an include below an ignored directory makes the walk descend"
    );
    assert_eq!(
        scan_membership(&root, &default, "src/missing.ts", false),
        Membership::Rejected
    );
    assert_eq!(
        scan_membership(&root, &default, "../escape.ts", false),
        Membership::Rejected
    );

    let outside = sandbox("dirs_outside");
    touch(&outside, "o.ts");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&outside, root.join("linked"));
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_dir(&outside, root.join("linked"));
    match made {
        Ok(()) => {
            assert_eq!(
                scan_membership(&root, &default, "linked/o.ts", false),
                Membership::Unknown,
                "a path through a symlink is the full scan's to resolve"
            );
            assert_eq!(
                scan_membership(&root, &default, "linked", true),
                Membership::Unknown
            );
        }
        Err(error) if std::env::var_os("CI").is_some() => {
            panic!("CI must be able to create symlinks: {error}")
        }
        Err(_) => {}
    }
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&outside).ok();
}

/// The repository's own `.git/info/exclude` prunes the scan like a root
/// `.gitignore` (upstream #1728). The root `.gitignore` is read after it, so its
/// `!` lines re-include what the exclude file ignored, as in git.
#[test]
fn the_repositorys_info_exclude_prunes_the_scan() {
    let root = sandbox("info-exclude");
    fs::create_dir_all(root.join(".git/info")).unwrap();
    fs::write(
        root.join(".git/info/exclude"),
        "# local excludes\nscratch/\n*.local.ts\nkept/\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "!kept/\n").unwrap();
    for file in [
        "src/app.ts",
        "src/debug.local.ts",
        "scratch/try.ts",
        "kept/again.ts",
    ] {
        touch(&root, file);
    }

    let options = ExtractOptions::default();
    let scanned = scan_project(&root, &options).expect("scan");
    assert_eq!(scanned, ["kept/again.ts", "src/app.ts"]);
    for file in files_on_disk(&root) {
        let membership = scan_membership(&root, &options, &file, false);
        assert_eq!(
            membership == Membership::Admitted,
            scanned.contains(&file),
            "{file}: membership {membership:?} agrees with the scan"
        );
    }
    fs::remove_dir_all(&root).ok();
}

/// Only the project's own repository counts: a `.git` file (a linked worktree
/// or submodule) points outside the project, and is never followed.
#[test]
fn a_git_file_pointing_elsewhere_contributes_no_excludes() {
    let root = sandbox("info-exclude-gitfile");
    let elsewhere = sandbox("info-exclude-elsewhere");
    fs::create_dir_all(elsewhere.join("info")).unwrap();
    fs::write(elsewhere.join("info/exclude"), "src/\n").unwrap();
    fs::write(
        root.join(".git"),
        format!("gitdir: {}\n", elsewhere.display()),
    )
    .unwrap();
    touch(&root, "src/app.ts");

    let scanned = scan_project(&root, &ExtractOptions::default()).expect("scan");
    assert_eq!(scanned, ["src/app.ts"]);
    fs::remove_dir_all(&root).ok();
    fs::remove_dir_all(&elsewhere).ok();
}

/// `ScanScope::admits_file` is `scan_membership`'s verdict on a file without
/// its question whether the file is extractable source (W7-17b): a `.def`
/// the walk reaches is admitted, one the ignore model, the configuration or
/// the reserved index root keeps out is not, a path through a symbolic link
/// is the full scan's to resolve, and a source file is judged alike.
#[test]
fn a_scan_scope_admits_a_file_of_any_extension_the_walk_reaches() {
    let root = sandbox("scope");
    fs::write(root.join(".gitignore"), "ignored.def\n").unwrap();
    for file in [
        "ops.def",
        "src/app.ts",
        "src/tab.def",
        "ignored.def",
        "excluded.def",
        "node_modules/pkg/x.def",
        ".codegraph/stray.def",
    ] {
        touch(&root, file);
    }
    let options = ExtractOptions {
        exclude: vec!["excluded.def".to_string()],
        ..ExtractOptions::default()
    };
    let scope = ScanScope::new(&root, &options);
    for (file, expected) in [
        ("ops.def", Membership::Admitted),
        ("src/tab.def", Membership::Admitted),
        ("src/app.ts", Membership::Admitted),
        ("ignored.def", Membership::Rejected),
        ("excluded.def", Membership::Rejected),
        ("node_modules/pkg/x.def", Membership::Rejected),
        (".codegraph/stray.def", Membership::Rejected),
        ("missing.def", Membership::Rejected),
        ("src", Membership::Rejected),
        ("../ops.def", Membership::Rejected),
    ] {
        assert_eq!(scope.admits_file(file), expected, "{file}");
    }
    assert_eq!(
        scan_membership(&root, &options, "ops.def", false),
        Membership::Rejected,
        "the scan indexes no .def"
    );
    for file in files_on_disk(&root) {
        if file.ends_with(".ts") {
            assert_eq!(
                scope.admits_file(&file),
                scan_membership(&root, &options, &file, false),
                "{file}: a source file is judged as the scan judges it"
            );
        }
    }

    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(root.join("ops.def"), root.join("linked.def"));
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(root.join("ops.def"), root.join("linked.def"));
    match made {
        Ok(()) => assert_eq!(
            ScanScope::new(&root, &options).admits_file("linked.def"),
            Membership::Unknown,
            "a path through a symlink is the full scan's to resolve"
        ),
        Err(error) if std::env::var_os("CI").is_some() => {
            panic!("CI must be able to create symlinks: {error}")
        }
        Err(_) => {}
    }
    fs::remove_dir_all(&root).ok();
}

/// On Linux and macOS a backslash is an ordinary byte of a file name. A name
/// the walk cannot store as it is (one that holds a backslash) is skipped by
/// the walk, so membership rejects it as git or the watcher spell it, and as
/// it reads once a backslash is taken for a separator.
#[cfg(unix)]
#[test]
fn membership_rejects_every_name_the_walk_skips() {
    struct Removed(PathBuf);
    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let guard = Removed(sandbox("unstorable"));
    let root = &guard.0;
    touch(root, "inside.cs");
    let rooted = format!("{}\\x.cs", root.to_string_lossy().replace('/', "\\"));
    let decoys: [(&str, String, String); 7] = [
        (
            "file",
            "..\\outside\\secret.cs".to_string(),
            "../outside/secret.cs".to_string(),
        ),
        ("file", rooted.clone(), rooted.replace('\\', "/")),
        (
            "file",
            "a\\..\\..\\outside\\secret.cs".to_string(),
            "a/../../outside/secret.cs".to_string(),
        ),
        ("file", ".\\x.cs".to_string(), "./x.cs".to_string()),
        ("file", "a\\\\b.cs".to_string(), "a//b.cs".to_string()),
        ("dir", "d\\/y.cs".to_string(), "d//y.cs".to_string()),
        (
            "dir",
            "..\\..\\outdir/z.cs".to_string(),
            "../../outdir/z.cs".to_string(),
        ),
    ];
    for (_, raw, _) in &decoys {
        touch(root, raw);
    }

    let options = ExtractOptions::default();
    let mut admitted = Vec::new();
    for (kind, raw, translated) in &decoys {
        for form in [raw, translated] {
            let membership = scan_membership(root, &options, form, false);
            if membership != Membership::Rejected {
                admitted.push(format!("{kind} {form:?}: {membership:?}"));
            }
        }
        if *kind == "dir" {
            let dir = raw.split('/').next().unwrap();
            let membership = scan_membership(root, &options, dir, true);
            if membership != Membership::Rejected {
                admitted.push(format!("dir {dir:?} as a directory: {membership:?}"));
            }
        }
    }
    assert!(
        admitted.is_empty(),
        "membership admits names the walk skips: {admitted:#?}"
    );
    assert_eq!(
        scan_project(root, &options).expect("scan"),
        ["inside.cs"],
        "the walk yields only the name it can store"
    );
}

/// Writes `relative`'s `.git` file holding `contents`.
fn git_file(root: &Path, relative: &str, contents: &str) {
    let dir = root.join(relative);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(".git"), contents).unwrap();
}

/// Asserts that the scan keeps exactly `kept` of `kept` and `dropped`, and
/// that `scan_membership` agrees with it on each.
#[track_caller]
fn assert_kept(root: &Path, kept: &[&str], dropped: &[&str]) {
    let options = ExtractOptions::default();
    let scanned = scan_project(root, &options).expect("scan");
    let mut wrong = Vec::new();
    for (files, want) in [(kept, true), (dropped, false)] {
        for file in files {
            let in_scan = scanned.iter().any(|f| f == file);
            let admitted = scan_membership(root, &options, file, false) == Membership::Admitted;
            if (in_scan, admitted) != (want, want) {
                wrong.push(format!(
                    "{file}: scan={in_scan} membership={admitted}, want {want}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}\nscanned: {scanned:#?}");
}

/// Upstream #848 and #945 (`multi-repo-workspace.test.ts`): a linked
/// worktree nested in the project is a second working view of a repository,
/// so the scan skips it whole: its `.git` file names a gitdir under
/// `.git/worktrees/<name>`, or under `.git/modules/<module>/worktrees/<name>`
/// for a submodule's worktree, with either separator and a drive prefix. A
/// submodule's own checkout and an embedded clone are other code and stay.
#[test]
fn a_linked_worktree_nested_in_the_project_is_skipped() {
    let root = sandbox("nested-worktree");
    let gitdir = |tail: &str| format!("gitdir: {}/{tail}\n", root.display());
    touch(&root, "src/a.ts");
    touch(&root, "wt/src/a.ts");
    git_file(&root, "wt", &gitdir(".git/worktrees/wt"));
    touch(&root, ".claude/worktrees/feature/src/a.ts");
    git_file(
        &root,
        ".claude/worktrees/feature",
        &gitdir(".git/worktrees/feature"),
    );
    touch(&root, ".worktrees/common-feature/lib.ts");
    git_file(
        &root,
        ".worktrees/common-feature",
        &gitdir(".git/modules/common/worktrees/common-feature"),
    );
    touch(&root, "win/back/a.ts");
    git_file(
        &root,
        "win/back",
        "gitdir: C:\\work\\repo\\.git\\worktrees\\back\r\n",
    );
    touch(&root, "win/drive/a.ts");
    git_file(
        &root,
        "win/drive",
        "gitdir: C:/work/repo/.git/worktrees/drive\n",
    );
    touch(&root, "other/a.ts");
    git_file(
        &root,
        "other",
        "gitdir: /elsewhere/repo/.git/worktrees/other\n",
    );
    // A submodule's checkout, an embedded clone, and pointers that name no
    // worktree.
    touch(&root, "common/lib.ts");
    git_file(&root, "common", "gitdir: ../.git/modules/common\n");
    touch(&root, "vendored/lib.ts");
    fs::create_dir_all(root.join("vendored/.git")).unwrap();
    touch(&root, "nested-modules/lib.ts");
    git_file(
        &root,
        "nested-modules",
        "gitdir: ../.git/modules/a/modules/b/worktrees/x\n",
    );
    touch(&root, "second-line/lib.ts");
    git_file(
        &root,
        "second-line",
        "# a note\ngitdir: ../.git/worktrees/second-line\n",
    );
    touch(&root, "worktrees-name/lib.ts");
    git_file(&root, "worktrees-name", "gitdir: ../.git/worktrees\n");
    touch(&root, "large/lib.ts");
    git_file(
        &root,
        "large",
        &format!("gitdir: ../.git/worktrees/large\n{}", "#".repeat(4 * 1024)),
    );
    assert_kept(
        &root,
        &[
            "src/a.ts",
            "common/lib.ts",
            "vendored/lib.ts",
            "nested-modules/lib.ts",
            "second-line/lib.ts",
            "worktrees-name/lib.ts",
            "large/lib.ts",
        ],
        &[
            "wt/src/a.ts",
            ".claude/worktrees/feature/src/a.ts",
            ".worktrees/common-feature/lib.ts",
            "win/back/a.ts",
            "win/drive/a.ts",
            "other/a.ts",
        ],
    );
    let _ = fs::remove_dir_all(&root);
}

/// A `.git` that is a link is never read, so the directory holding it is
/// indexed as before, wherever the link leads.
#[cfg(unix)]
#[test]
fn a_git_link_is_not_read_as_a_worktree_pointer() {
    let root = sandbox("git-link");
    let pointer = root.join("pointer.txt");
    fs::write(
        &pointer,
        format!("gitdir: {}/.git/worktrees/wt\n", root.display()),
    )
    .unwrap();
    touch(&root, "wt/src/a.ts");
    std::os::unix::fs::symlink(&pointer, root.join("wt/.git")).unwrap();
    assert_kept(&root, &["wt/src/a.ts"], &[]);
    let _ = fs::remove_dir_all(&root);
}

/// The git side of upstream #848 and #945: `git worktree add` under the
/// project, and a worktree of a submodule, are skipped; the submodule's own
/// checkout and an embedded clone are kept.
#[test]
fn git_worktrees_and_a_submodule_worktree_are_skipped() {
    let git = |dir: &Path, args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.current_dir(dir);
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CEILING_DIRECTORIES",
        ] {
            command.env_remove(var);
        }
        command
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "protocol.file.allow=always",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    };
    let upstream = sandbox("worktree-upstream");
    touch(&upstream, "lib.ts");
    let root = sandbox("worktree-host");
    touch(&root, "src/app.ts");
    fs::write(root.join(".gitignore"), "").unwrap();
    if !git(&upstream, &["init", "-q"])
        || !git(&upstream, &["add", "-A"])
        || !git(&upstream, &["commit", "-qm", "init"])
        || !git(&root, &["init", "-q"])
        || !git(&root, &["add", "-A"])
        || !git(&root, &["commit", "-qm", "init"])
    {
        eprintln!("git unavailable; skipped");
        return;
    }
    let upstream_path = upstream.to_string_lossy().into_owned();
    assert!(git(
        &root,
        &["submodule", "add", "-q", &upstream_path, "common"]
    ));
    assert!(git(&root, &["commit", "-qm", "submodule"]));
    assert!(git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            ".claude/worktrees/feature",
            "-b",
            "feature"
        ]
    ));
    assert!(git(
        &root.join("common"),
        &[
            "worktree",
            "add",
            "-q",
            "../.worktrees/common-feature",
            "-b",
            "feature"
        ]
    ));
    touch(&root, "vendored/lib.ts");
    assert!(git(&root.join("vendored"), &["init", "-q"]));
    assert_kept(
        &root,
        &["src/app.ts", "common/lib.ts", "vendored/lib.ts"],
        &[
            ".claude/worktrees/feature/src/app.ts",
            ".worktrees/common-feature/lib.ts",
        ],
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&upstream);
}
