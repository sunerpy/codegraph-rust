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
