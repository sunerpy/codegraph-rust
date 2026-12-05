//! Hermes Agent target. Ports `upstream installer/targets/hermes.ts`.
//!
//! Hermes reads MCP servers from `$HERMES_HOME/config.yaml` under `mcp_servers`
//! and exposes them as `mcp-<server>` toolsets. We add `mcp_servers.codegraph`
//! and `platform_toolsets.cli: [hermes-cli, mcp-codegraph]`. Done with the same
//! line-based YAML splicing the upstream uses (no YAML dependency). Global-only.

use std::fs;
use std::path::PathBuf;

use super::super::shared::atomic_write_file;
use super::super::types::{
    AgentTarget, DetectionResult, FileAction, FileWrite, InstallContext, InstallOptions, Location,
    TargetId, WriteResult,
};

pub struct HermesTarget;

struct LineRange {
    start: usize,
    end: usize,
}

fn hermes_home(ctx: &InstallContext) -> PathBuf {
    ctx.hermes_home
        .clone()
        .unwrap_or_else(|| ctx.home.join(".hermes"))
}
fn config_path(ctx: &InstallContext) -> PathBuf {
    hermes_home(ctx).join("config.yaml")
}

fn read_text(file: &PathBuf) -> String {
    fs::read_to_string(file).unwrap_or_default()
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

    // Ports hermesTarget.install (hermes.ts:54).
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
        WriteResult {
            files: vec![write_hermes_config(ctx)],
            notes: vec!["Start a new Hermes session for MCP changes to take effect.".to_string()],
        }
    }

    // Ports hermesTarget.uninstall (hermes.ts:67).
    fn uninstall(&self, ctx: &InstallContext, loc: Location) -> WriteResult {
        if loc != Location::Global {
            return WriteResult::default();
        }
        let file = config_path(ctx);
        if !file.exists() {
            return WriteResult {
                files: vec![FileWrite {
                    path: file,
                    action: FileAction::NotFound,
                }],
                notes: Vec::new(),
            };
        }
        let before = read_text(&file);
        let after = remove_codegraph_toolset(&remove_codegraph_mcp_server(&before));
        if after == before {
            return WriteResult {
                files: vec![FileWrite {
                    path: file,
                    action: FileAction::NotFound,
                }],
                notes: Vec::new(),
            };
        }
        let _ = atomic_write_file(&file, &ensure_trailing_newline(&after));
        WriteResult {
            files: vec![FileWrite {
                path: file,
                action: FileAction::Removed,
            }],
            notes: Vec::new(),
        }
    }

    // Ports hermesTarget.printConfig (hermes.ts:83).
    fn print_config(&self, ctx: &InstallContext, loc: Location) -> String {
        if loc != Location::Global {
            return "# Hermes Agent uses $HERMES_HOME/config.yaml; use --location=global.\n"
                .to_string();
        }
        format!(
            "# Add to {}\n\n{}\n\nplatform_toolsets:\n  cli:\n    - hermes-cli\n    - mcp-codegraph\n",
            config_path(ctx).display(),
            render_codegraph_mcp_block().join("\n"),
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

// Ports writeHermesConfig (hermes.ts:123).
fn write_hermes_config(ctx: &InstallContext) -> FileWrite {
    let file = config_path(ctx);
    let existed = file.exists();
    let before = read_text(&file);
    let after_mcp = upsert_codegraph_mcp_server(&before);
    let after = upsert_codegraph_toolset(&after_mcp);
    if after == before {
        return FileWrite {
            path: file,
            action: FileAction::Unchanged,
        };
    }
    let _ = atomic_write_file(&file, &ensure_trailing_newline(&after));
    FileWrite {
        path: file,
        action: if existed {
            FileAction::Updated
        } else {
            FileAction::Created
        },
    }
}

fn ensure_trailing_newline(text: &str) -> String {
    if text.ends_with('\n') {
        text.to_string()
    } else {
        format!("{text}\n")
    }
}

fn split_lines(content: &str) -> Vec<String> {
    content
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(str::to_string)
        .collect()
}

fn join_lines(mut lines: Vec<String>) -> String {
    while lines.last().map(|s| s.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    format!("{}\n", lines.join("\n"))
}

// Ports topLevelRange (hermes.ts:150).
fn top_level_range(lines: &[String], key: &str) -> Option<LineRange> {
    let needle = format!("{key}:");
    let start = lines.iter().position(|l| l.trim() == needle)?;
    let mut end = lines.len();
    for (offset, line) in lines.iter().enumerate().skip(start + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if is_top_level_key_line(line) {
            end = offset;
            break;
        }
    }
    Some(LineRange { start, end })
}

// Matches `^[A-Za-z_][A-Za-z0-9_-]*:\s*(?:#.*)?$` (hermes.ts:157).
fn is_top_level_key_line(line: &str) -> bool {
    let bytes = line.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    let mut i = 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
    {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b':' {
        return false;
    }
    let rest = line[i + 1..].trim_start();
    rest.is_empty() || rest.starts_with('#')
}

// Ports childRange (hermes.ts:165).
fn child_range(lines: &[String], parent: &LineRange, child: &str) -> Option<LineRange> {
    let prefix = format!("  {child}:");
    let mut start = None;
    for (i, line) in lines
        .iter()
        .enumerate()
        .take(parent.end)
        .skip(parent.start + 1)
    {
        if matches_child_header(line, &prefix) {
            start = Some(i);
            break;
        }
    }
    let start = start?;
    let mut end = parent.end;
    for (i, line) in lines.iter().enumerate().take(parent.end).skip(start + 1) {
        if line.trim().is_empty() {
            continue;
        }
        // `^  \S` — two-space indent then a non-space.
        if line.starts_with("  ")
            && line
                .as_bytes()
                .get(2)
                .is_some_and(|b| !b.is_ascii_whitespace())
        {
            end = i;
            break;
        }
    }
    while end > start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    Some(LineRange { start, end })
}

// Matches `^  <child>:\s*(?:#.*)?$`.
fn matches_child_header(line: &str, prefix: &str) -> bool {
    if !line.starts_with(prefix) {
        return false;
    }
    let rest = line[prefix.len()..].trim_start();
    rest.is_empty() || rest.starts_with('#')
}

struct ListChildBlock {
    start: usize,
    end: usize,
    item_indent: String,
}

// Ports listChildBlock (hermes.ts:207).
fn list_child_block(lines: &[String], parent: &LineRange, child: &str) -> Option<ListChildBlock> {
    let prefix = format!("  {child}:");
    let mut start = None;
    for (i, line) in lines
        .iter()
        .enumerate()
        .take(parent.end)
        .skip(parent.start + 1)
    {
        if matches_child_header(line, &prefix) {
            start = Some(i);
            break;
        }
    }
    let start = start?;
    let mut end = parent.end;
    for (i, line) in lines.iter().enumerate().take(parent.end).skip(start + 1) {
        if line.trim().is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent >= 4 {
            continue;
        }
        if indent == 2 && line.starts_with("  - ") {
            continue;
        }
        end = i;
        break;
    }
    while end > start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }

    let mut item_indent = "    ".to_string();
    for line in lines.iter().take(end).skip(start + 1) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("- ") {
            let indent_len = line.len() - trimmed.len();
            if indent_len > 0 {
                item_indent = " ".repeat(indent_len);
                break;
            }
        }
    }
    Some(ListChildBlock {
        start,
        end,
        item_indent,
    })
}

// Ports renderCodeGraphMcpChild (hermes.ts:252).
fn render_codegraph_mcp_child() -> Vec<String> {
    vec![
        "  codegraph:".to_string(),
        "    command: codegraph".to_string(),
        "    args:".to_string(),
        "      - serve".to_string(),
        "      - --mcp".to_string(),
        "    timeout: 120".to_string(),
        "    connect_timeout: 60".to_string(),
        "    enabled: true".to_string(),
    ]
}

// Ports renderCodeGraphMcpBlock (hermes.ts:265).
fn render_codegraph_mcp_block() -> Vec<String> {
    let mut block = vec!["mcp_servers:".to_string()];
    block.extend(render_codegraph_mcp_child());
    block
}

// Ports hasCodeGraphMcpServer (hermes.ts:269).
fn has_codegraph_mcp_server(content: &str) -> bool {
    let lines = split_lines(content);
    top_level_range(&lines, "mcp_servers")
        .map(|parent| child_range(&lines, &parent, "codegraph").is_some())
        .unwrap_or(false)
}

// Ports upsertCodeGraphMcpServer (hermes.ts:275).
fn upsert_codegraph_mcp_server(content: &str) -> String {
    let mut lines = split_lines(content);
    let parent = top_level_range(&lines, "mcp_servers");
    let replacement = render_codegraph_mcp_child();

    let Some(parent) = parent else {
        if lines.last().map(|s| s.is_empty()).unwrap_or(false) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(render_codegraph_mcp_block());
        return join_lines(lines);
    };

    if let Some(child) = child_range(&lines, &parent, "codegraph") {
        let existing = &lines[child.start..child.end];
        if existing == replacement.as_slice() {
            return join_lines(lines);
        }
        lines.splice(child.start..child.end, replacement);
        return join_lines(lines);
    }

    lines.splice(parent.end..parent.end, replacement);
    join_lines(lines)
}

// Ports removeCodeGraphMcpServer (hermes.ts:299).
fn remove_codegraph_mcp_server(content: &str) -> String {
    let mut lines = split_lines(content);
    let Some(parent) = top_level_range(&lines, "mcp_servers") else {
        return content.to_string();
    };
    let Some(child) = child_range(&lines, &parent, "codegraph") else {
        return content.to_string();
    };
    lines.splice(child.start..child.end, std::iter::empty());
    join_lines(lines)
}

// Ports upsertCodeGraphToolset (hermes.ts:308).
fn upsert_codegraph_toolset(content: &str) -> String {
    let mut lines = split_lines(content);
    let parent = top_level_range(&lines, "platform_toolsets");

    let Some(parent) = parent else {
        if lines.last().map(|s| s.is_empty()).unwrap_or(false) {
            lines.pop();
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend([
            "platform_toolsets:".to_string(),
            "  cli:".to_string(),
            "    - hermes-cli".to_string(),
            "    - mcp-codegraph".to_string(),
        ]);
        return join_lines(lines);
    };

    let Some(cli) = list_child_block(&lines, &parent, "cli") else {
        lines.splice(
            parent.end..parent.end,
            [
                "  cli:".to_string(),
                "    - hermes-cli".to_string(),
                "    - mcp-codegraph".to_string(),
            ],
        );
        return join_lines(lines);
    };

    let has_entry = lines[(cli.start + 1)..cli.end]
        .iter()
        .any(|l| l.trim() == "- mcp-codegraph");
    if has_entry {
        return join_lines(lines);
    }
    lines.splice(
        cli.end..cli.end,
        [format!("{}- mcp-codegraph", cli.item_indent)],
    );
    join_lines(lines)
}

// Ports removeCodeGraphToolset (hermes.ts:334).
fn remove_codegraph_toolset(content: &str) -> String {
    let lines = split_lines(content);
    let Some(parent) = top_level_range(&lines, "platform_toolsets") else {
        return content.to_string();
    };
    let Some(cli) = list_child_block(&lines, &parent, "cli") else {
        return content.to_string();
    };
    let has_entry = lines[(cli.start + 1)..cli.end]
        .iter()
        .any(|l| l.trim() == "- mcp-codegraph");
    if !has_entry {
        return content.to_string();
    }
    let next: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(idx, line)| {
            if *idx <= cli.start || *idx >= cli.end {
                return true;
            }
            line.trim() != "- mcp-codegraph"
        })
        .map(|(_, line)| line.clone())
        .collect();
    join_lines(next)
}

pub static HERMES_TARGET: HermesTarget = HermesTarget;

#[cfg(test)]
mod tests {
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
    fn install_creates_config_with_mcp_server_and_toolset() {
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
        assert!(content.contains("platform_toolsets:"));
        assert!(content.contains("    - hermes-cli"));
        assert!(content.contains("    - mcp-codegraph"));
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
        assert_eq!(first.matches("- mcp-codegraph").count(), 1);
    }

    #[test]
    fn install_preserves_existing_config_and_adds_to_existing_sections() {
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
        assert!(content.contains("- hermes-cli"));
        assert!(content.contains("- mcp-codegraph"));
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
    fn print_config_global_shows_block_and_toolset() {
        let fx = TempHermes::new("print");
        let target = HermesTarget;
        let out = target.print_config(&fx.ctx, Location::Global);
        assert!(out.contains("mcp_servers:"));
        assert!(out.contains("codegraph:"));
        assert!(out.contains("command: codegraph"));
        assert!(out.contains("platform_toolsets:"));
        assert!(out.contains("- hermes-cli"));
        assert!(out.contains("- mcp-codegraph"));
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

    #[test]
    fn crlf_input_is_normalized_to_lf() {
        let out = upsert_codegraph_mcp_server("mcp_servers:\r\n  other:\r\n    command: foo\r\n");
        assert!(!out.contains('\r'));
        assert!(out.contains("  codegraph:"));
        assert!(out.contains("  other:"));
    }

    #[test]
    fn is_top_level_key_line_recognizes_shapes() {
        assert!(is_top_level_key_line("mcp_servers:"));
        assert!(is_top_level_key_line("key: # comment"));
        assert!(is_top_level_key_line("_private:"));
        assert!(is_top_level_key_line("with-dash:"));
        assert!(!is_top_level_key_line("  indented:"));
        assert!(!is_top_level_key_line("key: value"));
        assert!(!is_top_level_key_line("- item"));
        assert!(!is_top_level_key_line(""));
        assert!(!is_top_level_key_line("1nvalid:"));
        assert!(!is_top_level_key_line("nocolon"));
    }

    #[test]
    fn upsert_mcp_server_replaces_divergent_existing() {
        let existing = "mcp_servers:\n  codegraph:\n    command: OLD\n";
        let out = upsert_codegraph_mcp_server(existing);
        assert!(out.contains("    command: codegraph"));
        assert!(!out.contains("OLD"));
        assert_eq!(out.matches("  codegraph:").count(), 1);
    }

    #[test]
    fn upsert_toolset_creates_cli_when_parent_lacks_it() {
        let existing = "platform_toolsets:\n  other:\n    - thing\n";
        let out = upsert_codegraph_toolset(existing);
        assert!(out.contains("  cli:"));
        assert!(out.contains("    - hermes-cli"));
        assert!(out.contains("    - mcp-codegraph"));
        assert!(out.contains("  other:"));
    }

    #[test]
    fn upsert_toolset_appends_to_existing_cli_list() {
        let existing = "platform_toolsets:\n  cli:\n    - hermes-cli\n";
        let out = upsert_codegraph_toolset(existing);
        assert_eq!(out.matches("- mcp-codegraph").count(), 1);
        assert!(out.contains("- hermes-cli"));
    }

    #[test]
    fn upsert_toolset_idempotent_when_entry_present() {
        let existing = "platform_toolsets:\n  cli:\n    - hermes-cli\n    - mcp-codegraph\n";
        let out = upsert_codegraph_toolset(existing);
        assert_eq!(out.matches("- mcp-codegraph").count(), 1);
    }

    #[test]
    fn remove_toolset_absent_entry_returns_unchanged() {
        let existing = "platform_toolsets:\n  cli:\n    - hermes-cli\n";
        assert_eq!(remove_codegraph_toolset(existing), existing);
        assert_eq!(
            remove_codegraph_toolset("log_level: info\n"),
            "log_level: info\n"
        );
    }

    #[test]
    fn remove_mcp_server_absent_returns_unchanged() {
        assert_eq!(
            remove_codegraph_mcp_server("log_level: info\n"),
            "log_level: info\n"
        );
        let no_child = "mcp_servers:\n  other:\n    command: foo\n";
        assert_eq!(remove_codegraph_mcp_server(no_child), no_child);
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
        let out = upsert_codegraph_mcp_server("log_level: info\n");
        assert!(out.contains("log_level: info"));
        assert!(out.contains("mcp_servers:"));
        assert!(out.contains("  codegraph:"));
        let toolset = upsert_codegraph_toolset(&out);
        assert!(toolset.contains("platform_toolsets:"));
        assert!(toolset.contains("- mcp-codegraph"));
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
