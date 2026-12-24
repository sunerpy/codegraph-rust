//! `codegraph affected --filter <GLOB>` matches its glob against whole names
//! (upstream `60b0d7a9`, #3029).
//!
//! The filter was a matcher of its own, anchored at both ends, whose `*` also
//! crossed `/`: `tests/**/*.py` missed `tests/x.py` and the changed test
//! itself, `tests/*.py` took the files below `tests/unit/` and missed
//! `other/tests/`, `e2e/*.spec.ts` missed `apps/web/e2e/`, and a pattern that
//! starts with `/` or `./`, ends with `/` or names only a file matched
//! nothing. The cases below are the fourteen of upstream's
//! `__tests__/cli-affected-filter-globs.test.ts`, on its fixture, against the
//! built binary. Rust's `affected` always prints JSON and has no `--quiet`, so
//! each case reads `affectedTests`.
//!
//! The rules are upstream's: a pattern without a `/` matches the file name at
//! any depth, one with a `/` matches from any folder boundary, a leading `/` or
//! `./` anchors it at the project root, and a trailing `/` takes everything
//! under the folder; `*` stays inside one folder and `**` crosses folders. A
//! `\` reads as `/`, the Windows separator, as the other path arguments read it.
//! A `[...]` or `{...}` matches as glob syntax and also literally, and one
//! that does not parse or compile reads literally only.
//!
//! Every `codegraph` here runs with a private `HOME`, registries of its own and
//! no daemon.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// A test of upstream's fixture: it imports the function the cases change.
const PY_TEST: &str =
    "from math_utils import add_one\n\ndef test_add_one():\n    assert add_one(1) == 2\n";

/// Every test `tests/**/*.py` and `tests/` name in the fixture.
const ALL_PY_TESTS: &[&str] = &[
    "other/tests/test_math_utils.py",
    "tests/test_math_utils.py",
    "tests/unit/deep/test_math_utils.py",
    "tests/unit/test_math_utils.py",
];

/// The tests below the root's own `tests/` folder.
const ROOT_PY_TESTS: &[&str] = &[
    "tests/test_math_utils.py",
    "tests/unit/deep/test_math_utils.py",
    "tests/unit/test_math_utils.py",
];

/// The tests directly in a `tests/` folder, at any depth.
const DIRECT_PY_TESTS: &[&str] = &["other/tests/test_math_utils.py", "tests/test_math_utils.py"];

/// One case: the changed file, the filter, and the tests `affected` names.
struct Case {
    changed: &'static str,
    filter: &'static str,
    tests: &'static [&'static str],
}

/// One filter against changed files given by name: `affected` counts a
/// changed file the filter matches as a test whether or not it exists, so
/// `tests` are the names the filter matches.
struct Names {
    filter: &'static str,
    names: &'static [&'static str],
    tests: &'static [&'static str],
}

static NEXT_FIXTURE: AtomicU32 = AtomicU32::new(0);

/// A fixture project, indexed, in a scratch directory of its own.
struct Fixture {
    base: PathBuf,
    project: String,
}

impl Fixture {
    /// Upstream's fixture.
    fn new() -> Self {
        let spec = |rel: &str| {
            format!("import {{ login }} from '{rel}';\ntest('logs in', () => login('a'));\n")
        };
        Self::with_files(vec![
            (
                "math_utils.py",
                "def add_one(value):\n    return value + 1\n".to_string(),
            ),
            ("tests/test_math_utils.py", PY_TEST.to_string()),
            ("tests/unit/test_math_utils.py", PY_TEST.to_string()),
            ("tests/unit/deep/test_math_utils.py", PY_TEST.to_string()),
            ("other/tests/test_math_utils.py", PY_TEST.to_string()),
            ("checks/math_check.py", PY_TEST.to_string()),
            (
                "tests/test_math_utils.py.bak",
                "# a backup, not a test\n".to_string(),
            ),
            (
                "tests/.hidden.py",
                "# a dotfile the filter names\n".to_string(),
            ),
            (
                "src/login.ts",
                "export function login(user: string): boolean { return user.length > 0; }\n"
                    .to_string(),
            ),
            ("e2e/login.spec.ts", spec("../src/login")),
            ("apps/web/e2e/login.spec.ts", spec("../../../src/login")),
            ("xe2e/login.spec.ts", spec("../src/login")),
        ])
    }

    /// Route folders named the way SvelteKit names them, `[slug]` and `{id}`,
    /// one named `x`, and test files whose names hold a brace without its pair
    /// or an inverted range. Every test imports `src/lib/price.ts`.
    fn routes() -> Self {
        let test = |price: &str| {
            format!("import {{ price }} from '{price}';\ntest('prices', () => price(1));\n")
        };
        Self::with_files(vec![
            (
                "src/lib/price.ts",
                "export function price(n: number): number { return n * 2; }\n".to_string(),
            ),
            ("src/routes/[slug]/page.test.ts", test("../../lib/price")),
            ("src/routes/{id}/page.test.ts", test("../../lib/price")),
            ("src/routes/x/page.test.ts", test("../../lib/price")),
            ("src/a{b.test.ts", test("./lib/price")),
            ("src/a}b.test.ts", test("./lib/price")),
            ("src/[z-a].test.ts", test("./lib/price")),
        ])
    }

    /// Page folders named the way Next.js names dynamic routes, `[id]` and
    /// `[...slug]`, each with a test that imports `lib/price.ts`.
    fn pages() -> Self {
        let test = "import { price } from '../../lib/price';\ntest('prices', () => price(1));\n";
        Self::with_files(vec![
            (
                "lib/price.ts",
                "export function price(n: number): number { return n * 2; }\n".to_string(),
            ),
            ("pages/[id]/page.test.tsx", test.to_string()),
            ("pages/[...slug]/page.test.tsx", test.to_string()),
        ])
    }

    /// `files`, indexed, in a scratch directory of its own.
    fn with_files(files: Vec<(&str, String)>) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-affected-filter-{}-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let project = base.join("project");
        let fixture = Self {
            project: project.to_str().expect("a UTF-8 temp path").to_string(),
            base,
        };
        fs::create_dir_all(fixture.base.join("home")).unwrap();
        for (rel, body) in files {
            let path = project.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, body).unwrap();
        }
        let init = fixture.run(&["init", &fixture.project]);
        assert!(init.status.success(), "init: {}", describe(&init));
        fixture
    }

    /// `codegraph <args>` with the private home, registries of its own, no
    /// daemon, no watcher and none of the switches a developer's shell may set.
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

    /// `affected <changed> --filter <filter>` and the tests it names, or why
    /// it gave none.
    fn affected_tests(&self, changed: &str, filter: &str) -> Result<Vec<String>, String> {
        self.tests_among(&[changed], filter)
    }

    /// `affected <changed...> --filter <filter>` and the tests it names, or
    /// why it gave none.
    fn tests_among(&self, changed: &[&str], filter: &str) -> Result<Vec<String>, String> {
        let mut args = vec!["affected"];
        args.extend(changed);
        args.extend(["--filter", filter, "-p", self.project.as_str()]);
        let output = self.run(&args);
        if !output.status.success() {
            return Err(describe(&output));
        }
        let answer: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("stdout is not JSON ({error}): {}", describe(&output)))?;
        let tests = answer["affectedTests"]
            .as_array()
            .ok_or_else(|| format!("no affectedTests array: {answer}"))?;
        Ok(tests
            .iter()
            .map(|test| test.as_str().unwrap_or_default().to_string())
            .collect())
    }

    /// Every case whose answer is not the one it expects fails the test, named
    /// with what it got.
    #[track_caller]
    fn check(&self, cases: &[Case]) {
        let failures = cases
            .iter()
            .filter_map(|case| {
                let expected: Vec<String> = case.tests.iter().map(|t| t.to_string()).collect();
                match self.affected_tests(case.changed, case.filter) {
                    Ok(got) if got == expected => None,
                    got => Some(format!(
                        "affected {} --filter {}: got {got:?}, expected {expected:?}",
                        case.changed, case.filter
                    )),
                }
            })
            .collect::<Vec<_>>();
        assert!(
            failures.is_empty(),
            "{} of {} cases failed:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
    }

    /// [`Fixture::check`] for filters against changed files given by name.
    #[track_caller]
    fn check_names(&self, cases: &[Names]) {
        let failures = cases
            .iter()
            .filter_map(|case| {
                let expected: Vec<String> = case.tests.iter().map(|t| t.to_string()).collect();
                match self.tests_among(case.names, case.filter) {
                    Ok(got) if got == expected => None,
                    got => Some(format!(
                        "affected {:?} --filter {:?}: got {got:?}, expected {expected:?}",
                        case.names, case.filter
                    )),
                }
            })
            .collect::<Vec<_>>();
        assert!(
            failures.is_empty(),
            "{} of {} cases failed:\n{}",
            failures.len(),
            cases.len(),
            failures.join("\n")
        );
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

#[test]
fn double_star_matches_zero_folders_so_a_test_directly_in_tests_counts() {
    Fixture::new().check(&[
        Case {
            changed: "math_utils.py",
            filter: "tests/**/*.py",
            tests: ALL_PY_TESTS,
        },
        // The changed test matches its own filter.
        Case {
            changed: "tests/test_math_utils.py",
            filter: "tests/**/*.py",
            tests: &["tests/test_math_utils.py"],
        },
    ]);
}

#[test]
fn a_slash_pattern_matches_from_folder_boundaries_at_any_depth() {
    Fixture::new().check(&[
        // Not `xe2e/`, a folder whose name only ends in `e2e`.
        Case {
            changed: "src/login.ts",
            filter: "e2e/*.spec.ts",
            tests: &["apps/web/e2e/login.spec.ts", "e2e/login.spec.ts"],
        },
        // `*` stays inside the `tests/` folder, wherever that folder is.
        Case {
            changed: "math_utils.py",
            filter: "tests/*.py",
            tests: DIRECT_PY_TESTS,
        },
    ]);
}

#[test]
fn a_leading_slash_or_dot_slash_anchors_the_pattern_at_the_project_root() {
    Fixture::new().check(&[
        Case {
            changed: "math_utils.py",
            filter: "/tests/*.py",
            tests: &["tests/test_math_utils.py"],
        },
        Case {
            changed: "math_utils.py",
            filter: "./tests/*.py",
            tests: &["tests/test_math_utils.py"],
        },
        Case {
            changed: "math_utils.py",
            filter: "/tests/**/*.py",
            tests: ROOT_PY_TESTS,
        },
        Case {
            changed: "src/login.ts",
            filter: "/e2e/*.spec.ts",
            tests: &["e2e/login.spec.ts"],
        },
    ]);
}

#[test]
fn a_trailing_slash_takes_everything_under_the_folder() {
    Fixture::new().check(&[Case {
        changed: "math_utils.py",
        filter: "tests/",
        tests: ALL_PY_TESTS,
    }]);
}

#[test]
fn a_pattern_without_a_slash_matches_the_file_name_at_any_depth() {
    Fixture::new().check(&[Case {
        changed: "math_utils.py",
        filter: "test_*.py",
        tests: ALL_PY_TESTS,
    }]);
}

/// The four upstream cases the old matcher already answered keep their
/// answers.
#[test]
fn whole_names_folders_outside_the_test_conventions_and_dotfiles_keep_their_answers() {
    Fixture::new().check(&[
        // A changed `.bak` file is no test under `tests/*.py`.
        Case {
            changed: "tests/test_math_utils.py.bak",
            filter: "tests/*.py",
            tests: &[],
        },
        Case {
            changed: "src/login.ts",
            filter: "*.spec.ts",
            tests: &[
                "apps/web/e2e/login.spec.ts",
                "e2e/login.spec.ts",
                "xe2e/login.spec.ts",
            ],
        },
        // A folder no test convention names.
        Case {
            changed: "math_utils.py",
            filter: "checks/*.py",
            tests: &["checks/math_check.py"],
        },
        // `*` matches a name that starts with a dot.
        Case {
            changed: "tests/.hidden.py",
            filter: "tests/*.py",
            tests: &["tests/.hidden.py"],
        },
    ]);
}

/// A `\` in the filter reads as `/`, as Windows writes a path, on every
/// platform: a stored path always uses `/` and never holds a `\`.
#[test]
fn a_backslash_reads_as_a_folder_separator() {
    Fixture::new().check(&[
        Case {
            changed: "math_utils.py",
            filter: r"tests\*.py",
            tests: DIRECT_PY_TESTS,
        },
        Case {
            changed: "math_utils.py",
            filter: r".\tests\*.py",
            tests: &["tests/test_math_utils.py"],
        },
        Case {
            changed: "math_utils.py",
            filter: r"\tests\**\*.py",
            tests: ROOT_PY_TESTS,
        },
        Case {
            changed: "math_utils.py",
            filter: r"tests\",
            tests: ALL_PY_TESTS,
        },
    ]);
}

/// `[...]` and `{...}` also match themselves, as picomatch's brackets do, so
/// a filter names a route folder such as SvelteKit's `[slug]`, and a stored
/// path is its own filter. The class and the alternatives keep matching what
/// they name.
#[test]
fn brackets_and_braces_also_match_themselves() {
    const SLUG: &[&str] = &["src/routes/[slug]/page.test.ts"];
    const ID: &[&str] = &["src/routes/{id}/page.test.ts"];
    let price = "src/lib/price.ts";
    Fixture::routes().check(&[
        Case {
            changed: price,
            filter: "src/routes/[slug]/*.test.ts",
            tests: SLUG,
        },
        // The stored path itself.
        Case {
            changed: price,
            filter: "src/routes/[slug]/page.test.ts",
            tests: SLUG,
        },
        Case {
            changed: price,
            filter: "src/routes/[slug]/",
            tests: SLUG,
        },
        // From a folder boundary below the root, as every glob with a `/`.
        Case {
            changed: price,
            filter: "routes/[slug]/*.test.ts",
            tests: SLUG,
        },
        Case {
            changed: price,
            filter: "routes/{id}/page.test.ts",
            tests: ID,
        },
        Case {
            changed: price,
            filter: "src/routes/{id}/*.test.ts",
            tests: ID,
        },
        Case {
            changed: price,
            filter: "src/routes/{id}/page.test.ts",
            tests: ID,
        },
        // A class and a group of alternatives, as globs.
        Case {
            changed: price,
            filter: "src/routes/[wxyz]/*.test.ts",
            tests: &["src/routes/x/page.test.ts"],
        },
        Case {
            changed: price,
            filter: "src/routes/{x,y}/*.test.ts",
            tests: &["src/routes/x/page.test.ts"],
        },
    ]);
}

/// `[*]` names a `*`, or a folder named `[*]` itself, and no other folder in
/// brackets, such as Next.js's route folders `[id]` and `[...slug]`.
#[test]
fn a_wildcard_between_brackets_names_no_other_route_folder() {
    let price = "lib/price.ts";
    Fixture::pages().check(&[
        Case {
            changed: price,
            filter: "pages/[*]/*.test.tsx",
            tests: &[],
        },
        // The folder the glob names as written, and every folder.
        Case {
            changed: price,
            filter: "pages/[id]/*.test.tsx",
            tests: &["pages/[id]/page.test.tsx"],
        },
        Case {
            changed: price,
            filter: "pages/*/*.test.tsx",
            tests: &["pages/[...slug]/page.test.tsx", "pages/[id]/page.test.tsx"],
        },
    ]);
}

/// Read as the characters themselves, a `[...]` or `{...}` is literal from
/// its `[` or `{` to the `]` or `}` that closes it, a `*` or `?` inside
/// included, and so is everything after a `[` or `{` that nothing closes.
#[test]
fn a_wildcard_between_brackets_or_braces_is_literal_in_their_literal_reading() {
    Fixture::pages().check_names(&[
        Names {
            filter: "a[*].py",
            names: &["a*.py", "a[*].py", "a[].py", "a[b].py", "ab.py"],
            tests: &["a*.py", "a[*].py"],
        },
        Names {
            filter: "pages/[*]/*.test.tsx",
            names: &[
                "pages/*/a.test.tsx",
                "pages/[...slug]/a.test.tsx",
                "pages/[id]/a.test.tsx",
            ],
            tests: &["pages/*/a.test.tsx"],
        },
        Names {
            filter: "src/[?].ts",
            names: &["src/?.ts", "src/[?].ts", "src/[x].ts"],
            tests: &["src/?.ts", "src/[?].ts"],
        },
        Names {
            filter: "{a*,b}",
            names: &["axyz", "b", "{a*,b}", "{a,b}", "{axyz,b}"],
            tests: &["axyz", "b", "{a*,b}"],
        },
        Names {
            filter: "tests/{x*",
            names: &["tests/{x*", "tests/{xyz"],
            tests: &["tests/{x*"],
        },
    ]);
}

/// A negated class, `[!...]` or `[^...]`, stays inside one folder as `?`
/// does: it matches no `/`. Its members are the ones globset reads, a `-` at
/// either end, a `]` first or a range that starts at `]` included.
#[test]
fn a_negated_class_stays_inside_one_folder() {
    Fixture::pages().check_names(&[
        Names {
            filter: "lib/src[!x]a.ts",
            names: &["lib/src/a.ts", "lib/srcxa.ts", "lib/srcya.ts"],
            tests: &["lib/srcya.ts"],
        },
        Names {
            filter: "lib/src[^x]a.ts",
            names: &["lib/src/a.ts", "lib/srcxa.ts", "lib/srcya.ts"],
            tests: &["lib/srcya.ts"],
        },
        Names {
            filter: "src/tests[!_]*/a.py",
            names: &["src/tests/x/a.py", "src/testsX/a.py", "src/tests_x/a.py"],
            tests: &["src/testsX/a.py"],
        },
        Names {
            filter: "d/x[!a-]y",
            names: &["d/x-y", "d/x/y", "d/xay", "d/xby"],
            tests: &["d/xby"],
        },
        Names {
            filter: "d/x[!-a]y",
            names: &["d/x-y", "d/x/y", "d/xay", "d/xby"],
            tests: &["d/xby"],
        },
        Names {
            filter: "d/x[!]]y",
            names: &["d/x/y", "d/x]y", "d/xby"],
            tests: &["d/xby"],
        },
        Names {
            filter: "d/x[^-]y",
            names: &["d/x-y", "d/x/y", "d/xby"],
            tests: &["d/xby"],
        },
        Names {
            filter: "d/x[!]-a]y",
            names: &["d/x/y", "d/x]y", "d/x^y", "d/xay", "d/xby"],
            tests: &["d/xby"],
        },
    ]);
}

/// A negated class of consecutive characters that are not ASCII, such as
/// `[^аб]` or `[^èé]`, leaves out what globset's own reading of it leaves
/// out, and `/`: a class matches one byte and globset reads each member as
/// its UTF-8 bytes, so a name with another such character still matches.
/// picomatch, which matches a class against one character, gives each of
/// these answers too.
#[test]
fn a_negated_class_of_consecutive_non_ascii_characters_takes_other_non_ascii_names() {
    Fixture::pages().check_names(&[
        Names {
            filter: "[^аб]*.py",
            names: &["x.py", "é.py", "γ.py", "а.py", "б.py"],
            tests: &["x.py", "é.py", "γ.py"],
        },
        Names {
            filter: "*[^аб].py",
            names: &["x.py", "аа.py", "в.py", "тв.py"],
            tests: &["x.py", "в.py", "тв.py"],
        },
        Names {
            filter: "*[^èé].txt",
            names: &["cafe.txt", "café.txt", "cafê.txt", "menü.txt"],
            tests: &["cafe.txt", "cafê.txt", "menü.txt"],
        },
    ]);
}

/// A `{` or a `}` without its pair, or an inverted range such as `[z-a]`, is
/// no glob syntax: the filter reads it literally instead of stopping, so a
/// stored name that holds one is its own filter. picomatch does not stop
/// either.
#[test]
fn a_glob_whose_braces_or_range_do_not_parse_reads_literally() {
    let price = "src/lib/price.ts";
    Fixture::routes().check(&[
        Case {
            changed: price,
            filter: "src/a{b.test.ts",
            tests: &["src/a{b.test.ts"],
        },
        Case {
            changed: price,
            filter: "src/a}b.test.ts",
            tests: &["src/a}b.test.ts"],
        },
        Case {
            changed: price,
            filter: "src/[z-a].test.ts",
            tests: &["src/[z-a].test.ts"],
        },
        Case {
            changed: price,
            filter: "tests/{a,b",
            tests: &[],
        },
    ]);
}

/// Braces nested past what a glob compiles to read literally as well,
/// instead of stopping `codegraph` with a panic.
#[test]
fn a_glob_nested_too_deeply_to_compile_reads_literally() {
    let deep = format!("{}a{}", "{".repeat(300), "}".repeat(300));
    let fixture = Fixture::routes();
    assert_eq!(fixture.affected_tests(&deep, &deep), Ok(vec![deep.clone()]));
}

/// Braces nested tens of thousands deep read literally too, where compiling
/// them as glob syntax would overflow the stack and abort `codegraph`. The
/// glob is one argument of 100,001 bytes, within the 131,072 bytes Linux
/// allows one argument; Windows' whole command line holds 32,767 characters.
#[cfg(unix)]
#[test]
fn braces_nested_tens_of_thousands_deep_read_literally_without_a_crash() {
    let deep = format!("{}a{}", "{".repeat(50_000), "}".repeat(50_000));
    let fixture = Fixture::routes();
    let output = fixture.run(&["affected", &deep, "--filter", &deep, "-p", &fixture.project]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let excerpt: String = stderr.chars().take(400).collect();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}; stderr: {excerpt}",
        output.status
    );
    assert!(!stderr.contains("overflow"), "stderr: {excerpt}");
    let answer: Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    assert!(
        answer["affectedTests"] == serde_json::json!([deep]),
        "affectedTests must name the changed file the glob spells: {} entries",
        answer["affectedTests"].as_array().map_or(0, Vec::len)
    );
}

/// `--filter ""` is no filter, as upstream's `if (options.filter)` reads it:
/// the default test-path heuristics decide, instead of an answer in which
/// nothing is a test.
#[test]
fn an_empty_filter_is_no_filter() {
    let fixture = Fixture::new();
    let project = fixture.project.as_str();
    let unfiltered = fixture.run(&["affected", "math_utils.py", "-p", project]);
    assert!(unfiltered.status.success(), "{}", describe(&unfiltered));
    let answer: Value = serde_json::from_slice(&unfiltered.stdout).expect("JSON");
    assert_eq!(answer["affectedTests"], serde_json::json!(ALL_PY_TESTS));
    let empty = fixture.run(&["affected", "math_utils.py", "--filter", "", "-p", project]);
    assert!(empty.status.success(), "{}", describe(&empty));
    assert_eq!(
        String::from_utf8_lossy(&empty.stdout),
        String::from_utf8_lossy(&unfiltered.stdout),
        "--filter \"\" must answer as no --filter"
    );
}

/// The filter is used as given. It is not trimmed, so a space at either end
/// or a tab is part of the glob and `" "` is a glob, not an empty filter.
/// Its line breaks are checked as written: an escape of one decodes after
/// the check, so an escaped line break at either end names a name that holds
/// one there.
#[test]
fn a_filter_is_used_as_given() {
    let fixture = Fixture::new();
    fixture.check(&[
        Case {
            changed: "math_utils.py",
            filter: " tests/**",
            tests: &[],
        },
        Case {
            changed: "math_utils.py",
            filter: " ",
            tests: &[],
        },
    ]);
    fixture.check_names(&[
        Names {
            filter: " tests/**",
            names: &[" tests/a.py", "tests/a.py"],
            tests: &[" tests/a.py"],
        },
        Names {
            filter: " ",
            names: &[" ", "a.py"],
            tests: &[" "],
        },
        Names {
            filter: "\ttests/**",
            names: &["\ttests/a.py", "tests/a.py"],
            tests: &["\ttests/a.py"],
        },
        Names {
            filter: r"\u{000A}lib/a.ts",
            names: &["\nlib/a.ts", "lib/a.ts"],
            tests: &["\nlib/a.ts"],
        },
        Names {
            filter: r"tests/\u{000D}",
            names: &["tests/\r", "tests/a.py"],
            tests: &["tests/\r"],
        },
    ]);
}

/// A filter that ends with a line break, such as the CR a line read from a
/// file with CRLF line endings keeps, stops `affected` with an error that
/// names it, escaped, instead of an answer in which nothing is a test. No
/// stored name ends with a line break: a file whose name does is never
/// indexed.
#[test]
fn a_filter_that_ends_with_a_line_break_is_an_error_naming_it() {
    let fixture = Fixture::new();
    for (filter, shown) in [
        ("tests/**/*.py\r", "tests/**/*.py\\u{000D}"),
        ("tests/**/*.py\r\n", "tests/**/*.py\\u{000D}\\u{000A}"),
        ("tests/\n", "tests/\\u{000A}"),
    ] {
        let output = fixture.run(&[
            "affected",
            "math_utils.py",
            "--filter",
            filter,
            "-p",
            &fixture.project,
        ]);
        let what = format!("--filter {filter:?}: {}", describe(&output));
        assert_eq!(output.status.code(), Some(1), "{what}");
        assert!(output.stdout.is_empty(), "{what}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "invalid --filter glob \"{shown}\": it ends with a line break (CR or LF), "
            )),
            "{what}"
        );
    }
}

/// The pattern is not trimmed, and a line break anywhere but at its end is
/// part of the glob: a stored name can hold one, and its first folder or a
/// file at the root can even start with one. A filter that starts with a
/// line break used to stop `affected` as one that ends with one does; it now
/// matches the names it spells.
#[test]
fn a_filter_that_starts_with_a_line_break_matches_as_given() {
    Fixture::new().check_names(&[
        Names {
            filter: "\ntests/",
            names: &["\ntests/a.py", "tests/a.py"],
            tests: &["\ntests/a.py"],
        },
        Names {
            filter: "\rtests/",
            names: &["\rtests/a.py", "tests/a.py"],
            tests: &["\rtests/a.py"],
        },
        Names {
            filter: "\ntest_*.py",
            names: &["test_a.py", "x/\ntest_a.py"],
            tests: &["x/\ntest_a.py"],
        },
    ]);
}

/// A stored path that starts with a line break, a file at the root or one in
/// a folder at the root, is its own filter, as every other stored path is.
#[cfg(unix)]
#[test]
fn a_stored_path_that_starts_with_a_line_break_is_its_own_filter() {
    let test = "import { price } from './lib/price';\ntest('prices', () => price(1));\n";
    let fixture = Fixture::with_files(vec![
        (
            "lib/price.ts",
            "export function price(n: number): number { return n * 2; }\n".to_string(),
        ),
        ("\nedge.test.ts", test.to_string()),
        ("\rtests/b.test.ts", test.replace("./lib", "../lib")),
    ]);
    // Both are indexed, and the default heuristics take them as tests.
    let unfiltered = fixture.run(&["affected", "lib/price.ts", "-p", &fixture.project]);
    assert!(unfiltered.status.success(), "{}", describe(&unfiltered));
    let answer: Value = serde_json::from_slice(&unfiltered.stdout).expect("JSON");
    assert_eq!(
        answer["affectedTests"],
        serde_json::json!(["\nedge.test.ts", "\rtests/b.test.ts"]),
        "{}",
        describe(&unfiltered)
    );
    fixture.check(&[
        Case {
            changed: "lib/price.ts",
            filter: "\nedge.test.ts",
            tests: &["\nedge.test.ts"],
        },
        Case {
            changed: "\nedge.test.ts",
            filter: "\nedge.test.ts",
            tests: &["\nedge.test.ts"],
        },
        Case {
            changed: "lib/price.ts",
            filter: "\rtests/b.test.ts",
            tests: &["\rtests/b.test.ts"],
        },
        Case {
            changed: "lib/price.ts",
            filter: "\rtests/",
            tests: &["\rtests/b.test.ts"],
        },
    ]);
}

/// A filter that cannot be used stops `affected` before it reads the project:
/// in a folder with no index, the error is the filter's, not the missing
/// index's, and the folder is left as it was.
#[test]
fn a_filter_that_cannot_be_used_stops_before_the_project_is_read() {
    let fixture = Fixture::new();
    let bare = fixture.base.join("bare");
    fs::create_dir_all(&bare).unwrap();
    let bare_arg = bare.to_str().expect("a UTF-8 temp path");
    let output = fixture.run(&["affected", "a.ts", "--filter", "tests/\r", "-p", bare_arg]);
    let what = describe(&output);
    assert_eq!(output.status.code(), Some(1), "{what}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid --filter glob \"tests/\\u{000D}\": "),
        "{what}"
    );
    assert!(!stderr.contains("not initialized"), "{what}");
    assert_eq!(fs::read_dir(&bare).unwrap().count(), 0, "{what}");
}
