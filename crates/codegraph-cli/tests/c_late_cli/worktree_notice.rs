//! An answer that comes from another git worktree's index says so (upstream
//! #155, #3067): the main checkout is indexed and `wt/` is a linked worktree
//! of it that the main checkout ignores, so a session in `wt` is answered by
//! the main checkout's index. Every read surface says that, in words for its
//! reader: an agent is told the user can run `codegraph init`, a person at the
//! CLI is told to run it.
//!
//! Real `git`, real indexes; the MCP sessions run over stdio.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::walk_support::{
    Scratch, Session, codegraph, git, git_runs, init, is_error, path_arg, repo, stdout, text,
    wait_for_daemon,
};

/// The one-line notice a read tool's answer starts with.
const NOTICE: &str = "different git worktree";
/// The warning `codegraph_status` and CLI `status` give.
const WARNING: &str = "different git working tree";
const AGENT_ADVICE: &str = "The user can run \"codegraph init\" in this worktree";
const USER_ADVICE: &str = "Run \"codegraph init\" in this worktree";

/// The main checkout `main/` (indexed, ignoring `wt/` and `embedded/`), its
/// linked worktree `main/wt`, and `main/embedded`, a repository of its own.
struct Layout {
    scratch: Scratch,
    main: PathBuf,
    wt: PathBuf,
    embedded: PathBuf,
}

fn layout(label: &str) -> Layout {
    let scratch = Scratch::new(label);
    let main = scratch.path().join("main");
    repo(
        &scratch,
        &main,
        &[
            (".gitignore", "wt/\nembedded/\n"),
            ("src/a.ts", "export function mainOnly() { return 1; }\n"),
        ],
    );
    init(&scratch, &main);
    let wt = main.join("wt");
    git(
        &scratch,
        &main,
        &["worktree", "add", "-q", "-b", "feature", "wt"],
    );
    let embedded = main.join("embedded");
    repo(
        &scratch,
        &embedded,
        &[("e.ts", "export function embeddedOnly() { return 2; }\n")],
    );
    Layout {
        scratch,
        main,
        wt,
        embedded,
    }
}

/// What an agent reads about a borrowed index: the user's option, never an
/// instruction to the agent, and no `-i` flag.
fn assert_agent_advice(body: &str) {
    assert!(body.contains(AGENT_ADVICE), "{body}");
    assert!(!body.contains("Run \"codegraph init ."), "{body}");
    assert!(!body.contains("init -i"), "{body}");
}

fn assert_notice_first(what: &str, result: &Value) {
    assert!(!is_error(result), "{what}: {result}");
    let body = text(result);
    let first = body.lines().next().unwrap_or_default();
    assert!(
        first.contains(NOTICE),
        "{what}: the answer does not start with the notice:\n{body}"
    );
    assert_agent_advice(first);
}

fn assert_no_notice(what: &str, result: &Value) {
    assert!(!is_error(result), "{what}: {result}");
    assert!(!text(result).contains(NOTICE), "{what}: {result}");
    assert!(!text(result).contains(WARNING), "{what}: {result}");
}

#[test]
fn a_session_in_a_borrowed_worktree_says_so_on_every_read_tool() {
    if !git_runs("a_session_in_a_borrowed_worktree_says_so_on_every_read_tool") {
        return;
    }
    let layout = layout("session");
    let mut session = Session::direct(&layout.scratch, &layout.wt, "in-wt");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_notice_first("search", &search);
    assert!(text(&search).contains("src/a.ts"), "{search}");
    assert!(
        text(&search).contains(path_arg(&layout.wt)),
        "the notice names the worktree: {search}"
    );
    let explore = session.call("codegraph_explore", json!({ "query": "mainOnly" }));
    assert_notice_first("explore", &explore);
    let status = session.call("codegraph_status", json!({}));
    assert!(!is_error(&status), "{status}");
    assert!(text(&status).contains(WARNING), "{status}");
    assert!(text(&status).contains(path_arg(&layout.main)), "{status}");
    assert_agent_advice(&text(&status));
    session.finish();

    // An explicit projectPath naming the worktree, from elsewhere, says it too.
    let launch = layout.scratch.dir("launch");
    let mut session = Session::direct(&layout.scratch, &launch, "explicit-wt");
    let search = session.call(
        "codegraph_search",
        json!({ "query": "mainOnly", "projectPath": path_arg(&layout.wt) }),
    );
    assert_notice_first("explicit search", &search);
    session.finish();
}

#[test]
fn the_cli_in_a_borrowed_worktree_says_so() {
    if !git_runs("the_cli_in_a_borrowed_worktree_says_so") {
        return;
    }
    let layout = layout("cli");
    let scratch = &layout.scratch;
    let wt = path_arg(&layout.wt);

    let status = codegraph(scratch, &layout.wt, &["status", wt]);
    assert!(status.status.success(), "{status:?}");
    let body = stdout(&status);
    assert!(body.contains(WARNING), "{body}");
    assert!(body.contains(USER_ADVICE), "{body}");
    assert!(!body.contains("init -i"), "{body}");

    let json_status = codegraph(scratch, &layout.wt, &["status", wt, "--json"]);
    assert!(json_status.status.success(), "{json_status:?}");
    let value: Value = serde_json::from_slice(&json_status.stdout).unwrap();
    let mismatch = &value["worktreeMismatch"];
    assert!(mismatch.is_object(), "{value}");
    assert_eq!(mismatch["worktreeRoot"], json!(wt), "{value}");
    assert_eq!(
        mismatch["indexRoot"],
        json!(path_arg(&layout.main)),
        "{value}"
    );

    let explore = codegraph(scratch, &layout.wt, &["explore", "mainOnly", "-p", wt]);
    assert!(explore.status.success(), "{explore:?}");
    let first = stdout(&explore);
    let first = first
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    assert!(first.contains(NOTICE), "explore: {}", stdout(&explore));
    assert_agent_advice(first);

    let node = codegraph(scratch, &layout.wt, &["node", "mainOnly", "-p", wt]);
    assert!(node.status.success(), "{node:?}");
    let first = stdout(&node);
    let first = first
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default();
    assert!(first.contains(NOTICE), "node: {}", stdout(&node));

    // The prompt hook injects the same line ahead of the explore it runs.
    let mut hook = super::walk_support::command(scratch);
    hook.args(["prompt-hook"]).current_dir(&layout.wt);
    let payload = json!({ "prompt": "how does mainOnly work?", "cwd": wt }).to_string();
    let output = run_with_stdin(hook, &payload);
    assert!(output.status.success(), "{output:?}");
    let injected = stdout(&output);
    assert!(injected.contains(NOTICE), "prompt hook: {injected}");
    assert_agent_advice(&injected);

    // From the main checkout, none of them says anything.
    let main = path_arg(&layout.main);
    let status = codegraph(scratch, &layout.main, &["status", main, "--json"]);
    let value: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(value["worktreeMismatch"], Value::Null, "{value}");
    let status = codegraph(scratch, &layout.main, &["status", main]);
    assert!(!stdout(&status).contains(WARNING), "{}", stdout(&status));
    let explore = codegraph(scratch, &layout.main, &["explore", "mainOnly", "-p", main]);
    assert!(!stdout(&explore).contains(NOTICE), "{}", stdout(&explore));
}

/// `command` run with `input` on stdin, to its end within the guard.
fn run_with_stdin(mut command: std::process::Command, input: &str) -> std::process::Output {
    use std::io::Write;
    use std::process::Stdio;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn codegraph");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let deadline = Instant::now() + super::walk_support::GUARD;
    let reader = std::thread::spawn(move || child.wait_with_output());
    loop {
        if reader.is_finished() {
            return reader.join().unwrap().expect("wait for codegraph");
        }
        assert!(Instant::now() < deadline, "the prompt hook did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn nothing_is_said_where_the_index_is_the_callers_own() {
    if !git_runs("nothing_is_said_where_the_index_is_the_callers_own") {
        return;
    }
    let layout = layout("own");
    let scratch = &layout.scratch;
    for (cwd, label) in [
        (layout.main.clone(), "main"),
        (layout.main.join("src"), "main-src"),
    ] {
        let mut session = Session::direct(scratch, &cwd, label);
        let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
        assert_no_notice(label, &search);
        let status = session.call("codegraph_status", json!({}));
        assert_no_notice(label, &status);
        session.finish();
    }

    // A repository of its own the main checkout ignores is no worktree of it:
    // a session there gets no notice from the main checkout's index.
    let mut session = Session::direct(scratch, &layout.embedded, "embedded");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_no_notice("embedded", &search);
    session.finish();
}

/// Once the worktree has an index of its own, a `projectPath` naming it is
/// answered by that index, without the notice (#926).
#[test]
fn a_worktree_with_its_own_index_gets_no_notice() {
    if !git_runs("a_worktree_with_its_own_index_gets_no_notice") {
        return;
    }
    let layout = layout("own-index");
    let scratch = &layout.scratch;
    fs::write(
        layout.wt.join("src/feature.ts"),
        "export function featureOnly() { return 3; }\n",
    )
    .unwrap();
    let launch = scratch.dir("launch");
    let mut session = Session::direct(scratch, &launch, "own-index");
    let arguments = json!({ "query": "mainOnly", "projectPath": path_arg(&layout.wt) });
    let before = session.call("codegraph_search", arguments.clone());
    assert_notice_first("before", &before);

    init(scratch, &layout.wt);
    let after = session.call("codegraph_search", arguments);
    assert_no_notice("after", &after);
    let feature = session.call(
        "codegraph_search",
        json!({ "query": "featureOnly", "projectPath": path_arg(&layout.wt) }),
    );
    assert!(text(&feature).contains("src/feature.ts"), "{feature}");
    session.finish();

    let mut session = Session::direct(scratch, &layout.wt, "in-wt-own");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_no_notice("session in the worktree", &search);
    session.finish();

    let status = codegraph(
        scratch,
        &layout.wt,
        &["status", path_arg(&layout.wt), "--json"],
    );
    let value: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(value["worktreeMismatch"], Value::Null, "{value}");
}

/// A worktree the main checkout does not ignore, and the scan does not read
/// as one, is indexed with it, so its files are in the answer: no notice.
///
/// The scan skips a linked worktree whose `.git` file names a
/// `.git/worktrees/` entry (`codegraph_core::config::is_linked_worktree_dir`),
/// so a worktree of a checkout with a `.git` directory never has its files in
/// the main index. Here the main checkout keeps its git directory apart
/// (`git init --separate-git-dir`): its worktrees' `.git` files name
/// `<that directory>/worktrees/<name>`, which the scan reads as no worktree and
/// the notice, comparing it with the main checkout's own `.git` file, reads as
/// one. The worktree the main checkout ignores is the control: the index holds
/// none of its files, so the same reading gives the notice there.
#[test]
fn a_worktree_whose_files_the_main_index_holds_gets_no_notice() {
    if !git_runs("a_worktree_whose_files_the_main_index_holds_gets_no_notice") {
        return;
    }
    let scratch = Scratch::new("held");
    let main = scratch.dir("main");
    let git_dir = scratch.dir("gitdirs").join("main.git");
    let separate = format!("--separate-git-dir={}", path_arg(&git_dir));
    git(&scratch, &main, &["init", "-q", "-b", "main", &separate]);
    git(&scratch, &main, &["config", "commit.gpgsign", "false"]);
    fs::write(main.join(".gitignore"), "ignored/\n").unwrap();
    fs::create_dir_all(main.join("src")).unwrap();
    fs::write(
        main.join("src/a.ts"),
        "export function mainOnly() { return 1; }\n",
    )
    .unwrap();
    git(&scratch, &main, &["add", "-A"]);
    git(&scratch, &main, &["commit", "-q", "-m", "fixture"]);
    for (name, branch) in [("wt", "feature"), ("ignored", "other")] {
        git(
            &scratch,
            &main,
            &["worktree", "add", "-q", "-b", branch, name],
        );
    }
    init(&scratch, &main);
    let files = stdout(&codegraph(
        &scratch,
        &main,
        &["files", "--json", "-p", path_arg(&main)],
    ));
    assert!(
        files.contains("wt/src/a.ts"),
        "the fixture expects the main index to hold the worktree's files: {files}"
    );
    assert!(!files.contains("ignored/src/a.ts"), "{files}");
    let mut session = Session::direct(&scratch, &main.join("wt"), "held");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_no_notice("held worktree", &search);
    session.finish();
    let mut session = Session::direct(&scratch, &main.join("ignored"), "not-held");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_notice_first("ignored worktree", &search);
    session.finish();
}

/// A worktree `git worktree add` made in a main checkout with a `.git`
/// directory is never in the main index, ignored or not: its `.git` file
/// names a `.git/worktrees/` entry, which the scan skips whatever the
/// ignore settings. So a main checkout that does not ignore it still gives
/// the notice there, on the MCP read tools, `codegraph_status` and CLI
/// `status`, as for an ignored one; only a worktree made another way, as
/// with `--separate-git-dir` (the test above), is held and gets none. The
/// index is built once the worktree's files are on disk, so only the scan
/// keeps them out: should the scan ever index such a worktree, the fixture
/// assertion fails first.
#[test]
fn a_plain_worktree_the_main_checkout_does_not_ignore_gets_the_notice() {
    if !git_runs("a_plain_worktree_the_main_checkout_does_not_ignore_gets_the_notice") {
        return;
    }
    let scratch = Scratch::new("not-ignored");
    let main = scratch.path().join("main");
    // No `.gitignore`: nothing in the main checkout ignores `wt/`.
    repo(
        &scratch,
        &main,
        &[("src/a.ts", "export function mainOnly() { return 1; }\n")],
    );
    git(
        &scratch,
        &main,
        &["worktree", "add", "-q", "-b", "feature", "wt"],
    );
    let wt = main.join("wt");
    init(&scratch, &main);
    let files = stdout(&codegraph(
        &scratch,
        &main,
        &["files", "--json", "-p", path_arg(&main)],
    ));
    assert!(files.contains("src/a.ts"), "{files}");
    assert!(
        !files.contains("wt/src/a.ts"),
        "the scan skips a `.git/worktrees/` worktree whatever the ignore settings: {files}"
    );

    let mut session = Session::direct(&scratch, &wt, "not-ignored");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_notice_first("not-ignored worktree", &search);
    let status = session.call("codegraph_status", json!({}));
    assert!(!is_error(&status), "{status}");
    assert!(text(&status).contains(WARNING), "{status}");
    session.finish();

    let status = codegraph(&scratch, &wt, &["status", path_arg(&wt), "--json"]);
    assert!(status.status.success(), "{status:?}");
    let value: Value = serde_json::from_slice(&status.stdout).unwrap();
    let mismatch = &value["worktreeMismatch"];
    assert_eq!(mismatch["worktreeRoot"], json!(path_arg(&wt)), "{value}");
    assert_eq!(mismatch["indexRoot"], json!(path_arg(&main)), "{value}");
}

/// A submodule and an embedded clone whose files the parent index holds are
/// not worktrees of the parent: no notice (#1031, #1033), and the parent's
/// index answers for them.
#[test]
fn a_submodule_or_embedded_clone_the_parent_indexes_gets_no_notice() {
    if !git_runs("a_submodule_or_embedded_clone_the_parent_indexes_gets_no_notice") {
        return;
    }
    let scratch = Scratch::new("submodule");
    let source = scratch.path().join("sub-source");
    repo(
        &scratch,
        &source,
        &[("lib.ts", "export function fromSubmodule() { return 1; }\n")],
    );
    let parent = scratch.path().join("parent");
    repo(&scratch, &parent, &[("README.md", "# parent\n")]);
    git(
        &scratch,
        &parent,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            path_arg(&source),
            "service-a",
        ],
    );
    git(&scratch, &parent, &["commit", "-q", "-m", "add submodule"]);
    repo(
        &scratch,
        &parent.join("embedded"),
        &[("tool.ts", "export function fromEmbedded() { return 2; }\n")],
    );
    init(&scratch, &parent);
    for (cwd, query, file) in [
        (
            parent.join("service-a"),
            "fromSubmodule",
            "service-a/lib.ts",
        ),
        (parent.join("embedded"), "fromEmbedded", "embedded/tool.ts"),
    ] {
        let mut session = Session::direct(&scratch, &cwd, query);
        let search = session.call("codegraph_search", json!({ "query": query }));
        assert_no_notice(query, &search);
        assert!(text(&search).contains(file), "{search}");
        let launch = scratch.dir("launch");
        session.finish();
        let mut session = Session::direct(&scratch, &launch, "explicit");
        let explicit = session.call(
            "codegraph_search",
            json!({ "query": query, "projectPath": path_arg(&cwd) }),
        );
        assert_no_notice(query, &explicit);
        assert!(text(&explicit).contains(file), "{explicit}");
        session.finish();
    }
}

/// A session a proxy attaches to the main checkout's daemon gives the notice
/// a direct session gives: the proxy tells the daemon where it started.
#[test]
fn a_proxied_session_in_a_borrowed_worktree_says_so() {
    if !git_runs("a_proxied_session_in_a_borrowed_worktree_says_so") {
        return;
    }
    let layout = layout("proxied");
    let scratch = &layout.scratch;
    let daemon_session = |cwd: &Path, label: &str| {
        let mut command = super::walk_support::command(scratch);
        command
            .args(["serve", "--mcp"])
            .current_dir(cwd)
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "1000")
            .env("CODEGRAPH_DEBUG", "1");
        Session::start(command, scratch, label)
    };
    // Declared before the sessions, so it waits for the daemon to exit after
    // they are gone, also when an assertion fails.
    let daemon = DaemonExit(std::cell::Cell::new(None));
    // A cold session spawns the daemon and serves direct; a second one, once
    // the daemon answers, is proxied.
    let mut cold = daemon_session(&layout.main, "cold");
    daemon.0.set(Some(wait_for_daemon(&layout.main)));
    let mut proxied = daemon_session(&layout.wt, "proxied");
    let search = proxied.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert!(
        proxied.stderr().contains("attaching to existing daemon"),
        "the second session was not proxied; stderr:\n{}",
        proxied.stderr()
    );
    assert_notice_first("proxied search", &search);
    let status = proxied.call("codegraph_status", json!({}));
    assert!(text(&status).contains(WARNING), "{status}");
    proxied.finish();

    cold.finish();
    // A direct session takes the writer slot the daemon holds: it runs once
    // the daemon is gone.
    if let Some(pid) = daemon.0.get() {
        wait_for_exit(pid);
    }
    let mut direct = Session::direct(scratch, &layout.wt, "direct");
    let direct_search = direct.call("codegraph_search", json!({ "query": "mainOnly" }));
    direct.finish();
    assert_eq!(
        text(&search),
        text(&direct_search),
        "the proxied answer is the direct one"
    );
}

/// The daemon a test started, waited for on drop: it exits once its last
/// session ended, and the scratch folder it serves is removed after that.
struct DaemonExit(std::cell::Cell<Option<u32>>);

impl Drop for DaemonExit {
    fn drop(&mut self) {
        if let Some(pid) = self.0.get() {
            wait_for_exit(pid);
        }
    }
}

/// Wait for the daemon `pid` to exit once its last session ended.
fn wait_for_exit(pid: u32) {
    let deadline = Instant::now() + super::walk_support::GUARD;
    while codegraph_daemon::is_process_alive(pid) {
        if Instant::now() >= deadline {
            eprintln!("the daemon {pid} did not exit within the guard");
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Windows: VS Code and Cursor pass a lowercase drive letter, git writes the
/// one on disk. One folder either way (#2517).
#[cfg(windows)]
#[test]
fn a_worktree_spelled_with_a_lowercase_drive_letter_is_the_same_worktree() {
    if !git_runs("a_worktree_spelled_with_a_lowercase_drive_letter_is_the_same_worktree") {
        return;
    }
    let layout = layout("drive-case");
    let lower = |path: &Path| {
        let spelled = path_arg(path);
        let mut chars = spelled.chars();
        let first = chars.next().unwrap().to_ascii_lowercase();
        PathBuf::from(format!("{first}{}", chars.as_str()))
    };
    // Byte for byte: `Path` equality ignores the case of a drive letter.
    assert_ne!(
        lower(&layout.wt).as_os_str(),
        layout.wt.as_os_str(),
        "the scratch is on a drive letter"
    );
    respelled_cases(&layout, &lower);
}

/// macOS: the default volume ignores case, so another spelling names the
/// same folder.
#[cfg(target_os = "macos")]
#[test]
fn a_worktree_spelled_in_another_case_is_the_same_worktree() {
    if !git_runs("a_worktree_spelled_in_another_case_is_the_same_worktree") {
        return;
    }
    let layout = layout("case");
    let upper = |path: &Path| {
        let rest = path.strip_prefix(layout.scratch.path()).unwrap();
        let name = layout.scratch.path().file_name().unwrap().to_str().unwrap();
        layout
            .scratch
            .path()
            .with_file_name(name.to_uppercase())
            .join(rest)
    };
    if !upper(&layout.wt).is_dir() {
        eprintln!("skipped: the temporary folder's volume is case-sensitive");
        return;
    }
    respelled_cases(&layout, &upper);
}

#[cfg(any(windows, target_os = "macos"))]
fn respelled_cases(layout: &Layout, respell: &dyn Fn(&Path) -> PathBuf) {
    let scratch = &layout.scratch;
    let launch = scratch.dir("launch");
    // With no default project, then with the main checkout as the default.
    for (cwd, label) in [(launch, "no-default"), (layout.main.clone(), "in-main")] {
        let mut session = Session::direct(scratch, &cwd, label);
        let search = session.call(
            "codegraph_search",
            json!({ "query": "mainOnly", "projectPath": path_arg(&respell(&layout.wt)) }),
        );
        assert_notice_first(label, &search);
        assert!(text(&search).contains("src/a.ts"), "{search}");
        let status = session.call(
            "codegraph_status",
            json!({ "projectPath": path_arg(&respell(&layout.wt)) }),
        );
        assert!(text(&status).contains(WARNING), "{label}: {status}");
        // The repository of its own the main checkout ignores is still refused.
        let embedded = session.call(
            "codegraph_search",
            json!({ "query": "mainOnly", "projectPath": path_arg(&respell(&layout.embedded)) }),
        );
        assert!(is_error(&embedded), "{label}: {embedded}");
        assert!(
            text(&embedded).contains("its own git repository"),
            "{label}: {embedded}"
        );
        session.finish();
    }
    // A session started in the respelled worktree.
    let mut session = Session::direct(scratch, &respell(&layout.wt), "respelled-session");
    let search = session.call("codegraph_search", json!({ "query": "mainOnly" }));
    assert_notice_first("respelled session", &search);
    session.finish();
}
