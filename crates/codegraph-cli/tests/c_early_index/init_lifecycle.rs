//! `init` and `install --init` on an index whose previous build did not finish
//! (index state `building`).
//!
//! - While another process holds the index lease and rebuilds, `init` and
//!   `install --init` exit 1 at once and say that another process is
//!   rebuilding, instead of waiting 30 s for the lease and failing with a
//!   lease timeout. The test plays that process: it takes the exclusive lease,
//!   publishes `building`, and keeps the lease while `codegraph` runs. The
//!   `init` an MCP session's automatic initialization starts exits 75 at
//!   once instead, so the session asks again on a later call.
//! - When no process holds the lease any more (on Unix: the build was an
//!   `init` killed with SIGKILL), the next `init` says on stderr that the
//!   previous build did not finish, then rebuilds the index.
//! - A `codegraph sync` of such an index after `uninit --force`, which only
//!   `init` may rebuild, refuses before it reads the project, so an `init`
//!   started meanwhile rebuilds the index rather than answering that another
//!   process is rebuilding it (Unix).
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
/// The variable an MCP session sets on the `init` of its automatic
/// initialization: the project identity of the folder the session checked.
const CHECKED_IDENTITY: &str = "CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY";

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
            .env_remove("ZUNO_HOME")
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

/// The `init` an MCP session's automatic initialization starts
/// (`CODEGRAPH_AUTO_INIT_INTERNAL=1`) steps aside at once while another
/// process rebuilds the index: it exits 75, which the session takes as
/// another process building the index and not as a failed build, and changes
/// nothing.
#[test]
fn auto_init_steps_aside_at_once_while_another_process_rebuilds_the_index() {
    let fixture = Fixture::new("auto-init-busy");
    let paths = fixture.paths();
    let lease = fixture.rebuild_elsewhere(&paths);
    let slots = slot_bytes(&paths);
    let project = fixture.project();

    let mut command = fixture.command(
        &fixture.base,
        &["init", project.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity());
    let run = run(command);

    assert!(
        run.status.code() == Some(75) && run.took < BUSY_ANSWER_WITHIN,
        "an automatic init must exit 75 within {BUSY_ANSWER_WITHIN:?} while another process \
         rebuilds the index; it ended with {} after {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.took,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        run.stdout, "",
        "a stepped-aside init prints nothing on stdout"
    );
    assert_untouched(&paths, &slots);
    drop(lease);
}

/// While another process holds the lease of an index that is still missing,
/// as one creating it does, the `init` of an automatic initialization waits
/// about 5 s for the lease, not the 30 s of an explicit init, and then steps
/// aside with exit code 75, leaving the index as it was.
#[test]
fn auto_init_steps_aside_after_its_short_lease_wait_for_a_missing_index_held_elsewhere() {
    // Well above the automatic init's 5 s lease wait, well below the 30 s an
    // explicit init waits.
    const STEPS_ASIDE_WITHIN: Duration = Duration::from_secs(20);
    let fixture = Fixture::new("auto-init-held");
    let paths = fixture.paths();
    let lease = IndexLease::create_exclusive(&paths, Instant::now() + LEASE_WAIT, || false)
        .expect("create the index root and hold its exclusive lease");
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Missing);
    let project = fixture.project();

    let mut command = fixture.command(
        &fixture.base,
        &["init", project.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity());
    let run = run(command);

    assert!(
        run.status.code() == Some(75) && run.took < STEPS_ASIDE_WITHIN,
        "an automatic init must exit 75 within {STEPS_ASIDE_WITHIN:?} while another process \
         holds the lease of a missing index; it ended with {} after {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.took,
        run.stdout,
        run.stderr
    );
    assert!(
        run.stderr
            .contains("timed out acquiring permanent index lock"),
        "the step aside names the lease wait:\n{}",
        run.stderr
    );
    assert_eq!(slot_bytes(&paths), [None, None], "no state is published");
    assert!(!paths.current_db().exists(), "no database may be created");
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Missing);
    drop(lease);
}

/// `codegraph init <project>` as an MCP session's automatic initialization
/// runs it, told that the session checked the folder whose project identity
/// is `checked` (`None`: told nothing).
fn auto_init_of_project(fixture: &Fixture, checked: Option<&str>) -> Command {
    let project = fixture.project();
    let mut command = fixture.command(
        &fixture.base,
        &["init", project.to_str().expect("UTF-8 project path")],
    );
    command.env("CODEGRAPH_AUTO_INIT_INTERNAL", "1");
    match checked {
        Some(identity) => command.env(CHECKED_IDENTITY, identity),
        None => command.env_remove(CHECKED_IDENTITY),
    };
    command
}

/// `run` exited 1 and no index directory appeared in the project.
fn assert_built_nothing(run: &Run, fixture: &Fixture, case: &str) {
    assert_eq!(
        run.status.code(),
        Some(1),
        "{case}: the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let root = fixture.paths().current_root().to_path_buf();
    assert!(
        fs::symlink_metadata(&root).is_err(),
        "{case}: nothing may be created, but {} exists",
        root.display()
    );
}

/// The `init` of an automatic initialization builds the folder the MCP
/// session checked.
#[test]
fn auto_init_builds_the_folder_the_session_checked() {
    let fixture = Fixture::new("auto-init-checked");
    let paths = fixture.paths();

    let run = run(auto_init_of_project(
        &fixture,
        Some(paths.project_identity()),
    ));

    assert!(
        run.status.success(),
        "the automatic init of the checked folder must build it\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
}

/// Told that the session checked another folder, as when the folder it is
/// given was replaced by a link to another one after the session looked, the
/// `init` of an automatic initialization exits 1 and creates nothing.
#[test]
fn auto_init_builds_nothing_in_a_folder_the_session_did_not_check() {
    let fixture = Fixture::new("auto-init-other-folder");
    let other = IndexPaths::resolve(&fixture.home(), None).expect("resolve another folder");

    let run = run(auto_init_of_project(
        &fixture,
        Some(other.project_identity()),
    ));

    assert_built_nothing(&run, &fixture, "another folder");
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
    assert!(
        fs::symlink_metadata(fixture.home().join(".codegraph")).is_err(),
        "nothing may be created in the other folder either"
    );
}

/// Told no folder, or an empty identity, the `init` of an automatic
/// initialization exits 1 and creates nothing.
#[test]
fn auto_init_told_no_checked_folder_builds_nothing() {
    for (case, checked) in [("no identity", None), ("an empty identity", Some(""))] {
        let fixture = Fixture::new("auto-init-unchecked");

        let run = run(auto_init_of_project(&fixture, checked));

        assert_built_nothing(&run, &fixture, case);
        assert!(
            error_body(&run).contains(CHECKED_IDENTITY),
            "{case}: the error must name the missing variable:\n{}",
            run.stderr
        );
    }
}

/// A `codegraph init` that is not the one of an automatic initialization
/// does not read the variable: told another folder, it builds the folder it
/// is given.
#[test]
fn a_plain_init_ignores_the_checked_folder_variable() {
    let fixture = Fixture::new("plain-init-checked");
    let other = IndexPaths::resolve(&fixture.home(), None).expect("resolve another folder");
    let project = fixture.project();
    let mut command = fixture.command(
        &fixture.base,
        &["init", project.to_str().expect("UTF-8 project path")],
    );
    command
        .env_remove("CODEGRAPH_AUTO_INIT_INTERNAL")
        .env(CHECKED_IDENTITY, other.project_identity());

    let run = run(command);

    assert!(
        run.status.success(),
        "a plain init must build the folder it is given\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    assert_eq!(
        Store::extraction_status(&fixture.paths()),
        ExtractionStatus::Current
    );
}

/// The variables of the lease barrier `codegraph-store` compiles into test
/// builds: the lease to stop at (`shared` or `exclusive`), and the address of
/// the test's listener, which gets one arrival byte and answers `R`.
#[cfg(unix)]
const BARRIER_MODE: &str = "CODEGRAPH_TEST_LEASE_BARRIER_MODE";
#[cfg(unix)]
const BARRIER_ADDR: &str = "CODEGRAPH_TEST_LEASE_BARRIER_ADDR";
/// The barrier's other selector: `project-root-opening` stops the creation
/// of a new index, or of the lock of an index directory that has none, right
/// before it opens the project folder, saying `O`.
#[cfg(unix)]
const BARRIER_CHECKPOINT: &str = "CODEGRAPH_TEST_LEASE_BARRIER_CHECKPOINT";

/// A listener for the lease barrier and its address.
#[cfg(unix)]
fn lease_barrier() -> (std::net::TcpListener, String) {
    let barrier = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the lease barrier");
    barrier
        .set_nonblocking(true)
        .expect("poll the lease barrier");
    let address = barrier.local_addr().expect("barrier address").to_string();
    (barrier, address)
}

/// Wait until `child` stops at the lease barrier and says `marker`; the
/// returned stream lets it go on. A child that ends first, or does not arrive
/// within [`LEASE_WAIT`], fails the test.
#[cfg(unix)]
fn parked_at(
    barrier: &std::net::TcpListener,
    marker: u8,
    child: &mut Child,
) -> std::net::TcpStream {
    let deadline = Instant::now() + LEASE_WAIT;
    loop {
        match barrier.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(LEASE_WAIT)).unwrap();
                let mut arrived = [0_u8; 1];
                stream
                    .read_exact(&mut arrived)
                    .expect("the barrier's arrival byte");
                assert_eq!(arrived, [marker], "the lease barrier's arrival byte");
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("accept at the lease barrier: {error}"),
        }
        if let Some(status) = child.try_wait().expect("poll codegraph") {
            let (stdout, stderr) = output_of_ended(child);
            panic!(
                "codegraph ended with {status} before it reached the lease barrier\n\
                 stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        assert!(
            Instant::now() < deadline,
            "codegraph did not reach the lease barrier within {LEASE_WAIT:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What a child that already ended wrote on stdout and stderr.
#[cfg(unix)]
fn output_of_ended(child: &mut Child) -> (String, String) {
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    (stdout, stderr)
}

/// A `git` for one process: run for a repository command, as a build runs it
/// before its scan, it marks `arrived`, waits until `go` exists (at most about
/// 20 s), then runs the real git. With `go` already there it only marks.
#[cfg(unix)]
fn gated_git(dir: &Path, arrived: &Path, go: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("find git")
            .stdout,
    )
    .expect("UTF-8 git path");
    let real = real.trim();
    assert!(!real.is_empty(), "git must be on PATH");
    fs::create_dir_all(dir).unwrap();
    let script = dir.join("git");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then\n  exec '{real}' \"$@\"\nfi\n\
             : > '{}'\ni=0\nwhile [ ! -e '{}' ] && [ \"$i\" -lt 2000 ]; do\n  sleep 0.01\n  \
             i=$((i + 1))\ndone\nexec '{real}' \"$@\"\n",
            arrived.display(),
            go.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&script);
    dir.to_path_buf()
}

/// `PATH` with `dir` first.
#[cfg(unix)]
fn path_with(dir: &Path) -> String {
    format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// The folder the session checked became a link to another folder after the
/// `init` of the automatic initialization compared its identity, before the
/// build resolved it again. The build resolves the other folder and stops
/// there: it creates nothing in it (no index directory, lock or `.gitignore`)
/// and runs no git in it, so it does not scan it either. The `init` stops at
/// the check for a running build of the folder's unfinished index, under the
/// shared lease, while the test swaps the folder.
#[cfg(unix)]
#[test]
fn auto_init_reads_nothing_in_a_folder_the_checked_one_became_a_link_to() {
    use std::io::Write as _;

    let fixture = Fixture::new("auto-init-relinked");
    let project = fixture.project();
    let paths = fixture.paths();
    drop(fixture.rebuild_elsewhere(&paths));
    let slots = slot_bytes(&paths);
    let moved = fixture.base.join("project.orig");
    let elsewhere = fixture.base.join("notes");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.rs"), "pub fn note() {}\n").unwrap();
    let ran_git = fixture.base.join("git-ran");
    let go = fixture.base.join("git-go");
    fs::write(&go, b"").unwrap();
    let git = gated_git(&fixture.base.join("gated-git"), &ran_git, &go);
    let (barrier, address) = lease_barrier();
    let mut command = auto_init_of_project(&fixture, Some(paths.project_identity()));
    command
        .env(BARRIER_MODE, "shared")
        .env(BARRIER_ADDR, &address)
        .env("PATH", path_with(&git));

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    let mut release = parked_at(&barrier, b'S', &mut child);
    fs::rename(&project, &moved).expect("move the checked folder");
    std::os::unix::fs::symlink(&elsewhere, &project).expect("link its name elsewhere");
    release.write_all(b"R").expect("release the lease barrier");
    let run = finish(child, started);

    assert_eq!(
        run.status.code(),
        Some(1),
        "the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
    assert!(
        fs::symlink_metadata(elsewhere.join(".codegraph")).is_err(),
        "nothing may be created in the folder the link leads to"
    );
    assert!(
        !ran_git.exists(),
        "the init must not run git, or scan, in the folder the link leads to"
    );
    let moved_slots = paths
        .state_slots()
        .map(|slot| fs::read(moved.join(".codegraph").join(slot.file_name().unwrap())).ok());
    assert_eq!(
        moved_slots, slots,
        "the checked folder's index stays as it was"
    );
}

/// The parent of the folder the session checked became a link to another
/// directory while the build scanned the folder, so the same path now leads
/// to another folder of the same name. The build creates nothing there (no
/// index directory, lock or `.gitignore`) and nothing in the folder the
/// session checked. The `init` stops in the git it runs before its scan while
/// the test swaps the parent.
#[cfg(unix)]
#[test]
fn auto_init_creates_nothing_where_a_parent_replaced_during_its_scan_leads() {
    let fixture = Fixture::new("auto-init-parent-relinked");
    let team = fixture.base.join("team");
    let checked = team.join("app");
    let other = fixture.base.join("other");
    let elsewhere = other.join("app");
    fs::create_dir_all(&checked).unwrap();
    fs::write(checked.join("main.rs"), "pub fn main_entry() {}\n").unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.rs"), "pub fn note() {}\n").unwrap();
    let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
    let arrived = fixture.base.join("git-arrived");
    let go = fixture.base.join("git-go");
    let git = gated_git(&fixture.base.join("gated-git"), &arrived, &go);
    let mut command = fixture.command(
        &fixture.base,
        &["init", checked.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity())
        .env("PATH", path_with(&git));

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    while !arrived.exists() {
        if let Some(status) = child.try_wait().expect("poll codegraph") {
            let (stdout, stderr) = output_of_ended(&mut child);
            panic!(
                "codegraph ended with {status} before it ran git\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        assert!(
            started.elapsed() < RUN_WATCHDOG,
            "codegraph neither ran git nor ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::rename(&team, fixture.base.join("team.orig")).expect("move the checked parent");
    std::os::unix::fs::symlink(&other, &team).expect("link the parent's name elsewhere");
    fs::write(&go, b"").unwrap();
    let run = finish(child, started);

    assert_eq!(
        run.status.code(),
        Some(1),
        "the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
    assert!(
        fs::symlink_metadata(elsewhere.join(".codegraph")).is_err(),
        "nothing may be created in the folder the link leads to"
    );
    assert!(
        fs::symlink_metadata(fixture.base.join("team.orig/app/.codegraph")).is_err(),
        "nothing may be created in the folder the session checked"
    );
}

/// The parent of the folder the session checked became a link to another
/// directory after the rebuild of the automatic initialization compared the
/// folder for the last time before its lease, while taking the lease went to
/// create the folder's new index directory, so the same path now leads to
/// another folder of the same name. The rebuild refuses: no index directory,
/// lock or `.gitignore` is created there, nor in the folder the session
/// checked. The `init` stops right before the lease opens the folder while
/// the test swaps the parent.
#[cfg(unix)]
#[test]
fn auto_init_creates_nothing_where_a_parent_replaced_as_its_lease_opens_the_folder_leads() {
    use std::io::Write as _;

    let fixture = Fixture::new("auto-init-relinked-at-lease-open");
    let team = fixture.base.join("team");
    let checked = team.join("app");
    let other = fixture.base.join("other");
    let elsewhere = other.join("app");
    fs::create_dir_all(&checked).unwrap();
    fs::write(checked.join("main.rs"), "pub fn main_entry() {}\n").unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.rs"), "pub fn note() {}\n").unwrap();
    let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
    let (barrier, address) = lease_barrier();
    let mut command = fixture.command(
        &fixture.base,
        &["init", checked.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity())
        .env(BARRIER_CHECKPOINT, "project-root-opening")
        .env(BARRIER_ADDR, &address);

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    let mut release = parked_at(&barrier, b'O', &mut child);
    fs::rename(&team, fixture.base.join("team.orig")).expect("move the checked parent");
    std::os::unix::fs::symlink(&other, &team).expect("link the parent's name elsewhere");
    release.write_all(b"R").expect("release the lease barrier");
    let run = finish(child, started);

    assert!(
        fs::symlink_metadata(elsewhere.join(".codegraph")).is_err(),
        "nothing may be created in the folder the link leads to"
    );
    assert!(
        fs::symlink_metadata(fixture.base.join("team.orig/app/.codegraph")).is_err(),
        "nothing may be created in the folder the session checked"
    );
    assert_eq!(
        run.status.code(),
        Some(1),
        "the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
}

/// The sorted names in `dir`.
#[cfg(unix)]
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("list the index directory")
        .map(|entry| {
            entry
                .expect("read an index directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// Two folders of the same name, `team/app` and `other/app` under the
/// fixture, each with one source file and an index directory that holds only
/// `config.toml`: no lock and no state, so taking the index lease takes the
/// index directory over and adds the lock to it.
#[cfg(unix)]
fn lockless_twin_folders(fixture: &Fixture) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let team = fixture.base.join("team");
    let checked = team.join("app");
    let other = fixture.base.join("other");
    let elsewhere = other.join("app");
    for (folder, file, body) in [
        (&checked, "main.rs", "pub fn main_entry() {}\n"),
        (&elsewhere, "notes.rs", "pub fn note() {}\n"),
    ] {
        fs::create_dir_all(folder.join(".codegraph")).unwrap();
        fs::write(
            folder.join(".codegraph/config.toml"),
            "[app]\nname = \"app\"\n",
        )
        .unwrap();
        fs::write(folder.join(file), body).unwrap();
    }
    (team, checked, other, elsewhere)
}

/// The folder the session checked holds an index directory with only
/// `config.toml`, which the rebuild of the automatic initialization takes
/// over. Its parent became a link to another directory after the rebuild
/// compared the folder for the last time before its lease, while taking the
/// lease went to add the lock, so the same path now leads to another folder of
/// the same name whose index directory holds only `config.toml` too. The
/// rebuild refuses and adds the lock to neither. The `init` stops right before
/// the takeover opens the folder while the test swaps the parent.
#[cfg(unix)]
#[test]
fn auto_init_adds_no_lock_where_a_parent_replaced_as_its_takeover_opens_the_folder_leads() {
    use std::io::Write as _;

    let fixture = Fixture::new("auto-init-relinked-at-takeover-open");
    let (team, checked, other, elsewhere) = lockless_twin_folders(&fixture);
    let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
    let (barrier, address) = lease_barrier();
    let mut command = fixture.command(
        &fixture.base,
        &["init", checked.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity())
        .env(BARRIER_CHECKPOINT, "project-root-opening")
        .env(BARRIER_ADDR, &address);

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    let mut release = parked_at(&barrier, b'O', &mut child);
    fs::rename(&team, fixture.base.join("team.orig")).expect("move the checked parent");
    std::os::unix::fs::symlink(&other, &team).expect("link the parent's name elsewhere");
    release.write_all(b"R").expect("release the lease barrier");
    let run = finish(child, started);

    assert_eq!(
        names_in(&elsewhere.join(".codegraph")),
        ["config.toml"],
        "no lock may be added in the folder the link leads to"
    );
    assert_eq!(
        names_in(&fixture.base.join("team.orig/app/.codegraph")),
        ["config.toml"],
        "no lock may be added in the folder the session checked"
    );
    assert_eq!(
        run.status.code(),
        Some(1),
        "the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
}

/// A plain `init` of a folder whose index directory holds only
/// `config.toml`, which taking the index lease takes over. The folder's parent
/// became a link to another directory as the takeover went to add the lock, so
/// the same path now leads to another folder of the same name whose index
/// directory holds only `config.toml` too. The `init` fails and writes nothing
/// in either folder: no lock, database or state. It stops right before the
/// takeover opens the folder while the test swaps the parent.
#[cfg(unix)]
#[test]
fn init_adds_no_lock_where_a_parent_replaced_as_its_takeover_opens_the_folder_leads() {
    use std::io::Write as _;

    let fixture = Fixture::new("init-relinked-at-takeover-open");
    let (team, checked, other, elsewhere) = lockless_twin_folders(&fixture);
    let (barrier, address) = lease_barrier();
    let mut command = fixture.command(
        &fixture.base,
        &["init", checked.to_str().expect("UTF-8 project path")],
    );
    command
        .env(BARRIER_CHECKPOINT, "project-root-opening")
        .env(BARRIER_ADDR, &address);

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    let mut release = parked_at(&barrier, b'O', &mut child);
    fs::rename(&team, fixture.base.join("team.orig")).expect("move the checked parent");
    std::os::unix::fs::symlink(&other, &team).expect("link the parent's name elsewhere");
    release.write_all(b"R").expect("release the lease barrier");
    let run = finish(child, started);

    assert_eq!(
        names_in(&elsewhere.join(".codegraph")),
        ["config.toml"],
        "nothing may be added in the folder the link leads to"
    );
    assert_eq!(
        names_in(&fixture.base.join("team.orig/app/.codegraph")),
        ["config.toml"],
        "nothing may be added in the folder the init resolved"
    );
    assert_eq!(
        run.status.code(),
        Some(1),
        "the init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is no longer the project folder its index paths were resolved for"),
        "the error must say that the project folder was replaced: {body}"
    );
}

/// The parent of the folder the session checked became a link to another
/// directory after the rebuild of the automatic initialization took the
/// exclusive index lease in the folder. Checking under the lease, the rebuild
/// refuses: no database and no index state are written, neither in the folder
/// the link leads to nor in the one the session checked, where only what
/// taking the lease created stays. The `init` stops right after it takes the
/// lease while the test swaps the parent.
#[cfg(unix)]
#[test]
fn auto_init_writes_no_index_where_a_parent_replaced_under_its_lease_leads() {
    use std::io::Write as _;

    let fixture = Fixture::new("auto-init-relinked-under-lease");
    let team = fixture.base.join("team");
    let checked = team.join("app");
    let other = fixture.base.join("other");
    let elsewhere = other.join("app");
    fs::create_dir_all(&checked).unwrap();
    fs::write(checked.join("main.rs"), "pub fn main_entry() {}\n").unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.rs"), "pub fn note() {}\n").unwrap();
    let paths = IndexPaths::resolve(&checked, None).expect("resolve the checked folder");
    let elsewhere_paths = IndexPaths::resolve(&elsewhere, None).expect("resolve the other folder");
    let (barrier, address) = lease_barrier();
    let mut command = fixture.command(
        &fixture.base,
        &["init", checked.to_str().expect("UTF-8 project path")],
    );
    command
        .env("CODEGRAPH_AUTO_INIT_INTERNAL", "1")
        .env(CHECKED_IDENTITY, paths.project_identity())
        .env(BARRIER_MODE, "exclusive")
        .env(BARRIER_ADDR, &address);

    let started = Instant::now();
    let mut child = command.spawn().expect("spawn codegraph");
    let mut release = parked_at(&barrier, b'X', &mut child);
    fs::rename(&team, fixture.base.join("team.orig")).expect("move the checked parent");
    std::os::unix::fs::symlink(&other, &team).expect("link the parent's name elsewhere");
    release.write_all(b"R").expect("release the lease barrier");
    let run = finish(child, started);

    assert_eq!(
        run.status.code(),
        Some(1),
        "the automatic init must fail\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    let body = error_body(&run);
    assert!(
        body.contains("is not the folder the MCP session checked"),
        "the error must say that the folder is not the one the session checked: {body}"
    );
    assert!(
        !elsewhere_paths.current_db().exists(),
        "no database may be written in the folder the link leads to"
    );
    for slot in elsewhere_paths.state_slots() {
        assert!(
            fs::symlink_metadata(&slot).is_err(),
            "no state may be published in the folder the link leads to, but {} exists",
            slot.display()
        );
    }
    let moved_root = fixture.base.join("team.orig/app/.codegraph");
    let names = paths
        .state_slots()
        .map(|slot| slot.file_name().unwrap().to_owned());
    for name in names
        .iter()
        .chain([paths.current_db().file_name().unwrap().to_owned()].iter())
    {
        assert!(
            fs::symlink_metadata(moved_root.join(name)).is_err(),
            "nothing but the lease's own files may stay in the folder the session checked, \
             but {} exists",
            moved_root.join(name).display()
        );
    }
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

/// Make `project` a git work tree with one commit, so a full build or sync
/// captures git before it scans.
#[cfg(unix)]
fn commit_all(project: &Path) {
    for args in [
        &["init", "-q"][..],
        &["add", "-A"][..],
        &[
            "-c",
            "user.name=CodeGraph Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-q",
            "-m",
            "corpus",
        ][..],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(project)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", project)
            .stdout(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?}: {status}");
    }
}

/// A `git` for one process: it marks `marker` and waits three seconds before
/// `git status`, then runs the real git. A command that runs `git status`
/// under the index lease holds the lease that long.
#[cfg(unix)]
fn slow_git_status(dir: &Path, marker: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    let real = String::from_utf8(
        Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("find git")
            .stdout,
    )
    .expect("UTF-8 git path");
    let real = real.trim();
    assert!(!real.is_empty(), "git must be on PATH");
    fs::create_dir_all(dir).unwrap();
    let script = dir.join("git");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nfor arg in \"$@\"; do\n  if [ \"$arg\" = status ]; then\n    : > '{}'\n    \
             sleep 3\n    break\n  fi\ndone\nexec '{}' \"$@\"\n",
            marker.display(),
            real
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    wait_until_executable(&script);
    dir.to_path_buf()
}

/// Run a just-written executable once (`--version`, which marks nothing),
/// retrying while the kernel reports it busy: another thread of this test
/// binary may fork while the script is still open for writing, and the child
/// holds the inherited descriptor until it execs.
#[cfg(unix)]
fn wait_until_executable(script: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match Command::new(script)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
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

#[cfg(unix)]
#[test]
fn init_rebuilds_an_uninitialized_index_while_a_sync_refuses_it() {
    let fixture = Fixture::new("tombstone-sync");
    let project = fixture.project();
    write_corpus(&project, KILLED_INIT_FILES);
    commit_all(&project);
    let paths = fixture.paths();
    let project_arg = project.to_str().expect("UTF-8 project path");

    // An index removed with `uninit --force`, then an `init` that did not
    // finish: `building` beside the tombstone, which only `init` removes.
    let built = run(fixture.command(&fixture.base, &["init", project_arg]));
    assert!(built.status.success(), "{}", built.stderr);
    let removed = run(fixture.command(&fixture.base, &["uninit", "--force", project_arg]));
    assert!(removed.status.success(), "{}", removed.stderr);
    let first = fixture
        .command(&fixture.base, &["init", project_arg])
        .spawn()
        .expect("spawn the init to kill");
    kill_while_building(first, &paths);
    assert!(
        paths.tombstone().exists(),
        "the killed init must leave the tombstone"
    );

    let marker = fixture.base.join("git-status-started");
    let slow_git = slow_git_status(&fixture.base.join("slow-git"), &marker);
    let mut sync = fixture.command(&fixture.base, &["sync", project_arg]);
    sync.env(
        "PATH",
        format!(
            "{}:{}",
            slow_git.display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    );
    let sync_started = Instant::now();
    let mut sync = sync.spawn().expect("spawn sync");
    // The sync either reaches `git status`, holding the lease, or ends first.
    while !marker.exists() && sync.try_wait().expect("poll sync").is_none() {
        assert!(
            sync_started.elapsed() < RUN_WATCHDOG,
            "sync neither ran git nor ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let init = run(fixture.command(&fixture.base, &["init", project_arg]));
    let sync = finish(sync, sync_started);

    assert!(
        init.status.success(),
        "init must rebuild the index while the sync refuses it: {}\nstdout:\n{}\nstderr:\n{}",
        init.status,
        init.stdout,
        init.stderr
    );
    assert_eq!(
        init.stderr.lines().next(),
        Some(unfinished_note(&project).as_str()),
        "{}",
        init.stderr
    );
    assert_eq!(Store::extraction_status(&paths), ExtractionStatus::Current);
    assert!(!paths.tombstone().exists(), "init removes the tombstone");
    assert!(
        !marker.exists(),
        "the sync must refuse before it runs git status"
    );
    assert!(
        sync.status.code() == Some(1)
            && sync
                .stderr
                .contains("only an explicit `init` may rebuild it"),
        "the sync must refuse the uninitialized index: {}\nstderr:\n{}",
        sync.status,
        sync.stderr
    );
}
