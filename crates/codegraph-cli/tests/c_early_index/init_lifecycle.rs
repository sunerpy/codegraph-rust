//! `init` and `install --init` on an index whose previous build did not finish
//! (index state `building`).
//!
//! - While another process holds the index lease and rebuilds, `init` and
//!   `install --init` exit 1 at once and say that another process is
//!   rebuilding, instead of waiting 30 s for the lease and failing with a
//!   lease timeout. The test plays that process: it takes the exclusive lease,
//!   publishes `building`, and keeps the lease while `codegraph` runs.
//! - When no process holds the lease any more (on Unix: the build was an
//!   `init` killed with SIGKILL), the next `init` says on stderr that the
//!   previous build did not finish, then rebuilds the index.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own
//! and no daemon.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::{ExtractionStatus, IndexLease, StatePhase, Store, publish_index_state};

/// How soon `init` must answer while another process rebuilds the index.
const BUSY_ANSWER_WITHIN: Duration = Duration::from_secs(2);
/// How long one `codegraph` run may take before the test kills it: twice the
/// 30 s an `init` may wait for the lease, so a run that waits for it ends in a
/// failed assertion rather than a hung test.
const RUN_WATCHDOG: Duration = Duration::from_secs(60);
/// How long the test waits to take or check a lease of its own.
const LEASE_WAIT: Duration = Duration::from_secs(10);
/// The answer of `init` while another process rebuilds the index, before and
/// after the project path.
const BUSY_PREFIX: &str = "another process is rebuilding the CodeGraph index in ";
const BUSY_SUFFIX: &str = "; wait for it to finish or try again later";

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A private home and a project with one source file.
struct Fixture {
    base: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-init-lifecycle-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let fixture = Self { base };
        fs::create_dir_all(fixture.home()).unwrap();
        fs::create_dir_all(fixture.project()).unwrap();
        fs::write(
            fixture.project().join("main.rs"),
            "pub fn greet() -> &'static str { \"hello\" }\n",
        )
        .unwrap();
        fixture
    }

    fn home(&self) -> PathBuf {
        self.base.join("home")
    }

    fn project(&self) -> PathBuf {
        self.base.join("project")
    }

    fn paths(&self) -> IndexPaths {
        IndexPaths::resolve(&self.project(), None).expect("resolve the project's index paths")
    }

    /// `codegraph` with `args` in `cwd`, with the private home, registries of
    /// its own, no daemon, and none of the switches a developer's shell may
    /// set.
    fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(bin());
        command
            .args(args)
            .current_dir(cwd)
            .env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Play another process that is rebuilding the index: take the exclusive
    /// lease of the new index, publish `building`, and keep the lease.
    fn rebuild_elsewhere(&self, paths: &IndexPaths) -> IndexLease {
        let lease = IndexLease::create_exclusive(paths, Instant::now() + LEASE_WAIT, || false)
            .expect("take the exclusive lease of a new index");
        publish_index_state(paths, &lease, StatePhase::Building).expect("publish building");
        assert!(matches!(
            Store::extraction_status(paths),
            ExtractionStatus::Building { .. }
        ));
        lease
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// One finished `codegraph` run.
struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    took: Duration,
}

/// Collect everything a child writes to one of its pipes.
fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

/// Run `child` to its end. A run longer than [`RUN_WATCHDOG`] is killed and
/// fails the test.
fn finish(mut child: Child, started: Instant) -> Run {
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll codegraph") {
            break status;
        }
        if started.elapsed() > RUN_WATCHDOG {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "codegraph ran for more than {RUN_WATCHDOG:?}\nstdout:\n{}\nstderr:\n{}",
                stdout.join().unwrap_or_default(),
                stderr.join().unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let took = started.elapsed();
    Run {
        status,
        stdout: stdout.join().expect("read stdout"),
        stderr: stderr.join().expect("read stderr"),
        took,
    }
}

fn run(mut command: Command) -> Run {
    let started = Instant::now();
    finish(command.spawn().expect("spawn codegraph"), started)
}

/// The one `Error: ` line that ends stderr, without its prefix.
fn error_body(run: &Run) -> &str {
    let lines: Vec<&str> = run
        .stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let errors: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|line| line.starts_with("Error: "))
        .collect();
    assert!(
        errors.len() == 1 && lines.last() == errors.first(),
        "stderr must end with its only error line:\n{}",
        run.stderr
    );
    &errors[0]["Error: ".len()..]
}

/// `run` exited 1 at once, saying that another process is rebuilding the
/// index of `project`.
fn assert_busy_answer(run: &Run, project: &Path) {
    assert!(
        run.status.code() == Some(1) && run.took < BUSY_ANSWER_WITHIN,
        "codegraph must exit 1 within {BUSY_ANSWER_WITHIN:?} while another process rebuilds \
         the index; it ended with {} after {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.took,
        run.stdout,
        run.stderr
    );
    let body = error_body(run);
    let named = body
        .strip_prefix(BUSY_PREFIX)
        .and_then(|rest| rest.strip_suffix(BUSY_SUFFIX))
        .unwrap_or_else(|| panic!("the error must say that another process rebuilds: {body}"));
    assert_eq!(
        fs::canonicalize(named).ok(),
        Some(fs::canonicalize(project).expect("canonicalize the project")),
        "the error must name the project: {body}"
    );
}

fn slot_bytes(paths: &IndexPaths) -> [Option<Vec<u8>>; 2] {
    paths.state_slots().map(|slot| match fs::read(&slot) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("read state slot {}: {error}", slot.display()),
    })
}

/// The index is as the rebuilding process left it.
fn assert_untouched(paths: &IndexPaths, slots: &[Option<Vec<u8>>; 2]) {
    assert_eq!(&slot_bytes(paths), slots, "the state slots must not change");
    assert!(matches!(
        Store::extraction_status(paths),
        ExtractionStatus::Building { .. }
    ));
    assert!(!paths.current_db().exists(), "no database may be created");
}

#[test]
fn init_answers_at_once_while_another_process_rebuilds_the_index() {
    let fixture = Fixture::new("init-busy");
    let paths = fixture.paths();
    let lease = fixture.rebuild_elsewhere(&paths);
    let slots = slot_bytes(&paths);
    let project = fixture.project();

    let run = run(fixture.command(
        &fixture.base,
        &["init", project.to_str().expect("UTF-8 project path")],
    ));

    assert_busy_answer(&run, &project);
    assert_eq!(run.stdout, "", "a refused init prints nothing on stdout");
    assert_untouched(&paths, &slots);
    drop(lease);
}

#[test]
fn install_init_answers_at_once_while_another_process_rebuilds_the_index() {
    let fixture = Fixture::new("install-init-busy");
    let paths = fixture.paths();
    let lease = fixture.rebuild_elsewhere(&paths);
    let slots = slot_bytes(&paths);
    let project = fixture.project();

    let run = run(fixture.command(&project, &["install", "--yes", "--target=none", "--init"]));

    assert_busy_answer(&run, &project);
    assert!(
        run.stdout.contains("No agent targets selected")
            && !run.stdout.to_lowercase().contains("initialized"),
        "the install runs, the init does not:\n{}",
        run.stdout
    );
    assert_untouched(&paths, &slots);
    drop(lease);
}

/// The line `init` prints on stderr before it rebuilds an index whose previous
/// build did not finish.
#[cfg(unix)]
fn unfinished_note(project: &Path) -> String {
    format!(
        "The previous index build in {} did not finish; rebuilding the index",
        project.display()
    )
}

/// Source files enough that the test sees the first `init` building before
/// that `init` finishes.
#[cfg(unix)]
const KILLED_INIT_FILES: usize = 300;

/// Rust sources whose functions call each other, `files` of them.
#[cfg(unix)]
fn write_corpus(project: &Path, files: usize) {
    const FUNCTIONS: usize = 12;
    let src = project.join("src");
    fs::create_dir_all(&src).unwrap();
    for file in 0..files {
        let mut source = format!(
            "pub struct Item{file} {{\n    pub value: u64,\n}}\n\nimpl Item{file} {{\n    \
             pub fn total(&self) -> u64 {{\n        step{file}_0(self.value)\n    }}\n}}\n"
        );
        for function in 0..FUNCTIONS {
            let next = (function + 1) % FUNCTIONS;
            source.push_str(&format!(
                "\npub fn step{file}_{function}(value: u64) -> u64 {{\n    \
                 if value == 0 {{ {function} }} else {{ step{file}_{next}(value - 1) + 1 }}\n}}\n"
            ));
        }
        fs::write(src.join(format!("item{file}.rs")), source).unwrap();
    }
}

/// Kill `init` with SIGKILL as soon as it has published `building`, and reap
/// it.
#[cfg(unix)]
fn kill_while_building(mut init: Child, paths: &IndexPaths) {
    use std::os::unix::process::ExitStatusExt as _;

    let started = Instant::now();
    let stdout = drain(init.stdout.take().expect("piped stdout"));
    let stderr = drain(init.stderr.take().expect("piped stderr"));
    let finished = loop {
        if matches!(
            Store::extraction_status(paths),
            ExtractionStatus::Building { .. }
        ) {
            init.kill().expect("SIGKILL the first init");
            let status = init.wait().expect("reap the first init");
            assert_eq!(status.signal(), Some(libc::SIGKILL), "{status}");
            return;
        }
        if let Some(status) = init.try_wait().expect("poll the first init") {
            break status;
        }
        if started.elapsed() > RUN_WATCHDOG {
            let _ = init.kill();
            let _ = init.wait();
            panic!("the first init did not publish building within {RUN_WATCHDOG:?}");
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    panic!(
        "the first init ended ({finished}) before the test saw it building; give it more \
         than {KILLED_INIT_FILES} files\nstdout:\n{}\nstderr:\n{}",
        stdout.join().unwrap_or_default(),
        stderr.join().unwrap_or_default()
    );
}

#[cfg(unix)]
#[test]
fn init_after_a_killed_init_says_the_previous_build_did_not_finish_and_rebuilds() {
    let fixture = Fixture::new("killed-init");
    let project = fixture.project();
    write_corpus(&project, KILLED_INIT_FILES);
    let paths = fixture.paths();
    let project_arg = project.to_str().expect("UTF-8 project path");

    let first = fixture
        .command(&fixture.base, &["init", project_arg])
        .spawn()
        .expect("spawn the first init");
    kill_while_building(first, &paths);
    assert!(
        matches!(
            Store::extraction_status(&paths),
            ExtractionStatus::Building { .. }
        ),
        "the killed init must leave building, found {}",
        Store::extraction_status(&paths)
    );

    let next = run(fixture.command(&fixture.base, &["init", project_arg]));

    assert!(
        next.status.success(),
        "the next init must rebuild the index: {}\nstdout:\n{}\nstderr:\n{}",
        next.status,
        next.stdout,
        next.stderr
    );
    assert_eq!(
        next.stderr.lines().next(),
        Some(unfinished_note(&project).as_str()),
        "init must first say on stderr that the previous build did not finish:\n{}",
        next.stderr
    );
    assert!(
        !next.stdout.contains("did not finish"),
        "the note goes to stderr only:\n{}",
        next.stdout
    );
    assert!(
        next.stdout
            .contains(&format!("Initialized in {}", project.display())),
        "{}",
        next.stdout
    );
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    Store::open_for_read(&paths, Instant::now() + LEASE_WAIT, || false)
        .expect("the rebuilt index is readable");
}
