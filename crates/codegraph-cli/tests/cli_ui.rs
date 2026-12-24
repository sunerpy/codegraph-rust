//! `codegraph ui` end to end — a port of upstream `__tests__/cli-ui-command.test.ts`
//! (`v1.6.1`) plus its viewer gate (`src/bin/viewer-gate.ts`): the binary is
//! run for real, the server it starts is asked over a real socket, and every
//! wait is bounded.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-cli-ui-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn command(args: &[&str], viewer: bool) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
    command
        .args(args)
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("NO_COLOR", "1")
        .env_remove("CODEGRAPH_BROWSER");
    if viewer {
        command.env("CODEGRAPH_UI", "1");
    } else {
        command.env_remove("CODEGRAPH_UI");
    }
    command
}

/// Run to completion: (exit code, stdout + stderr).
fn run(args: &[&str], viewer: bool) -> (i32, String) {
    run_with(args, viewer, &[])
}

/// [`run`] with extra environment.
fn run_with(args: &[&str], viewer: bool, env: &[(&str, &str)]) -> (i32, String) {
    let mut command = command(args, viewer);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("run codegraph");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.code().unwrap_or(-1), text)
}

fn indexed_project(label: &str) -> TestDir {
    indexed_project_with(label, &[])
}

/// [`indexed_project`], indexed with extra environment.
fn indexed_project_with(label: &str, env: &[(&str, &str)]) -> TestDir {
    let dir = TestDir::new(label);
    std::fs::create_dir_all(dir.path.join("src")).unwrap();
    std::fs::write(
        dir.path.join("src/auth.ts"),
        "export function parseToken(t: string){ return t.trim(); }\n",
    )
    .unwrap();
    let (code, output) = run_with(&["init", dir.path.to_str().unwrap()], false, env);
    assert_eq!(code, 0, "init: {output}");
    dir
}

/// A running viewer and everything it has printed so far.
struct Viewer {
    child: Child,
    port: u16,
    /// The token the first printed URL carries, when it carries one.
    token: Option<String>,
    lines: mpsc::Receiver<String>,
    output: String,
}

impl Viewer {
    fn start(args: &[&str], env: &[(&str, &str)]) -> Self {
        let mut command = command(&[&["ui"], args].concat(), true);
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn codegraph ui");
        let (tx, lines) = mpsc::channel();
        for stream in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let _ = tx.send(line);
                }
            });
        }
        let mut viewer = Self {
            child,
            port: 0,
            token: None,
            lines,
            output: String::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match viewer.lines.recv_timeout(left) {
                Ok(line) => {
                    viewer.output.push_str(&line);
                    viewer.output.push('\n');
                    if let Some(port) = printed_port(&line) {
                        viewer.port = port;
                        viewer.token = printed_token(&line);
                        break;
                    }
                }
                Err(_) => panic!("codegraph ui never printed a URL:\n{}", viewer.output),
            }
        }
        viewer
    }

    /// Everything printed until `marker` appears, waiting at most `timeout`.
    fn read_until(&mut self, marker: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while !self.output.contains(marker) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    self.output.push_str(&line);
                    self.output.push('\n');
                }
                Err(_) => return false,
            }
        }
        true
    }

    fn stop(self) {
        drop(self);
    }
}

/// A failing assertion unwinds through here too. `Child` neither kills nor
/// waits when dropped, so without this a test that fails while its server
/// runs leaves that server running after the test binary exits.
impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The port of the first `http://` URL on a printed line, when it names one:
/// `http://127.0.0.1:4747`, `http://[::1]:4747/?token=…` or
/// `http://viewer.test:4747/`.
fn printed_port(line: &str) -> Option<u16> {
    let at = line.find("http://")?;
    let rest = &line[at + "http://".len()..];
    let authority = rest
        .split(|c: char| c == '/' || c.is_whitespace())
        .next()
        .unwrap_or("");
    let after_host = match authority.strip_prefix('[') {
        Some(bracketed) => &bracketed[bracketed.find(']')? + 1..],
        None => &authority[authority.find(':')?..],
    };
    after_host.strip_prefix(':')?.parse().ok()
}

/// The `?token=` a printed URL carries.
fn printed_token(line: &str) -> Option<String> {
    let at = line.find("?token=")?;
    let token: String = line[at + "?token=".len()..]
        .chars()
        .take_while(char::is_ascii_hexdigit)
        .collect();
    (!token.is_empty()).then_some(token)
}

/// One HTTP/1.1 answer, as read off the socket.
struct Answer {
    status: u16,
    head: String,
    body: String,
}

impl Answer {
    /// The first header called `name`, compared without case.
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    }
}

/// One HTTP/1.1 request to the viewer on `port`. `Host` defaults to
/// `127.0.0.1:<port>` unless `headers` names one.
fn request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Answer {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let body = body.unwrap_or("");
    if !body.is_empty() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response
        .split_once("\r\n\r\n")
        .map(|(h, b)| (h.to_string(), b.to_string()))
        .unwrap_or((response.clone(), String::new()));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Answer { status, head, body }
}

/// Registry directories of a test's own, so nothing it starts can list or
/// touch the user's servers.
struct Isolated {
    _dir: TestDir,
    http: String,
    mcp: String,
}

impl Isolated {
    fn new(label: &str) -> Self {
        let dir = TestDir::new(&format!("{label}-registry"));
        Self {
            http: dir.path.join("http").display().to_string(),
            mcp: dir.path.join("mcp").display().to_string(),
            _dir: dir,
        }
    }

    /// The registry variables, then `extra`.
    fn env<'a>(&'a self, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut env = vec![
            ("CODEGRAPH_HTTP_REGISTRY_DIR", self.http.as_str()),
            ("CODEGRAPH_MCP_REGISTRY_DIR", self.mcp.as_str()),
        ];
        env.extend_from_slice(extra);
        env
    }
}

/// One HTTP/1.1 GET with the `Host` header given: (status, body).
fn get(port: u16, path: &str, host: Option<&str>) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let host = host
        .map(str::to_string)
        .unwrap_or_else(|| format!("127.0.0.1:{port}"));
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

/* ------------------------------------------------------------------- gate -- */

#[test]
fn the_viewer_is_refused_unless_codegraph_ui_is_1() {
    for args in [
        &["ui"][..],
        &["web", "."],
        &["help", "ui"],
        &["ui", "--help"],
        &["help", "web"],
    ] {
        let (code, output) = run(args, false);
        assert_eq!(code, 1, "{args:?}: {output}");
        let command = if args.contains(&"web") { "web" } else { "ui" };
        assert!(
            output.contains(&format!(
                "error: 'codegraph {command}' is not in this release yet. The browser viewer is coming in an upcoming release."
            )),
            "{args:?}: {output}"
        );
    }
    let (code, top) = run(&["--help"], false);
    assert_eq!(code, 0);
    assert!(!top.contains("Open the CodeGraph viewer"), "{top}");
}

/// The viewer ships: `ui`, its alias `web`, `help ui` and `ui --help` run with
/// `CODEGRAPH_UI` unset, `0` or `1` alike, and the top-level help lists it.
/// Earlier releases refused them unless `CODEGRAPH_UI=1`; the variable is now
/// ignored, so every answer is the same whatever it says.
#[test]
fn the_viewer_runs_without_codegraph_ui_and_ignores_it() {
    let mut problems = Vec::new();
    let mut answers = Vec::new();
    for setting in [None, Some("0"), Some("1")] {
        let env: Vec<(&str, &str)> = setting.map(|v| ("CODEGRAPH_UI", v)).into_iter().collect();
        let mut seen = Vec::new();
        for (args, expected_code, needle) in [
            (&["ui", "--help"][..], 0, "--no-open"),
            (&["help", "ui"], 0, "--no-open"),
            (&["help", "web"], 0, "--no-open"),
            (
                &["ui", "--port", "banana"],
                1,
                "--port must be a whole number",
            ),
            (
                &["web", "--port", "banana"],
                1,
                "--port must be a whole number",
            ),
            (&["--help"], 0, "Open the CodeGraph viewer"),
        ] {
            let (code, output) = run_with(args, false, &env);
            if code != expected_code
                || !output.contains(needle)
                || output.contains("is not in this release yet")
            {
                problems.push(format!(
                    "CODEGRAPH_UI={setting:?} {args:?}: exit {code} (want {expected_code}, \
                     output with {needle:?}): {output}"
                ));
            }
            seen.push(output);
        }
        answers.push(seen);
    }
    if answers.windows(2).any(|pair| pair[0] != pair[1]) {
        problems.push("CODEGRAPH_UI changed an answer".to_string());
    }
    assert!(problems.is_empty(), "{}", problems.join("\n---\n"));
}

/* ------------------------------------------------------------------- help -- */

#[test]
fn reads_well_and_documents_the_flags() {
    let (code, output) = run(&["ui", "--help"], true);
    assert_eq!(code, 0, "{output}");
    for needle in [
        "--port",
        "--no-open",
        "4747",
        "127.0.0.1",
        "read-only",
        "Examples:",
        "CODEGRAPH_BROWSER",
    ] {
        assert!(output.contains(needle), "{needle} in {output}");
    }
}

#[test]
fn works_through_codegraph_help_ui() {
    let (code, via_help) = run(&["help", "ui"], true);
    let (_, via_flag) = run(&["ui", "--help"], true);
    assert_eq!(code, 0);
    assert_eq!(via_help, via_flag);
}

#[test]
fn is_listed_in_the_top_level_help_and_web_is_an_alias() {
    let (_, top) = run(&["--help"], true);
    assert!(top.contains("ui") && top.contains("web"), "{top}");
    assert!(top.contains("Open the CodeGraph viewer"));
    let (code, via_alias) = run(&["help", "web"], true);
    assert_eq!(code, 0, "{via_alias}");
    assert!(via_alias.contains("--no-open"));
}

#[test]
fn rejects_a_nonsense_port_with_a_plain_message_not_a_stack_trace() {
    let (code, output) = run(&["ui", "--port", "banana"], true);
    assert_eq!(code, 1);
    assert!(output.contains("--port must be a whole number"), "{output}");
    assert!(!output.contains("panicked"));
}

/* --------------------------------------------------------------- refusals -- */

#[test]
fn gives_friendly_guidance_never_a_stack_trace_when_there_is_no_index() {
    let dir = TestDir::new("unindexed");
    std::fs::write(dir.path.join("a.ts"), "export const a = 1;\n").unwrap();
    let (code, output) = run(&["ui", dir.path.to_str().unwrap()], true);
    assert_eq!(code, 1);
    assert!(output.contains("No CodeGraph index found"), "{output}");
    assert!(output.contains("codegraph init"));
    assert!(!output.contains("Error:"), "{output}");
    assert!(!output.contains("panicked"));
}

#[cfg(unix)]
#[test]
fn refuses_a_sensitive_system_directory() {
    let (code, output) = run(&["ui", "/etc"], true);
    assert_eq!(code, 1);
    assert!(
        output.contains("Refusing to operate on sensitive"),
        "{output}"
    );
}

/* ---------------------------------------------------------------- serving -- */

#[test]
fn serves_the_viewer_and_prints_where_it_is() {
    let project = indexed_project("serve");
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(&["--no-open", "--port", "0", root], &[]);
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    let (status, body) = get(viewer.port, "/", None);
    assert_eq!(status, 200);
    assert!(body.contains(r#"<div id="app">"#));
    assert!(
        viewer.output.contains("CodeGraph viewer"),
        "{}",
        viewer.output
    );
    let canonical = Path::new(root).canonicalize().unwrap();
    assert!(
        viewer.output.contains(&canonical.display().to_string()),
        "{}",
        viewer.output
    );
    assert!(viewer.output.contains("this machine only"));
    viewer.stop();
}

/// A stand-in browser that records the URL it was launched with.
///
/// On Windows it is a batch file reading its first argument without the quotes
/// (`%~1`): the URL arrives whole only when it was quoted, since an unquoted
/// `%1` ends at the `=` of `?token=`.
fn opener(dir: &TestDir) -> (PathBuf, PathBuf) {
    let marker = dir.path.join("opened.txt");
    #[cfg(windows)]
    let script = {
        let script = dir.path.join("open.cmd");
        std::fs::write(&script, format!("@echo %~1 > \"{}\"\r\n", marker.display())).unwrap();
        script
    };
    #[cfg(not(windows))]
    let script = {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.path.join("open.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nprintf '%s' \"$1\" > \"{}\"\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        wait_until_executable(&script);
        // The warm-up run wrote an empty marker; the tests read only what `codegraph ui` writes.
        let _ = std::fs::remove_file(&marker);
        script
    };
    (script, marker)
}

/// Run a just-written executable once, retrying while the kernel reports it busy.
///
/// Another thread of this test binary may fork while the script is still open for writing; the
/// child holds the inherited descriptor until it execs, and running the script meanwhile fails with
/// ETXTBSY, so `codegraph ui` could not start the stand-in browser. Once one run succeeds no writer
/// is left.
#[cfg(not(windows))]
fn wait_until_executable(script: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::process::Command::new(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let _ = child.wait();
                return;
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("cannot run {}: {error}", script.display()),
        }
    }
}

fn wait_for_file(path: &Path, timeout: Duration) -> Option<String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return Some(text);
        }
        if Instant::now() > deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn honours_no_open_no_browser_is_launched() {
    let project = indexed_project("no-open");
    let tools = TestDir::new("opener-a");
    let (script, marker) = opener(&tools);
    let mut viewer = Viewer::start(
        &["--no-open", "--port", "0", project.path.to_str().unwrap()],
        &[("CODEGRAPH_BROWSER", script.to_str().unwrap())],
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    assert_eq!(get(viewer.port, "/", None).0, 200);
    assert!(wait_for_file(&marker, Duration::from_millis(1500)).is_none());
    assert!(
        viewer.output.contains("Open that URL in a browser"),
        "{}",
        viewer.output
    );
    assert!(!viewer.output.contains("Opening your browser"));
    viewer.stop();
}

#[test]
fn opens_the_browser_at_the_served_url_when_no_open_is_absent() {
    let project = indexed_project("open");
    let tools = TestDir::new("opener-b");
    let (script, marker) = opener(&tools);
    let mut viewer = Viewer::start(
        &["--port", "0", project.path.to_str().unwrap()],
        &[("CODEGRAPH_BROWSER", script.to_str().unwrap())],
    );
    let opened = wait_for_file(&marker, Duration::from_secs(10)).expect("the opener ran");
    assert!(
        opened
            .trim()
            .contains(&format!("http://127.0.0.1:{}", viewer.port)),
        "{opened}"
    );
    assert!(
        viewer.read_until("Opening your browser", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    viewer.stop();
}

#[test]
fn codegraph_browser_none_suppresses_the_launch_like_no_open() {
    let project = indexed_project("browser-none");
    let mut viewer = Viewer::start(
        &["--port", "0", project.path.to_str().unwrap()],
        &[("CODEGRAPH_BROWSER", "none")],
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    assert_eq!(get(viewer.port, "/", None).0, 200);
    assert!(
        viewer.output.contains("Open that URL in a browser"),
        "{}",
        viewer.output
    );
    viewer.stop();
}

#[test]
fn moves_off_the_default_port_when_it_is_busy() {
    let project = indexed_project("busy");
    // Occupy 4747 so the fallback has something to fall back FROM; if another
    // viewer already holds it the assertion below is still the right one.
    let blocker = std::net::TcpListener::bind(("127.0.0.1", 4747)).ok();
    let viewer = Viewer::start(&["--no-open", project.path.to_str().unwrap()], &[]);
    assert_ne!(viewer.port, 4747);
    assert_eq!(get(viewer.port, "/", None).0, 200);
    viewer.stop();
    drop(blocker);
}

#[test]
fn refuses_to_move_off_a_port_the_user_pinned_with_port() {
    let project = indexed_project("pinned");
    let blocker = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let taken = blocker.local_addr().unwrap().port().to_string();
    let (code, output) = run(
        &[
            "ui",
            "--no-open",
            "--port",
            &taken,
            project.path.to_str().unwrap(),
        ],
        true,
    );
    assert_eq!(code, 1);
    assert!(output.contains("already in use"), "{output}");
    assert!(!output.contains("panicked"));
}

/// Steps and Screens from the real binary: `/api` lists `/api/steps`, and
/// the Steps picture of a function in the project and the Screens picture
/// come back as JSON.
#[test]
fn answers_steps_and_screens_as_json() {
    let project = indexed_project("steps");
    let viewer = Viewer::start(
        &["--no-open", "--port", "0", project.path.to_str().unwrap()],
        &[],
    );
    let json = |path: &str| {
        let (status, body) = get(viewer.port, path, None);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str::<serde_json::Value>(&body)
            .unwrap_or_else(|error| panic!("{path} is not JSON ({error}): {body}"))
    };
    let index = json("/api");
    assert!(
        index["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .any(|endpoint| endpoint["path"] == "/api/steps"),
        "{index}"
    );
    let steps = json("/api/steps?symbol=parseToken");
    assert_eq!(steps["anchor"]["name"], "parseToken", "{steps}");
    assert!(steps["steps"].is_array(), "{steps}");
    let screens = json("/api/screens");
    assert_eq!(screens["routed"], false, "{screens}");
    viewer.stop();
}

#[test]
fn refuses_a_foreign_host_end_to_end() {
    let project = indexed_project("host");
    let viewer = Viewer::start(
        &["--no-open", "--port", "0", project.path.to_str().unwrap()],
        &[],
    );
    let (status, body) = get(viewer.port, "/", Some("evil.example"));
    assert_eq!(status, 403);
    assert!(!body.contains(r#"<div id="app">"#));
    viewer.stop();
}

#[cfg(unix)]
#[test]
fn shuts_down_cleanly_on_sigterm() {
    let project = indexed_project("sigterm");
    let mut viewer = Viewer::start(
        &["--no-open", "--port", "0", project.path.to_str().unwrap()],
        &[],
    );
    let pid = viewer.child.id().to_string();
    let killed = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(killed.success());
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = viewer.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "the viewer ignored SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
}

/* ------------------------------------------------- serving other machines -- */

/// The banner lines `codegraph ui` prints to stdout, with the port it took
/// replaced, so two runs can be compared.
fn banner(viewer: &Viewer) -> Vec<String> {
    viewer
        .output
        .lines()
        .filter(|line| line.starts_with("  ") || *line == "CodeGraph viewer")
        .map(|line| line.replace(&viewer.port.to_string(), "<port>"))
        .collect()
}

/// A wildcard address with no `--allowed-host` is refused before anything
/// binds: every Host a client could send would be one nobody named.
#[test]
fn refuses_to_listen_on_every_interface_without_an_allowed_host() {
    let isolated = Isolated::new("wildcard");
    let project = indexed_project_with("wildcard", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    for host in ["0.0.0.0", "::"] {
        let (code, output) = run_with(
            &["ui", "--no-open", "--port", "0", "--host", host, root],
            true,
            &isolated.env(&[]),
        );
        assert_eq!(code, 1, "--host {host}: {output}");
        assert!(
            output.contains(&format!(
                "✗ --host {host} listens on every interface; name the host names clients use with \
                 --allowed-host (for example --allowed-host viewer.example or --allowed-host \
                 192.0.2.10:4747)."
            )),
            "--host {host}: {output}"
        );
        assert!(!output.contains("CodeGraph viewer"), "{output}");
    }
}

/// [`run_with`] for a command that should exit on its own: one still running
/// after `limit`, such as a viewer serving where it should have refused, is
/// killed and reported as `None`.
fn run_within(args: &[&str], env: &[(&str, &str)], limit: Duration) -> Option<(i32, String)> {
    let mut command = command(args, true);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codegraph");
    let deadline = Instant::now() + limit;
    while child.try_wait().expect("poll codegraph").is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().expect("read codegraph");
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some((output.status.code().unwrap_or(-1), text))
}

/// The IPv4-mapped spelling of `0.0.0.0` listens on every IPv4 interface as
/// well, so it is refused the same way, naming the address it would bind.
#[test]
fn refuses_the_ipv4_mapped_wildcard_without_an_allowed_host() {
    let isolated = Isolated::new("mapped-wildcard");
    let project = indexed_project_with("mapped-wildcard", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let (code, output) = run_within(
        &[
            "ui",
            "--no-open",
            "--port",
            "0",
            "--host",
            "::ffff:0.0.0.0",
            root,
        ],
        &isolated.env(&[]),
        Duration::from_secs(15),
    )
    .expect("codegraph ui --host ::ffff:0.0.0.0 kept serving instead of refusing");
    assert_eq!(code, 1, "{output}");
    assert!(
        output.contains(
            "✗ --host 0.0.0.0 listens on every interface; name the host names clients use with \
             --allowed-host (for example --allowed-host viewer.example or --allowed-host \
             192.0.2.10:4747)."
        ),
        "{output}"
    );
    assert!(!output.contains("CodeGraph viewer"), "{output}");
}

/// Each new flag refuses what it cannot read with one plain sentence, and a
/// frame source that could smuggle in another CSP directive is one of them.
#[test]
fn refuses_flags_it_cannot_read_with_a_plain_message() {
    let isolated = Isolated::new("flags");
    let project = indexed_project_with("flags", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let takes_frame = "--frame-ancestors takes 'self', 'none', or an http(s) origin such as https://portal.example";
    for (flags, expected) in [
        (
            &["--host", "example.com"][..],
            "✗ --host must be an IP address such as 127.0.0.1, 0.0.0.0 or ::1, or localhost \
             (got \"example.com\")."
                .to_string(),
        ),
        (
            &["--allowed-host", "http://viewer.test"],
            "✗ --allowed-host takes a host name or IP address with an optional :port, without a \
             scheme or path (got \"http://viewer.test\")."
                .to_string(),
        ),
        (
            &["--frame-ancestors", "*"],
            format!("✗ {takes_frame} (got \"*\")."),
        ),
        (
            &["--frame-ancestors", "https://portal.example; script-src *"],
            format!("✗ {takes_frame} (got \"https://portal.example; script-src *\")."),
        ),
        (
            &["--frame-ancestors", "'none'", "--frame-ancestors", "'self'"],
            "✗ --frame-ancestors 'none' cannot be combined with other sources.".to_string(),
        ),
    ] {
        let args = [&["ui", "--no-open", "--port", "0"][..], flags, &[root]].concat();
        let (code, output) = run_with(&args, true, &isolated.env(&[]));
        assert_eq!(code, 1, "{flags:?}: {output}");
        assert!(output.contains(&expected), "{flags:?}: {output}");
        assert!(!output.contains("panicked"), "{output}");
        assert!(!output.contains("CodeGraph viewer"), "{output}");
    }
}

/// `--auth none` is taken at its word on loopback too: no token, a warning
/// on every start, and no writes.
#[test]
fn auth_none_on_loopback_warns_and_refuses_writes() {
    let isolated = Isolated::new("auth-none");
    let project = indexed_project_with("auth-none", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &["--no-open", "--port", "0", "--auth", "none", root],
        &isolated.env(&[]),
    );
    let canonical = Path::new(root).canonicalize().unwrap();
    let warning = format!(
        "warning: --auth none serves {} on 127.0.0.1:{} without a token, to anyone who can reach \
         that address; the viewer is read-only.",
        canonical.display(),
        viewer.port
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10))
            && viewer.read_until(&warning, Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    assert!(viewer.token.is_none(), "{}", viewer.output);
    assert!(
        viewer
            .output
            .contains("  Access   this machine only — read-only, nothing leaves your computer"),
        "{}",
        viewer.output
    );
    assert_eq!(get(viewer.port, "/", None).0, 200);
    let save = request(
        viewer.port,
        "POST",
        "/api/trails",
        &[
            ("x-codegraph-ui", "1"),
            ("content-type", "application/json"),
        ],
        Some(r#"{"name":"nope","hops":[{"dir":"start","id":"x"}]}"#),
    );
    assert_eq!(save.status, 403, "{}", save.body);
    assert!(save.body.contains(r#""code":"refused""#), "{}", save.body);
    assert!(save.body.contains("--auth none"), "{}", save.body);
    assert!(
        save.body
            .contains("Restart without --auth none to let the viewer write trails")
            && !save.body.contains("Restart without --read-only"),
        "{}",
        save.body
    );
    viewer.stop();
}

/// `--auth none` beside an `--allowed-host` on loopback is a reverse proxy
/// with no token: the banner says other machines may reach it, and never
/// "this machine only".
#[test]
fn auth_none_behind_a_proxy_does_not_say_this_machine_only() {
    let isolated = Isolated::new("auth-none-proxy");
    let project = indexed_project_with("auth-none-proxy", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--allowed-host",
            "viewer.test:443",
            "--auth",
            "none",
            root,
        ],
        &isolated.env(&[]),
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    assert!(viewer.token.is_none(), "{}", viewer.output);
    for line in [
        "           https://viewer.test",
        "  Access   listens on this machine; other machines may reach it through a proxy, with no \
         token — read-only",
    ] {
        assert!(viewer.output.contains(line), "{line} in {}", viewer.output);
    }
    assert!(
        !viewer.output.contains("this machine only"),
        "{}",
        viewer.output
    );
    viewer.stop();
}

/// `--auth token` with no other host name or frame source still listens on
/// this machine only, and says so.
#[test]
fn auth_token_alone_on_loopback_is_this_machine_only() {
    let isolated = Isolated::new("auth-token");
    let project = indexed_project_with("auth-token", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &["--no-open", "--port", "0", "--auth", "token", root],
        &isolated.env(&[]),
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    assert!(viewer.token.is_some(), "{}", viewer.output);
    assert!(
        viewer.output.contains(
            "  Access   listens on this machine only; requests need its token — saved trails are \
             the only thing written"
        ),
        "{}",
        viewer.output
    );
    viewer.stop();
}

/// An `--allowed-host` on loopback is a reverse proxy's shape: the viewer
/// wants its token, and the banner does not call it this machine's only.
#[test]
fn an_allowed_host_on_loopback_needs_the_token() {
    let isolated = Isolated::new("allowed-loopback");
    let project = indexed_project_with("allowed-loopback", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--allowed-host",
            "viewer.test",
            root,
        ],
        &isolated.env(&[]),
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    let port = viewer.port;
    let token = viewer.token.clone().expect("the URL carries a token");
    assert_eq!(token.len(), 64, "{token}");
    for line in [
        format!("  URL      http://127.0.0.1:{port}/?token={token}"),
        format!("           http://viewer.test:{port}/?token={token}"),
        "  Access   listens on this machine; other machines may reach it through a proxy, and \
         requests need its token — saved trails are the only thing written"
            .to_string(),
    ] {
        assert!(viewer.output.contains(&line), "{line} in {}", viewer.output);
    }
    assert!(
        !viewer.output.contains("this machine only"),
        "{}",
        viewer.output
    );
    let refused = request(port, "GET", "/", &[], None);
    assert_eq!(refused.status, 401, "{}", refused.body);
    assert_eq!(
        refused.header("www-authenticate").as_deref(),
        Some("Bearer")
    );
    assert!(
        refused.body.contains("this viewer needs its token"),
        "{}",
        refused.body
    );
    let exchanged = request(port, "GET", &format!("/?token={token}"), &[], None);
    assert_eq!(exchanged.status, 303, "{}", exchanged.head);
    assert_eq!(exchanged.header("location").as_deref(), Some("./"));
    assert_eq!(
        exchanged.header("set-cookie"),
        Some(format!(
            "codegraph-ui-{port}={token}; HttpOnly; SameSite=Lax"
        ))
    );
    let cookie = format!("codegraph-ui-{port}={token}");
    let page = request(port, "GET", "/", &[("cookie", &cookie)], None);
    assert_eq!(page.status, 200, "{}", page.head);
    assert!(page.body.contains(r#"<div id="app">"#));
    let bearer = format!("Bearer {token}");
    let stats = request(
        port,
        "GET",
        "/api/stats",
        &[("authorization", &bearer)],
        None,
    );
    assert_eq!(stats.status, 200, "{}", stats.body);
    viewer.stop();
}

/// A frame source other than `'none'` wants the token too; `'none'` alone is
/// the default and changes nothing at all.
#[test]
fn a_frame_source_other_than_none_needs_the_token_and_none_alone_changes_nothing() {
    let isolated = Isolated::new("frames");
    let project = indexed_project_with("frames", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();

    let mut framed = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--frame-ancestors",
            "'self'",
            root,
        ],
        &isolated.env(&[]),
    );
    assert!(
        framed.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        framed.output
    );
    let token = framed.token.clone().expect("the URL carries a token");
    assert!(
        framed.output.contains(
            "  Access   listens on this machine; other machines may reach it through a proxy, \
             and requests need its token"
        ),
        "{}",
        framed.output
    );
    assert_eq!(request(framed.port, "GET", "/", &[], None).status, 401);
    let bearer = format!("Bearer {token}");
    let page = request(framed.port, "GET", "/", &[("authorization", &bearer)], None);
    assert_eq!(page.status, 200, "{}", page.head);
    assert_eq!(
        page.header("x-frame-options").as_deref(),
        Some("SAMEORIGIN")
    );
    assert!(
        page.header("content-security-policy")
            .unwrap()
            .ends_with("frame-ancestors 'self'"),
        "{}",
        page.head
    );
    framed.stop();

    let mut plain = Viewer::start(&["--no-open", "--port", "0", root], &isolated.env(&[]));
    let mut none = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--frame-ancestors",
            "'none'",
            root,
        ],
        &isolated.env(&[]),
    );
    for viewer in [&mut plain, &mut none] {
        assert!(
            viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
            "{}",
            viewer.output
        );
    }
    assert!(none.token.is_none(), "{}", none.output);
    assert_eq!(banner(&none), banner(&plain));
    let page = request(none.port, "GET", "/", &[], None);
    assert_eq!(page.status, 200, "{}", page.head);
    assert_eq!(page.header("x-frame-options").as_deref(), Some("DENY"));
    plain.stop();
    none.stop();
}

/// The browser's command line is readable by other users of this machine, so
/// a token URL is opened only when `--open` asks for it.
#[test]
fn a_token_viewer_opens_the_browser_only_with_open() {
    let isolated = Isolated::new("token-open");
    let project = indexed_project_with("token-open", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();

    let tools = TestDir::new("opener-token-a");
    let (script, marker) = opener(&tools);
    let mut quiet = Viewer::start(
        &["--port", "0", "--allowed-host", "viewer.test", root],
        &isolated.env(&[("CODEGRAPH_BROWSER", script.to_str().unwrap())]),
    );
    assert!(
        quiet.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        quiet.output
    );
    assert!(quiet.token.is_some(), "{}", quiet.output);
    assert!(wait_for_file(&marker, Duration::from_millis(1500)).is_none());
    assert!(
        quiet.output.contains("Open that URL in a browser"),
        "{}",
        quiet.output
    );
    quiet.stop();

    let tools = TestDir::new("opener-token-b");
    let (script, marker) = opener(&tools);
    let mut opened = Viewer::start(
        &[
            "--port",
            "0",
            "--open",
            "--allowed-host",
            "viewer.test",
            root,
        ],
        &isolated.env(&[("CODEGRAPH_BROWSER", script.to_str().unwrap())]),
    );
    let url = wait_for_file(&marker, Duration::from_secs(10)).expect("the opener ran");
    let token = opened.token.clone().expect("the URL carries a token");
    assert!(
        url.trim()
            .contains(&format!("http://127.0.0.1:{}/?token={token}", opened.port)),
        "{url}"
    );
    assert!(
        opened.read_until("Opening your browser", Duration::from_secs(10)),
        "{}",
        opened.output
    );
    opened.stop();
}

/// Every interface, behind the token: the allowed host is answered, any
/// other is not, and the URL printed is the allowed host's.
#[cfg(target_os = "linux")]
#[test]
fn a_wildcard_viewer_wants_the_token_on_its_allowed_host() {
    let isolated = Isolated::new("wildcard-token");
    let project = indexed_project_with("wildcard-token", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--host",
            "0.0.0.0",
            "--allowed-host",
            "viewer.test",
            root,
        ],
        &isolated.env(&[]),
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    let port = viewer.port;
    let token = viewer.token.clone().expect("the URL carries a token");
    assert!(
        viewer.output.contains(&format!(
            "  URL      http://viewer.test:{port}/?token={token}"
        )),
        "{}",
        viewer.output
    );
    assert!(!viewer.output.contains("0.0.0.0:"), "{}", viewer.output);
    assert!(
        viewer
            .output
            .contains("  Access   other machines can reach this viewer; requests need its token"),
        "{}",
        viewer.output
    );
    let host = format!("viewer.test:{port}");
    let bearer = format!("Bearer {token}");
    assert_eq!(
        request(port, "GET", "/", &[("host", &host)], None).status,
        401
    );
    assert_eq!(
        request(
            port,
            "GET",
            "/",
            &[("host", &host), ("authorization", &bearer)],
            None
        )
        .status,
        200
    );
    let other = request(
        port,
        "GET",
        "/",
        &[("host", "other.test"), ("authorization", &bearer)],
        None,
    );
    assert_eq!(other.status, 403, "{}", other.body);
    assert!(!other.body.contains("viewer.test"), "{}", other.body);
    viewer.stop();
}

/// `--auth none` on every interface: the warning names the address, and the
/// viewer answers its allowed host without a token, read-only.
#[cfg(target_os = "linux")]
#[test]
fn auth_none_on_every_interface_warns() {
    let isolated = Isolated::new("wildcard-none");
    let project = indexed_project_with("wildcard-none", &isolated.env(&[]));
    let root = project.path.to_str().unwrap();
    let mut viewer = Viewer::start(
        &[
            "--no-open",
            "--port",
            "0",
            "--host",
            "0.0.0.0",
            "--allowed-host",
            "viewer.test",
            "--auth",
            "none",
            root,
        ],
        &isolated.env(&[]),
    );
    let port = viewer.port;
    let canonical = Path::new(root).canonicalize().unwrap();
    let warning = format!(
        "warning: --auth none serves {} on 0.0.0.0:{port} without a token, to anyone who can \
         reach that address; the viewer is read-only.",
        canonical.display()
    );
    assert!(
        viewer.read_until("Press Ctrl+C to stop", Duration::from_secs(10))
            && viewer.read_until(&warning, Duration::from_secs(10)),
        "{}",
        viewer.output
    );
    for line in [
        format!("  URL      http://viewer.test:{port}"),
        "  Access   other machines can reach this viewer with no token — read-only".to_string(),
    ] {
        assert!(viewer.output.contains(&line), "{line} in {}", viewer.output);
    }
    let host = format!("viewer.test:{port}");
    assert_eq!(
        request(port, "GET", "/", &[("host", &host)], None).status,
        200
    );
    viewer.stop();
}
