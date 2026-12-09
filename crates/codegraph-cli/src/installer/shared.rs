//! Helpers shared across `AgentTarget` implementations.
//!
//! Ports `upstream installer/targets/shared.ts`,
//! `instructions-template.ts`, and `toml.ts`.

use std::cell::RefCell;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use codegraph_core::containment::{Containment, OutsideReason, containment};
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstRootNode};
use regex::Regex;
use serde_json::{Map, Value};

use super::types::{FileAction, FileWrite};

/// Markers for the marker-based section write/removal.
/// Ports `instructions-template.ts:29-30`.
pub const CODEGRAPH_SECTION_START: &str = "<!-- CODEGRAPH_START -->";
pub const CODEGRAPH_SECTION_END: &str = "<!-- CODEGRAPH_END -->";

/// The marker-fenced agent-instructions block.
///
/// Kept agent-neutral because the same body is written to Codex/OpenCode
/// `AGENTS.md`, Claude `CLAUDE.md`, Gemini `GEMINI.md`, and Zuno `AGENTS.md`.
pub const CODEGRAPH_INSTRUCTIONS_BLOCK: &str = "<!-- CODEGRAPH_START -->
## CodeGraph

When a repository contains a `.codegraph/` directory, use CodeGraph before grep/find or reading source files when you need to understand or locate code.

Before the first query in a repository, verify that the index is usable:

- **MCP:** `codegraph_status`
- **Shell:** `codegraph status . --json`

Do not infer index readiness from the directory alone. Follow the recovery guidance reported by `status`; do not initialize or rebuild an index unless the user requests it or `status` explicitly requires it.

Shell project-path syntax differs by command family:

- Lifecycle commands accept an optional positional path: `codegraph status . --json`, `codegraph init .`, `codegraph sync .`, `codegraph index .`.
- Research commands take exactly one positional query/target and use `-p/--path` for the project: `codegraph explore \"<question>\" -p .`, `codegraph search \"<symbol>\" -p .`, `codegraph node \"<symbol-name-or-id>\" -p .`.

Do not append the project as a second positional argument to a research command. If the shell rejects an argument, run `codegraph <command> --help` and correct the syntax before falling back to grep/find.

For code research:

- Start with `codegraph_explore` for an area, feature, or call flow.
- Use `codegraph_search` to locate a known symbol.
- Use `codegraph_node` for a symbol's source and caller/callee trail, or for a line-numbered whole file.
- If MCP tools are unavailable, use `codegraph explore`, `codegraph search`, and `codegraph node`.

If there is no `.codegraph/` directory, do not create one unless the user asks.
<!-- CODEGRAPH_END -->";

/// OpenCode's block: the same text with each MCP tool named the way OpenCode
/// lists it, and one sentence more (upstream #3403). OpenCode registers a
/// direct MCP tool as `<server key>_<tool name>`, so under the key the
/// installer writes, `codegraph_explore` is `codegraph_codegraph_explore`
/// there; the plain block sent its agents after tools that do not exist.
///
/// The sentence names the tools both ways because the file can be shared: the
/// project's `AGENTS.md` is read by Codex and Zuno too, and dotfiles often link
/// several agents' files to one. So this block serves every agent reading it,
/// and a target writing the plain block keeps this one where it finds it
/// ([`upsert_instructions_entry`]) rather than trade blocks with OpenCode on
/// every install. The `codegraph` CLI lines are the same for all.
pub static OPENCODE_INSTRUCTIONS_BLOCK: LazyLock<String> = LazyLock::new(|| {
    use codegraph_mcp::opencode::{opencode_tool_name, with_opencode_tool_names};
    let renamed = with_opencode_tool_names(CODEGRAPH_INSTRUCTIONS_BLOCK);
    let body = renamed
        .strip_suffix(CODEGRAPH_SECTION_END)
        .expect("the instructions block ends with its end marker");
    format!(
        "{body}\nOpenCode puts the MCP server's key in front of each tool's name, so it lists every tool above with a second `codegraph_` in front: `{}` where other agents list `codegraph_explore`; if the server is registered under another key, that key replaces the first `codegraph_`.\n{CODEGRAPH_SECTION_END}",
        opencode_tool_name("codegraph_explore")
    )
});

/// The MCP-server config block codegraph injects. Ports `getMcpServerConfig`
/// (shared.ts:24). The Rust port launches the `codegraph` binary directly with
/// `serve --mcp` (the CLI's `Serve { mcp, path }` command, main.rs:158).
pub fn mcp_server_config() -> Value {
    serde_json::json!({
        "type": "stdio",
        "command": "codegraph",
        "args": ["serve", "--mcp"],
    })
}

/// Idempotency sentinel: presence of this substring means the HTTP hint is
/// already injected, so [`inject_kiro_http_comment`] becomes a no-op.
pub const KIRO_HTTP_COMMENT_SENTINEL: &str = "// HTTP alternative";

/// The `//`-commented HTTP alternative injected into Kiro's JSONC `mcp.json`
/// alongside the active stdio entry. localhost is mandatory: Kiro allows http
/// only for localhost (remote servers must be https; a non-local http url is
/// silently rejected), and localhost also sidesteps HTTP_PROXY.
pub fn kiro_http_comment_block() -> &'static str {
    "// HTTP alternative — run `codegraph serve --http` (defaults to 127.0.0.1:8111),\n\
     // then uncomment below and remove the stdio entry above. stdio is primary\n\
     // (works out of the box; live watch when project-local). HTTP needs a\n\
     // separate `codegraph serve --http`, and Kiro allows http ONLY for localhost\n\
     // (remote servers must be https), so the url MUST use localhost:\n\
     // \"codegraph\": { \"url\": \"http://localhost:8111/mcp\" }"
}

/// Idempotency sentinel for [`zed_remote_comment_block`].
pub const ZED_REMOTE_COMMENT_SENTINEL: &str = "// Remote development alternatives";

/// The `//`-commented remote-development alternatives injected into Zed's JSONC
/// `settings.json` alongside the active stdio `context_servers.codegraph` entry.
///
/// Two options: (1) SSH stdio — run codegraph on the remote host over `ssh -T`;
/// (2) HTTP, marked RECOMMENDED for remote (a single `codegraph serve --http`
/// avoids the extra ssh hop + stdio buffering fragility). Zed's HTTP context-
/// server shape is a bare `{ "url": … }` (verified against Zed's MCP docs +
/// source: untagged enum, `url` is the sole discriminator, no `type`/`source`).
pub fn zed_remote_comment_block() -> &'static str {
    "// Remote development alternatives (uncomment ONE; remove the stdio entry above):\n\
     // 1) SSH stdio — run codegraph on the remote host over `ssh -T`:\n\
     //    \"codegraph\": { \"command\": \"ssh\", \"args\": [\"-T\", \"<host>\", \"cd <project> && codegraph serve --mcp --path <project>\"], \"env\": {} }\n\
     // 2) HTTP (RECOMMENDED for remote) — start `codegraph serve --http` (default\n\
     //    127.0.0.1:8111) on the reachable host, or port-forward it, then point Zed\n\
     //    at the url. HTTP avoids the extra ssh hop + stdio buffering that make\n\
     //    ssh-stdio fragile over Zed remote development. Zed's HTTP context-server\n\
     //    shape is a bare `url` (see https://zed.dev/docs/ai/mcp):\n\
     //    \"codegraph\": { \"url\": \"http://localhost:8111/mcp\" }"
}

/// Best-effort idempotent injection of the [`kiro_http_comment_block`] after the
/// active stdio `codegraph` entry inside `mcpServers`. See
/// [`inject_commented_alternative`] for the shared mechanics.
pub fn inject_kiro_http_comment(path: &Path) -> bool {
    inject_commented_alternative(
        path,
        "mcpServers",
        "codegraph",
        KIRO_HTTP_COMMENT_SENTINEL,
        kiro_http_comment_block(),
    )
}

/// Best-effort idempotent injection of the [`zed_remote_comment_block`] after the
/// active stdio `codegraph` entry inside `context_servers`.
pub fn inject_zed_remote_comment(path: &Path) -> bool {
    inject_commented_alternative(
        path,
        "context_servers",
        "codegraph",
        ZED_REMOTE_COMMENT_SENTINEL,
        zed_remote_comment_block(),
    )
}

/// Append a `//`-commented `comment_block` right after the active
/// `<parent_key>.<entry_key>` object inside a JSONC file, matching the entry's
/// indentation. Idempotent (no-op if `sentinel` is already present) and
/// non-corrupting: no-op when the file is unreadable or the parent/entry cannot
/// be located, and the active entry itself is never touched. Correctness over
/// always injecting.
pub fn inject_commented_alternative(
    path: &Path,
    parent_key: &str,
    entry_key: &str,
    sentinel: &str,
    comment_block: &str,
) -> bool {
    let Ok(text) = read_file_to_string(path) else {
        return false;
    };
    if text.contains(sentinel) {
        return false;
    }
    let parent_needle = format!("\"{parent_key}\"");
    let Some(anchor) = text.find(&parent_needle) else {
        return false;
    };
    let Some(brace_rel) = text[anchor..].find('{') else {
        return false;
    };
    let obj_open = anchor + brace_rel;
    let entry_needle = format!("\"{entry_key}\"");
    let Some(cg_rel) = text[obj_open..].find(&entry_needle) else {
        return false;
    };
    let cg_at = obj_open + cg_rel;
    let bytes = text.as_bytes();
    let Some(val_open_rel) = text[cg_at..].find('{') else {
        return false;
    };
    let Some(mut end) = balanced_object_end(bytes, cg_at + val_open_rel) else {
        return false;
    };
    if bytes.get(end) == Some(&b',') {
        end += 1;
    }
    let line_start = text[..cg_at].rfind('\n').map_or(0, |n| n + 1);
    let indent: String = text[line_start..cg_at]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let block = comment_block
        .lines()
        .map(|l| format!("{indent}{l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = String::with_capacity(text.len() + block.len() + indent.len() + 2);
    out.push_str(&text[..end]);
    out.push('\n');
    out.push_str(&block);
    out.push_str(&text[end..]);
    atomic_write_file(path, &out).is_ok()
}

/// Return the index just past the matching `}` for the object that opens at
/// `open` (which must index a `{`), tracking string/escape state so braces
/// inside string literals do not miscount. `None` if unbalanced.
fn balanced_object_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut i = open;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
        } else if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Permissions list for Claude `settings.json`. Ports `getCodeGraphPermissions`
/// (shared.ts:37) — order preserved.
pub fn codegraph_permissions() -> Vec<&'static str> {
    vec![
        "mcp__codegraph__codegraph_explore",
        "mcp__codegraph__codegraph_search",
        "mcp__codegraph__codegraph_node",
        "mcp__codegraph__codegraph_callers",
        "mcp__codegraph__codegraph_callees",
        "mcp__codegraph__codegraph_impact",
        "mcp__codegraph__codegraph_files",
        "mcp__codegraph__codegraph_status",
    ]
}

/// Data-safety invariant: a missing file is safe to treat as empty (fresh
/// install), but an existing-yet-unparseable file must NEVER become `{}` — that
/// empty map, written back, destroys the user's real config. Write paths abort
/// on `Unparseable` and `Unreadable`.
pub enum ConfigRead {
    /// Nothing is at the path.
    Missing,
    Parsed(Map<String, Value>),
    Unparseable,
    /// A file is there but can't be read as UTF-8 text
    /// ([`TextRead::Unreadable`]). Holds the note that names the file and the
    /// reason. The installer never writes, removes or backs up such a file.
    Unreadable(String),
}

/// Strip `//` line comments and `/* */` block comments from JSONC, preserving
/// anything inside string literals (so `"a//b"` and `"a/*b*/c"` survive). Also
/// drops a single trailing comma before `}`/`]`. Pure string transform — no I/O.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b as char);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(b as char);
        i += 1;
    }
    drop_trailing_commas(&out)
}

/// Remove `,` that is immediately followed (ignoring whitespace) by `}` or `]`.
/// Runs on comment-stripped text, so it never sees commas inside comments;
/// commas inside strings are guarded by tracking string state.
fn drop_trailing_commas(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            out.push(b as char);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if b == b',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                i += 1;
                continue;
            }
        }
        out.push(b as char);
        i += 1;
    }
    out
}

/// Parse JSON, then JSONC (comments / trailing commas) as a fallback. Returns the
/// top-level object map, or `None` if neither parse yields a JSON object.
pub fn parse_json_object(text: &str) -> Option<Map<String, Value>> {
    if text.trim().is_empty() {
        return Some(Map::new());
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) {
        return Some(map);
    }
    match serde_json::from_str::<Value>(&strip_jsonc(text)) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Read an agent config file on a WRITE path, distinguishing missing / parsed /
/// unparseable / unreadable.
///
/// Tolerates JSONC (comments + trailing commas). A present-but-unparseable file
/// is backed up to `<path>.backup` and reported as [`ConfigRead::Unparseable`]
/// WITHOUT being modified, so the caller can skip writing instead of clobbering
/// the user's config. Only a path with nothing at it is
/// [`ConfigRead::Missing`]: a file that can't be read as UTF-8 text is
/// [`ConfigRead::Unreadable`], and is not backed up.
pub fn read_config_file(path: &Path) -> ConfigRead {
    let read = read_config(path);
    if matches!(read, ConfigRead::Unparseable) {
        backup_copy(path);
    }
    read
}

/// Read a JSON/JSONC file into a map, `{}` when missing or unparseable.
///
/// Read-only and silent: every target's `detect()` reads its agent's config
/// on every run, including agents codegraph was never installed into, and
/// `install --refresh` skips the unconfigured ones on that answer, so a
/// `.backup` left by a read would touch a config codegraph has no business
/// touching (upstream #1870). Callers on the WRITE path must NOT use this (it
/// cannot signal the unparseable case); use [`read_config_file`] and abort on
/// [`ConfigRead::Unparseable`] there.
pub fn read_json_file(path: &Path) -> Map<String, Value> {
    match read_config(path) {
        ConfigRead::Parsed(map) => map,
        ConfigRead::Missing | ConfigRead::Unparseable | ConfigRead::Unreadable(_) => Map::new(),
    }
}

fn read_config(path: &Path) -> ConfigRead {
    let text = match read_text_file(path) {
        TextRead::Text(text) => text,
        TextRead::Missing => return ConfigRead::Missing,
        TextRead::Unreadable(note) => return ConfigRead::Unreadable(note),
    };
    match parse_json_object(&text) {
        Some(map) => ConfigRead::Parsed(map),
        None => ConfigRead::Unparseable,
    }
}

/// Remove `mcpServers.codegraph` from the JSON config at `path` and write the
/// rest back, for an uninstall. `NotFound` when the file is missing, doesn't
/// parse or holds no such entry; `Skipped`, with the note, when it can't be
/// read as UTF-8 text, and the file is left as it is.
pub fn remove_codegraph_from_config_file(path: &Path) -> (FileAction, Option<String>) {
    let mut config = match read_config(path) {
        ConfigRead::Parsed(config) => config,
        ConfigRead::Unreadable(note) => return (FileAction::Skipped, Some(note)),
        ConfigRead::Missing | ConfigRead::Unparseable => return (FileAction::NotFound, None),
    };
    if !remove_codegraph_from_mcp_servers(&mut config) {
        return (FileAction::NotFound, None);
    }
    reported(
        path,
        write_json_file(path, &config).map(|()| FileAction::Removed),
    )
}

/// Copy a config about to be replaced to `<path>.backup` when it does not
/// parse: a read handed the caller `{}` for it, so the write is a replacement,
/// not an edit. No-op when the file is absent or parses.
fn backup_unparseable_config(path: &Path) {
    let Ok(bytes) = read_file(path) else {
        return;
    };
    if std::str::from_utf8(&bytes)
        .ok()
        .and_then(parse_json_object)
        .is_none()
    {
        backup_copy(path);
    }
}

/// A text file the installer edits in place, as read from disk: an
/// instructions file (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`), Codex's
/// `config.toml` or Hermes's `config.yaml`.
pub enum TextRead {
    /// Nothing is at the path, so the installer may create the file.
    Missing,
    Text(String),
    /// A file is there but can't be read as UTF-8 text: another encoding, or
    /// no permission to read it, or a local install would not read it
    /// ([`check_readable`]). Holds the note that names the file and the
    /// reason. The installer never writes or removes such a file.
    Unreadable(String),
}

/// Read a text file the installer edits in place. Only a path with nothing at
/// it is [`TextRead::Missing`]: a file that fails to read is never taken for a
/// missing one and written over, and a file in another encoding is not decoded
/// lossily and written back, as upstream's `readFileSync(…, 'utf-8')` does.
pub fn read_text_file(path: &Path) -> TextRead {
    match read_file(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => TextRead::Text(text),
            Err(_) => TextRead::Unreadable(format!(
                "{} is not UTF-8 text, so CodeGraph left it unchanged. Save it as UTF-8, then run this again.",
                path.display()
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => TextRead::Missing,
        Err(error) if is_fenced(&error) => TextRead::Unreadable(error.to_string()),
        Err(error) => TextRead::Unreadable(format!(
            "{} can't be read ({error}), so CodeGraph left it unchanged. Fix that, then run this again.",
            path.display()
        )),
    }
}

/// The note for a file the installer leaves as it is because it can't be
/// read as UTF-8 text ([`TextRead::Unreadable`]); `None` when nothing is at
/// the path or the file reads.
pub fn unreadable_note(path: &Path) -> Option<String> {
    match read_text_file(path) {
        TextRead::Unreadable(note) => Some(note),
        TextRead::Missing | TextRead::Text(_) => None,
    }
}

/// `fs::read`, except that during a local install a file is read only where
/// [`check_readable`] allows: its content is never read otherwise, and the
/// error is the refusal, with its note.
pub fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    check_readable(path)?;
    fs::read(path)
}

/// `fs::read_to_string` with the local install's limits of [`read_file`].
pub fn read_file_to_string(path: &Path) -> io::Result<String> {
    String::from_utf8(read_file(path)?).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

/// Write a file atomically: write a temporary file beside it, then rename it
/// onto the file. Ports `atomicWriteFileSync` (shared.ts:80).
///
/// A link is written through, never replaced (upstream #2768): renaming onto
/// the link's own path swapped the link for a regular copy, so a
/// `~/.codex/AGENTS.md` linked from a dotfiles repository stopped reaching the
/// shared file. The write lands on the file at the end of the link instead,
/// and the link, relative or absolute, is left as it was. A link to a file
/// that does not exist yet gets that file created, but only in a folder that
/// exists: no folder is ever created where a link points, and a file in a
/// folder that is a link into a folder not made yet is not written
/// ([`refuse_a_link_on_the_way`]). When the file a link leads to can't be
/// written, the error names the link and its target, and nothing changes;
/// when that file is a folder, nothing is made at all ([`refuse_a_folder`]).
/// During a local install nothing is written whose real location is outside
/// the project ([`ProjectWrites`]).
pub fn atomic_write_file(path: &Path, content: &str) -> io::Result<()> {
    match write_target(path)? {
        WriteTarget::Path => {
            refuse_a_folder(path, None)?;
            write_then_rename(path, content, true)
        }
        WriteTarget::Link(target) => {
            refuse_a_folder(path, Some(&target))?;
            write_then_rename(&target, content, false)
                .map_err(|error| link_write_error(path, Some(&target), error))
        }
    }
}

/// Refuse a write to `path` whose file is a folder before anything is made:
/// a rename onto a folder fails, and the temporary file made first would sit
/// beside the folder, outside it, as beside a project a skill file links to.
/// `target` is the file at the end of `path` when `path` is a link.
fn refuse_a_folder(path: &Path, target: Option<&Path>) -> io::Result<()> {
    if !fs::metadata(target.unwrap_or(path)).is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    let message = match target {
        Some(target) => format!(
            "{} is a link to {}, which is a folder, so CodeGraph left both unchanged. CodeGraph writes through a link and never replaces it with a copy: make the link lead to a file, then run this again.",
            path.display(),
            shown(target)
        ),
        None => format!(
            "{} is a folder, so CodeGraph left it unchanged. Move the folder out of the way, then run this again.",
            path.display()
        ),
    };
    Err(io::Error::new(io::ErrorKind::IsADirectory, Noted(message)))
}

/// Where a write to a path lands.
enum WriteTarget {
    /// On the path itself, which is not a link.
    Path,
    /// On this file, at the end of the link the path is.
    Link(PathBuf),
}

/// Where a write to `path` lands, once the project fence allows it. A link
/// that can't be written through because the folder it leads into is not
/// there is judged by the fence first, where it would lead: one out of the
/// project or into git metadata is left alone like any other there. So is a
/// path in a folder that is such a link ([`refuse_a_link_on_the_way`]).
fn write_target(path: &Path) -> io::Result<WriteTarget> {
    if !is_link(path) {
        check_within_project(path, None)?;
        refuse_a_link_on_the_way(path)?;
        return Ok(WriteTarget::Path);
    }
    let target = match link_target(path) {
        Ok(target) => target,
        Err((error, target)) => {
            if let Some(target) = &target {
                check_within_project(path, Some(target))?;
            }
            return Err(link_write_error(path, target.as_deref(), error));
        }
    };
    check_within_project(path, Some(&target))?;
    Ok(WriteTarget::Link(target))
}

/// Refuse a write or a folder at `path` in a folder that is a link leading
/// nowhere yet, before anything is made: no folder is made where a link
/// points, and making the folder would fail on the link anyway, with an error
/// that names neither. The note is the one of a link into a folder that does
/// not exist: it names the link and where the file would be
/// ([`resolved_as_far_as_it_goes`]), or says that the link can't be
/// followed. `path` itself counts when it is a link, as a folder
/// [`create_dirs`] makes may be.
fn refuse_a_link_on_the_way(path: &Path) -> io::Result<()> {
    let Some(link) = link_on_the_way(path) else {
        return Ok(());
    };
    // A link the system gives up on has no end to name, even where following
    // it link by link would reach one: macOS gives up at 32 links, before the
    // 40 followed here ([`SYSTEM_FOLLOWS_MAX_LINK_HOPS`]).
    if fs::metadata(link).is_err_and(|error| is_too_many_links(&error)) {
        return Err(link_write_error(link, None, too_many_links()));
    }
    Err(match resolved_as_far_as_it_goes(path, 0) {
        Ok(target) => link_write_error(
            link,
            Some(&target),
            io::Error::from(io::ErrorKind::NotFound),
        ),
        Err(error) => link_write_error(link, None, error),
    })
}

/// The first part of `path`, from its end, that is a link leading nowhere
/// yet: into a folder not made yet, or one the system gives up on, a loop.
/// `None` once a part resolves, as everything before it does too.
fn link_on_the_way(path: &Path) -> Option<&Path> {
    for part in path.ancestors() {
        if part.as_os_str().is_empty() {
            break;
        }
        match fs::metadata(part) {
            Ok(_) => return None,
            Err(error) if is_link(part) => {
                let nowhere = error.kind() == io::ErrorKind::NotFound || is_too_many_links(&error);
                return nowhere.then_some(part);
            }
            Err(_) => {}
        }
    }
    None
}

/// Write `content` to `path` through a temporary file in the same folder,
/// so the rename never crosses volumes, creating the folder first when
/// `create_folder` is set. The file keeps its permissions
/// ([`keep_permissions`]).
fn write_then_rename(path: &Path, content: &str, create_folder: bool) -> io::Result<()> {
    if create_folder
        && let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
    {
        fs::create_dir_all(dir)?;
    }
    let (tmp, mut file) = create_temp_beside(path)?;
    let written = keep_permissions(path, &file).and_then(|()| file.write_all(content.as_bytes()));
    drop(file);
    match written.and_then(|()| fs::rename(&tmp, path)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

/// On Unix, give `file`, the temporary file a write renames onto `path`, the
/// permission bits `path` has, before anything is written to it. A new file
/// gets the default permissions, so the rename left a `0600` config readable
/// by others (`0644` under a `022` umask). A file not made yet gets the
/// defaults, as before.
#[cfg(unix)]
fn keep_permissions(path: &Path, file: &fs::File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match fs::metadata(path) {
        Ok(meta) => file.set_permissions(fs::Permissions::from_mode(
            meta.permissions().mode() & 0o7777,
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Elsewhere the system decides the permissions of the file a write replaces.
#[cfg(not(unix))]
fn keep_permissions(_path: &Path, _file: &fs::File) -> io::Result<()> {
    Ok(())
}

/// Create the temporary file a write renames onto `path`:
/// `<name>.tmp.<pid>` beside it, or with a counter after the pid when that
/// name is taken. It is always a new file, so whatever is already at the
/// name, a link included, is never written through.
fn create_temp_beside(path: &Path) -> io::Result<(PathBuf, fs::File)> {
    let pid = std::process::id();
    let mut taken = None;
    for attempt in 0..8 {
        let extension = if attempt == 0 {
            format!("tmp.{pid}")
        } else {
            format!("tmp.{pid}.{attempt}")
        };
        let tmp = path.with_extension(extension);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => return Ok((tmp, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(taken.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
}

/// How many links a write follows before it gives up, as Linux does.
const MAX_LINK_HOPS: usize = 40;

/// Whether the system follows as many links as [`MAX_LINK_HOPS`] when it
/// opens a file, so that its own verdict on a chain is the one taken
/// ([`system_gives_up_on`]): the Linux kernel follows 40, macOS 32.
const SYSTEM_FOLLOWS_MAX_LINK_HOPS: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// True when `path` itself is a symbolic link (on Windows, also a junction).
fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// The file the link `link` ends at, through any chain of links. It may not
/// exist yet: each hop of a dangling chain is resolved from the real folder
/// that holds the link, as the operating system resolves it, not by joining
/// names, and the end of the chain must be in a folder that exists. A chain
/// the system itself gives up on is one of too many links
/// ([`system_gives_up_on`]). On failure, the error and the file the chain was
/// found to lead to, if any: for a chain that ends in a folder not made yet,
/// where that file would be, through the links on the way to it
/// ([`resolved_as_far_as_it_goes`]).
fn link_target(link: &Path) -> Result<PathBuf, (io::Error, Option<PathBuf>)> {
    if let Ok(real) = fs::canonicalize(link) {
        return Ok(real);
    }
    if system_gives_up_on(link) {
        return Err((too_many_links(), None));
    }
    let mut current = link.to_path_buf();
    let mut hops = 0;
    for _ in 0..MAX_LINK_HOPS {
        if !is_link(&current) {
            break;
        }
        current = followed(&current).map_err(|error| (error, None))?;
        hops += 1;
    }
    // The last hop may end the chain: one of exactly as many links as the
    // limit is followed to its end, as the system follows it.
    if is_link(&current) {
        return Err((too_many_links(), None));
    }
    let Some(name) = current.file_name() else {
        return Err((io::Error::from(io::ErrorKind::InvalidInput), Some(current)));
    };
    match real_folder_of(&current) {
        Ok(folder) => Ok(folder.join(name)),
        Err(error) => match resolved_as_far_as_it_goes(&current, hops) {
            Ok(target) => Err((error, Some(target))),
            Err(error) => Err((error, None)),
        },
    }
}

/// Where the link `link` leads: its text, resolved from the real folder that
/// holds it, as the operating system resolves it.
fn followed(link: &Path) -> io::Result<PathBuf> {
    let text = fs::read_link(link)?;
    let folder = real_folder_of(link)?;
    Ok(win32_form(folder).join(text))
}

/// The error for a chain of more links than [`MAX_LINK_HOPS`], a loop
/// included.
fn too_many_links() -> io::Error {
    io::Error::other("too many levels of links")
}

/// Whether `error` is the system's own "too many levels of symbolic links"
/// (`ELOOP`), for a loop or for more links than it follows. Std has no
/// stable `ErrorKind` for it, so its code is compared.
#[cfg(unix)]
fn is_too_many_links(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ELOOP)
}

/// Elsewhere it is not told apart from other errors.
#[cfg(not(unix))]
fn is_too_many_links(_error: &io::Error) -> bool {
    false
}

/// Whether the system gives up on the links to `path` when it looks the path
/// up, where it follows as many as [`MAX_LINK_HOPS`]. It counts every link it
/// follows, the ones in each link's own path too, which a chain followed link
/// by link does not see. The lookup itself is asked, not `canonicalize`: the
/// `realpath` of musl, the C library of the Linux release builds, gives up at
/// the 40th link, which the kernel still follows.
fn system_gives_up_on(path: &Path) -> bool {
    SYSTEM_FOLLOWS_MAX_LINK_HOPS && fs::metadata(path).is_err_and(|error| is_too_many_links(&error))
}

/// The real path of the folder that holds `path`.
fn real_folder_of(path: &Path) -> io::Result<PathBuf> {
    match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => fs::canonicalize(folder),
        _ => fs::canonicalize("."),
    }
}

/// `path`, which does not resolve, as far as it does: where the file would be
/// once its folders were made. From the real path of its longest leading part
/// that resolves, a link there that leads nowhere yet, such as a folder link
/// to a folder not made yet, is followed as [`link_target`] follows a chain,
/// from the real folder that holds it, and from the first part that is not
/// there at all the rest is joined on by name, with its `.` and `..` folded
/// away. `hops` links were followed to reach `path`, and with the ones on the
/// way no more than [`MAX_LINK_HOPS`] are, as the system counts every link it
/// follows to open a file, and a path the system itself gives up on is one of
/// too many ([`system_gives_up_on`]): a loop, or a longer chain, is an error.
fn resolved_as_far_as_it_goes(path: &Path, hops: usize) -> io::Result<PathBuf> {
    if system_gives_up_on(path) {
        return Err(too_many_links());
    }
    let mut current = path.to_path_buf();
    for _ in hops..MAX_LINK_HOPS {
        match on_the_way(&current) {
            OnTheWay::Link(link, rest) => current = followed(&link)?.join(rest),
            OnTheWay::End(file) => return Ok(file),
        }
    }
    // As for a chain, the last hop may be the last link on the way.
    match on_the_way(&current) {
        OnTheWay::Link(..) => Err(too_many_links()),
        OnTheWay::End(file) => Ok(file),
    }
}

/// What a path that does not resolve meets first past the longest leading
/// part of it that does.
enum OnTheWay {
    /// A link that leads nowhere yet, and the rest of the path after it.
    Link(PathBuf, PathBuf),
    /// Anything else, or nothing: the real path of that leading part with
    /// the rest joined on by name and its `.` and `..` folded away.
    End(PathBuf),
}

fn on_the_way(path: &Path) -> OnTheWay {
    let (real, rest) = real_prefix(path);
    let mut after = rest.components();
    if let Some(std::path::Component::Normal(name)) = after.next() {
        let next = real.join(name);
        if is_link(&next) {
            return OnTheWay::Link(next, after.as_path().to_path_buf());
        }
    }
    OnTheWay::End(lexically_normal(&real.join(rest)))
}

/// The real path of the longest leading part of `path` that resolves, and
/// the rest of `path` after that part; `path` itself, with no rest, when no
/// part resolves.
fn real_prefix(path: &Path) -> (PathBuf, PathBuf) {
    for part in path.ancestors() {
        if part.as_os_str().is_empty() {
            break;
        }
        if let (Ok(real), Ok(rest)) = (fs::canonicalize(part), path.strip_prefix(part)) {
            return (real, rest.to_path_buf());
        }
    }
    (path.to_path_buf(), PathBuf::new())
}

/// `path` with `.` and `..` folded away by name, for a path whose folder
/// does not exist and so has no real path.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir if normal.file_name().is_some() => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// `path` as Windows parses it, so that a `..` in a link's text joined onto
/// it is folded away by name, as Windows does when it follows the link:
/// without the `\\?\` prefix `canonicalize` puts in front of a drive or UNC
/// path, under which nothing is folded. Unchanged elsewhere.
#[cfg(windows)]
fn win32_form(path: PathBuf) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use std::path::{Component, Prefix};

    // How many UTF-16 units of the prefix go, and what replaces them:
    // `\\?\C:\rest` is `C:\rest`, `\\?\UNC\server\share\rest` is
    // `\\server\share\rest`.
    let verbatim = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(_) => Some((4, None)),
            Prefix::VerbatimUNC(..) => Some((7, Some(u16::from(b'\\')))),
            _ => None,
        },
        _ => None,
    };
    let Some((skip, lead)) = verbatim else {
        return path;
    };
    let mut wide: Vec<u16> = lead.into_iter().collect();
    wide.extend(path.as_os_str().encode_wide().skip(skip));
    PathBuf::from(OsString::from_wide(&wide))
}

#[cfg(not(windows))]
fn win32_form(path: PathBuf) -> PathBuf {
    path
}

/// `path` as a person writes it: on Windows without the `\\?\` prefix
/// `canonicalize` puts in front.
fn shown(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\")
            && rest.as_bytes().get(1) == Some(&b':')
        {
            return rest.to_string();
        }
    }
    text.into_owned()
}

/// An error whose text is the whole note for the file: a write through a link
/// or a deletion that went wrong.
#[derive(Debug)]
struct Noted(String);

impl std::fmt::Display for Noted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Noted {}

/// Whether `error` carries its whole note ([`Noted`]).
fn is_noted(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Noted>())
}

/// The error for a write through the link `link` that failed with `cause`:
/// it names the link and, when it is known, the file it leads to.
fn link_write_error(link: &Path, target: Option<&Path>, cause: io::Error) -> io::Error {
    let why = match cause.kind() {
        io::ErrorKind::NotFound => "its folder does not exist".to_string(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
            "it is read-only".to_string()
        }
        io::ErrorKind::ResourceBusy => "it is in use".to_string(),
        io::ErrorKind::IsADirectory => "it is a folder".to_string(),
        _ => cause.to_string(),
    };
    let message = match target {
        Some(target) => format!(
            "{} is a link to {}, which can't be written ({why}). CodeGraph writes through a link and never replaces it with a copy: fix the link or make its file writable, then run this again.",
            link.display(),
            shown(target)
        ),
        None => format!(
            "{} is a link that can't be followed ({why}). CodeGraph writes through a link and never replaces it with a copy: fix the link, then run this again.",
            link.display()
        ),
    };
    io::Error::new(cause.kind(), Noted(message))
}

/// Delete a file whose content CodeGraph's change left with nothing of the
/// user's in it. A link is kept instead and `emptied` is written through it
/// (upstream #2768): the link is the user's, often into a shared dotfiles
/// folder, and deleting it would leave CodeGraph's entry in the shared file.
pub fn remove_file_unless_linked(path: &Path, emptied: &str) -> io::Result<()> {
    if is_link(path) {
        return atomic_write_file(path, emptied);
    }
    delete_file(path)
}

/// Delete `path`, `Ok` when nothing is there. A link is deleted itself,
/// never what it leads to. During a local install a file is deleted only
/// where it would be read ([`check_readable`]): a link that leads out of the
/// project or into git metadata, whether or not what it leads to is there,
/// and a file that is or leads to a FIFO, a socket or a device, is left in
/// place with the note a read gives for it ([`ProjectWrites`]).
pub fn delete_file(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    // Where a link leads decides, as for a read, and for one that leads
    // nowhere yet, where it would lead.
    check_within_project(path, None)?;
    check_readable(path)?;
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(io::Error::new(
            error.kind(),
            Noted(format!(
                "{} can't be deleted ({error}), so CodeGraph left it in place. Fix that, then run this again.",
                path.display()
            )),
        )),
        _ => Ok(()),
    }
}

/// Delete the folder `dir` if it is empty. During a local install a folder
/// whose real location is outside the project is not deleted
/// ([`ProjectWrites`]).
pub fn delete_empty_dir(dir: &Path) -> io::Result<()> {
    check_within_project(dir, None)?;
    fs::remove_dir(dir)
}

/// `fs::create_dir_all`, except that during a local install no folder is
/// made whose real location is outside the project ([`ProjectWrites`]), and
/// none where a link on the way leads nowhere yet
/// ([`refuse_a_link_on_the_way`]).
pub fn create_dirs(dir: &Path) -> io::Result<()> {
    check_within_project(dir, None)?;
    refuse_a_link_on_the_way(dir)?;
    fs::create_dir_all(dir)
}

/// Copy `path` to `path.backup`, best effort. During a local install no copy
/// is made of a file the install would not read ([`check_readable`]), nor put
/// outside the project or in git metadata.
fn backup_copy(path: &Path) {
    let backup = path.with_extension("backup");
    if check_readable(path).is_ok() && write_target(&backup).is_ok() {
        let _ = fs::copy(path, backup);
    }
}

// === The project fence of a local install ===

thread_local! {
    /// The project the local install running on this thread writes into.
    static PROJECT_FENCE: RefCell<Option<ProjectFence>> = const { RefCell::new(None) };
}

#[derive(Clone)]
struct ProjectFence {
    root: PathBuf,
    /// `root`'s real path; `None` when it does not resolve, and then nothing
    /// is written.
    canonical_root: Option<PathBuf>,
}

/// While this lives, the installer on this thread writes, creates, backs up
/// and deletes files only where they really are inside `root`, through the
/// links on disk, and never in git metadata there: a project's agent files
/// stay in the project and out of its repositories' `.git`. A file that is a
/// link, or sits under a folder that is one, whose real location is outside
/// or in git metadata is left alone with a note that names it and where it
/// leads. The commands set it for a local install, uninstall and refresh; a
/// global one writes through links as they lead.
#[must_use = "the fence is lifted when this is dropped"]
pub struct ProjectWrites {
    previous: Option<ProjectFence>,
}

impl ProjectWrites {
    pub fn fence(root: &Path) -> Self {
        let fence = ProjectFence {
            root: root.to_path_buf(),
            canonical_root: fs::canonicalize(root).ok(),
        };
        let previous = PROJECT_FENCE.with(|cell| cell.replace(Some(fence)));
        Self { previous }
    }
}

impl Drop for ProjectWrites {
    fn drop(&mut self) {
        let previous = self.previous.take();
        PROJECT_FENCE.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// A change or a read a local install leaves undone: the file would be
/// outside the project or in git metadata in it, or it is not a regular file
/// to read. Carried in the `io::Error` the write or read returns so that the
/// file is reported `Skipped`, not failed.
#[derive(Debug)]
struct Fenced(String);

impl std::fmt::Display for Fenced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Fenced {}

fn outside_project(path: &Path, root: &Path, target: &Path) -> io::Error {
    let message = if target == path {
        format!(
            "{} is outside the project {}, so CodeGraph left it unchanged: a project's agent files are written only inside the project.",
            path.display(),
            root.display()
        )
    } else {
        format!(
            "{} leads through a link to {}, outside the project {}, so CodeGraph left both unchanged: a project's agent files are written only inside the project. Make the link lead into the project and run this again, or install with --global instead.",
            path.display(),
            shown(target),
            root.display()
        )
    };
    io::Error::new(io::ErrorKind::PermissionDenied, Fenced(message))
}

fn in_git_metadata(path: &Path, root: &Path, target: &Path) -> io::Error {
    let message = if target == path {
        format!(
            "{} is git metadata in the project {}, so CodeGraph left it unchanged: a project's agent files are never written into a .git folder or file.",
            path.display(),
            root.display()
        )
    } else {
        format!(
            "{} leads through a link to {}, which is git metadata in the project {}, so CodeGraph left both unchanged: a project's agent files are never written into a .git folder or file. Make the link lead to another file in the project, then run this again.",
            path.display(),
            shown(target),
            root.display()
        )
    };
    io::Error::new(io::ErrorKind::PermissionDenied, Fenced(message))
}

/// The refusal to read `path`, which is not a regular file; `target` is what
/// it leads to when `path` is a link.
fn not_a_regular_file(path: &Path, target: Option<&Path>) -> io::Error {
    let message = match target {
        Some(target) => format!(
            "{} leads through a link to {}, which is not a regular file, so CodeGraph left both unchanged: a project's agent files are read and written only as regular files. Make the link lead to a regular file, then run this again.",
            path.display(),
            shown(target)
        ),
        None => format!(
            "{} is not a regular file, so CodeGraph left it unchanged: a project's agent files are read and written only as regular files.",
            path.display()
        ),
    };
    io::Error::new(io::ErrorKind::PermissionDenied, Fenced(message))
}

/// Refuse, during a local install, to read `path` unless the file it really
/// is, through the links on disk, is inside the project, outside git metadata
/// ([`check_within_project`]) and a regular file: a FIFO or a device can
/// block a read or never end it. Only the links and the file's type are
/// looked at, never its content. A folder is left to the read, which fails
/// at once; so is a path where nothing resolves. `Ok` outside a local
/// install: a global file is read wherever its links lead.
pub(super) fn check_readable(path: &Path) -> io::Result<()> {
    if PROJECT_FENCE.with(|cell| cell.borrow().is_none()) {
        return Ok(());
    }
    let Ok(meta) = fs::metadata(path) else {
        return Ok(());
    };
    check_within_project(path, None)?;
    if meta.is_file() || meta.is_dir() {
        return Ok(());
    }
    let target = is_link(path).then(|| fs::canonicalize(path).unwrap_or_else(|_| path.into()));
    Err(not_a_regular_file(path, target.as_deref()))
}

/// Whether `relative`, a path below a project root, is in git metadata: one
/// of its parts is named `.git`, in any case, as git takes the name when it
/// refuses to check one out. That covers the `.git` folder, the `.git` file
/// of a linked worktree or a submodule, and what is under either, a nested
/// repository's included.
fn is_git_metadata(relative: &Path) -> bool {
    relative.components().any(|part| {
        matches!(part, std::path::Component::Normal(name)
            if name.as_encoded_bytes().eq_ignore_ascii_case(b".git"))
    })
}

/// Refuse a change at `path` that would land outside the project of the
/// local install running on this thread, or in git metadata in it
/// ([`is_git_metadata`]); `Ok` outside a local install. `link_target` is the
/// file at the end of `path` when `path` is a link.
///
/// The change lands where `path` really is when it resolves. Otherwise it
/// lands under the nearest part of the path that resolves, where missing
/// folders would be made, or where a link on the way that leads nowhere yet
/// would lead, also into folders not made yet
/// ([`resolved_as_far_as_it_goes`]). [`containment`] decides each part,
/// lexically and through the links on disk; git metadata is looked for in
/// the path as written and in the real path it leads to.
fn check_within_project(path: &Path, link_target: Option<&Path>) -> io::Result<()> {
    let Some(fence) = PROJECT_FENCE.with(|cell| cell.borrow().clone()) else {
        return Ok(());
    };
    let refuse = |target: &Path| Err(outside_project(path, &fence.root, target));
    let Some(canonical_root) = fence.canonical_root.as_deref() else {
        return refuse(path);
    };
    let Some(relative) = path.strip_prefix(&fence.root).ok() else {
        return refuse(path);
    };
    if is_git_metadata(relative) {
        return Err(in_git_metadata(path, &fence.root, path));
    }
    // `real` with the rest of `path` below `part` after it.
    let with_rest = |part: &Path, mut real: PathBuf| {
        if let Ok(below) = relative.strip_prefix(part)
            && !below.as_os_str().is_empty()
        {
            real.push(below);
        }
        real
    };
    // Where the change really lands, inside the root: refused in git metadata.
    let inside = |real: PathBuf| match real.strip_prefix(canonical_root) {
        Ok(below) if is_git_metadata(below) => Err(in_git_metadata(path, &fence.root, &real)),
        Ok(_) => Ok(()),
        Err(_) => refuse(&real),
    };
    let mut current = Some(relative);
    while let Some(part) = current {
        if part.as_os_str().is_empty() {
            return Ok(());
        }
        let Some(stored) = part.to_str() else {
            return refuse(path);
        };
        let at = fence.root.join(part);
        match containment(&fence.root, canonical_root, stored) {
            Containment::Inside => {
                let real = fs::canonicalize(&at).unwrap_or_else(|_| canonical_root.join(part));
                return inside(with_rest(part, real));
            }
            Containment::Outside(OutsideReason::Lexical) => return refuse(path),
            Containment::Outside(OutsideReason::Link) => {
                let real = fs::canonicalize(&at).unwrap_or(at);
                return refuse(&with_rest(part, real));
            }
            Containment::Unresolved => {
                // A link that leads nowhere yet: where it would lead decides,
                // into a folder not made yet too, though no write reaches
                // that. A loop leads nowhere, and its write fails.
                if is_link(&at) {
                    let target = match link_target {
                        Some(target) if part == relative => Some(target.to_path_buf()),
                        _ => match self::link_target(&at) {
                            Ok(target) => Some(target),
                            Err((_, target)) => target,
                        },
                    };
                    return match target {
                        Some(target) if !target.starts_with(canonical_root) => {
                            refuse(&with_rest(part, target))
                        }
                        Some(target) => inside(with_rest(part, target)),
                        None => Ok(()),
                    };
                }
            }
        }
        current = part.parent();
    }
    Ok(())
}

/// Whether `error` is a change [`check_within_project`] or a read
/// [`check_readable`] refused, which is reported `Skipped` with its note.
pub(super) fn is_fenced(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|inner| inner.is::<Fenced>())
}

/// How a change to `path` that returned `result` is reported: its action;
/// `Skipped`, with the note naming the link, for a file a local install
/// leaves alone ([`is_fenced`]); `Failed`, with the note that says why, for a
/// write or deletion that went wrong.
pub fn reported(path: &Path, result: io::Result<FileAction>) -> (FileAction, Option<String>) {
    match result {
        Ok(action) => (action, None),
        Err(error) if is_fenced(&error) => (FileAction::Skipped, Some(error.to_string())),
        Err(error) if is_noted(&error) => (FileAction::Failed, Some(error.to_string())),
        Err(error) => (
            FileAction::Failed,
            Some(format!(
                "{} can't be written ({error}), so CodeGraph left it unchanged. Fix that, then run this again.",
                path.display()
            )),
        ),
    }
}

/// Whether `error` is a JSONC edit's refusal of a config whose text or shape
/// it can't edit (a wrapper that is not an object), rather than a failed
/// write.
fn is_jsonc_refusal(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::InvalidData && !is_noted(error)
}

/// [`reported`] for a JSONC edit that adds CodeGraph's entry: a config it
/// can't edit is `Skipped`, as an unparseable one is.
pub fn reported_jsonc(path: &Path, result: io::Result<FileAction>) -> (FileAction, Option<String>) {
    match result {
        Err(error) if is_jsonc_refusal(&error) => (FileAction::Skipped, None),
        result => reported(path, result),
    }
}

/// [`reported`] for a JSONC edit that removes CodeGraph's entry: a config it
/// can't edit holds no entry it can remove (`NotFound`).
pub fn removed_jsonc(path: &Path, result: io::Result<FileAction>) -> (FileAction, Option<String>) {
    match result {
        Err(error) if is_jsonc_refusal(&error) => (FileAction::NotFound, None),
        result => reported(path, result),
    }
}

/// Two removals from one config reported as one: a change left undone first,
/// with its note, then `Removed` when either removed something, else
/// `NotFound`.
pub fn both_removals(
    first: (FileAction, Option<String>),
    second: (FileAction, Option<String>),
) -> (FileAction, Option<String>) {
    if first.0.left_alone() {
        return first;
    }
    if second.0.left_alone() {
        return second;
    }
    if first.0 == FileAction::Removed || second.0 == FileAction::Removed {
        (FileAction::Removed, None)
    } else {
        (FileAction::NotFound, None)
    }
}

/// Write `data` as the JSON config at `path`, which was missing: `Created`,
/// or how the write went wrong ([`reported`]).
pub fn created_json(path: &Path, data: &Map<String, Value>) -> (FileAction, Option<String>) {
    reported(
        path,
        write_json_file(path, data).map(|()| FileAction::Created),
    )
}

/// Atomic JSON write with a trailing newline. Ports `writeJsonFile`
/// (shared.ts:99) — `JSON.stringify(data, null, 2) + '\n'`.
///
/// The one place a target replaces a JSON config, so it is also where an
/// unparseable one is preserved (upstream #1870). A file that can't be read as
/// UTF-8 text is neither replaced nor backed up: the write fails with its note.
pub fn write_json_file(path: &Path, data: &Map<String, Value>) -> std::io::Result<()> {
    // Nothing, not even the backup, is written where the config can't be, and
    // a config a local install would not read is not replaced unread.
    write_target(path)?;
    check_readable(path)?;
    if let Some(note) = unreadable_note(path) {
        return Err(std::io::Error::other(note));
    }
    backup_unparseable_config(path);
    let mut content = to_upstream_json(&Value::Object(data.clone()));
    content.push('\n');
    atomic_write_file(path, &content)
}

/// Serialize a JSON value exactly as `JSON.stringify(value, null, 2)` does:
/// 2-space indent, `": "` separators, no trailing spaces. `serde_json`'s pretty
/// printer matches this for the object/array/string/number shapes we write.
pub fn to_upstream_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
}

// jsonc-parser's `CstStringLit::new_escaped` escapes `"`, `\` and control
// characters itself (since 0.34; 0.26 escaped only `"`, which made a Windows
// path `C:\Users` invalid JSON), so a string goes in raw.
fn to_cst_input(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(b) => CstInputValue::Bool(*b),
        Value::Number(n) => CstInputValue::Number(n.to_string()),
        Value::String(s) => CstInputValue::String(s.clone()),
        Value::Array(arr) => CstInputValue::Array(arr.iter().map(to_cst_input).collect()),
        Value::Object(map) => CstInputValue::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), to_cst_input(v)))
                .collect(),
        ),
    }
}

/// Surgically upsert `<parent_key>.<leaf_key> = value` in JSONC, preserving the
/// file's comments, key order, and formatting. `Unchanged` when the leaf already
/// equals `value` (no write — avoids comment churn). Caller must pre-confirm the
/// file parses (see `read_config_file`); a parse failure returns an error so the
/// caller skips rather than clobbers.
pub fn upsert_nested_key_jsonc(
    path: &Path,
    parent_key: &str,
    leaf_key: &str,
    value: &Value,
    schema_url: Option<&str>,
) -> std::io::Result<FileAction> {
    let text = read_file_to_string(path)?;
    let existed = !text.trim().is_empty();

    let parsed = parse_json_object(&text);
    if let Some(map) = &parsed {
        let current = map.get(parent_key).and_then(|p| p.get(leaf_key));
        if current == Some(value) && (schema_url.is_none() || map.contains_key("$schema")) {
            return Ok(FileAction::Unchanged);
        }
    }

    let root = CstRootNode::parse(&text, &ParseOptions::default())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    let root_obj = root.object_value_or_set();
    let parent = root_obj.object_value_or_create(parent_key).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("`{parent_key}` exists but is not an object"),
        )
    })?;
    match parent.get(leaf_key) {
        Some(prop) => prop.set_value(to_cst_input(value)),
        None => {
            parent.append(leaf_key, to_cst_input(value));
        }
    }
    if let Some(schema) = schema_url
        && root_obj.get("$schema").is_none()
    {
        root_obj.insert(0, "$schema", CstInputValue::String(schema.to_string()));
    }

    let mut out = root.to_string();
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    atomic_write_file(path, &out)?;
    Ok(if existed {
        FileAction::Updated
    } else {
        FileAction::Created
    })
}

/// Surgically remove `<parent_key>.<leaf_key>` from a JSONC file, preserving
/// surrounding comments/formatting. Drops the now-empty parent object too.
/// Returns `Removed` if the key was present, `NotFound` otherwise.
pub fn remove_nested_key_jsonc(
    path: &Path,
    parent_key: &str,
    leaf_key: &str,
) -> std::io::Result<FileAction> {
    let text = match read_file_to_string(path) {
        Ok(text) => text,
        Err(error) if is_fenced(&error) => return Err(error),
        Err(_) => return Ok(FileAction::NotFound),
    };
    let present = parse_json_object(&text)
        .and_then(|m| m.get(parent_key).and_then(|p| p.get(leaf_key)).cloned())
        .is_some();
    if !present {
        return Ok(FileAction::NotFound);
    }
    let root = CstRootNode::parse(&text, &ParseOptions::default())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    if let Some(parent) = root.object_value().and_then(|o| o.object_value(parent_key)) {
        if let Some(prop) = parent.get(leaf_key) {
            prop.remove();
        }
        if parent.properties().is_empty()
            && let Some(parent_prop) = root.object_value().and_then(|o| o.get(parent_key))
        {
            parent_prop.remove();
        }
    }
    let mut out = root.to_string();
    if text.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    atomic_write_file(path, &out)?;
    Ok(FileAction::Removed)
}

/// Surgically upsert `<root>.<middle>.<leaf> = value` in JSONC while preserving
/// comments, sibling servers, key order, and formatting. This is the native
/// OpenCode 2 `mcp.servers.codegraph` shape; keeping the primitive generic stops
/// targets from replacing the whole `servers` object and dropping user comments.
pub fn upsert_three_level_key_jsonc(
    path: &Path,
    root_key: &str,
    middle_key: &str,
    leaf_key: &str,
    value: &Value,
    schema_url: Option<&str>,
) -> std::io::Result<FileAction> {
    let text = read_file_to_string(path)?;
    let existed = !text.trim().is_empty();
    let parsed = parse_json_object(&text);
    if let Some(map) = &parsed {
        let current = map
            .get(root_key)
            .and_then(|root| root.get(middle_key))
            .and_then(|middle| middle.get(leaf_key));
        if current == Some(value) && (schema_url.is_none() || map.contains_key("$schema")) {
            return Ok(FileAction::Unchanged);
        }
    }

    let root = CstRootNode::parse(&text, &ParseOptions::default())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    let root_object = root.object_value_or_set();
    let first = root_object
        .object_value_or_create(root_key)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("`{root_key}` exists but is not an object"),
            )
        })?;
    let second = first.object_value_or_create(middle_key).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("`{root_key}.{middle_key}` exists but is not an object"),
        )
    })?;
    match second.get(leaf_key) {
        Some(property) => property.set_value(to_cst_input(value)),
        None => {
            second.append(leaf_key, to_cst_input(value));
        }
    }
    if let Some(schema) = schema_url
        && root_object.get("$schema").is_none()
    {
        root_object.insert(0, "$schema", CstInputValue::String(schema.to_string()));
    }
    let mut output = root.to_string();
    if text.ends_with('\n') && !output.ends_with('\n') {
        output.push('\n');
    }
    atomic_write_file(path, &output)?;
    Ok(if existed {
        FileAction::Updated
    } else {
        FileAction::Created
    })
}

/// Remove `<root>.<middle>.<leaf>` from JSONC, dropping only wrappers that become
/// empty. Comments and unrelated entries at every level remain untouched.
pub fn remove_three_level_key_jsonc(
    path: &Path,
    root_key: &str,
    middle_key: &str,
    leaf_key: &str,
) -> std::io::Result<FileAction> {
    let text = match read_file_to_string(path) {
        Ok(text) => text,
        Err(error) if is_fenced(&error) => return Err(error),
        Err(_) => return Ok(FileAction::NotFound),
    };
    let present = parse_json_object(&text)
        .and_then(|map| {
            map.get(root_key)
                .and_then(|root| root.get(middle_key))
                .and_then(|middle| middle.get(leaf_key))
                .cloned()
        })
        .is_some();
    if !present {
        return Ok(FileAction::NotFound);
    }

    let root = CstRootNode::parse(&text, &ParseOptions::default())
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    if let Some(root_object) = root.object_value()
        && let Some(first) = root_object.object_value(root_key)
        && let Some(second) = first.object_value(middle_key)
    {
        if let Some(property) = second.get(leaf_key) {
            property.remove();
        }
        if second.properties().is_empty()
            && let Some(property) = first.get(middle_key)
        {
            property.remove();
        }
        if first.properties().is_empty()
            && let Some(property) = root_object.get(root_key)
        {
            property.remove();
        }
    }
    let mut output = root.to_string();
    if text.ends_with('\n') && !output.ends_with('\n') {
        output.push('\n');
    }
    atomic_write_file(path, &output)?;
    Ok(FileAction::Removed)
}

/// One well-formed marker section: `start` is the start marker's byte offset,
/// `end` is just past the end marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MarkedSection {
    start: usize,
    end: usize,
}

/// True when the marker at `at` is alone on its line: only spaces or tabs
/// before it (and a byte-order mark at the start of the file), only spaces,
/// tabs or the `\r` of a CRLF after it. Every section codegraph has written
/// puts its markers on lines of their own, so a marker the user quotes inside
/// a sentence is their text, not a section edge.
fn marker_on_own_line(content: &str, at: usize, len: usize) -> bool {
    let line_start = content[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let mut before = &content[line_start..at];
    if line_start == 0 {
        before = before.strip_prefix('\u{feff}').unwrap_or(before);
    }
    let after_start = at + len;
    let line_end = content[after_start..]
        .find('\n')
        .map_or(content.len(), |newline| after_start + newline);
    before.chars().all(|c| matches!(c, ' ' | '\t'))
        && content[after_start..line_end]
            .chars()
            .all(|c| matches!(c, ' ' | '\t' | '\r'))
}

/// Every well-formed marker section in `content`, in file order. Each end
/// marker closes the nearest start marker before it, so a section never holds
/// another start marker. A start marker left without its end (half of a
/// section deleted by hand) and an end marker without its start are plain
/// text: neither can stretch a section over the user's own content. Ports
/// `findMarkedSections` (upstream #2765).
fn find_marked_sections(content: &str, start_marker: &str, end_marker: &str) -> Vec<MarkedSection> {
    let mut marks: Vec<(usize, bool)> = Vec::new();
    for (marker, is_start) in [(start_marker, true), (end_marker, false)] {
        marks.extend(
            content
                .match_indices(marker)
                .filter(|(at, _)| marker_on_own_line(content, *at, marker.len()))
                .map(|(at, _)| (at, is_start)),
        );
    }
    marks.sort_unstable();

    let mut sections = Vec::new();
    let mut open = None;
    for (at, is_start) in marks {
        if is_start {
            open = Some(at);
        } else if let Some(start) = open.take() {
            sections.push(MarkedSection {
                start,
                end: at + end_marker.len(),
            });
        }
    }
    sections
}

/// The line break `text` uses (its first one); `\n` when it has none.
fn line_break_of(text: &str) -> &'static str {
    match text.find('\n') {
        Some(newline) if newline > 0 && text.as_bytes()[newline - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

fn with_line_breaks(text: &str, eol: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', eol)
}

/// True when `text` holds nothing but whitespace (and a byte-order mark).
pub(super) fn is_blank(text: &str) -> bool {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .trim()
        .is_empty()
}

const SECTION_EDGE_WHITESPACE: [char; 4] = [' ', '\t', '\r', '\n'];

/// `content` without the given sections. Only the whitespace touching a
/// removed section changes: the text on either side is rejoined with one
/// blank line, or with nothing at the start or end of the file.
fn drop_marked_sections(content: &str, sections: &[MarkedSection], eol: &str) -> String {
    let mut out = content[..sections[0].start].to_string();
    for (index, section) in sections.iter().enumerate() {
        let next_start = sections
            .get(index + 1)
            .map_or(content.len(), |next| next.start);
        let left = out.trim_end_matches(SECTION_EDGE_WHITESPACE);
        let right = content[section.end..next_start].trim_start_matches(SECTION_EDGE_WHITESPACE);
        out = if right.is_empty() {
            if is_blank(left) {
                left.to_string()
            } else {
                format!("{left}{eol}")
            }
        } else if is_blank(left) {
            format!("{left}{right}")
        } else {
            format!("{left}{eol}{eol}{right}")
        };
    }
    out
}

/// The line breaks that put one blank line between `content` and a section
/// appended after it: none after a blank line, one after a final line break,
/// two otherwise. Spaces, tabs and `\r` after the last line break do not
/// count.
fn append_separator(content: &str, eol: &str) -> String {
    let Some(last_newline) = content.rfind('\n') else {
        return eol.repeat(2);
    };
    if !content[last_newline + 1..]
        .chars()
        .all(|c| matches!(c, ' ' | '\t' | '\r'))
    {
        return eol.repeat(2);
    }
    let before = &content[..last_newline];
    let before = before.strip_suffix('\r').unwrap_or(before);
    if before.trim_end_matches([' ', '\t']).ends_with('\n') {
        String::new()
    } else {
        eol.to_string()
    }
}

/// What `content` becomes with `body` as its marker section. Only the bytes
/// between the first section's markers change: everything outside them (the
/// user's text, their line breaks, a missing final newline, a byte-order mark,
/// a stray marker) is kept byte for byte, and the section is written with the
/// line breaks it already had, so a CRLF file stays CRLF. Further sections are
/// duplicates and are removed, keeping the text around them. With no section
/// yet, `body` is appended after the existing bytes, which are left exactly
/// as they were.
fn with_marked_section(content: &str, body: &str, start_marker: &str, end_marker: &str) -> String {
    let sections = find_marked_sections(content, start_marker, end_marker);
    if let Some((first, duplicates)) = sections.split_first() {
        let block = with_line_breaks(body, line_break_of(&content[first.start..first.end]));
        let next = format!(
            "{}{block}{}",
            &content[..first.start],
            &content[first.end..]
        );
        if duplicates.is_empty() {
            return next;
        }
        // Offsets after the first section move by the rewritten block's size.
        let moved = |offset: usize| offset - first.end + first.start + block.len();
        let duplicates: Vec<MarkedSection> = duplicates
            .iter()
            .map(|section| MarkedSection {
                start: moved(section.start),
                end: moved(section.end),
            })
            .collect();
        return drop_marked_sections(&next, &duplicates, line_break_of(content));
    }

    // No section yet: append one, separated by a blank line, in the file's own
    // line breaks. Nothing already in the file is trimmed or rewritten.
    let eol = line_break_of(content);
    let block = with_line_breaks(body, eol);
    if is_blank(content) {
        let bom = if content.starts_with('\u{feff}') {
            "\u{feff}"
        } else {
            ""
        };
        return format!("{bom}{block}{eol}");
    }
    format!("{content}{}{block}{eol}", append_separator(content, eol))
}

/// Replace or append a marker-delimited section, changing nothing outside it
/// (see [`with_marked_section`]). Ports `replaceOrAppendMarkedSection`
/// (shared.ts, upstream #2765). `Unchanged` when the file already holds
/// exactly one section matching `body`; `Skipped`, with nothing written, when
/// the file is there but can't be read as UTF-8 text (see [`read_text_file`]).
/// A write that fails is the error.
pub fn replace_or_append_marked_section(
    path: &Path,
    body: &str,
    start_marker: &str,
    end_marker: &str,
) -> io::Result<FileAction> {
    let content = match read_text_file(path) {
        TextRead::Text(content) => content,
        TextRead::Missing => {
            atomic_write_file(path, &format!("{body}\n"))?;
            return Ok(FileAction::Created);
        }
        TextRead::Unreadable(_) => return Ok(FileAction::Skipped),
    };
    let next = with_marked_section(&content, body, start_marker, end_marker);
    if next == content {
        return Ok(FileAction::Unchanged);
    }
    atomic_write_file(path, &next)?;
    // The TS returns 'appended' for a new section; callers fold it into 'updated'.
    Ok(FileAction::Updated)
}

/// `block`, unless it is the plain block and `content`'s first section is
/// already OpenCode's, line breaks aside (upstream #3403). Agents share
/// instructions files, and OpenCode's block names the tools both ways, so
/// keeping it settles a shared file on one block whatever order the agents
/// install in; otherwise each install would rewrite the other agent's block.
fn block_for<'a>(content: &str, block: &'a str) -> &'a str {
    if block != CODEGRAPH_INSTRUCTIONS_BLOCK {
        return block;
    }
    let opencode = OPENCODE_INSTRUCTIONS_BLOCK.as_str();
    match find_marked_sections(content, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END).first() {
        Some(first) if with_line_breaks(&content[first.start..first.end], "\n") == opencode => {
            opencode
        }
        _ => block,
    }
}

/// Preview what [`upsert_instructions_entry`] would do with `block` without
/// writing, and the note it would give. A write it can tell would not happen
/// (a link it can't follow, or one out of the project during a local
/// refresh) is previewed the way the refresh reports it.
pub fn instructions_entry_action(path: &Path, block: &str) -> (FileAction, Option<String>) {
    let action = match read_text_file(path) {
        TextRead::Text(content) => {
            let next = with_marked_section(
                &content,
                block_for(&content, block),
                CODEGRAPH_SECTION_START,
                CODEGRAPH_SECTION_END,
            );
            if next == content {
                return (FileAction::Unchanged, None);
            }
            FileAction::Updated
        }
        TextRead::Missing => FileAction::Created,
        TextRead::Unreadable(note) => return (FileAction::Skipped, Some(note)),
    };
    reported(path, write_target(path).map(|_| action))
}

/// Upsert a CodeGraph instructions block: [`CODEGRAPH_INSTRUCTIONS_BLOCK`],
/// or OpenCode's [`OPENCODE_INSTRUCTIONS_BLOCK`]. Ports
/// `upsertInstructionsEntry` (shared.ts:185) — the `appended` action is
/// folded into `Updated` there too. The one write behind install and the
/// `skill update` refresh: it never changes a byte outside the section, and
/// the plain block keeps an OpenCode block it finds (see [`block_for`]). A file
/// that can't be read as UTF-8 text is `Skipped`, left as it is, with the
/// note that says why.
pub fn upsert_instructions_entry(path: &Path, block: &str) -> (FileWrite, Option<String>) {
    let file = |action| FileWrite {
        path: path.to_path_buf(),
        action,
    };
    let block = match read_text_file(path) {
        TextRead::Text(content) => block_for(&content, block),
        TextRead::Missing => block,
        TextRead::Unreadable(note) => return (file(FileAction::Skipped), Some(note)),
    };
    let (action, note) = reported(
        path,
        replace_or_append_marked_section(
            path,
            block,
            CODEGRAPH_SECTION_START,
            CODEGRAPH_SECTION_END,
        ),
    );
    (file(action), note)
}

/// `content` with every well-formed marker section removed, or `None` when it
/// has none. A stray start or end marker is left alone (see
/// [`find_marked_sections`]), and only the whitespace touching a removed
/// section changes. Shared by [`remove_marked_section`] and the Cursor
/// rules-file cleanup. Ports `stripMarkedSections` (upstream #2765).
pub fn strip_marked_sections(
    content: &str,
    start_marker: &str,
    end_marker: &str,
) -> Option<String> {
    let sections = find_marked_sections(content, start_marker, end_marker);
    (!sections.is_empty()).then(|| drop_marked_sections(content, &sections, line_break_of(content)))
}

/// Strip every well-formed marker section, deleting the file if nothing but
/// whitespace is left, unless it is a link, which is kept with the remainder
/// written through it. Ports `removeMarkedSection` (shared.ts:204). A file
/// that can't be read as UTF-8 text is `Skipped`, neither written nor
/// deleted, with the note that says why.
pub fn remove_marked_section(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
) -> (FileAction, Option<String>) {
    let content = match read_text_file(path) {
        TextRead::Text(content) => content,
        TextRead::Missing => return (FileAction::Kept, None),
        TextRead::Unreadable(note) => return (FileAction::Skipped, Some(note)),
    };
    let Some(rest) = strip_marked_sections(&content, start_marker, end_marker) else {
        return (FileAction::NotFound, None);
    };
    let changed = if is_blank(&rest) {
        remove_file_unless_linked(path, &rest)
    } else {
        atomic_write_file(path, &rest)
    };
    reported(path, changed.map(|()| FileAction::Removed))
}

/// Remove the `codegraph` MCP server from a `mcpServers` JSON config, pruning an
/// emptied `mcpServers` wrapper. Shared by the `mcpServers`-shaped targets
/// (Claude/Cursor/Gemini/Kiro/Antigravity uninstall). Returns whether it removed
/// anything; the caller persists.
pub fn remove_codegraph_from_mcp_servers(config: &mut Map<String, Value>) -> bool {
    let Some(Value::Object(servers)) = config.get_mut("mcpServers") else {
        return false;
    };
    if servers.remove("codegraph").is_none() {
        return false;
    }
    if servers.is_empty() {
        config.remove("mcpServers");
    }
    true
}

// === TOML helpers (port of toml.ts) ===

fn quote_toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Build a TOML table block: header line + body. Ports `buildTomlTable`
/// (toml.ts:52) restricted to string / string-array values.
pub fn build_toml_table(header: &str, values: &[(&str, TomlValue<'_>)]) -> String {
    let mut lines = vec![format!("[{header}]")];
    for (key, value) in values {
        match value {
            TomlValue::Str(s) => lines.push(format!("{key} = {}", quote_toml_string(s))),
            TomlValue::Array(items) => {
                let parts = items
                    .iter()
                    .map(|v| quote_toml_string(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!("{key} = [{parts}]"));
            }
        }
    }
    lines.join("\n")
}

pub enum TomlValue<'a> {
    Str(&'a str),
    Array(Vec<&'a str>),
}

/// Why a table can't be written the usual way (upstream #2771).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TomlConflictKind {
    /// The file already defines the table in a form CodeGraph does not
    /// rewrite: dotted keys, an inline table, an array of tables.
    Defined,
    /// A table header can't be added at all: the parent is set as a value,
    /// an inline table or an array of tables.
    Blocked,
}

/// The statement that keeps a `[header]` table from being written as usual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TomlConflict {
    pub kind: TomlConflictKind,
    /// 1-based line of the statement that causes it.
    pub line: usize,
    /// How that statement is written, for the message: `dotted keys`,
    /// `an inline table`, `a value` or `an array of tables`.
    pub form: &'static str,
    /// The dotted key that statement sets.
    pub key: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum TomlUpsert {
    Inserted,
    Replaced,
    Unchanged,
    /// The table is defined in another form, or can't be added; the content
    /// is returned untouched.
    Conflict(TomlConflict),
}

/// Insert or replace a top-level dotted-key TOML table block, keeping every
/// other byte. Ports `upsertTomlTable` (toml.ts, upstream #2771).
///
/// The existing table is found however its header line is written (indented,
/// spaced inside the brackets or around the dots, keys quoted or escaped, a
/// comment after it, CRLF), and a header-shaped line inside a multiline value
/// is never taken for it. The first table is replaced in place and further
/// copies are removed, so a file an older install broke with a second table
/// parses again. Sub-tables such as `[header.env]` are kept, and a block ends
/// at its last key, so a comment heading the next table stays with that
/// table. The block is written with the file's own line breaks.
pub fn upsert_toml_table(content: &str, header: &str, block: &str) -> (String, TomlUpsert) {
    let layout = layout_of(content, &header_path(header));
    if let Some(conflict) = layout.defined.or(layout.blocked) {
        return (content.to_string(), TomlUpsert::Conflict(conflict));
    }

    let eol = line_break_of(content);
    let ours = with_line_breaks(block, eol);
    let Some((first, duplicates)) = layout.tables.split_first() else {
        let trimmed = content.trim_end();
        let sep = if is_file_start(trimmed) {
            String::new()
        } else {
            eol.repeat(2)
        };
        return (format!("{trimmed}{sep}{ours}{eol}"), TomlUpsert::Inserted);
    };

    let existing = trim_line_breaks_end(&content[first.start..first.end]);
    if duplicates.is_empty() && existing == ours {
        return (content.to_string(), TomlUpsert::Unchanged);
    }

    // Later copies first, so the first table's offsets stay put.
    let mut next = content.to_string();
    for duplicate in duplicates.iter().rev() {
        next = splice_block(&next, *duplicate, None, eol);
    }
    let next = keep_final_line_break(content, next, eol);
    (
        splice_block(&next, *first, Some(&ours), eol),
        TomlUpsert::Replaced,
    )
}

/// Remove a top-level dotted-key TOML table, as whole statements: every
/// `[header]` block however its line is written, its sub-tables (a
/// `[header.env]` left alone is a server entry with no command), and keys
/// that define it with dotted keys or as an inline table. `false` with the
/// content untouched when there is none, or when it is set inside the
/// parent's inline table, which can't be edited safely (see
/// [`toml_table_in_parent_value`]). Ports `removeTomlTable` (toml.ts,
/// upstream #2771).
pub fn remove_toml_table(content: &str, header: &str) -> (String, bool) {
    let layout = layout_of(content, &header_path(header));
    if layout.in_parent_value.is_some() {
        return (content.to_string(), false);
    }
    let mut removals: Vec<(TomlRange, bool)> = layout
        .tables
        .iter()
        .chain(&layout.sub_tables)
        .map(|range| (*range, true))
        .chain(layout.keys.iter().map(|range| (*range, false)))
        .collect();
    if removals.is_empty() {
        return (content.to_string(), false);
    }
    // From the end of the file back, so earlier offsets stay put.
    removals.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));

    let eol = line_break_of(content);
    let mut next = content.to_string();
    for (range, is_block) in removals {
        next = if is_block {
            splice_block(&next, range, None, eol)
        } else {
            let (start, end) = range.clamped(next.len());
            format!("{}{}", &next[..start], &next[end..])
        };
    }
    (keep_final_line_break(content, next, eol), true)
}

/// Whether `content` defines the `header` table in any form: a `[header]`
/// block however it is written, a sub-table of it, dotted keys or an inline
/// table. What a Codex install counts as already configured. Ports
/// `tomlDefinesTable` (upstream #2771).
pub(super) fn contains_toml_table(content: &str, header: &str) -> bool {
    let layout = layout_of(content, &header_path(header));
    !layout.tables.is_empty() || !layout.sub_tables.is_empty() || layout.defined.is_some()
}

/// The statement that sets `header` inside its parent's value
/// (`mcp_servers = { codegraph = … }`), which neither install nor uninstall
/// can edit safely; `None` otherwise.
pub(super) fn toml_table_in_parent_value(content: &str, header: &str) -> Option<TomlConflict> {
    layout_of(content, &header_path(header)).in_parent_value
}

/// The line break a TOML file uses (its first one); `\n` when it has none.
pub(super) fn toml_line_break(content: &str) -> &'static str {
    line_break_of(content)
}

fn header_path(header: &str) -> Vec<String> {
    header.split('.').map(str::to_string).collect()
}

/// `text` without the `\n` and `\r\n` line breaks at its end.
fn trim_line_breaks_end(text: &str) -> &str {
    let mut rest = text;
    while let Some(shorter) = rest.strip_suffix('\n') {
        rest = shorter.strip_suffix('\r').unwrap_or(shorter);
    }
    rest
}

/// `text` without the `\n` and `\r\n` line breaks at its start.
fn trim_line_breaks_start(text: &str) -> &str {
    let mut rest = text;
    loop {
        if let Some(shorter) = rest.strip_prefix("\r\n") {
            rest = shorter;
        } else if let Some(shorter) = rest.strip_prefix('\n') {
            rest = shorter;
        } else {
            return rest;
        }
    }
}

/// `content` ending with a line break when `original` did: removing the last
/// block drops it.
fn keep_final_line_break(original: &str, mut content: String, eol: &str) -> String {
    if !content.is_empty() && original.ends_with('\n') && !content.ends_with('\n') {
        content.push_str(eol);
    }
    content
}

/// Whether `before`, everything in front of a block, is still the start of
/// the file: nothing, or only a byte-order mark.
fn is_file_start(before: &str) -> bool {
    before.is_empty() || before == "\u{feff}"
}

/// Replace (or, with `replacement` `None`, remove) the block at `range`,
/// rejoining what is around it with one blank line in the file's line breaks,
/// the shape the installer has always left.
fn splice_block(content: &str, range: TomlRange, replacement: Option<&str>, eol: &str) -> String {
    let (start, end) = range.clamped(content.len());
    let before = trim_line_breaks_end(&content[..start]);
    let after = trim_line_breaks_start(&content[end..]);
    let blank_line = eol.repeat(2);
    match replacement {
        None => {
            let sep = if is_file_start(before) || after.is_empty() {
                ""
            } else {
                blank_line.as_str()
            };
            format!("{before}{sep}{after}")
        }
        Some(block) => {
            let sep_before = if is_file_start(before) {
                ""
            } else {
                blank_line.as_str()
            };
            let sep_after = if after.is_empty() {
                eol
            } else {
                blank_line.as_str()
            };
            format!("{before}{sep_before}{block}{sep_after}{after}")
        }
    }
}

// --- Structure scan ---

/// A byte range of the file: a block, or one statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TomlRange {
    start: usize,
    end: usize,
}

impl TomlRange {
    /// The range cut to `len`. Removing a later block can take the line break
    /// at the end of an earlier one, so its end may lie past the text.
    fn clamped(self, len: usize) -> (usize, usize) {
        let start = self.start.min(len);
        (start, self.end.clamp(start, len))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TomlStatementKind {
    Table,
    ArrayTable,
    Key,
}

struct TomlStatement {
    kind: TomlStatementKind,
    /// The decoded key path; for a key, including the table it sits in.
    /// `None` when unreadable.
    path: Option<Vec<String>>,
    /// The table a key sits in (for a header, its own path).
    table: Option<Vec<String>>,
    /// The statement's lines, its last line break included.
    range: TomlRange,
    /// 1-based line of the statement's first line.
    line: usize,
    /// For a key: whether its value is an inline table (`{`).
    inline_table: bool,
}

/// Where the `[path]` table is defined, and what keeps it from being written.
#[derive(Default)]
struct TomlLayout {
    /// `[path]` blocks: from the header line to its last key.
    tables: Vec<TomlRange>,
    /// Blocks of headers below `path` (`[path.env]`, `[[path.x]]`), and
    /// `[[path]]` itself.
    sub_tables: Vec<TomlRange>,
    /// Key statements that define `path` outside its own blocks.
    keys: Vec<TomlRange>,
    /// The first definition of `path` in a form other than a `[path]` block.
    defined: Option<TomlConflict>,
    /// The first statement that makes a `[path]` header invalid.
    blocked: Option<TomlConflict>,
    /// `path` set inside a parent's value (`mcp_servers = { codegraph = … }`).
    in_parent_value: Option<TomlConflict>,
}

fn starts_with_path(path: &[String], prefix: &[String]) -> bool {
    prefix.len() <= path.len() && path[..prefix.len()] == *prefix
}

fn layout_of(content: &str, path: &[String]) -> TomlLayout {
    let statements = scan_toml_statements(content);
    // A header's block runs to the end of its last key, so blank and comment
    // lines before the next header (a comment heading the next table) stay
    // with what follows.
    let block_of = |index: usize| {
        let end = statements[index + 1..]
            .iter()
            .take_while(|statement| statement.kind == TomlStatementKind::Key)
            .last()
            .map_or(statements[index].range.end, |key| key.range.end);
        TomlRange {
            start: statements[index].range.start,
            end,
        }
    };
    let key_text = path.join(".");
    let mut layout = TomlLayout::default();

    for (index, statement) in statements.iter().enumerate() {
        let Some(statement_path) = &statement.path else {
            continue;
        };
        if statement.kind != TomlStatementKind::Key {
            if statement.kind == TomlStatementKind::Table && statement_path[..] == *path {
                layout.tables.push(block_of(index));
            } else if starts_with_path(statement_path, path) {
                // `[path.env]`, `[[path.x]]`, and `[[path]]`, which also
                // defines the table as an array of tables CodeGraph does not
                // rewrite.
                layout.sub_tables.push(block_of(index));
                if statement_path[..] == *path {
                    let conflict = TomlConflict {
                        kind: TomlConflictKind::Defined,
                        line: statement.line,
                        form: "an array of tables",
                        key: key_text.clone(),
                    };
                    layout.blocked.get_or_insert_with(|| TomlConflict {
                        kind: TomlConflictKind::Blocked,
                        ..conflict.clone()
                    });
                    layout.defined.get_or_insert(conflict);
                }
            } else if statement.kind == TomlStatementKind::ArrayTable
                && starts_with_path(path, statement_path)
            {
                layout.blocked.get_or_insert_with(|| TomlConflict {
                    kind: TomlConflictKind::Blocked,
                    line: statement.line,
                    form: "an array of tables",
                    key: statement_path.join("."),
                });
            }
            continue;
        }

        // A key inside the table's own blocks is its body, not a definition.
        if statement
            .table
            .as_ref()
            .is_some_and(|table| starts_with_path(table, path))
        {
            continue;
        }
        if starts_with_path(statement_path, path) {
            layout.keys.push(statement.range);
            let form = if statement_path.len() > path.len() {
                "dotted keys"
            } else if statement.inline_table {
                "an inline table"
            } else {
                "a value"
            };
            layout.defined.get_or_insert_with(|| TomlConflict {
                kind: TomlConflictKind::Defined,
                line: statement.line,
                form,
                key: statement_path.join("."),
            });
        } else if starts_with_path(path, statement_path) {
            // A parent set as a value: `mcp_servers = { … }`. No `[path]`
            // header can follow it, and anything of ours inside it can't be
            // edited.
            let conflict = TomlConflict {
                kind: TomlConflictKind::Blocked,
                line: statement.line,
                form: if statement.inline_table {
                    "an inline table"
                } else {
                    "a value"
                },
                key: statement_path.join("."),
            };
            let text = &content[statement.range.start..statement.range.end];
            let value = &text[text.find('=').map_or(0, |eq| eq + 1)..];
            if mentions_key(value, &path[path.len() - 1]) {
                let defined = TomlConflict {
                    kind: TomlConflictKind::Defined,
                    ..conflict.clone()
                };
                layout
                    .in_parent_value
                    .get_or_insert_with(|| defined.clone());
                layout.defined.get_or_insert(defined);
            }
            layout.blocked.get_or_insert(conflict);
        }
    }
    layout
}

/// Whether `value` (an inline table's text) sets `key`: the key, bare or
/// quoted, after `{`, `,`, `.`, whitespace or the start, followed by `=` or
/// `.`.
fn mentions_key(value: &str, key: &str) -> bool {
    value.match_indices(key).any(|(at, _)| {
        let before = &value[..at];
        let before = before.strip_suffix(['"', '\'']).unwrap_or(before);
        let after = &value[at + key.len()..];
        let after = after.strip_prefix(['"', '\'']).unwrap_or(after);
        before
            .chars()
            .next_back()
            .is_none_or(|c| matches!(c, '{' | ',' | '.') || c.is_whitespace())
            && after.trim_start().starts_with(['=', '.'])
    })
}

/// Split `content` into statements: table headers, array-of-tables headers and
/// `key = value` lines, each with its key path decoded. A line counts only when
/// it starts outside a multiline value; the lines of a value that spans
/// several are folded into the key statement that opened it. A byte-order mark
/// at the start of the file is not part of the first statement: it is skipped
/// there, and every offset still counts from the start of the file, so the
/// mark stays in front of whatever is written.
fn scan_toml_statements(content: &str) -> Vec<TomlStatement> {
    let mut statements: Vec<TomlStatement> = Vec::new();
    let mut state = TomlLexState::default();
    let mut table: Option<Vec<String>> = Some(Vec::new());
    let mut open: Option<usize> = None;
    let mut line_start = 0;
    let mut line = 1;

    while line_start < content.len() {
        let newline = content[line_start..]
            .find('\n')
            .map(|relative| line_start + relative);
        let line_end = newline.unwrap_or(content.len());
        let next = newline.map_or(content.len(), |newline| newline + 1);
        let text_start = if line_start == 0 && content.starts_with('\u{feff}') {
            '\u{feff}'.len_utf8()
        } else {
            line_start
        };
        let text = &content[text_start..line_end];
        let clean = state.multiline_string.is_none()
            && state.array_depth == 0
            && state.inline_table_depth == 0;

        if !clean {
            if let Some(index) = open {
                statements[index].range.end = next;
            }
        } else {
            open = None;
            let range = TomlRange {
                start: text_start,
                end: next,
            };
            if is_toml_table_header(text) {
                let (array, path) = parse_table_header(text);
                table.clone_from(&path);
                statements.push(TomlStatement {
                    kind: if array {
                        TomlStatementKind::ArrayTable
                    } else {
                        TomlStatementKind::Table
                    },
                    table: path.clone(),
                    path,
                    range,
                    line,
                    inline_table: false,
                });
            } else if let Some((key, inline_table)) = parse_key_value_start(text) {
                statements.push(TomlStatement {
                    kind: TomlStatementKind::Key,
                    path: table
                        .as_ref()
                        .map(|table| [table.as_slice(), key.as_slice()].concat()),
                    table: table.clone(),
                    range,
                    line,
                    inline_table,
                });
                open = Some(statements.len() - 1);
            }
        }

        scan_toml_line(text, &mut state);
        line_start = next;
        line += 1;
    }
    statements
}

/// `[a.b]` or `[[a.b]]` (already known to be a header line): whether it is an
/// array of tables, and its decoded path.
fn parse_table_header(text: &str) -> (bool, Option<Vec<String>>) {
    let mut at = skip_toml_ws(text, 0) + 1;
    let array = text.as_bytes().get(at) == Some(&b'[');
    if array {
        at += 1;
    }
    let path = parse_dotted_key(text, skip_toml_ws(text, at)).map(|(path, _)| path);
    (array, path)
}

/// `key = …` at the start of a line: the key's decoded path, and whether the
/// value is an inline table.
fn parse_key_value_start(text: &str) -> Option<(Vec<String>, bool)> {
    let bytes = text.as_bytes();
    let start = skip_toml_ws(text, 0);
    if start >= bytes.len() || matches!(bytes[start], b'#' | b'\r') {
        return None;
    }
    let (path, end) = parse_dotted_key(text, start)?;
    let eq = skip_toml_ws(text, end);
    if bytes.get(eq) != Some(&b'=') {
        return None;
    }
    let inline_table = bytes.get(skip_toml_ws(text, eq + 1)) == Some(&b'{');
    Some((path, inline_table))
}

fn skip_toml_ws(text: &str, mut at: usize) -> usize {
    let bytes = text.as_bytes();
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t') {
        at += 1;
    }
    at
}

/// A dotted key at `at`: bare parts, `"basic"` parts (escapes decoded) and
/// `'literal'` parts, joined by dots with optional spaces around them. The
/// decoded parts and the offset just past the key.
fn parse_dotted_key(text: &str, mut at: usize) -> Option<(Vec<String>, usize)> {
    let mut path = Vec::new();
    loop {
        let (part, end) = parse_key_part(text, at)?;
        path.push(part);
        let dot = skip_toml_ws(text, end);
        if text.as_bytes().get(dot) != Some(&b'.') {
            return Some((path, end));
        }
        at = skip_toml_ws(text, dot + 1);
    }
}

fn parse_key_part(text: &str, at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    match *bytes.get(at)? {
        b'"' => {
            let mut end = at + 1;
            while end < bytes.len() && bytes[end] != b'"' {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            if end >= bytes.len() {
                return None;
            }
            Some((decode_basic_string(&text[at + 1..end])?, end + 1))
        }
        b'\'' => {
            let close = at + 1 + text[at + 1..].find('\'')?;
            Some((text[at + 1..close].to_string(), close + 1))
        }
        _ => {
            let end = at
                + bytes[at..]
                    .iter()
                    .take_while(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(**byte, b'_' | b'-')
                    })
                    .count();
            (end > at).then(|| (text[at..end].to_string(), end))
        }
    }
}

/// The value of a TOML basic string's body, or `None` for an invalid escape.
fn decode_basic_string(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let escape = chars.next()?;
        let simple = match escape {
            'b' => Some('\u{8}'),
            't' => Some('\t'),
            'n' => Some('\n'),
            'f' => Some('\u{c}'),
            'r' => Some('\r'),
            'e' => Some('\u{1b}'),
            '"' => Some('"'),
            '\\' => Some('\\'),
            _ => None,
        };
        if let Some(decoded) = simple {
            out.push(decoded);
            continue;
        }
        let width = match escape {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => return None,
        };
        let hex: String = chars.by_ref().take(width).collect();
        if hex.len() != width || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
    }
    Some(out)
}

/// The offset of the first table or array-of-tables header that starts at or
/// after `from`, or the end of `content`. A test view of the statement scan.
#[cfg(test)]
fn find_next_table_header(content: &str, from: usize) -> usize {
    scan_toml_statements(content)
        .into_iter()
        .find(|statement| statement.kind != TomlStatementKind::Key && statement.range.start >= from)
        .map_or(content.len(), |statement| statement.range.start)
}

#[derive(Default)]
struct TomlLexState {
    multiline_string: Option<&'static str>,
    array_depth: usize,
    inline_table_depth: usize,
}

fn is_toml_table_header(line: &str) -> bool {
    static TOML_TABLE_HEADER: OnceLock<Regex> = OnceLock::new();
    TOML_TABLE_HEADER
        .get_or_init(|| {
            let key_part = r#"(?:[A-Za-z0-9_-]+|"(?:\\.|[^"\\])*"|'[^']*')"#;
            let dotted_key = format!(r#"{key_part}(?:[ \t]*\.[ \t]*{key_part})*"#);
            let table = format!(r#"\[[ \t]*{dotted_key}[ \t]*\]"#);
            let array_table = format!(r#"\[\[[ \t]*{dotted_key}[ \t]*\]\]"#);
            Regex::new(&format!(
                r#"^[ \t]*(?:{table}|{array_table})[ \t]*(?:#.*)?\r?$"#
            ))
            .expect("static TOML table-header regex must compile")
        })
        .is_match(line)
}

/// Track value constructs that may legally span lines so bracket-shaped string
/// content and nested arrays cannot be mistaken for sibling table headers.
fn scan_toml_line(line: &str, state: &mut TomlLexState) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(delimiter) = state.multiline_string {
            let Some(end) = find_multiline_string_end(bytes, i, delimiter) else {
                return;
            };
            i = end + delimiter.len();
            state.multiline_string = None;
            continue;
        }

        if bytes[i] == b'#' {
            return;
        }

        let multiline = if bytes[i..].starts_with(b"\"\"\"") {
            Some("\"\"\"")
        } else if bytes[i..].starts_with(b"'''") {
            Some("'''")
        } else {
            None
        };
        if let Some(delimiter) = multiline {
            state.multiline_string = Some(delimiter);
            i += delimiter.len();
            continue;
        }

        match bytes[i] {
            quote @ (b'\"' | b'\'') => {
                i = skip_single_line_string(bytes, i, quote);
                continue;
            }
            b'[' => state.array_depth += 1,
            b']' if state.array_depth > 0 => state.array_depth -= 1,
            b'{' => state.inline_table_depth += 1,
            b'}' if state.inline_table_depth > 0 => state.inline_table_depth -= 1,
            _ => {}
        }
        i += 1;
    }
}

fn find_multiline_string_end(line: &[u8], from: usize, delimiter: &'static str) -> Option<usize> {
    let delimiter_bytes = delimiter.as_bytes();
    let mut cursor = from;
    while cursor + delimiter_bytes.len() <= line.len() {
        let relative = line[cursor..]
            .windows(delimiter_bytes.len())
            .position(|window| window == delimiter_bytes)?;
        let end = cursor + relative;
        if delimiter != "\"\"\"" || !is_backslash_escaped(line, end) {
            return Some(end);
        }
        cursor = end + 1;
    }
    None
}

fn is_backslash_escaped(line: &[u8], index: usize) -> bool {
    let mut backslashes = 0;
    let mut cursor = index;
    while cursor > 0 && line[cursor - 1] == b'\\' {
        backslashes += 1;
        cursor -= 1;
    }
    backslashes % 2 == 1
}

fn skip_single_line_string(line: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < line.len() {
        if quote == b'\"' && line[i] == b'\\' {
            i += 2;
            continue;
        }
        if line[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    line.len()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// Monotonic per-process serial that makes every [`tmp_path`] directory unique.
    ///
    /// A wall-clock timestamp alone is NOT sufficient. `SystemTime::now()` has
    /// nanosecond resolution on Linux but is only updated at the system timer tick
    /// on Windows (~15.6 ms), so two of this module's tests — run concurrently in
    /// threads of ONE process, hence one pid — can observe the SAME `as_nanos()`
    /// value and land in the SAME directory. `create_dir_all` does not error on
    /// that, so the two tests silently share a directory and clobber each other's
    /// fixture files. The serial cannot collide by construction.
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn parses_jsonc_with_line_and_block_comments() {
        let text = r#"{
            // a line comment
            "a": 1, /* inline */
            "b": "keep // and /* */ inside string"
        }"#;
        let map = parse_json_object(text).expect("JSONC must parse");
        assert_eq!(map.get("a"), Some(&serde_json::json!(1)));
        assert_eq!(
            map.get("b"),
            Some(&serde_json::json!("keep // and /* */ inside string"))
        );
    }

    #[test]
    fn parses_jsonc_with_trailing_commas() {
        let map = parse_json_object("{ \"a\": [1, 2,], \"b\": 3, }").expect("trailing commas ok");
        assert_eq!(map.get("a"), Some(&serde_json::json!([1, 2])));
        assert_eq!(map.get("b"), Some(&serde_json::json!(3)));
    }

    #[test]
    fn truly_corrupt_text_is_unparseable() {
        assert!(parse_json_object("{ this is not json").is_none());
    }

    #[test]
    fn jsonc_preserves_escaped_quote_inside_string() {
        let map = parse_json_object(r#"{ "a": "he said \"hi\" // x" }"#).expect("parse");
        assert_eq!(
            map.get("a"),
            Some(&serde_json::json!("he said \"hi\" // x"))
        );
    }

    #[test]
    fn empty_text_parses_to_empty_map() {
        assert_eq!(parse_json_object("   \n"), Some(Map::new()));
    }

    #[test]
    fn to_upstream_json_renders_null_and_number() {
        let value = serde_json::json!({ "n": null, "x": 42, "arr": [1, 2] });
        let out = to_upstream_json(&value);
        assert!(out.contains("\"n\": null"));
        assert!(out.contains("\"x\": 42"));
    }

    #[test]
    fn upsert_nested_key_via_cst_handles_null_and_number_values() {
        let p = tmp_path("cst.json");
        fs::write(&p, "{\n  \"cfg\": {}\n}\n").unwrap();
        let value = serde_json::json!({ "n": null, "x": 7, "on": true, "name": "cg" });
        let action = upsert_nested_key_jsonc(&p, "cfg", "codegraph", &value, None).unwrap();
        assert_eq!(action, FileAction::Updated);
        let out = fs::read_to_string(&p).unwrap();
        assert!(out.contains("\"codegraph\""));
        assert!(out.contains("null"));
        assert!(out.contains('7'));
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn upsert_nested_key_via_cst_handles_backslash_and_control_chars() {
        let p = tmp_path("cst-backslash.json");
        fs::write(
            &p,
            "{\n  \"mcpServers\": { \"other\": { \"command\": \"foo\" } }\n}\n",
        )
        .unwrap();
        let win = "C:\\Users\\me\\proj\"q\ttab";
        let value = serde_json::json!({ "command": "codegraph", "args": ["--path", win] });
        upsert_nested_key_jsonc(&p, "mcpServers", "codegraph", &value, None).unwrap();
        let out = fs::read_to_string(&p).unwrap();
        let reparsed = parse_json_object(&out).expect("emitted JSONC must re-parse");
        assert_eq!(
            reparsed["mcpServers"]["codegraph"]["args"][1]
                .as_str()
                .unwrap(),
            win
        );
        assert!(reparsed["mcpServers"]["other"].is_object());
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn remove_nested_key_absent_is_not_found() {
        let p = tmp_path("absent.json");
        fs::write(&p, "{\n  \"other\": 1\n}\n").unwrap();
        let action = remove_nested_key_jsonc(&p, "mcpServers", "codegraph").unwrap();
        assert_eq!(action, FileAction::NotFound);
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn marked_section_created_then_updated_then_removed() {
        let p = tmp_path("AGENTS.md");
        let start = CODEGRAPH_SECTION_START;
        let end = CODEGRAPH_SECTION_END;

        let block_v1 = format!("{start}\nv1\n{end}");
        let created = replace_or_append_marked_section(&p, &block_v1, start, end).unwrap();
        assert_eq!(created, FileAction::Created);

        let unchanged = replace_or_append_marked_section(&p, &block_v1, start, end).unwrap();
        assert_eq!(unchanged, FileAction::Unchanged);

        let block_v2 = format!("{start}\nv2\n{end}");
        let updated = replace_or_append_marked_section(&p, &block_v2, start, end).unwrap();
        assert_eq!(updated, FileAction::Updated);
        assert!(fs::read_to_string(&p).unwrap().contains("v2"));

        let removed = remove_marked_section(&p, start, end);
        assert_eq!(removed, (FileAction::Removed, None));
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn managed_instructions_are_status_first_and_agent_neutral() {
        let text = CODEGRAPH_INSTRUCTIONS_BLOCK;
        assert!(text.contains("`codegraph_status`"));
        assert!(text.contains("`codegraph status . --json`"));
        assert!(text.contains("`codegraph_search`"));
        assert!(text.contains("`codegraph search \"<symbol>\" -p .`"));
        assert!(text.contains("`codegraph <command> --help`"));
        assert!(text.contains("caller/callee trail"));
        assert!(text.contains("do not create one unless the user asks"));
        assert!(!text.contains("deferred"));
        assert!(!text.contains("tool search"));
    }

    #[test]
    fn opencode_block_names_each_tool_the_way_opencode_lists_it() {
        let opencode = OPENCODE_INSTRUCTIONS_BLOCK.as_str();
        assert!(opencode.starts_with(&format!("{CODEGRAPH_SECTION_START}\n")));
        assert!(opencode.ends_with(&format!("\n{CODEGRAPH_SECTION_END}")));
        for tool in [
            "codegraph_status",
            "codegraph_explore",
            "codegraph_search",
            "codegraph_node",
        ] {
            assert!(
                opencode.contains(&format!("`codegraph_{tool}`")),
                "{tool} as OpenCode lists it"
            );
        }
        assert!(opencode.contains(
            "`codegraph_codegraph_explore` where other agents list `codegraph_explore`; if the server is registered under another key, that key replaces the first `codegraph_`."
        ));
        // The CLI lines read the same for every agent.
        for line in CODEGRAPH_INSTRUCTIONS_BLOCK
            .lines()
            .filter(|line| line.contains("`codegraph "))
        {
            assert!(opencode.lines().any(|own| own == line), "kept: {line}");
        }
        // The block every other agent writes is the one it always wrote.
        assert!(!CODEGRAPH_INSTRUCTIONS_BLOCK.contains("codegraph_codegraph_"));
    }

    #[test]
    fn the_plain_block_keeps_an_opencode_block_it_finds_and_replaces_any_other() {
        let file = ScratchFile::new("AGENTS.md");
        let opencode = OPENCODE_INSTRUCTIONS_BLOCK.as_str();
        let shared = crlf(&format!("# Team rules\n\n{opencode}\n"));
        fs::write(&file.path, &shared).unwrap();
        assert_eq!(
            upsert_instructions_entry(&file.path, CODEGRAPH_INSTRUCTIONS_BLOCK)
                .0
                .action,
            FileAction::Unchanged
        );
        assert_eq!(fs::read_to_string(&file.path).unwrap(), shared);
        assert_eq!(
            instructions_entry_action(&file.path, CODEGRAPH_INSTRUCTIONS_BLOCK),
            (FileAction::Unchanged, None)
        );

        fs::write(&file.path, format!("{LEGACY_BLOCK}\n")).unwrap();
        upsert_instructions_entry(&file.path, CODEGRAPH_INSTRUCTIONS_BLOCK);
        assert_eq!(
            fs::read_to_string(&file.path).unwrap(),
            format!("{CODEGRAPH_INSTRUCTIONS_BLOCK}\n")
        );
        upsert_instructions_entry(&file.path, opencode);
        assert_eq!(
            fs::read_to_string(&file.path).unwrap(),
            format!("{opencode}\n"),
            "OpenCode replaces the plain block with its own"
        );
    }

    #[test]
    fn instructions_entry_action_previews_without_writing() {
        let p = tmp_path("AGENTS-preview.md");
        let block = CODEGRAPH_INSTRUCTIONS_BLOCK;
        assert_eq!(
            instructions_entry_action(&p, block),
            (FileAction::Created, None)
        );
        assert!(!p.exists());

        fs::write(
            &p,
            format!("user content\n\n{CODEGRAPH_SECTION_START}\nold\n{CODEGRAPH_SECTION_END}\n"),
        )
        .unwrap();
        assert_eq!(
            instructions_entry_action(&p, block),
            (FileAction::Updated, None)
        );
        assert!(fs::read_to_string(&p).unwrap().contains("\nold\n"));

        upsert_instructions_entry(&p, block);
        assert_eq!(
            instructions_entry_action(&p, block),
            (FileAction::Unchanged, None)
        );
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn marked_section_appends_to_existing_body() {
        let p = tmp_path("doc.md");
        fs::write(&p, "existing user content\n").unwrap();
        let block = format!("{CODEGRAPH_SECTION_START}\nours\n{CODEGRAPH_SECTION_END}");
        let action = replace_or_append_marked_section(
            &p,
            &block,
            CODEGRAPH_SECTION_START,
            CODEGRAPH_SECTION_END,
        )
        .unwrap();
        assert_eq!(action, FileAction::Updated);
        let out = fs::read_to_string(&p).unwrap();
        assert!(out.contains("existing user content"));
        assert!(out.contains("ours"));
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn remove_marked_section_kept_when_missing_file() {
        let p = tmp_path("nope.md");
        assert_eq!(
            remove_marked_section(&p, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END),
            (FileAction::Kept, None)
        );
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn remove_marked_section_not_found_when_no_markers() {
        let p = tmp_path("plain.md");
        fs::write(&p, "no markers here\n").unwrap();
        assert_eq!(
            remove_marked_section(&p, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END),
            (FileAction::NotFound, None)
        );
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn remove_codegraph_from_mcp_servers_variants() {
        let mut absent = Map::new();
        assert!(!remove_codegraph_from_mcp_servers(&mut absent));

        let mut no_key: Map<String, Value> =
            serde_json::from_str("{ \"mcpServers\": { \"other\": { \"command\": \"x\" } } }")
                .unwrap();
        assert!(!remove_codegraph_from_mcp_servers(&mut no_key));

        let mut only_cg: Map<String, Value> =
            serde_json::from_str("{ \"mcpServers\": { \"codegraph\": {} } }").unwrap();
        assert!(remove_codegraph_from_mcp_servers(&mut only_cg));
        assert!(
            only_cg.get("mcpServers").is_none(),
            "emptied wrapper pruned"
        );

        let mut with_sibling: Map<String, Value> =
            serde_json::from_str("{ \"mcpServers\": { \"codegraph\": {}, \"other\": {} } }")
                .unwrap();
        assert!(remove_codegraph_from_mcp_servers(&mut with_sibling));
        assert!(with_sibling["mcpServers"].get("other").is_some());
    }

    #[test]
    fn toml_table_insert_replace_unchanged_remove() {
        let block = build_toml_table(
            "mcp_servers.codegraph",
            &[
                ("command", TomlValue::Str("codegraph")),
                ("args", TomlValue::Array(vec!["serve", "--mcp"])),
            ],
        );
        assert!(block.contains("[mcp_servers.codegraph]"));
        assert!(block.contains("command = \"codegraph\""));
        assert!(block.contains("args = [\"serve\", \"--mcp\"]"));

        let (inserted, kind) = upsert_toml_table("", "mcp_servers.codegraph", &block);
        assert_eq!(kind, TomlUpsert::Inserted);
        assert!(inserted.contains("[mcp_servers.codegraph]"));

        let (unchanged, kind) = upsert_toml_table(&inserted, "mcp_servers.codegraph", &block);
        assert_eq!(kind, TomlUpsert::Unchanged);
        assert_eq!(unchanged, inserted);

        let stale = "[mcp_servers.codegraph]\ncommand = \"old\"\n\n[other]\nx = 1\n";
        let (replaced, kind) = upsert_toml_table(stale, "mcp_servers.codegraph", &block);
        assert_eq!(kind, TomlUpsert::Replaced);
        assert!(replaced.contains("command = \"codegraph\""));
        assert!(replaced.contains("[other]"));

        let (removed, did_remove) = remove_toml_table(&replaced, "mcp_servers.codegraph");
        assert!(did_remove);
        assert!(!removed.contains("[mcp_servers.codegraph]"));
        assert!(removed.contains("[other]"));

        let (unchanged_remove, did_remove) =
            remove_toml_table("[other]\nx = 1\n", "mcp_servers.codegraph");
        assert!(!did_remove);
        assert!(unchanged_remove.contains("[other]"));
    }

    #[test]
    fn toml_upsert_replaces_indented_header_with_canonical_header() {
        let content = concat!(
            "# fixture — valid TOML\n",
            "[[user.tools]]\n",
            "name = \"keep\"\n",
            "\n",
            "  [mcp_servers.codegraph]\n",
            "  command = \"old\"\n",
        );
        let block = concat!(
            "[mcp_servers.codegraph]\n",
            "command = \"codegraph\"\n",
            "args = [\"serve\", \"--mcp\"]",
        );
        toml::from_str::<toml::Value>(content).expect("fixture must be valid TOML");

        let (updated, action) = upsert_toml_table(content, "mcp_servers.codegraph", block);

        toml::from_str::<toml::Value>(&updated)
            .expect("install replacement must not create a duplicate TOML table");
        assert_eq!(action, TomlUpsert::Replaced);
        assert_eq!(updated.matches("[mcp_servers.codegraph]").count(), 1);
        assert!(
            updated
                .lines()
                .any(|line| line == "[mcp_servers.codegraph]")
        );
        assert!(
            !updated
                .lines()
                .any(|line| line == "  [mcp_servers.codegraph]")
        );
        assert!(updated.contains("name = \"keep\""));
    }

    #[test]
    fn toml_remove_removes_indented_header() {
        let content = concat!(
            "[[user.tools]]\n",
            "name = \"keep\"\n",
            "\n",
            "  [mcp_servers.codegraph]\n",
            "  command = \"old\"\n",
        );

        let (updated, removed) = remove_toml_table(content, "mcp_servers.codegraph");

        assert!(removed);
        assert!(!updated.contains("[mcp_servers.codegraph]"));
        assert!(updated.contains("name = \"keep\""));
        toml::from_str::<toml::Value>(&updated).expect("uninstall result must be valid TOML");
    }

    #[test]
    fn toml_upsert_replaces_tab_indented_header() {
        let content = "[user]\nname = \"keep\"\n\n\t[mcp_servers.codegraph]\ncommand = \"old\"\n";
        let block = "[mcp_servers.codegraph]\ncommand = \"codegraph\"";

        let (updated, action) = upsert_toml_table(content, "mcp_servers.codegraph", block);

        assert_eq!(action, TomlUpsert::Replaced);
        assert_eq!(updated.matches("[mcp_servers.codegraph]").count(), 1);
        assert!(
            updated
                .lines()
                .any(|line| line == "[mcp_servers.codegraph]")
        );
        toml::from_str::<toml::Value>(&updated).expect("updated TOML must stay valid");
    }

    #[test]
    fn toml_upsert_still_replaces_column_zero_header() {
        let content = "[mcp_servers.codegraph]\ncommand = \"old\"\n";
        let block = "[mcp_servers.codegraph]\ncommand = \"codegraph\"";

        let (updated, action) = upsert_toml_table(content, "mcp_servers.codegraph", block);

        assert_eq!(action, TomlUpsert::Replaced);
        assert_eq!(updated, format!("{block}\n"));
    }

    #[test]
    fn toml_string_escaping_quotes_and_backslashes() {
        let block = build_toml_table("h", &[("path", TomlValue::Str("C:\\a\\\"b\""))]);
        assert!(block.contains("\\\\"));
        assert!(block.contains("\\\""));
    }

    #[test]
    fn toml_remove_preserves_trailing_array_of_tables() {
        let trailing = "[[mcp_servers.other.env]]\nname = \"KEEP_ME\"\nvalue = \"critical\"\n";
        let content = format!("[mcp_servers.codegraph]\ncommand = \"codegraph\"\n\n{trailing}");

        let (removed, did_remove) = remove_toml_table(&content, "mcp_servers.codegraph");

        assert!(did_remove);
        assert_eq!(removed, trailing);
    }

    #[test]
    fn toml_upsert_preserves_trailing_array_of_tables() {
        let trailing = "[[mcp_servers.other.env]]\nname = \"KEEP_ME\"\n";
        let content = format!("[mcp_servers.codegraph]\ncommand = \"old\"\n\n{trailing}");
        let block = "[mcp_servers.codegraph]\ncommand = \"codegraph\"";

        let (replaced, kind) = upsert_toml_table(&content, "mcp_servers.codegraph", block);

        assert_eq!(kind, TomlUpsert::Replaced);
        assert!(replaced.contains(trailing));
    }

    #[test]
    fn toml_header_shape_inside_multiline_string_is_not_a_boundary() {
        let content = "[a]\ns = \"\"\"\n[not_a_header]\n\"\"\"\n[real]\nx = 1\n";

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[real]").unwrap()
        );
    }

    #[test]
    fn toml_header_shape_inside_multiline_array_is_not_a_boundary() {
        let content = "[a]\nvalues = [\n[nested]\n]\n[real]\nx = 1\n";

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[real]").unwrap()
        );
    }

    #[test]
    fn toml_header_with_trailing_comment_is_a_boundary() {
        let content = "[a]\nx = 1\n[foo] # comment\ny = 2\n";

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[foo]").unwrap()
        );
    }

    #[test]
    fn toml_quoted_key_headers_are_boundaries() {
        for header in ["[\"weird.key\"]", "['literal']"] {
            let content = format!("[a]\nx = 1\n{header}\ny = 2\n");

            assert_eq!(
                find_next_table_header(&content, "[a]".len()),
                content.find(header).unwrap(),
                "failed to recognize {header}"
            );
        }
    }

    #[test]
    fn toml_remove_preserves_plain_sibling_table() {
        let sibling = "[mcp_servers.other]\ncommand = \"other\"\n";
        let content = format!("[mcp_servers.codegraph]\ncommand = \"codegraph\"\n\n{sibling}");

        let (removed, did_remove) = remove_toml_table(&content, "mcp_servers.codegraph");

        assert!(did_remove);
        assert_eq!(removed, sibling);
    }

    #[test]
    fn toml_remove_preserves_crlf_array_of_tables_byte_for_byte() {
        let trailing = "[[mcp_servers.other.env]]\r\nname = \"KEEP_ME\"\r\n";
        let content =
            format!("[mcp_servers.codegraph]\r\ncommand = \"codegraph\"\r\n\r\n{trailing}");

        let (removed, did_remove) = remove_toml_table(&content, "mcp_servers.codegraph");

        assert!(did_remove);
        assert_eq!(removed, trailing);
    }

    #[test]
    fn toml_header_shape_inside_multiline_inline_table_is_not_a_boundary() {
        let content = concat!(
            "[a]\n",
            "x = { a = 1,\n",
            "[not_a_header]\n",
            "  b = \"[not_a_header]\" }\n",
            "[real]\n",
            "x = 1\n",
        );

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[real]").unwrap()
        );
    }

    #[test]
    fn toml_odd_backslash_escaped_multiline_delimiter_stays_open() {
        let content = r#"[a]
s = """text \""" still inside
[fake]
still inside"""
[real]
x = 1
"#;

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[real]").unwrap()
        );
    }

    #[test]
    fn toml_non_ascii_content_is_char_boundary_safe() {
        let trailing = "[[mcp_servers.other.env]]\nname = \"KEEP_ME\"\n";
        let content = format!("[mcp_servers.codegraph]\nname = \"配置项 🎯\"\n\n{trailing}");

        let (removed, did_remove) =
            std::panic::catch_unwind(|| remove_toml_table(&content, "mcp_servers.codegraph"))
                .expect("non-ASCII TOML must not panic");

        assert!(did_remove);
        assert_eq!(removed, trailing);
    }

    #[test]
    fn toml_even_backslashes_allow_multiline_delimiter_to_close() {
        let content = r#"[a]
s = """text \\"""
[real]
x = 1
"#;

        assert_eq!(
            find_next_table_header(content, "[a]".len()),
            content.find("[real]").unwrap()
        );
    }

    fn assert_decoy_upsert_preserves_user_data(content: &str) {
        toml::from_str::<toml::Value>(content).expect("test fixture must be valid TOML");
        let block = concat!(
            "[mcp_servers.codegraph]\n",
            "command = \"codegraph\"\n",
            "args = [\"serve\", \"--mcp\"]",
        );

        let (updated, action) = upsert_toml_table(content, "mcp_servers.codegraph", block);

        if !updated.contains("important-user-tool") {
            let validity = match toml::from_str::<toml::Value>(&updated) {
                Ok(_) => "resulting TOML unexpectedly remains valid".to_string(),
                Err(error) => format!("resulting TOML is invalid: {error}"),
            };
            panic!(
                "upsert silently removed trailing user data: input={} bytes, output={} bytes; {validity}\n{updated}",
                content.len(),
                updated.len(),
            );
        }

        assert_eq!(action, TomlUpsert::Inserted);
        assert!(updated.starts_with(content.trim_end()));
        toml::from_str::<toml::Value>(&updated).expect("updated config must remain valid TOML");
    }

    #[test]
    fn toml_upsert_ignores_column_zero_header_decoy_in_basic_multiline_string() {
        let content = r#"model = "gpt-5"

[settings]
instructions = """
To wire up codegraph, add this to your config:

[mcp_servers.codegraph]
command = "codegraph"
args = ["serve", "--mcp"]
"""

[[mcp_servers.other.tools]]
name = "important-user-tool"
token = "keep-this"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_ignores_column_zero_header_decoy_in_literal_multiline_string() {
        let content = r#"model = "gpt-5"

[settings]
instructions = '''
To wire up codegraph, add this to your config:

[mcp_servers.codegraph]
command = "codegraph"
args = ["serve", "--mcp"]
'''

[[mcp_servers.other.tools]]
name = "important-user-tool"
token = "keep-this"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_ignores_header_decoy_closed_on_same_content_line() {
        let content = r#"model = "gpt-5"

[settings]
instructions = """
To wire up codegraph, add this to your config:
[mcp_servers.codegraph]"""

[[mcp_servers.other.tools]]
name = "important-user-tool"
token = "keep-this"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_still_ignores_indented_header_decoy() {
        let content = r#"[settings]
instructions = """
    [mcp_servers.codegraph]
"""

[[mcp_servers.other.tools]]
name = "important-user-tool"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_still_ignores_header_decoy_in_comment() {
        let content = r#"[settings]
# [mcp_servers.codegraph]
enabled = true

[[mcp_servers.other.tools]]
name = "important-user-tool"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_still_ignores_header_decoy_as_quoted_array_element() {
        let content = r#"[settings]
examples = [
    "[mcp_servers.codegraph]",
]

[[mcp_servers.other.tools]]
name = "important-user-tool"
"#;

        assert_decoy_upsert_preserves_user_data(content);
    }

    #[test]
    fn toml_upsert_still_uses_real_header_before_multiline_decoy() {
        let content = r#"[mcp_servers.codegraph]
command = "old"

[settings]
instructions = """
[mcp_servers.codegraph]
"""

[[mcp_servers.other.tools]]
name = "important-user-tool"
"#;
        let block = "[mcp_servers.codegraph]\ncommand = \"codegraph\"";

        let (updated, action) = upsert_toml_table(content, "mcp_servers.codegraph", block);

        assert_eq!(action, TomlUpsert::Replaced);
        assert!(updated.contains("important-user-tool"));
        assert!(updated.contains("instructions = \"\"\"\n[mcp_servers.codegraph]\n\"\"\""));
        let parsed = toml::from_str::<toml::Value>(&updated).expect("updated TOML must stay valid");
        assert_eq!(
            parsed["mcp_servers"]["codegraph"]["command"].as_str(),
            Some("codegraph")
        );
    }

    #[test]
    fn read_outcome_missing_parsed_unparseable() {
        let dir = std::env::temp_dir().join(format!(
            "cg-shared-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let missing = dir.join("missing.json");
        assert!(matches!(read_config_file(&missing), ConfigRead::Missing));

        let jsonc = dir.join("config.jsonc");
        fs::write(&jsonc, "{\n  // c\n  \"x\": 1,\n}\n").unwrap();
        match read_config_file(&jsonc) {
            ConfigRead::Parsed(map) => assert_eq!(map.get("x"), Some(&serde_json::json!(1))),
            other => panic!("expected Parsed, got {:?}", std::mem::discriminant(&other)),
        }

        let corrupt = dir.join("corrupt.json");
        let raw = "{ broken not json";
        fs::write(&corrupt, raw).unwrap();
        assert!(matches!(
            read_config_file(&corrupt),
            ConfigRead::Unparseable
        ));
        assert_eq!(
            fs::read_to_string(&corrupt).unwrap(),
            raw,
            "unparseable file must be left byte-for-byte unchanged"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Reading a config is read-only (upstream #1870): every target's
    /// `detect()` reads its agent's config on every run, and `install
    /// --refresh` skips unconfigured agents on that answer, so a read must not
    /// leave a `.backup` beside a config codegraph never touches. A backup is
    /// made where a config is about to be replaced, or before a write path
    /// skips one it cannot parse.
    #[test]
    fn reading_an_unparseable_config_leaves_no_backup() {
        let config = tmp_path("mcp_config.json");
        let backup = config.with_extension("backup");
        fs::write(&config, "{ broken").unwrap();

        assert!(read_json_file(&config).is_empty());
        assert!(!backup.exists(), "a read is not a write");

        assert!(matches!(read_config_file(&config), ConfigRead::Unparseable));
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{ broken");
        fs::remove_file(&backup).unwrap();

        let mut data = Map::new();
        data.insert("k".to_string(), Value::from(1));
        write_json_file(&config, &data).unwrap();
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{ broken");

        fs::remove_file(&backup).unwrap();
        write_json_file(&config, &data).unwrap();
        assert!(!backup.exists(), "a parseable config needs no backup");
        let _ = fs::remove_dir_all(config.parent().unwrap());
    }

    /// A config that is there but can't be read as UTF-8 text is not a
    /// missing one: a write path neither replaces it nor backs it up, and a
    /// read-only caller still sees `{}`.
    #[test]
    fn a_config_that_is_not_utf8_is_neither_replaced_nor_backed_up() {
        let config = tmp_path("settings.json");
        let backup = config.with_extension("backup");
        let bytes: &[u8] = b"{\n  \"theme\": \"Caf\xe9\"\n}\n";
        fs::write(&config, bytes).unwrap();

        assert!(read_json_file(&config).is_empty());
        assert!(
            !matches!(read_config_file(&config), ConfigRead::Missing),
            "a file that is there is not missing"
        );
        let mut data = Map::new();
        data.insert("k".to_string(), Value::from(1));
        assert!(write_json_file(&config, &data).is_err());
        assert_eq!(fs::read(&config).unwrap(), bytes);
        assert!(!backup.exists(), "no backup of a file left as it is");
        let _ = fs::remove_dir_all(config.parent().unwrap());
    }

    fn tmp_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cg-jsonc-{}-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn upsert_preserves_comments_and_key_order() {
        let p = tmp_path("opencode.json");
        let original = "{\n  // lead comment\n  \"$schema\": \"https://x\",\n  \"theme\": \"dark\", // trailing\n  \"mcp\": {\n    \"existing\": { \"enabled\": true }\n  },\n  \"zzz\": \"last\"\n}\n";
        fs::write(&p, original).unwrap();
        let value = serde_json::json!({"type": "local", "enabled": true});
        let action =
            upsert_nested_key_jsonc(&p, "mcp", "codegraph", &value, Some("https://x")).unwrap();
        assert_eq!(action, FileAction::Updated);
        let out = fs::read_to_string(&p).unwrap();
        assert!(out.contains("// lead comment"), "lead comment preserved");
        assert!(out.contains("// trailing"), "trailing comment preserved");
        assert!(out.contains("\"existing\""), "sibling preserved");
        assert!(out.contains("\"codegraph\""), "codegraph inserted");
        let theme_at = out.find("\"theme\"").unwrap();
        let zzz_at = out.find("\"zzz\"").unwrap();
        assert!(theme_at < zzz_at, "original key order preserved");
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn upsert_is_idempotent() {
        let p = tmp_path("conf.json");
        fs::write(&p, "{\n  // keep\n  \"mcpServers\": {}\n}\n").unwrap();
        let value = serde_json::json!({"command": "codegraph"});
        let first = upsert_nested_key_jsonc(&p, "mcpServers", "codegraph", &value, None).unwrap();
        assert_eq!(first, FileAction::Updated);
        let after_first = fs::read_to_string(&p).unwrap();
        let second = upsert_nested_key_jsonc(&p, "mcpServers", "codegraph", &value, None).unwrap();
        assert_eq!(second, FileAction::Unchanged);
        assert_eq!(
            fs::read_to_string(&p).unwrap(),
            after_first,
            "no churn on re-run"
        );
        assert!(after_first.contains("// keep"));
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn remove_preserves_comments() {
        let p = tmp_path("conf.json");
        fs::write(
            &p,
            "{\n  // keep me\n  \"mcpServers\": {\n    \"other\": 1,\n    \"codegraph\": { \"x\": 1 }\n  }\n}\n",
        )
        .unwrap();
        let action = remove_nested_key_jsonc(&p, "mcpServers", "codegraph").unwrap();
        assert_eq!(action, FileAction::Removed);
        let out = fs::read_to_string(&p).unwrap();
        assert!(out.contains("// keep me"), "comment preserved on remove");
        assert!(out.contains("\"other\""), "sibling preserved");
        assert!(!out.contains("\"codegraph\""), "codegraph removed");
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    // --- The instructions section keeps everything outside its markers ---
    //
    // The section was found by pairing the FIRST start marker with the FIRST
    // end marker anywhere in the file, so a stray start marker above the real
    // section (half of an older section deleted by hand, or the marker quoted
    // in the user's notes) made install and refresh replace everything
    // between the two, and a lone end marker made every run append another
    // section.

    /// A section an older release wrote.
    const LEGACY_BLOCK: &str = concat!(
        "<!-- CODEGRAPH_START -->\n",
        "## CodeGraph\n",
        "\n",
        "Prefer `codegraph_search` / `codegraph_callers` over grep.\n",
        "<!-- CODEGRAPH_END -->",
    );
    /// A maintained guidance file, with text below the section too.
    const NOTES: &str = concat!(
        "# Global agent guidance\n",
        "\n",
        "## Toolset inventory\n",
        "- ripgrep, fd, jq\n",
        "\n",
        "## Commit policy\n",
        "- conventional commits",
    );
    const MORE: &str = "## Runtime notes\n\n- prefer the sandbox";
    const BOM: &str = "\u{feff}";

    /// What is left of an older section whose end marker was deleted by hand.
    fn stray_start() -> String {
        format!("{CODEGRAPH_SECTION_START}\n## CodeGraph\n\n")
    }

    fn crlf(text: &str) -> String {
        text.replace('\n', "\r\n")
    }

    /// A file path in a fresh temp directory that is removed on drop, a
    /// failing assertion included.
    struct ScratchFile {
        dir: std::path::PathBuf,
        path: std::path::PathBuf,
    }

    impl ScratchFile {
        fn new(name: &str) -> Self {
            let path = tmp_path(name);
            let dir = path.parent().unwrap().to_path_buf();
            Self { dir, path }
        }
    }

    impl Drop for ScratchFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn upsert_marked(path: &Path, content: &str) -> (FileAction, String) {
        fs::write(path, content).unwrap();
        upsert_marked_again(path)
    }

    fn upsert_marked_again(path: &Path) -> (FileAction, String) {
        let action = replace_or_append_marked_section(
            path,
            CODEGRAPH_INSTRUCTIONS_BLOCK,
            CODEGRAPH_SECTION_START,
            CODEGRAPH_SECTION_END,
        )
        .unwrap();
        (action, fs::read_to_string(path).unwrap())
    }

    fn remove_marked(path: &Path, content: &str) -> (FileAction, Option<String>) {
        fs::write(path, content).unwrap();
        let (action, note) =
            remove_marked_section(path, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END);
        assert_eq!(note, None);
        (action, fs::read_to_string(path).ok())
    }

    #[test]
    fn a_stray_start_marker_on_the_first_line_keeps_the_text_below_it() {
        let file = ScratchFile::new("AGENTS.md");
        let stray = stray_start();
        let (action, after) =
            upsert_marked(&file.path, &format!("{stray}{NOTES}\n\n{LEGACY_BLOCK}\n"));
        assert_eq!(
            after,
            format!("{stray}{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n")
        );
        assert_eq!(action, FileAction::Updated);
        assert_eq!(
            upsert_marked_again(&file.path),
            (FileAction::Unchanged, after)
        );
    }

    #[test]
    fn a_stray_start_marker_with_no_section_after_it_gets_one_appended_and_keeps_its_text() {
        let file = ScratchFile::new("AGENTS.md");
        let content = format!(
            "{NOTES}\n\n{}old text, end marker deleted\n\n{MORE}\n",
            stray_start()
        );
        let (action, after) = upsert_marked(&file.path, &content);
        assert_eq!(
            after,
            format!("{content}\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n")
        );
        assert_eq!(action, FileAction::Updated);
        assert_eq!(
            upsert_marked_again(&file.path),
            (FileAction::Unchanged, after),
            "the next run keeps the text below the stray marker"
        );
    }

    #[test]
    fn a_marker_quoted_in_a_sentence_is_the_users_text_not_a_section_edge() {
        let file = ScratchFile::new("AGENTS.md");
        let prose = format!("Keep your own notes above the {CODEGRAPH_SECTION_START} line.\n\n");
        let (_, after) = upsert_marked(&file.path, &format!("{prose}{NOTES}\n\n{LEGACY_BLOCK}\n"));
        assert_eq!(
            after,
            format!("{prose}{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n")
        );
    }

    #[test]
    fn a_lone_end_marker_no_longer_makes_every_install_append_another_section() {
        let file = ScratchFile::new("AGENTS.md");
        let content = format!(
            "{NOTES}\n\nold text, start marker deleted\n{CODEGRAPH_SECTION_END}\n\n{MORE}\n"
        );
        let (_, first) = upsert_marked(&file.path, &content);
        assert_eq!(
            first,
            format!("{content}\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n")
        );
        let (action, second) = upsert_marked_again(&file.path);
        assert_eq!(
            second.matches(CODEGRAPH_SECTION_START).count(),
            1,
            "one section after two installs:\n{second}"
        );
        assert_eq!((action, second), (FileAction::Unchanged, first));
    }

    #[test]
    fn two_sections_keep_the_first_drop_the_duplicate_and_keep_the_text_between() {
        let file = ScratchFile::new("AGENTS.md");
        let (action, after) = upsert_marked(
            &file.path,
            &format!("{NOTES}\n\n{LEGACY_BLOCK}\n\n{MORE}\n\n{LEGACY_BLOCK}\n"),
        );
        assert_eq!(
            after,
            format!("{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n\n{MORE}\n")
        );
        assert_eq!(action, FileAction::Updated);
        assert_eq!(
            upsert_marked_again(&file.path),
            (FileAction::Unchanged, after)
        );
    }

    #[test]
    fn a_crlf_file_stays_crlf_and_a_current_crlf_section_is_unchanged() {
        let file = ScratchFile::new("AGENTS.md");
        let (action, after) = upsert_marked(
            &file.path,
            &crlf(&format!("{NOTES}\n\n{LEGACY_BLOCK}\n\n{MORE}\n")),
        );
        assert_eq!(
            after,
            crlf(&format!(
                "{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n\n{MORE}\n"
            ))
        );
        assert_eq!(action, FileAction::Updated);
        assert_eq!(
            upsert_marked_again(&file.path),
            (FileAction::Unchanged, after)
        );

        let current = crlf(&format!("{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}\n"));
        assert_eq!(
            upsert_marked(&file.path, &current),
            (FileAction::Unchanged, current.clone())
        );
    }

    #[test]
    fn a_file_without_a_final_newline_keeps_that_shape() {
        let file = ScratchFile::new("AGENTS.md");
        let (_, after) = upsert_marked(&file.path, &format!("{NOTES}\n\n{LEGACY_BLOCK}"));
        assert_eq!(after, format!("{NOTES}\n\n{CODEGRAPH_INSTRUCTIONS_BLOCK}"));
    }

    #[test]
    fn appending_keeps_every_existing_byte_and_only_adds_line_breaks() {
        let file = ScratchFile::new("AGENTS.md");
        let block = CODEGRAPH_INSTRUCTIONS_BLOCK;
        for (input, expected) in [
            (NOTES.to_string(), format!("{NOTES}\n\n{block}\n")),
            (format!("{NOTES}\n"), format!("{NOTES}\n\n{block}\n")),
            (format!("{NOTES}\n\n\n"), format!("{NOTES}\n\n\n{block}\n")),
            (
                crlf(&format!("{NOTES}\n")),
                crlf(&format!("{NOTES}\n\n{block}\n")),
            ),
        ] {
            assert_eq!(
                upsert_marked(&file.path, &input).1,
                expected,
                "appending to {input:?}"
            );
        }
    }

    #[test]
    fn a_byte_order_mark_survives() {
        let file = ScratchFile::new("AGENTS.md");
        let block = CODEGRAPH_INSTRUCTIONS_BLOCK;
        assert_eq!(
            upsert_marked(&file.path, &format!("{BOM}{NOTES}\n\n{LEGACY_BLOCK}\n")).1,
            format!("{BOM}{NOTES}\n\n{block}\n")
        );
        assert_eq!(
            upsert_marked(&file.path, &format!("{BOM}{LEGACY_BLOCK}\n\n{NOTES}\n")).1,
            format!("{BOM}{block}\n\n{NOTES}\n")
        );
    }

    #[test]
    fn uninstall_removes_only_the_section_never_the_text_after_a_stray_start_marker() {
        let file = ScratchFile::new("AGENTS.md");
        let stray = stray_start();
        let (action, after) = remove_marked(
            &file.path,
            &format!("{stray}{NOTES}\n\n{LEGACY_BLOCK}\n\n{MORE}\n"),
        );
        assert_eq!(after, Some(format!("{stray}{NOTES}\n\n{MORE}\n")));
        assert_eq!(action, FileAction::Removed);
    }

    #[test]
    fn uninstall_removes_every_section_keeps_crlf_and_leaves_stray_markers_alone() {
        let file = ScratchFile::new("AGENTS.md");
        let (_, after) = remove_marked(
            &file.path,
            &crlf(&format!(
                "{NOTES}\n\n{LEGACY_BLOCK}\n\n{MORE}\n\n{LEGACY_BLOCK}\n"
            )),
        );
        assert_eq!(after, Some(crlf(&format!("{NOTES}\n\n{MORE}\n"))));

        let strays =
            format!("{NOTES}\n{CODEGRAPH_SECTION_START}\n{MORE}\n{CODEGRAPH_SECTION_END}x\n");
        assert_eq!(
            remove_marked(&file.path, &strays),
            (FileAction::NotFound, Some(strays.clone()))
        );
        // A file that held nothing but the section is deleted, as before.
        assert_eq!(
            remove_marked(&file.path, &format!("{LEGACY_BLOCK}\n")),
            (FileAction::Removed, None)
        );
    }

    #[test]
    fn the_preview_reads_sections_the_way_the_install_writes_them() {
        let file = ScratchFile::new("AGENTS.md");
        let block = CODEGRAPH_INSTRUCTIONS_BLOCK;
        fs::write(&file.path, crlf(&format!("{NOTES}\n\n{block}\n"))).unwrap();
        assert_eq!(
            instructions_entry_action(&file.path, block),
            (FileAction::Unchanged, None)
        );
        fs::write(&file.path, format!("{}{NOTES}\n\n{block}\n", stray_start())).unwrap();
        assert_eq!(
            instructions_entry_action(&file.path, block),
            (FileAction::Unchanged, None)
        );
        fs::write(
            &file.path,
            format!("{NOTES}\n\n{block}\n\n{MORE}\n\n{LEGACY_BLOCK}\n"),
        )
        .unwrap();
        assert_eq!(
            instructions_entry_action(&file.path, block),
            (FileAction::Updated, None),
            "a duplicate section is still to be removed"
        );
    }

    // --- A file that can't be read as UTF-8 text is never replaced ---
    //
    // A file that failed to read as UTF-8 was taken for a missing one, and the
    // section was written in its place.

    /// Notes in Latin-1 (`ü` is one byte) and in UTF-16LE with a byte-order mark.
    fn not_utf8_files() -> [Vec<u8>; 2] {
        let utf16 = [0xff, 0xfe]
            .into_iter()
            .chain(
                "# Notes\r\n\r\nKeep this.\r\n"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes),
            )
            .collect();
        [b"# Notizen f\xfcr mich\n".to_vec(), utf16]
    }

    #[test]
    fn a_file_that_is_not_utf8_is_skipped_and_left_byte_for_byte() {
        let file = ScratchFile::new("CLAUDE.md");
        for bytes in not_utf8_files() {
            fs::write(&file.path, &bytes).unwrap();
            let action = replace_or_append_marked_section(
                &file.path,
                CODEGRAPH_INSTRUCTIONS_BLOCK,
                CODEGRAPH_SECTION_START,
                CODEGRAPH_SECTION_END,
            )
            .unwrap();
            assert_eq!(action, FileAction::Skipped, "{bytes:?}");
            assert_eq!(fs::read(&file.path).unwrap(), bytes);
        }
    }

    #[test]
    fn install_preview_and_uninstall_leave_a_file_they_cannot_read_alone_and_say_why() {
        let file = ScratchFile::new("AGENTS.md");
        let block = CODEGRAPH_INSTRUCTIONS_BLOCK;
        let not_utf8 = format!(
            "{} is not UTF-8 text, so CodeGraph left it unchanged. Save it as UTF-8, then run this again.",
            file.path.display()
        );
        let skipped = (FileAction::Skipped, Some(not_utf8));
        for bytes in not_utf8_files() {
            fs::write(&file.path, &bytes).unwrap();
            let (write, note) = upsert_instructions_entry(&file.path, block);
            assert_eq!((write.action, note), skipped);
            assert_eq!(instructions_entry_action(&file.path, block), skipped);
            assert_eq!(
                remove_marked_section(&file.path, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END),
                skipped
            );
            assert_eq!(fs::read(&file.path).unwrap(), bytes);
        }

        // Only a path with nothing at it is created: a directory there is not.
        fs::remove_file(&file.path).unwrap();
        fs::create_dir(&file.path).unwrap();
        let cannot_read = format!("{} can't be read (", file.path.display());
        let (write, note) = upsert_instructions_entry(&file.path, block);
        assert_eq!(write.action, FileAction::Skipped);
        let note = note.expect("a note");
        assert!(note.starts_with(&cannot_read), "{note}");
        assert!(
            note.ends_with("), so CodeGraph left it unchanged. Fix that, then run this again."),
            "{note}"
        );
        assert_eq!(
            instructions_entry_action(&file.path, block).0,
            FileAction::Skipped
        );
        assert_eq!(
            remove_marked_section(&file.path, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END).0,
            FileAction::Skipped
        );
        assert!(file.path.is_dir());
    }

    // --- The Codex table is found however config.toml writes it ---
    //
    // The header search matched `[mcp_servers.codegraph]` literally, so a
    // header with spaces inside the brackets or around the dot, a quoted or
    // escaped key, a sub-table, or a definition written with dotted keys or as
    // an inline table went unseen: install appended a second table, a table
    // defined twice is invalid TOML, and Codex then loaded none of its config.

    const CODEX_HEADER: &str = "mcp_servers.codegraph";
    const OLD_BODY: &str = "command = \"codegraph\"\nargs = [\"serve\"]";
    const TOP: &str = "model = \"o3\"";
    const OTHER_SERVER: &str = "[mcp_servers.other]\ncommand = \"other-server\"";

    fn codex_block() -> String {
        build_toml_table(
            CODEX_HEADER,
            &[
                ("command", TomlValue::Str("codegraph")),
                ("args", TomlValue::Array(vec!["serve", "--mcp"])),
            ],
        )
    }

    fn parse_toml(content: &str) -> Result<toml::Table, String> {
        toml::from_str::<toml::Table>(content).map_err(|error| error.to_string())
    }

    #[test]
    fn a_table_header_written_any_valid_way_is_replaced_in_place_once_and_removed() {
        let block = codex_block();
        let forms: [(&str, &str, &str); 8] = [
            (
                "indented with spaces",
                "  [mcp_servers.codegraph]",
                "    command = \"codegraph\"\n    args = [\"serve\"]",
            ),
            ("indented with a tab", "\t[mcp_servers.codegraph]", OLD_BODY),
            (
                "spaces inside the brackets",
                "[ mcp_servers.codegraph ]",
                OLD_BODY,
            ),
            (
                "spaces around the dot",
                "[mcp_servers . codegraph]",
                OLD_BODY,
            ),
            ("a quoted key", "[mcp_servers.\"codegraph\"]", OLD_BODY),
            (
                "a literal-quoted key",
                "['mcp_servers'.codegraph]",
                OLD_BODY,
            ),
            (
                "an escape in a quoted key",
                "[mcp_servers.\"code\\u0067raph\"]",
                OLD_BODY,
            ),
            (
                "a comment after it",
                "[mcp_servers.codegraph] # added by hand",
                OLD_BODY,
            ),
        ];
        let installed_shape = format!("{TOP}\n\n[mcp_servers]\n\n{block}\n\n{OTHER_SERVER}\n");
        let removed_shape = format!("{TOP}\n\n[mcp_servers]\n\n{OTHER_SERVER}\n");
        let mut failures = Vec::new();
        for (form, header, body) in forms {
            let input = format!("{TOP}\n\n[mcp_servers]\n\n{header}\n{body}\n\n{OTHER_SERVER}\n");
            parse_toml(&input).unwrap_or_else(|error| panic!("fixture `{form}`: {error}"));

            let (installed, action) = upsert_toml_table(&input, CODEX_HEADER, &block);
            match parse_toml(&installed) {
                Err(error) => {
                    failures.push(format!(
                        "{form}: install left invalid TOML ({error}):\n{installed}"
                    ));
                    continue;
                }
                Ok(table) => {
                    let command = table
                        .get("mcp_servers")
                        .and_then(|servers| servers.get("codegraph"))
                        .and_then(|server| server.get("command"))
                        .and_then(|command| command.as_str());
                    if command != Some("codegraph") {
                        failures.push(format!("{form}: installed command is {command:?}"));
                    }
                }
            }
            if installed != installed_shape || action != TomlUpsert::Replaced {
                failures.push(format!("{form}: install gave {action:?}:\n{installed}"));
                continue;
            }
            let (_, again) = upsert_toml_table(&installed, CODEX_HEADER, &block);
            if again != TomlUpsert::Unchanged {
                failures.push(format!("{form}: a second install gave {again:?}"));
            }
            let (removed, did_remove) = remove_toml_table(&input, CODEX_HEADER);
            if removed != removed_shape || !did_remove {
                failures.push(format!("{form}: uninstall gave {did_remove}:\n{removed}"));
            }
            if !contains_toml_table(&input, CODEX_HEADER) {
                failures.push(format!("{form}: not detected as configured"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} header forms failed:\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }

    #[test]
    fn a_crlf_config_stays_crlf_and_an_up_to_date_crlf_table_is_unchanged() {
        let block = codex_block();
        let input = crlf(&format!(
            "{TOP}\n\n[mcp_servers.codegraph]\n{OLD_BODY}\n\n{OTHER_SERVER}\n"
        ));
        let (installed, _) = upsert_toml_table(&input, CODEX_HEADER, &block);
        assert_eq!(
            installed,
            crlf(&format!("{TOP}\n\n{block}\n\n{OTHER_SERVER}\n"))
        );
        assert_eq!(
            upsert_toml_table(&installed, CODEX_HEADER, &block).1,
            TomlUpsert::Unchanged
        );
        assert_eq!(
            remove_toml_table(&installed, CODEX_HEADER).0,
            crlf(&format!("{TOP}\n\n{OTHER_SERVER}\n"))
        );
        // Inserting into a CRLF file uses CRLF too.
        assert_eq!(
            upsert_toml_table(&crlf(&format!("{TOP}\n")), CODEX_HEADER, &block).0,
            crlf(&format!("{TOP}\n\n{block}\n"))
        );
    }

    #[test]
    fn a_second_table_the_old_install_appended_is_removed_so_the_file_parses_again() {
        let block = codex_block();
        let input = format!(
            "{TOP}\n\n  [mcp_servers.codegraph]\n    command = \"codegraph\"\n    args = [\"serve\"]\n\n{OTHER_SERVER}\n\n{block}\n"
        );
        assert!(
            parse_toml(&input).is_err(),
            "the fixture is the broken file"
        );
        let (installed, action) = upsert_toml_table(&input, CODEX_HEADER, &block);
        assert_eq!(installed, format!("{TOP}\n\n{block}\n\n{OTHER_SERVER}\n"));
        assert_eq!(action, TomlUpsert::Replaced);
        assert_eq!(
            remove_toml_table(&input, CODEX_HEADER).0,
            format!("{TOP}\n\n{OTHER_SERVER}\n")
        );
    }

    #[test]
    fn look_alikes_are_never_taken_for_the_table() {
        let block = codex_block();
        let lookalikes = [
            TOP,
            "",
            "[mcp_servers.codegraph2]",
            "command = \"x\"",
            "",
            "[mcp_servers.other]",
            "note = \"\"\"",
            "[mcp_servers.codegraph]",
            "\"\"\"",
            "literal = '''",
            "[mcp_servers.codegraph]",
            "'''",
            "args = [",
            "  \"[mcp_servers.codegraph]\",",
            "]",
            "",
        ]
        .join("\n");
        parse_toml(&lookalikes).expect("fixture is valid TOML");
        let (installed, action) = upsert_toml_table(&lookalikes, CODEX_HEADER, &block);
        assert_eq!(action, TomlUpsert::Inserted);
        assert_eq!(installed, format!("{}\n\n{block}\n", lookalikes.trim_end()));
        assert_eq!(
            remove_toml_table(&lookalikes, CODEX_HEADER),
            (lookalikes.clone(), false)
        );
        assert!(!contains_toml_table(&lookalikes, CODEX_HEADER));
    }

    #[test]
    fn a_sub_table_is_kept_by_install_and_removed_with_the_table() {
        let block = codex_block();
        let env = "[mcp_servers.codegraph.env]\nCODEGRAPH_MCP_TOOLS = \"all\"";
        let input =
            format!("{TOP}\n\n[mcp_servers.codegraph]\n{OLD_BODY}\n\n{env}\n\n{OTHER_SERVER}\n");
        assert_eq!(
            upsert_toml_table(&input, CODEX_HEADER, &block).0,
            format!("{TOP}\n\n{block}\n\n{env}\n\n{OTHER_SERVER}\n")
        );
        assert_eq!(
            remove_toml_table(&input, CODEX_HEADER).0,
            format!("{TOP}\n\n{OTHER_SERVER}\n"),
            "a [mcp_servers.codegraph.env] left alone is a server with no command"
        );
        // Only the sub-table left: it is configured, and install adds the table.
        let only_env = format!("{TOP}\n\n{env}\n");
        assert!(contains_toml_table(&only_env, CODEX_HEADER));
        assert_eq!(
            upsert_toml_table(&only_env, CODEX_HEADER, &block).0,
            format!("{TOP}\n\n{env}\n\n{block}\n")
        );
    }

    #[test]
    fn a_comment_heading_the_next_table_stays_with_it() {
        let block = codex_block();
        let comment = "# the other server, set up by hand";
        let input =
            format!("{TOP}\n\n[mcp_servers.codegraph]\n{OLD_BODY}\n\n{comment}\n{OTHER_SERVER}\n");
        assert_eq!(
            upsert_toml_table(&input, CODEX_HEADER, &block).0,
            format!("{TOP}\n\n{block}\n\n{comment}\n{OTHER_SERVER}\n")
        );
        assert_eq!(
            remove_toml_table(&input, CODEX_HEADER).0,
            format!("{TOP}\n\n{comment}\n{OTHER_SERVER}\n")
        );
    }

    /// A definition written other than as a `[mcp_servers.codegraph]` block.
    struct OtherDefinition {
        form: &'static str,
        input: String,
        /// 1-based line of the statement that defines the entry.
        line: usize,
        /// How that statement is written.
        written: &'static str,
        /// What uninstall leaves.
        removed: String,
    }

    fn other_definitions() -> [OtherDefinition; 4] {
        [
            OtherDefinition {
                form: "dotted keys at the top level",
                input: format!(
                    "mcp_servers.codegraph.command = \"codegraph\"\nmcp_servers.codegraph.args = [\"serve\", \"--mcp\"]\n{TOP}\n\n{OTHER_SERVER}\n"
                ),
                line: 1,
                written: "dotted keys",
                removed: format!("{TOP}\n\n{OTHER_SERVER}\n"),
            },
            OtherDefinition {
                form: "dotted keys under [mcp_servers]",
                input: format!(
                    "{TOP}\n\n[mcp_servers]\ncodegraph.command = \"codegraph\"\ncodegraph.args = [\n  \"serve\",\n  \"--mcp\",\n]\nother.command = \"x\"\n"
                ),
                line: 4,
                written: "dotted keys",
                removed: format!("{TOP}\n\n[mcp_servers]\nother.command = \"x\"\n"),
            },
            OtherDefinition {
                form: "an inline table under [mcp_servers]",
                input: format!(
                    "{TOP}\n\n[mcp_servers]\ncodegraph = {{ command = \"codegraph\", args = [\"serve\", \"--mcp\"] }}\n"
                ),
                line: 4,
                written: "an inline table",
                removed: format!("{TOP}\n\n[mcp_servers]\n"),
            },
            OtherDefinition {
                form: "[[mcp_servers.codegraph]]",
                input: format!("{TOP}\n\n[[mcp_servers.codegraph]]\ncommand = \"codegraph\"\n"),
                line: 3,
                written: "an array of tables",
                removed: format!("{TOP}\n"),
            },
        ]
    }

    #[test]
    fn an_entry_written_with_dotted_keys_or_inline_gets_no_second_table_and_uninstall_removes_it() {
        let block = codex_block();
        let mut failures = Vec::new();
        for definition in other_definitions() {
            let OtherDefinition {
                form,
                input,
                line,
                written,
                removed: removed_shape,
            } = definition;
            parse_toml(&input).unwrap_or_else(|error| panic!("fixture `{form}`: {error}"));
            let (installed, action) = upsert_toml_table(&input, CODEX_HEADER, &block);
            if installed != input {
                failures.push(format!(
                    "{form}: install gave {action:?} and changed the file:\n{installed}"
                ));
            }
            match &action {
                TomlUpsert::Conflict(conflict)
                    if conflict.kind == TomlConflictKind::Defined
                        && conflict.line == line
                        && conflict.form == written => {}
                other => failures.push(format!(
                    "{form}: install gave {other:?}, not a conflict on line {line} ({written})"
                )),
            }
            let (removed, did_remove) = remove_toml_table(&input, CODEX_HEADER);
            if removed != removed_shape || !did_remove {
                failures.push(format!("{form}: uninstall gave {did_remove}:\n{removed}"));
            }
            if !contains_toml_table(&input, CODEX_HEADER) {
                failures.push(format!("{form}: not detected as configured"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} definitions failed:\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }

    /// `mcp_servers` written so that no `[mcp_servers.codegraph]` header can
    /// follow it: the input and how it is written.
    fn blocked_parents() -> [(String, &'static str); 3] {
        [
            (
                format!("{TOP}\nmcp_servers = {{ other = {{ command = \"x\" }} }}\n"),
                "an inline table",
            ),
            (format!("{TOP}\nmcp_servers = 1\n"), "a value"),
            (
                format!("{TOP}\n\n[[mcp_servers]]\nname = \"other\"\n"),
                "an array of tables",
            ),
        ]
    }

    #[test]
    fn mcp_servers_set_as_a_value_or_an_array_of_tables_gets_no_table_added() {
        let block = codex_block();
        let mut failures = Vec::new();
        for (input, form) in blocked_parents() {
            parse_toml(&input).unwrap_or_else(|error| panic!("fixture `{form}`: {error}"));
            let (installed, action) = upsert_toml_table(&input, CODEX_HEADER, &block);
            if installed != input {
                failures.push(format!(
                    "mcp_servers as {form}: install gave {action:?} and changed the file:\n{installed}"
                ));
            }
            match &action {
                TomlUpsert::Conflict(conflict)
                    if conflict.kind == TomlConflictKind::Blocked
                        && conflict.key == "mcp_servers"
                        && conflict.form == form => {}
                other => failures.push(format!(
                    "mcp_servers as {form}: install gave {other:?}, not a blocked mcp_servers"
                )),
            }
            if remove_toml_table(&input, CODEX_HEADER) != (input.clone(), false) {
                failures.push(format!("mcp_servers as {form}: uninstall changed the file"));
            }
            if contains_toml_table(&input, CODEX_HEADER) {
                failures.push(format!("mcp_servers as {form}: detected as configured"));
            }
        }
        assert!(
            failures.is_empty(),
            "{} shapes failed:\n{}",
            failures.len(),
            failures.join("\n---\n")
        );
    }

    #[test]
    fn codegraph_inside_an_inline_mcp_servers_table_is_left_alone() {
        let block = codex_block();
        let input = format!(
            "{TOP}\nmcp_servers = {{ codegraph = {{ command = \"codegraph\", args = [\"serve\", \"--mcp\"] }} }}\n"
        );
        parse_toml(&input).expect("fixture is valid TOML");
        let (installed, action) = upsert_toml_table(&input, CODEX_HEADER, &block);
        assert_eq!(installed, input);
        assert!(
            matches!(action, TomlUpsert::Conflict(_)),
            "install gave {action:?}"
        );
        assert_eq!(
            remove_toml_table(&input, CODEX_HEADER),
            (input.clone(), false)
        );
        assert_eq!(
            toml_table_in_parent_value(&input, CODEX_HEADER),
            Some(TomlConflict {
                kind: TomlConflictKind::Defined,
                line: 2,
                form: "an inline table",
                key: "mcp_servers".to_string(),
            })
        );
        assert!(contains_toml_table(&input, CODEX_HEADER));
    }

    // --- A byte-order mark in front of the first line ---
    //
    // The scan read the first line with a UTF-8 byte-order mark in front of
    // it, so a table header, key or `mcp_servers` on that line went unseen and
    // install added a second definition.

    #[test]
    fn a_byte_order_mark_in_front_of_the_first_line_hides_nothing_and_stays() {
        let block = codex_block();

        // The table itself on the first line: replaced in place, the mark kept.
        let header = format!("{BOM}[mcp_servers.codegraph]\n{OLD_BODY}\n\n{OTHER_SERVER}\n");
        assert!(contains_toml_table(&header, CODEX_HEADER));
        let (installed, action) = upsert_toml_table(&header, CODEX_HEADER, &block);
        assert_eq!(installed, format!("{BOM}{block}\n\n{OTHER_SERVER}\n"));
        assert_eq!(action, TomlUpsert::Replaced);
        parse_toml(&installed).expect("valid TOML");
        assert_eq!(
            upsert_toml_table(&installed, CODEX_HEADER, &block),
            (installed.clone(), TomlUpsert::Unchanged)
        );
        assert_eq!(
            remove_toml_table(&installed, CODEX_HEADER),
            (format!("{BOM}{OTHER_SERVER}\n"), true)
        );

        // A file holding only the mark gets the table right after it.
        assert_eq!(
            upsert_toml_table(BOM, CODEX_HEADER, &block),
            (format!("{BOM}{block}\n"), TomlUpsert::Inserted)
        );

        // mcp_servers set inline on the first line: no table can be added.
        let inline = format!("{BOM}mcp_servers = {{ other = {{ command = \"x\" }} }}\n");
        let (out, action) = upsert_toml_table(&inline, CODEX_HEADER, &block);
        assert_eq!(out, inline);
        assert_eq!(
            action,
            TomlUpsert::Conflict(TomlConflict {
                kind: TomlConflictKind::Blocked,
                line: 1,
                form: "an inline table",
                key: "mcp_servers".to_string(),
            })
        );

        // The entry as dotted keys on the first line: left as written, and
        // uninstall removes it, keeping the mark.
        let dotted = format!("{BOM}mcp_servers.codegraph.command = \"x\"\n{TOP}\n");
        assert!(contains_toml_table(&dotted, CODEX_HEADER));
        let (out, action) = upsert_toml_table(&dotted, CODEX_HEADER, &block);
        assert_eq!(out, dotted);
        assert_eq!(
            action,
            TomlUpsert::Conflict(TomlConflict {
                kind: TomlConflictKind::Defined,
                line: 1,
                form: "dotted keys",
                key: "mcp_servers.codegraph.command".to_string(),
            })
        );
        assert_eq!(
            remove_toml_table(&dotted, CODEX_HEADER),
            (format!("{BOM}{TOP}\n"), true)
        );

        // Only the first line is read past the mark. At the start of a later
        // line it is part of that line, so the header after it is no header:
        // install adds the table, and uninstall finds nothing to remove.
        let later = format!("{TOP}\n{BOM}[mcp_servers.codegraph]\n{OLD_BODY}\n");
        assert!(!contains_toml_table(&later, CODEX_HEADER));
        assert_eq!(
            upsert_toml_table(&later, CODEX_HEADER, &block),
            (format!("{later}\n{block}\n"), TomlUpsert::Inserted)
        );
        assert_eq!(
            remove_toml_table(&later, CODEX_HEADER),
            (later.clone(), false)
        );
    }

    // ===================== Writing through links, and the project fence ======

    /// A scratch folder for the link tests, with its real path.
    fn link_dir() -> (ScratchFile, PathBuf) {
        let scratch = ScratchFile::new("unused");
        let real = fs::canonicalize(&scratch.dir).unwrap();
        (scratch, real)
    }

    #[cfg(unix)]
    fn symlink(text: impl AsRef<Path>, link: &Path) {
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(text, link).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_chain_is_followed_hop_by_hop_from_each_links_real_folder() {
        let (_scratch, dir) = link_dir();
        // `a` is a folder link to `x/real`. Followed from the folders the links
        // really are in, `a/link1` -> `b/link2` -> `../../c/file.md` ends at
        // `x/c/file.md`; joined by name from the link's own path it would end
        // at `c/file.md`, which is there to be written by mistake.
        fs::create_dir_all(dir.join("x/real/b")).unwrap();
        fs::create_dir_all(dir.join("c")).unwrap();
        symlink(dir.join("x/real"), &dir.join("a"));
        symlink("b/link2", &dir.join("x/real/link1"));
        symlink("../../c/file.md", &dir.join("x/real/b/link2"));
        let link = dir.join("a/link1");

        // The folder the chain ends in does not exist yet.
        let (error, target) = link_target(&link).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(target, Some(dir.join("x/c/file.md")));
        let note = atomic_write_file(&link, "through\n")
            .unwrap_err()
            .to_string();
        assert!(
            note.contains(&format!(
                "is a link to {}, which can't be written (its folder does not exist)",
                dir.join("x/c/file.md").display()
            )),
            "{note}"
        );
        assert!(!dir.join("x/c").exists());

        fs::create_dir_all(dir.join("x/c")).unwrap();
        assert_eq!(link_target(&link).unwrap(), dir.join("x/c/file.md"));
        atomic_write_file(&link, "through\n").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("x/c/file.md")).unwrap(),
            "through\n"
        );
        assert!(!dir.join("c/file.md").exists());
        assert_eq!(
            fs::read_link(dir.join("x/real/link1")).unwrap(),
            Path::new("b/link2")
        );
        assert_eq!(
            fs::read_link(dir.join("x/real/b/link2")).unwrap(),
            Path::new("../../c/file.md")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_loop_is_an_error_that_names_the_link_and_writes_nothing() {
        let (_scratch, dir) = link_dir();
        symlink("y", &dir.join("x"));
        symlink("x", &dir.join("y"));
        let error = atomic_write_file(&dir.join("x"), "text\n").unwrap_err();
        let note = error.to_string();
        assert!(
            note.starts_with(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                dir.join("x").display()
            )),
            "{note}"
        );
        assert_eq!(fs::read_link(dir.join("x")).unwrap(), Path::new("y"));
        assert_eq!(fs::read_link(dir.join("y")).unwrap(), Path::new("x"));
        assert_eq!(
            reported(&dir.join("x"), Err(error)),
            (FileAction::Failed, Some(note))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_chain_of_forty_links_is_followed_to_its_end_and_one_of_forty_one_is_not() {
        let (_scratch, dir) = link_dir();
        // `<name>1` -> `<name>2` -> … -> `<name><links>` -> `<name>.md`, a
        // file not made yet in a folder that is there.
        let chain = |name: &str, links: usize| {
            for hop in 1..links {
                symlink(
                    format!("{name}{}", hop + 1),
                    &dir.join(format!("{name}{hop}")),
                );
            }
            symlink(format!("{name}.md"), &dir.join(format!("{name}{links}")));
            dir.join(format!("{name}1"))
        };
        // As many links as Linux follows when it opens a file.
        let forty = chain("a", 40);
        assert_eq!(link_target(&forty).unwrap(), dir.join("a.md"));
        atomic_write_file(&forty, "through\n").unwrap();
        assert_eq!(fs::read_to_string(dir.join("a.md")).unwrap(), "through\n");
        for hop in 1..=40 {
            assert!(is_link(&dir.join(format!("a{hop}"))), "a{hop}");
        }

        let forty_one = chain("b", 41);
        let (error, target) = link_target(&forty_one).unwrap_err();
        assert_eq!(error.to_string(), "too many levels of links");
        assert_eq!(target, None);
        assert!(atomic_write_file(&forty_one, "x\n").is_err());
        assert!(!dir.join("b.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_temporary_name_that_is_taken_is_never_written_through() {
        let (_scratch, dir) = link_dir();
        let elsewhere = dir.join("elsewhere.md");
        fs::write(&elsewhere, "keep me\n").unwrap();
        let file = dir.join("AGENTS.md");
        let taken = file.with_extension(format!("tmp.{}", std::process::id()));
        symlink(&elsewhere, &taken);

        atomic_write_file(&file, "written\n").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "written\n");
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "keep me\n");
        assert_eq!(fs::read_link(&taken).unwrap(), elsewhere);
    }

    #[cfg(unix)]
    #[test]
    fn a_write_whose_file_is_a_folder_fails_before_anything_is_made() {
        use std::os::unix::fs::PermissionsExt as _;

        // SAFETY: `geteuid` takes nothing and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: running as root, who can write into a read-only folder");
            return;
        }
        let (_scratch, dir) = link_dir();
        // `held` holds a folder and a link to it, and is read-only, so a
        // temporary file made beside the folder fails the write instead.
        let held = dir.join("held");
        fs::create_dir_all(held.join("AGENTS.md")).unwrap();
        symlink("AGENTS.md", &held.join("CLAUDE.md"));
        fs::set_permissions(&held, fs::Permissions::from_mode(0o555)).unwrap();
        let folder = atomic_write_file(&held.join("AGENTS.md"), "x\n");
        let link = atomic_write_file(&held.join("CLAUDE.md"), "x\n");
        fs::set_permissions(&held, fs::Permissions::from_mode(0o755)).unwrap();

        for (result, file, says) in [
            (
                folder,
                "AGENTS.md",
                format!("{} is a folder", held.join("AGENTS.md").display()),
            ),
            (
                link,
                "CLAUDE.md",
                format!(
                    "{} is a link to {}, which is a folder",
                    held.join("CLAUDE.md").display(),
                    held.join("AGENTS.md").display()
                ),
            ),
        ] {
            let error = result.expect_err(file);
            assert_eq!(error.kind(), io::ErrorKind::IsADirectory, "{file}: {error}");
            let (action, note) = reported(&held.join(file), Err(error));
            let note = note.unwrap_or_default();
            assert_eq!(action, FileAction::Failed, "{file}: {note}");
            assert!(note.starts_with(&says), "{file}: {note}");
        }
        let mut names: Vec<_> = fs::read_dir(&held)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["AGENTS.md", "CLAUDE.md"]);
        assert!(is_link(&held.join("CLAUDE.md")));
        assert_eq!(fs::read_dir(held.join("AGENTS.md")).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn without_a_fence_a_link_is_written_through_wherever_it_leads() {
        let (_scratch, dir) = link_dir();
        fs::create_dir_all(dir.join("dotfiles")).unwrap();
        fs::write(dir.join("dotfiles/AGENTS.md"), "# mine\n").unwrap();
        let link = dir.join("home/.codex/AGENTS.md");
        symlink("../../dotfiles/AGENTS.md", &link);

        atomic_write_file(&link, "# mine\nmore\n").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("dotfiles/AGENTS.md")).unwrap(),
            "# mine\nmore\n"
        );
        assert_eq!(
            fs::read_link(&link).unwrap(),
            Path::new("../../dotfiles/AGENTS.md")
        );
        // Emptied, it is kept and written through rather than deleted.
        remove_file_unless_linked(&link, "").unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("dotfiles/AGENTS.md")).unwrap(),
            ""
        );
        assert!(is_link(&link));
        // A file that is not a link is deleted.
        fs::write(dir.join("plain.md"), "x").unwrap();
        remove_file_unless_linked(&dir.join("plain.md"), "").unwrap();
        assert!(!dir.join("plain.md").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_fenced_project_keeps_every_change_inside_it() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        let outside = dir.join("outside");
        fs::create_dir_all(project.join("docs")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("notes.md"), "outside\n").unwrap();
        symlink(outside.join("notes.md"), &project.join("AGENTS.md"));
        symlink("docs/CLAUDE.md", &project.join("CLAUDE.md"));
        symlink(&outside, &project.join(".gemini"));
        fs::write(outside.join("old.json"), "{}").unwrap();
        symlink(outside.join("notes.md"), &project.join("stale.md"));
        // An unparseable config through a link out of the project.
        fs::write(outside.join("secret.json"), "{ not json").unwrap();
        symlink(outside.join("secret.json"), &project.join(".mcp.json"));
        // Links out of the project to a file and a folder not made yet.
        symlink(outside.join("new.md"), &project.join("GEMINI.md"));
        symlink(outside.join("kiro"), &project.join(".kiro"));

        let _fence = ProjectWrites::fence(&project);
        let refused = |result: io::Result<()>| {
            let error = result.unwrap_err();
            assert!(is_fenced(&error), "{error}");
            error.to_string()
        };
        // A link out of the project, and a folder that is one.
        let note = refused(atomic_write_file(&project.join("AGENTS.md"), "x\n"));
        assert_eq!(
            note,
            format!(
                "{} leads through a link to {}, outside the project {}, so CodeGraph left both unchanged: a project's agent files are written only inside the project. Make the link lead into the project and run this again, or install with --global instead.",
                project.join("AGENTS.md").display(),
                outside.join("notes.md").display(),
                project.display()
            )
        );
        let note = refused(atomic_write_file(
            &project.join(".gemini/settings.json"),
            "{}\n",
        ));
        assert!(
            note.contains(&format!(
                "leads through a link to {}",
                outside.join("settings.json").display()
            )),
            "{note}"
        );
        refused(create_dirs(&project.join(".gemini/skills/codegraph")));
        refused(delete_file(&project.join(".gemini/old.json")));
        let note = refused(atomic_write_file(&project.join("GEMINI.md"), "x\n"));
        assert!(
            note.contains(&format!(
                "leads through a link to {},",
                outside.join("new.md").display()
            )),
            "{note}"
        );
        let note = refused(create_dirs(&project.join(".kiro/settings")));
        assert!(
            note.contains(&format!(
                "leads through a link to {},",
                outside.join("kiro/settings").display()
            )),
            "{note}"
        );
        refused(atomic_write_file(
            &project.join(".kiro/settings/mcp.json"),
            "{}\n",
        ));
        assert!(!outside.join("new.md").exists());
        assert!(!outside.join("kiro").exists());
        // A path that is not in the project at all.
        refused(delete_file(&outside.join("old.json")));
        refused(remove_file_unless_linked(&project.join("AGENTS.md"), ""));
        assert_eq!(
            fs::read_to_string(outside.join("notes.md")).unwrap(),
            "outside\n"
        );
        assert!(outside.join("old.json").exists());
        assert!(!outside.join("skills").exists());
        assert!(!outside.join("settings.json").exists());
        // No copy of a file outside the project is made inside it.
        backup_copy(&project.join(".mcp.json"));
        assert!(!project.join(".mcp.backup").exists());
        let mut data = Map::new();
        data.insert("a".into(), Value::Bool(true));
        refused(write_json_file(&project.join(".mcp.json"), &data));
        assert!(!project.join(".mcp.backup").exists());
        assert_eq!(
            fs::read_to_string(outside.join("secret.json")).unwrap(),
            "{ not json"
        );

        // A link to a file in the project is written through, the link is
        // kept, and such a link may be deleted itself, which leaves its file.
        // A link out of the project is not deleted, as it is not read.
        atomic_write_file(&project.join("CLAUDE.md"), "inside\n").unwrap();
        assert_eq!(
            fs::read_to_string(project.join("docs/CLAUDE.md")).unwrap(),
            "inside\n"
        );
        assert!(is_link(&project.join("CLAUDE.md")));
        atomic_write_file(&project.join(".codex/config.toml"), "[x]\n").unwrap();
        let note = refused(delete_file(&project.join("stale.md")));
        assert!(
            note.contains(&format!(
                "{} leads through a link to {}, outside the project",
                project.join("stale.md").display(),
                outside.join("notes.md").display()
            )),
            "{note}"
        );
        assert!(is_link(&project.join("stale.md")));
        assert!(outside.join("notes.md").exists());
        delete_file(&project.join("CLAUDE.md")).unwrap();
        assert!(!is_link(&project.join("CLAUDE.md")));
        assert_eq!(
            fs::read_to_string(project.join("docs/CLAUDE.md")).unwrap(),
            "inside\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fenced_link_into_a_folder_not_made_yet_is_judged_by_where_it_would_lead() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        let outside = dir.join("outside");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        // Nothing is at `outside/not-yet`, `project/not-yet` or
        // `project/.git/not-yet`.
        symlink(
            outside.join("not-yet/AGENTS.md"),
            &project.join("AGENTS.md"),
        );
        symlink(outside.join("not-yet/gemini"), &project.join(".gemini"));
        symlink(".git/not-yet/GEMINI.md", &project.join("GEMINI.md"));
        // `alias`, outside the project, leads into it.
        symlink(&project, &dir.join("alias"));
        symlink(
            dir.join("alias/not-yet/CLAUDE.md"),
            &project.join("CLAUDE.md"),
        );

        let _fence = ProjectWrites::fence(&project);
        let refused = |result: io::Result<()>, what: &str| {
            let error = result.expect_err(what);
            assert!(is_fenced(&error), "{what}: {error}");
            error.to_string()
        };
        let note = refused(
            atomic_write_file(&project.join("AGENTS.md"), "x\n"),
            "AGENTS.md",
        );
        assert!(
            note.contains(&format!(
                "leads through a link to {}, outside the project",
                outside.join("not-yet/AGENTS.md").display()
            )),
            "{note}"
        );
        let note = refused(
            atomic_write_file(&project.join(".gemini/settings.json"), "{}\n"),
            ".gemini/settings.json",
        );
        assert!(
            note.contains(&format!(
                "leads through a link to {}, outside the project",
                outside.join("not-yet/gemini/settings.json").display()
            )),
            "{note}"
        );
        refused(
            create_dirs(&project.join(".gemini/skills/codegraph")),
            ".gemini/skills/codegraph",
        );
        let note = refused(
            atomic_write_file(&project.join("GEMINI.md"), "x\n"),
            "GEMINI.md",
        );
        assert!(
            note.contains(&format!(
                "leads through a link to {}, which is git metadata",
                project.join(".git/not-yet/GEMINI.md").display()
            )),
            "{note}"
        );
        // Nor is either link deleted, as where it would lead decides.
        for (link, why) in [
            ("AGENTS.md", ", outside the project"),
            ("GEMINI.md", ", which is git metadata"),
        ] {
            let note = refused(delete_file(&project.join(link)), link);
            assert!(note.contains(why), "{link}: {note}");
            assert!(is_link(&project.join(link)), "{link}");
        }
        // Through `alias` it would lead into the project, so the write fails
        // as one through a link into a folder that is not there, and the note
        // names the real place.
        let error = atomic_write_file(&project.join("CLAUDE.md"), "x\n").unwrap_err();
        assert!(!is_fenced(&error), "{error}");
        let note = error.to_string();
        assert!(
            note.contains(&format!(
                "is a link to {}, which can't be written (its folder does not exist)",
                project.join("not-yet/CLAUDE.md").display()
            )),
            "{note}"
        );
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        assert!(!project.join("not-yet").exists());
        assert!(!project.join(".git/not-yet").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_to_a_folder_not_made_yet_on_the_way_is_followed_link_by_link() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        let outside = dir.join("outside");
        fs::create_dir_all(project.join(".git")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        // `sub` -> `hop` -> `../outside/not-yet`, and `meta` -> `hop2` ->
        // `.git/not-yet`: two links each on the way to a folder not made
        // yet, every one followed from the folder that holds it. By name,
        // `sub/AGENTS.md` and `meta/GEMINI.md` are in the project.
        symlink("hop", &project.join("sub"));
        symlink("../outside/not-yet", &project.join("hop"));
        symlink("sub/AGENTS.md", &project.join("AGENTS.md"));
        symlink("sub/gemini", &project.join(".gemini"));
        symlink("hop2", &project.join("meta"));
        symlink(".git/not-yet", &project.join("hop2"));
        symlink("meta/GEMINI.md", &project.join("GEMINI.md"));

        let (error, target) = link_target(&project.join("AGENTS.md")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(target, Some(outside.join("not-yet/AGENTS.md")));
        let (_, target) = link_target(&project.join(".gemini")).unwrap_err();
        assert_eq!(target, Some(outside.join("not-yet/gemini")));
        let (_, target) = link_target(&project.join("GEMINI.md")).unwrap_err();
        assert_eq!(target, Some(project.join(".git/not-yet/GEMINI.md")));

        let _fence = ProjectWrites::fence(&project);
        let refused = |result: io::Result<()>, what: &str, says: String| {
            let error = result.expect_err(what);
            assert!(is_fenced(&error), "{what}: {error}");
            let note = error.to_string();
            assert!(note.contains(&says), "{what}: {note}");
        };
        refused(
            atomic_write_file(&project.join("AGENTS.md"), "x\n"),
            "AGENTS.md",
            format!(
                "leads through a link to {}, outside the project",
                outside.join("not-yet/AGENTS.md").display()
            ),
        );
        refused(
            atomic_write_file(&project.join(".gemini/settings.json"), "{}\n"),
            ".gemini/settings.json",
            format!(
                "leads through a link to {}, outside the project",
                outside.join("not-yet/gemini/settings.json").display()
            ),
        );
        refused(
            create_dirs(&project.join(".gemini/skills/codegraph")),
            ".gemini/skills/codegraph",
            format!(
                "leads through a link to {}, outside the project",
                outside.join("not-yet/gemini/skills/codegraph").display()
            ),
        );
        refused(
            atomic_write_file(&project.join("GEMINI.md"), "x\n"),
            "GEMINI.md",
            format!(
                "leads through a link to {}, which is git metadata",
                project.join(".git/not-yet/GEMINI.md").display()
            ),
        );
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        assert!(!project.join(".git/not-yet").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_loop_on_the_way_or_more_links_in_all_than_the_limit_writes_nothing() {
        let (_scratch, dir) = link_dir();
        // `sub` and `loop` lead to each other, and `AGENTS.md` through them.
        symlink("loop", &dir.join("sub"));
        symlink("sub", &dir.join("loop"));
        symlink("sub/AGENTS.md", &dir.join("AGENTS.md"));
        let (error, target) = link_target(&dir.join("AGENTS.md")).unwrap_err();
        assert_eq!(error.to_string(), "too many levels of links");
        assert_eq!(target, None);
        let error = atomic_write_file(&dir.join("AGENTS.md"), "x\n").unwrap_err();
        let note = error.to_string();
        assert!(
            note.starts_with(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                dir.join("AGENTS.md").display()
            )),
            "{note}"
        );
        assert_eq!(
            reported(&dir.join("AGENTS.md"), Err(error)),
            (FileAction::Failed, Some(note))
        );

        // The links on the way count with the chain's own, as Linux counts
        // every link it follows to open a file: `via` -> `via2` ->
        // `not-yet` adds two to a chain of 38 or 39 links that ends in
        // `via`, and 40 in all are followed, 41 are not.
        symlink("via2", &dir.join("via"));
        symlink("not-yet", &dir.join("via2"));
        let chain = |name: &str, links: usize| {
            for hop in 1..links {
                symlink(
                    format!("{name}{}", hop + 1),
                    &dir.join(format!("{name}{hop}")),
                );
            }
            symlink(
                format!("via/{name}.md"),
                &dir.join(format!("{name}{links}")),
            );
            dir.join(format!("{name}1"))
        };
        let (error, target) = link_target(&chain("a", 38)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}");
        assert_eq!(target, Some(dir.join("not-yet/a.md")));
        let (error, target) = link_target(&chain("b", 39)).unwrap_err();
        assert_eq!(error.to_string(), "too many levels of links");
        assert_eq!(target, None);
        assert!(!dir.join("not-yet").exists());
    }

    /// In `dir`, make `<name>1` a chain of `links` links whose every text is
    /// a path through the folder link `c`, to `c-real`: `<name>1` leads to
    /// `c/<name>2`, `c-real/<name>2` to `c/<name>3`, and the last one to
    /// `end`. Opening `<name>1`, Linux also follows `c` on the way to each
    /// link after the first, `2 × links - 1` links in all.
    #[cfg(target_os = "linux")]
    fn chain_through_a_folder_link(dir: &Path, name: &str, links: usize, end: &Path) -> PathBuf {
        if !is_link(&dir.join("c")) {
            fs::create_dir_all(dir.join("c-real")).unwrap();
            symlink("c-real", &dir.join("c"));
        }
        let hop = |n: usize| dir.join("c").join(format!("{name}{n}"));
        symlink(hop(2), &dir.join(format!("{name}1")));
        for n in 2..links {
            symlink(hop(n + 1), &dir.join("c-real").join(format!("{name}{n}")));
        }
        symlink(end, &dir.join("c-real").join(format!("{name}{links}")));
        dir.join(format!("{name}1"))
    }

    // Linux counts every link it follows to open a file, those in each link's
    // own path too. Followed link by link, a chain whose links all lead
    // through a folder link counted half the links Linux follows.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_chain_whose_links_lead_through_a_folder_link_counts_it_on_every_hop() {
        let (_scratch, dir) = link_dir();
        fs::create_dir_all(dir.join("files")).unwrap();
        // 39 links in all, to a file not made yet in a folder that is there.
        let followed = chain_through_a_folder_link(&dir, "a", 20, &dir.join("files/a.md"));
        assert_eq!(link_target(&followed).unwrap(), dir.join("files/a.md"));
        // 41, one more than Linux follows, though the chain itself has 21.
        let too_many = chain_through_a_folder_link(&dir, "b", 21, &dir.join("files/b.md"));
        let (error, target) = link_target(&too_many).unwrap_err();
        assert_eq!(error.to_string(), "too many levels of links");
        assert_eq!(target, None);
        let note = atomic_write_file(&too_many, "x\n").unwrap_err().to_string();
        assert!(
            note.starts_with(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                too_many.display()
            )),
            "{note}"
        );
        assert!(!dir.join("files/b.md").exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn where_a_folder_chain_through_a_folder_link_leads_counts_it_on_every_hop() {
        let (_scratch, dir) = link_dir();
        // Folder links into a folder not made yet, every one through `c`:
        // where a file in them would be is worked out only within the links
        // Linux follows to reach it, 39 and then 41.
        let within = chain_through_a_folder_link(&dir, "m", 20, &dir.join("not-yet"));
        assert_eq!(
            resolved_as_far_as_it_goes(&within.join("settings.json"), 0).unwrap(),
            dir.join("not-yet/settings.json")
        );
        let beyond = chain_through_a_folder_link(&dir, "n", 21, &dir.join("not-yet"));
        assert_eq!(
            resolved_as_far_as_it_goes(&beyond.join("settings.json"), 0)
                .unwrap_err()
                .to_string(),
            "too many levels of links"
        );
        assert!(!dir.join("not-yet").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_systems_too_many_levels_of_links_is_told_apart_from_other_errors() {
        assert!(is_too_many_links(&io::Error::from_raw_os_error(
            libc::ELOOP
        )));
        assert!(!is_too_many_links(&io::Error::from_raw_os_error(
            libc::ENOENT
        )));
        // The error for a chain counted link by link carries no code.
        assert!(!is_too_many_links(&too_many_links()));

        let (_scratch, dir) = link_dir();
        symlink("y", &dir.join("x"));
        symlink("x", &dir.join("y"));
        symlink("missing", &dir.join("dangling"));
        assert!(is_too_many_links(&fs::metadata(dir.join("x")).unwrap_err()));
        assert!(is_too_many_links(
            &fs::canonicalize(dir.join("x")).unwrap_err()
        ));
        assert!(!is_too_many_links(
            &fs::metadata(dir.join("dangling")).unwrap_err()
        ));
        // The system's word is taken where it follows as many links as a
        // write does.
        assert_eq!(
            system_gives_up_on(&dir.join("x")),
            cfg!(any(target_os = "linux", target_os = "android"))
        );
        assert!(!system_gives_up_on(&dir.join("dangling")));
    }

    // macOS gives up after 32 links when it opens a file, before the 40 a
    // chain is followed to here. A folder link on the way that the system
    // gives up on is one that can't be followed, even where following it link
    // by link reaches a folder that exists: the note must not send the user to
    // make a folder that is already there.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_link_on_the_way_the_system_gives_up_on_can_not_be_followed() {
        let (_scratch, dir) = link_dir();
        std::fs::create_dir(dir.join("real")).unwrap();
        // `.gemini` -> `f1` -> `f2` -> ... -> `f35` -> `real`: 36 links.
        for hop in 1..35 {
            symlink(format!("f{}", hop + 1), &dir.join(format!("f{hop}")));
        }
        symlink("real", &dir.join("f35"));
        symlink("f1", &dir.join(".gemini"));
        let settings = dir.join(".gemini/settings.json");
        let error = atomic_write_file(&settings, "{}\n").unwrap_err();
        let note = error.to_string();
        assert!(
            note.starts_with(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                dir.join(".gemini").display()
            )),
            "{note}"
        );
        assert_eq!(
            reported(&settings, Err(error)),
            (FileAction::Failed, Some(note))
        );
        assert!(!dir.join("real/settings.json").exists());
    }

    // A file in a folder that is a link into a folder not made yet can't be
    // written, as no folder is made where a link points. The write still tried
    // to make the folder, which failed with the system's "File exists", a note
    // that named neither the link nor where it leads.
    #[cfg(unix)]
    #[test]
    fn a_folder_link_on_the_way_that_leads_nowhere_fails_the_write_and_names_it() {
        let (_scratch, dir) = link_dir();
        symlink("not-yet", &dir.join(".gemini"));
        let names_the_link = |file: &str| {
            format!(
                "{} is a link to {}, which can't be written (its folder does not exist). CodeGraph writes through a link and never replaces it with a copy: fix the link or make its file writable, then run this again.",
                dir.join(".gemini").display(),
                dir.join("not-yet").join(file).display()
            )
        };
        let settings = dir.join(".gemini/settings.json");
        let error = atomic_write_file(&settings, "{}\n").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(error.to_string(), names_the_link("settings.json"));
        assert_eq!(
            reported(&settings, Err(error)),
            (FileAction::Failed, Some(names_the_link("settings.json")))
        );
        assert_eq!(
            create_dirs(&dir.join(".gemini/skills/codegraph"))
                .unwrap_err()
                .to_string(),
            names_the_link("skills/codegraph")
        );
        // In a project the link leads into, the same, not a file left alone.
        {
            let _fence = ProjectWrites::fence(&dir);
            let error = atomic_write_file(&dir.join(".gemini/GEMINI.md"), "x\n").unwrap_err();
            assert!(!is_fenced(&error), "{error}");
            assert_eq!(error.to_string(), names_the_link("GEMINI.md"));
        }

        // A folder link on the way that the system gives up on, a loop.
        symlink("loop", &dir.join("loop"));
        let note = atomic_write_file(&dir.join("loop/AGENTS.md"), "x\n")
            .unwrap_err()
            .to_string();
        assert!(
            note.starts_with(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                dir.join("loop").display()
            )),
            "{note}"
        );

        // Nothing was made, a temporary file included.
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, [".gemini", "loop"]);
    }

    #[test]
    fn a_fenced_project_leaves_its_git_metadata_alone_whatever_the_case_of_the_name() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        fs::create_dir_all(project.join(".GIT")).unwrap();
        fs::write(project.join(".GIT").join("config"), "[core]\n").unwrap();
        #[cfg(unix)]
        symlink(".GIT/config", &project.join("AGENTS.md"));

        let _fence = ProjectWrites::fence(&project);
        let refused = |result: io::Result<()>, what: &str| {
            let error = result.expect_err(what);
            assert!(is_fenced(&error), "{what}: {error}");
            assert!(
                error.to_string().contains("git metadata"),
                "{what}: {error}"
            );
        };
        // Git takes `.git` in any case for its own, as a case-insensitive
        // file system does.
        refused(
            atomic_write_file(&project.join(".GIT").join("config"), "x\n"),
            ".GIT/config",
        );
        refused(
            atomic_write_file(
                &project.join(".Git").join("hooks").join("pre-commit"),
                "x\n",
            ),
            ".Git/hooks/pre-commit",
        );
        refused(
            create_dirs(&project.join("vendor").join("x").join(".gIt")),
            "vendor/x/.gIt",
        );
        refused(
            delete_file(&project.join(".GIT").join("config")),
            "delete .GIT/config",
        );
        #[cfg(unix)]
        refused(
            atomic_write_file(&project.join("AGENTS.md"), "x\n"),
            "AGENTS.md -> .GIT/config",
        );
        assert_eq!(
            fs::read_to_string(project.join(".GIT").join("config")).unwrap(),
            "[core]\n"
        );
        assert!(!project.join(".Git").join("hooks").exists());
        assert!(!project.join("vendor").exists());
        // A name that only starts with `.git` is the project's own.
        atomic_write_file(
            &project.join(".github").join("copilot-instructions.md"),
            "x\n",
        )
        .unwrap();
        create_dirs(&project.join(".gitlab")).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fenced_project_reads_only_regular_files_and_says_why() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        fs::create_dir_all(&project).unwrap();
        // A socket fails a read at once, so each refusal shows without a read
        // that would block. Its path stays under the platform's limit.
        let socket = project.join("s");
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        symlink("s", &project.join("settings.json"));
        let value = Value::Bool(true);
        let mut data = Map::new();
        data.insert("a".into(), value.clone());

        let fence = ProjectWrites::fence(&project);
        let left_unread = |result: io::Result<FileAction>, path: &Path, what: &str| {
            let (action, note) = reported(path, result);
            let note = note.unwrap_or_default();
            assert_eq!(action, FileAction::Skipped, "{what}: {note}");
            assert!(note.contains("not a regular file"), "{what}: {note}");
        };
        for path in [socket.clone(), project.join("settings.json")] {
            let shown = path.display().to_string();
            match read_text_file(&path) {
                TextRead::Unreadable(note) => {
                    assert!(
                        note.contains("not a regular file") && !note.contains("can't be read"),
                        "{shown}: {note}"
                    );
                }
                _ => panic!("{shown}: read"),
            }
            left_unread(
                write_json_file(&path, &data).map(|()| FileAction::Created),
                &path,
                &format!("{shown}: write_json_file"),
            );
            left_unread(
                upsert_nested_key_jsonc(&path, "mcpServers", "codegraph", &value, None),
                &path,
                &format!("{shown}: upsert_nested_key_jsonc"),
            );
            left_unread(
                upsert_three_level_key_jsonc(&path, "mcp", "servers", "codegraph", &value, None),
                &path,
                &format!("{shown}: upsert_three_level_key_jsonc"),
            );
            left_unread(
                remove_nested_key_jsonc(&path, "mcpServers", "codegraph"),
                &path,
                &format!("{shown}: remove_nested_key_jsonc"),
            );
            left_unread(
                remove_three_level_key_jsonc(&path, "mcp", "servers", "codegraph"),
                &path,
                &format!("{shown}: remove_three_level_key_jsonc"),
            );
            // Nor is it deleted, the socket or the link to it.
            left_unread(
                delete_file(&path).map(|()| FileAction::Removed),
                &path,
                &format!("{shown}: delete_file"),
            );
        }
        assert!(is_link(&project.join("settings.json")));
        // A folder is left to the read, which fails at once.
        fs::create_dir_all(project.join("docs")).unwrap();
        symlink("docs", &project.join("AGENTS.md"));
        match read_text_file(&project.join("AGENTS.md")) {
            TextRead::Unreadable(note) => {
                assert!(
                    note.contains("can't be read") && !note.contains("not a regular file"),
                    "{note}"
                );
            }
            _ => panic!("read the folder"),
        }
        // Outside a local install the socket is read, and fails the read.
        drop(fence);
        match read_text_file(&socket) {
            TextRead::Unreadable(note) => {
                assert!(
                    note.contains("can't be read") && !note.contains("not a regular file"),
                    "{note}"
                );
            }
            _ => panic!("read the socket"),
        }
        assert!(socket.exists());
    }

    #[test]
    fn the_fence_is_lifted_when_dropped_and_only_on_its_own_thread() {
        let (_scratch, dir) = link_dir();
        let project = dir.join("project");
        fs::create_dir_all(&project).unwrap();
        let outside = dir.join("outside.md");
        {
            let _fence = ProjectWrites::fence(&project);
            assert!(atomic_write_file(&outside, "x").is_err());
            let other = std::thread::spawn({
                let outside = outside.clone();
                move || atomic_write_file(&outside, "from another thread\n")
            });
            assert!(other.join().unwrap().is_ok());
        }
        atomic_write_file(&outside, "after\n").unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "after\n");
    }

    #[test]
    fn a_failed_write_is_reported_with_its_note_and_a_jsonc_refusal_stays_skipped() {
        let path = Path::new("/p/settings.json");
        assert_eq!(
            reported(path, Ok(FileAction::Updated)),
            (FileAction::Updated, None)
        );
        assert_eq!(
            reported(path, Err(io::Error::from(io::ErrorKind::PermissionDenied))),
            (
                FileAction::Failed,
                Some(format!(
                    "{} can't be written (permission denied), so CodeGraph left it unchanged. Fix that, then run this again.",
                    path.display()
                ))
            )
        );
        let not_an_object = || io::Error::new(io::ErrorKind::InvalidData, "not an object");
        assert_eq!(
            reported_jsonc(path, Err(not_an_object())),
            (FileAction::Skipped, None)
        );
        assert_eq!(
            removed_jsonc(path, Err(not_an_object())),
            (FileAction::NotFound, None)
        );
        let through = link_write_error(
            path,
            Some(Path::new("/d/settings.json")),
            io::Error::from(io::ErrorKind::NotFound),
        );
        let note = through.to_string();
        assert!(
            note.contains(
                "is a link to /d/settings.json, which can't be written (its folder does not exist)"
            ),
            "{note}"
        );
        assert_eq!(
            reported_jsonc(path, Err(through)),
            (FileAction::Failed, Some(note))
        );
    }

    #[test]
    fn a_missing_folder_is_named_by_its_path_with_dots_folded() {
        assert_eq!(
            lexically_normal(Path::new("/a/b/../c/./d")),
            PathBuf::from("/a/c/d")
        );
        assert_eq!(lexically_normal(Path::new("../x")), PathBuf::from("../x"));
    }
}
