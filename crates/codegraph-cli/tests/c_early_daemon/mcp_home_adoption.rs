//! A session launched at `$HOME` serves the project its client names, for the
//! rest of the session.
//!
//! At `$HOME` the server starts no daemon, watcher or catch-up. The loop that
//! answers there adopts an indexed project the client names, by `rootUri` in
//! `initialize` or in its answer to `roots/list`, and hands the session to a
//! server for that project, in this process or through the project's daemon.
//! That server waited for an `initialize` of its own, which a client sends
//! only once: it read `notifications/initialized` or the next request instead
//! and ended the session after the `initialize` reply ("expect initialized
//! request"), with no tool call answered.
//!
//! In every case `tools/list` and `codegraph_search` are answered after the
//! adoption, the session keeps running, and `initialize` is answered once.
//! The `rootUri` case runs with `CODEGRAPH_NO_DAEMON=1` and through the
//! project's running daemon; the `roots/list` case, where
//! `notifications/initialized` arrives before the adoption, runs with
//! `CODEGRAPH_NO_DAEMON=1`. `$HOME` is private.

use std::path::Path;

use serde_json::{Value, json};

use crate::session_harness::{
    ProjectDaemon, Scratch, Session, command, daemon_pid, indexed_mini, initialize_params,
};

/// `serve --mcp` started the way an IDE starts it at `$HOME`: cwd `$HOME`, no
/// `--path`.
fn session_at_home(scratch: &Scratch, home: &Path, no_daemon: bool, label: &str) -> Session {
    let mut command = command(scratch);
    command
        .args(["serve", "--mcp"])
        .current_dir(home)
        .env("HOME", home)
        .env("RUST_LOG", "codegraph=debug");
    if no_daemon {
        command.env("CODEGRAPH_NO_DAEMON", "1");
    }
    Session::start(command, scratch, label)
}

fn file_uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// After the adoption: `tools/list` (id 2) and a search (id 3) are answered,
/// the session still runs, and `initialize` was answered once.
fn serves_the_adopted_project(session: &mut Session) {
    session.request(2, "tools/list", json!({}));
    let tools = session.reply(2);
    assert!(
        tools["result"]["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "tools/list after the adoption got no tool list: {tools}\nstderr:\n{}",
        session.stderr()
    );
    let reply = session.call(3, "codegraph_search", Some(json!({ "query": "add" })));
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        reply["result"]["isError"] != json!(true) && text.contains("src/math.ts"),
        "the search did not answer from the adopted project: {reply}\nstderr:\n{}",
        session.stderr()
    );
    assert!(session.running(), "stderr:\n{}", session.stderr());
    assert_eq!(
        session.replies_to(1),
        1,
        "initialize must be answered exactly once"
    );
}

fn initialize_naming(project: &Path) -> Value {
    let mut params = initialize_params("home-adoption");
    params["rootUri"] = json!(file_uri(project));
    params
}

#[test]
fn a_root_uri_project_is_served_after_initialize_without_a_daemon() {
    let scratch = Scratch::new("home-rooturi-direct");
    let home = scratch.dir("home");
    let project = indexed_mini(&scratch, "project");
    let mut session = session_at_home(&scratch, &home, true, "session");
    session.request(1, "initialize", initialize_naming(&project));
    session.reply(1);
    session.notify("notifications/initialized");
    serves_the_adopted_project(&mut session);
    assert!(session.finish().success());
}

#[test]
fn a_root_uri_project_is_served_after_initialize_through_its_daemon() {
    let scratch = Scratch::new("home-rooturi-daemon");
    let home = scratch.dir("home");
    let project = indexed_mini(&scratch, "project");
    // Running before the session starts, so the session attaches to it. A
    // daemon the session spawned itself may not accept yet when the session
    // stops waiting for it, and the session then serves the project in its
    // own process, where every check below would pass without the proxy.
    let daemon = ProjectDaemon::start(&project, &scratch);
    let mut session = session_at_home(&scratch, &home, false, "session");
    session.also_show(scratch.path().join("daemon.log"));
    session.request(1, "initialize", initialize_naming(&project));
    session.reply(1);
    session.notify("notifications/initialized");
    serves_the_adopted_project(&mut session);
    let stderr = session.stderr();
    assert!(
        stderr.contains("adopted-root: attaching to existing daemon")
            && !stderr.contains("serving direct"),
        "the adopted session was not proxied to the daemon:\n{stderr}"
    );
    assert_eq!(
        daemon_pid(&project),
        Some(daemon.pid()),
        "another daemon took over the project; stderr:\n{stderr}"
    );
    assert!(session.finish().success());
}

#[test]
fn a_roots_list_project_is_served_after_initialized_without_a_daemon() {
    let scratch = Scratch::new("home-roots-direct");
    let home = scratch.dir("home");
    let project = indexed_mini(&scratch, "project");
    let mut session = session_at_home(&scratch, &home, true, "session");
    let mut params = initialize_params("home-adoption");
    params["capabilities"] = json!({ "roots": { "listChanged": true } });
    session.request(1, "initialize", params);
    session.reply(1);
    session.notify("notifications/initialized");
    let roots = session.server_request("roots/list");
    session.send(&json!({
        "jsonrpc": "2.0",
        "id": roots["id"],
        "result": { "roots": [{ "uri": file_uri(&project), "name": "project" }] }
    }));
    serves_the_adopted_project(&mut session);
    assert!(session.finish().success());
}
