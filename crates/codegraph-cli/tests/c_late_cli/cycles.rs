//! `codegraph cycles` lists the groups of files that import each other,
//! directly or through others (upstream `cli-cycles.test.ts` and
//! `file-cycles.test.ts`):
//!
//! - a group is a strongly connected component of the file import graph, so
//!   a knot is reported once with every file in it, however many loops run
//!   through it;
//! - a loop through a barrel holds the barrel, whose `export * from` imports
//!   the module it re-exports;
//! - only `imports` edges count: an interface's call reaching a test's fake,
//!   two pages linking to each other and the files of one Go package calling
//!   each other are not circular imports;
//! - it exits 1 when there is a group and 0 when there is none, and `--json`
//!   prints `{count, cycles}`;
//! - the report does not depend on the order the index stores its edges in;
//! - text output escapes the control characters of a file name, and `--json`
//!   keeps the stored name.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own,
//! no daemon and no watcher.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// Two files that import each other, and one that imports one of them.
const MUTUAL: &[(&str, &str)] = &[
    (
        "src/a.ts",
        "import { b } from './b';\nexport function a() { return b(); }\n",
    ),
    (
        "src/b.ts",
        "import { a } from './a';\nexport function b() { return a(); }\n",
    ),
    (
        "src/plain.ts",
        "import { a } from './a';\nexport const plain = a;\n",
    ),
];

/// a>b, b>a, a>c, c>b: two loops through `a`. A walk that meets `b` first has
/// nothing left to do at c>b, so it reports a>b and leaves `c` out.
const KNOT: &[(&str, &str)] = &[
    (
        "src/a.ts",
        "import { b } from './b';\nimport { c } from './c';\nexport function a() { return b() + c(); }\n",
    ),
    (
        "src/b.ts",
        "import { a } from './a';\nexport function b() { return a(); }\n",
    ),
    (
        "src/c.ts",
        "import { b } from './b';\nexport function c() { return b(); }\n",
    ),
];

/// `index.ts` re-exports `./a`, `a.ts` imports `./helper` and `helper.ts`
/// imports `a` from `./index`: a loop through a barrel (upstream
/// `file-cycles.test.ts`, "finds a loop that runs through a barrel").
const THROUGH_A_BARREL: &[(&str, &str)] = &[
    ("src/index.ts", "export * from './a';\n"),
    (
        "src/a.ts",
        "import { helper } from './helper';\nexport function a() { return helper(); }\n",
    ),
    (
        "src/helper.ts",
        "import { a } from './index';\nexport function helper() { return a; }\n",
    ),
];

/// One file imported by another, and nothing imported back.
const ACYCLIC: &[(&str, &str)] = &[
    ("src/a.ts", "export function a() { return 1; }\n"),
    (
        "src/b.ts",
        "import { a } from './a';\nexport function b() { return a(); }\n",
    ),
];

const PYTHON: &[(&str, &str)] = &[
    ("a.py", "from b import bb\n\ndef aa():\n    return bb()\n"),
    ("b.py", "from a import aa\n\ndef bb():\n    return aa()\n"),
];

/// Production code imports nothing from the test. The interface's call fans
/// out to every implementer, the fake included, so the files' edges hold the
/// loop `pool.ts > pool.test.ts > pool.ts` that no import makes.
const INTERFACE_CALL_TO_A_FAKE: &[(&str, &str)] = &[
    (
        "src/pool.ts",
        "export interface Worker { post(task: string): void }\nexport function run(worker: Worker) { worker.post(\"x\"); }\n",
    ),
    (
        "src/pool.test.ts",
        "import { run, Worker } from './pool';\nclass FakeWorker implements Worker { post(task: string): void { void task; } }\nexport function check() { run(new FakeWorker()); }\n",
    ),
];

/// Two Next.js pages that link to each other.
const LINKED_PAGES: &[(&str, &str)] = &[
    (
        "package.json",
        "{\"name\":\"site\",\"dependencies\":{\"next\":\"15.0.0\",\"react\":\"19.0.0\"}}",
    ),
    (
        "app/page.tsx",
        "import Link from 'next/link';\nexport default function Home() { return <Link href=\"/about\">About</Link>; }\n",
    ),
    (
        "app/about/page.tsx",
        "import Link from 'next/link';\nexport default function About() { return <Link href=\"/\">Home</Link>; }\n",
    ),
];

/// The files of one Go package calling each other: Go forbids import cycles.
const ONE_GO_PACKAGE: &[(&str, &str)] = &[
    ("go.mod", "module example.com/m\n\ngo 1.21\n"),
    ("one.go", "package m\n\nfunc One() { Two() }\n"),
    ("two.go", "package m\n\nfunc Two() { One() }\n"),
];

/// `a.ts` calls `b()` then `c()`, `b.ts` calls `c()`, and `c.ts` imports `a`:
/// the knots a>b>c>a and a>c>a. Re-indexing `b.ts` gives its edges new rows,
/// so they come after `c.ts`'s in storage order.
const REORDERED: &[(&str, &str)] = &[
    (
        "src/a.ts",
        "import { b } from './b';\nimport { c } from './c';\nexport function a() { b(); c(); }\n",
    ),
    (
        "src/b.ts",
        "import { c } from './c';\nexport function b() { c(); }\n",
    ),
    (
        "src/c.ts",
        "import { a } from './a';\nexport function c() { a(); }\n",
    ),
];

/// `count` files in one import ring: each imports the next, the last the first.
fn ring(count: usize) -> Vec<(String, String)> {
    (0..count)
        .map(|i| {
            let next = (i + 1) % count;
            (
                format!("src/f{i:02}.ts"),
                format!(
                    "import {{ f{next} }} from './f{next:02}';\nexport function f{i}() {{ return f{next}(); }}\n"
                ),
            )
        })
        .collect()
}

/// A scratch directory holding a home and registries of its own, and one
/// project under it.
struct Fixture {
    base: PathBuf,
    project: PathBuf,
}

impl Fixture {
    /// A project holding `files`, not indexed.
    fn new<S: AsRef<str>>(files: &[(S, S)]) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-cycles-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        fs::create_dir_all(base.join("home")).unwrap();
        fs::create_dir_all(&project).unwrap();
        let fixture = Self { base, project };
        for (path, text) in files {
            fixture.write(path.as_ref(), text.as_ref());
        }
        fixture
    }

    /// A project holding `files`, indexed.
    fn indexed<S: AsRef<str>>(files: &[(S, S)]) -> Self {
        let fixture = Self::new(files);
        let init = fixture.run(&["init", fixture.project_arg()]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    fn project_arg(&self) -> &str {
        self.project.to_str().expect("a UTF-8 temp path")
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.project.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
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
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA")
            .stdin(Stdio::null())
            .output()
            .expect("run the codegraph binary")
    }

    /// `codegraph cycles -p <project>`, in text.
    fn cycles(&self) -> Output {
        self.run(&["cycles", "-p", self.project_arg()])
    }

    /// `codegraph cycles -p <project> --json`, and what it printed.
    fn cycles_json(&self) -> (Output, Value) {
        let output = self.run(&["cycles", "-p", self.project_arg(), "--json"]);
        let value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| panic!("cycles --json is JSON ({err}): {}", describe(&output)));
        (output, value)
    }

    /// The loops `codegraph check`, which reads every cross-file edge kind,
    /// reports: the witness that a fixture's files do reach each other.
    fn check_json(&self) -> Value {
        let output = self.run(&["check", "-p", self.project_arg(), "--json"]);
        assert!(output.status.success(), "check: {}", describe(&output));
        serde_json::from_slice(&output.stdout).expect("check --json is JSON")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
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

#[track_caller]
fn assert_exit(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
}

#[test]
fn files_that_import_each_other_are_one_group_and_the_command_exits_1() {
    let fixture = Fixture::indexed(MUTUAL);

    let text = fixture.cycles();
    assert_exit(&text, 1);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("Circular imports: 1 group, 2 files"),
        "{}",
        describe(&text)
    );
    assert!(stdout.contains("src/a.ts"), "{}", describe(&text));
    assert!(stdout.contains("src/b.ts"), "{}", describe(&text));
    assert!(!stdout.contains("src/plain.ts"), "{}", describe(&text));

    let (json_output, report) = fixture.cycles_json();
    assert_exit(&json_output, 1);
    assert_eq!(
        report,
        json!({ "count": 1, "cycles": [["src/a.ts", "src/b.ts"]] })
    );
}

#[test]
fn a_knot_of_two_loops_is_one_group_holding_every_file_in_it() {
    let fixture = Fixture::indexed(KNOT);
    let (output, report) = fixture.cycles_json();
    assert_exit(&output, 1);
    assert_eq!(
        report,
        json!({ "count": 1, "cycles": [["src/a.ts", "src/b.ts", "src/c.ts"]] })
    );
}

#[test]
fn a_loop_through_a_barrel_is_one_group_holding_the_barrel() {
    let fixture = Fixture::indexed(THROUGH_A_BARREL);

    let text = fixture.cycles();
    assert_exit(&text, 1);
    assert_eq!(
        String::from_utf8_lossy(&text.stdout),
        "Circular imports: 1 group, 3 files\n\n  1. 3 files: src/a.ts, src/helper.ts, src/index.ts\n",
        "{}",
        describe(&text)
    );

    let (json_output, report) = fixture.cycles_json();
    assert_exit(&json_output, 1);
    assert_eq!(
        report,
        json!({ "count": 1, "cycles": [["src/a.ts", "src/helper.ts", "src/index.ts"]] })
    );
}

#[test]
fn a_ring_of_14_files_is_one_group_whose_first_files_the_text_shows() {
    let fixture = Fixture::indexed(&ring(14));

    let text = fixture.cycles();
    assert_exit(&text, 1);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("1. 14 files"), "{}", describe(&text));
    assert!(stdout.contains("src/f11.ts"), "{}", describe(&text));
    assert!(!stdout.contains("src/f12.ts"), "{}", describe(&text));
    assert!(
        stdout.contains("... and 2 more (--json lists them all)"),
        "{}",
        describe(&text)
    );

    let (json_output, report) = fixture.cycles_json();
    assert_exit(&json_output, 1);
    let expected: Vec<String> = (0..14).map(|i| format!("src/f{i:02}.ts")).collect();
    assert_eq!(report, json!({ "count": 1, "cycles": [expected] }));
}

#[test]
fn python_modules_that_import_each_other_are_one_group() {
    let fixture = Fixture::indexed(PYTHON);
    let (output, report) = fixture.cycles_json();
    assert_exit(&output, 1);
    assert_eq!(report, json!({ "count": 1, "cycles": [["a.py", "b.py"]] }));
}

#[test]
fn calls_links_and_one_go_package_reaching_each_other_are_not_circular_imports() {
    for (label, files, pair) in [
        (
            "an interface call reaching a test fake",
            INTERFACE_CALL_TO_A_FAKE,
            ["src/pool.test.ts", "src/pool.ts"],
        ),
        (
            "two pages linking to each other",
            LINKED_PAGES,
            ["app/about/page.tsx", "app/page.tsx"],
        ),
        (
            "the files of one Go package calling each other",
            ONE_GO_PACKAGE,
            ["one.go", "two.go"],
        ),
    ] {
        let fixture = Fixture::indexed(files);
        // The files do reach each other through edges other than imports.
        let check = fixture.check_json();
        assert!(
            check["cycles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cycle| cycle == &json!(pair)),
            "{label}: check lists {pair:?}: {check}"
        );

        let (output, report) = fixture.cycles_json();
        assert_exit(&output, 0);
        assert_eq!(report, json!({ "count": 0, "cycles": [] }), "{label}");
    }
}

#[test]
fn a_project_without_circular_imports_says_so_and_exits_0() {
    let fixture = Fixture::indexed(ACYCLIC);

    let text = fixture.cycles();
    assert_exit(&text, 0);
    assert!(
        String::from_utf8_lossy(&text.stdout).contains("No circular imports found"),
        "{}",
        describe(&text)
    );

    let (json_output, report) = fixture.cycles_json();
    assert_exit(&json_output, 0);
    assert_eq!(report, json!({ "count": 0, "cycles": [] }));
}

#[test]
fn a_project_without_an_index_fails_plainly() {
    let fixture = Fixture::new(ACYCLIC);
    let output = fixture.cycles();
    assert_exit(&output, 1);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(said.contains("not initialized"), "{}", describe(&output));
}

#[test]
fn an_edit_reverted_and_synced_gives_the_same_report_byte_for_byte() {
    let fixture = Fixture::indexed(REORDERED);
    let fresh_text = fixture.cycles();
    let (fresh_json, report) = fixture.cycles_json();
    assert_exit(&fresh_text, 1);
    assert_exit(&fresh_json, 1);
    assert_eq!(
        report,
        json!({ "count": 1, "cycles": [["src/a.ts", "src/b.ts", "src/c.ts"]] })
    );

    let original = REORDERED[1].1;
    fixture.write("src/b.ts", &format!("{original}// edited\n"));
    let sync = fixture.run(&["sync", fixture.project_arg()]);
    assert!(sync.status.success(), "sync: {}", describe(&sync));
    fixture.write("src/b.ts", original);
    let sync = fixture.run(&["sync", fixture.project_arg()]);
    assert!(sync.status.success(), "sync: {}", describe(&sync));

    let text = fixture.cycles();
    let (json_output, _) = fixture.cycles_json();
    assert_exit(&text, 1);
    assert_eq!(text.stdout, fresh_text.stdout, "{}", describe(&text));
    assert_eq!(json_output.stdout, fresh_json.stdout);
}

/// Linux and macOS let a file name hold an ESC or a DEL; the index stores it
/// exactly. Text output writes them as `\u{XXXX}`, so a name cannot run an
/// escape sequence in a terminal, and `--json` keeps the stored name.
#[cfg(unix)]
#[test]
fn text_escapes_the_control_characters_of_a_file_name_and_json_keeps_them() {
    let escape = "src/c\u{1b}d.ts";
    let delete = "src/e\u{7f}f.ts";
    let fixture = Fixture::indexed(&[
        (
            escape,
            "import { e } from './e\u{7f}f';\nexport function c() { return e(); }\n",
        ),
        (
            delete,
            "import { c } from './c\u{1b}d';\nexport function e() { return c(); }\n",
        ),
    ]);

    let text = fixture.cycles();
    assert_exit(&text, 1);
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("  1. 2 files: src/c\\u{001B}d.ts, src/e\\u{007F}f.ts\n"),
        "{}",
        describe(&text)
    );
    assert!(
        !stdout.contains(['\u{1b}', '\u{7f}']),
        "a raw name in the text: {}",
        describe(&text)
    );

    let (json_output, report) = fixture.cycles_json();
    assert_exit(&json_output, 1);
    assert_eq!(report, json!({ "count": 1, "cycles": [[escape, delete]] }));
    assert!(
        !String::from_utf8_lossy(&json_output.stdout).contains("\\u{"),
        "an escaped name in the JSON: {}",
        describe(&json_output)
    );
}
