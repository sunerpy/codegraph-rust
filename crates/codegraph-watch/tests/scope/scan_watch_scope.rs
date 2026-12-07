//! The scan scope's default readings, held by the scan walk, the one-path
//! judgement the git fast path asks (`scan_membership`) and the watcher
//! (`WatchPolicy`) alike: a file is in all three or in none, and the watcher
//! watches every folder on the way to a file the scan keeps. Ports the scope
//! halves of upstream's `src-build-folders` (#2681, #2687, #2695) and
//! `git-ignored-dirs-scope` (#2858) tests at `461a5d87`, with the Godot
//! `addons/` reading (OD-B17) and the default directory globs upstream
//! ignores (`*.egg-info/`, `cmake-build-*/`, `bazel-*/`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use codegraph_extract::ExtractOptions;
use codegraph_extract::engine::{Membership, scan_membership, scan_project};
use codegraph_watch::WatchPolicy;

fn project(tag: &str) -> PathBuf {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "cg_scan_watch_scope_{tag}_{}_{nanos}_{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create the project");
    dir
}

fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn touch_all(root: &Path, files: &[&str]) {
    for file in files {
        write(root, file, "export const x = 1;\n");
    }
}

fn policy(root: &Path, options: &ExtractOptions) -> WatchPolicy {
    WatchPolicy::with_config(
        root,
        &options.ignore_dirs,
        &options.ignore_paths,
        &options.include,
        &options.exclude,
    )
}

/// Whether the file system holding `root` tells apart two names that differ
/// only in case. NTFS and APFS do not by default: there a fixture path that
/// differs from another only in case lands in the other's folder.
fn tells_case_apart(root: &Path) -> bool {
    let probe = root.join("case-probe");
    fs::write(&probe, "").unwrap();
    let apart = !root.join("CASE-PROBE").exists();
    fs::remove_file(&probe).unwrap();
    apart
}

/// The folders above `relative`, root-relative: `a`, `a/b` for `a/b/c.ts`.
fn folders_above(relative: &str) -> Vec<String> {
    let parts: Vec<&str> = relative.split('/').collect();
    (1..parts.len()).map(|end| parts[..end].join("/")).collect()
}

/// Asserts that the scan keeps exactly `kept` of `kept` and `dropped`, that
/// the one-path judgement and the watcher agree with it on each, and that
/// the watcher and the one-path judgement reach every folder above a kept
/// file.
#[track_caller]
fn assert_scope(root: &Path, options: &ExtractOptions, kept: &[&str], dropped: &[&str]) {
    let scanned = scan_project(root, options).expect("scan");
    let watch = policy(root, options);
    let mut wrong = Vec::new();
    for (files, want) in [(kept, true), (dropped, false)] {
        for file in files {
            let in_scan = scanned.iter().any(|f| f == file);
            let admitted = scan_membership(root, options, file, false) == Membership::Admitted;
            let handled = watch.should_handle_file(file);
            if (in_scan, admitted, handled) != (want, want, want) {
                wrong.push(format!(
                    "{file}: scan={in_scan} membership={admitted} watch={handled}, want {want}"
                ));
            }
            if want {
                for folder in folders_above(file) {
                    let admitted =
                        scan_membership(root, options, &folder, true) == Membership::Admitted;
                    if !watch.should_watch_dir(&folder) || !admitted {
                        wrong.push(format!(
                            "{folder} (above {file}): watched={} membership={admitted}",
                            watch.should_watch_dir(&folder)
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}\nscanned: {scanned:#?}");
}

/// Upstream #2681: a `build` folder below `src/` is walked and its
/// TypeScript, JSX, Vue, Svelte and Astro indexed, while what a build step
/// writes there stays out, as does every `build/` folder outside `src/`.
#[test]
fn a_build_folder_below_src_keeps_its_hand_written_web_source() {
    let root = project("src-build-web");
    let mut kept = vec![
        "src/build/constants.ts",
        "src/build/legacy/build_page/build_page.tsx",
        "src/build/nested/build/deep.ts",
        "Src/build/capital_src.ts",
        "packages/app/src/core/build/runner.mts",
        "packages/app/src/core/build/loader.cts",
        "src/build/harmony/page.ets",
        "src/views/tool/build/index.vue",
        "src/routes/build/+page.svelte",
        "src/pages/build/BuildPage.jsx",
        "src/content/build/Card.astro",
        // A folder named `Build` is none the default `build` entry names.
        "web/src/Build/upper_case.ts",
        "web/src/Build/upper_bundle.js",
        // A JVM package named `build` keeps every file (#1642).
        "src/main/java/com/acme/build/Script.js",
    ];
    let dropped = [
        "src/build/bundle.js",
        "src/build/chunk.mjs",
        "src/build/legacy.cjs",
        "src/build/types/index.d.ts",
        "src/build/types/module.d.mts",
        "src/build/types/harmony.d.ets",
        "src/client/build/static/js/main.4f3a2b1c.js",
        "src/main/resources/static/build/bundle.js",
        "src/main/resources/build/Generated.java",
        // The other defaults still apply inside such a folder.
        "src/build/node_modules/pkg/index.ts",
        "src/build/dist/index.ts",
        "src/build/vendor/lib.ts",
        // A build folder outside src/ stays excluded, whatever it holds.
        "build/index.ts",
        "build/static/js/main.4f3a2b1c.js",
        "packages/app/build/index.ts",
        "tools/build/release.ts",
    ];
    // `Src/` is a folder beside `src/` only where the file system tells
    // names apart by case; elsewhere the file lands in `src/build/`.
    if !tells_case_apart(&root) {
        kept.retain(|file| *file != "Src/build/capital_src.ts");
        println!(
            "the file system ignores case: Src/build/capital_src.ts, which would land in src/build/, is not written or checked"
        );
    }
    touch_all(&root, &kept);
    touch_all(&root, &dropped);
    write(&root, "src/client/package.json", "{\"name\":\"client\"}");
    assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
    let _ = fs::remove_dir_all(&root);
}

/// Upstream #2687: Go's and C#'s toolchains write their output elsewhere,
/// so their source in a `build` folder below `src/` is indexed; the Python,
/// C, C++ and PHP a build copies or generates into one stays out.
#[test]
fn a_build_folder_below_src_keeps_its_go_and_csharp_source() {
    let root = project("src-build-go-cs");
    let kept = ["src/go/build/build.go", "tools/src/build/BuildManager.cs"];
    let dropped = [
        "src/build/lib/app/main.py",
        "src/build/CMakeFiles/feature_tests.c",
        "src/build/CMakeFiles/feature_tests.cxx",
        "src/build/routes.php",
        "build/main.go",
    ];
    touch_all(&root, &kept);
    touch_all(&root, &dropped);
    assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
    let _ = fs::remove_dir_all(&root);
}

/// Upstream #2695: Cargo writes its output to `target/`, so a Rust module
/// kept in a `build` folder below `src/` (dioxus's `src/build/`) is indexed.
#[test]
#[ignore = "B-RS1: A 64 keeps a private item to its module"]
fn a_build_folder_below_src_keeps_its_rust_source() {
    let root = project("src-build-rust");
    let kept = ["crates/cli/src/build/mod.rs", "src/build/patch.rs"];
    let dropped = ["build/build.rs", "crates/cli/build/out.rs"];
    touch_all(&root, &kept);
    touch_all(&root, &dropped);
    assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
    let _ = fs::remove_dir_all(&root);
}

/// A root `.gitignore`, `exclude` rules, and the files kept and dropped.
type RuleCase<'a> = (Option<&'a str>, &'a [&'a str], &'a [&'a str], &'a [&'a str]);

/// Upstream #2681 ("follows the project's own rules first"): an explicit
/// exclusion wins over the folder's source, and re-including the folder, a
/// folder inside it or a file there keeps every type, as before; without
/// project rules its JavaScript stays out.
#[test]
fn a_build_folder_below_src_follows_the_projects_own_rules_first() {
    const FILES: [&str; 4] = [
        "src/build/page.tsx",
        "src/build/bundle.js",
        "src/build/legacy/helper.js",
        "src/build/node_modules/pkg/index.js",
    ];
    let with = |gitignore: Option<&str>, exclude: &[&str]| {
        let root = project("src-build-rules");
        touch_all(&root, &FILES);
        if let Some(rules) = gitignore {
            write(&root, ".gitignore", rules);
        }
        let options = ExtractOptions {
            exclude: exclude.iter().map(|rule| (*rule).to_string()).collect(),
            ..ExtractOptions::default()
        };
        (root, options)
    };
    let cases: [RuleCase; 6] = [
        (Some("build/\n"), &[], &[], &FILES),
        (None, &["src/build/"], &[], &FILES),
        (
            Some("!src/build/\n"),
            &[],
            &[
                "src/build/page.tsx",
                "src/build/bundle.js",
                "src/build/legacy/helper.js",
            ],
            &["src/build/node_modules/pkg/index.js"],
        ),
        (
            Some("!src/build/legacy/\n"),
            &[],
            &["src/build/page.tsx", "src/build/legacy/helper.js"],
            &["src/build/bundle.js", "src/build/node_modules/pkg/index.js"],
        ),
        (
            Some("!src/build/bundle.js\n"),
            &[],
            &["src/build/page.tsx", "src/build/bundle.js"],
            &[
                "src/build/legacy/helper.js",
                "src/build/node_modules/pkg/index.js",
            ],
        ),
        (
            None,
            &[],
            &["src/build/page.tsx"],
            &[
                "src/build/bundle.js",
                "src/build/legacy/helper.js",
                "src/build/node_modules/pkg/index.js",
            ],
        ),
    ];
    for (gitignore, exclude, kept, dropped) in cases {
        let (root, options) = with(gitignore, exclude);
        assert_scope(&root, &options, kept, dropped);
        let _ = fs::remove_dir_all(&root);
    }
    // A re-inclusion above the build folder is no re-inclusion of what a
    // build wrote there.
    let (root, options) = with(Some("!src/\n"), &[]);
    assert_scope(
        &root,
        &options,
        &["src/build/page.tsx"],
        &["src/build/bundle.js", "src/build/legacy/helper.js"],
    );
    let _ = fs::remove_dir_all(&root);
}

/// Upstream #2858 (`git-ignored-dirs-scope.test.ts`): a folder the root
/// `.gitignore` anchors to the root hides only itself, never a namesake
/// below; a feature folder kept in `src/build/` is indexed (#2681); and a
/// folder named like a character class is that one folder. The jib monorepo
/// case: a root `src/` that holds only an ignored agent hides no service's
/// own `src/`.
#[test]
fn a_folder_the_gitignore_anchors_hides_only_itself() {
    for (gitignore, kept, dropped) in [
        (
            "/lib/\n",
            vec!["index.ts", "packages/util/lib/strings.ts"],
            vec!["lib/index.js"],
        ),
        (
            "/build/\n",
            vec!["index.ts", "app/src/build/feature.ts"],
            vec!["build/out.js"],
        ),
        (
            "*draft*\n",
            vec!["src/a/alpha.ts", "src/b.ts"],
            vec!["[draft]/notes.ts"],
        ),
        (
            "*jib*\n**/opt/datadog\n",
            vec!["services/example/src/main/java/Example.java"],
            vec!["src/main/jib/opt/datadog/agent.ts"],
        ),
        (
            "*jib*\nscratch*/\n",
            vec!["services/example/src/main/java/Example.java"],
            vec!["src/main/jib/Agent.java", "scratch[1/s.ts"],
        ),
    ] {
        let root = project("anchored");
        touch_all(&root, &kept);
        touch_all(&root, &dropped);
        write(&root, ".gitignore", gitignore);
        assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
        let _ = fs::remove_dir_all(&root);
    }
}

/// KEEP-RUST for two of upstream #2858's cases: a default `ignore_dirs`
/// name is a structural prune no `.gitignore` negation undoes
/// (`!packages/legacy/dist/` keeps nothing there), and no rule above the
/// project root is read, so a repository root's `.gitignore` above a
/// project in a subfolder hides none of the project's folders.
#[test]
fn a_negation_keeps_no_default_folder_and_no_rule_above_the_root_applies() {
    let root = project("keep-rust-dist");
    touch_all(&root, &["index.ts", "packages/legacy/dist/legacy.js"]);
    write(&root, ".gitignore", "/dist/\n!packages/legacy/dist/\n");
    assert_scope(
        &root,
        &ExtractOptions::default(),
        &["index.ts"],
        &["packages/legacy/dist/legacy.js"],
    );
    let _ = fs::remove_dir_all(&root);

    let repository = project("keep-rust-subfolder");
    write(&repository, ".gitignore", "/proj/#tmp/\n/proj/!keep/\n");
    let proj = repository.join("proj");
    touch_all(&proj, &["lib/keep.ts", "#tmp/t.ts", "!keep/k.ts"]);
    assert_scope(
        &proj,
        &ExtractOptions::default(),
        &["lib/keep.ts", "#tmp/t.ts", "!keep/k.ts"],
        &[],
    );
    let _ = fs::remove_dir_all(&repository);
}

/// OD-B17: `addons` is a Godot project's vendored plugin folder only beside
/// its `project.godot`, in a project or in a Godot project in a subfolder.
/// Any other `addons/` is first-party code (a GoFrame app's addon modules,
/// hotgo's `api/admin/addons/`) and is indexed and watched.
#[test]
fn addons_is_skipped_only_beside_a_project_godot() {
    let root = project("godot-addons");
    let kept = [
        "addons/admin/module.go",
        "api/admin/addons/hook.go",
        "game/src/addons/tool.gd",
        "game/main.gd",
    ];
    let dropped = [
        "game/addons/vendor_plugin/plugin.gd",
        "game/.godot/cache.gd",
    ];
    touch_all(&root, &kept);
    touch_all(&root, &dropped);
    write(&root, "game/project.godot", "config_version=5\n");
    assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);

    // A Godot project at the root skips its own `addons/` alone.
    write(&root, "project.godot", "config_version=5\n");
    assert_scope(
        &root,
        &ExtractOptions::default(),
        &["api/admin/addons/hook.go", "game/src/addons/tool.gd"],
        &[
            "addons/admin/module.go",
            "game/addons/vendor_plugin/plugin.gd",
        ],
    );
    let _ = fs::remove_dir_all(&root);
}

/// OD-B17: only the default list reads `addons` by a `project.godot`. A
/// list a project writes replaces the defaults, and its `addons` entry is a
/// plain name, skipped at any depth in any project, as every entry is.
#[test]
fn a_projects_own_addons_entry_is_a_plain_name() {
    let root = project("own-addons");
    let dropped = ["addons/admin/module.go", "api/admin/addons/hook.go"];
    touch_all(&root, &dropped);
    touch_all(&root, &["main.go"]);
    let mut own = ExtractOptions::default();
    own.ignore_dirs.retain(|entry| entry != "vendor");
    assert_scope(&root, &own, &["main.go"], &dropped);
    let _ = fs::remove_dir_all(&root);
}

/// The default directory globs upstream ignores (`*.egg-info/`,
/// `cmake-build-*/`, `bazel-*/`), at any depth, by the scan and the watcher
/// alike. They are part of the default `ignore_dirs`: a project's own list
/// replaces them, and a `*` in its entries is no wildcard.
#[test]
fn the_default_directory_globs_prune_packaging_and_build_trees() {
    let root = project("default-globs");
    let pruned = [
        "foo.egg-info/top_level.py",
        "pkg/sub/foo.egg-info/meta.py",
        ".egg-info/x.py",
        "cmake-build-debug/gen.cpp",
        "native/cmake-build-release/gen.cpp",
        "bazel-out/k8-fastbuild/bin/gen.go",
        "bazel-bin/app.go",
        "third/bazel-testlogs/x.go",
    ];
    let kept = [
        "src/app.py",
        "egg-info/x.py",
        "foo.egg-infos/x.py",
        "cmake-build/x.cpp",
        "my-cmake-build-debug/x.cpp",
        "bazel/x.go",
        "notbazel-out/x.go",
    ];
    touch_all(&root, &pruned);
    touch_all(&root, &kept);
    assert_scope(&root, &ExtractOptions::default(), &kept, &pruned);

    let mut own = ExtractOptions::default();
    own.ignore_dirs.retain(|entry| entry != "dist");
    own.ignore_dirs.push("cmake-build-*".to_string());
    let everything: Vec<&str> = pruned.iter().chain(kept.iter()).copied().collect();
    assert_scope(&root, &own, &everything, &[]);
    let _ = fs::remove_dir_all(&root);
}

/// The default directory globs name directories (upstream's `*.egg-info/`,
/// `cmake-build-*/`, `bazel-*/`): a file whose name one matches is kept, a
/// `.egg-info` setuptools writes as a single file included.
#[test]
fn a_file_named_like_a_default_directory_glob_is_kept() {
    let root = project("default-globs-files");
    let kept = ["pkg/foo.egg-info", "bazel-rules", "cmake-build-x"];
    touch_all(&root, &kept);
    let options = ExtractOptions::default();
    let scope = codegraph_extract::engine::ScanScope::new(&root, &options);
    let watch = policy(&root, &options);
    for file in kept {
        assert_eq!(
            scope.admits_file(file),
            Membership::Admitted,
            "{file}: the scan prunes it by name"
        );
        assert!(
            watch.allows_file_path(file),
            "{file}: the watcher prunes it by name"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

/// On a file system that ignores case, the folder the scan meets keeps the
/// name it was created with: `src/Build/` is none the default `build` entry
/// names and keeps every file, `src/build/` its hand-written source alone.
#[cfg(windows)]
#[test]
fn a_build_folder_below_src_is_read_by_the_name_on_disk_on_windows() {
    let upper = project("src-build-upper");
    touch_all(&upper, &["src/Build/page.ts", "src/Build/bundle.js"]);
    assert_scope(
        &upper,
        &ExtractOptions::default(),
        &["src/Build/page.ts", "src/Build/bundle.js"],
        &[],
    );
    let _ = fs::remove_dir_all(&upper);
    let lower = project("src-build-lower");
    touch_all(&lower, &["src/build/page.ts", "src/build/bundle.js"]);
    assert_scope(
        &lower,
        &ExtractOptions::default(),
        &["src/build/page.ts"],
        &["src/build/bundle.js"],
    );
    let _ = fs::remove_dir_all(&lower);
}

/// The files git leaves out of `root`, a git repository, beside its root
/// `.gitignore`: `git ls-files --others --ignored --exclude-standard` with
/// no user-wide exclude file (one that does not exist). `None` when git
/// cannot run.
fn git_ignored(root: &Path) -> Option<Vec<String>> {
    let git = |args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.current_dir(root);
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CEILING_DIRECTORIES",
        ] {
            command.env_remove(var);
        }
        let excludes = format!("core.excludesFile={}", root.join(".no-excludes").display());
        command
            .args(["-c", excludes.as_str()])
            .args(args)
            .output()
            .ok()
            .filter(|output| output.status.success())
    };
    git(&["init", "-q", "."])?;
    let out = git(&[
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
    ])?;
    let mut ignored = String::from_utf8(out.stdout)
        .ok()?
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    ignored.sort();
    Some(ignored)
}

/// Upstream #3050 (`gitignore-pattern-parity.test.ts`, "reads escapes, POSIX
/// classes, brackets, *** and trailing spaces as git does"): the root
/// `.gitignore` keeps and drops each file as git does, on a walk and in a git
/// repository alike, and the watcher agrees.
#[test]
fn gitignore_patterns_follow_git() {
    const GITIGNORE: &str =
        "\\d.ts\n[[:digit:]]x.ts\n[!a]neg.ts\n[]]bracket.ts\nstars/***/z.ts\ntrail.ts   \n";
    let kept = ["1.ts", "aneg.ts", "ax.ts", "other.ts"];
    let dropped = [
        "d.ts",
        "1x.ts",
        "bneg.ts",
        "]bracket.ts",
        "stars/z.ts",
        "stars/b/z.ts",
        "stars/b/c/z.ts",
        "trail.ts",
    ];
    for git in [false, true] {
        let root = project(if git { "parity-git" } else { "parity-walk" });
        touch_all(&root, &kept);
        touch_all(&root, &dropped);
        write(&root, ".gitignore", GITIGNORE);
        if git && let Some(ignored) = git_ignored(&root) {
            let mut want = dropped.to_vec();
            want.sort_unstable();
            assert_eq!(ignored, want, "git's own answer");
        }
        assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
        let _ = fs::remove_dir_all(&root);
    }
}

/// Upstream #3050 ("treats a lone "!" line as no pattern"): a lone `!` line
/// re-includes nothing, so the files the `.gitignore` and the defaults leave
/// out stay out.
#[test]
fn a_lone_negation_line_is_no_pattern() {
    for git in [false, true] {
        let root = project(if git {
            "lone-bang-git"
        } else {
            "lone-bang-walk"
        });
        touch_all(
            &root,
            &["kept.ts", "skipped.ts", "node_modules/pkg/index.ts"],
        );
        write(&root, ".gitignore", "skipped.ts\n!\n");
        if git {
            let _ = git_ignored(&root);
        }
        assert_scope(
            &root,
            &ExtractOptions::default(),
            &["kept.ts"],
            &["skipped.ts", "node_modules/pkg/index.ts"],
        );
        let _ = fs::remove_dir_all(&root);
    }
}

/// A run of three or more asterisks reads as git reads it: a whole path
/// segment is `**`, which crosses any number of folders, none included; a run
/// beside other characters is a `*` (git's wildmatch). Each case is checked
/// against git when it can run.
#[test]
fn a_run_of_asterisks_reads_as_git_reads_it() {
    let files = [
        "z.ts", "a/z.ts", "a/b/z.ts", "ab.ts", "axb.ts", "axyb.ts", "a/xb.ts", "d/e/f.ts", "d/f.ts",
    ];
    for (rule, dropped) in [
        ("a/***/z.ts", &["a/z.ts", "a/b/z.ts"][..]),
        ("a/****/z.ts", &["a/z.ts", "a/b/z.ts"]),
        ("***/z.ts", &["z.ts", "a/z.ts", "a/b/z.ts"]),
        ("d/***", &["d/e/f.ts", "d/f.ts"]),
        ("a***b.ts", &["ab.ts", "axb.ts", "axyb.ts"]),
        ("a/**/z.ts", &["a/z.ts", "a/b/z.ts"]),
    ] {
        let root = project("asterisks");
        touch_all(&root, &files);
        write(&root, ".gitignore", &format!("{rule}\n"));
        if let Some(ignored) = git_ignored(&root) {
            let mut want = dropped.to_vec();
            want.sort_unstable();
            assert_eq!(ignored, want, "git's own answer for {rule}");
        }
        let kept = files
            .iter()
            .copied()
            .filter(|file| !dropped.contains(file))
            .collect::<Vec<_>>();
        assert_scope(&root, &ExtractOptions::default(), &kept, dropped);
        let _ = fs::remove_dir_all(&root);
    }
}

/// Upstream #848 and #945: a linked worktree nested in the project, its
/// `.git` a file naming a gitdir under `.git/worktrees/` or a submodule's
/// `.git/modules/<module>/worktrees/`, is pruned by the scan and the watcher
/// alike; a submodule's checkout and an embedded clone are kept.
#[test]
fn a_nested_linked_worktree_is_pruned_by_the_scan_and_the_watcher() {
    let root = project("nested-worktree");
    let kept = ["src/a.ts", "common/lib.ts", "vendored/lib.ts"];
    let dropped = ["wt/src/a.ts", ".worktrees/common-feature/lib.ts"];
    touch_all(&root, &kept);
    touch_all(&root, &dropped);
    write(
        &root,
        "wt/.git",
        &format!("gitdir: {}/.git/worktrees/wt\n", root.display()),
    );
    write(
        &root,
        ".worktrees/common-feature/.git",
        &format!(
            "gitdir: {}/.git/modules/common/worktrees/common-feature\n",
            root.display()
        ),
    );
    write(&root, "common/.git", "gitdir: ../.git/modules/common\n");
    fs::create_dir_all(root.join("vendored/.git")).unwrap();
    assert_scope(&root, &ExtractOptions::default(), &kept, &dropped);
    let watch = policy(&root, &ExtractOptions::default());
    assert!(!watch.should_watch_dir("wt"), "the worktree is not watched");
    assert!(!watch.should_watch_dir("wt/src"), "nor below it");
    let _ = fs::remove_dir_all(&root);
}

/// Runs git in `dir` with the identity, branch name and local-file transport
/// the cases need, and no repository named by the environment: whether it
/// succeeded.
fn git_in(dir: &Path, args: &[&str]) -> bool {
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
            "commit.gpgsign=false",
            "-c",
            "protocol.file.allow=always",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Upstream #848 and #945 in a project that is itself a linked worktree: a
/// submodule initialized there keeps its git directory below the worktree's
/// own (`.git/worktrees/<wt>/modules/<module>`), and is indexed and watched
/// as a main checkout's submodule is, while a worktree of that submodule
/// (`…/modules/<module>/worktrees/<name>`) is still left out.
#[test]
fn a_submodule_in_a_linked_worktree_project_is_kept() {
    let base = project("worktree-submodule");
    let (sub, main, root) = (base.join("sub"), base.join("main"), base.join("wt"));
    touch_all(&sub, &["s.ts"]);
    touch_all(&main, &["a.ts"]);
    if !git_in(&sub, &["init", "-q"])
        || !git_in(&sub, &["add", "-A"])
        || !git_in(&sub, &["commit", "-qm", "sub"])
        || !git_in(&main, &["init", "-q"])
    {
        eprintln!("git unavailable; skipped");
        let _ = fs::remove_dir_all(&base);
        return;
    }
    let sub_path = sub.to_string_lossy().into_owned();
    let root_path = root.to_string_lossy().into_owned();
    assert!(git_in(
        &main,
        &["submodule", "add", "-q", &sub_path, "lib/sub"]
    ));
    assert!(git_in(&main, &["add", "-A"]));
    assert!(git_in(&main, &["commit", "-qm", "main"]));
    assert!(git_in(
        &main,
        &["worktree", "add", "-q", "-b", "feature", &root_path]
    ));
    assert!(git_in(&root, &["submodule", "update", "--init", "-q"]));
    assert!(git_in(
        &root.join("lib/sub"),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sub-feature",
            "../../.worktrees/sub-feature"
        ]
    ));
    let pointer = fs::read_to_string(root.join("lib/sub/.git")).unwrap_or_default();
    let options = ExtractOptions::default();
    let kept = ["a.ts", "lib/sub/s.ts"];
    let dropped = [".worktrees/sub-feature/s.ts"];
    let scanned = scan_project(&root, &options).expect("scan");
    assert!(
        scanned.iter().any(|file| file == "lib/sub/s.ts"),
        "the submodule (`.git`: {pointer:?}) is scanned: {scanned:#?}"
    );
    assert_scope(&root, &options, &kept, &dropped);
    let watch = policy(&root, &options);
    assert!(
        watch.should_watch_dir("lib/sub"),
        "the submodule is watched"
    );
    assert!(
        !watch.should_watch_dir(".worktrees/sub-feature"),
        "the submodule's worktree is not"
    );
    let _ = fs::remove_dir_all(&base);
}

/// git names a submodule by its path, and a path may end in `worktrees/<x>`
/// as a worktree's gitdir does: `worktrees/two` points at
/// `.git/modules/worktrees/two`, `deps/worktrees/three` at
/// `.git/modules/deps/worktrees/three`, and each at
/// `.git/worktrees/<wt>/modules/<path>` once initialized in a linked
/// worktree. All three submodules are indexed and watched in the main
/// checkout and in the linked worktree, as git lists them, while a worktree
/// of one checked out at another path is still left out.
#[test]
fn a_submodule_whose_path_ends_like_a_worktree_is_kept() {
    let base = project("worktree-named-submodule");
    let (main, root) = (base.join("main"), base.join("wt"));
    let modules = [
        ("s1", "lib/sub"),
        ("s2", "worktrees/two"),
        ("s3", "deps/worktrees/three"),
    ];
    touch_all(&main, &["a.ts"]);
    for (name, _) in modules {
        let repo = base.join(name);
        touch_all(&repo, &[&format!("{name}.ts")]);
        if !git_in(&repo, &["init", "-q"])
            || !git_in(&repo, &["add", "-A"])
            || !git_in(&repo, &["commit", "-qm", name])
        {
            eprintln!("git unavailable; skipped");
            let _ = fs::remove_dir_all(&base);
            return;
        }
    }
    assert!(git_in(&main, &["init", "-q"]));
    for (name, path) in modules {
        let url = base.join(name).to_string_lossy().into_owned();
        assert!(git_in(&main, &["submodule", "add", "-q", &url, path]));
    }
    assert!(git_in(&main, &["add", "-A"]));
    assert!(git_in(&main, &["commit", "-qm", "main"]));
    let root_path = root.to_string_lossy().into_owned();
    assert!(git_in(
        &main,
        &["worktree", "add", "-q", "-b", "feature", &root_path]
    ));
    assert!(git_in(&root, &["submodule", "update", "--init", "-q"]));
    assert!(git_in(
        &root.join("worktrees/two"),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "two-feature",
            "../../elsewhere/two"
        ]
    ));
    let options = ExtractOptions::default();
    let kept = [
        "a.ts",
        "lib/sub/s1.ts",
        "worktrees/two/s2.ts",
        "deps/worktrees/three/s3.ts",
    ];
    for (checkout, dropped) in [(&main, &[][..]), (&root, &["elsewhere/two/s2.ts"][..])] {
        let pointers = modules.map(|(_, path)| {
            fs::read_to_string(checkout.join(path).join(".git")).unwrap_or_default()
        });
        let scanned = scan_project(checkout, &options).expect("scan");
        assert!(
            kept.iter().all(|file| scanned.iter().any(|f| f == file)),
            "{} scans every submodule (`.git`: {pointers:#?}): {scanned:#?}",
            checkout.display()
        );
        assert_scope(checkout, &options, &kept, dropped);
    }
    let _ = fs::remove_dir_all(&base);
}
