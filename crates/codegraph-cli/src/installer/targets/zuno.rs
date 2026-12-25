//! Zuno target.
//!
//! Zuno reads its MCP servers from the `[mcp_servers.<name>]` tables of a
//! `config.toml`, as Codex does, and this target writes the same table:
//! - global: `$ZUNO_HOME/config.toml` + `$ZUNO_HOME/AGENTS.md`, falling back
//!   to `~/.zuno` when `ZUNO_HOME` is unset or blank;
//! - local: `<project>/.codex/config.toml` + `<project>/AGENTS.md`, the
//!   project layer Zuno shares with Codex and applies once the project is
//!   trusted.
//!
//! Zuno's older v0.10 line read `mcp.<name>` from
//! `$XDG_CONFIG_HOME/zuno/zuno.json[c]` (or `.zuno/zuno.json[c]` in a
//! project), with instructions in `$XDG_CONFIG_HOME/zuno/AGENTS.md`. Install
//! leaves such a file as it is and notes a CodeGraph entry it still holds;
//! uninstall removes that entry too. Zuno scans the standard `.agents/skills`
//! directories, so this target deliberately reuses them instead of creating a
//! duplicate `zuno/skills/codegraph` discovery path.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::super::shared::{
    self, CODEGRAPH_SECTION_END, CODEGRAPH_SECTION_START, TextRead, TomlConflictKind, TomlUpsert,
    TomlValue, atomic_write_file, both_removals, build_toml_table, contains_toml_table,
    create_dirs, is_blank, mcp_server_config, read_file, read_file_to_string, read_json_file,
    read_text_file, remove_file_unless_linked, remove_nested_key_jsonc, remove_toml_table,
    removed_jsonc, reported, toml_line_break, toml_table_in_parent_value, unreadable_note,
    upsert_instructions_entry, upsert_toml_table,
};
use super::super::types::{
    AgentTarget, DetectionResult, FileAction, FileWrite, InstallContext, InstallOptions, Location,
    TargetId, WriteResult,
};

pub struct ZunoTarget;

const TOML_HEADER: &str = "mcp_servers.codegraph";
/// The keys an older install wrote under `mcp` in Zuno's JSON config.
const LEGACY_ENTRY_KEY: &str = "codegraph";
const LEGACY_RENAMED_KEY: &str = "codegraph-mcp-server";
/// The global instructions file Zuno reads instead of `AGENTS.md` when it
/// holds more than whitespace.
const AGENTS_OVERRIDE: &str = "AGENTS.override.md";

const RELATIVE_HOME_NOTE: &str = "ZUNO_HOME is relative; Zuno reads it against the folder Zuno starts in, so set it to an absolute path.";

/// Zuno's home: a non-blank `ZUNO_HOME` (a relative one against the install
/// command's working directory), else `~/.zuno`.
fn zuno_home(ctx: &InstallContext) -> PathBuf {
    match &ctx.zuno_home {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => ctx.cwd.join(path),
        None => ctx.home.join(".zuno"),
    }
}

fn config_dir(ctx: &InstallContext, loc: Location) -> PathBuf {
    match loc {
        Location::Global => zuno_home(ctx),
        Location::Local => ctx.cwd.join(".codex"),
    }
}

fn toml_config_path(ctx: &InstallContext, loc: Location) -> PathBuf {
    config_dir(ctx, loc).join("config.toml")
}

fn instructions_path(ctx: &InstallContext, loc: Location) -> PathBuf {
    match loc {
        Location::Global => zuno_home(ctx).join("AGENTS.md"),
        Location::Local => ctx.cwd.join("AGENTS.md"),
    }
}

/// The folder of the older JSON config.
fn legacy_dir(ctx: &InstallContext, loc: Location) -> PathBuf {
    match loc {
        Location::Global => ctx
            .xdg_config_home
            .as_ref()
            .filter(|path| !path.as_os_str().is_empty())
            .cloned()
            .unwrap_or_else(|| ctx.home.join(".config"))
            .join("zuno"),
        Location::Local => ctx.cwd.join(".zuno"),
    }
}

/// The older JSON config: `zuno.jsonc` when it exists, else `zuno.json`.
fn legacy_json_path(ctx: &InstallContext, loc: Location) -> PathBuf {
    let dir = legacy_dir(ctx, loc);
    let jsonc = dir.join("zuno.jsonc");
    if jsonc.exists() {
        return jsonc;
    }
    dir.join("zuno.json")
}

/// The older global instructions file.
fn legacy_instructions_path(ctx: &InstallContext) -> PathBuf {
    legacy_dir(ctx, Location::Global).join("AGENTS.md")
}

/// Whether anything is at `path`, a dangling link included.
fn is_present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn trust_note(ctx: &InstallContext) -> String {
    format!(
        "Zuno applies {} only after this project is marked trusted. Trust the project in Zuno to activate its local MCP configuration.",
        toml_config_path(ctx, Location::Local).display()
    )
}

/// The note for a global `AGENTS.override.md` that Zuno reads instead of
/// `AGENTS.md`; Zuno falls back to `AGENTS.md` when the override holds only
/// whitespace.
fn override_note(ctx: &InstallContext) -> Option<String> {
    let path = zuno_home(ctx).join(AGENTS_OVERRIDE);
    let bytes = read_file(&path).ok()?;
    if String::from_utf8_lossy(&bytes).trim().is_empty() {
        return None;
    }
    Some(format!(
        "{} takes precedence over AGENTS.md in Zuno, so the CodeGraph block in AGENTS.md is not read.",
        path.display()
    ))
}

fn has_legacy_entry(config: &Map<String, Value>) -> bool {
    config.get("mcp").is_some_and(|mcp| {
        mcp.get(LEGACY_ENTRY_KEY).is_some() || mcp.get(LEGACY_RENAMED_KEY).is_some()
    })
}

/// The note for an older JSON config that still holds CodeGraph's entry. The
/// file is only read, never backed up or written.
fn legacy_entry_note(ctx: &InstallContext, loc: Location) -> Option<String> {
    let legacy = legacy_json_path(ctx, loc);
    if !has_legacy_entry(&read_json_file(&legacy)) {
        return None;
    }
    let uninstall = match loc {
        Location::Global => "codegraph uninstall --target=zuno",
        Location::Local => "codegraph uninstall --target=zuno --local",
    };
    Some(format!(
        "{} still holds a CodeGraph entry from Zuno's older JSON configuration, which current Zuno does not read; it was left as it is. `{uninstall}` removes both entries.",
        legacy.display()
    ))
}

// The same table as Codex's: command and args from mcp_server_config(), no
// `type` and no timeouts.
fn build_codegraph_block() -> String {
    let mcp = mcp_server_config();
    let command = mcp["command"].as_str().unwrap_or("codegraph");
    let args = mcp["args"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    build_toml_table(
        TOML_HEADER,
        &[
            ("command", TomlValue::Str(command)),
            ("args", TomlValue::Array(args)),
        ],
    )
}

impl AgentTarget for ZunoTarget {
    fn id(&self) -> TargetId {
        TargetId::Zuno
    }

    fn display_name(&self) -> &'static str {
        "Zuno"
    }

    fn supports_location(&self, _loc: Location) -> bool {
        true
    }

    fn detect(&self, ctx: &InstallContext, loc: Location) -> DetectionResult {
        let toml_path = toml_config_path(ctx, loc);
        // However the table is written: an indented or quoted header, dotted
        // keys, an inline table.
        let already_configured = read_file_to_string(&toml_path)
            .map(|content| contains_toml_table(&content, TOML_HEADER))
            .unwrap_or(false);
        // Global: the Zuno home. Local: the project's `.codex` folder, the
        // layer Zuno shares with Codex, so a project set up for either counts.
        DetectionResult {
            installed: config_dir(ctx, loc).exists() || toml_path.exists(),
            already_configured,
        }
    }

    fn install(&self, ctx: &InstallContext, loc: Location, _opts: InstallOptions) -> WriteResult {
        let (mcp, mcp_note) = write_mcp_entry(ctx, loc);
        // Nothing was configured when the file was left unchanged, so there
        // is nothing for trusting the project to activate.
        let trust = loc == Location::Local && !mcp.action.left_alone();
        let (instructions, instructions_note) = upsert_instructions_entry(
            &instructions_path(ctx, loc),
            self.managed_instructions_block(),
        );
        let mut notes: Vec<String> = mcp_note.into_iter().chain(instructions_note).collect();
        if trust {
            notes.push(trust_note(ctx));
        }
        if loc == Location::Global {
            if ctx
                .zuno_home
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            {
                notes.push(RELATIVE_HOME_NOTE.to_string());
            }
            notes.extend(override_note(ctx));
        }
        notes.extend(legacy_entry_note(ctx, loc));
        WriteResult {
            files: vec![mcp, instructions],
            notes,
        }
    }

    fn uninstall(&self, ctx: &InstallContext, loc: Location) -> WriteResult {
        let (mcp, mut notes) = remove_toml_entry(ctx, loc);
        let instructions = instructions_path(ctx, loc);
        let (instructions_file, instructions_note) = remove_instructions_entry(&instructions);
        notes.extend(instructions_note);
        let mut files = vec![mcp, instructions_file];
        // The older files are reported only when they are there.
        let legacy = legacy_json_path(ctx, loc);
        if is_present(&legacy) {
            let (file, note) = remove_mcp_entry(&legacy);
            files.push(file);
            notes.extend(note);
        }
        if loc == Location::Global {
            let legacy_instructions = legacy_instructions_path(ctx);
            if legacy_instructions != instructions && is_present(&legacy_instructions) {
                let (file, note) = remove_instructions_entry(&legacy_instructions);
                files.push(file);
                notes.extend(note);
            }
        }
        WriteResult { files, notes }
    }

    fn print_config(&self, ctx: &InstallContext, loc: Location) -> String {
        format!(
            "# Add to {}\n\n{}\n",
            toml_config_path(ctx, loc).display(),
            build_codegraph_block()
        )
    }

    fn managed_instructions_path(&self, ctx: &InstallContext, loc: Location) -> Option<PathBuf> {
        Some(instructions_path(ctx, loc))
    }

    fn supports_skills(&self, _loc: Location) -> bool {
        true
    }

    fn skill_dir(&self, ctx: &InstallContext, loc: Location) -> Option<PathBuf> {
        Some(match loc {
            Location::Global => ctx.home.join(".agents").join("skills"),
            Location::Local => ctx.cwd.join(".agents").join("skills"),
        })
    }
}

// The config file's action, and a note when the entry is left as the user
// wrote it or can't be added, or the file can't be read as UTF-8 text or
// written. The same rules as Codex's `config.toml`.
fn write_mcp_entry(ctx: &InstallContext, loc: Location) -> (FileWrite, Option<String>) {
    let file = toml_config_path(ctx, loc);
    if let Some(dir) = file.parent() {
        let _ = create_dirs(dir);
    }
    let block = build_codegraph_block();
    let existing = match read_text_file(&file) {
        TextRead::Text(content) => content,
        TextRead::Missing => String::new(),
        TextRead::Unreadable(note) => {
            let file = FileWrite {
                path: file,
                action: FileAction::Skipped,
            };
            return (file, Some(note));
        }
    };
    let created = existing.is_empty();
    let (next_content, action) = upsert_toml_table(&existing, TOML_HEADER, &block);
    let (action, note) = match action {
        // Never a second definition: a table defined twice makes the whole
        // file invalid TOML, and Zuno then loads none of it.
        TomlUpsert::Conflict(conflict) => match conflict.kind {
            // The user's own entry, in a form CodeGraph doesn't rewrite: it
            // already configures Zuno, so it is left exactly as written.
            TomlConflictKind::Defined => (
                FileAction::Unchanged,
                Some(format!(
                    "Left the {TOML_HEADER} entry in {} as you wrote it ({}, line {}): CodeGraph only rewrites a [{TOML_HEADER}] table.",
                    file.display(),
                    conflict.form,
                    conflict.line
                )),
            ),
            TomlConflictKind::Blocked => (
                FileAction::Skipped,
                Some(format!(
                    "{} sets {} as {} (line {}), so a [{TOML_HEADER}] table can't be added without breaking the file. Add CodeGraph's server to {} yourself, or rewrite it as [{}.<name>] tables, then run this again.",
                    file.display(),
                    conflict.key,
                    conflict.form,
                    conflict.line,
                    conflict.key,
                    conflict.key
                )),
            ),
        },
        TomlUpsert::Unchanged => (FileAction::Unchanged, None),
        TomlUpsert::Inserted | TomlUpsert::Replaced => {
            let action = if created {
                FileAction::Created
            } else {
                FileAction::Updated
            };
            reported(
                &file,
                atomic_write_file(&file, &next_content).map(|()| action),
            )
        }
    };
    (FileWrite { path: file, action }, note)
}

// The config file's action when uninstall removes the table, and the notes for
// an entry it can't remove or a file it can't read or write.
fn remove_toml_entry(ctx: &InstallContext, loc: Location) -> (FileWrite, Vec<String>) {
    let toml_path = toml_config_path(ctx, loc);
    let mut notes = Vec::new();
    let action = match read_text_file(&toml_path) {
        TextRead::Text(content) => {
            let (next_content, removed) = remove_toml_table(&content, TOML_HEADER);
            if removed {
                // Nothing but whitespace and a byte-order mark is left: the
                // file goes, or a link to it is kept and emptied.
                let changed = if is_blank(&next_content) {
                    remove_file_unless_linked(&toml_path, "")
                } else {
                    atomic_write_file(
                        &toml_path,
                        &format!("{}{}", next_content.trim_end(), toml_line_break(&content)),
                    )
                };
                let (action, note) = reported(&toml_path, changed.map(|()| FileAction::Removed));
                notes.extend(note);
                action
            } else {
                if let Some(conflict) = toml_table_in_parent_value(&content, TOML_HEADER) {
                    notes.push(format!(
                        "{} sets {TOML_HEADER} inside {} ({}, line {}), which CodeGraph can't edit safely. Remove it from there yourself.",
                        toml_path.display(),
                        conflict.key,
                        conflict.form,
                        conflict.line
                    ));
                }
                FileAction::NotFound
            }
        }
        TextRead::Missing => FileAction::NotFound,
        TextRead::Unreadable(note) => {
            notes.push(note);
            FileAction::Skipped
        }
    };
    let file = FileWrite {
        path: toml_path,
        action,
    };
    (file, notes)
}

// The older JSON config's action when uninstall removes both of CodeGraph's
// keys, keeping JSONC comments and the other entries, with the note for one
// that can't be read as UTF-8 text, which is left as it is, or can't be
// written.
fn remove_mcp_entry(file: &Path) -> (FileWrite, Option<String>) {
    if let Some(note) = unreadable_note(file) {
        let file = FileWrite {
            path: file.to_path_buf(),
            action: FileAction::Skipped,
        };
        return (file, Some(note));
    }
    let canonical = removed_jsonc(file, remove_nested_key_jsonc(file, "mcp", LEGACY_ENTRY_KEY));
    let (action, note) = if canonical.0.left_alone() {
        canonical
    } else {
        let renamed = removed_jsonc(
            file,
            remove_nested_key_jsonc(file, "mcp", LEGACY_RENAMED_KEY),
        );
        both_removals(canonical, renamed)
    };
    let file = FileWrite {
        path: file.to_path_buf(),
        action,
    };
    (file, note)
}

fn remove_instructions_entry(file: &Path) -> (FileWrite, Option<String>) {
    let (action, note) =
        shared::remove_marked_section(file, CODEGRAPH_SECTION_START, CODEGRAPH_SECTION_END);
    let file = FileWrite {
        path: file.to_path_buf(),
        action,
    };
    (file, note)
}

pub static ZUNO_TARGET: ZunoTarget = ZunoTarget;

#[cfg(test)]
mod tests {
    use std::fs;

    use super::super::super::shared::parse_json_object;
    use super::*;

    struct Fixture {
        base: PathBuf,
        ctx: InstallContext,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let base = std::env::temp_dir().join(format!(
                "cg-zuno-{label}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let ctx = InstallContext {
                home: base.join("home"),
                cwd: base.join("project"),
                app_data: None,
                xdg_config_home: Some(base.join("xdg")),
                hermes_home: None,
                claude_config_dir: None,
                codex_home: None,
                zuno_home: None,
            };
            fs::create_dir_all(&ctx.home).unwrap();
            fs::create_dir_all(&ctx.cwd).unwrap();
            Self { base, ctx }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    fn opts() -> InstallOptions {
        InstallOptions {
            auto_allow: false,
            front_load_hook: false,
        }
    }

    const BLOCK: &str =
        "[mcp_servers.codegraph]\ncommand = \"codegraph\"\nargs = [\"serve\", \"--mcp\"]";

    #[test]
    fn paths_and_shared_skill_dirs_match_zuno_discovery() {
        let fx = Fixture::new("paths");
        assert_eq!(
            toml_config_path(&fx.ctx, Location::Global),
            fx.ctx.home.join(".zuno/config.toml")
        );
        assert_eq!(
            instructions_path(&fx.ctx, Location::Global),
            fx.ctx.home.join(".zuno/AGENTS.md")
        );
        assert_eq!(
            toml_config_path(&fx.ctx, Location::Local),
            fx.ctx.cwd.join(".codex/config.toml")
        );
        assert_eq!(
            instructions_path(&fx.ctx, Location::Local),
            fx.ctx.cwd.join("AGENTS.md")
        );
        assert_eq!(
            legacy_json_path(&fx.ctx, Location::Global),
            fx.base.join("xdg/zuno/zuno.json")
        );
        assert_eq!(
            legacy_json_path(&fx.ctx, Location::Local),
            fx.ctx.cwd.join(".zuno/zuno.json")
        );
        assert_eq!(
            legacy_instructions_path(&fx.ctx),
            fx.base.join("xdg/zuno/AGENTS.md")
        );
        assert_eq!(
            ZunoTarget.skill_dir(&fx.ctx, Location::Global),
            Some(fx.ctx.home.join(".agents/skills"))
        );
        assert_eq!(
            ZunoTarget.skill_dir(&fx.ctx, Location::Local),
            Some(fx.ctx.cwd.join(".agents/skills"))
        );

        // ZUNO_HOME moves the global files; a relative one is read against
        // the working directory. The project layer never moves.
        let mut ctx = fx.ctx.clone();
        ctx.zuno_home = Some(fx.base.join("profile"));
        assert_eq!(
            toml_config_path(&ctx, Location::Global),
            fx.base.join("profile/config.toml")
        );
        assert_eq!(
            instructions_path(&ctx, Location::Global),
            fx.base.join("profile/AGENTS.md")
        );
        assert_eq!(
            toml_config_path(&ctx, Location::Local),
            fx.ctx.cwd.join(".codex/config.toml")
        );
        ctx.zuno_home = Some(PathBuf::from("profiles/zuno"));
        assert_eq!(
            toml_config_path(&ctx, Location::Global),
            fx.ctx.cwd.join("profiles/zuno/config.toml")
        );
    }

    #[test]
    fn existing_jsonc_is_preferred_over_json() {
        let fx = Fixture::new("jsonc");
        let dir = legacy_dir(&fx.ctx, Location::Global);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("zuno.json"), "{}\n").unwrap();
        fs::write(dir.join("zuno.jsonc"), "{ // preferred\n}\n").unwrap();
        assert!(legacy_json_path(&fx.ctx, Location::Global).ends_with("zuno.jsonc"));
    }

    #[test]
    fn global_install_preserves_toml_siblings_and_user_instructions() {
        let fx = Fixture::new("global");
        let config = toml_config_path(&fx.ctx, Location::Global);
        let instructions = instructions_path(&fx.ctx, Location::Global);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        let user = "# keep this comment\n[mcp_servers.other]\ncommand = \"other\"\n";
        fs::write(&config, user).unwrap();
        fs::write(
            &instructions,
            format!(
                "user before\n\n{CODEGRAPH_SECTION_START}\nold\n{CODEGRAPH_SECTION_END}\n\nuser after\n"
            ),
        )
        .unwrap();
        assert!(ZunoTarget.detect(&fx.ctx, Location::Global).installed);
        assert!(
            !ZunoTarget
                .detect(&fx.ctx, Location::Global)
                .already_configured
        );

        let first = ZunoTarget.install(&fx.ctx, Location::Global, opts());
        assert!(
            first
                .files
                .iter()
                .all(|file| file.action == FileAction::Updated),
            "{:?}",
            first.files
        );
        assert!(first.notes.is_empty(), "{:?}", first.notes);
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            format!("{user}\n{BLOCK}\n")
        );
        assert!(
            ZunoTarget
                .detect(&fx.ctx, Location::Global)
                .already_configured
        );

        let managed = fs::read_to_string(&instructions).unwrap();
        assert!(managed.contains("user before"));
        assert!(managed.contains("user after"));
        assert!(managed.contains("`codegraph_status`"));
        assert!(!managed.contains("\nold\n"));

        let before = fs::read_to_string(&config).unwrap();
        let second = ZunoTarget.install(&fx.ctx, Location::Global, opts());
        assert!(
            second
                .files
                .iter()
                .all(|file| file.action == FileAction::Unchanged)
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
    }

    #[test]
    fn local_install_and_uninstall_use_project_paths() {
        let fx = Fixture::new("local");
        let config = toml_config_path(&fx.ctx, Location::Local);
        let instructions = instructions_path(&fx.ctx, Location::Local);
        fs::write(&instructions, "project rules\n").unwrap();

        let result = ZunoTarget.install(&fx.ctx, Location::Local, opts());
        assert_eq!(fs::read_to_string(&config).unwrap(), format!("{BLOCK}\n"));
        assert!(instructions.starts_with(&fx.ctx.cwd));
        assert_eq!(result.notes, vec![trust_note(&fx.ctx)]);
        assert!(!toml_config_path(&fx.ctx, Location::Global).exists());
        assert!(!fx.ctx.cwd.join(".zuno").exists());

        let removed = ZunoTarget.uninstall(&fx.ctx, Location::Local);
        assert_eq!(removed.files.len(), 2, "no older file: {:?}", removed.files);
        assert_eq!(removed.files[0].action, FileAction::Removed);
        assert!(!config.exists());
        assert_eq!(
            fs::read_to_string(&instructions).unwrap(),
            "project rules\n"
        );
    }

    #[test]
    fn a_global_install_is_detected_from_the_zuno_home_and_a_local_one_from_the_project() {
        let fx = Fixture::new("detect");
        let installed = |ctx: &InstallContext, loc: Location| ZunoTarget.detect(ctx, loc).installed;
        assert!(!installed(&fx.ctx, Location::Global));
        assert!(!installed(&fx.ctx, Location::Local));

        fs::create_dir_all(fx.ctx.home.join(".zuno")).unwrap();
        assert!(installed(&fx.ctx, Location::Global));
        assert!(
            !installed(&fx.ctx, Location::Local),
            "a Zuno home says nothing about the project"
        );

        let mut ctx = fx.ctx.clone();
        ctx.home = fx.base.join("other-home");
        ctx.zuno_home = Some(fx.base.join("profile"));
        fs::create_dir_all(fx.base.join("profile")).unwrap();
        assert!(installed(&ctx, Location::Global));
        assert!(!installed(&ctx, Location::Local));

        // The project layer Zuno reads is the one it shares with Codex.
        fs::create_dir_all(fx.ctx.cwd.join(".codex")).unwrap();
        assert!(installed(&fx.ctx, Location::Local));
    }

    #[test]
    fn install_leaves_the_legacy_entry_and_uninstall_removes_it() {
        let fx = Fixture::new("legacy");
        let legacy = legacy_json_path(&fx.ctx, Location::Global);
        fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let text = format!(
            "{{\n  // mine\n  \"mcp\": {{\n    \"other\": {{ \"type\": \"local\" }},\n    \"{LEGACY_RENAMED_KEY}\": {{ \"type\": \"local\", \"command\": [\"codegraph\", \"serve\", \"--mcp\"] }}\n  }}\n}}\n"
        );
        fs::write(&legacy, &text).unwrap();
        assert!(
            !ZunoTarget
                .detect(&fx.ctx, Location::Global)
                .already_configured,
            "only the table Zuno reads counts"
        );

        let result = ZunoTarget.install(&fx.ctx, Location::Global, opts());
        assert_eq!(result.files.len(), 2);
        assert_eq!(result.files[0].action, FileAction::Created);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), text);
        assert!(!legacy.with_extension("backup").exists());
        assert_eq!(
            result.notes,
            vec![legacy_entry_note(&fx.ctx, Location::Global).unwrap()]
        );

        let removed = ZunoTarget.uninstall(&fx.ctx, Location::Global);
        assert_eq!(removed.files.len(), 3, "{:?}", removed.files);
        assert_eq!(removed.files[2].path, legacy);
        assert_eq!(removed.files[2].action, FileAction::Removed);
        let written = fs::read_to_string(&legacy).unwrap();
        assert!(written.contains("// mine"), "{written}");
        let parsed = parse_json_object(&written).unwrap();
        assert!(parsed["mcp"]["other"].is_object());
        assert!(parsed["mcp"].get(LEGACY_RENAMED_KEY).is_none());
        assert!(legacy_entry_note(&fx.ctx, Location::Global).is_none());
    }

    #[test]
    fn a_config_codegraph_cannot_edit_is_left_byte_for_byte_without_a_backup() {
        let fx = Fixture::new("blocked");
        let config = toml_config_path(&fx.ctx, Location::Global);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, "mcp_servers = 1\n").unwrap();

        let result = ZunoTarget.install(&fx.ctx, Location::Global, opts());
        assert_eq!(result.files[0].action, FileAction::Skipped);
        assert!(
            result.notes[0].contains("sets mcp_servers as a value (line 1)"),
            "{:?}",
            result.notes
        );
        assert_eq!(fs::read_to_string(&config).unwrap(), "mcp_servers = 1\n");
        assert!(!config.with_extension("backup").exists());
    }

    #[test]
    fn print_config_shows_the_toml_table() {
        let fx = Fixture::new("print");
        let output = ZunoTarget.print_config(&fx.ctx, Location::Global);
        assert_eq!(
            output,
            format!(
                "# Add to {}\n\n{BLOCK}\n",
                fx.ctx.home.join(".zuno").join("config.toml").display()
            )
        );
        assert!(!fx.ctx.home.join(".zuno").exists());
    }
}
