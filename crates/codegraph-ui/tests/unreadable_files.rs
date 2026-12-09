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
//! be read. `/api/source` answers such a row with no source and the reason
//! the file-code view gives, as it answers a file no longer on disk, rather
//! than with a server error. A file in a directory this process cannot search
//! is refused, saying that whether it lies inside the project could not be
//! checked rather than that it lies outside.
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

/// `/api/source?file=<file>` plus `extra`, the value encoded as the viewer
/// encodes it.
fn source_route(file: &str, extra: &str) -> String {
    format!("/api/source?file={}{extra}", encode(file))
}

/// A source answer with the path and when the row was written set aside.
fn source_without_name(mut answer: Value) -> Value {
    let object = answer.as_object_mut().expect("an answer object");
    object.remove("file");
    object.remove("indexedAt");
    answer
}

/// The source of a file the index could not read is answered as the source
/// of a file no longer on disk is: no lines, `showing: none`, drift, and the
/// reason the file-code view gives. `ondrift=current` has no bytes to serve
/// either. The `%` name answers as the plain one, and a readable file still
/// gets its lines.
#[tokio::test]
async fn answers_the_source_of_such_a_file_with_none_rather_than_a_server_error() {
    let Some(indexed) = Indexed::new("answers_the_source_of_such_a_file_with_none") else {
        return;
    };
    let viewer = indexed.project.viewer();

    let (plain, _) = UNREADABLE[0];
    for extra in ["", "&ondrift=current"] {
        let path = source_route(plain, extra);
        let reply = viewer.get(&path).await;
        assert_eq!(reply.status, 200, "{path}: {}", reply.text());
        let answer = reply.json();
        assert_eq!(answer["file"], plain, "{path}: {answer}");
        assert_eq!(answer["showing"], "none", "{path}: {answer}");
        assert_eq!(answer["drift"], true, "{path}: {answer}");
        assert!(
            answer["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("could not be read")),
            "{path}: {answer}"
        );
        assert!(answer.get("lines").is_none(), "{path}: {answer}");
        assert!(answer["totalLines"].is_null(), "{path}: {answer}");
    }

    let (percent, _) = UNREADABLE[1];
    for extra in ["", "&ondrift=current"] {
        let expected = source_without_name(viewer.json(&source_route(plain, extra)).await);
        let answer = source_without_name(viewer.json(&source_route(percent, extra)).await);
        assert_eq!(answer, expected, "{percent}{extra}");
    }

    let open = viewer.json(&source_route("src/open.ts", "")).await;
    assert_eq!(open["showing"], "indexed", "{open}");
    assert_eq!(open["drift"], false, "{open}");
    assert_eq!(open["lines"], json!([OPEN_TS.trim_end()]), "{open}");
}

/// A file in a directory this process may list but not search (mode 0600)
/// cannot be resolved to its real path, so whether it is a link out of the
/// project cannot be checked: all three file endpoints refuse it (HTTP 403),
/// saying exactly that rather than that the file lies outside the project.
#[tokio::test]
async fn refuses_a_file_in_a_directory_it_cannot_search_saying_why() {
    let project = Project::new(&[("src/open.ts", OPEN_TS), ("src/dir/b.ts", LOCKED_TS)]);
    let dir = project.root().join("src/dir");
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o7777;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Declared after the project, so dropped first: the mode goes back
    // before the project is removed.
    let _restore = RestoreMode {
        path: dir.clone(),
        mode,
    };
    if std::fs::metadata(dir.join("b.ts")).is_ok() {
        eprintln!(
            "[refuses_a_file_in_a_directory_it_cannot_search] skipped: a mode 0600 directory \
             can still be searched (running as root)"
        );
        return;
    }
    project.index();
    let viewer = project.viewer();

    let file = "src/dir/b.ts";
    for path in [
        route("file", file),
        route("filecode", file),
        source_route(file, ""),
    ] {
        let reply = viewer.get(&path).await;
        assert_eq!(reply.status, 403, "{path}: {}", reply.text());
        let answer = reply.json();
        assert_eq!(answer["code"], "refused", "{path}: {answer}");
        let error = answer["error"].as_str().unwrap_or_default();
        assert!(!error.contains("outside the project"), "{path}: {answer}");
        assert!(error.contains("could not be checked"), "{path}: {answer}");
        assert!(error.contains(file), "{path}: {answer}");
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

    for (file, text) in UNREADABLE {
        let view = viewer.json(&route("file", file)).await;
        assert_eq!(view["drift"], true, "{file}: {view}");
        let code = viewer.json(&route("filecode", file)).await;
        assert_eq!(code["drift"], true, "{file}: {code}");
        let omitted = viewer.json(&source_route(file, "")).await;
        assert_eq!(omitted["showing"], "none", "{file}: {omitted}");
        assert!(
            omitted["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("changed on disk")),
            "{file}: {omitted}"
        );
        let current = viewer.json(&source_route(file, "&ondrift=current")).await;
        assert_eq!(current["showing"], "current", "{file}: {current}");
        assert_eq!(current["drift"], true, "{file}: {current}");
        assert_eq!(
            current["lines"],
            json!([text.trim_end()]),
            "{file}: {current}"
        );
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
