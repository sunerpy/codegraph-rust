//! An explicit `projectPath` that names a file or a folder inside an indexed
//! project is answered by that project (upstream #2982), while a folder
//! CodeGraph never opens as a project is refused for a file in it as for the
//! folder, and a git repository of its own that the nearest index leaves out
//! is not answered from that index (#2110).
//!
//! Each case runs a real `serve --mcp` over stdio, with the daemon off, from
//! a folder that is not indexed unless the case says otherwise.

use std::fs;
use std::path::Path;

use serde_json::json;

use super::walk_support::{
    Scratch, Session, codegraph, git, git_runs, init, is_error, path_arg, repo, text,
};

const SYMBOL: &str = "fileTarget";

/// `proj/src/a.ts` defining [`SYMBOL`], indexed.
fn indexed_project(scratch: &Scratch) -> std::path::PathBuf {
    let project = scratch.dir("proj");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("src/a.ts"),
        format!("export function {SYMBOL}() {{ return 1; }}\n"),
    )
    .unwrap();
    init(scratch, &project);
    project
}

fn search(session: &mut Session, project_path: &Path, query: &str) -> serde_json::Value {
    session.call(
        "codegraph_search",
        json!({ "query": query, "projectPath": path_arg(project_path) }),
    )
}

#[test]
fn a_file_or_folder_inside_a_project_is_answered_by_that_project() {
    let scratch = Scratch::new("inside");
    let project = indexed_project(&scratch);
    let launch = scratch.dir("launch");
    let mut session = Session::direct(&scratch, &launch, "inside");

    let root = search(&mut session, &project, SYMBOL);
    assert!(!is_error(&root), "{root}");
    assert!(text(&root).contains("src/a.ts"), "{root}");

    let file = search(&mut session, &project.join("src/a.ts"), SYMBOL);
    let folder = search(&mut session, &project.join("src"), SYMBOL);
    for (what, result) in [("a file", &file), ("a folder", &folder)] {
        assert!(!is_error(result), "{what}: {result}");
        assert!(text(result).contains("src/a.ts"), "{what}: {result}");
    }
    assert_eq!(
        text(&file),
        text(&folder),
        "a file is answered as the folder holding it"
    );

    // A path that does not exist yet resolves through the folders above it.
    let missing = search(&mut session, &project.join("src/missing/x.ts"), SYMBOL);
    assert!(!is_error(&missing), "{missing}");
    assert!(text(&missing).contains("src/a.ts"), "{missing}");
    assert_eq!(text(&missing), text(&root));
    session.finish();
}

/// `/etc/hosts` gets the answer `/etc` gets: a file never reaches more than
/// the folder holding it.
#[cfg(unix)]
#[test]
fn a_file_in_a_system_folder_is_refused_as_that_folder() {
    if !Path::new("/etc/hosts").is_file() {
        eprintln!("skipped: /etc/hosts is not a file here");
        return;
    }
    let scratch = Scratch::new("system");
    let launch = scratch.dir("launch");
    let mut session = Session::direct(&scratch, &launch, "system");
    let file = search(&mut session, Path::new("/etc/hosts"), "anything");
    let folder = search(&mut session, Path::new("/etc"), "anything");
    for (what, result) in [("/etc/hosts", &file), ("/etc", &folder)] {
        assert!(is_error(result), "{what}: {result}");
        assert!(text(result).contains("sensitive"), "{what}: {result}");
    }
    assert_eq!(text(&file), text(&folder));
    session.finish();
}

/// `..` in a `projectPath` is folded into the folder before it, as the CLI
/// and upstream fold it: `proj/../other` names `other`, an unindexed sibling,
/// and gets the not-indexed error, never an answer from `proj`'s index.
#[test]
fn a_dot_dot_in_a_project_path_names_the_folder_it_folds_to() {
    let scratch = Scratch::new("dot-dot");
    let project = indexed_project(&scratch);
    let other = scratch.dir("other");
    fs::create_dir_all(other.join("src")).unwrap();
    fs::write(
        other.join("src/b.ts"),
        "export function otherOnly() { return 2; }\n",
    )
    .unwrap();
    let launch = scratch.dir("launch");
    let not_indexed = |what: &str, result: &serde_json::Value| {
        let body = text(result);
        assert!(is_error(result), "{what}: {result}");
        assert!(body.contains("No indexed project found"), "{what}: {body}");
        assert!(!body.contains("src/a.ts"), "{what}: {body}");
    };

    let mut session = Session::direct(&scratch, &launch, "dot-dot");
    for project_path in [
        project.join("..").join("other"),
        project.join("..").join("other").join("src").join("b.ts"),
        project.join("..").join("other/src/missing/x.ts"),
        project.join("src").join("..").join("..").join("other"),
    ] {
        let result = search(&mut session, &project_path, SYMBOL);
        not_indexed(&project_path.display().to_string(), &result);
    }
    // Folded back into the project, a path is inside it.
    let back = search(
        &mut session,
        &other.join("..").join("proj").join("src"),
        SYMBOL,
    );
    assert!(!is_error(&back), "{back}");
    assert!(text(&back).contains("src/a.ts"), "{back}");
    session.finish();

    // Relative to a session started in the project.
    let mut session = Session::direct(&scratch, &project, "dot-dot-in-proj");
    for raw in ["../other", "../other/src/b.ts"] {
        let result = session.call(
            "codegraph_search",
            json!({ "query": SYMBOL, "projectPath": raw }),
        );
        not_indexed(raw, &result);
    }
    let status = session.call("codegraph_status", json!({ "projectPath": "../other" }));
    not_indexed("codegraph_status ../other", &status);
    session.finish();
}

/// A link to a file names the file it leads to, and the folder holding that
/// file is checked too: a link inside a project to `/etc/hosts` is refused
/// as `/etc` is, a link to a file in a home credential folder as that folder
/// is, and neither answer holds anything of the file.
#[cfg(unix)]
#[test]
fn a_link_to_a_file_in_a_sensitive_folder_is_refused_for_its_target() {
    let scratch = Scratch::new("file-link");
    let project = indexed_project(&scratch);
    let ssh = scratch.home().join(".ssh");
    fs::create_dir_all(&ssh).unwrap();
    let token = "AAAAC3NzaC1lZDI1NTE5AAAAIlinktesttoken";
    fs::write(
        ssh.join("known_hosts"),
        format!("example.com ssh-ed25519 {token}\n"),
    )
    .unwrap();
    let src = project.join("src");
    let mut links = vec![src.join("kh-link")];
    std::os::unix::fs::symlink(ssh.join("known_hosts"), &links[0]).unwrap();
    if Path::new("/etc/hosts").is_file() {
        let hosts = src.join("hosts-link");
        std::os::unix::fs::symlink("/etc/hosts", &hosts).unwrap();
        links.push(hosts);
    } else {
        eprintln!("skipped the /etc/hosts link: /etc/hosts is not a file here");
    }
    let launch = scratch.dir("launch");
    let mut session = Session::direct(&scratch, &launch, "file-link");
    for link in &links {
        let result = search(&mut session, link, "example");
        let body = text(&result);
        assert!(is_error(&result), "{}: {result}", link.display());
        assert!(body.contains("sensitive"), "{}: {body}", link.display());
        assert!(!body.contains(token), "{}: {body}", link.display());
        assert!(!body.contains("src/a.ts"), "{}: {body}", link.display());
    }
    // The project's own file is still answered by it.
    let own = search(&mut session, &src.join("a.ts"), SYMBOL);
    assert!(!is_error(&own), "{own}");
    assert!(text(&own).contains("src/a.ts"), "{own}");
    session.finish();
}

/// A file in a home credential folder is refused as sensitive, and the answer
/// holds nothing of the file.
#[test]
fn a_file_in_a_home_credential_folder_is_refused_without_its_contents() {
    let scratch = Scratch::new("credential");
    let ssh = scratch.home().join(".ssh");
    fs::create_dir_all(&ssh).unwrap();
    let token = "AAAAC3NzaC1lZDI1NTE5AAAAIwalktesttoken";
    fs::write(
        ssh.join("known_hosts"),
        format!("example.com ssh-ed25519 {token}\n"),
    )
    .unwrap();
    let launch = scratch.dir("launch");
    let mut session = Session::direct(&scratch, &launch, "credential");
    for path in [ssh.join("known_hosts"), ssh.clone()] {
        let result = search(&mut session, &path, "example");
        assert!(is_error(&result), "{}: {result}", path.display());
        assert!(text(&result).contains("sensitive"), "{result}");
        assert!(!text(&result).contains(token), "{result}");
    }
    session.finish();
}

/// `parent/` is a repository that ignores `nested/`, and `nested/` is a
/// repository of its own; only the parent is indexed.
struct NestedLayout {
    scratch: Scratch,
    parent: std::path::PathBuf,
    nested: std::path::PathBuf,
}

fn nested_layout(label: &str, ignore_nested: bool) -> NestedLayout {
    let scratch = Scratch::new(label);
    let parent = scratch.path().join("parent");
    let mut files = vec![
        (
            "parent-only.ts",
            "export function parentOnly() { return 'parent'; }\n",
        ),
        (
            "src/sub.ts",
            "export function parentSub() { return 'sub'; }\n",
        ),
    ];
    if ignore_nested {
        files.push((".gitignore", "nested/\n"));
    }
    repo(&scratch, &parent, &files);
    let nested = parent.join("nested");
    repo(
        &scratch,
        &nested,
        &[
            (
                "nested-only.ts",
                "export function nestedOnly() { return 'nested'; }\n",
            ),
            (
                "lib/deep.ts",
                "export function nestedDeep() { return 'deep'; }\n",
            ),
        ],
    );
    init(&scratch, &parent);
    NestedLayout {
        scratch,
        parent,
        nested,
    }
}

#[test]
fn a_nested_repository_the_parent_index_leaves_out_is_not_answered_from_it() {
    if !git_runs("a_nested_repository_the_parent_index_leaves_out_is_not_answered_from_it") {
        return;
    }
    let layout = nested_layout("nested-ignored", true);
    let scratch = &layout.scratch;
    let launch = scratch.dir("launch");
    // The server running in the parent, as in the issue, and one with no
    // default project.
    for (cwd, label) in [(&layout.parent, "in-parent"), (&launch, "no-default")] {
        let mut session = Session::direct(scratch, cwd, label);
        for project_path in [
            layout.nested.clone(),
            layout.nested.join("lib"),
            layout.nested.join("lib/not-created-yet"),
            layout.nested.join("nested-only.ts"),
        ] {
            let result = search(&mut session, &project_path, "parentOnly");
            let body = text(&result);
            assert!(
                is_error(&result),
                "{label} {}: {result}",
                project_path.display()
            );
            assert!(
                body.contains("its own git repository"),
                "{label} {}: {body}",
                project_path.display()
            );
            assert!(body.contains("codegraph init"), "{label}: {body}");
            assert!(!body.contains("parent-only.ts"), "{label}: {body}");
        }
        // An ordinary folder of the parent is still answered by its index.
        let sub = search(&mut session, &layout.parent.join("src"), "parentSub");
        assert!(!is_error(&sub), "{label}: {sub}");
        assert!(text(&sub).contains("src/sub.ts"), "{label}: {sub}");
        // And so is the parent itself.
        let parent = search(&mut session, &layout.parent, "parentOnly");
        assert!(!is_error(&parent), "{label}: {parent}");
        assert!(
            text(&parent).contains("parent-only.ts"),
            "{label}: {parent}"
        );
        session.finish();
    }
}

#[test]
fn a_nested_repository_the_parent_index_holds_is_answered_by_it() {
    if !git_runs("a_nested_repository_the_parent_index_holds_is_answered_by_it") {
        return;
    }
    let layout = nested_layout("nested-covered", false);
    let scratch = &layout.scratch;
    let launch = scratch.dir("launch");
    let mut session = Session::direct(scratch, &launch, "covered");
    for project_path in [layout.nested.clone(), layout.nested.join("lib")] {
        let result = search(&mut session, &project_path, "nestedOnly");
        assert!(!is_error(&result), "{}: {result}", project_path.display());
        assert!(
            text(&result).contains("nested/nested-only.ts"),
            "{}: {result}",
            project_path.display()
        );
    }
    session.finish();
}

/// A nested repository that gets an index of its own is answered by it.
#[test]
fn a_nested_repository_with_its_own_index_is_answered_by_it() {
    if !git_runs("a_nested_repository_with_its_own_index_is_answered_by_it") {
        return;
    }
    let layout = nested_layout("nested-own", true);
    let scratch = &layout.scratch;
    init(scratch, &layout.nested);
    let mut session = Session::direct(scratch, &layout.parent, "own-index");
    let result = search(&mut session, &layout.nested.join("lib"), "nestedOnly");
    assert!(!is_error(&result), "{result}");
    assert!(text(&result).contains("nested-only.ts"), "{result}");
    assert!(
        !text(&result).contains("its own git repository"),
        "{result}"
    );
    session.finish();
}

/// With automatic initialization on, a `projectPath` naming a folder below
/// the launch folder builds nothing: only the launch folder itself may be
/// built, and walking up never builds or writes anything.
#[test]
fn a_folder_below_the_launch_folder_starts_no_build() {
    if !git_runs("a_folder_below_the_launch_folder_starts_no_build") {
        return;
    }
    let scratch = Scratch::new("no-build");
    let launch = scratch.path().join("repo");
    repo(
        &scratch,
        &launch,
        &[("src/a.ts", "export function launchOnly() { return 1; }\n")],
    );
    let mut command = super::walk_support::command(&scratch);
    command
        .args(["serve", "--mcp"])
        .current_dir(&launch)
        .env("CODEGRAPH_MCP_AUTO_INIT", "1")
        .env("CODEGRAPH_MCP_AUTO_INIT_WAIT_MS", "30000");
    let mut session = Session::start(command, &scratch, "no-build");
    let result = search(&mut session, &launch.join("src"), "launchOnly");
    assert!(is_error(&result), "{result}");
    assert!(
        text(&result).contains("it runs only for the folder this session started in"),
        "{result}"
    );
    session.finish();
    assert!(
        !launch.join(".codegraph").exists(),
        "a projectPath below the launch folder built an index"
    );
    assert_eq!(git(&scratch, &launch, &["status", "--porcelain"]), "");
    let status = codegraph(&scratch, &launch, &["status", "--json"]);
    let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["initialized"], json!(false), "{status}");
}

/// A relative `projectPath` is read against the folder the session started
/// in, as upstream's `path.resolve` reads it, before it is folded: from a
/// session in `proj/src` or `proj/src/deep`, `../../other` and the other
/// spellings of the unindexed sibling get the not-indexed error from every
/// tool, never an answer from `proj`'s index; `..` still names `proj`.
#[test]
fn a_relative_dot_dot_from_a_folder_inside_the_project_names_the_folder_it_folds_to() {
    let scratch = Scratch::new("dot-dot-below");
    let project = indexed_project(&scratch);
    let other = scratch.dir("other");
    fs::create_dir_all(other.join("src")).unwrap();
    fs::write(
        other.join("src/b.ts"),
        "export function otherOnly() { return 2; }\n",
    )
    .unwrap();
    let deep = project.join("src/deep");
    fs::create_dir_all(&deep).unwrap();
    let not_indexed = |what: &str, result: &serde_json::Value| {
        let body = text(result);
        assert!(is_error(result), "{what}: {result}");
        assert!(body.contains("No indexed project found"), "{what}: {body}");
        assert!(!body.contains("src/a.ts"), "{what}: {body}");
        assert!(!body.contains("Files indexed"), "{what}: {body}");
    };
    for (n, (start, up)) in [(project.join("src"), "../.."), (deep, "../../..")]
        .into_iter()
        .enumerate()
    {
        let label = format!("from {}", start.display());
        let mut session = Session::direct(&scratch, &start, &format!("dot-dot-below-{n}"));
        for raw in [
            format!("{up}/other"),
            format!("{up}/other/src/b.ts"),
            format!("{up}/other/src/missing/x.ts"),
            format!("x/../{up}/other"),
        ] {
            let what = format!("{label} {raw}");
            let search = session.call(
                "codegraph_search",
                json!({ "query": SYMBOL, "projectPath": raw }),
            );
            not_indexed(&format!("codegraph_search {what}"), &search);
            let status = session.call("codegraph_status", json!({ "projectPath": raw }));
            not_indexed(&format!("codegraph_status {what}"), &status);
            let node = session.call(
                "codegraph_node",
                json!({ "symbol": SYMBOL, "projectPath": raw }),
            );
            not_indexed(&format!("codegraph_node {what}"), &node);
        }
        // Folded into the project, a relative path is inside it.
        let inside = session.call(
            "codegraph_search",
            json!({ "query": SYMBOL, "projectPath": format!("{up}/proj/src") }),
        );
        assert!(!is_error(&inside), "{label}: {inside}");
        assert!(text(&inside).contains("src/a.ts"), "{label}: {inside}");
        session.finish();
    }
}

/// A session with automatic initialization on, started in `launch`.
#[cfg(unix)]
fn auto_init_session(scratch: &Scratch, launch: &Path, label: &str) -> Session {
    let mut command = super::walk_support::command(scratch);
    command
        .args(["serve", "--mcp"])
        .current_dir(launch)
        .env("CODEGRAPH_MCP_AUTO_INIT", "1")
        .env("CODEGRAPH_MCP_AUTO_INIT_WAIT_MS", "30000");
    Session::start(command, scratch, label)
}

/// A git repository `name` with `src/a.ts` defining `launchOnly`.
#[cfg(unix)]
fn launch_repo(scratch: &Scratch, name: &str) -> std::path::PathBuf {
    let launch = scratch.path().join(name);
    repo(
        scratch,
        &launch,
        &[("src/a.ts", "export function launchOnly() { return 1; }\n")],
    );
    launch
}

/// Automatic initialization reads a `projectPath` as resolution does, `..`
/// folded: `x/lnk/..` names `x` even when `x/lnk` leads to a folder of the
/// launch folder, so it builds nothing.
#[cfg(unix)]
#[test]
fn automatic_initialization_builds_nothing_for_a_path_folded_below_the_launch_folder() {
    if !git_runs(
        "automatic_initialization_builds_nothing_for_a_path_folded_below_the_launch_folder",
    ) {
        return;
    }
    let scratch = Scratch::new("auto-init-folded-below");
    let launch = launch_repo(&scratch, "repo");
    fs::create_dir_all(launch.join("x")).unwrap();
    std::os::unix::fs::symlink(launch.join("src"), launch.join("x/lnk")).unwrap();
    let mut session = auto_init_session(&scratch, &launch, "auto-init-folded-below");
    let result = session.call(
        "codegraph_search",
        json!({ "query": "launchOnly", "projectPath": "x/lnk/.." }),
    );
    assert!(is_error(&result), "{result}");
    assert!(
        text(&result).contains("it runs only for the folder this session started in"),
        "{result}"
    );
    session.finish();
    assert!(
        !launch.join(".codegraph").exists(),
        "x/lnk/.. built an index of the launch folder"
    );
}

/// Automatic initialization reads a `projectPath` as resolution does, `..`
/// folded: `<launch>/olink/..` names the launch folder even when `olink`
/// leads elsewhere, so it builds the launch folder's index and the call is
/// answered by it.
#[cfg(unix)]
#[test]
fn automatic_initialization_builds_the_launch_folder_a_path_folds_to() {
    if !git_runs("automatic_initialization_builds_the_launch_folder_a_path_folds_to") {
        return;
    }
    let scratch = Scratch::new("auto-init-folded-launch");
    let launch = launch_repo(&scratch, "repo");
    let elsewhere = scratch.dir("elsewhere");
    fs::create_dir_all(elsewhere.join("deep")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("deep"), launch.join("olink")).unwrap();
    let mut session = auto_init_session(&scratch, &launch, "auto-init-folded-launch");
    let raw = format!("{}/olink/..", path_arg(&launch));
    let result = session.call(
        "codegraph_search",
        json!({ "query": "launchOnly", "projectPath": raw }),
    );
    assert!(!is_error(&result), "{raw}: {result}");
    assert!(text(&result).contains("src/a.ts"), "{raw}: {result}");
    session.finish();
    assert!(
        launch.join(".codegraph").exists(),
        "{raw} built no index of the launch folder"
    );
    assert!(!elsewhere.join(".codegraph").exists());
}
