//! `codegraph implementations <symbol>` lists the types that implement or
//! extend a trait, interface or class (upstream `cli-implementations.test.ts`,
//! #2833).
//!
//! The fixture is upstream's Cargo workspace: a trait in one crate, a real
//! implementor in a second, a mock in that crate's `#[cfg(test)]` module, and
//! a third crate that only depends on the trait; plus a TypeScript chain for
//! `--depth`.
//!
//! A Rust implementor is test code when it sits in a `#[cfg(test)]` module:
//! an inline one, which only its own file shows, or a module file whose
//! parent declares it so, which only the parent shows. A file is read only
//! when it stays inside the project through its links, is within the
//! project's `indexing.max_file_size`, and is the file the index holds: it
//! keeps the size and mtime it was indexed with, or its bytes still hash to
//! the content hash the index keeps. Any other file is judged by its path and
//! qualified name alone, as explore's blast radius judges it.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// The file holding `RealStore` (line 2) and, in its `#[cfg(test)]` module,
/// `MockStore` (line 8).
const STORE_REAL_LIB: &str = "store-real/src/lib.rs";

const STORE_REAL_LIB_LINES: &[&str] = &[
    "use api::Store;",
    "pub struct RealStore { pub n: u8 }",
    "impl Store for RealStore { fn put(&self, key: &str) { let _ = key; } }",
    "",
    "#[cfg(test)]",
    "mod tests {",
    "    use api::Store;",
    "    struct MockStore { n: u8 }",
    "    impl Store for MockStore { fn put(&self, _key: &str) {} }",
    "    #[test]",
    "    fn mock_puts() { MockStore { n: 0 }.put(\"k\"); }",
    "}",
    "",
];

/// Upstream's fixture, with `store-real/src/lib.rs` ending its lines with
/// `eol`.
fn workspace_files(eol: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"api\", \"store-real\", \"app\"]\n".to_string(),
        ),
        (
            "api/Cargo.toml",
            "[package]\nname = \"api\"\nversion = \"0.1.0\"\n".to_string(),
        ),
        (
            "api/src/lib.rs",
            "pub trait Store {\n    fn put(&self, key: &str);\n}\n".to_string(),
        ),
        (
            "store-real/Cargo.toml",
            "[package]\nname = \"store-real\"\nversion = \"0.1.0\"\n[dependencies]\napi = { path = \"../api\" }\n"
                .to_string(),
        ),
        (STORE_REAL_LIB, STORE_REAL_LIB_LINES.join(eol)),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\napi = { path = \"../api\" }\nstore-real = { path = \"../store-real\" }\n"
                .to_string(),
        ),
        (
            "app/src/lib.rs",
            [
                "use api::Store;",
                "pub fn save(store: &dyn Store) { store.put(\"a\"); }",
                "pub fn build() -> store_real::RealStore { store_real::RealStore { n: 0 } }",
                "",
            ]
            .join("\n"),
        ),
        (
            "ts/shapes.ts",
            [
                "export interface Shape { area(): number; }",
                "export class Square implements Shape { area() { return 1; } }",
                "export class Cube extends Square { volume() { return 1; } }",
                "export function measure(s: Shape) { return s.area(); }",
                "",
            ]
            .join("\n"),
        ),
        (
            "ts/__tests__/mock-shape.ts",
            [
                "import { Shape } from '../shapes';",
                "export class MockShape implements Shape { area() { return 0; } }",
                "",
            ]
            .join("\n"),
        ),
    ]
}

struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new<C: AsRef<str>>(files: &[(&str, C)]) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-implementations-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        let fixture = Self { base, project };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        for (relative, contents) in files {
            let path = fixture.project.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents.as_ref()).unwrap();
        }
        let init = fixture.run(&["init", fixture.path()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    /// Upstream's fixture, every file ending its lines with `\n`.
    fn workspace() -> Self {
        Self::new(&workspace_files("\n"))
    }

    fn path(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    /// A folder beside the project, outside it.
    fn outside(&self) -> PathBuf {
        let outside = self.base.join("outside");
        fs::create_dir_all(&outside).unwrap();
        outside
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon and no watcher.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .output()
            .expect("run the codegraph binary")
    }

    /// The [`Self::run`] command, to run as it is or with more set.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_codegraph"));
        command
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
            .env("NO_COLOR", "1")
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("CODEGRAPH_MCP_TOOLS")
            .env_remove("APP_CONFIG")
            .env_remove("RUST_LOG")
            .stdin(Stdio::null());
        command
    }

    /// `codegraph implementations -p <project> <extra> -- <symbol>`.
    fn implementations(&self, symbol: &str, extra: &[&str]) -> Output {
        let mut args = vec!["implementations", "-p", self.path()];
        args.extend_from_slice(extra);
        args.extend_from_slice(&["--", symbol]);
        self.run(&args)
    }

    /// The text answer, which must succeed.
    #[track_caller]
    fn text(&self, symbol: &str, extra: &[&str]) -> String {
        let output = self.implementations(symbol, extra);
        assert!(output.status.success(), "{symbol}: {}", describe(&output));
        String::from_utf8(output.stdout).expect("UTF-8 output")
    }

    /// The `--json` answer, which must succeed.
    #[track_caller]
    fn json(&self, symbol: &str, extra: &[&str]) -> Value {
        let mut extra = extra.to_vec();
        extra.push("--json");
        let output = self.implementations(symbol, &extra);
        assert!(output.status.success(), "{symbol}: {}", describe(&output));
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{symbol}: {error}: {}", describe(&output)))
    }

    /// Whether `MockStore` reads as test code in the answer for `Store`.
    #[track_caller]
    fn mock_store_is_test(&self) -> bool {
        self.mock_store_at_is_test("store-real/src/lib.rs:8")
    }

    /// Whether `MockStore`, listed at `expected` in the answer for `Store`,
    /// reads as test code.
    #[track_caller]
    fn mock_store_at_is_test(&self, expected: &str) -> bool {
        let answer = self.json("Store", &[]);
        let row = implementations(&answer, 0)
            .into_iter()
            .find(|row| row["name"] == "MockStore")
            .unwrap_or_else(|| panic!("MockStore is listed: {answer:#}"));
        assert_eq!(
            location(&row),
            expected,
            "MockStore keeps its indexed line: {answer:#}"
        );
        row["test"]
            .as_bool()
            .unwrap_or_else(|| panic!("a boolean test field: {row:#}"))
    }

    /// Whether explore's blast radius for `helper`, whose one caller is in
    /// `src/unit.rs`, counts that file as a test. The blast radius is the
    /// ranked answer's, so the one-symbol answer `helper` alone would get
    /// (upstream #3407) is turned off.
    #[track_caller]
    fn explore_counts_the_unit_module_as_a_test(&self) -> bool {
        let output = self
            .command(&["explore", "helper", "-p", self.path()])
            .env("CODEGRAPH_EXPLORE_ONE_SYMBOL", "0")
            .output()
            .expect("run the codegraph binary");
        assert!(output.status.success(), "explore: {}", describe(&output));
        let text = String::from_utf8(output.stdout).expect("UTF-8 output");
        let line = text
            .lines()
            .find(|line| line.starts_with("- `helper` (src/api.rs:2)"))
            .unwrap_or_else(|| panic!("a blast radius line for helper: {text}"));
        let counted = line.contains("tests: `src/unit.rs`");
        assert!(
            counted || line.contains("no tests found"),
            "a blast radius line that says whether tests were found: {line}"
        );
        counted
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn describe(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The rows of the `index`th definition of an answer.
#[track_caller]
fn implementations(answer: &Value, index: usize) -> Vec<Value> {
    answer["definitions"][index]["implementations"]
        .as_array()
        .unwrap_or_else(|| panic!("an implementations array: {answer:#}"))
        .clone()
}

fn location(row: &Value) -> String {
    format!(
        "{}:{}",
        row["filePath"].as_str().unwrap_or_default(),
        row["startLine"]
    )
}

fn name(row: &Value) -> String {
    row["name"].as_str().unwrap_or_default().to_string()
}

/// Give `path` an mtime in the past, which differs from the indexed one on any
/// clock, leaving its bytes as they are.
fn set_mtime_in_the_past(path: &Path) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
}

/// A crate whose `src/lib.rs` declares `pub mod api;` and `#[cfg(test)] mod
/// unit;`, and pads itself to 5,587 bytes: above a `max_file_size` of 2,000
/// and well below the 256 KiB the Rust reading parses. `src/unit.rs` holds
/// `MockStore`, an implementor of `api::Store`, and the one caller of
/// `api::helper`. With `max_file_size`, the project's `.codegraph/config.toml`
/// sets `[indexing] max_file_size` before `init`.
fn parent_module_fixture(max_file_size: Option<u64>) -> Fixture {
    let mut lib = String::from("pub mod api;\n\n#[cfg(test)]\nmod unit;\n");
    for _ in 0..150 {
        lib.push_str("// padding line padding line padding\n");
    }
    assert_eq!(lib.len(), 5587);
    let mut files = vec![
        (
            "Cargo.toml",
            "[package]\nname = \"p\"\nversion = \"0.1.0\"\n".to_string(),
        ),
        (
            "src/api.rs",
            "pub trait Store {}\npub fn helper() {}\n".to_string(),
        ),
        ("src/lib.rs", lib),
        (
            "src/unit.rs",
            [
                "use crate::api::Store;",
                "pub struct MockStore;",
                "impl Store for MockStore {}",
                "pub fn calls() { crate::api::helper(); }",
                "",
            ]
            .join("\n"),
        ),
    ];
    if let Some(limit) = max_file_size {
        files.push((
            ".codegraph/config.toml",
            format!("[app]\nname = \"p\"\n\n[indexing]\nmax_file_size = {limit}\n"),
        ));
    }
    Fixture::new(&files)
}

/// `implementations` and explore's blast radius on [`parent_module_fixture`]:
/// whether each reads `src/unit.rs` as test code, as indexed and after
/// `src/lib.rs` is touched.
#[track_caller]
fn unit_module_readings(fixture: &Fixture) -> Vec<(&'static str, bool, bool)> {
    let mut readings = Vec::new();
    for state in ["as indexed", "with its parent module touched"] {
        if state != "as indexed" {
            set_mtime_in_the_past(&fixture.project.join("src/lib.rs"));
        }
        readings.push((
            state,
            fixture.mock_store_at_is_test("src/unit.rs:2"),
            fixture.explore_counts_the_unit_module_as_a_test(),
        ));
    }
    readings
}

/// Move `relative` out of the project and leave a link to it in its place.
/// A rename keeps the size and mtime the index recorded, so only where the
/// path leads tells the moved file apart from the indexed one.
#[cfg(unix)]
fn link_out(fixture: &Fixture, relative: &str) {
    let inside = fixture.project.join(relative);
    let outside = fixture.outside().join("linked.rs");
    fs::rename(&inside, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &inside).unwrap();
}

#[test]
fn lists_a_traits_implementors_with_the_edge_kind_and_marks_the_cfg_test_mock() {
    let fixture = Fixture::workspace();
    let answer = fixture.json("Store", &[]);
    assert_eq!(answer["symbol"], "Store", "{answer:#}");
    assert_eq!(answer["depth"], 1, "{answer:#}");
    assert_eq!(answer["ambiguous"], false, "{answer:#}");
    assert_eq!(
        answer["targets"].as_array().map(Vec::len),
        Some(1),
        "{answer:#}"
    );
    let definitions = answer["definitions"].as_array().expect("definitions");
    assert_eq!(definitions.len(), 1, "{answer:#}");
    let definition = &definitions[0];
    assert_eq!(definition["definition"]["kind"], "trait", "{answer:#}");
    assert_eq!(
        definition["definition"]["filePath"], "api/src/lib.rs",
        "{answer:#}"
    );
    assert_eq!(definition["directSubtypes"], 2, "{answer:#}");
    assert_eq!(definition["bounded"], false, "{answer:#}");
    // Order within a level is the hierarchy walk's, not this command's.
    let mut rows: Vec<(String, String, bool, String)> = implementations(&answer, 0)
        .iter()
        .map(|row| {
            (
                name(row),
                row["relation"].as_str().unwrap_or_default().to_string(),
                row["test"].as_bool().expect("a boolean test field"),
                location(row),
            )
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            (
                "MockStore".to_string(),
                "implements".to_string(),
                true,
                "store-real/src/lib.rs:8".to_string()
            ),
            (
                "RealStore".to_string(),
                "implements".to_string(),
                false,
                "store-real/src/lib.rs:2".to_string()
            ),
        ],
        "{answer:#}"
    );
    // Dependents and the trait's own method are not implementors.
    let names: Vec<String> = implementations(&answer, 0).iter().map(name).collect();
    for dependent in ["save", "build", "put"] {
        assert!(
            !names.contains(&dependent.to_string()),
            "{dependent}: {answer:#}"
        );
    }
}

#[test]
fn prints_one_line_per_implementor_with_its_location_and_a_test_tag() {
    let fixture = Fixture::workspace();
    let text = fixture.text("Store", &[]);
    assert!(
        text.contains("Implementations of trait Store (rust)"),
        "{text}"
    );
    let real = Regex::new(r"struct\s+RealStore\s+implements\s+store-real/src/lib\.rs:2\n").unwrap();
    assert!(real.is_match(&text), "{text}");
    let mock =
        Regex::new(r"struct\s+MockStore\s+implements\s+store-real/src/lib\.rs:8\s+\[test\]\n")
            .unwrap();
    assert!(mock.is_match(&text), "{text}");
    assert!(!text.contains("save"), "{text}");
}

#[test]
fn lists_direct_implementors_by_default_and_follows_subclasses_with_depth() {
    let fixture = Fixture::workspace();
    let direct = fixture.json("Shape", &[]);
    let mut direct_rows: Vec<(String, u64)> = implementations(&direct, 0)
        .iter()
        .map(|row| (name(row), row["depth"].as_u64().expect("a depth")))
        .collect();
    direct_rows.sort();
    assert_eq!(
        direct_rows,
        [("MockShape".to_string(), 1), ("Square".to_string(), 1)],
        "{direct:#}"
    );
    let mock = implementations(&direct, 0)
        .into_iter()
        .find(|row| row["name"] == "MockShape")
        .expect("MockShape");
    assert_eq!(mock["test"], true, "{direct:#}");

    let deep = fixture.json("Shape", &["--depth", "2"]);
    assert_eq!(deep["depth"], 2, "{deep:#}");
    let deep_rows: Vec<(String, u64, String, Option<String>)> = implementations(&deep, 0)
        .iter()
        .map(|row| {
            (
                name(row),
                row["depth"].as_u64().expect("a depth"),
                row["relation"].as_str().unwrap_or_default().to_string(),
                row.get("via").and_then(Value::as_str).map(str::to_string),
            )
        })
        .collect();
    // Breadth-first: depth 1 is complete before depth 2 begins.
    assert_eq!(deep_rows.len(), 3, "{deep:#}");
    let mut first = deep_rows[..2].to_vec();
    first.sort();
    assert_eq!(
        first,
        [
            ("MockShape".to_string(), 1, "implements".to_string(), None),
            ("Square".to_string(), 1, "implements".to_string(), None),
        ],
        "{deep:#}"
    );
    assert_eq!(
        deep_rows[2..],
        [(
            "Cube".to_string(),
            2,
            "extends".to_string(),
            Some("Square".to_string())
        )],
        "{deep:#}"
    );
    let text = fixture.text("Shape", &["-d", "2"]);
    let cube = Regex::new(r"\n {4}class\s+Cube\s+extends Square\s+ts/shapes\.ts:3\n").unwrap();
    assert!(cube.is_match(&text), "{text}");
}

/// That `fixture` lists `sub`, a `kind` declared at `location`, as the one
/// type extending `base`, in the `--json` answer and in the text one.
#[track_caller]
fn lists_the_one_subtype(fixture: &Fixture, base: &str, kind: &str, sub: &str, location_of: &str) {
    let answer = fixture.json(base, &[]);
    let rows: Vec<(String, String, String)> = implementations(&answer, 0)
        .iter()
        .map(|row| {
            (
                name(row),
                row["relation"].as_str().unwrap_or_default().to_string(),
                location(row),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [(
            sub.to_string(),
            "extends".to_string(),
            location_of.to_string()
        )],
        "{answer:#}"
    );
    let text = fixture.text(base, &[]);
    let line = Regex::new(&format!(
        r"{kind}\s+{sub}\s+extends\s+{}\n",
        regex::escape(location_of)
    ))
    .unwrap();
    assert!(line.is_match(&text), "{text}");
}

/// A TypeScript interface that extends another interface is listed as its
/// subtype: the index holds the interface's `extends` edge.
#[test]
fn lists_a_typescript_interface_that_extends_an_interface() {
    let fixture = Fixture::new(&[(
        "ts/animals.ts",
        "export interface Animal { name(): string; }\nexport interface Dog extends Animal { bark(): void; }\n",
    )]);
    lists_the_one_subtype(&fixture, "Animal", "interface", "Dog", "ts/animals.ts:2");
}

/// A JavaScript class that extends another class is listed as its
/// subtype: the index holds the class's `extends` edge.
#[test]
fn lists_a_javascript_class_that_extends_a_class() {
    let fixture = Fixture::new(&[(
        "js/vehicles.js",
        "export class Vehicle { drive() {} }\nexport class Car extends Vehicle { honk() {} }\n",
    )]);
    lists_the_one_subtype(&fixture, "Vehicle", "class", "Car", "js/vehicles.js:2");
}

#[test]
fn says_so_when_the_symbol_is_not_a_type() {
    let fixture = Fixture::workspace();
    let text = fixture.text("measure", &[]);
    assert!(
        text.contains("not a type something can implement or extend"),
        "{text}"
    );
    // `--json` keeps its output JSON: no definition, and the same sentence.
    let answer = fixture.json("measure", &[]);
    assert_eq!(
        answer["definitions"].as_array().map(Vec::len),
        Some(0),
        "{answer:#}"
    );
    assert!(
        answer["note"]
            .as_str()
            .is_some_and(|note| note.contains("not a type something can implement or extend")),
        "{answer:#}"
    );
}

/// An unknown name is answered as `callers` and `impact` answer it.
#[test]
fn says_so_when_the_symbol_is_unknown() {
    let fixture = Fixture::workspace();
    let output = fixture.implementations("NoSuchType", &[]);
    assert!(!output.status.success(), "{}", describe(&output));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Symbol \"NoSuchType\" not found"),
        "{}",
        describe(&output)
    );
}

/// Two definitions of one name are answered apart, `--file` keeps one, and a
/// `--file` that names none of them says so and keeps them all.
#[test]
fn answers_each_definition_apart_and_narrows_with_file() {
    let fixture = Fixture::new(&[
        (
            "a/shape.ts",
            "export interface Shape { area(): number; }\nexport class Circle implements Shape { area() { return 3; } }\n",
        ),
        (
            "b/shape.ts",
            "export interface Shape { area(): number; }\nexport class Tile implements Shape { area() { return 1; } }\n",
        ),
    ]);
    let both = fixture.json("Shape", &[]);
    assert_eq!(both["ambiguous"], true, "{both:#}");
    let mut answered: Vec<(String, Vec<String>)> = both["definitions"]
        .as_array()
        .expect("definitions")
        .iter()
        .map(|definition| {
            (
                definition["definition"]["filePath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                definition["implementations"]
                    .as_array()
                    .expect("implementations")
                    .iter()
                    .map(name)
                    .collect(),
            )
        })
        .collect();
    answered.sort();
    assert_eq!(
        answered,
        [
            ("a/shape.ts".to_string(), vec!["Circle".to_string()]),
            ("b/shape.ts".to_string(), vec!["Tile".to_string()]),
        ],
        "{both:#}"
    );

    let narrowed = fixture.json("Shape", &["--file", "b/shape.ts"]);
    assert_eq!(narrowed["ambiguous"], false, "{narrowed:#}");
    assert_eq!(narrowed["filteredOut"], false, "{narrowed:#}");
    assert_eq!(
        implementations(&narrowed, 0)
            .iter()
            .map(name)
            .collect::<Vec<_>>(),
        ["Tile"],
        "{narrowed:#}"
    );

    let unmatched = fixture.json("Shape", &["--file", "c/shape.ts"]);
    assert_eq!(unmatched["filteredOut"], true, "{unmatched:#}");
    assert_eq!(
        unmatched["definitions"].as_array().map(Vec::len),
        Some(2),
        "{unmatched:#}"
    );
    let text = fixture.text("Shape", &["--file", "c/shape.ts"]);
    assert!(
        text.contains("no definition of \"Shape\" matches file \"c/shape.ts\""),
        "{text}"
    );
}

/// A `#[cfg(test)]` module is found in a file whose lines end with `\r\n`.
#[test]
fn reads_the_cfg_test_module_of_a_crlf_file() {
    let fixture = Fixture::new(&workspace_files("\r\n"));
    assert!(fixture.mock_store_is_test());
}

/// A file edited since the last sync is judged by its path alone: its
/// current bytes are not what the index holds.
#[test]
fn judges_a_file_edited_since_the_last_sync_by_its_path() {
    let fixture = Fixture::workspace();
    let edited = fixture.project.join(STORE_REAL_LIB);
    let mut source = fs::read_to_string(&edited).unwrap();
    source.push_str("// edited\n");
    fs::write(&edited, source).unwrap();
    assert!(!fixture.mock_store_is_test());
}

/// A file written again with the bytes it was indexed with (touched, or
/// checked out again by a switch to another branch and back) is read. Its
/// mtime moved, and a sync that finds the same bytes keeps the indexed one, so
/// its content hash decides, as it decides for the lines `callers` prints.
#[test]
fn reads_a_file_written_again_with_the_same_bytes() {
    let fixture = Fixture::workspace();
    let rewritten = fixture.project.join(STORE_REAL_LIB);
    let bytes = fs::read(&rewritten).unwrap();
    fs::write(&rewritten, &bytes).unwrap();
    set_mtime_in_the_past(&rewritten);
    assert!(fixture.mock_store_is_test(), "before a sync");
    let sync = fixture.run(&["sync", fixture.path()]);
    assert!(sync.status.success(), "sync: {}", describe(&sync));
    assert!(
        fixture.mock_store_is_test(),
        "after a sync that finds the same bytes"
    );
}

/// A parent module above the project's `indexing.max_file_size` is held by
/// the index as a size stamp, not as source, so its `#[cfg(test)] mod unit;`
/// is not read, though the file keeps the size and mtime the index recorded:
/// the module file is judged by its path, as explore's blast radius judges it,
/// and touching the parent changes nothing.
#[test]
fn judges_a_module_file_by_its_path_when_its_parent_is_over_the_size_limit() {
    let fixture = parent_module_fixture(Some(2000));
    assert_eq!(
        unit_module_readings(&fixture),
        [
            ("as indexed", false, false),
            ("with its parent module touched", false, false),
        ],
        "(state, implementations reads MockStore as test code, explore counts src/unit.rs as a test)"
    );
}

/// The same crate under the default `indexing.max_file_size`: the parent
/// module is read, and `MockStore` is test code to both.
#[test]
fn reads_the_parent_module_within_the_default_size_limit() {
    let fixture = parent_module_fixture(None);
    assert_eq!(
        unit_module_readings(&fixture),
        [
            ("as indexed", true, true),
            ("with its parent module touched", true, true),
        ],
        "(state, implementations reads MockStore as test code, explore counts src/unit.rs as a test)"
    );
}

/// A file that links out of the project is not read, though what the link
/// leads to keeps the size and mtime the index recorded.
#[cfg(unix)]
#[test]
fn does_not_read_a_file_that_links_out_of_the_project() {
    let fixture = Fixture::workspace();
    link_out(&fixture, STORE_REAL_LIB);
    assert!(!fixture.mock_store_is_test());
}

/// The same through a directory junction, which Windows follows without a
/// symbolic-link privilege.
#[cfg(windows)]
#[test]
fn does_not_read_a_file_behind_a_junction_out_of_the_project() {
    let fixture = Fixture::workspace();
    // Joined a component at a time: `mklink` reads a `/` in its arguments
    // as the start of a switch.
    let src = fixture.project.join("store-real").join("src");
    let outside = fixture.outside().join("src");
    fs::rename(&src, &outside).unwrap();
    junction(&src, &outside);
    let is_test = fixture.mock_store_is_test();
    // The junction goes first: removing the project through it would empty
    // the folder it leads to.
    fs::remove_dir(&src).unwrap();
    assert!(!is_test);
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink");
    assert!(status.status.success(), "mklink /J: {status:?}");
}

/// The links above leave the project, and the same move inside it is read:
/// only where a path leads keeps a file from being read.
#[cfg(unix)]
#[test]
fn reads_a_file_that_links_within_the_project() {
    let fixture = Fixture::workspace();
    let inside = fixture.project.join(STORE_REAL_LIB);
    let moved: &Path = &fixture.project.join("store-real/moved.rs");
    fs::rename(&inside, moved).unwrap();
    std::os::unix::fs::symlink(moved, &inside).unwrap();
    assert!(fixture.mock_store_is_test());
}
