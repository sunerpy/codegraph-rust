//! A path argument whose bytes are not UTF-8, as a Linux file name may hold:
//! `codegraph init <folder>` indexes such a folder, as it does when it runs
//! inside it, instead of ending in a panic before it reads its arguments. The
//! `init` an MCP session's automatic initialization starts and the
//! `serve --mcp --path <root>` a daemon start runs pass their folder the same
//! way. `codegraph status <folder> --json` reports such a folder, before and
//! after `init`, with the name read the way the text output reads it, instead
//! of ending in a panic. macOS (APFS) refuses such a name, so this runs on
//! Linux only.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::{ExtractionStatus, Store};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// A temporary directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "cg-non-utf8-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `codegraph` with a private home and registries of its own, no daemon, and
/// none of the CodeGraph settings a developer's shell may set.
fn codegraph(scratch: &Scratch) -> Command {
    let mut command = Command::new(bin());
    command
        .env("HOME", scratch.path().join("home"))
        .env("XDG_CONFIG_HOME", scratch.path().join("xdg"))
        .env(
            "CODEGRAPH_MCP_REGISTRY_DIR",
            scratch.path().join("mcp-registry"),
        )
        .env(
            "CODEGRAPH_HTTP_REGISTRY_DIR",
            scratch.path().join("http-registry"),
        )
        .env("CODEGRAPH_NO_DAEMON", "1")
        .env("CODEGRAPH_NO_WATCH", "1")
        .stdin(Stdio::null());
    for name in [
        "CODEGRAPH_DIR",
        "CODEGRAPH_MCP_AUTO_INIT",
        "CODEGRAPH_AUTO_INIT_INTERNAL",
        "CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY",
        "CODEGRAPH_DAEMON_INTERNAL",
        "CODEGRAPH_DEBUG",
        "RUST_LOG",
    ] {
        command.env_remove(name);
    }
    command
}

#[test]
fn init_indexes_a_folder_whose_name_is_not_utf8() {
    let scratch = Scratch::new("init");
    fs::create_dir_all(scratch.path().join("home")).unwrap();
    // `café` with its `é` in Latin-1: one byte, 0xE9, that is not UTF-8.
    let project = scratch.path().join(OsStr::from_bytes(b"caf\xE9"));
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("main.rs"),
        "pub fn greet() -> &'static str { \"hello\" }\n",
    )
    .unwrap();

    let output = codegraph(&scratch)
        .arg("init")
        .arg(&project)
        .output()
        .expect("run codegraph init");
    assert!(
        output.status.success(),
        "init of a folder whose name is not UTF-8 exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let paths = IndexPaths::resolve(&project, None).expect("resolve the folder's index");
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Current,
        "init built the folder's index"
    );
}

/// A folder whose name ends in the byte 0xFF, which no UTF-8 text holds, with
/// one source file.
fn folder_ending_in_ff(scratch: &Scratch) -> PathBuf {
    fs::create_dir_all(scratch.path().join("home")).unwrap();
    let project = scratch.path().join(OsStr::from_bytes(b"project\xFF"));
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("main.rs"),
        "pub fn greet() -> &'static str { \"hello\" }\n",
    )
    .unwrap();
    project
}

/// `status <project> --json` exits 0 with one JSON object on stdout whose
/// `projectPath` is the folder's path with its last byte read as U+FFFD, as
/// the text output reads it.
#[track_caller]
fn assert_status_json_reports(scratch: &Scratch, project: &Path, initialized: bool) {
    let output = codegraph(scratch)
        .arg("status")
        .arg(project)
        .arg("--json")
        .output()
        .expect("run codegraph status --json");
    assert!(
        output.status.success(),
        "status --json of a folder whose name is not UTF-8 exited with {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let status: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
            panic!(
                "status --json prints JSON ({error}):\n{}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
    assert_eq!(status["initialized"], initialized, "{status}");
    let reported = status["projectPath"]
        .as_str()
        .unwrap_or_else(|| panic!("projectPath is a string: {status}"));
    assert!(
        reported.ends_with("project\u{FFFD}"),
        "projectPath ends with the folder name, its last byte as U+FFFD: {status}"
    );
    assert_eq!(reported, project.to_string_lossy(), "{status}");
}

#[test]
fn status_json_reports_an_uninitialized_folder_whose_name_is_not_utf8() {
    let scratch = Scratch::new("status-uninit");
    let project = folder_ending_in_ff(&scratch);
    assert_status_json_reports(&scratch, &project, false);
}

#[test]
fn status_json_reports_an_indexed_folder_whose_name_is_not_utf8() {
    let scratch = Scratch::new("status-init");
    let project = folder_ending_in_ff(&scratch);
    let init = codegraph(&scratch)
        .arg("init")
        .arg(&project)
        .output()
        .expect("run codegraph init");
    assert!(
        init.status.success(),
        "init: {:?}\nstderr:\n{}",
        init.status,
        String::from_utf8_lossy(&init.stderr)
    );
    assert_status_json_reports(&scratch, &project, true);
}
