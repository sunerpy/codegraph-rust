//! The row the index keeps for a source file it could not read, as the viewer
//! shows it.
//!
//! A read refused for a reason other than the file's absence (here the file's
//! mode denies it) leaves a row with size -1, an empty content hash, the error
//! `read failed: <kind>` and no node. The file view shows that row as stored
//! and does not call the file changed on disk; the file-code view says the
//! file could not be read; the stats count the row; a name with `%` answers as
//! any other name. Once the file reads again it shows as changed on disk until
//! the next sync, after which it answers as in an index built while it could
//! be read. What `/api/source` answers for such a row, and what a file in a
//! directory this process cannot search gets, is not pinned here.
//!
//! Root reads a file whatever its mode, so run as root each test says so and
//! checks nothing.

#![cfg(unix)]

mod support;

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use serde_json::{Value, json};
use support::{Project, encode};

const OPEN_TS: &str = "export function opened() { return 1; }\n";
const LOCKED_TS: &str = "export function locked() { return 2; }\n";
const PERCENT_TS: &str = "export function hundred() { return 3; }\n";

/// The files this process cannot read, with their text.
const UNREADABLE: [(&str, &str); 2] = [("src/locked.ts", LOCKED_TS), ("src/100%.ts", PERCENT_TS)];

/// The `errors` of the row a denied read leaves.
const DENIED: &str = "read failed: PermissionDenied";

/// The project's files: one readable, then the [`UNREADABLE`] ones.
fn files() -> Vec<(&'static str, &'static str)> {
    let mut files = vec![("src/open.ts", OPEN_TS)];
    files.extend(UNREADABLE);
    files
}

/// Puts a file's mode back when dropped, also when a test fails.
struct RestoreMode {
    path: PathBuf,
    mode: u32,
}

impl RestoreMode {
    fn restore(&self) {
        std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode))
            .expect("put the file's mode back");
    }
}

impl Drop for RestoreMode {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

/// A project with one readable file and the [`UNREADABLE`] ones at mode 000,
/// indexed. The modes go back before the project is removed.
struct Indexed {
    restore: Vec<RestoreMode>,
    project: Project,
}

impl Indexed {
    /// `None`, after saying so, when the mode does not keep this process from
    /// reading a file (running as root).
    fn new(test: &str) -> Option<Self> {
        let project = Project::new(&files());
        let restore = UNREADABLE
            .iter()
            .map(|(file, _)| {
                let path = project.root().join(file);
                let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
                RestoreMode { path, mode }
            })
            .collect();
        let indexed = Self { restore, project };
        if std::fs::read(&indexed.restore[0].path).is_ok() {
            eprintln!(
                "[{test}] skipped: a mode 000 file can still be read (running as root), so no \
                 file can be made unreadable"
            );
            return None;
        }
        indexed.project.index();
        Some(indexed)
    }

    fn make_readable(&self) {
        for restore in &self.restore {
            restore.restore();
        }
    }
}

/// `/api/<endpoint>/<path>`, each segment encoded as the viewer encodes it.
fn route(endpoint: &str, file: &str) -> String {
    let segments: Vec<String> = file.split('/').map(encode).collect();
    format!("/api/{endpoint}/{}", segments.join("/"))
}

/// An answer about one file with its `timing` and the record's `fields` set
/// aside: how long a request took differs between any two of them.
fn without(mut answer: Value, fields: &[&str]) -> Value {
    answer
        .as_object_mut()
        .expect("an answer object")
        .remove("timing");
    let file = answer["file"].as_object_mut().expect("a file record");
    for field in fields {
        file.remove(*field);
    }
    answer
}

/// What tells the rows of two files in the same state apart: the path and
/// when the row was written.
const NAME: &[&str] = &["path", "indexedAt"];
/// What tells one file's rows in two indexes apart: when the row was written
/// and the file's modification time.
const TIMES: &[&str] = &["indexedAt", "modifiedAt"];

/// The row is shown as the index stored it, the file-code view says the file
/// could not be read, the stats count the row, and the `%` name answers as
/// the plain one.
#[tokio::test]
async fn shows_the_row_of_a_file_it_could_not_read_as_the_index_stored_it() {
    let Some(indexed) = Indexed::new("shows_the_row_of_a_file_it_could_not_read") else {
        return;
    };
    let viewer = indexed.project.viewer();

    let stats = viewer.json("/api/stats").await;
    assert_eq!(stats["graph"]["files"], 3, "{}", stats["graph"]);
    assert_eq!(
        stats["graph"]["filesByLanguage"],
        json!({ "typescript": 3 }),
        "{}",
        stats["graph"]
    );

    let (plain, _) = UNREADABLE[0];
    let view = viewer.json(&route("file", plain)).await;
    assert_eq!(view["file"]["size"], -1, "{view}");
    assert_eq!(view["file"]["errors"], json!([DENIED]), "{view}");
    assert_eq!(view["drift"], false, "{view}");

    let code = viewer.json(&route("filecode", plain)).await;
    assert_eq!(code["drift"], true, "{code}");
    assert!(
        code["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("could not be read")),
        "{code}"
    );
    assert!(code["file"]["totalLines"].is_null(), "{code}");

    let (percent, _) = UNREADABLE[1];
    for endpoint in ["file", "filecode"] {
        let expected = without(viewer.json(&route(endpoint, plain)).await, NAME);
        let answer = without(viewer.json(&route(endpoint, percent)).await, NAME);
        assert_eq!(answer, expected, "{endpoint}");
    }
}

/// A row the next sync has not replaced no longer matches the file once it
/// reads again; after that sync the file answers as it does in an index built
/// while it could be read.
#[tokio::test]
async fn shows_such_a_file_as_changed_once_it_reads_and_as_any_other_after_a_sync() {
    let Some(indexed) = Indexed::new("shows_such_a_file_as_changed_once_it_reads") else {
        return;
    };
    let viewer = indexed.project.viewer();
    indexed.make_readable();

    for (file, _) in UNREADABLE {
        let view = viewer.json(&route("file", file)).await;
        assert_eq!(view["drift"], true, "{file}: {view}");
        let code = viewer.json(&route("filecode", file)).await;
        assert_eq!(code["drift"], true, "{file}: {code}");
    }

    indexed.project.index();
    let readable = Project::indexed(&files());
    let fresh = readable.viewer();
    for (file, _) in UNREADABLE {
        for endpoint in ["file", "filecode"] {
            let answer = without(viewer.json(&route(endpoint, file)).await, TIMES);
            let expected = without(fresh.json(&route(endpoint, file)).await, TIMES);
            assert_eq!(answer, expected, "{endpoint} {file}");
        }
    }
}
