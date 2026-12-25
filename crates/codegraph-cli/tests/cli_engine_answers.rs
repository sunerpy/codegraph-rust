//! `codegraph node` prints what it always printed: a file read is one page of
//! 2,000 lines, a symbol answer is cut at 50,000 bytes, and a symbol line
//! names neither a node id nor a viewer link. It reads none of
//! `CODEGRAPH_MCP_MAX_OUTPUT_BYTES`, `CODEGRAPH_MCP_NODE_IDS` and
//! `CODEGRAPH_UI_BASE_URL`, which only the MCP servers read.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

/// What a cut answer ends with.
const TRUNCATION_NOTE: &str = "\n\n... (output truncated)";

/// A scratch folder with the registries every process the test starts uses;
/// removed on drop.
struct Scratch {
    base: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "cg-cli-answers-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).unwrap();
        Self { base }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(bin());
        command
            .current_dir(&self.base)
            .env_remove("CODEGRAPH_DIR")
            .env_remove("CODEGRAPH_MCP_MAX_OUTPUT_BYTES")
            .env_remove("CODEGRAPH_MCP_NODE_IDS")
            .env_remove("CODEGRAPH_UI_BASE_URL")
            .env_remove("CODEGRAPH_DEBUG")
            .env_remove("RUST_LOG")
            .env("CODEGRAPH_NO_DAEMON", "1")
            .env("CODEGRAPH_NO_WATCH", "1")
            .env("CODEGRAPH_MCP_REGISTRY_DIR", self.base.join("mcp-registry"))
            .env(
                "CODEGRAPH_HTTP_REGISTRY_DIR",
                self.base.join("http-registry"),
            )
            .stdin(Stdio::null());
        command
    }

    /// `project/` with `src/long.ts`, 2,500 lines of 40 bytes, and
    /// `src/body.ts`, one function whose body is longer than 50,000 bytes,
    /// indexed.
    fn indexed_project(&self) -> PathBuf {
        let project = self.base.join("project");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("src/long.ts"), forty_byte_lines(2_500)).unwrap();
        let body = (1..=1_500)
            .map(|n| format!("  const value_{n:05} = {n}; // padding the body out"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(
            project.join("src/body.ts"),
            format!("export function long_body(): number {{\n{body}\n  return 0;\n}}\n"),
        )
        .unwrap();
        let output = self
            .command()
            .arg("init")
            .arg(&project)
            .output()
            .expect("run codegraph init");
        assert!(
            output.status.success(),
            "init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        project
    }

    /// `codegraph node <target> -p <project>`, with
    /// `CODEGRAPH_MCP_MAX_OUTPUT_BYTES` set to `cap` when given.
    fn node(&self, project: &Path, target: &str, cap: Option<&str>) -> Output {
        match cap {
            Some(cap) => {
                self.node_with(project, target, &[("CODEGRAPH_MCP_MAX_OUTPUT_BYTES", cap)])
            }
            None => self.node_with(project, target, &[]),
        }
    }

    /// `codegraph node <target> -p <project>` with each of `env` set.
    fn node_with(&self, project: &Path, target: &str, env: &[(&str, &str)]) -> Output {
        let mut command = self.command();
        command.arg("node").arg(target).arg("-p").arg(project);
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().expect("run codegraph node");
        assert!(
            output.status.success(),
            "node {target} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

/// `count` source lines of 40 bytes, joined by line breaks with none after
/// the last: a constant first, so the file has a symbol, then comments.
fn forty_byte_lines(count: usize) -> String {
    (1..=count)
        .map(|n| {
            let mut line = if n == 1 {
                "export const first_value = 1; //".to_string()
            } else {
                format!("// line {n:05} of a long file ")
            };
            while line.len() < 40 {
                line.push('.');
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_file_read_is_one_page_of_two_thousand_lines() {
    let scratch = Scratch::new("file");
    let project = scratch.indexed_project();
    let output = scratch.node(&project, "src/long.ts", None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let source = forty_byte_lines(2_500);
    for (n, line) in source.split('\n').take(2_000).enumerate() {
        let numbered = format!("\n{}\t{line}\n", n + 1);
        assert!(stdout.contains(&numbered), "line {} is missing", n + 1);
    }
    assert!(!stdout.contains("\n2001\t"), "past line 2,000");
    assert!(
        stdout.ends_with(
            "\n\n(lines 1–2000 of 2500 — pass `offset`/`limit` for another range, or `codegraph_node <symbol>` for one symbol in full)\n"
        ),
        "{} bytes, ending {:?}",
        stdout.len(),
        stdout.lines().last()
    );
    let capped = scratch.node(&project, "src/long.ts", Some("5000"));
    assert_eq!(
        String::from_utf8(capped.stdout).unwrap(),
        stdout,
        "the MCP override changed the CLI's file read"
    );
}

#[test]
fn a_symbol_answer_is_cut_at_fifty_thousand_bytes() {
    let scratch = Scratch::new("symbol");
    let project = scratch.indexed_project();
    let output = scratch.node(&project, "long_body", None);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let kept = stdout
        .strip_suffix(&format!("{TRUNCATION_NOTE}\n"))
        .unwrap_or_else(|| panic!("not cut: {} bytes", stdout.len()));
    assert!(
        kept.len() <= 50_000 && kept.len() > 49_000,
        "{} bytes kept",
        kept.len()
    );
    assert!(kept.contains("long_body"), "not the symbol's answer");
    let capped = scratch.node(&project, "long_body", Some("5000"));
    assert_eq!(
        String::from_utf8(capped.stdout).unwrap(),
        stdout,
        "the MCP override changed the CLI's symbol answer"
    );
}

#[test]
fn a_same_named_symbol_answer_names_no_id_and_links_nothing() {
    let scratch = Scratch::new("same-named");
    let project = scratch.base.join("same-named");
    fs::create_dir_all(project.join("src")).unwrap();
    for (file, value) in [("a", 1), ("b", 2)] {
        fs::write(
            project.join(format!("src/{file}.ts")),
            format!("export function run(): number {{\n  return {value};\n}}\n"),
        )
        .unwrap();
    }
    let output = scratch
        .command()
        .arg("init")
        .arg(&project)
        .output()
        .expect("run codegraph init");
    assert!(
        output.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plain = String::from_utf8(scratch.node(&project, "run", None).stdout).unwrap();
    assert!(plain.contains("definitions named \"run\""), "{plain}");
    let with_both = scratch.node_with(
        &project,
        "run",
        &[
            ("CODEGRAPH_MCP_NODE_IDS", "all"),
            ("CODEGRAPH_UI_BASE_URL", "http://x/"),
        ],
    );
    let with_both = String::from_utf8(with_both.stdout).unwrap();
    assert!(!with_both.contains(" · id: "), "{with_both}");
    assert!(!with_both.contains(" · view: "), "{with_both}");
    assert_eq!(
        with_both, plain,
        "the MCP variables changed the CLI's answer"
    );
}
