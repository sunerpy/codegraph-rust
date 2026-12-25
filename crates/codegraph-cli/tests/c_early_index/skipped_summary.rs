//! The summary `init` and `index` print when every source file was skipped.
//!
//! A source file over `max_file_size` is recorded by its size alone and
//! counted among the skipped files, as a file the index cannot read is. When
//! every source file is skipped, the summary on standard output says that no
//! file could be indexed, not that none was found, and then counts the
//! skipped files. A file over the limit is no file the index could not read,
//! so no warning names it. The Unix-only `unreadable_source` module covers
//! the unreadable files; this one needs no file mode and runs everywhere.
//!
//! Every command runs with `CODEGRAPH_NO_DAEMON=1`, `CODEGRAPH_NO_WATCH=1`,
//! and its own home and MCP and HTTP registries.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

/// An index root configuration whose `max_file_size` keeps the source file
/// of [`oversize_source`] out of extraction.
const SIZE_LIMIT_CONFIG: &str =
    "[app]\nname = \"skipped-summary\"\n\n[indexing]\nmax_file_size = 4096\n";

/// A TypeScript module of 10,000 bytes, over the limit of
/// [`SIZE_LIMIT_CONFIG`].
fn oversize_source() -> String {
    "export const filler = 1;\n".repeat(400)
}

/// What a finished command printed.
struct Printed {
    stdout: String,
    stderr: String,
}

/// A project in a new directory under the system temp dir, beside its own
/// home and registries, all removed with it.
struct Project {
    scratch: PathBuf,
    root: PathBuf,
}

impl Project {
    /// A project of `files`, each a project-relative path and its content,
    /// not indexed yet.
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let scratch = loop {
            let path = std::env::temp_dir().join(format!(
                "cg-skipped-summary-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create {}: {error}", path.display()),
            }
        };
        let root = scratch.join("project");
        fs::create_dir_all(&root).expect("create the project");
        fs::create_dir(scratch.join("home")).expect("create the home directory");
        for &(relative, content) in files {
            let path = relative
                .split('/')
                .fold(root.clone(), |path, part| path.join(part));
            fs::create_dir_all(path.parent().expect("a project file has a directory"))
                .expect("create a project directory");
            fs::write(&path, content).unwrap_or_else(|error| panic!("write {relative}: {error}"));
        }
        Self { scratch, root }
    }

    /// The built binary with no inherited index directory, config or log
    /// filter; its own home and registries; no daemon and no watcher.
    fn command(&self) -> Command {
        let home = self.scratch.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
            .env_remove("CODEGRAPH_DIR")
            .env_remove("APP_CONFIG")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", self.scratch.join("xdg"))
            .env(
                "CODEGRAPH_MCP_REGISTRY_DIR",
                self.scratch.join("mcp-registry"),
            )
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.scratch.join("http-registry"),
            )
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1");
        command
    }

    /// Run `codegraph <args> <project>`; it must exit 0.
    #[track_caller]
    fn run(&self, args: &[&str]) -> Printed {
        let output = self
            .command()
            .args(args)
            .arg(&self.root)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("codegraph {args:?}: spawn: {error}"));
        let printed = Printed {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        assert!(
            output.status.success(),
            "codegraph {} <project>: {}\n--- stdout\n{}--- stderr\n{}",
            args.join(" "),
            output.status,
            printed.stdout,
            printed.stderr.escape_debug()
        );
        printed
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.scratch);
    }
}

/// The project's only source file is over `max_file_size`: the summary of
/// `init` and of `index --force` says that no file could be indexed and
/// counts the one skipped file, and no warning calls it unreadable.
#[test]
fn a_project_whose_only_source_file_is_over_the_size_limit_says_none_could_be_indexed() {
    let source = oversize_source();
    assert!(source.len() > 4096, "the source file must exceed the limit");
    let project = Project::new(&[
        (".codegraph/config.toml", SIZE_LIMIT_CONFIG),
        ("src/huge.ts", &source),
    ]);
    let initialized = format!("Initialized in {}", project.root.display());
    for args in [&["init"][..], &["index", "--force"][..]] {
        let when = args.join(" ");
        let printed = project.run(args);
        let mut expected = vec!["No files could be indexed", "Skipped 1 files"];
        if args == ["init"] {
            expected.insert(0, initialized.as_str());
        }
        assert_eq!(
            printed.stdout.lines().collect::<Vec<_>>(),
            expected,
            "{when}: standard output"
        );
        assert!(
            !printed.stderr.contains("could not be read"),
            "{when}: no warning calls a file over the limit unreadable:\n{}",
            printed.stderr.escape_debug()
        );
    }
}
