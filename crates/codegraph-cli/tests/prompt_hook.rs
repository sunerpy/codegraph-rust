//! End-to-end tests for the hidden `codegraph prompt-hook` subcommand.
//!
//! `prompt-hook` is a confidence-tiered gate (upstream #1126 multilingual gate
//! + #1136 graph-derived MEDIUM tier, telemetry EXCLUDED):
//! - HIGH — a structural keyword (any of ~29 covered languages) OR a code token
//!   verified in the index → full `codegraph_explore` injection.
//! - MEDIUM — prose words match indexed symbol-name segments → a short
//!   symbol-pointer hint (never runs explore).
//! - silent — nothing verified → zero-cost no-op.
//!
//! Mirrors the spawn-the-real-binary pattern of `sync_incremental.rs` /
//! `installer.rs` via `CARGO_BIN_EXE_codegraph`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use codegraph_core::IndexPaths;
use codegraph_store::{ExtractionStatus, IndexLease, Store};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph-cli is under crates/")
        .to_path_buf()
}

fn mini_fixture() -> PathBuf {
    workspace_root().join("crates/codegraph-bench/fixtures/mini")
}

fn medium_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/prompt_hook_medium")
}

fn copy_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "codegraph-cli-prompt-hook-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn cli(args: &[&str]) -> (String, String, bool) {
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .output()
        .expect("run codegraph binary");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

/// Run `prompt-hook` feeding text over stdin (no positional/flag arg).
fn cli_stdin(args: &[&str], stdin_text: &str) -> (String, String, bool) {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codegraph binary");
    child
        .stdin
        .as_mut()
        .expect("child stdin")
        .write_all(stdin_text.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait codegraph");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

fn index_fixture(fixture: &Path, subdir: &str, label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join(subdir);
    copy_tree(fixture, &project);
    let (out, err, ok) = cli(&["init", project.to_str().unwrap()]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    (dir, project)
}

fn index_mini(label: &str) -> (TestDir, PathBuf) {
    index_fixture(&mini_fixture(), "mini", label)
}

fn index_medium(label: &str) -> (TestDir, PathBuf) {
    index_fixture(&medium_fixture(), "medium", label)
}

// === HIGH tier: named-symbol code token (call form) =========================

#[test]
fn prompt_hook_high_tier_on_call_form() {
    let (_dir, project) = index_mini("emit");

    // `Counter()` is a code token (call form) — a bare `Counter` is NOT (no
    // inner camelCase / underscore / `(` / `.`), so the HIGH named-symbol path
    // must use the call form. The fixture defines `Counter` in src/math.ts.
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "Counter()",
    ]);
    assert!(ok, "prompt-hook failed: stdout={out} stderr={err}");
    assert!(
        out.contains("Counter"),
        "expected explore output referencing Counter, got:\n{out}"
    );
    // `Counter()` names one symbol, so explore answers with its definition
    // and every line that uses it (upstream #3407).
    assert!(
        out.contains("**`Counter`** (class) — defined at `src/math.ts:5`"),
        "expected codegraph_explore-style content, got:\n{out}"
    );
    assert!(
        out.contains("<codegraph_context"),
        "HIGH tier must wrap in <codegraph_context>, got:\n{out}"
    );
}

#[test]
fn prompt_hook_call_form_from_stdin() {
    let (_dir, project) = index_mini("stdin");

    let (out, err, ok) = cli_stdin(
        &["prompt-hook", "--path", project.to_str().unwrap()],
        "Counter()",
    );
    assert!(ok, "prompt-hook (stdin) failed: stdout={out} stderr={err}");
    assert!(
        out.contains("Counter"),
        "expected stdin call form to drive explore output, got:\n{out}"
    );
}

// === HIGH tier: structural keyword path =====================================

#[test]
fn gate_fires_on_calls_in_sentence() {
    let (_dir, project) = index_mini("calls-sentence");
    // "what calls Counter()" fires HIGH via the STRUCTURAL-KEYWORD path
    // (`calls`), independent of the tokenizer (#1138 branch-local boundary).
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "what calls Counter()",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context"),
        "expected context, got:\n{out}"
    );
    assert!(
        out.contains("Counter"),
        "expected Counter in output, got:\n{out}"
    );
}

#[test]
fn gate_fires_on_inflected_and_phrase() {
    let (_dir, project) = index_mini("inflected");
    for q in ["what are the data flows here", "why does the counter reset"] {
        let (out, err, ok) = cli(&[
            "prompt-hook",
            "--path",
            project.to_str().unwrap(),
            "--query",
            q,
        ]);
        assert!(ok, "failed for {q:?}: stdout={out} stderr={err}");
        assert!(
            out.contains("<codegraph_context"),
            "inflected/phrase prompt {q:?} must emit context, got:\n{out}"
        );
    }
}

#[test]
fn gate_fires_on_devanagari() {
    let (_dir, project) = index_mini("devanagari");
    // Hindi/Devanagari structural question (combining-mark entry, Blocker 1).
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "यह कैसे काम करता है",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context"),
        "Devanagari structural prompt must emit context, got:\n{out}"
    );
}

#[test]
fn gate_fires_on_non_english() {
    let (_dir, project) = index_mini("non-english");
    for q in ["comment marche le compteur", "这个计数器如何工作"] {
        let (out, err, ok) = cli(&[
            "prompt-hook",
            "--path",
            project.to_str().unwrap(),
            "--query",
            q,
        ]);
        assert!(ok, "failed for {q:?}: stdout={out} stderr={err}");
        assert!(
            out.contains("<codegraph_context"),
            "non-English structural prompt {q:?} must emit context, got:\n{out}"
        );
    }
}

// === silent tier ============================================================

#[test]
fn gate_silent_on_plain_prose() {
    let (_dir, project) = index_mini("silent-prose");
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "please fix this typo",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.trim().is_empty(),
        "plain prose must be silent, got:\n{out}"
    );
}

#[test]
fn gate_no_false_fire_on_ordinary_words() {
    let (_dir, project) = index_mini("no-false-fire");
    for q in ["about Connecticut weather", "i have a callus"] {
        let (out, err, ok) = cli(&[
            "prompt-hook",
            "--path",
            project.to_str().unwrap(),
            "--query",
            q,
        ]);
        assert!(ok, "failed for {q:?}: stdout={out} stderr={err}");
        assert!(
            out.trim().is_empty(),
            "ordinary-word prompt {q:?} must not fire, got:\n{out}"
        );
    }
}

/// PT/ES "como" and DE "wie" are everyday words; alone they are not structural
/// evidence. Another structural keyword still fires (upstream #1654).
#[test]
fn everyday_como_and_wie_need_corroboration() {
    let (_dir, project) = index_mini("como-wie");
    let hook = |q: &str| {
        let (out, err, ok) = cli(&[
            "prompt-hook",
            "--path",
            project.to_str().unwrap(),
            "--query",
            q,
        ]);
        assert!(ok, "failed for {q:?}: stdout={out} stderr={err}");
        out
    };
    for q in [
        "eu como pizza toda sexta",
        "faz como a gente combinou ontem",
        "commita isso como fix, nao como feat",
        "hazlo como ayer",
        "mach es wie gestern",
    ] {
        let out = hook(q);
        assert!(
            out.trim().is_empty(),
            "everyday {q:?} must stay silent, got:\n{out}"
        );
    }
    for q in [
        "como funciona a máquina de estados?",
        "wie funktioniert die Zustandsmaschine?",
    ] {
        let out = hook(q);
        assert!(
            out.contains("<codegraph_context"),
            "{q:?} carries another structural keyword, got:\n{out}"
        );
    }
}

// === JSON payload parsing ====================================================

#[test]
fn prompt_hook_parses_userpromptsubmit_json() {
    let (_dir, project) = index_mini("json-payload");
    // Real Claude UserPromptSubmit payload — no --path, no arg. The gate must
    // read `.prompt` (fires HIGH via `how`/`does`), resolve the project from
    // `.cwd`, and NOT feed the literal `{"prompt"` blob into the gate.
    let payload = format!(
        r#"{{"prompt":"how does Counter work","cwd":"{}"}}"#,
        project.to_str().unwrap().replace('\\', "\\\\")
    );
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &payload);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context"),
        "JSON payload must emit context, got:\n{out}"
    );
    assert!(
        out.contains("Counter"),
        "must reference Counter (read .prompt), got:\n{out}"
    );
    assert!(
        !out.contains("{\"prompt\""),
        "must not treat the JSON blob as the query, got:\n{out}"
    );
}

/// Functions named after fields of Claude Code's `UserPromptSubmit` payload,
/// so a payload read whole as the query names symbols of the project.
const PAYLOAD_FIELD_NAMES_PY: &str = "def session_id(request):\n    return request.headers.get(\"x-session\")\n\n\ndef permission_mode(user):\n    return \"default\" if user else \"plan\"\n";

/// An indexed project whose one file is [`PAYLOAD_FIELD_NAMES_PY`].
fn index_payload_field_names(label: &str) -> (TestDir, PathBuf) {
    let dir = TestDir::new(label);
    let project = dir.path().join("sess");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("session.py"), PAYLOAD_FIELD_NAMES_PY).unwrap();
    let (out, err, ok) = cli(&["init", project.to_str().unwrap()]);
    assert!(ok, "init failed: stdout={out} stderr={err}");
    (dir, project)
}

/// What `prompt-hook` prints for `stdin_text` when it runs the way Claude
/// Code runs it: with no argument, in the project folder.
fn hook_in_project(project: &Path, stdin_text: &str) -> String {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .arg("prompt-hook")
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codegraph binary");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(stdin_text.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait codegraph");
    let out = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "prompt-hook failed for {stdin_text:?}: stdout={out} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    out
}

/// A `UserPromptSubmit` payload from `project` whose `prompt` field is
/// `prompt`, or that has no `prompt` field when it is `None`.
fn payload_from(project: &Path, prompt: Option<serde_json::Value>) -> String {
    let mut payload = serde_json::json!({
        "session_id": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        "transcript_path": project.join("transcript.jsonl").to_str().unwrap(),
        "cwd": project.to_str().unwrap(),
        "permission_mode": "default",
        "hook_event_name": "UserPromptSubmit",
    });
    if let Some(prompt) = prompt {
        payload["prompt"] = prompt;
    }
    payload.to_string()
}

/// A payload's query is its `prompt`: one whose prompt is empty, blank,
/// `null` or missing has none, so the hook is silent, and the rest of the
/// payload, whose `session_id` and `permission_mode` name functions here, is
/// never read as the query.
#[test]
fn a_payload_with_no_prompt_is_silent() {
    let (_dir, project) = index_payload_field_names("payload-no-prompt");
    let asked = hook_in_project(
        &project,
        &payload_from(&project, Some(serde_json::json!("what calls session_id()"))),
    );
    assert!(
        asked.contains("<codegraph_context") && asked.contains("session_id"),
        "a payload with a question is answered, got:\n{asked}"
    );
    let injected: Vec<String> = [
        Some(serde_json::json!("")),
        Some(serde_json::json!("  ")),
        Some(serde_json::Value::Null),
        None,
    ]
    .into_iter()
    .filter_map(|prompt| {
        let out = hook_in_project(&project, &payload_from(&project, prompt.clone()));
        (!out.is_empty()).then(|| format!("prompt {prompt:?} injected:\n{out}"))
    })
    .collect();
    assert!(
        injected.is_empty(),
        "a payload with no prompt carries no query and must be silent:\n{}",
        injected.join("\n")
    );
}

/// Stdin that parses as JSON is the payload whatever its shape, and only a
/// string `prompt` is its query: a prompt of another type, a `prompt` given
/// twice whose last value is empty, and JSON that is not an object carry none,
/// so the hook is silent and never reads the stdin text as the query.
#[test]
fn json_stdin_with_no_string_prompt_is_silent() {
    let (_dir, project) = index_payload_field_names("payload-prompt-not-a-string");
    let question = "what calls session_id()";
    let asked = hook_in_project(
        &project,
        &payload_from(&project, Some(serde_json::json!(question))),
    );
    assert!(
        asked.contains("<codegraph_context") && asked.contains("session_id"),
        "a payload with a question is answered, got:\n{asked}"
    );
    // The same payload with an empty `prompt` after the question's.
    let mut asked_then_emptied = payload_from(&project, Some(serde_json::json!(question)));
    assert_eq!(asked_then_emptied.pop(), Some('}'));
    asked_then_emptied.push_str(r#","prompt":""}"#);
    let injected: Vec<String> = [
        payload_from(&project, Some(serde_json::json!(42))),
        payload_from(&project, Some(serde_json::json!({ "text": question }))),
        payload_from(&project, Some(serde_json::json!([question]))),
        asked_then_emptied,
        serde_json::json!(question).to_string(),
        serde_json::json!([question, project.to_str().unwrap()]).to_string(),
    ]
    .into_iter()
    .filter_map(|stdin| {
        let out = hook_in_project(&project, &stdin);
        (!out.is_empty()).then(|| format!("stdin {stdin} injected:\n{out}"))
    })
    .collect();
    assert!(
        injected.is_empty(),
        "JSON on stdin with no string prompt carries no query and must be silent:\n{}",
        injected.join("\n")
    );
}

/// A payload's `cwd` is read only when it is a string. With a `cwd` of another
/// type, a number or a list naming a folder with no index, the hook still
/// answers the `prompt`, from the project its working directory is in, exactly
/// as it answers the same payload with the project's path as its `cwd`.
#[test]
fn a_payload_cwd_that_is_not_a_string_is_not_read() {
    let (dir, project) = index_payload_field_names("payload-cwd-not-a-string");
    let no_index = dir.path().join("no-index");
    fs::create_dir_all(&no_index).unwrap();
    let payload = payload_from(&project, Some(serde_json::json!("what calls session_id()")));
    let asked = hook_in_project(&project, &payload);
    assert!(
        asked.contains("<codegraph_context") && asked.contains("session_id"),
        "a payload with a question is answered, got:\n{asked}"
    );
    let differ: Vec<String> = [
        serde_json::json!(42),
        serde_json::json!([no_index.to_str().unwrap()]),
    ]
    .into_iter()
    .filter_map(|cwd| {
        let mut changed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        changed["cwd"] = cwd.clone();
        let out = hook_in_project(&project, &changed.to_string());
        (out != asked).then(|| format!("cwd {cwd} printed:\n{out}"))
    })
    .collect();
    assert!(
        differ.is_empty(),
        "a cwd that is not a string is not read; the prompt is answered as usual:\n{}",
        differ.join("\n")
    );
}

/// Stdin that is not JSON is no payload: it is taken whole as the query.
#[test]
fn stdin_that_is_not_json_is_still_the_query() {
    let (_dir, project) = index_payload_field_names("raw-stdin");
    let out = hook_in_project(&project, "what calls session_id()");
    assert!(
        out.contains("<codegraph_context") && out.contains("session_id"),
        "raw stdin is the query, got:\n{out}"
    );
}

// === MEDIUM tier ============================================================

#[test]
fn medium_tier_emits_pointer_not_explore() {
    let (_dir, project) = index_medium("medium-pointer");
    // Non-structural bag-of-words prompt (NO gate word). Tier-A co-occurrence
    // hits CheckoutStateMachine (covers `checkout` + `state`).
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "checkout state machine",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        !out.trim().is_empty(),
        "MEDIUM must not be silent, got empty"
    );
    assert!(
        out.contains("<codegraph_context"),
        "MEDIUM must wrap in <codegraph_context>, got:\n{out}"
    );
    assert!(
        out.contains("CheckoutStateMachine"),
        "MEDIUM must name the matched symbol, got:\n{out}"
    );
    assert!(
        out.contains("codegraph_explore ONCE"),
        "MEDIUM must carry the pointer guidance, got:\n{out}"
    );
    // NOT a full explore render, ranked or for one symbol.
    assert!(
        !out.contains("Exploration:")
            && !out.contains("Source Code")
            && !out.contains("— defined at"),
        "MEDIUM must NOT run full explore, got:\n{out}"
    );
}

#[test]
fn medium_tier_cooccurrence_matches() {
    let (_dir, project) = index_medium("medium-cooccur");
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "checkout state machine",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.contains("CheckoutStateMachine"),
        "Tier-A co-occurrence must surface CheckoutStateMachine, got:\n{out}"
    );
}

#[test]
fn medium_tier_rare_single_word() {
    let (_dir, project) = index_medium("medium-rare");
    // Single non-structural word: `checkout` clusters across ≥2 names
    // (CheckoutService / CheckoutController / CheckoutStateMachine) → Tier B.
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "checkout",
    ]);
    assert!(ok, "failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context"),
        "Tier-B must emit context, got:\n{out}"
    );
    assert!(
        out.contains("Checkout"),
        "Tier-B rare word must surface a checkout-segment name, got:\n{out}"
    );
}

// === graceful degradation + hidden ==========================================

#[test]
fn prompt_hook_graceful_in_unindexed_dir() {
    let dir = TestDir::new("unindexed");
    let project = dir.path().join("empty");
    fs::create_dir_all(&project).unwrap();

    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        "how does anything work",
    ]);
    assert!(
        ok,
        "prompt-hook in unindexed dir must exit 0; stdout={out} stderr={err}"
    );
    assert!(
        !err.contains("panicked"),
        "must not panic in an unindexed dir; stderr={err}"
    );
}

#[test]
fn prompt_hook_hidden_from_help() {
    let (out, _err, ok) = cli(&["--help"]);
    assert!(ok, "help failed");
    assert!(
        !out.contains("prompt-hook"),
        "prompt-hook must be hidden from the main help, got:\n{out}"
    );
}

#[test]
fn prompt_hook_kill_switch_silences() {
    let (_dir, project) = index_mini("kill-switch");
    let output = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args([
            "prompt-hook",
            "--path",
            project.to_str().unwrap(),
            "--query",
            "how does Counter work",
        ])
        .env("CODEGRAPH_NO_PROMPT_HOOK", "1")
        .output()
        .expect("run codegraph binary");
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "kill-switch run must exit 0");
    assert!(
        out.trim().is_empty(),
        "kill-switch must silence output, got:\n{out}"
    );
}

#[test]
fn host_task_notification_is_silent_only_when_it_is_the_first_content() {
    let (_dir, project) = index_mini("task-notification");
    let wrapped = format!(
        "{{\"prompt\":\"\\n  <task-notification>what calls Counter()</task-notification>\",\"cwd\":{}}}",
        serde_json::to_string(project.to_str().unwrap()).unwrap()
    );
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &wrapped);
    assert!(ok, "wrapper run failed: stdout={out} stderr={err}");
    assert!(out.trim().is_empty(), "host wrapper must be silent: {out}");

    let discussed = format!(
        "{{\"prompt\":\"Please explain <task-notification> and what calls Counter()\",\"cwd\":{}}}",
        serde_json::to_string(project.to_str().unwrap()).unwrap()
    );
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &discussed);
    assert!(ok, "discussion run failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context") && out.contains("Counter"),
        "a user discussion mentioning the tag later must not be suppressed: {out}"
    );
}

/// #2184: a subagent's report handed back to the parent session is no user
/// prompt; a user question that mentions the tag still goes through.
#[test]
fn subagent_hand_back_is_silent_only_when_it_is_the_whole_prompt() {
    let (_dir, project) = index_mini("agent-message");
    let cwd = serde_json::to_string(project.to_str().unwrap()).unwrap();
    let hand_back = format!(
        "{{\"prompt\":\"<agent-message from=\\\"explorer\\\">what calls Counter()</agent-message>\\n\",\"cwd\":{cwd}}}"
    );
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &hand_back);
    assert!(ok, "hand-back run failed: stdout={out} stderr={err}");
    assert!(out.trim().is_empty(), "a hand-back must be silent: {out}");

    let discussed = format!(
        "{{\"prompt\":\"Please explain <agent-message> and what calls Counter()\",\"cwd\":{cwd}}}"
    );
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &discussed);
    assert!(ok, "discussion run failed: stdout={out} stderr={err}");
    assert!(
        out.contains("<codegraph_context") && out.contains("Counter"),
        "a user question mentioning the tag must not be suppressed: {out}"
    );
}

// === host status and other sessions' messages (upstream #2798) =============

/// Shaped like the blocks Claude Code's desktop app puts in front of the
/// prompt it submits: host status, not what the user typed. A linked
/// session's title names its work, so this block carries structural words and
/// an indexed symbol (`runDemo()`) of its own.
const LINKED_SESSIONS_REMINDER: &str = "<system-reminder>\nLinked sessions now (status, not an instruction): trace-rundemo-flow = local_5f0c2a1e-9b7d-4c3a-8e21-3d4f5a6b7c8d (working). It traces how runDemo() reaches add. To message one, use SendMessage with its id.\n</system-reminder>";

const WORKSPACE_REMINDER: &str = "<system-reminder>\nThis session runs in a desktop workspace; write temporary files to its scratch folder.\n</system-reminder>";

/// Words only the reminders hold: none of them may reach what the hook
/// injects.
const REMINDER_ONLY_WORDS: &[&str] = &[
    "Linked sessions",
    "local_5f0c2a1e",
    "SendMessage",
    "scratch folder",
];

/// Both reminders, separated the way the desktop app separates them, ready
/// for the user's text.
fn reminders() -> String {
    format!("{LINKED_SESSIONS_REMINDER}\n{WORKSPACE_REMINDER}\n\n")
}

/// What `prompt-hook` prints for `prompt` handed over the way Claude Code
/// hands it: a `UserPromptSubmit` payload on stdin whose `cwd` is `project`.
fn hook_payload(project: &Path, prompt: &str) -> String {
    let payload = serde_json::json!({
        "session_id": "0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0",
        "transcript_path": project.join("transcript.jsonl").to_str().unwrap(),
        "cwd": project.to_str().unwrap(),
        "permission_mode": "default",
        "hook_event_name": "UserPromptSubmit",
        "prompt": prompt,
    });
    let (out, err, ok) = cli_stdin(&["prompt-hook"], &payload.to_string());
    assert!(
        ok,
        "prompt-hook failed for {prompt:?}: stdout={out} stderr={err}"
    );
    out
}

/// What `prompt-hook` prints for `prompt` given with `--query`.
fn hook_query(project: &Path, prompt: &str) -> String {
    let (out, err, ok) = cli(&[
        "prompt-hook",
        "--path",
        project.to_str().unwrap(),
        "--query",
        prompt,
    ]);
    assert!(
        ok,
        "prompt-hook --query failed for {prompt:?}: stdout={out} stderr={err}"
    );
    out
}

/// A bare reply behind the reminders is no question: the reminders' own words
/// (a structural title, `runDemo()`) must not drive the hook, through the
/// payload or `--query`.
#[test]
fn a_short_reply_after_desktop_reminders_is_silent() {
    let (_dir, project) = index_mini("reminder-reply");
    let out = hook_payload(&project, "yes");
    assert!(out.is_empty(), "a bare reply is silent, got:\n{out}");
    for prompt in [
        format!("{LINKED_SESSIONS_REMINDER}\nyes"),
        format!("{}yes", reminders()),
    ] {
        let out = hook_payload(&project, &prompt);
        assert!(
            out.is_empty(),
            "a reply behind reminders must be silent, got:\n{out}"
        );
        let out = hook_query(&project, &prompt);
        assert!(
            out.is_empty(),
            "a reply behind reminders given with --query must be silent, got:\n{out}"
        );
    }
}

#[test]
fn a_prompt_of_only_reminders_is_silent() {
    let (_dir, project) = index_mini("reminders-only");
    for prompt in [
        reminders(),
        format!(" \n{LINKED_SESSIONS_REMINDER}\n\n{WORKSPACE_REMINDER}\n"),
        LINKED_SESSIONS_REMINDER.to_string(),
    ] {
        let out = hook_payload(&project, &prompt);
        assert!(
            out.is_empty(),
            "a prompt of reminders alone must be silent, got:\n{out}"
        );
    }
}

/// The gate and explore see only what the user typed: a question behind
/// reminders injects exactly what the question alone does.
#[test]
fn a_question_after_reminders_is_explored_as_if_asked_alone() {
    let (_dir, project) = index_mini("reminder-question");
    let question = "explain how runDemo works";
    let alone = hook_payload(&project, question);
    assert!(
        alone.contains("<codegraph_context")
            && alone.contains(&format!("## Exploration: {question}\n")),
        "the question alone is explored, got:\n{alone}"
    );
    for prompt in [
        format!("{}{question}", reminders()),
        format!("{LINKED_SESSIONS_REMINDER}\n\n{question}"),
    ] {
        let out = hook_payload(&project, &prompt);
        assert!(
            out.contains("<codegraph_context"),
            "a question behind reminders is explored, got:\n{out}"
        );
        for word in REMINDER_ONLY_WORDS {
            assert!(
                !out.contains(word),
                "the reminders' {word:?} must not reach the context, got:\n{out}"
            );
        }
        assert_eq!(
            out, alone,
            "a question behind reminders must inject what the question alone does"
        );
    }
    let out = hook_query(&project, &format!("{}{question}", reminders()));
    assert_eq!(
        out, alone,
        "--query must explore the question without the reminders too"
    );
}

/// The reminder's structural words must not lift prose that only names symbol
/// segments to a full explore: it keeps the MEDIUM tier's short hint.
#[test]
fn prose_after_a_reminder_gets_the_symbol_hint_not_an_explore() {
    let (_dir, project) = index_medium("reminder-prose");
    let alone = hook_payload(&project, "checkout state machine");
    let out = hook_payload(
        &project,
        &format!("{LINKED_SESSIONS_REMINDER}\n\ncheckout state machine"),
    );
    assert!(
        out.contains("CodeGraph found indexed symbols matching this prompt")
            && out.contains("CheckoutStateMachine"),
        "prose behind a reminder must get the symbol hint, got:\n{out}"
    );
    assert!(
        !out.contains("Structural context from CodeGraph"),
        "the reminder must not lift the prose to a full explore, got:\n{out}"
    );
    assert_eq!(out, alone, "the hint must be the one the prose alone gets");
}

/// A message another local session sends arrives as a
/// `<cross-session-message from=…>` prompt: no user prompt, alone or behind
/// reminders. A reminder in front of a task notification or a subagent
/// hand-back must not hide those envelopes either.
#[test]
fn a_message_from_another_session_is_silent_alone_and_behind_reminders() {
    let (_dir, project) = index_mini("cross-session");
    let message = "<cross-session-message from=\"x\">what calls runDemo()</cross-session-message>";
    let out = hook_payload(&project, message);
    assert!(
        out.is_empty(),
        "another session's message must be silent, got:\n{out}"
    );
    let out = hook_query(&project, message);
    assert!(
        out.is_empty(),
        "another session's message given with --query must be silent, got:\n{out}"
    );
    for envelope in [
        message,
        "<cross-session-message from=\"local_9a8b7c6d-1e2f-4a3b-9c8d-7e6f5a4b3c2d\" name=\"trace-rundemo-flow\">\nI traced how runDemo() reaches add(). Ready for review.\n</cross-session-message>",
        "<task-notification>\n<task-id>b7d3k2</task-id>\n<status>completed</status>\n<summary>Background command \"trace runDemo flow\" completed (exit code 0)</summary>\n</task-notification>",
        "<agent-message from=\"agent-7f3e\">\n[Subagent hand-back] runDemo() calls add() on Counter.\n</agent-message>",
    ] {
        for prompt in [
            format!("{LINKED_SESSIONS_REMINDER}\n\n{envelope}"),
            format!("{}{envelope}", reminders()),
        ] {
            let out = hook_payload(&project, &prompt);
            assert!(
                out.is_empty(),
                "{envelope:?} behind reminders must be silent, got:\n{out}"
            );
        }
    }
}

/// Only a prompt that is entirely that envelope is skipped: a question that
/// mentions the tag, or follows the envelope, is still a prompt.
#[test]
fn a_question_that_mentions_the_cross_session_tag_is_answered() {
    let (_dir, project) = index_mini("cross-session-mention");
    for prompt in [
        "Please explain <cross-session-message> and what calls runDemo()",
        "<cross-session-message from=\"x\">a report</cross-session-message>\nNow explain what calls runDemo()",
    ] {
        let out = hook_payload(&project, prompt);
        assert!(
            out.contains("<codegraph_context") && out.contains("runDemo"),
            "a user question mentioning the tag must not be suppressed: {prompt:?} got:\n{out}"
        );
    }
}

// === another process writing the index (upstream #2936) ====================

/// How long a hook run may take before the test kills it.
const HOOK_RUN_LIMIT: Duration = Duration::from_secs(10);

/// The longest the hook may take to step aside while another process writes
/// the index.
const BUSY_INDEX_LIMIT: Duration = Duration::from_secs(2);

/// Run `codegraph` with `args`, waiting at most [`HOOK_RUN_LIMIT`] for it to
/// exit: one still running then is killed and the test fails. Returns stdout,
/// stderr, the exit status and how long it ran.
fn run_bounded(args: &[&str]) -> (String, String, std::process::ExitStatus, Duration) {
    use std::io::Read;
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_codegraph"))
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn codegraph binary");
    let mut stdout = child.stdout.take().expect("child stdout");
    let mut stderr = child.stderr.take().expect("child stderr");
    let stdout_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll codegraph") {
            break status;
        }
        if started.elapsed() > HOOK_RUN_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            let out = stdout_reader.join().unwrap_or_default();
            let err = stderr_reader.join().unwrap_or_default();
            panic!(
                "codegraph {args:?} was still running after {HOOK_RUN_LIMIT:?}: stdout={out} stderr={err}"
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let elapsed = started.elapsed();
    let out = stdout_reader.join().expect("read child stdout");
    let err = stderr_reader.join().expect("read child stderr");
    (out, err, status, elapsed)
}

/// An incremental sync, or a rebuild before it publishes `building`, holds the
/// index's lease exclusively while the index state stays Current. The hook
/// runs on every prompt, so it must step aside at once with nothing injected
/// instead of waiting for the lease as a read command does; once the writer is
/// gone it answers again.
#[test]
fn the_hook_stays_out_at_once_while_another_process_writes_the_index() {
    let (_dir, project) = index_mini("busy-index");
    let project_arg = project.to_str().unwrap();
    let args = [
        "prompt-hook",
        "--path",
        project_arg,
        "--query",
        "what calls Counter()",
    ];
    let paths = IndexPaths::resolve(&project, None).expect("fixture IndexPaths");
    let writer =
        IndexLease::acquire_exclusive_existing(&paths, Instant::now() + HOOK_RUN_LIMIT, || false)
            .expect("hold the index lease the way a sync does");
    assert_eq!(
        Store::extraction_status(&paths),
        ExtractionStatus::Current,
        "the index stays Current while the writer holds the lease"
    );
    let (out, err, status, elapsed) = run_bounded(&args);
    assert!(
        status.success(),
        "the hook exits 0 while another process writes the index: {status:?} stderr={err}"
    );
    assert!(
        out.is_empty(),
        "nothing is injected while another process writes the index, got:\n{out}"
    );
    assert!(
        elapsed < BUSY_INDEX_LIMIT,
        "the hook must step aside at once while another process writes the index, took {elapsed:?}"
    );
    drop(writer);
    let (out, err, status, _) = run_bounded(&args);
    assert!(
        status.success(),
        "the hook exits 0 once the writer is gone: {status:?} stderr={err}"
    );
    assert!(
        out.contains("<codegraph_context") && out.contains("Counter"),
        "once the writer is gone the hook answers again, got:\n{out}"
    );
}
