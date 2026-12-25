//! A server started with `--path` answers a `projectPath` only when it names
//! the project that server answers for: the folder itself, a folder or file
//! inside it, its name alone, or `.`. A `projectPath` naming another project,
//! indexed or not, a nested project with its own index included, gets one
//! `isError` result whose text depends only on the server's project and the
//! path as given, so it never says whether the other folder has an index, and
//! nothing is started for that folder.
//!
//! Every entry a `--path` session can take is driven through the real binary:
//! a direct stdio session, a session proxied to the shared daemon, a
//! streamable-HTTP server, and the hand-rolled server a session at the home
//! directory starts in, before and after it adopts the workspace root its
//! client reports, and when the client opens the 2026-07-28 lifecycle instead.
//! A server without `--path` still reaches any indexed project.
#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long one request may wait for its reply.
const REPLY_WITHIN: Duration = Duration::from_secs(60);

/// How long a daemon may take to come up and publish its record.
const DAEMON_WITHIN: Duration = Duration::from_secs(30);

/// What every refusal of a `--path` server starts with.
const PINNED_REFUSAL: &str = "Error: This server was started with --path";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A scratch tree: `home/` is the sessions' `$HOME`, `work/` holds projects
/// outside it. Daemons of the projects it indexed are stopped on drop.
struct Scratch {
    base: PathBuf,
    projects: RefCell<Vec<PathBuf>>,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-pinned-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for dir in ["home", "work", "other-home"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        Self {
            base,
            projects: RefCell::new(Vec::new()),
        }
    }

    fn home(&self) -> PathBuf {
        self.base.join("home")
    }

    fn work(&self) -> PathBuf {
        self.base.join("work")
    }

    /// A `codegraph` command in `cwd` with this scratch's `$HOME`, its own
    /// registries, and a daemon that exits soon once idle.
    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(bin());
        command
            .current_dir(cwd)
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_NO_DAEMON")
            .env_remove("CODEGRAPH_NO_WATCH")
            .env_remove("CODEGRAPH_DAEMON_INTERNAL")
            .env_remove("CODEGRAPH_MCP_AUTO_INIT")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS", "3000")
            .env("CODEGRAPH_DAEMON_RETRY_MS", "200")
            .env("CODEGRAPH_DAEMON_RETRY_MAX_MS", "1000")
            .stdin(Stdio::null());
        command
    }

    /// `dir` with one source file defining `symbol`, indexed. `home` is the
    /// `$HOME` the index is built under, so the scratch home itself can be
    /// indexed as an ordinary folder.
    fn indexed_under(&self, dir: &Path, symbol: &str, home: &Path) -> PathBuf {
        write_source(dir, symbol);
        let output = self
            .command(&self.base)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .arg("init")
            .arg(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("run codegraph init");
        assert!(
            output.status.success(),
            "init {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        self.projects.borrow_mut().push(dir.to_path_buf());
        dir.to_path_buf()
    }

    fn indexed(&self, dir: &Path, symbol: &str) -> PathBuf {
        self.indexed_under(dir, symbol, &self.home())
    }

    fn log(&self, label: &str) -> PathBuf {
        self.base.join(format!("{label}.stderr"))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        for project in self.projects.borrow().iter() {
            stop_daemon(project);
        }
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// `dir/src/<symbol>.ts`, defining `symbol`.
fn write_source(dir: &Path, symbol: &str) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src").join(format!("{symbol}.ts")),
        format!("export function {symbol}(): number {{\n  return 1;\n}}\n"),
    )
    .unwrap();
}

/// A folder with a source file and no index.
fn plain_folder(dir: &Path) -> PathBuf {
    write_source(dir, "plainmark");
    dir.to_path_buf()
}

fn text_of(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 test path")
}

/// The pid of the live daemon `root`'s record names, if any.
fn live_daemon(root: &Path) -> Option<u32> {
    let pid_path = codegraph_daemon::daemon_pid_path(root).ok()?;
    codegraph_daemon::read_pid_record(&pid_path)
        .live_owner()
        .map(|info| info.pid)
}

/// Whether `root` has a daemon record at all.
fn has_daemon_record(root: &Path) -> bool {
    codegraph_daemon::daemon_pid_path(root).is_ok_and(|path| path.exists())
}

fn stop_daemon(root: &Path) {
    let Ok(paths) = codegraph_core::IndexPaths::resolve(root, None) else {
        return;
    };
    let _ = codegraph_daemon::request_daemon_shutdown(root, paths.project_identity());
    if let Some(pid) = live_daemon(root) {
        codegraph_daemon::terminate_pid(pid);
    }
}

fn wait_until(within: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One `serve --mcp` process: requests in, replies by id out, every wait
/// bounded. Its stderr goes to a file.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    replies: Receiver<Value>,
    stderr_log: PathBuf,
    next_id: i64,
    /// Every request carries the 2026-07-28 `_meta`.
    inline: bool,
}

impl Session {
    fn start(mut command: Command, stderr_log: PathBuf) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&stderr_log).expect("create the stderr log"))
            .spawn()
            .expect("spawn serve --mcp");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            replies,
            stderr_log,
            next_id: 1,
            inline: false,
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_log).unwrap_or_default()
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("open stdin");
        writeln!(stdin, "{message}").expect("write to the session");
        stdin.flush().expect("flush to the session");
    }

    /// The next message from the session, a request it sends included.
    fn next_message(&mut self, what: &str) -> Value {
        match self.replies.recv_timeout(REPLY_WITHIN) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => panic!(
                "no message for {what} within {REPLY_WITHIN:?}; stderr:\n{}",
                self.stderr()
            ),
            Err(RecvTimeoutError::Disconnected) => {
                panic!(
                    "the session closed before {what}; stderr:\n{}",
                    self.stderr()
                )
            }
        }
    }

    fn request(&mut self, method: &str, mut params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        if self.inline {
            params["_meta"] = meta();
        }
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let message = self.next_message(method);
            if message.get("method").is_none() && message["id"] == json!(id) {
                return message;
            }
        }
    }

    /// `initialize` with `extra` merged into its params, then `initialized`.
    fn initialize(&mut self, extra: Value) -> Value {
        let mut params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "rmcp-pinned-path", "version": "0" }
        });
        if let (Some(params), Value::Object(extra)) = (params.as_object_mut(), extra) {
            params.extend(extra);
        }
        let reply = self.request("initialize", params);
        assert!(
            reply.get("result").is_some(),
            "initialize: {reply}\nstderr:\n{}",
            self.stderr()
        );
        self.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        reply
    }

    /// `server/discover`, which opens the 2026-07-28 lifecycle: every later
    /// request names its protocol version in `_meta`.
    fn discover(&mut self) {
        self.inline = true;
        let reply = self.request("server/discover", json!({}));
        assert!(
            reply.get("result").is_some(),
            "server/discover: {reply}\nstderr:\n{}",
            self.stderr()
        );
    }

    /// The result of one `codegraph_search` for `query`, naming
    /// `project_path` when given.
    fn search(&mut self, query: &str, project_path: Option<&str>) -> Value {
        let mut arguments = json!({ "query": query });
        if let Some(raw) = project_path {
            arguments["projectPath"] = json!(raw);
        }
        let reply = self.request(
            "tools/call",
            json!({ "name": "codegraph_search", "arguments": arguments }),
        );
        match reply.get("result") {
            Some(result) => result.clone(),
            None => panic!(
                "tools/call got no result: {reply}\nstderr:\n{}",
                self.stderr()
            ),
        }
    }

    fn close(mut self) -> String {
        drop(self.stdin.take());
        let exited = wait_until(Duration::from_secs(15), || {
            matches!(self.child.try_wait(), Ok(Some(_)))
        });
        if !exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.stderr()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "rmcp-pinned-path", "version": "0" }
    })
}

fn result_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn is_error(result: &Value) -> bool {
    result["isError"] == json!(true)
}

/// `text` with the path as given, as the refusal quotes it, replaced.
fn without_raw(text: &str, raw: &str) -> String {
    text.replace(&format!("{raw:?}"), "<raw>")
}

/// Check that each `(raw, result)` is the `--path` refusal, the same text for
/// all once the quoted path is taken out, and that it says `says`.
fn refused_alike(entry: &str, replies: &[(String, Value)], says: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut first: Option<(String, String)> = None;
    for (raw, result) in replies {
        let text = result_text(result);
        if !is_error(result) || !text.starts_with(PINNED_REFUSAL) || !text.contains(says) {
            problems.push(format!(
                "{entry}: projectPath {raw:?} was not refused with the --path refusal \
                 naming {says:?}:\n{result}"
            ));
            continue;
        }
        let general = without_raw(&text, raw);
        match &first {
            None => first = Some((raw.clone(), general)),
            Some((first_raw, first_text)) if *first_text != general => problems.push(format!(
                "{entry}: projectPath {raw:?} got another text than {first_raw:?}:\n\
                 {general}\n---\n{first_text}"
            )),
            Some(_) => {}
        }
    }
    problems
}

/// Every problem with `session` answering `raws` as refusals naming `says`.
fn check_refusals(entry: &str, session: &mut Session, raws: &[String], says: &str) -> Vec<String> {
    let replies: Vec<(String, Value)> = raws
        .iter()
        .map(|raw| (raw.clone(), session.search("othermark", Some(raw))))
        .collect();
    refused_alike(entry, &replies, says)
}

#[track_caller]
fn assert_no_problems(problems: &[String]) {
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// A pinned project, `work/alpha`, with a nested project of its own, and the
/// projects beside it.
struct Layout {
    pinned: PathBuf,
    nested: PathBuf,
    other: PathBuf,
    plain: PathBuf,
}

impl Layout {
    fn new(scratch: &Scratch) -> Self {
        let pinned = scratch.indexed(&scratch.work().join("alpha"), "alphamark");
        let nested = scratch.indexed(&pinned.join("nested"), "nestedmark");
        let other = scratch.indexed(&scratch.work().join("other"), "othermark");
        let plain = plain_folder(&scratch.work().join("plain"));
        Self {
            pinned,
            nested,
            other,
            plain,
        }
    }

    /// The `projectPath`s that name another project than the pinned one:
    /// an indexed one, an unindexed folder, a relative path out of the
    /// project, one ending in the project's own name, and the nested project.
    fn outside(&self) -> Vec<String> {
        vec![
            text_of(&self.other).to_string(),
            text_of(&self.plain).to_string(),
            "../other".to_string(),
            "../x/alpha".to_string(),
            text_of(&self.nested).to_string(),
        ]
    }

    fn serve(&self, scratch: &Scratch) -> Command {
        let mut command = scratch.command(&self.pinned);
        command.args([
            "serve",
            "--mcp",
            "--no-watch",
            "--path",
            text_of(&self.pinned),
        ]);
        command
    }
}

#[test]
fn a_direct_stdio_session_answers_only_for_its_project() {
    let scratch = Scratch::new("direct");
    let layout = Layout::new(&scratch);
    let mut command = layout.serve(&scratch);
    command.env("CODEGRAPH_NO_DAEMON", "1");
    let mut session = Session::start(command, scratch.log("direct"));
    session.initialize(json!({}));

    let mut problems = check_refusals(
        "direct stdio",
        &mut session,
        &layout.outside(),
        &format!("answers only for {}", layout.pinned.display()),
    );
    // The refusal quotes at most 200 characters of the path.
    let long = format!("/{}", "z".repeat(299));
    let result = session.search("othermark", Some(&long));
    let text = result_text(&result);
    if !is_error(&result)
        || !text.starts_with(PINNED_REFUSAL)
        || text.contains(&long[..201])
        || !text.contains(&format!("{:?}…", &long[..200]))
    {
        problems.push(format!(
            "direct stdio: a 300-character projectPath was not refused with its first 200 \
             characters quoted:\n{text}"
        ));
    }
    session.close();
    assert_no_problems(&problems);
}

#[test]
fn a_session_proxied_to_the_shared_daemon_answers_only_for_its_project() {
    let scratch = Scratch::new("proxy");
    let layout = Layout::new(&scratch);
    // A first session starts the project's daemon; the second one attaches.
    let mut first = Session::start(layout.serve(&scratch), scratch.log("proxy-first"));
    first.initialize(json!({}));
    assert!(
        wait_until(DAEMON_WITHIN, || live_daemon(&layout.pinned).is_some()),
        "no daemon came up for {}; stderr:\n{}",
        layout.pinned.display(),
        first.stderr()
    );
    let mut command = layout.serve(&scratch);
    command.env("CODEGRAPH_DEBUG", "1");
    let mut session = Session::start(command, scratch.log("proxy-second"));
    session.initialize(json!({}));

    let mut problems = check_refusals(
        "daemon proxy",
        &mut session,
        &layout.outside(),
        &format!("answers only for {}", layout.pinned.display()),
    );
    let stderr = session.close();
    first.close();
    if !stderr.contains("attaching to existing daemon (warm)")
        || stderr.contains("falling back to direct")
    {
        problems.push(format!(
            "daemon proxy: the session was not proxied to the daemon:\n{stderr}"
        ));
    }
    for refused in [&layout.other, &layout.nested] {
        if has_daemon_record(refused) {
            problems.push(format!(
                "daemon proxy: a daemon record exists for {} after its calls were refused",
                refused.display()
            ));
        }
    }
    assert_no_problems(&problems);
}

/// A raw HTTP/1.1 POST of `body` to `/mcp` on `addr`; the response body.
fn http_post(addr: &str, body: &str) -> std::io::Result<String> {
    let sockaddr = addr.to_socket_addrs()?.next().expect("resolve addr");
    let mut stream = TcpStream::connect_timeout(&sockaddr, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(REPLY_WITHIN))?;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
         Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    Ok(response)
}

/// The JSON-RPC message in an HTTP response.
fn http_json(response: &str) -> Option<Value> {
    let body = &response[response.find("\r\n\r\n")? + 4..];
    let start = body.find('{')?;
    let end = body.rfind('}')?;
    serde_json::from_str(&body[start..=end]).ok()
}

fn http_search(addr: &str, query: &str, project_path: &str) -> Value {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "codegraph_search",
            "arguments": { "query": query, "projectPath": project_path }
        }
    });
    let response = http_post(addr, &body.to_string()).expect("POST tools/call");
    http_json(&response)
        .and_then(|message| message.get("result").cloned())
        .unwrap_or_else(|| panic!("no tools/call result in:\n{response}"))
}

#[test]
fn a_pinned_http_server_answers_only_for_its_project() {
    let scratch = Scratch::new("http");
    let layout = Layout::new(&scratch);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let mut server = scratch
        .command(&layout.pinned)
        .args(["serve", "--http", "--path", text_of(&layout.pinned)])
        .args(["--http-addr", &addr])
        .env("CODEGRAPH_NO_DAEMON", "1")
        .stdout(Stdio::null())
        .stderr(fs::File::create(scratch.log("http")).unwrap())
        .spawn()
        .expect("spawn serve --http");
    let initialize = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": { "name": "rmcp-pinned-path", "version": "0" }
        }
    })
    .to_string();
    let reachable = wait_until(Duration::from_secs(20), || {
        http_post(&addr, &initialize).is_ok_and(|response| response.contains("\"result\""))
    });
    let replies: Vec<(String, Value)> = if reachable {
        layout
            .outside()
            .into_iter()
            .map(|raw| {
                let result = http_search(&addr, "othermark", &raw);
                (raw, result)
            })
            .collect()
    } else {
        Vec::new()
    };
    let _ = server.kill();
    let _ = server.wait();
    assert!(
        reachable,
        "serve --http never answered; stderr:\n{}",
        fs::read_to_string(scratch.log("http")).unwrap_or_default()
    );
    assert_no_problems(&refused_alike(
        "streamable HTTP",
        &replies,
        &format!("answers only for {}", layout.pinned.display()),
    ));
}

/// `serve --mcp --path <home>` from `cwd`, where the home directory makes it
/// the hand-rolled server, with no daemon when `direct`.
fn home_session(scratch: &Scratch, cwd: &Path, direct: bool, label: &str) -> Session {
    let mut command = scratch.command(cwd);
    command.args([
        "serve",
        "--mcp",
        "--no-watch",
        "--path",
        text_of(&scratch.home()),
    ]);
    if direct {
        command.env("CODEGRAPH_NO_DAEMON", "1");
    } else {
        command.env("CODEGRAPH_DEBUG", "1");
    }
    Session::start(command, scratch.log(label))
}

#[track_caller]
fn assert_took_the_home_branch(stderr: &str) {
    assert!(
        stderr.contains("home directory"),
        "the session did not start as a home-directory session:\n{stderr}"
    );
}

/// The hand-rolled server of a session at an indexed home directory, its
/// process started in another folder: a relative `projectPath` is read
/// against the home directory, and another project is refused.
#[test]
fn the_hand_rolled_server_answers_only_for_its_project() {
    let scratch = Scratch::new("hand-rolled");
    let home = scratch.home();
    // Indexed under another `$HOME`, where it is an ordinary folder.
    scratch.indexed_under(&home, "homemark", &scratch.base.join("other-home"));
    plain_folder(&home.join("sub"));
    let nested = scratch.indexed(&home.join("nested"), "nestedmark");
    let other = scratch.indexed(&scratch.base.join("other"), "othermark");
    let plain = plain_folder(&scratch.base.join("plain"));
    let cwd = scratch.base.join("cwd").join("deep");
    fs::create_dir_all(&cwd).unwrap();

    // With no daemon: a call naming a `projectPath` would otherwise ask for
    // that project's live services, which the home directory never gets.
    let mut session = home_session(&scratch, &cwd, true, "hand-rolled-direct");
    session.initialize(json!({}));
    let mut problems = Vec::new();
    let sub = session.search("homemark", Some("sub"));
    if is_error(&sub) || !result_text(&sub).contains("homemark.ts") {
        problems.push(format!(
            "hand-rolled: the relative projectPath \"sub\" was not answered by the home \
             project:\n{sub}"
        ));
    }
    assert_took_the_home_branch(&session.close());

    // With the shared daemon allowed, so a call that got through would start
    // the other project's daemon.
    let mut session = home_session(&scratch, &cwd, false, "hand-rolled");
    session.initialize(json!({}));
    problems.extend(check_refusals(
        "hand-rolled",
        &mut session,
        &[
            text_of(&other).to_string(),
            text_of(&plain).to_string(),
            "../other".to_string(),
            "../x/home".to_string(),
            text_of(&nested).to_string(),
        ],
        &format!("answers only for {}", home.display()),
    ));
    let stderr = session.close();
    assert_took_the_home_branch(&stderr);
    for refused in [&other, &nested] {
        if has_daemon_record(refused) {
            problems.push(format!(
                "hand-rolled: a daemon record exists for {} after its calls were refused",
                refused.display()
            ));
        }
    }
    assert_no_problems(&problems);
}

/// A home directory with no index, the indexed workspace root `r` a client
/// reports below it, and an unindexed folder and an indexed project beside
/// that root.
struct HomeLayout {
    root: PathBuf,
    beside_plain: PathBuf,
    beside_indexed: PathBuf,
}

impl HomeLayout {
    fn new(scratch: &Scratch) -> Self {
        let home = scratch.home();
        Self {
            root: scratch.indexed(&home.join("r"), "rootmark"),
            beside_plain: plain_folder(&home.join("u")),
            beside_indexed: scratch.indexed(&home.join("o"), "othermark"),
        }
    }

    fn beside(&self) -> Vec<String> {
        vec![
            text_of(&self.beside_plain).to_string(),
            text_of(&self.beside_indexed).to_string(),
        ]
    }

    fn root_uri(&self) -> Value {
        json!(format!("file://{}", self.root.display()))
    }
}

/// A session at the home directory that adopts the workspace root its client
/// reports answers only for that root afterwards, `serve`d in this process or
/// through that root's daemon.
fn adopted_root_is_the_only_project(direct: bool) {
    let label = if direct {
        "adopted-direct"
    } else {
        "adopted-proxy"
    };
    let scratch = Scratch::new(label);
    let layout = HomeLayout::new(&scratch);
    let mut session = home_session(&scratch, &scratch.base, direct, label);
    session.initialize(json!({ "rootUri": layout.root_uri() }));
    let mut problems = Vec::new();
    let own = session.search("rootmark", None);
    if is_error(&own) || !result_text(&own).contains("rootmark.ts") {
        problems.push(format!(
            "{label}: a call without projectPath was not answered by the adopted root:\n{own}"
        ));
    }
    problems.extend(check_refusals(
        label,
        &mut session,
        &layout.beside(),
        &format!("answers only for {}", layout.root.display()),
    ));
    let stderr = session.close();
    assert_took_the_home_branch(&stderr);
    if !direct {
        if !stderr.contains("adopted-root: spawned new daemon") || stderr.contains("serving direct")
        {
            problems.push(format!(
                "{label}: the session was not proxied to the adopted root's daemon:\n{stderr}"
            ));
        }
        if has_daemon_record(&layout.beside_indexed) {
            problems.push(format!(
                "{label}: a daemon record exists for {} after its calls were refused",
                layout.beside_indexed.display()
            ));
        }
    }
    assert_no_problems(&problems);
}

#[test]
fn an_adopted_root_served_in_process_is_the_only_project() {
    adopted_root_is_the_only_project(true);
}

#[test]
fn an_adopted_root_served_by_its_daemon_is_the_only_project() {
    adopted_root_is_the_only_project(false);
}

/// The 2026-07-28 lifecycle adopts no root: a session at an unindexed home
/// directory has no project to answer for, and refuses every `projectPath`
/// below the home directory alike.
#[test]
fn an_inline_session_at_home_keeps_the_pin() {
    let scratch = Scratch::new("inline");
    let layout = HomeLayout::new(&scratch);
    let mut session = home_session(&scratch, &scratch.base, true, "inline");
    session.discover();
    let problems = check_refusals(
        "inline",
        &mut session,
        &layout.beside(),
        &format!(
            "started with --path {} and has no project to answer for",
            scratch.home().display()
        ),
    );
    let stderr = session.close();
    assert_took_the_home_branch(&stderr);
    assert_no_problems(&problems);
}

/// `--path` names a workspace holding one indexed project, which the session
/// adopts: another folder of the workspace and a project outside it are
/// refused alike.
#[test]
fn a_workspace_with_one_project_answers_only_for_that_project() {
    let scratch = Scratch::new("one-child");
    let workspace = scratch.work().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("pnpm-workspace.yaml"), "packages: []\n").unwrap();
    let child = scratch.indexed(&workspace.join("one"), "onemark");
    let beside = plain_folder(&workspace.join("plain"));
    let far = scratch.indexed(&scratch.work().join("far"), "othermark");

    let mut command = scratch.command(&workspace);
    command
        .args([
            "serve",
            "--mcp",
            "--no-watch",
            "--path",
            text_of(&workspace),
        ])
        .env("CODEGRAPH_NO_DAEMON", "1");
    let mut session = Session::start(command, scratch.log("one-child"));
    session.initialize(json!({}));
    let mut problems = Vec::new();
    let own = session.search("onemark", None);
    if is_error(&own) || !result_text(&own).contains("onemark.ts") {
        problems.push(format!(
            "one child: a call without projectPath was not answered by the child:\n{own}"
        ));
    }
    problems.extend(check_refusals(
        "one child",
        &mut session,
        &[text_of(&beside).to_string(), text_of(&far).to_string()],
        &format!("answers only for {}", child.display()),
    ));
    session.close();
    assert_no_problems(&problems);
}

/// `--path` names a workspace holding two indexed projects: the session has
/// no project to answer for, lists `projectPath` as optional, and does not
/// tell the agent to pass one.
#[test]
fn a_workspace_with_several_projects_answers_no_project_path() {
    let scratch = Scratch::new("two-children");
    let workspace = scratch.work().join("ws");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(workspace.join("pnpm-workspace.yaml"), "packages: []\n").unwrap();
    let first = scratch.indexed(&workspace.join("a"), "amark");
    scratch.indexed(&workspace.join("b"), "bmark");

    let mut command = scratch.command(&workspace);
    command
        .args([
            "serve",
            "--mcp",
            "--no-watch",
            "--path",
            text_of(&workspace),
        ])
        .env("CODEGRAPH_NO_DAEMON", "1");
    let mut session = Session::start(command, scratch.log("two-children"));
    session.initialize(json!({}));
    let mut problems = Vec::new();

    let listed = session.request("tools/list", json!({}));
    let search_tool = listed["result"]["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == "codegraph_search"))
        .cloned()
        .unwrap_or(Value::Null);
    let required = &search_tool["inputSchema"]["required"];
    if search_tool.is_null()
        || required
            .as_array()
            .is_some_and(|names| names.contains(&json!("projectPath")))
    {
        problems.push(format!(
            "two children: tools/list lists projectPath as required:\n{search_tool}"
        ));
    }

    let bare = session.search("amark", None);
    let text = result_text(&bare);
    if is_error(&bare)
        || !text.contains("a, b")
        || !text
            .contains("This server was started with --path, so it answers no projectPath either")
        || text.contains("Pass one as `projectPath`")
        || text.contains("Pass a `projectPath`")
    {
        problems.push(format!(
            "two children: a call without projectPath did not say the server answers no \
             projectPath:\n{bare}"
        ));
    }
    problems.extend(check_refusals(
        "two children",
        &mut session,
        &[text_of(&first).to_string()],
        &format!(
            "started with --path {} and has no project to answer for",
            workspace.display()
        ),
    ));
    // The workspace itself gets the not-indexed answer listing the
    // projects below it.
    let itself = session.search("amark", Some(text_of(&workspace)));
    let text = result_text(&itself);
    if !is_error(&itself)
        || !text.starts_with("Error: No indexed project found for projectPath")
        || !text.contains("a, b")
        || !text
            .contains("This server was started with --path, so it answers no projectPath either")
        || text.contains("Pass ")
    {
        problems.push(format!(
            "two children: projectPath naming the workspace did not get the not-indexed \
             answer listing its projects:\n{itself}"
        ));
    }
    let stderr = session.close();
    if stderr.contains("Pass `projectPath` per call")
        || !stderr
            .contains("This server was started with --path, so it answers no projectPath either")
    {
        problems.push(format!(
            "two children: stderr still tells the agent to pass projectPath:\n{stderr}"
        ));
    }
    assert_no_problems(&problems);
}

/// The consent sentence every not-indexed answer ends with (`roots.rs`).
const ASK_BEFORE_INIT: &str = "If the project has no CodeGraph index yet, tell the user so, offer to run `codegraph init .` in the project directory, and do not run it without the user's consent.";

/// What a session with no project at all says, which a session whose one
/// project has no index yet must not say: it was started for that project.
const NO_PROJECT_ADVICE: [&str; 3] = [
    "start it in one project's folder",
    "Start a server for that project",
    "has no project to answer for",
];

/// Every problem with `text`, the answer to `what`, saying what only a
/// session with no project says.
fn no_project_advice(what: &str, text: &str) -> Vec<String> {
    NO_PROJECT_ADVICE
        .iter()
        .filter(|advice| text.contains(*advice))
        .map(|advice| format!("{what} says {advice:?}, as if the server had no project:\n{text}"))
        .collect()
}

/// `--path` names a project folder, the root of a git checkout, with no index
/// yet: the session answers for that folder alone. A call without
/// `projectPath`, or naming the folder itself (as `.` and the empty path do
/// too), gets the not-indexed answer and its consent sentence, and with
/// automatic initialization on builds the index; a folder below it and
/// another project, indexed or not, are refused alike, and nothing is built
/// for them.
#[test]
fn an_unindexed_project_folder_answers_for_itself() {
    let scratch = Scratch::new("unindexed");
    let project = scratch.work().join("newproj");
    write_source(&project, "newmark");
    let git = project.join(".git");
    fs::create_dir_all(git.join("objects")).unwrap();
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    scratch.projects.borrow_mut().push(project.clone());
    let other = scratch.indexed(&scratch.work().join("other"), "othermark");
    let plain = plain_folder(&scratch.work().join("plain"));
    let outside = [
        text_of(&project.join("src")).to_string(),
        text_of(&other).to_string(),
        text_of(&plain).to_string(),
        "../other".to_string(),
    ];
    let says = format!("answers only for {}", project.display());
    let serve = |auto_init: bool| {
        let mut command = scratch.command(&project);
        command
            .args(["serve", "--mcp", "--no-watch", "--path", text_of(&project)])
            .env("CODEGRAPH_NO_DAEMON", "1");
        if auto_init {
            command
                .env("CODEGRAPH_MCP_AUTO_INIT", "1")
                .env("CODEGRAPH_MCP_AUTO_INIT_WAIT_MS", "30000");
        }
        command
    };
    let mut problems = Vec::new();

    // Automatic initialization off: the not-indexed answers.
    let mut session = Session::start(serve(false), scratch.log("unindexed"));
    session.initialize(json!({}));
    let bare = session.search("newmark", None);
    let text = result_text(&bare);
    if is_error(&bare) || !text.contains(ASK_BEFORE_INIT) || text.contains("Pass a `projectPath`") {
        problems.push(format!(
            "unindexed: a call without projectPath did not get the not-indexed answer with \
             its consent sentence:\n{bare}"
        ));
    }
    problems.extend(no_project_advice(
        "unindexed: a call without projectPath",
        &text,
    ));
    for raw in [text_of(&project), ".", ""] {
        let result = session.search("newmark", Some(raw));
        let text = result_text(&result);
        if !is_error(&result)
            || !text.starts_with("Error: No indexed project found for projectPath")
            || !text.contains(ASK_BEFORE_INIT)
        {
            problems.push(format!(
                "unindexed: projectPath {raw:?}, the --path folder, did not get the \
                 not-indexed answer with its consent sentence:\n{result}"
            ));
        }
        problems.extend(no_project_advice(
            &format!("unindexed: projectPath {raw:?}"),
            &text,
        ));
    }
    let replies: Vec<(String, Value)> = outside
        .iter()
        .map(|raw| (raw.clone(), session.search("othermark", Some(raw))))
        .collect();
    problems.extend(refused_alike("unindexed", &replies, &says));
    if let Some((raw, result)) = replies.first() {
        problems.extend(no_project_advice(
            &format!("unindexed: the refusal of {raw:?}"),
            &result_text(result),
        ));
    }
    session.close();
    for folder in [&project, &plain] {
        if folder.join(".codegraph").exists() {
            problems.push(format!(
                "unindexed: an index was made in {} with automatic initialization off",
                folder.display()
            ));
        }
    }

    // Automatic initialization on: another folder is refused and builds
    // nothing; the --path folder named as projectPath is built and answered.
    let mut session = Session::start(serve(true), scratch.log("unindexed-auto"));
    session.initialize(json!({}));
    problems.extend(check_refusals(
        "unindexed, automatic initialization on",
        &mut session,
        &outside,
        &says,
    ));
    if plain.join(".codegraph").exists() {
        problems.push(format!(
            "unindexed: refusing {} built an index there",
            plain.display()
        ));
    }
    let built = session.search("newmark", Some(text_of(&project)));
    if is_error(&built) || !result_text(&built).contains("newmark") {
        problems.push(format!(
            "unindexed: projectPath naming the --path folder did not build its index and \
             answer from it with automatic initialization on:\n{built}\nstderr:\n{}",
            session.stderr()
        ));
    }
    if !project.join(".codegraph").is_dir() {
        problems.push(format!(
            "unindexed: no index was built in {}",
            project.display()
        ));
    }
    session.close();
    assert_no_problems(&problems);
}

/// Positive control: the pinned project answers for itself however a call
/// names it, and a server without `--path` still reaches another project.
#[test]
fn the_pinned_project_still_answers_for_its_own_paths() {
    let scratch = Scratch::new("own-paths");
    let layout = Layout::new(&scratch);
    let mut command = layout.serve(&scratch);
    command.env("CODEGRAPH_NO_DAEMON", "1");
    let mut session = Session::start(command, scratch.log("own-paths"));
    session.initialize(json!({}));
    let mut problems = Vec::new();
    for raw in [
        text_of(&layout.pinned).to_string(),
        text_of(&layout.pinned.join("src")).to_string(),
        text_of(&layout.pinned.join("src").join("alphamark.ts")).to_string(),
        "alpha".to_string(),
        ".".to_string(),
        "src".to_string(),
    ] {
        let result = session.search("alphamark", Some(&raw));
        if is_error(&result) || !result_text(&result).contains("alphamark.ts") {
            problems.push(format!(
                "projectPath {raw:?} was not answered by the pinned project:\n{result}"
            ));
        }
    }
    session.close();

    let mut bare = scratch.command(&layout.pinned);
    bare.args(["serve", "--mcp", "--no-watch"])
        .env("CODEGRAPH_NO_DAEMON", "1");
    let mut session = Session::start(bare, scratch.log("bare"));
    session.initialize(json!({}));
    let result = session.search("othermark", Some(text_of(&layout.other)));
    if is_error(&result) || !result_text(&result).contains("othermark.ts") {
        problems.push(format!(
            "a server without --path did not answer for another project:\n{result}"
        ));
    }
    session.close();
    assert_no_problems(&problems);
}
