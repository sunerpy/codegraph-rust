//! The project scan follows symlinked files and directories (upstream #935).
//!
//! Precedence is deterministic: a canonical directory is scanned once, under
//! the logical path that reaches it through the fewest symlinks, ties going to
//! the lexicographically smallest path. Links to the project root or one of its
//! ancestors, into `.git` or a reserved index root, broken links, and
//! unreadable targets are not followed.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use codegraph_extract::ExtractOptions;
use codegraph_extract::engine::{LinkKind, NamePrune, ScanProjectResult, scan_project_with_stats};

fn sandbox(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "cg_scan_links_{tag}_{}_{nanos}_{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create sandbox");
    dir
}

fn touch(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).expect("create parent dirs");
    fs::write(&path, contents).expect("write file");
}

/// Create a symlink. Without the privilege (Windows) a local run skips the
/// test, but CI must exercise it, so there a refusal fails loudly.
fn link(target: &Path, link: &Path, dir: bool) -> bool {
    fs::create_dir_all(link.parent().unwrap()).expect("create link parent");
    #[cfg(unix)]
    let made = {
        let _ = dir;
        std::os::unix::fs::symlink(target, link)
    };
    #[cfg(windows)]
    let made = if dir {
        std::os::windows::fs::symlink_dir(target, link)
    } else {
        std::os::windows::fs::symlink_file(target, link)
    };
    match made {
        Ok(()) => true,
        Err(error) if std::env::var_os("CI").is_some() => {
            panic!("CI must be able to create symlinks: {error}")
        }
        Err(_) => false,
    }
}

fn link_dir(target: &Path, at: &Path) -> bool {
    link(target, at, true)
}

fn link_file(target: &Path, at: &Path) -> bool {
    link(target, at, false)
}

fn scan(project: &Path) -> ScanProjectResult {
    scan_project_with_stats(project, &ExtractOptions::default()).expect("scan")
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn link_summary(result: &ScanProjectResult) -> Vec<(String, LinkKind)> {
    result
        .links
        .iter()
        .map(|link| (link.relative.clone(), link.kind))
        .collect()
}

#[test]
fn file_links_and_out_of_root_directory_links_index_at_their_logical_paths() {
    let root = sandbox("basic");
    let project = root.join("proj");
    let outside = root.join("outside");
    touch(&project, "src/real/a.ts", "export const a = 1;");
    touch(&outside, "lib/out.ts", "export const out = 2;");
    touch(&outside, "lib/deep/inner.ts", "export const inner = 3;");
    if !link_file(
        &project.join("src/real/a.ts"),
        &project.join("src/afile.ts"),
    ) || !link_dir(&outside.join("lib"), &project.join("src/extlink"))
    {
        return;
    }

    let result = scan(&project);
    assert_eq!(
        result.files,
        strings(&[
            "src/afile.ts",
            "src/extlink/deep/inner.ts",
            "src/extlink/out.ts",
            "src/real/a.ts",
        ])
    );
    assert_eq!(
        link_summary(&result),
        vec![
            ("src/afile.ts".to_string(), LinkKind::File),
            ("src/extlink".to_string(), LinkKind::Dir),
        ]
    );
    let extlink = result
        .links
        .iter()
        .find(|link| link.relative == "src/extlink")
        .unwrap();
    assert_eq!(
        extlink.canonical,
        outside.join("lib").canonicalize().unwrap()
    );
    assert_eq!(
        result.linked_dirs,
        strings(&["src/extlink", "src/extlink/deep"])
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_real_tree_wins_and_the_smallest_logical_path_breaks_ties() {
    let root = sandbox("precedence");
    let project = root.join("proj");
    let outside = root.join("outside");
    touch(&project, "src/real/a.ts", "export const a = 1;");
    touch(&outside, "x.ts", "export const x = 1;");
    // `src/alias` sorts before `src/real` but cannot displace the real tree;
    // `a/ext` and `b/ext` reach one target and `a/ext` sorts first.
    if !link_dir(&project.join("src/real"), &project.join("src/alias"))
        || !link_dir(&outside, &project.join("b/ext"))
        || !link_dir(&outside, &project.join("a/ext"))
    {
        return;
    }

    let result = scan(&project);
    assert_eq!(result.files, strings(&["a/ext/x.ts", "src/real/a.ts"]));
    assert_eq!(
        link_summary(&result),
        vec![("a/ext".to_string(), LinkKind::Dir)]
    );
    fs::remove_dir_all(&root).ok();
}

/// The round-1 review counterexample: `a -> A`, `z -> B`, `A/x -> B/sub`, and
/// a real `B/sub`. `B/sub` is one hop away through `z` but two through
/// `a/x`, so it is scanned as `z/sub`, and only once.
#[test]
fn fewer_symlink_hops_win_over_an_earlier_logical_path() {
    let root = sandbox("hops");
    let project = root.join("proj");
    let a = root.join("A");
    let b = root.join("B");
    fs::create_dir_all(&project).unwrap();
    touch(&a, "a.ts", "export const a = 1;");
    touch(&b, "sub/s.ts", "export const s = 1;");
    if !link_dir(&a, &project.join("a"))
        || !link_dir(&b, &project.join("z"))
        || !link_dir(&b.join("sub"), &a.join("x"))
    {
        return;
    }

    let result = scan(&project);
    assert_eq!(result.files, strings(&["a/a.ts", "z/sub/s.ts"]));
    assert_eq!(
        link_summary(&result),
        vec![
            ("a".to_string(), LinkKind::Dir),
            ("z".to_string(), LinkKind::Dir),
        ]
    );
    assert_eq!(result.linked_dirs, strings(&["a", "z", "z/sub"]));
    fs::remove_dir_all(&root).ok();
}

#[test]
fn roots_ancestors_git_index_roots_and_broken_links_are_not_followed() {
    let root = sandbox("skipped");
    let project = root.join("proj");
    touch(&project, "src/app.ts", "export const app = 1;");
    touch(&project, ".codegraph/stray.ts", "export const stray = 1;");
    touch(&project, ".git/hooks/hook.ts", "export const hook = 1;");
    touch(&root, "sibling.ts", "export const sibling = 1;");
    if !link_dir(&project, &project.join("src/loop"))
        || !link_dir(&root, &project.join("up"))
        || !link_dir(&project.join(".codegraph"), &project.join("cg"))
        || !link_dir(&project.join(".git"), &project.join("gitdir"))
        || !link_dir(&project.join(".git/hooks"), &project.join("hooks"))
        || !link_file(
            &project.join(".git/hooks/hook.ts"),
            &project.join("hook.ts"),
        )
        || !link_dir(&root.join("missing"), &project.join("broken"))
    {
        return;
    }

    let result = scan(&project);
    assert_eq!(result.files, strings(&["src/app.ts"]));
    assert!(result.links.is_empty(), "{:?}", result.links);
    fs::remove_dir_all(&root).ok();
}

#[test]
fn ignore_rules_judge_a_link_at_its_logical_path_and_nested_links_follow() {
    let root = sandbox("rules");
    let project = root.join("proj");
    let outside = root.join("outside");
    let inner = root.join("inner");
    touch(&project, ".gitignore", "hidden/\n");
    touch(&outside, "o.ts", "export const o = 1;");
    touch(&inner, "i.ts", "export const i = 1;");
    if !link_dir(&outside, &project.join("node_modules"))
        || !link_dir(&outside, &project.join("hidden"))
        || !link_dir(&outside, &project.join("linked"))
        || !link_dir(&inner, &outside.join("deeper"))
    {
        return;
    }

    let result = scan(&project);
    assert_eq!(
        result.files,
        strings(&["linked/deeper/i.ts", "linked/o.ts"]),
        "an ignored link name or path is pruned; a link inside a followed target is followed"
    );
    assert_eq!(
        link_summary(&result),
        vec![
            ("linked".to_string(), LinkKind::Dir),
            ("linked/deeper".to_string(), LinkKind::Dir),
        ]
    );
    fs::remove_dir_all(&root).ok();
}

#[test]
fn the_outcome_does_not_depend_on_link_creation_order() {
    let mut outcomes = Vec::new();
    for order in [[0, 1, 2], [2, 1, 0]] {
        let root = sandbox("order");
        let project = root.join("proj");
        let shared = root.join("shared");
        touch(&shared, "s.ts", "export const s = 1;");
        touch(&project, "m.ts", "export const m = 1;");
        let names = ["c/l", "a/l", "b/l"];
        for index in order {
            if !link_dir(&shared, &project.join(names[index])) {
                return;
            }
        }
        let result = scan(&project);
        let summary = link_summary(&result);
        outcomes.push((result.files, summary));
        fs::remove_dir_all(&root).ok();
    }
    assert_eq!(outcomes[0], outcomes[1]);
    assert_eq!(outcomes[0].0, strings(&["a/l/s.ts", "m.ts"]));
}

#[test]
fn file_aliases_map_an_indexed_target_to_its_link_paths() {
    let root = sandbox("aliases");
    let project = root.join("proj");
    let outside = root.join("outside");
    touch(&project, "src/real/a.ts", "export const a = 1;");
    touch(&outside, "lib/b.ts", "export const b = 1;");
    touch(&root, "lonely/c.ts", "export const c = 1;");
    if !link_file(
        &project.join("src/real/a.ts"),
        &project.join("src/afile.ts"),
    ) || !link_file(&project.join("src/real/a.ts"), &project.join("other/a2.ts"))
        || !link_dir(&outside.join("lib"), &project.join("ext"))
        || !link_file(&outside.join("lib/b.ts"), &project.join("bfile.ts"))
        || !link_file(&root.join("lonely/c.ts"), &project.join("cfile.ts"))
    {
        return;
    }

    let result = scan(&project);
    let aliases: Vec<(String, Vec<String>)> = result
        .file_aliases
        .iter()
        .map(|(target, links)| (target.clone(), links.clone()))
        .collect();
    assert_eq!(
        aliases,
        vec![
            ("ext/b.ts".to_string(), strings(&["bfile.ts"])),
            (
                "src/real/a.ts".to_string(),
                strings(&["other/a2.ts", "src/afile.ts"])
            ),
        ],
        "a target outside every scanned directory has no alias entry"
    );
    assert!(result.files.contains(&"cfile.ts".to_string()));
    fs::remove_dir_all(&root).ok();
}

#[cfg(unix)]
#[test]
fn an_unreadable_link_target_is_skipped_without_failing_the_scan() {
    use std::os::unix::fs::PermissionsExt;

    let root = sandbox("unreadable");
    let project = root.join("proj");
    let locked = root.join("locked");
    touch(&project, "src/app.ts", "export const app = 1;");
    touch(&locked, "secret.ts", "export const secret = 1;");
    assert!(link_dir(&locked, &project.join("locked")));
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        // Running as root: permissions do not apply, nothing to prove.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&root).ok();
        return;
    }

    let result = scan(&project);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(result.files, strings(&["src/app.ts"]));
    assert!(result.links.is_empty());
    fs::remove_dir_all(&root).ok();
}

/// Links whose names and targets the scan reports, for a failure message.
#[cfg(unix)]
fn followed(result: &ScanProjectResult) -> Vec<String> {
    result
        .links
        .iter()
        .map(|link| format!("{} -> {}", link.relative, link.canonical.display()))
        .collect()
}

/// A link into a pseudo filesystem names kernel state, not source: a file
/// link to `/proc/self/environ` or `/proc/self/pagemap` and a directory link
/// to `/proc/self/net` are never followed, so nothing they lead to is
/// scanned, and the scan still succeeds.
#[cfg(target_os = "linux")]
#[test]
fn scan_skips_links_into_pseudo_filesystems() {
    let root = sandbox("pseudo_proc");
    let project = root.join("proj");
    touch(&project, "src/app.rb", "def app; end\n");
    assert!(link_file(
        Path::new("/proc/self/environ"),
        &project.join("env_link.rb")
    ));
    assert!(link_file(
        Path::new("/proc/self/pagemap"),
        &project.join("big.ts")
    ));
    assert!(link_dir(Path::new("/proc/self/net"), &project.join("net")));
    let thp = Path::new("/sys/kernel/mm/transparent_hugepage/enabled");
    if thp.is_file() {
        assert!(link_file(thp, &project.join("thp.rb")));
    }

    let result = scan_project_with_stats(&project, &ExtractOptions::default());
    fs::remove_dir_all(&root).ok();
    let result = result.expect("the scan succeeds");
    assert_eq!(
        result.files,
        strings(&["src/app.rb"]),
        "nothing behind a link into a pseudo filesystem is scanned; links followed: {:?}",
        followed(&result)
    );
    assert!(
        result.links.is_empty() && result.linked_dirs.is_empty(),
        "links followed into a pseudo filesystem: {:?}, linked dirs {:?}",
        followed(&result),
        result.linked_dirs
    );
    assert!(
        result.unstorable.is_empty(),
        "a refused link is not an unstorable name: {:?}",
        result.unstorable
    );
}

/// A directory link to `/sys/kernel` is not followed either.
#[cfg(target_os = "linux")]
#[test]
fn scan_skips_a_directory_link_into_sysfs() {
    let root = sandbox("pseudo_sys");
    let project = root.join("proj");
    touch(&project, "src/app.rb", "def app; end\n");
    assert!(link_dir(Path::new("/sys/kernel"), &project.join("sysk")));

    let result = scan_project_with_stats(&project, &ExtractOptions::default());
    fs::remove_dir_all(&root).ok();
    let result = match result {
        Ok(result) => result,
        Err(error) => panic!("the scan failed: {error:#}"),
    };
    assert_eq!(result.files, strings(&["src/app.rb"]));
    assert!(
        result.links.is_empty() && result.linked_dirs.is_empty(),
        "links followed into a pseudo filesystem: {:?}",
        followed(&result)
    );
}

/// A link to a device is skipped as it always was: it is neither a file nor
/// a directory.
#[cfg(unix)]
#[test]
fn a_link_to_a_device_is_not_scanned() {
    let root = sandbox("device");
    let project = root.join("proj");
    touch(&project, "src/app.ts", "export const app = 1;");
    assert!(link_file(Path::new("/dev/null"), &project.join("null.ts")));

    let result = scan(&project);
    fs::remove_dir_all(&root).ok();
    assert_eq!(result.files, strings(&["src/app.ts"]));
    assert!(result.links.is_empty(), "{:?}", followed(&result));
}

/// A link whose own name the index cannot store is skipped before it is
/// followed, like any such name; a file link to a target whose name the index
/// cannot store still indexes under its own name, but aliases no path.
#[cfg(unix)]
#[test]
fn links_and_link_targets_with_unstorable_names() {
    let root = sandbox("unstorable");
    let project = root.join("proj");
    let outside = root.join("outside");
    touch(&project, "src/app.ts", "export const app = 1;");
    touch(&project, "odd\\name.ts", "export const odd = 1;");
    touch(&outside, "lib/far.ts", "export const far = 1;");
    assert!(link_file(
        &project.join("odd\\name.ts"),
        &project.join("alias.ts")
    ));
    assert!(link_file(
        &project.join("src/app.ts"),
        &project.join("bad\\link.ts")
    ));
    assert!(link_dir(&outside.join("lib"), &project.join("bad\\dir")));

    let result = scan(&project);
    fs::remove_dir_all(&root).ok();
    assert_eq!(result.files, strings(&["alias.ts", "src/app.ts"]));
    assert_eq!(followed(&result).len(), 1, "{:?}", followed(&result));
    assert_eq!(result.links[0].relative, "alias.ts");
    assert!(result.linked_dirs.is_empty(), "{:?}", result.linked_dirs);
    assert!(
        result.file_aliases.is_empty(),
        "no alias names a path the index cannot store: {:?}",
        result.file_aliases
    );
    assert_eq!(
        result.unstorable,
        ["bad\\dir", "bad\\link.ts", "odd\\name.ts"]
            .map(PathBuf::from)
            .to_vec()
    );
}

/// A project that itself lives in a pseudo filesystem's tree (`/dev/shm` is a
/// tmpfs under `/dev`) is scanned as before: only links leading into the
/// pseudo filesystems from elsewhere are refused.
#[cfg(target_os = "linux")]
#[test]
fn a_project_under_dev_shm_is_still_scanned() {
    let shm = Path::new("/dev/shm");
    let Ok(probe) = tempfile_in(shm) else {
        // No writable /dev/shm on this host: nothing to prove.
        return;
    };
    let project = probe.join("proj");
    touch(&project, "src/app.ts", "export const app = 1;");
    touch(&project, "src/deep/more.ts", "export const more = 1;");
    assert!(link_dir(&project.join("src/deep"), &project.join("deep")));
    assert!(link_file(
        Path::new("/proc/self/environ"),
        &project.join("env.rb")
    ));

    let result = scan(&project);
    fs::remove_dir_all(&probe).ok();
    assert_eq!(result.files, strings(&["src/app.ts", "src/deep/more.ts"]));
}

#[cfg(target_os = "linux")]
fn tempfile_in(parent: &Path) -> std::io::Result<PathBuf> {
    let dir = parent.join(format!(
        "cg_scan_links_shm_{}_{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir)?;
    Ok(dir)
}

/// The watcher rechecks each link it knows with `resolve_link`. For every
/// link that its own resolution alone decides, it answers exactly what the
/// scan follows: the kind and the canonical target of a followed link, and
/// `None` for a broken link, a link to the project root or an ancestor, and
/// (on Unix) a link through a directory without its search bit or to one
/// that cannot be listed.
#[test]
fn resolve_link_answers_what_the_scan_follows() {
    let base = sandbox("resolve");
    let project = base.join("proj");
    touch(&project, "a.ts", "export const a = 1;\n");
    touch(&base, "out/lib/x.ts", "export const x = 1;\n");
    touch(&base, "out/y.ts", "export const y = 1;\n");
    let mut names = Vec::new();
    for (name, target, dir) in [
        ("dir", base.join("out/lib"), true),
        ("file.ts", base.join("out/y.ts"), false),
        ("dangling", base.join("out/none"), true),
        ("dangling.ts", base.join("out/none.ts"), false),
        ("up", base.clone(), true),
        ("root", project.clone(), true),
    ] {
        if !link(&target, &project.join(name), dir) {
            return;
        }
        names.push(name);
    }
    #[cfg(unix)]
    let locked = {
        use std::os::unix::fs::PermissionsExt as _;
        touch(&base, "locked/lib/z.ts", "export const z = 1;\n");
        touch(&base, "shut/w.ts", "export const w = 1;\n");
        assert!(link_dir(&base.join("locked/lib"), &project.join("locked")));
        assert!(link_dir(&base.join("shut"), &project.join("shut")));
        names.extend(["locked", "shut"]);
        fs::set_permissions(base.join("locked"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(base.join("shut"), fs::Permissions::from_mode(0o000)).unwrap();
        [base.join("locked"), base.join("shut")]
    };

    let result = scan(&project);
    let canonical_root = fs::canonicalize(&project).unwrap();
    let answers = names
        .iter()
        .map(|name| {
            let followed = result
                .links
                .iter()
                .find(|link| link.relative == *name)
                .map(|link| (link.kind, link.canonical.clone()));
            let resolved = codegraph_extract::resolve_link(&canonical_root, &project.join(name));
            (*name, resolved, followed)
        })
        .collect::<Vec<_>>();
    #[cfg(unix)]
    for dir in locked {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _ = fs::remove_dir_all(&base);
    for (name, resolved, followed) in &answers {
        assert_eq!(resolved, followed, "{name}: resolve_link and the scan");
    }
    let followed = answers
        .iter()
        .filter(|(_, _, followed)| followed.is_some())
        .map(|(name, _, _)| *name)
        .collect::<Vec<_>>();
    // No mode keeps root out, so as root the scan follows those two as well.
    #[cfg(unix)]
    let root = {
        use std::os::unix::fs::MetadataExt as _;
        let probe = sandbox("resolve-owner");
        let uid = fs::metadata(&probe).unwrap().uid();
        let _ = fs::remove_dir_all(&probe);
        uid == 0
    };
    #[cfg(not(unix))]
    let root = false;
    let expected: &[&str] = if root {
        &["dir", "file.ts", "locked", "shut"]
    } else {
        &["dir", "file.ts"]
    };
    assert_eq!(followed, expected, "the links the scan follows");
}

/// The scan lists every link it meets and does not follow, below a followed
/// link as well, with the kind it read: none for a broken link, or for a
/// directory link it went on to follow and could not (`up`, to an ancestor
/// of the project). It never meets a link it prunes by its name alone:
/// `NamePrune` answers exactly which of the tree's links the scan never meets.
/// A JVM package `build` that leads to a directory is kept and followed; one
/// that leads to a file or nowhere, which the scan prunes for what it leads
/// to, is met, in the project and below a followed link.
#[test]
fn the_scan_lists_the_links_it_meets_without_following_them() {
    let base = sandbox("unfollowed");
    let project = base.join("proj");
    touch(&project, "a.ts", "export const a = 1;\n");
    touch(&project, ".gitignore", "skipped/\n");
    fs::create_dir_all(project.join("src/main/java/com")).unwrap();
    fs::create_dir_all(project.join("src/main/java/org")).unwrap();
    fs::create_dir_all(project.join("src/main/java/net")).unwrap();
    touch(&base, "out/lib/x.ts", "export const x = 1;\n");
    touch(&base, "out/notes.txt", "notes\n");
    touch(&base, "out/deps/pkg/index.ts", "export {};\n");
    touch(&base, "out/jvm/A.java", "class A {}\n");
    for (at, target, dir) in [
        (project.join("lib"), base.join("out/lib"), true),
        (project.join("zagain"), base.join("out/lib"), true),
        (project.join("dangling"), base.join("out/none"), true),
        (project.join("up"), base.clone(), true),
        (project.join("skipped"), base.join("out/deps"), true),
        (project.join("notes.txt"), base.join("out/notes.txt"), false),
        (project.join("node_modules"), base.join("out/deps"), true),
        (project.join("build"), base.join("out/deps"), true),
        (base.join("out/lib/gone"), base.join("out/none"), true),
        (
            base.join("out/lib/node_modules"),
            base.join("out/deps"),
            true,
        ),
        (
            project.join("src/main/java/com/build"),
            base.join("out/jvm"),
            true,
        ),
        (
            project.join("src/main/java/org/build"),
            base.join("out/notes.txt"),
            false,
        ),
        (
            project.join("src/main/java/net/build"),
            base.join("out/none"),
            true,
        ),
        (
            base.join("out/lib/src/main/java/com/build"),
            base.join("out/none"),
            true,
        ),
    ] {
        if !link(&target, &at, dir) {
            let _ = fs::remove_dir_all(&base);
            return;
        }
    }
    let options = ExtractOptions::default();
    let result = scan_project_with_stats(&project, &options).expect("scan");
    let prune = NamePrune::new(&project, &options);
    let logical = [
        "build",
        "dangling",
        "lib",
        "lib/gone",
        "lib/node_modules",
        "lib/src/main/java/com/build",
        "node_modules",
        "notes.txt",
        "skipped",
        "src/main/java/com/build",
        "src/main/java/net/build",
        "src/main/java/org/build",
        "up",
        "zagain",
    ];
    let pruned = logical
        .iter()
        .map(|relative| (*relative, prune.prunes(relative)))
        .collect::<Vec<_>>();
    let _ = fs::remove_dir_all(&base);
    assert_eq!(
        link_summary(&result),
        vec![
            ("lib".to_string(), LinkKind::Dir),
            ("src/main/java/com/build".to_string(), LinkKind::Dir),
        ],
        "the links followed"
    );
    assert_eq!(
        result
            .unfollowed_links
            .iter()
            .map(|link| (link.relative.as_str(), link.kind))
            .collect::<Vec<_>>(),
        vec![
            ("dangling", None),
            ("lib/gone", None),
            ("lib/src/main/java/com/build", None),
            ("notes.txt", Some(LinkKind::File)),
            ("skipped", Some(LinkKind::Dir)),
            ("src/main/java/net/build", None),
            ("src/main/java/org/build", Some(LinkKind::File)),
            ("up", None),
            ("zagain", Some(LinkKind::Dir)),
        ],
        "the links met and not followed, with the kind the scan read"
    );
    for (relative, pruned) in pruned {
        let met = result.links.iter().any(|link| link.relative == relative)
            || result
                .unfollowed_links
                .iter()
                .any(|link| link.relative == relative);
        assert_eq!(
            pruned, !met,
            "{relative}: pruned by its name alone, and never met"
        );
    }
}
