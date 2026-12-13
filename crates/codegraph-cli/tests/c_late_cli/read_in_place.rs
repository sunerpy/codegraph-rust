//! The read commands leave an index's database as it was: `status --json`,
//! `search`, `callers`, `node` and `explore` over an indexed project answer,
//! and afterwards `codegraph.db` holds the same bytes with the same
//! modification time, with no `-wal`, `-shm` or `-journal` beside it.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// The mini fixture's source, indexed, in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn indexed() -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-read-in-place-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        fs::create_dir_all(base.join("home")).unwrap();
        copy_tree(&mini_fixture(), &project);
        let fixture = Self { base, project };
        let init = fixture.run(&["init", fixture.project_arg()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    fn project_arg(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    fn db(&self) -> PathBuf {
        IndexPaths::resolve(&self.project, None)
            .expect("the project's index paths")
            .current_db()
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .args(args)
            .current_dir(&self.base)
            .env("HOME", self.base.join("home"))
            .env("USERPROFILE", self.base.join("home"))
            .env("XDG_CONFIG_HOME", self.base.join("xdg"))
            .env("HERMES_HOME", self.base.join("hermes"))
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn mini_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("codegraph-cli is under crates/")
        .join("codegraph-bench")
        .join("fixtures")
        .join("mini")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let source = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&source, &target);
        } else {
            fs::copy(&source, &target).unwrap();
        }
    }
}

fn describe(output: &Output) -> String {
    format!(
        "{}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout).trim(),
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or_else(|error| panic!("the modification time of {}: {error}", path.display()))
}

#[test]
fn read_commands_leave_the_database_bytes_and_modification_time_as_they_were() {
    let fixture = Fixture::indexed();
    let db = fixture.db();
    let bytes = fs::read(&db).expect("read the database");
    let mtime = modified(&db);
    let project = fixture.project_arg();

    for (args, answers) in [
        (
            vec!["status", project, "--json"],
            "\"extractionStatus\":\"current\"",
        ),
        (vec!["search", "add", "-p", project], "add"),
        (vec!["callers", "add", "-p", project], "increment"),
        (vec!["node", "Counter", "-p", project], "Counter"),
        (
            vec!["explore", "how does Counter add", "-p", project],
            "add",
        ),
    ] {
        let output = fixture.run(&args);
        let stdout = String::from_utf8_lossy(&output.stdout).replace(": ", ":");
        assert!(
            output.status.success() && stdout.contains(answers),
            "{args:?} answers with {answers:?}: {}",
            describe(&output)
        );
        assert!(
            fs::read(&db).expect("read the database") == bytes,
            "{args:?} changed the database's bytes"
        );
        assert_eq!(modified(&db), mtime, "{args:?}: the modification time");
        for suffix in ["-wal", "-shm", "-journal"] {
            let left = sidecar(&db, suffix);
            assert!(
                fs::symlink_metadata(&left).is_err(),
                "{args:?} left {}",
                left.display()
            );
        }
    }
}
