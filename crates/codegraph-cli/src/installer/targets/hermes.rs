//! Hermes Agent target. Ports `upstream installer/targets/hermes.ts`.
//!
//! Hermes reads MCP servers from `$HERMES_HOME/config.yaml` under the top-level
//! `mcp_servers` key. We add one entry, `mcp_servers.codegraph` running
//! `codegraph serve --mcp`, and nothing else: in particular no
//! `platform_toolsets` entry (upstream #2774). With no MCP server named in a
//! platform's list, Hermes loads every enabled MCP server on that platform;
//! naming one, as `<server>` or `mcp-<server>`, turns the list into an
//! allowlist of the servers named. Earlier installs appended `mcp-codegraph` to
//! `platform_toolsets.cli`: Hermes up to 0.22.2 reported it as an unknown
//! toolset on every start, and 0.22.4 reads it as naming codegraph, which hides
//! every other MCP server from CLI sessions. Install takes that line out again
//! ([`heal_cli_toolset_entry`]).
//!
//! An existing `mcp_servers.codegraph` entry belongs to the user: its values (an
//! absolute command path, timeouts, `enabled: false`, env) are never rewritten,
//! and a block entry missing `command` or `args` gets just those.
//!
//! The file is edited as text, line by line, the way the upstream does (no YAML
//! dependency), so comments and formatting survive, the file keeps its line
//! breaks, and it is written only when something changed. Global-only.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;

use super::super::shared::{TextRead, atomic_write_file, read_text_file, reported};
use super::super::types::{
    AgentTarget, DetectionResult, FileAction, FileWrite, InstallContext, InstallOptions, Location,
    TargetId, WriteResult,
};

pub struct HermesTarget;

fn hermes_home(ctx: &InstallContext) -> PathBuf {
    ctx.hermes_home
        .clone()
        .unwrap_or_else(|| ctx.home.join(".hermes"))
}
fn config_path(ctx: &InstallContext) -> PathBuf {
    hermes_home(ctx).join("config.yaml")
}

/// The config's text for detection, which only reads it: empty when the file
/// is missing or can't be read as UTF-8 text. Install and uninstall leave such
/// a file alone ([`read_text_file`]).
fn read_text(file: &Path) -> String {
    match read_text_file(file) {
        TextRead::Text(content) => content,
        TextRead::Missing | TextRead::Unreadable(_) => String::new(),
    }
}

impl AgentTarget for HermesTarget {
    fn id(&self) -> TargetId {
        TargetId::Hermes
    }
    fn display_name(&self) -> &'static str {
        "Hermes Agent"
    }
    fn supports_location(&self, loc: Location) -> bool {
        loc == Location::Global
    }

    fn detect(&self, ctx: &InstallContext, loc: Location) -> DetectionResult {
        if loc != Location::Global {
            return DetectionResult::default();
        }
        let file = config_path(ctx);
        let content = read_text(&file);
        let installed = hermes_home(ctx).exists() || file.exists();
        DetectionResult {
            installed,
            already_configured: has_codegraph_mcp_server(&content),
        }
    }

    // Ports hermesTarget.install (hermes.ts:64).
    fn install(&self, ctx: &InstallContext, loc: Location, _opts: InstallOptions) -> WriteResult {
        if loc != Location::Global {
            return WriteResult {
                files: Vec::new(),
                notes: vec![
                    "Hermes Agent uses $HERMES_HOME/config.yaml; re-run with --location=global."
                        .to_string(),
                ],
            };
        }
        let (file, mut notes) = write_hermes_config(ctx);
        if !file.action.left_alone() {
            notes.push("Start a new Hermes session for MCP changes to take effect.".to_string());
        }
        WriteResult {
            files: vec![file],
            notes,
        }
    }

    // Ports hermesTarget.uninstall (hermes.ts:78).
    fn uninstall(&self, ctx: &InstallContext, loc: Location) -> WriteResult {
        if loc != Location::Global {
            return WriteResult::default();
        }
        let file = config_path(ctx);
        let content = match read_text_file(&file) {
            TextRead::Text(content) => content,
            TextRead::Missing => {
                return WriteResult {
                    files: vec![FileWrite {
                        path: file,
                        action: FileAction::NotFound,
                    }],
                    notes: Vec::new(),
                };
            }
            TextRead::Unreadable(note) => {
                return WriteResult {
                    files: vec![FileWrite {
                        path: file,
                        action: FileAction::Skipped,
                    }],
                    notes: vec![note],
                };
            }
        };

        let mut text = split_text(&content);
        let mut notes = Vec::new();
        let mut removed = false;
        match find_codegraph_server(&text.lines) {
            Some(server) if server.in_flow_parent => notes.push(format!(
                "{} sets mcp_servers.codegraph inside a one-line mcp_servers mapping (line {}), which CodeGraph can't edit safely. Remove it from there yourself.",
                file.display(),
                server.child.line + 1
            )),
            Some(server) => {
                text.lines.drain(server.child.line..server.child.end);
                removed = true;
            }
            None => {}
        }
        // The line earlier installs wrote, and `codegraph` (what an install made
        // of it in an allowlist): with the server gone, either names nothing.
        if remove_cli_toolset_entries(&mut text.lines, &["mcp-codegraph", "codegraph"]) {
            removed = true;
        }
        let action = if removed {
            let (action, note) = reported(
                &file,
                atomic_write_file(&file, &join_text(&text)).map(|()| FileAction::Removed),
            );
            notes.extend(note);
            action
        } else {
            FileAction::NotFound
        };
        WriteResult {
            files: vec![FileWrite { path: file, action }],
            notes,
        }
    }

    // Ports hermesTarget.printConfig (hermes.ts:103).
    fn print_config(&self, ctx: &InstallContext, loc: Location) -> String {
        if loc != Location::Global {
            return "# Hermes Agent uses $HERMES_HOME/config.yaml; use --location=global.\n"
                .to_string();
        }
        format!(
            "# Add to {}\n\nmcp_servers:\n{}\n",
            config_path(ctx).display(),
            render_codegraph_server(2).join("\n"),
        )
    }

    fn supports_skills(&self, loc: Location) -> bool {
        loc == Location::Global
    }

    fn skill_dir(&self, ctx: &InstallContext, loc: Location) -> Option<PathBuf> {
        match loc {
            Location::Global => Some(hermes_home(ctx).join("skills")),
            Location::Local => None,
        }
    }
}

// Ports writeHermesConfig (hermes.ts:133). A `mcp_servers` written as a
// one-line mapping that holds other servers can't take CodeGraph's entry
// without being rewritten: the file is skipped, left unchanged, with a note.
// So is a file that can't be read as UTF-8 text.
fn write_hermes_config(ctx: &InstallContext) -> (FileWrite, Vec<String>) {
    let file = config_path(ctx);
    let (existed, before) = match read_text_file(&file) {
        TextRead::Text(content) => (true, content),
        TextRead::Missing => (false, String::new()),
        TextRead::Unreadable(note) => {
            let file = FileWrite {
                path: file,
                action: FileAction::Skipped,
            };
            return (file, vec![note]);
        }
    };
    let mut text = split_text(&before);
    let mut notes = Vec::new();

    let outcome = upsert_codegraph_server(&mut text.lines);
    if outcome == ServerOutcome::Blocked {
        let line = find_top(&text.lines, "mcp_servers").map_or(0, |top| top.line);
        notes.push(format!(
            "{} writes mcp_servers as a one-line mapping (line {}), so CodeGraph can't add its server without rewriting it. Add `codegraph: {{command: codegraph, args: [serve, --mcp]}}` to it yourself, or write mcp_servers as a block, then run this again.",
            file.display(),
            line + 1
        ));
        return (
            FileWrite {
                path: file,
                action: FileAction::Skipped,
            },
            notes,
        );
    }
    if outcome == ServerOutcome::LeftAsWritten
        && let Some(server) = find_codegraph_server(&text.lines)
    {
        notes.push(format!(
            "Left the mcp_servers.codegraph entry in {} (line {}) as you wrote it: CodeGraph only fills in a block-style entry.",
            file.display(),
            server.child.line + 1
        ));
    }

    let toolsets = heal_cli_toolset_entry(&mut text.lines);
    if toolsets == ToolsetOutcome::AllowlistWithoutCodegraph {
        notes.push(format!(
            "platform_toolsets.cli in {} names MCP servers, so CLI sessions load only those. Add `codegraph` to that list to use CodeGraph there.",
            file.display()
        ));
    }

    // Rewrite only what was edited: a file CodeGraph had nothing to change in
    // is left byte for byte as it is.
    if outcome != ServerOutcome::Changed && toolsets != ToolsetOutcome::Changed {
        return (
            FileWrite {
                path: file,
                action: FileAction::Unchanged,
            },
            notes,
        );
    }
    let action = if existed {
        FileAction::Updated
    } else {
        FileAction::Created
    };
    let (action, note) = reported(
        &file,
        atomic_write_file(&file, &join_text(&text)).map(|()| action),
    );
    notes.extend(note);
    (FileWrite { path: file, action }, notes)
}

// --- Line-level YAML: just the shapes Hermes and its users write for these keys.

/// A file's lines (without their line breaks), the line break it uses, and
/// the byte-order mark it starts with, if any.
struct Text {
    lines: Vec<String>,
    eol: &'static str,
    bom: &'static str,
}

/// Split on `\r\n`, `\r` or `\n`; the file's line break is its first one. A
/// byte-order mark at the start is kept apart, so the first line reads like
/// any other, and [`join_text`] writes it back in front.
fn split_text(content: &str) -> Text {
    let (bom, content) = match content.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", content),
    };
    let eol = match content.find(['\r', '\n']) {
        Some(at) if content[at..].starts_with("\r\n") => "\r\n",
        _ => "\n",
    };
    let mut lines = Vec::new();
    if !content.is_empty() {
        let mut rest = content;
        while let Some(at) = rest.find(['\r', '\n']) {
            lines.push(rest[..at].to_string());
            let width = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
            rest = &rest[at + width..];
        }
        lines.push(rest.to_string());
        if lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
    }
    Text { lines, eol, bom }
}

/// The lines joined with the file's own line break, ending with one; no
/// trailing blank lines. The byte-order mark the file started with comes
/// first.
fn join_text(text: &Text) -> String {
    let mut lines: &[String] = &text.lines;
    while let Some((last, rest)) = lines.split_last()
        && last.trim().is_empty()
    {
        lines = rest;
    }
    if lines.is_empty() {
        return text.bom.to_string();
    }
    format!("{}{}{}", text.bom, lines.join(text.eol), text.eol)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

/// The value text of a `key: value` remainder with any trailing `# comment`
/// removed; a `#` inside quotes, or not after whitespace, is text.
fn strip_comment(rest: &str) -> &str {
    let mut quote = None;
    let mut previous: Option<char> = None;
    for (at, c) in rest.char_indices() {
        match quote {
            Some(open) => {
                if c == open {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && previous.is_none_or(char::is_whitespace) => {
                return rest[..at].trim();
            }
            None => {}
        }
        previous = Some(c);
    }
    rest.trim()
}

fn unquote(key: &str) -> String {
    if key.len() >= 2 && key.starts_with('"') && key.ends_with('"') {
        let mut out = String::new();
        let mut chars = key[1..key.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c == '\\'
                && let Some(escaped) = chars.next()
            {
                out.push(escaped);
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if key.len() >= 2 && key.starts_with('\'') && key.ends_with('\'') {
        return key[1..key.len() - 1].replace("''", "'");
    }
    key.to_string()
}

/// One `key: value` line: its indent, decoded key and inline value (empty for
/// a block).
struct KeyLine {
    indent: usize,
    key: String,
    value: String,
}

/// `  key: value` → its indent, decoded key and inline value. Not for
/// `- item` lines. Ports `parseKeyLine`; the key must be followed by `:` and
/// then a space, a tab or the end of the line.
fn parse_key_line(line: &str) -> Option<KeyLine> {
    static KEY_LINE: OnceLock<Regex> = OnceLock::new();
    let captures = KEY_LINE
        .get_or_init(|| {
            Regex::new(
                r#"^( *)("(?:[^"\\]|\\.)*"|'(?:[^']|'')*'|[^\s#'"\-?:,\[\]{}][^:#]*?|-[^\s:#][^:#]*?)[ \t]*:(.*)$"#,
            )
            .expect("static YAML key-line regex must compile")
        })
        .captures(line)?;
    let rest = captures.get(3).map_or("", |rest| rest.as_str());
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    Some(KeyLine {
        indent: captures[1].len(),
        key: unquote(&captures[2]),
        value: strip_comment(rest).to_string(),
    })
}

/// A column-0 key: its line, inline value, and where the next column-0 key
/// starts.
struct Top {
    line: usize,
    value: String,
    end: usize,
}

fn find_top(lines: &[String], key: &str) -> Option<Top> {
    let (line, value) = lines.iter().enumerate().find_map(|(index, line)| {
        parse_key_line(line)
            .filter(|parsed| parsed.indent == 0 && parsed.key == key)
            .map(|parsed| (index, parsed.value))
    })?;
    let end = (line + 1..lines.len())
        .find(|&index| parse_key_line(&lines[index]).is_some_and(|parsed| parsed.indent == 0))
        .unwrap_or(lines.len());
    Some(Top { line, value, end })
}

/// One past the last indented, non-blank line of a block: where a new child
/// goes.
fn content_end(lines: &[String], start: usize, end: usize) -> usize {
    (start + 1..end)
        .rev()
        .find(|&index| !lines[index].trim().is_empty() && indent_of(&lines[index]) > 0)
        .unwrap_or(start)
        + 1
}

/// A key one level inside a block.
#[derive(Debug)]
struct Child {
    key: String,
    line: usize,
    value: String,
    /// One past the child's last line.
    end: usize,
}

/// The keys one level inside the block `[start, end)`, and the indent they
/// use (`None` when it has none).
fn children_of(lines: &[String], start: usize, end: usize) -> (Option<usize>, Vec<Child>) {
    let stop = content_end(lines, start, end);
    let indent = (start + 1..stop)
        .find(|&index| !is_blank_or_comment(&lines[index]))
        .map(|index| indent_of(&lines[index]))
        .filter(|&indent| indent > 0);
    let Some(indent) = indent else {
        return (None, Vec::new());
    };
    let mut children: Vec<Child> = Vec::new();
    for (index, line) in lines.iter().enumerate().take(stop).skip(start + 1) {
        if let Some(parsed) = parse_key_line(line)
            && parsed.indent == indent
        {
            if let Some(previous) = children.last_mut() {
                previous.end = index;
            }
            children.push(Child {
                key: parsed.key,
                line: index,
                value: parsed.value,
                end: stop,
            });
        }
    }
    // A child's range ends at its last indented line, not on blank lines
    // before the next sibling.
    for child in &mut children {
        while child.end > child.line + 1 && lines[child.end - 1].trim().is_empty() {
            child.end -= 1;
        }
    }
    (Some(indent), children)
}

// --- mcp_servers.codegraph

/// The entry CodeGraph writes into a new install, with its key at `indent`
/// spaces.
fn render_codegraph_server(indent: usize) -> Vec<String> {
    let [a, b, c] = [1, 2, 3].map(|depth| " ".repeat(indent * depth));
    vec![
        format!("{a}codegraph:"),
        format!("{b}command: codegraph"),
        format!("{b}args:"),
        format!("{c}- serve"),
        format!("{c}- --mcp"),
        format!("{b}timeout: 120"),
        format!("{b}connect_timeout: 60"),
        format!("{b}enabled: true"),
    ]
}

/// Where `mcp_servers.codegraph` is written, in any form: a block or a
/// one-line value under a block `mcp_servers`, at whatever indent its siblings
/// use and with its key quoted or not; or inside a one-line `mcp_servers: {…}`
/// mapping (`in_flow_parent`).
struct CodegraphServer {
    child: Child,
    in_flow_parent: bool,
}

fn find_codegraph_server(lines: &[String]) -> Option<CodegraphServer> {
    static MENTIONS_CODEGRAPH: OnceLock<Regex> = OnceLock::new();
    let top = find_top(lines, "mcp_servers")?;
    if !top.value.is_empty() {
        let value = match top.value.strip_prefix('{') {
            Some(rest) => format!(" {rest}"),
            None => top.value.clone(),
        };
        let mentions = MENTIONS_CODEGRAPH
            .get_or_init(|| {
                Regex::new(r#"(?:^|[{,\s])["']?codegraph["']?\s*:"#)
                    .expect("static codegraph-key regex must compile")
            })
            .is_match(&value);
        return mentions.then(|| CodegraphServer {
            child: Child {
                key: "codegraph".to_string(),
                line: top.line,
                value: top.value,
                end: top.line + 1,
            },
            in_flow_parent: true,
        });
    }
    let (_, children) = children_of(lines, top.line, top.end);
    children
        .into_iter()
        .find(|child| child.key == "codegraph")
        .map(|child| CodegraphServer {
            child,
            in_flow_parent: false,
        })
}

fn has_codegraph_mcp_server(content: &str) -> bool {
    find_codegraph_server(&split_text(content).lines).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServerOutcome {
    Changed,
    Unchanged,
    /// A codegraph entry inside a one-line `mcp_servers` mapping.
    LeftAsWritten,
    /// A one-line `mcp_servers` mapping holding other servers.
    Blocked,
}

/// Add the codegraph server when the file has none. An existing entry is the
/// user's: nothing in it is changed, except that a block-style entry missing
/// `command` or `args` (it can't start without them) gets CodeGraph's.
fn upsert_codegraph_server(lines: &mut Vec<String>) -> ServerOutcome {
    let Some(top) = find_top(lines, "mcp_servers") else {
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push("mcp_servers:".to_string());
        lines.extend(render_codegraph_server(2));
        return ServerOutcome::Changed;
    };

    if !top.value.is_empty() {
        if find_codegraph_server(lines).is_some() {
            return ServerOutcome::LeftAsWritten;
        }
        // An empty one-line value (`{}`, `null`, `~`) is rewritten as a block;
        // any other one-line mapping holds the user's servers and is never
        // rewritten.
        let empty_braces = top
            .value
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            .is_some_and(|inner| inner.trim().is_empty());
        if !(empty_braces || matches!(top.value.as_str(), "null" | "Null" | "NULL" | "~")) {
            return ServerOutcome::Blocked;
        }
        let mut block = vec!["mcp_servers:".to_string()];
        block.extend(render_codegraph_server(2));
        lines.splice(top.line..=top.line, block);
        return ServerOutcome::Changed;
    }

    let (indent, children) = children_of(lines, top.line, top.end);
    let Some(existing) = children.iter().find(|child| child.key == "codegraph") else {
        let at = content_end(lines, top.line, top.end);
        lines.splice(at..at, render_codegraph_server(indent.unwrap_or(2)));
        return ServerOutcome::Changed;
    };
    if !existing.value.is_empty() {
        return ServerOutcome::Unchanged;
    }

    let (own_indent, own_children) = children_of(lines, existing.line, existing.end);
    let key_indent = " ".repeat(own_indent.unwrap_or(indent.unwrap_or(2) * 2));
    let has = |key: &str| own_children.iter().any(|child| child.key == key);
    let mut missing = Vec::new();
    if !has("command") {
        missing.push(format!("{key_indent}command: codegraph"));
    }
    if !has("args") {
        missing.push(format!("{key_indent}args: [serve, --mcp]"));
    }
    if missing.is_empty() {
        return ServerOutcome::Unchanged;
    }
    let at = content_end(lines, existing.line, existing.end);
    lines.splice(at..at, missing);
    ServerOutcome::Changed
}

// --- platform_toolsets.cli

/// A `- item` line's text after the dash and its spaces.
fn list_item(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ').strip_prefix('-')?;
    let value = rest.trim_start_matches(' ');
    (value.len() < rest.len()).then_some(value)
}

/// Each `- item` line of the block-style `platform_toolsets.cli` list and its
/// unquoted value; `None` when the list is absent or written on one line.
fn cli_list(lines: &[String]) -> Option<Vec<(usize, String)>> {
    let top = find_top(lines, "platform_toolsets")?;
    if !top.value.is_empty() {
        return None;
    }
    let (_, children) = children_of(lines, top.line, top.end);
    let cli = children.into_iter().find(|child| child.key == "cli")?;
    if !cli.value.is_empty() {
        return None;
    }
    Some(
        (cli.line + 1..cli.end)
            .filter_map(|index| {
                list_item(&lines[index]).map(|item| (index, unquote(strip_comment(item))))
            })
            .collect(),
    )
}

/// The names of the servers under a block-style `mcp_servers`.
fn server_names(lines: &[String]) -> HashSet<String> {
    let Some(top) = find_top(lines, "mcp_servers").filter(|top| top.value.is_empty()) else {
        return HashSet::new();
    };
    children_of(lines, top.line, top.end)
        .1
        .into_iter()
        .map(|child| child.key)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolsetOutcome {
    Unchanged,
    Changed,
    AllowlistWithoutCodegraph,
}

/// Take out the `- mcp-codegraph` line earlier installs appended to
/// `platform_toolsets.cli`. When the list names no other MCP server, the line
/// is removed, so every enabled server loads again. When it names others too
/// (an allowlist the user keeps), it becomes `- codegraph`, the spelling every
/// Hermes version reads as naming the server, so CodeGraph stays in it.
/// Reports an allowlist that doesn't include CodeGraph.
fn heal_cli_toolset_entry(lines: &mut Vec<String>) -> ToolsetOutcome {
    let Some(items) = cli_list(lines) else {
        return ToolsetOutcome::Unchanged;
    };
    let servers = server_names(lines);
    let others_named = items
        .iter()
        .any(|(_, value)| names_other_server(value, &servers));
    let ours: Vec<usize> = items
        .iter()
        .filter(|(_, value)| value == "mcp-codegraph")
        .map(|(line, _)| *line)
        .collect();
    let bare = items.iter().any(|(_, value)| value == "codegraph");

    let Some((&keep, drop)) = ours.split_first() else {
        return if others_named && !bare {
            ToolsetOutcome::AllowlistWithoutCodegraph
        } else {
            ToolsetOutcome::Unchanged
        };
    };
    for &line in drop.iter().rev() {
        lines.remove(line);
    }
    if others_named && !bare {
        let indent = indent_of(&lines[keep]);
        lines[keep] = format!("{}- codegraph", &lines[keep][..indent]);
    } else {
        lines.remove(keep);
    }
    ToolsetOutcome::Changed
}

/// Whether a `platform_toolsets.cli` item names an MCP server other than
/// codegraph, as `<server>` or `mcp-<server>`.
fn names_other_server(value: &str, servers: &HashSet<String>) -> bool {
    let name = if servers.contains(value) {
        Some(value)
    } else {
        value
            .strip_prefix("mcp-")
            .filter(|name| servers.contains(*name))
    };
    name.is_some_and(|name| name != "codegraph")
}

/// Remove `- <name>` lines for any of `values` from `platform_toolsets.cli`;
/// `true` when one was.
fn remove_cli_toolset_entries(lines: &mut Vec<String>, values: &[&str]) -> bool {
    let Some(items) = cli_list(lines) else {
        return false;
    };
    let mut removed = false;
    for (line, value) in items.iter().rev() {
        if values.contains(&value.as_str()) {
            lines.remove(*line);
            removed = true;
        }
    }
    removed
}

pub static HERMES_TARGET: HermesTarget = HermesTarget;

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn ctx_with_home(home: PathBuf) -> InstallContext {
        InstallContext {
            home,
            cwd: PathBuf::from("/tmp/cwd"),
            app_data: None,
            xdg_config_home: None,
            hermes_home: None,
            claude_config_dir: None,
            codex_home: None,
            zuno_home: None,
        }
    }

    struct TempHermes {
        base: PathBuf,
        ctx: InstallContext,
    }

    impl TempHermes {
        fn new(label: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "cg-hermes-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&base).unwrap();
            let ctx = InstallContext {
                home: base.join("home"),
                cwd: base.join("cwd"),
                app_data: None,
                xdg_config_home: None,
                hermes_home: Some(base.join("hermes")),
                claude_config_dir: None,
                codex_home: None,
                zuno_home: None,
            };
            Self { base, ctx }
        }
        fn config(&self) -> PathBuf {
            config_path(&self.ctx)
        }
        fn read(&self) -> String {
            fs::read_to_string(self.config()).unwrap()
        }
    }

    impl Drop for TempHermes {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn install_creates_config_with_mcp_server_and_no_toolset() {
        let fx = TempHermes::new("install-create");
        let target = HermesTarget;

        let detect = target.detect(&fx.ctx, Location::Global);
        assert!(!detect.installed);
        assert!(!detect.already_configured);

        let result = target.install(
            &fx.ctx,
            Location::Global,
            InstallOptions {
                auto_allow: false,
                front_load_hook: false,
            },
        );
        assert_eq!(result.files.len(), 1);
        assert_eq!(result.files[0].action, FileAction::Created);
        assert!(!result.notes.is_empty());

        let content = fx.read();
        assert!(content.contains("mcp_servers:"));
        assert!(content.contains("  codegraph:"));
        assert!(content.contains("    command: codegraph"));
        assert!(content.contains("      - serve"));
        assert!(content.contains("      - --mcp"));
        assert!(!content.contains("platform_toolsets:"));
        assert!(!content.contains("hermes-cli"));
        assert!(!content.contains("mcp-codegraph"));
        assert!(content.ends_with('\n'));

        let detect = target.detect(&fx.ctx, Location::Global);
        assert!(detect.installed);
        assert!(detect.already_configured);
    }

    #[test]
    fn install_is_idempotent() {
        let fx = TempHermes::new("idempotent");
        let target = HermesTarget;
        let opts = InstallOptions {
            auto_allow: false,
            front_load_hook: false,
        };

        target.install(&fx.ctx, Location::Global, opts);
        let first = fx.read();
        let second_result = target.install(&fx.ctx, Location::Global, opts);
        assert_eq!(second_result.files[0].action, FileAction::Unchanged);
        assert_eq!(fx.read(), first, "re-install must not churn");
        assert_eq!(first.matches("  codegraph:").count(), 1);
        assert_eq!(first.matches("- mcp-codegraph").count(), 0);
    }

    #[test]
    fn install_preserves_existing_config_and_adds_only_the_server() {
        let fx = TempHermes::new("preserve");
        let target = HermesTarget;
        fs::create_dir_all(fx.config().parent().unwrap()).unwrap();
        fs::write(
            fx.config(),
            "log_level: info\n\nmcp_servers:\n  other:\n    command: foo\n\nplatform_toolsets:\n  cli:\n    - hermes-cli\n",
        )
        .unwrap();

        target.install(
            &fx.ctx,
            Location::Global,
            InstallOptions {
                auto_allow: false,
                front_load_hook: false,
            },
        );
        let content = fx.read();
        assert!(content.contains("log_level: info"));
        assert!(content.contains("  other:"));
        assert!(content.contains("  codegraph:"));
        assert!(content.contains("platform_toolsets:\n  cli:\n    - hermes-cli\n"));
        assert!(!content.contains("mcp-codegraph"));
    }

    #[test]
    fn uninstall_removes_codegraph_preserving_siblings() {
        let fx = TempHermes::new("uninstall");
        let target = HermesTarget;
        fs::create_dir_all(fx.config().parent().unwrap()).unwrap();
        fs::write(fx.config(), "mcp_servers:\n  other:\n    command: foo\n").unwrap();

        target.install(
            &fx.ctx,
            Location::Global,
            InstallOptions {
                auto_allow: false,
                front_load_hook: false,
            },
        );
        assert!(fx.read().contains("  codegraph:"));

        let removed = target.uninstall(&fx.ctx, Location::Global);
        assert_eq!(removed.files[0].action, FileAction::Removed);
        let content = fx.read();
        assert!(!content.contains("  codegraph:"));
        assert!(!content.contains("- mcp-codegraph"));
        assert!(content.contains("  other:"), "sibling server preserved");
    }

    #[test]
    fn uninstall_missing_file_is_not_found() {
        let fx = TempHermes::new("uninstall-missing");
        let target = HermesTarget;
        let result = target.uninstall(&fx.ctx, Location::Global);
        assert_eq!(result.files[0].action, FileAction::NotFound);
    }

    #[test]
    fn uninstall_config_without_codegraph_is_not_found() {
        let fx = TempHermes::new("uninstall-absent");
        let target = HermesTarget;
        fs::create_dir_all(fx.config().parent().unwrap()).unwrap();
        fs::write(fx.config(), "log_level: info\n").unwrap();
        let result = target.uninstall(&fx.ctx, Location::Global);
        assert_eq!(result.files[0].action, FileAction::NotFound);
        assert_eq!(fx.read(), "log_level: info\n");
    }

    #[test]
    fn local_location_is_rejected_for_all_ops() {
        let fx = TempHermes::new("local-reject");
        let target = HermesTarget;
        assert!(!target.supports_location(Location::Local));

        let install = target.install(
            &fx.ctx,
            Location::Local,
            InstallOptions {
                auto_allow: false,
                front_load_hook: false,
            },
        );
        assert!(install.files.is_empty());
        assert!(install.notes[0].contains("--location=global"));

        let uninstall = target.uninstall(&fx.ctx, Location::Local);
        assert!(uninstall.files.is_empty());

        let detect = target.detect(&fx.ctx, Location::Local);
        assert!(!detect.installed);

        let printed = target.print_config(&fx.ctx, Location::Local);
        assert!(printed.contains("--location=global"));
    }

    #[test]
    fn print_config_global_shows_block_and_no_toolset() {
        let fx = TempHermes::new("print");
        let target = HermesTarget;
        let out = target.print_config(&fx.ctx, Location::Global);
        assert!(out.contains("mcp_servers:"));
        assert!(out.contains("codegraph:"));
        assert!(out.contains("command: codegraph"));
        assert!(!out.contains("platform_toolsets:"));
        assert!(!out.contains("hermes-cli"));
        assert!(!out.contains("mcp-codegraph"));
        assert!(out.contains(&config_path(&fx.ctx).display().to_string()));
    }

    #[test]
    fn default_hermes_home_when_env_unset() {
        let ctx = ctx_with_home(PathBuf::from("/tmp/h"));
        assert_eq!(hermes_home(&ctx), PathBuf::from("/tmp/h/.hermes"));
        assert_eq!(
            config_path(&ctx),
            PathBuf::from("/tmp/h/.hermes/config.yaml")
        );
    }

    /// Run the server upsert on `content` the way install does.
    fn upsert_server(content: &str) -> (ServerOutcome, String) {
        let mut text = split_text(content);
        let outcome = upsert_codegraph_server(&mut text.lines);
        (outcome, join_text(&text))
    }

    #[test]
    fn crlf_input_keeps_crlf() {
        let (_, out) = upsert_server("mcp_servers:\r\n  other:\r\n    command: foo\r\n");
        assert_eq!(out.matches('\n').count(), out.matches("\r\n").count());
        assert!(out.contains("  codegraph:\r\n"));
        assert!(out.contains("  other:\r\n"));
    }

    #[test]
    fn parse_key_line_reads_key_shapes() {
        let read = |line: &str| parse_key_line(line).map(|k| (k.indent, k.key, k.value));
        let key = |indent: usize, key: &str, value: &str| {
            Some((indent, key.to_string(), value.to_string()))
        };
        assert_eq!(read("mcp_servers:"), key(0, "mcp_servers", ""));
        assert_eq!(read("key: # comment"), key(0, "key", ""));
        assert_eq!(read("_private:"), key(0, "_private", ""));
        assert_eq!(read("with-dash:"), key(0, "with-dash", ""));
        assert_eq!(read("  indented:"), key(2, "indented", ""));
        assert_eq!(read("key: value"), key(0, "key", "value"));
        assert_eq!(read("1nvalid:"), key(0, "1nvalid", ""));
        assert_eq!(read("\"quoted key\": x # note"), key(0, "quoted key", "x"));
        assert_eq!(read("url: http://x"), key(0, "url", "http://x"));
        assert_eq!(read("- item"), None);
        assert_eq!(read(""), None);
        assert_eq!(read("nocolon"), None);
        assert_eq!(read("a:b"), None);
    }

    #[test]
    fn upsert_mcp_server_keeps_a_divergent_existing_entry() {
        let existing = "mcp_servers:\n  codegraph:\n    command: OLD\n";
        let (outcome, out) = upsert_server(existing);
        assert_eq!(
            out,
            "mcp_servers:\n  codegraph:\n    command: OLD\n    args: [serve, --mcp]\n"
        );
        assert_eq!(
            outcome,
            ServerOutcome::Changed,
            "only the missing args are added"
        );
        assert_eq!(out.matches("  codegraph:").count(), 1);
    }

    /// Run the toolset heal on `content` the way install does.
    fn heal_toolsets(content: &str) -> (ToolsetOutcome, String) {
        let mut text = split_text(content);
        let outcome = heal_cli_toolset_entry(&mut text.lines);
        (outcome, join_text(&text))
    }

    #[test]
    fn heal_never_creates_a_cli_list() {
        let existing = "platform_toolsets:\n  other:\n    - thing\n";
        assert_eq!(
            heal_toolsets(existing),
            (ToolsetOutcome::Unchanged, existing.to_string())
        );
    }

    #[test]
    fn heal_never_appends_to_an_existing_cli_list() {
        let existing = "platform_toolsets:\n  cli:\n    - hermes-cli\n";
        assert_eq!(
            heal_toolsets(existing),
            (ToolsetOutcome::Unchanged, existing.to_string())
        );
    }

    #[test]
    fn heal_removes_the_mcp_codegraph_entry_an_older_install_added() {
        let existing = "platform_toolsets:\n  cli:\n    - hermes-cli\n    - mcp-codegraph\n";
        let (outcome, out) = heal_toolsets(existing);
        assert_eq!(out, "platform_toolsets:\n  cli:\n    - hermes-cli\n");
        assert_eq!(outcome, ToolsetOutcome::Changed);
    }

    #[test]
    fn remove_toolset_absent_entry_returns_unchanged() {
        for existing in [
            "platform_toolsets:\n  cli:\n    - hermes-cli\n",
            "log_level: info\n",
        ] {
            let mut text = split_text(existing);
            assert!(!remove_cli_toolset_entries(
                &mut text.lines,
                &["mcp-codegraph", "codegraph"]
            ));
            assert_eq!(join_text(&text), existing);
        }
    }

    #[test]
    fn remove_mcp_server_absent_returns_unchanged() {
        assert!(find_codegraph_server(&split_text("log_level: info\n").lines).is_none());
        let no_child = "mcp_servers:\n  other:\n    command: foo\n";
        assert!(find_codegraph_server(&split_text(no_child).lines).is_none());
    }

    #[test]
    fn has_codegraph_mcp_server_detects_presence() {
        assert!(has_codegraph_mcp_server(
            "mcp_servers:\n  codegraph:\n    command: codegraph\n"
        ));
        assert!(!has_codegraph_mcp_server(
            "mcp_servers:\n  other:\n    x: 1\n"
        ));
        assert!(!has_codegraph_mcp_server("log_level: info\n"));
    }

    #[test]
    fn upsert_appends_block_when_no_top_level_key() {
        let (outcome, out) = upsert_server("log_level: info\n");
        assert_eq!(outcome, ServerOutcome::Changed);
        assert!(out.contains("log_level: info"));
        assert!(out.contains("mcp_servers:"));
        assert!(out.contains("  codegraph:"));
        let (toolsets, healed) = heal_toolsets(&out);
        assert_eq!((toolsets, healed), (ToolsetOutcome::Unchanged, out));
    }

    // --- No toolset entry, and the user's MCP entry is theirs ---
    //
    // Install appended `mcp-codegraph` to `platform_toolsets.cli`. Hermes up to
    // 0.22.2 rejects that name at startup, and 0.22.4 reads it as naming
    // codegraph, which turns the list into an MCP allowlist and hides every
    // other server from CLI sessions. A list that names no MCP server loads
    // every enabled one, so no entry is needed. Install also replaced a
    // `mcp_servers.codegraph` block that differed from the template, undoing
    // an absolute command path, timeouts, `enabled: false` and env.

    const OTHERS: &str =
        "mcp_servers:\n  agentmail:\n    command: npx\n    args:\n    - -y\n    - agentmail-mcp\n";
    const ENTRY: &str = concat!(
        "  codegraph:\n",
        "    command: codegraph\n",
        "    args:\n",
        "      - serve\n",
        "      - --mcp\n",
        "    timeout: 120\n",
        "    connect_timeout: 60\n",
        "    enabled: true\n",
    );

    fn opts() -> InstallOptions {
        InstallOptions {
            auto_allow: false,
            front_load_hook: false,
        }
    }

    impl TempHermes {
        fn write(&self, text: &str) {
            fs::create_dir_all(self.config().parent().unwrap()).unwrap();
            fs::write(self.config(), text).unwrap();
        }
        fn install(&self) -> WriteResult {
            HermesTarget.install(&self.ctx, Location::Global, opts())
        }
        fn uninstall(&self) -> WriteResult {
            HermesTarget.uninstall(&self.ctx, Location::Global)
        }
        fn configured(&self) -> bool {
            HermesTarget
                .detect(&self.ctx, Location::Global)
                .already_configured
        }
    }

    /// Lines that hold a `codegraph` key, however it is quoted.
    fn codegraph_keys(text: &str) -> usize {
        text.lines()
            .filter(|line| {
                let key = line.trim_start().trim_start_matches(['"', '\'']);
                key.strip_prefix("codegraph")
                    .map(|rest| rest.trim_start_matches(['"', '\'']).trim_start())
                    .is_some_and(|rest| rest.starts_with(':'))
            })
            .count()
    }

    #[test]
    fn a_fresh_install_writes_the_server_and_no_platform_toolsets() {
        let fx = TempHermes::new("fresh-no-toolsets");
        fx.install();
        assert_eq!(fx.read(), format!("mcp_servers:\n{ENTRY}"));
        assert_eq!(fx.install().files[0].action, FileAction::Unchanged);
        assert!(
            !HermesTarget
                .print_config(&fx.ctx, Location::Global)
                .contains("platform_toolsets")
        );
    }

    #[test]
    fn install_adds_the_server_and_leaves_platform_toolsets_alone() {
        let fx = TempHermes::new("leave-toolsets");
        let toolsets =
            "platform_toolsets:\n  cli:\n    - hermes-cli\n  discord:\n    - hermes-discord\n";
        fx.write(&format!(
            "model:\n  default: qwen-3.7\nmcp_servers:\n  other:\n    command: other\n{toolsets}"
        ));

        let result = fx.install();
        let body = fx.read();
        assert!(body.contains("model:\n  default: qwen-3.7"));
        assert!(body.contains(
            "mcp_servers:\n  other:\n    command: other\n  codegraph:\n    command: codegraph"
        ));
        assert!(body.ends_with(toolsets), "no toolset entry:\n{body}");
        assert!(!body.contains("mcp-codegraph"));
        assert_eq!(result.files[0].action, FileAction::Updated);
        assert_eq!(fx.install().files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn the_mcp_codegraph_line_an_earlier_install_added_is_taken_out() {
        let fx = TempHermes::new("heal-toolset");
        let healed = format!(
            "model: big\n{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n  - hermes-cli\n  - browser\n"
        );
        fx.write(&format!("{healed}  - mcp-codegraph\n"));
        let first = fx.install();
        assert_eq!(fx.read(), healed);
        assert_eq!(first.files[0].action, FileAction::Updated);
        assert_eq!(fx.install().files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn a_toolset_line_the_user_removed_is_not_put_back_and_the_file_is_not_rewritten() {
        let fx = TempHermes::new("no-put-back");
        let text =
            format!("model: big\n{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n  - hermes-cli\n");
        fx.write(&text);
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(fx.config())
            .unwrap()
            .set_modified(old)
            .unwrap();

        let result = fx.install();

        assert_eq!(fx.read(), text);
        assert_eq!(
            fs::metadata(fx.config()).unwrap().modified().unwrap(),
            old,
            "a file with nothing to change is not written"
        );
        assert_eq!(result.files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn in_an_allowlist_mcp_codegraph_becomes_codegraph() {
        let fx = TempHermes::new("allowlist-rename");
        fx.write(&format!(
            "{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n    - hermes-cli\n    - agentmail\n    - mcp-codegraph # added by codegraph\n"
        ));
        fx.install();
        assert_eq!(
            fx.read(),
            format!(
                "{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n    - hermes-cli\n    - agentmail\n    - codegraph\n"
            )
        );
    }

    #[test]
    fn an_allowlist_that_leaves_codegraph_out_is_left_alone_with_a_note() {
        let fx = TempHermes::new("allowlist-note");
        let text =
            format!("{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n  - hermes-cli\n  - agentmail\n");
        fx.write(&text);
        let result = fx.install();
        assert_eq!(fx.read(), text);
        let notes = result.notes.join("\n");
        assert!(
            notes.contains(&format!(
                "platform_toolsets.cli in {} names MCP servers, so CLI sessions load only those. Add `codegraph`",
                fx.config().display()
            )),
            "{notes}"
        );
        assert_eq!(result.files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn a_customized_entry_is_kept_byte_for_byte() {
        let fx = TempHermes::new("customized");
        let text = format!(
            "model: big\n{OTHERS}  codegraph:\n    command: /home/u/.local/bin/codegraph\n    args: [serve, --mcp]\n    timeout: 300\n    connect_timeout: 90\n    enabled: false\n    env:\n      CODEGRAPH_MCP_TOOLS: all\n"
        );
        fx.write(&text);
        assert!(fx.configured());
        let result = fx.install();
        assert_eq!(fx.read(), text);
        assert_eq!(result.files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn an_entry_missing_command_or_args_gets_only_those_at_its_own_indent() {
        let fx = TempHermes::new("fill-missing");
        fx.write("mcp_servers:\n  codegraph:\n    enabled: true\n    timeout: 300\n");
        fx.install();
        assert_eq!(
            fx.read(),
            "mcp_servers:\n  codegraph:\n    enabled: true\n    timeout: 300\n    command: codegraph\n    args: [serve, --mcp]\n"
        );
    }

    #[test]
    fn a_four_space_indented_mcp_servers_gets_the_new_entry_at_four_spaces() {
        let fx = TempHermes::new("four-space");
        fx.write("mcp_servers:\n    agentmail:\n        command: npx\n");
        fx.install();
        assert_eq!(
            fx.read(),
            [
                "mcp_servers:",
                "    agentmail:",
                "        command: npx",
                "    codegraph:",
                "        command: codegraph",
                "        args:",
                "            - serve",
                "            - --mcp",
                "        timeout: 120",
                "        connect_timeout: 60",
                "        enabled: true",
                "",
            ]
            .join("\n")
        );
    }

    #[test]
    fn an_entry_written_on_one_line_or_with_a_quoted_key_is_found() {
        for entry in [
            "  codegraph: {command: /opt/bin/codegraph, args: [serve, --mcp]}\n",
            "  \"codegraph\":\n    command: /opt/bin/codegraph\n    args: [serve, --mcp]\n",
        ] {
            let fx = TempHermes::new("one-line-or-quoted");
            let text = format!("mcp_servers:\n{entry}");
            fx.write(&text);
            assert!(fx.configured(), "{entry:?} is detected");
            fx.install();
            assert_eq!(fx.read(), text, "no second codegraph key for {entry:?}");
            fx.uninstall();
            assert_eq!(codegraph_keys(&fx.read()), 0, "uninstall removes {entry:?}");
        }
    }

    #[test]
    fn a_one_line_mcp_servers_mapping_is_refused_and_an_empty_one_becomes_a_block() {
        let fx = TempHermes::new("one-line-mapping");
        let text =
            "model: big\nmcp_servers: {agentmail: {command: npx, args: [-y, agentmail-mcp]}}\n";
        fx.write(text);
        let result = fx.install();
        assert_eq!(fx.read(), text, "nothing changed");
        let notes = result.notes.join("\n");
        assert!(
            notes.contains(&format!(
                "{} writes mcp_servers as a one-line mapping (line 2), so CodeGraph can't add its server without rewriting it",
                fx.config().display()
            )),
            "{notes}"
        );
        assert_eq!(result.files[0].action, FileAction::Skipped);

        fx.write("model: big\nmcp_servers: {}\n");
        fx.install();
        assert_eq!(fx.read(), format!("model: big\nmcp_servers:\n{ENTRY}"));
    }

    #[test]
    fn codegraph_inside_a_one_line_mapping_is_left_as_written_and_uninstall_says_so() {
        let fx = TempHermes::new("one-line-codegraph");
        let text = "mcp_servers: {codegraph: {command: codegraph, args: [serve, --mcp]}}\n";
        fx.write(text);
        assert!(fx.configured());
        let installed = fx.install().notes.join("\n");
        assert!(
            installed.contains(&format!(
                "Left the mcp_servers.codegraph entry in {} (line 1) as you wrote it",
                fx.config().display()
            )),
            "{installed}"
        );
        let removed = fx.uninstall().notes.join("\n");
        assert!(
            removed.contains(
                "inside a one-line mcp_servers mapping (line 1), which CodeGraph can't edit safely"
            ),
            "{removed}"
        );
        assert_eq!(fx.read(), text);
    }

    #[test]
    fn a_crlf_config_stays_crlf() {
        let fx = TempHermes::new("crlf");
        fx.write(
            "model: big\r\nplatform_toolsets:\r\n  cli:\r\n  - hermes-cli\r\n  - mcp-codegraph\r\n",
        );
        fx.install();
        assert_eq!(
            fx.read(),
            format!(
                "model: big\r\nplatform_toolsets:\r\n  cli:\r\n  - hermes-cli\r\n\r\nmcp_servers:\r\n{}",
                ENTRY.replace('\n', "\r\n")
            )
        );
    }

    // The line reader read the first line with a UTF-8 byte-order mark in
    // front of it, so `mcp_servers:` there went unseen: install added a second
    // top-level `mcp_servers`, and a YAML reader keeps only one of the two.
    #[test]
    fn a_byte_order_mark_in_front_of_mcp_servers_hides_nothing_and_stays() {
        let fx = TempHermes::new("bom");
        let text = "\u{feff}mcp_servers:\n  other:\n    command: other\nmodel: big\n";
        fx.write(text);
        assert!(!fx.configured());
        fx.install();
        let body = fx.read();
        assert_eq!(
            body,
            format!("\u{feff}mcp_servers:\n  other:\n    command: other\n{ENTRY}model: big\n")
        );
        let top_level_mcp_servers = body
            .trim_start_matches('\u{feff}')
            .lines()
            .filter(|line| line.starts_with("mcp_servers"))
            .count();
        assert_eq!(top_level_mcp_servers, 1, "{body}");
        assert_eq!(codegraph_keys(&body), 1, "{body}");
        assert!(fx.configured());
        assert_eq!(fx.install().files[0].action, FileAction::Unchanged);

        fx.uninstall();
        assert_eq!(fx.read(), text);

        // Only the first line is read past the mark. At the start of a later
        // line it is part of that line, so the key after it is not
        // mcp_servers and the codegraph entry under it is not found.
        let later = "model: big\n\u{feff}mcp_servers:\n  codegraph:\n    command: x\n";
        assert!(find_top(&split_text(later).lines, "mcp_servers").is_none());
        assert!(!has_codegraph_mcp_server(later));
    }

    #[test]
    fn a_config_that_is_not_utf8_is_skipped_with_a_note_and_left_byte_for_byte() {
        let fx = TempHermes::new("not-utf8");
        let bytes = b"model: big\n# caf\xe9\nmcp_servers:\n  other:\n    command: other\n";
        fs::create_dir_all(fx.config().parent().unwrap()).unwrap();
        fs::write(fx.config(), bytes).unwrap();
        let note = format!(
            "{} is not UTF-8 text, so CodeGraph left it unchanged. Save it as UTF-8, then run this again.",
            fx.config().display()
        );

        let installed = fx.install();
        assert_eq!(installed.files[0].action, FileAction::Skipped);
        assert_eq!(installed.notes, vec![note.clone()]);
        assert_eq!(fs::read(fx.config()).unwrap(), bytes);

        let removed = fx.uninstall();
        assert_eq!(removed.files[0].action, FileAction::Skipped);
        assert_eq!(removed.notes, vec![note]);
        assert_eq!(fs::read(fx.config()).unwrap(), bytes);
    }

    #[test]
    fn uninstall_removes_the_server_and_any_codegraph_toolset_name_and_keeps_the_rest() {
        let fx = TempHermes::new("uninstall-toolset-names");
        fx.write(&format!(
            "{OTHERS}{ENTRY}platform_toolsets:\n  cli:\n  - hermes-cli\n  - agentmail\n  - codegraph\n  telegram:\n  - hermes-telegram\n"
        ));
        fx.uninstall();
        assert_eq!(
            fx.read(),
            format!(
                "{OTHERS}platform_toolsets:\n  cli:\n  - hermes-cli\n  - agentmail\n  telegram:\n  - hermes-telegram\n"
            )
        );
        assert!(!fx.configured());
    }

    // PyYAML's default block style writes list items at the SAME indent as
    // their key (`cli:` and `- hermes-cli` both at indent 2). Install no longer
    // adds to that list, but it still reads it to take out the
    // `- mcp-codegraph` line an earlier install appended there.
    const PYYAML_TOOLSETS: [&str; 14] = [
        "model:",
        "  default: gpt-4o",
        "platform_toolsets:",
        "  cli:",
        "  - hermes-cli",
        "  - browser",
        "  - clarify",
        "  - terminal",
        "  - web",
        "  telegram:",
        "  - hermes-telegram",
        "  discord:",
        "  - hermes-discord",
        "",
    ];

    #[test]
    fn install_reads_the_pyyaml_list_at_the_same_indent() {
        let fx = TempHermes::new("pyyaml-same-indent");
        let lines = PYYAML_TOOLSETS;
        // As an earlier install left it: our entry appended at the items' indent.
        let mut written = lines[..9].to_vec();
        written.push("  - mcp-codegraph");
        written.extend_from_slice(&lines[9..]);
        fx.write(&written.join("\n"));

        fx.install();
        let body = fx.read();
        assert!(!body.contains("mcp-codegraph"), "{body}");
        assert!(body.starts_with(&lines.join("\n")), "{body}");
        assert!(!body.lines().any(|line| line.starts_with("- ")), "{body}");
        assert_eq!(fx.install().files[0].action, FileAction::Unchanged);
    }

    #[test]
    fn uninstall_reverses_the_install_on_a_pyyaml_default_config() {
        let fx = TempHermes::new("pyyaml-round-trip");
        let original = "platform_toolsets:\n  cli:\n  - hermes-cli\n  - browser\n  telegram:\n  - hermes-telegram\n";
        fx.write(original);

        fx.install();
        let installed = fx.read();
        assert!(!installed.contains("mcp-codegraph"), "{installed}");
        assert!(installed.starts_with(original), "{installed}");
        assert!(installed.contains("codegraph:"));

        fx.uninstall();
        let body = fx.read();
        assert!(!body.contains("mcp-codegraph"));
        assert!(!body.contains("command: codegraph"));
        assert!(body.starts_with(original), "{body}");
    }

    #[test]
    fn hermes_skills_are_global_only() {
        // Given the Hermes target with a default hermes_home (~/.hermes).
        let target = HermesTarget;
        let ctx = ctx_with_home(PathBuf::from("/tmp/home"));

        // Then skills are supported ONLY at Global.
        assert!(target.supports_skills(Location::Global));
        assert!(!target.supports_skills(Location::Local));

        // And the Global skill dir is the PARENT `<hermes_home>/skills`.
        let global = target.skill_dir(&ctx, Location::Global).unwrap();
        assert!(global.ends_with(".hermes/skills"));

        // And there is NO Local skill dir.
        assert!(target.skill_dir(&ctx, Location::Local).is_none());
    }

    #[test]
    fn hermes_local_skill_install_returns_unsupported_note() {
        // Given the Hermes target (global-only for skills).
        let target = HermesTarget;
        let ctx = ctx_with_home(PathBuf::from("/tmp/home"));

        // When installing a skill for --location=local via the T3 default.
        let result = target.install_skill(&ctx, Location::Local, false);

        // Then no files are written and a "not supported" note is emitted.
        assert!(result.files.is_empty());
        assert_eq!(result.notes.len(), 1);
        assert!(
            result.notes[0].contains("skills not supported by Hermes Agent for --location=local")
        );
    }
}
