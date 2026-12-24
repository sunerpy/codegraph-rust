//! `codegraph callers`, `callees` and `impact` name the files of their answer
//! that changed on disk after they were last indexed (upstream `619b5a62`,
//! #3344).
//!
//! These commands print line numbers straight from the index. After a file is
//! edited, and before a sync, those lines can point at other code: the MCP
//! views said so, while these three printed the old lines as current, exited
//! 0 and left stderr and `--json` without a mark. Each now checks every file
//! whose lines it prints against the size, mtime and content hash the index
//! keeps, and names a file that changed or is gone in one warning line on
//! stderr, with or without `--json`, so stdout stays as it was. Under `--json`
//! every entry that carries a `filePath` also carries `changedOnDisk`.
//!
//! The fixture is upstream's `__tests__/cli-line-drift.test.ts`, with its
//! `HELPER` and `DIRECT` sources as they are. Every `codegraph` here runs with
//! a private `HOME`, registries of its own and no daemon.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

/// Upstream's `HELPER`.
const HELPER: &str = "export function plainHelper(m: { name: string }) { return m.name; }\n";

/// Upstream's `DIRECT`.
const DIRECT: &str = concat!(
    "import { plainHelper } from './helper';\n",
    "export function direct(m: { name: string }) { return plainHelper(m); }\n",
    "export function main() { return direct({ name: 'a' }); }\n",
);

/// The three commands and the symbol each asks about, as upstream runs them.
const COMMANDS: [(&str, &str); 3] = [
    ("callers", "plainHelper"),
    ("callees", "direct"),
    ("impact", "plainHelper"),
];

/// The warning once `src/direct.ts` changed.
const DIRECT_WARNING: &str = "warning: src/direct.ts changed on disk after it was last indexed, so line numbers from it may be off; run `codegraph sync` to update the index";

/// What every warning about changed files says, whatever it names.
const CHANGED_ON_DISK: &str = "changed on disk after";

static NEXT_PROJECT: AtomicU32 = AtomicU32::new(0);

/// An indexed project in a scratch directory of its own.
struct Project {
    base: PathBuf,
    root: String,
}

impl Project {
    /// Upstream's fixture: `src/helper.ts` and `src/direct.ts`, indexed.
    fn upstream() -> Self {
        Self::with_files(&[("src/helper.ts", HELPER), ("src/direct.ts", DIRECT)])
    }

    fn with_files(files: &[(&str, &str)]) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-line-drift-{}-{}-{}",
            std::process::id(),
            NEXT_PROJECT.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let root = base.join("project");
        let project = Self {
            root: root.to_str().expect("a UTF-8 temp path").to_string(),
            base,
        };
        fs::create_dir_all(project.base.join("home")).unwrap();
        for (rel, body) in files {
            project.write(rel, body);
        }
        let init = project.codegraph(&["init", &project.root]);
        assert!(init.status.success(), "init: {}", describe(&init));
        project
    }

    fn path(&self, rel: &str) -> PathBuf {
        Path::new(&self.root).join(rel)
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// Shift every line of `src/direct.ts` down by three, without a sync.
    fn shift_direct(&self) {
        self.write("src/direct.ts", &format!("// a\n// b\n// c\n{DIRECT}"));
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon, no watcher and none of the switches a developer's shell may set.
    fn codegraph(&self, args: &[&str]) -> Output {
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
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `codegraph <command> <symbol> [--json] -p <root>`, which must exit 0.
    #[track_caller]
    fn ask(&self, command: &str, symbol: &str, json: bool) -> Answer {
        let mut args = vec![command, symbol];
        if json {
            args.push("--json");
        }
        self.ask_args(&args)
    }

    /// `codegraph <args> -p <root>`, which must exit 0.
    #[track_caller]
    fn ask_args(&self, args: &[&str]) -> Answer {
        let mut args = args.to_vec();
        args.extend(["-p", self.root.as_str()]);
        let output = self.codegraph(&args);
        assert!(
            output.status.success(),
            "{}: {}",
            args.join(" "),
            describe(&output)
        );
        Answer {
            what: args.join(" "),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// One finished command.
struct Answer {
    what: String,
    stdout: String,
    stderr: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| {
            panic!(
                "{}: stdout is not JSON ({error}): {}",
                self.what, self.stdout
            )
        })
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

/// Every object in `value` that carries a `filePath`, with its JSON pointer.
fn entries(value: &Value) -> Vec<(String, &Map<String, Value>)> {
    fn walk<'a>(value: &'a Value, at: String, out: &mut Vec<(String, &'a Map<String, Value>)>) {
        match value {
            Value::Object(object) => {
                if object.contains_key("filePath") {
                    out.push((at.clone(), object));
                }
                for (key, child) in object {
                    walk(child, format!("{at}/{key}"), out);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    walk(item, format!("{at}/{index}"), out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, String::new(), &mut out);
    out
}

/// `value` without any `changedOnDisk` member.
fn without_changed_on_disk(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| key.as_str() != "changedOnDisk")
                .map(|(key, child)| (key.clone(), without_changed_on_disk(child)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_changed_on_disk).collect()),
        other => other.clone(),
    }
}

/// Each entry of `answer` is marked `changedOnDisk: true` exactly when its
/// file is one of `changed`, and some entry names each of them.
#[track_caller]
fn assert_marked(what: &str, answer: &Value, changed: &[&str]) {
    let entries = entries(answer);
    assert!(
        !entries.is_empty(),
        "{what}: no entry carries a filePath: {answer}"
    );
    for (at, entry) in &entries {
        let file = entry["filePath"].as_str().unwrap_or_default();
        let expected = changed.contains(&file);
        assert_eq!(
            entry.get("changedOnDisk"),
            Some(&Value::Bool(expected)),
            "{what}: {at} ({file}) must carry changedOnDisk: {expected}: {answer}"
        );
    }
    for file in changed {
        assert!(
            entries.iter().any(|(_, entry)| entry["filePath"] == *file),
            "{what}: no entry names {file}: {answer}"
        );
    }
}

/// No entry of `answer` is marked as changed on disk.
#[track_caller]
fn assert_none_marked(what: &str, answer: &Value) {
    for (at, entry) in entries(answer) {
        assert_ne!(
            entry.get("changedOnDisk"),
            Some(&Value::Bool(true)),
            "{what}: {at} is marked changed on disk: {answer}"
        );
    }
}

/// Nothing a command answers on an untouched project mentions a change on
/// disk.
#[test]
fn an_untouched_project_gets_no_warning() {
    let project = Project::upstream();
    for (command, symbol) in COMMANDS {
        let text = project.ask(command, symbol, false);
        assert!(
            !text.stdout.contains(CHANGED_ON_DISK),
            "{}: {}",
            text.what,
            text.stdout
        );
        assert!(
            !text.stderr.contains(CHANGED_ON_DISK),
            "{}: {}",
            text.what,
            text.stderr
        );
        let json = project.ask(command, symbol, true);
        assert!(
            !json.stderr.contains(CHANGED_ON_DISK),
            "{}: {}",
            json.what,
            json.stderr
        );
        assert_none_marked(&json.what, &json.json());
    }
}

/// `command` after `src/direct.ts` moved down three lines: the warning names
/// the file, in text and under `--json`, whose entries for it are marked.
#[track_caller]
fn names_the_file_whose_lines_moved(command: &str, symbol: &str) {
    let project = Project::upstream();
    project.shift_direct();
    let text = project.ask(command, symbol, false);
    for needle in [
        "src/direct.ts changed on disk after it was last indexed",
        "codegraph sync",
    ] {
        assert!(
            text.stderr.contains(needle),
            "{}: stderr {:?}",
            text.what,
            text.stderr
        );
    }
    let json = project.ask(command, symbol, true);
    assert!(
        json.stderr
            .contains("src/direct.ts changed on disk after it was last indexed"),
        "{}: stderr {:?}",
        json.what,
        json.stderr
    );
    assert_marked(&json.what, &json.json(), &["src/direct.ts"]);
}

#[test]
fn callers_names_a_file_whose_lines_moved_since_the_last_index() {
    names_the_file_whose_lines_moved("callers", "plainHelper");
}

#[test]
fn callees_names_a_file_whose_lines_moved_since_the_last_index() {
    names_the_file_whose_lines_moved("callees", "direct");
}

#[test]
fn impact_names_a_file_whose_lines_moved_since_the_last_index() {
    names_the_file_whose_lines_moved("impact", "plainHelper");
}

/// A file written again with the same bytes and a later mtime is the file
/// the index holds: its hash decides, and it is not flagged.
#[test]
fn a_file_rewritten_with_the_same_bytes_is_not_flagged() {
    let project = Project::upstream();
    let direct = project.path("src/direct.ts");
    fs::write(&direct, DIRECT).unwrap();
    let later = SystemTime::now() + Duration::from_secs(5);
    File::options()
        .write(true)
        .open(&direct)
        .and_then(|file| file.set_modified(later))
        .expect("move the mtime of src/direct.ts");
    let text = project.ask("callers", "plainHelper", false);
    assert!(!text.stdout.contains(CHANGED_ON_DISK), "{}", text.stdout);
    assert!(!text.stderr.contains(CHANGED_ON_DISK), "{}", text.stderr);
    let json = project.ask("callers", "plainHelper", true);
    assert!(!json.stderr.contains(CHANGED_ON_DISK), "{}", json.stderr);
    assert_none_marked(&json.what, &json.json());
}

/// A file deleted since the last index is named like an edited one.
#[test]
fn a_deleted_file_is_named() {
    let project = Project::upstream();
    fs::remove_file(project.path("src/direct.ts")).unwrap();
    let text = project.ask("callers", "plainHelper", false);
    assert!(
        text.stderr
            .contains("src/direct.ts changed on disk after it was last indexed"),
        "{}: stderr {:?}",
        text.what,
        text.stderr
    );
    let json = project.ask("callers", "plainHelper", true);
    assert_marked(&json.what, &json.json(), &["src/direct.ts"]);
}

/// The text answer is byte for byte what the command printed before the edit,
/// and stderr holds one more line: the warning.
#[test]
fn text_output_is_unchanged_and_the_warning_is_one_line_on_stderr() {
    let project = Project::upstream();
    let before: Vec<Answer> = COMMANDS
        .iter()
        .map(|(command, symbol)| project.ask(command, symbol, false))
        .collect();
    project.shift_direct();
    for (before, (command, symbol)) in before.iter().zip(COMMANDS) {
        let after = project.ask(command, symbol, false);
        assert_eq!(
            after.stdout, before.stdout,
            "{}: stdout changed",
            after.what
        );
        assert!(
            !before.stderr.contains(CHANGED_ON_DISK),
            "{}",
            before.stderr
        );
        assert_eq!(
            after.stderr,
            format!("{}{DIRECT_WARNING}\n", before.stderr),
            "{}: stderr",
            after.what
        );
    }
}

/// The keys an entry of each kind has besides `changedOnDisk`.
const DEFINITION_KEYS: &[&str] = &[
    "filePath",
    "id",
    "kind",
    "language",
    "name",
    "qualifiedName",
    "startLine",
];
/// A `callers`/`callees` row also carries its call-site `lines` and whether
/// it is the symbol calling itself (`recursive`), added after `changedOnDisk`.
const RELATED_ROW_KEYS: &[&str] = &[
    "filePath",
    "id",
    "kind",
    "lines",
    "name",
    "recursive",
    "relationships",
    "startLine",
];
const RELATED_UNION_KEYS: &[&str] = &[
    "filePath",
    "kind",
    "lines",
    "name",
    "recursive",
    "relationships",
    "startLine",
];
const AFFECTED_ROW_KEYS: &[&str] = &["filePath", "id", "kind", "name", "startLine"];
const AFFECTED_UNION_KEYS: &[&str] = &["filePath", "kind", "name", "startLine"];

/// The keys every entry of `command`'s answer had before `changedOnDisk`, by
/// the JSON pointer of its list.
fn entry_keys(command: &str, pointer: &str) -> Option<&'static [&'static str]> {
    let rows = match command {
        "impact" => "affected",
        other => other,
    };
    let (row, union) = match command {
        "impact" => (AFFECTED_ROW_KEYS, AFFECTED_UNION_KEYS),
        _ => (RELATED_ROW_KEYS, RELATED_UNION_KEYS),
    };
    let parts: Vec<&str> = pointer.split('/').skip(1).collect();
    match parts.as_slice() {
        ["targets", _] | ["definitions", _, "definition"] => Some(DEFINITION_KEYS),
        ["definitions", _, list, _] if *list == rows => Some(row),
        [list, _] if *list == rows => Some(union),
        _ => None,
    }
}

/// Under `--json`, every entry carries `changedOnDisk`, true only for the
/// changed file; without it, the answer is the one the command gave before the
/// edit, with the keys it always had; stderr holds the warning line.
#[test]
fn json_entries_carry_changed_on_disk_and_keep_their_other_fields() {
    let project = Project::upstream();
    let before: Vec<(Answer, Value)> = COMMANDS
        .iter()
        .map(|(command, symbol)| {
            let answer = project.ask(command, symbol, true);
            let value = answer.json();
            (answer, value)
        })
        .collect();
    for ((answer, value), (command, _)) in before.iter().zip(COMMANDS) {
        assert_marked(&answer.what, value, &[]);
        for (at, entry) in entries(value) {
            let mut keys: Vec<&str> = entry
                .keys()
                .map(String::as_str)
                .filter(|key| *key != "changedOnDisk")
                .collect();
            keys.sort_unstable();
            let expected = entry_keys(command, &at)
                .unwrap_or_else(|| panic!("{}: an entry at {at} no list names", answer.what));
            assert_eq!(keys, expected, "{}: the keys of {at}", answer.what);
        }
    }
    project.shift_direct();
    for ((before, value), (command, symbol)) in before.iter().zip(COMMANDS) {
        let after = project.ask(command, symbol, true);
        let answer = after.json();
        assert_marked(&after.what, &answer, &["src/direct.ts"]);
        assert_eq!(
            without_changed_on_disk(&answer),
            without_changed_on_disk(value),
            "{}: the answer changed beyond changedOnDisk",
            after.what
        );
        assert_eq!(
            after.stderr,
            format!("{}{DIRECT_WARNING}\n", before.stderr),
            "{}: stderr",
            after.what
        );
    }
}

/// Two changed files share one warning line: first the file of the
/// definition, then that of its rows.
#[test]
fn two_changed_files_are_named_in_one_line() {
    let project = Project::upstream();
    project.write("src/helper.ts", &format!("// moved\n{HELPER}"));
    project.shift_direct();
    let text = project.ask("impact", "plainHelper", false);
    assert_eq!(
        text.stderr,
        "warning: 2 files changed on disk after they were last indexed (src/helper.ts, src/direct.ts), so line numbers from them may be off; run `codegraph sync` to update the index\n",
        "{}",
        text.what
    );
    let json = project.ask("impact", "plainHelper", true);
    assert_marked(
        &json.what,
        &json.json(),
        &["src/helper.ts", "src/direct.ts"],
    );
}

/// A warning names the first five changed files and counts the rest.
#[test]
fn more_than_five_changed_files_are_counted_after_the_first_five() {
    let callers: Vec<(String, String)> = (1..=6)
        .map(|n| {
            (
                format!("src/caller{n}.ts"),
                format!(
                    "import {{ plainHelper }} from './helper';\nexport function caller{n}() {{ return plainHelper({{ name: '{n}' }}); }}\n"
                ),
            )
        })
        .collect();
    let mut files: Vec<(&str, &str)> = vec![("src/helper.ts", HELPER)];
    files.extend(
        callers
            .iter()
            .map(|(rel, body)| (rel.as_str(), body.as_str())),
    );
    let project = Project::with_files(&files);
    for (rel, body) in &callers {
        project.write(rel, &format!("// moved\n{body}"));
    }
    let text = project.ask("callers", "plainHelper", false);
    // The changed files in the order the listing first prints them.
    let mut named: Vec<&str> = Vec::new();
    for line in text.stdout.lines() {
        let Some((file, _line)) = line.trim().rsplit_once(':') else {
            continue;
        };
        if file.starts_with("src/caller") && !named.contains(&file) {
            named.push(file);
        }
    }
    assert_eq!(named.len(), 6, "{}: {}", text.what, text.stdout);
    named.truncate(5);
    assert_eq!(
        text.stderr,
        format!(
            "warning: 6 files changed on disk after they were last indexed ({} and 1 more), so line numbers from them may be off; run `codegraph sync` to update the index\n",
            named.join(", ")
        ),
        "{}",
        text.what
    );
}

/// A changed file whose name holds a control character is named the way text
/// output writes it.
#[cfg(unix)]
#[test]
fn a_changed_file_is_named_escaped() {
    let caller = "import { plainHelper } from './helper';\nexport function lineFeed() { return plainHelper({ name: 'b' }); }\n";
    let project = Project::with_files(&[("src/helper.ts", HELPER), ("src/a\nb.ts", caller)]);
    project.write("src/a\nb.ts", &format!("// moved\n{caller}"));
    let text = project.ask("callers", "plainHelper", false);
    assert_eq!(
        text.stderr,
        "warning: src/a\\u{000A}b.ts changed on disk after it was last indexed, so line numbers from it may be off; run `codegraph sync` to update the index\n",
        "{}",
        text.what
    );
}

/// The size and the millisecond mtime decide first, as they do for `sync`: a
/// file edited in place to the same size, with its mtime put back, reads as
/// the indexed one without a read.
#[test]
fn a_file_with_its_indexed_size_and_mtime_is_taken_as_indexed() {
    let project = Project::upstream();
    let direct = project.path("src/direct.ts");
    let indexed = fs::metadata(&direct).unwrap().modified().unwrap();
    let edited = DIRECT.replace("function main()", "function mian()");
    assert_eq!(edited.len(), DIRECT.len());
    fs::write(&direct, edited).unwrap();
    File::options()
        .write(true)
        .open(&direct)
        .and_then(|file| file.set_modified(indexed))
        .expect("put the mtime of src/direct.ts back");
    let text = project.ask("callers", "plainHelper", false);
    assert!(
        !text.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        text.what,
        text.stderr
    );
    let json = project.ask("callers", "plainHelper", true);
    assert!(
        !json.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        json.what,
        json.stderr
    );
    assert_none_marked(&json.what, &json.json());
}

/// A file that now leads out of the project through a link is never read,
/// and, as in the MCP tools, it is not counted.
#[cfg(unix)]
#[test]
fn a_file_that_now_links_out_of_the_project_is_not_flagged() {
    let project = Project::upstream();
    let outside = project.base.join("outside.ts");
    fs::write(&outside, format!("// a\n// b\n// c\n{DIRECT}")).unwrap();
    let direct = project.path("src/direct.ts");
    fs::remove_file(&direct).unwrap();
    std::os::unix::fs::symlink(&outside, &direct).unwrap();
    let text = project.ask("callers", "plainHelper", false);
    assert!(
        !text.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        text.what,
        text.stderr
    );
    let json = project.ask("callers", "plainHelper", true);
    assert!(
        !json.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        json.what,
        json.stderr
    );
    assert_none_marked(&json.what, &json.json());
}

/// A file the answer prints that is now a directory cannot be read, so it is
/// named, as a missing one is.
#[test]
fn a_printed_file_replaced_by_a_directory_is_named() {
    let project = Project::upstream();
    let direct = project.path("src/direct.ts");
    fs::remove_file(&direct).unwrap();
    fs::create_dir(&direct).unwrap();
    let text = project.ask("callers", "plainHelper", false);
    assert_eq!(text.stderr, format!("{DIRECT_WARNING}\n"), "{}", text.what);
    let json = project.ask("callers", "plainHelper", true);
    assert_marked(&json.what, &json.json(), &["src/direct.ts"]);
}

/// Only the files whose lines the answer prints are checked: a caller that
/// `--limit 1` leaves out is not read, and its change is not named.
#[test]
fn a_changed_file_the_answer_leaves_out_is_not_named() {
    let callers: Vec<(String, String)> = (1..=3)
        .map(|n| {
            (
                format!("src/caller{n}.ts"),
                format!(
                    "import {{ plainHelper }} from './helper';\nexport function caller{n}() {{ return plainHelper({{ name: '{n}' }}); }}\n"
                ),
            )
        })
        .collect();
    let mut files: Vec<(&str, &str)> = vec![("src/helper.ts", HELPER)];
    files.extend(
        callers
            .iter()
            .map(|(rel, body)| (rel.as_str(), body.as_str())),
    );
    let project = Project::with_files(&files);
    let limited = ["callers", "plainHelper", "--limit", "1"];
    let json_args = [&limited[..], &["--json"]].concat();
    let before = project.ask_args(&json_args);
    let listed: Vec<String> = entries(&before.json())
        .iter()
        .map(|(_, entry)| entry["filePath"].as_str().unwrap_or_default().to_string())
        .collect();
    let left_out: Vec<&(String, String)> = callers
        .iter()
        .filter(|(rel, _)| !listed.contains(rel))
        .collect();
    assert_eq!(left_out.len(), 2, "{}: {}", before.what, before.stdout);
    for (rel, body) in &left_out {
        project.write(rel, &format!("// moved\n{body}"));
    }
    let text = project.ask_args(&limited);
    assert!(
        !text.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        text.what,
        text.stderr
    );
    let json = project.ask_args(&json_args);
    assert!(
        !json.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        json.what,
        json.stderr
    );
    assert_none_marked(&json.what, &json.json());
}

/// A file is hashed against the default size limit when the project's
/// configuration does not load, here for want of its `[app]` table: a file
/// only touched is still the indexed file.
#[test]
fn a_file_is_hashed_against_the_default_limit_when_the_configuration_does_not_load() {
    let project = Project::upstream();
    project.write(
        ".codegraph/config.toml",
        "[indexing]\nmax_file_size = 2097152\n",
    );
    let later = SystemTime::now() + Duration::from_secs(5);
    File::options()
        .write(true)
        .open(project.path("src/direct.ts"))
        .and_then(|file| file.set_modified(later))
        .expect("move the mtime of src/direct.ts");
    for (command, symbol) in COMMANDS {
        let text = project.ask(command, symbol, false);
        assert!(
            !text.stderr.contains(CHANGED_ON_DISK),
            "{}: {}",
            text.what,
            text.stderr
        );
        let json = project.ask(command, symbol, true);
        assert!(
            !json.stderr.contains(CHANGED_ON_DISK),
            "{}: {}",
            json.what,
            json.stderr
        );
        assert_none_marked(&json.what, &json.json());
    }
}

/// A file is hashed against the project's own `max_file_size`: one over the
/// default limit but within the project's, only touched, is still the indexed
/// file.
#[test]
fn a_file_within_the_projects_size_limit_is_hashed_against_it() {
    let big = format!(
        "import {{ plainHelper }} from './helper';\nexport function bigCaller() {{ return plainHelper({{ name: 'b' }}); }}\n// {}\n",
        "x".repeat(1_100_000)
    );
    let project = Project::with_files(&[("src/helper.ts", HELPER), ("src/big.ts", &big)]);
    assert!(big.len() as u64 > 1024 * 1024, "over the default limit");
    project.write(
        ".codegraph/config.toml",
        "[app]\nname = \"line-drift\"\n\n[indexing]\nmax_file_size = 2097152\n",
    );
    let index = project.codegraph(&["index", "--force", &project.root]);
    assert!(index.status.success(), "index: {}", describe(&index));
    let later = SystemTime::now() + Duration::from_secs(5);
    File::options()
        .write(true)
        .open(project.path("src/big.ts"))
        .and_then(|file| file.set_modified(later))
        .expect("move the mtime of src/big.ts");
    let json = project.ask("callers", "plainHelper", true);
    assert!(
        json.stdout.contains("src/big.ts"),
        "{}: {}",
        json.what,
        json.stdout
    );
    assert!(
        !json.stderr.contains(CHANGED_ON_DISK),
        "{}: {}",
        json.what,
        json.stderr
    );
    assert_none_marked(&json.what, &json.json());
}
