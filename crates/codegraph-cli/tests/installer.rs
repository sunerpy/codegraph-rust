//! End-to-end tests for `codegraph install` / `codegraph uninstall`.
//!
//! Each test runs the built `codegraph` binary as a subprocess with an isolated
//! `HOME` and working directory (temp dirs), then asserts the written config
//! files match the per-agent shapes the upstream targets produce — install →
//! re-install (no dup) → uninstall (removed, siblings kept).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn bin() -> PathBuf {
    // CARGO_BIN_EXE_<name> points at the freshly built binary under test.
    PathBuf::from(env!("CARGO_BIN_EXE_codegraph"))
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "codegraph-installer-test-{label}-{}-{}",
            std::process::id(),
            now_nanos()
        ));
        let home = root.join("home");
        let project = root.join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        Self {
            root,
            home,
            project,
        }
    }

    /// The binary with `args`, run in the project with this fixture's home.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(bin());
        command
            .args(args)
            .current_dir(&self.project)
            .env("HOME", &self.home)
            // Pin the opencode/hermes env inputs so the test is hermetic and
            // never reads the developer's real ~/.config or $HERMES_HOME.
            .env("XDG_CONFIG_HOME", self.root.join("xdg"))
            .env("HERMES_HOME", self.root.join("hermes"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .env_remove("APPDATA");
        command
    }

    /// Run the binary with `args`, whatever its exit status.
    fn output(&self, args: &[&str]) -> std::process::Output {
        self.command(args).output().expect("run codegraph")
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.output(args);
        assert!(
            output.status.success(),
            "command {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn claude_local_install_idempotent_then_uninstall() {
    let fx = Fixture::new("claude");
    let mcp = fx.project.join(".mcp.json");
    let settings = fx.project.join(".claude/settings.json");
    let claude_md = fx.project.join(".claude/CLAUDE.md");

    // install writes the three files
    fx.run(&["install", "--target=claude", "--local", "--yes"]);
    let entry = &read_json(&mcp)["mcpServers"]["codegraph"];
    assert_eq!(entry["command"], "codegraph");
    assert_eq!(entry["args"], serde_json::json!(["serve", "--mcp"]));
    assert_eq!(entry["type"], "stdio");
    assert_eq!(entry["alwaysLoad"], true);
    assert!(settings.exists());
    let allow = read_json(&settings)["permissions"]["allow"].clone();
    assert!(
        allow
            .as_array()
            .unwrap()
            .contains(&Value::String("mcp__codegraph__codegraph_explore".into()))
    );
    assert!(
        fs::read_to_string(&claude_md)
            .unwrap()
            .contains("<!-- CODEGRAPH_START -->")
    );

    // a sibling MCP server the user owns must survive every operation
    let mut config = read_json(&mcp);
    config["mcpServers"]["other"] = serde_json::json!({ "command": "foo" });
    fs::write(&mcp, serde_json::to_string_pretty(&config).unwrap()).unwrap();

    // re-install: no duplication, sibling preserved
    fx.run(&["install", "--target=claude", "--local", "--yes"]);
    let servers = read_json(&mcp)["mcpServers"].clone();
    let keys: Vec<&str> = servers
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys.len(), 2, "exactly codegraph + other, got {keys:?}");
    assert!(keys.contains(&"codegraph") && keys.contains(&"other"));

    // uninstall: codegraph entry gone, sibling kept, CLAUDE.md removed
    fx.run(&["uninstall", "--target=claude", "--local"]);
    let servers = read_json(&mcp)["mcpServers"].clone();
    assert!(servers.get("codegraph").is_none());
    assert!(servers.get("other").is_some());
    assert!(
        !claude_md.exists(),
        "CLAUDE.md should be deleted when emptied"
    );
    let allow = read_json(&settings).get("permissions").cloned();
    assert!(allow.is_none(), "permissions key removed on uninstall");
}

#[test]
fn cursor_local_injects_path_arg() {
    let fx = Fixture::new("cursor");
    let mcp = fx.project.join(".cursor/mcp.json");
    fx.run(&["install", "--target=cursor", "--local", "--yes"]);
    let args = read_json(&mcp)["mcpServers"]["codegraph"]["args"].clone();
    let args = args.as_array().unwrap();
    assert_eq!(args[0], "serve");
    assert_eq!(args[1], "--mcp");
    assert_eq!(args[2], "--path");
    assert_eq!(
        args[3],
        Value::String(fx.project.to_string_lossy().into_owned())
    );

    fx.run(&["uninstall", "--target=cursor", "--local"]);
    assert!(read_json(&mcp)["mcpServers"].get("codegraph").is_none());
}

#[test]
fn codex_global_writes_toml_idempotent_then_uninstall() {
    let fx = Fixture::new("codex");
    let toml = fx.home.join(".codex/config.toml");

    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let content = fs::read_to_string(&toml).unwrap();
    assert!(content.contains("[mcp_servers.codegraph]"));
    assert!(content.contains("command = \"codegraph\""));
    assert!(content.contains("args = [\"serve\", \"--mcp\"]"));

    // a sibling table must survive
    fs::write(
        &toml,
        format!("{content}\n[mcp_servers.other]\ncommand = \"foo\"\n"),
    )
    .unwrap();
    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let content = fs::read_to_string(&toml).unwrap();
    assert_eq!(
        content.matches("[mcp_servers.codegraph]").count(),
        1,
        "no duplicate codegraph table"
    );
    assert!(content.contains("[mcp_servers.other]"));

    fx.run(&["uninstall", "--target=codex", "--global"]);
    let content = fs::read_to_string(&toml).unwrap();
    assert!(!content.contains("[mcp_servers.codegraph]"));
    assert!(content.contains("[mcp_servers.other]"));
}

#[test]
fn codex_round_trip_preserves_trailing_array_of_tables() {
    let fx = Fixture::new("codex-array-table");
    let toml = fx.home.join(".codex/config.toml");
    let trailing = "[[mcp_servers.other.env]]\nname = \"KEEP_ME\"\nvalue = \"critical\"\n";

    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let installed = fs::read_to_string(&toml).unwrap();
    assert!(installed.contains("[mcp_servers.codegraph]"));

    fs::write(&toml, format!("{installed}\n{trailing}")).unwrap();
    let before_reinstall = fs::read_to_string(&toml).unwrap();

    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(
        fs::read_to_string(&toml).unwrap(),
        before_reinstall,
        "re-install must preserve the complete config byte-for-byte"
    );

    fx.run(&["uninstall", "--target=codex", "--global"]);
    let uninstalled = fs::read_to_string(&toml).unwrap();
    assert_eq!(uninstalled, trailing);
    assert!(!uninstalled.contains("[mcp_servers.codegraph]"));
}

#[test]
fn codex_replaces_indented_table_then_uninstalls_it() {
    let fx = Fixture::new("codex-indented-table");
    let toml = fx.home.join(".codex/config.toml");
    let original = concat!(
        "# fixture — valid TOML\n",
        "[[user.tools]]\n",
        "name = \"keep\"\n",
        "\n",
        "  [mcp_servers.codegraph]\n",
        "  command = \"old\"\n",
    );
    fs::create_dir_all(toml.parent().unwrap()).unwrap();
    fs::write(&toml, original).unwrap();
    toml::from_str::<toml::Value>(original).expect("fixture must be valid TOML");

    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let installed = fs::read_to_string(&toml).unwrap();
    toml::from_str::<toml::Value>(&installed)
        .expect("install must replace the indented table without duplicating it");
    assert_eq!(installed.matches("[mcp_servers.codegraph]").count(), 1);
    assert!(
        installed
            .lines()
            .any(|line| line == "[mcp_servers.codegraph]")
    );
    assert!(
        !installed
            .lines()
            .any(|line| line == "  [mcp_servers.codegraph]")
    );
    assert!(installed.contains("name = \"keep\""));

    fx.run(&["uninstall", "--target=codex", "--global"]);
    let uninstalled = fs::read_to_string(&toml).unwrap();
    toml::from_str::<toml::Value>(&uninstalled).expect("uninstall result must be valid TOML");
    assert!(!uninstalled.contains("[mcp_servers.codegraph]"));
    assert!(uninstalled.contains("name = \"keep\""));
}

#[test]
fn opencode_local_uses_native_v2_mcp_wrapper() {
    let fx = Fixture::new("opencode");
    let cfg = fx.project.join("opencode.jsonc");
    fx.run(&["install", "--target=opencode", "--local", "--yes"]);
    let json = read_json(&cfg);
    assert_eq!(json["$schema"], "https://opencode.ai/config.json");
    let entry = &json["mcp"]["servers"]["codegraph"];
    assert_eq!(entry["type"], "local");
    assert_eq!(
        entry["command"],
        serde_json::json!(["codegraph", "serve", "--mcp"])
    );
    assert_eq!(entry["disabled"], false);
    assert_eq!(entry["codemode"], false);
    assert!(json["mcp"].get("codegraph").is_none());

    fx.run(&["install", "--target=opencode", "--local", "--yes"]);
    fx.run(&["uninstall", "--target=opencode", "--local"]);
    assert!(
        read_json(&cfg)
            .get("mcp")
            .is_none_or(|mcp| mcp.get("servers").is_none())
    );
}

#[test]
fn claude_global_honors_custom_profile_through_cli_round_trip() {
    let fx = Fixture::new("claude-profile");
    let profile = fx.root.join("profiles/claude");
    let run = |args: &[&str]| {
        let output = Command::new(bin())
            .args(args)
            .current_dir(&fx.project)
            .env("HOME", &fx.home)
            .env("CLAUDE_CONFIG_DIR", &profile)
            .env_remove("CODEX_HOME")
            .env_remove("ZUNO_HOME")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    run(&["install", "--target=claude", "--global", "--yes"]);
    assert!(profile.join(".claude.json").is_file());
    assert!(profile.join("settings.json").is_file());
    assert!(profile.join("CLAUDE.md").is_file());
    assert!(!fx.home.join(".claude").exists());
    assert!(!fx.home.join(".claude.json").exists());
    let printed = run(&["install", "--print-config", "claude"]);
    assert!(printed.contains(&profile.join(".claude.json").display().to_string()));
    run(&["uninstall", "--target=claude", "--global"]);
    assert!(
        read_json(&profile.join(".claude.json"))["mcpServers"]
            .get("codegraph")
            .is_none()
    );
}

#[test]
fn codex_global_honors_custom_profile_through_cli_round_trip() {
    let fx = Fixture::new("codex-profile");
    let profile = fx.root.join("profiles/codex");
    let run = |args: &[&str]| {
        let output = Command::new(bin())
            .args(args)
            .current_dir(&fx.project)
            .env("HOME", &fx.home)
            .env("CODEX_HOME", &profile)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("ZUNO_HOME")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    run(&["install", "--target=codex", "--global", "--yes"]);
    assert!(profile.join("config.toml").is_file());
    assert!(profile.join("AGENTS.md").is_file());
    assert!(!fx.home.join(".codex").exists());
    let printed = run(&["install", "--print-config", "codex"]);
    assert!(printed.contains(&profile.join("config.toml").display().to_string()));
    run(&["uninstall", "--target=codex", "--global"]);
    assert!(!profile.join("config.toml").exists());
}

// ===================== Zuno reads config.toml =================================
//
// Every Zuno release since zuno-v0.154.0 reads its MCP servers from the
// `[mcp_servers.<name>]` tables of `$ZUNO_HOME/config.toml` (`~/.zuno` without
// it), and a project's from `.codex/config.toml` once the project is trusted.
// The target wrote `$XDG_CONFIG_HOME/zuno/zuno.json`, which only the older
// v0.10 line read, so current Zuno never saw CodeGraph's server.

impl Fixture {
    fn zuno_config(&self) -> PathBuf {
        self.home.join(".zuno").join("config.toml")
    }

    /// A run with `ZUNO_HOME` set to `value`, whatever its exit status.
    fn with_zuno_home(&self, value: &std::ffi::OsStr, args: &[&str]) -> std::process::Output {
        self.command(args)
            .env("ZUNO_HOME", value)
            .output()
            .expect("run codegraph")
    }
}

/// The note install gives for an older JSON config that still holds an entry.
fn older_json_note(legacy: &Path, uninstall: &str) -> String {
    format!(
        "{} still holds a CodeGraph entry from Zuno's older JSON configuration, which current Zuno does not read; it was left as it is. `{uninstall}` removes both entries.",
        legacy.display()
    )
}

#[test]
fn zuno_global_writes_the_mcp_servers_table_zuno_reads() {
    let fx = Fixture::new("zuno-global");
    let config = fx.zuno_config();
    let user = "# user comment\nmodel = \"o3\"\n\n[mcp_servers.other]\ncommand = \"other\"\n";
    write_bytes(&config, user.as_bytes());

    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert!(out.contains("Zuno: Updated ~/.zuno/config.toml\n"), "{out}");
    let installed = read(&config);
    assert_eq!(installed, format!("{user}\n{CODEX_BLOCK}\n"), "{out}");
    let table = toml::from_str::<toml::Table>(&installed).expect("valid TOML");
    let server = table["mcp_servers"]["codegraph"]
        .as_table()
        .expect("a codegraph table");
    assert_eq!(server["command"].as_str(), Some("codegraph"));
    let args: Vec<&str> = server["args"]
        .as_array()
        .expect("an args array")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(args, ["serve", "--mcp"]);
    assert_eq!(server.len(), 2, "command and args only: {server:?}");
    assert_eq!(
        table["mcp_servers"]["other"]["command"].as_str(),
        Some("other")
    );
    assert!(
        read(&fx.home.join(".zuno").join("AGENTS.md")).contains("`codegraph_status`"),
        "{out}"
    );
    assert!(
        fx.home
            .join(native(".agents/skills/codegraph/SKILL.md"))
            .exists()
    );
    assert!(
        !fx.root.join("xdg").join("zuno").exists(),
        "nothing is written where only the older Zuno looks: {out}"
    );

    let again = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert!(
        again.contains("Zuno: already configured — updating."),
        "{again}"
    );
    assert!(
        again.contains("Zuno: Unchanged ~/.zuno/config.toml\n"),
        "{again}"
    );
    assert_eq!(read(&config), installed);
}

#[test]
fn zuno_home_is_honored() {
    let fx = Fixture::new("zuno-home");
    let profile = fx.root.join("profiles").join("zuno");
    let run = |args: &[&str]| {
        let output = fx.with_zuno_home(profile.as_os_str(), args);
        let out = all_output(&output);
        assert!(output.status.success(), "{args:?}: {out}");
        out
    };

    let out = run(&["install", "--target=zuno", "--global", "--yes"]);
    assert!(
        read(&profile.join("config.toml")).contains("[mcp_servers.codegraph]"),
        "{out}"
    );
    assert!(read(&profile.join("AGENTS.md")).contains("`codegraph_status`"));
    assert!(!fx.home.join(".zuno").exists(), "{out}");
    assert!(!out.contains("ZUNO_HOME is relative"), "{out}");
    let printed = run(&["install", "--print-config", "zuno"]);
    assert!(
        printed.starts_with(&format!(
            "# Add to {}\n",
            profile.join("config.toml").display()
        )),
        "{printed}"
    );
    run(&["uninstall", "--target=zuno", "--global"]);
    assert!(!profile.join("config.toml").exists());
    assert!(!profile.join("AGENTS.md").exists());

    // A blank ZUNO_HOME is unset, for Zuno as for the installer.
    let fx = Fixture::new("zuno-home-blank");
    let output = fx.with_zuno_home(
        std::ffi::OsStr::new(" "),
        &["install", "--target=zuno", "--global", "--yes"],
    );
    assert!(output.status.success(), "{}", all_output(&output));
    assert!(read(&fx.zuno_config()).contains("[mcp_servers.codegraph]"));
}

#[test]
fn a_relative_zuno_home_gets_a_note() {
    let fx = Fixture::new("zuno-relative-home");
    let output = fx.with_zuno_home(
        std::ffi::OsStr::new("profiles/zuno"),
        &["install", "--target=zuno", "--global", "--yes"],
    );
    let out = all_output(&output);
    assert!(output.status.success(), "{out}");
    let profile = fx.project.join("profiles").join("zuno");
    assert!(
        read(&profile.join("config.toml")).contains("[mcp_servers.codegraph]"),
        "{out}"
    );
    assert!(
        out.contains(
            "Zuno: ZUNO_HOME is relative; Zuno reads it against the folder Zuno starts in, so set it to an absolute path.\n"
        ),
        "{out}"
    );
    assert!(!fx.home.join(".zuno").exists(), "{out}");
}

// Windows sets USERPROFILE and no HOME, so the global files are
// %USERPROFILE%\.zuno\config.toml and %USERPROFILE%\.zuno\AGENTS.md.
#[cfg(windows)]
#[test]
fn zuno_global_uses_userprofile_when_home_is_unset() {
    let fx = Fixture::new("zuno-userprofile");
    let run = |args: &[&str]| {
        let output = fx
            .command(args)
            .env_remove("HOME")
            .env("USERPROFILE", &fx.home)
            .output()
            .expect("run codegraph");
        let out = all_output(&output);
        assert!(output.status.success(), "{args:?}: {out}");
        out
    };
    let config = fx.zuno_config();

    let out = run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(read(&config), format!("{CODEX_BLOCK}\n"), "{out}");
    assert!(
        read(&fx.home.join(".zuno").join("AGENTS.md")).contains("`codegraph_status`"),
        "{out}"
    );
    let printed = run(&["install", "--print-config", "zuno"]);
    assert!(
        printed.starts_with(&format!("# Add to {}\n", config.display())),
        "{printed}"
    );
    run(&["uninstall", "--target=zuno", "--global"]);
    assert!(!config.exists());
}

#[test]
fn zuno_local_writes_the_project_codex_layer_with_a_trust_note() {
    let fx = Fixture::new("zuno-local");
    let local_toml = fx.project.join(".codex").join("config.toml");
    let local_skill = fx.project.join(native(".agents/skills/codegraph/SKILL.md"));
    let out = fx.run(&["install", "--target=zuno", "--local", "--yes"]);
    assert_eq!(read(&local_toml), format!("{CODEX_BLOCK}\n"), "{out}");
    assert!(read(&fx.project.join("AGENTS.md")).contains("codegraph explore"));
    assert!(local_skill.exists());
    let trust = format!(
        "{} only after this project is marked trusted. Trust the project in Zuno to activate its local MCP configuration.\n",
        Path::new(".codex").join("config.toml").display()
    );
    assert!(out.contains("Zuno: Zuno applies "), "{out}");
    assert!(out.contains(&trust), "{out}");
    assert!(!fx.project.join(".zuno").exists(), "{out}");
    assert!(!fx.zuno_config().exists(), "{out}");
    let printed = fx.run(&["install", "--print-config", "zuno", "--local"]);
    let first = printed.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("# Add to ")
            && first.ends_with(
                &Path::new(".codex")
                    .join("config.toml")
                    .display()
                    .to_string()
            ),
        "{printed}"
    );
    assert!(printed.contains(CODEX_BLOCK), "{printed}");

    // Codex reads the same project layer: one table serves both.
    fx.run(&["install", "--target=codex", "--local", "--yes"]);
    assert_eq!(read(&local_toml), format!("{CODEX_BLOCK}\n"));

    fx.run(&["uninstall", "--target=zuno", "--local"]);
    assert!(!local_toml.exists());
    assert!(!local_skill.exists());
}

// A local install is detected from the project, as for every other target: a
// global Zuno home says nothing about whether a project uses Zuno.
#[test]
fn a_local_auto_install_does_not_pick_zuno_for_its_global_home() {
    let fx = Fixture::new("zuno-local-auto");
    fs::create_dir_all(fx.home.join(".zuno")).unwrap();
    fs::create_dir_all(fx.project.join(".claude")).unwrap();

    let out = fx.run(&["install", "--location=local", "--yes"]);
    assert!(
        out.ends_with("\n\nDone! Restart your agent to use CodeGraph: Claude Code\n"),
        "{out}"
    );
    assert!(!out.contains("Zuno"), "{out}");
    assert!(!fx.project.join(".codex").exists(), "{out}");
    assert!(!fx.project.join("AGENTS.md").exists(), "{out}");
    assert!(!fx.project.join(".agents").exists(), "{out}");
}

#[test]
fn zuno_uninstall_removes_the_table_and_the_older_json_entry() {
    let fx = Fixture::new("zuno-uninstall-legacy");
    let legacy = fx.root.join("xdg").join("zuno").join("zuno.json");
    let legacy_agents = fx.root.join("xdg").join("zuno").join("AGENTS.md");
    let legacy_text = concat!(
        "{\n",
        "  // user comment\n",
        "  \"mcp\": {\n",
        "    \"other\": { \"type\": \"local\", \"command\": [\"other\"] },\n",
        "    \"codegraph\": { \"type\": \"local\", \"command\": [\"codegraph\", \"serve\", \"--mcp\"], \"enabled\": true },\n",
        "    \"codegraph-mcp-server\": { \"type\": \"local\", \"command\": [\"codegraph\", \"serve\", \"--mcp\"] }\n",
        "  }\n",
        "}\n",
    );
    let legacy_instructions =
        "user before\n\n<!-- CODEGRAPH_START -->\nold\n<!-- CODEGRAPH_END -->\n\nuser after\n";
    write_bytes(&legacy, legacy_text.as_bytes());
    write_bytes(&legacy_agents, legacy_instructions.as_bytes());

    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(
        read(&legacy),
        legacy_text,
        "install leaves the older file as it is: {out}"
    );
    assert_eq!(read(&legacy_agents), legacy_instructions);
    let config = fx.zuno_config();
    assert!(read(&config).contains("[mcp_servers.codegraph]"), "{out}");

    let out = fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert!(!config.exists(), "{out}");
    assert!(!fx.home.join(".zuno").join("AGENTS.md").exists(), "{out}");
    let raw = read(&legacy);
    assert!(raw.contains("// user comment"), "{raw}");
    let parsed = crate_jsonc(&raw);
    let mcp = parsed["mcp"].as_object().unwrap();
    assert!(mcp.get("other").is_some(), "{raw}");
    assert!(mcp.get("codegraph").is_none(), "{raw}");
    assert!(mcp.get("codegraph-mcp-server").is_none(), "{raw}");
    assert_eq!(read(&legacy_agents), "user before\n\nuser after\n");
    assert!(
        out.contains(&format!("Zuno: removed {}\n", legacy.display())),
        "{out}"
    );
    assert!(
        out.contains(&format!("Zuno: removed {}\n", legacy_agents.display())),
        "{out}"
    );

    // Without older files, uninstall names none of them.
    let fx = Fixture::new("zuno-uninstall-no-legacy");
    fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    let out = fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert!(out.contains("Zuno: removed ~/.zuno/config.toml\n"), "{out}");
    assert!(
        !out.contains(&fx.root.join("xdg").display().to_string()),
        "{out}"
    );
}

#[test]
fn zuno_install_leaves_an_older_json_entry_with_a_note() {
    for (name, key) in [
        ("zuno.json", "codegraph"),
        ("zuno.jsonc", "codegraph-mcp-server"),
    ] {
        let fx = Fixture::new(&format!("zuno-older-{key}"));
        let legacy = fx.root.join("xdg").join("zuno").join(name);
        let text = format!(
            "{{\n  // mine\n  \"mcp\": {{ \"{key}\": {{ \"type\": \"local\", \"command\": [\"codegraph\", \"serve\", \"--mcp\"] }} }}\n}}\n"
        );
        write_bytes(&legacy, text.as_bytes());

        let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
        assert_eq!(read(&legacy), text, "{name}: {out}");
        let note = older_json_note(&legacy, "codegraph uninstall --target=zuno");
        assert!(out.contains(&format!("Zuno: {note}\n")), "{name}: {out}");
        assert!(read(&fx.zuno_config()).contains("[mcp_servers.codegraph]"));
    }

    // A project's older file is noted too, with the local uninstall.
    let fx = Fixture::new("zuno-older-local");
    let legacy = fx.project.join(".zuno").join("zuno.json");
    let text =
        "{ \"mcp\": { \"codegraph\": { \"type\": \"local\", \"command\": [\"codegraph\"] } } }\n";
    write_bytes(&legacy, text.as_bytes());
    let out = fx.run(&["install", "--target=zuno", "--local", "--yes"]);
    assert_eq!(read(&legacy), text, "{out}");
    let tail = format!(
        "{} still holds a CodeGraph entry from Zuno's older JSON configuration, which current Zuno does not read; it was left as it is. `codegraph uninstall --target=zuno --local` removes both entries.\n",
        Path::new(".zuno").join("zuno.json").display()
    );
    assert!(out.contains(&tail), "{out}");
    fx.run(&["uninstall", "--target=zuno", "--local"]);
    assert!(
        crate_jsonc(&read(&legacy)).get("mcp").is_none(),
        "{}",
        read(&legacy)
    );

    // An older file without CodeGraph's entry gets no note.
    let fx = Fixture::new("zuno-older-without-entry");
    let legacy = fx.root.join("xdg").join("zuno").join("zuno.json");
    let text = "{ \"mcp\": { \"other\": { \"type\": \"local\", \"command\": [\"other\"] } } }\n";
    write_bytes(&legacy, text.as_bytes());
    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(read(&legacy), text, "{out}");
    assert!(!out.contains("older JSON configuration"), "{out}");
}

#[test]
fn an_agents_override_file_gets_a_note() {
    let fx = Fixture::new("zuno-override");
    let override_file = fx.home.join(".zuno").join("AGENTS.override.md");
    write_bytes(&override_file, b"# My override\n");
    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert!(
        read(&fx.home.join(".zuno").join("AGENTS.md")).contains("`codegraph_status`"),
        "{out}"
    );
    assert_eq!(read(&override_file), "# My override\n");
    assert!(
        out.contains(&format!(
            "Zuno: {} takes precedence over AGENTS.md in Zuno, so the CodeGraph block in AGENTS.md is not read.\n",
            override_file.display()
        )),
        "{out}"
    );

    // Zuno reads AGENTS.md when the override holds only whitespace.
    let fx = Fixture::new("zuno-override-blank");
    write_bytes(
        &fx.home.join(".zuno").join("AGENTS.override.md"),
        b" \n\t\n",
    );
    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert!(
        read(&fx.home.join(".zuno").join("AGENTS.md")).contains("`codegraph_status`"),
        "{out}"
    );
    assert!(!out.contains("takes precedence"), "{out}");
}

#[test]
fn zuno_leaves_an_entry_written_with_dotted_keys_as_written_and_says_so() {
    let fx = Fixture::new("zuno-dotted");
    let input = "model = \"o3\"\n\n[mcp_servers]\ncodegraph.command = \"codegraph\"\ncodegraph.args = [\"serve\", \"--mcp\"]\n";
    write_bytes(&fx.zuno_config(), input.as_bytes());

    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(read(&fx.zuno_config()), input, "no second table: {out}");
    assert!(
        out.contains("Zuno: already configured — updating."),
        "{out}"
    );
    assert!(
        out.contains("Zuno: Unchanged ~/.zuno/config.toml\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "Left the mcp_servers.codegraph entry in {} as you wrote it (dotted keys, line 4)",
            fx.zuno_config().display()
        )),
        "{out}"
    );
    fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert_eq!(read(&fx.zuno_config()), "model = \"o3\"\n\n[mcp_servers]\n");
}

#[test]
fn zuno_refuses_a_table_beside_an_inline_or_empty_mcp_servers_and_leaves_the_config_alone() {
    for input in [
        "model = \"o3\"\nmcp_servers = { other = { command = \"x\" } }\n",
        "model = \"o3\"\nmcp_servers = {}\n",
    ] {
        let fx = Fixture::new("zuno-inline-parent");
        write_bytes(&fx.zuno_config(), input.as_bytes());
        let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
        assert_eq!(read(&fx.zuno_config()), input, "{out}");
        assert!(
            out.contains("Zuno: Skipped (left unchanged) ~/.zuno/config.toml\n"),
            "{out}"
        );
        assert!(
            out.contains(&format!(
                "{} sets mcp_servers as an inline table (line 2), so a [mcp_servers.codegraph] table can't be added without breaking the file",
                fx.zuno_config().display()
            )),
            "{out}"
        );
        assert!(
            out.ends_with(&not_added_line("Zuno", "~/.zuno/config.toml")),
            "{out}"
        );
    }

    let fx = Fixture::new("zuno-inline-codegraph");
    let input = "model = \"o3\"\nmcp_servers = { codegraph = { command = \"codegraph\", args = [\"serve\", \"--mcp\"] } }\n";
    write_bytes(&fx.zuno_config(), input.as_bytes());
    let out = fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert_eq!(read(&fx.zuno_config()), input);
    assert!(
        out.contains(&format!(
            "{} sets mcp_servers.codegraph inside mcp_servers (an inline table, line 2), which CodeGraph can't edit safely",
            fx.zuno_config().display()
        )),
        "{out}"
    );
}

#[test]
fn zuno_keeps_a_byte_order_mark_and_crlf_line_breaks() {
    let fx = Fixture::new("zuno-bom-crlf");
    let input = "\u{feff}model = \"o3\"\r\n\r\n[mcp_servers.codegraph]\r\ncommand = \"codegraph\"\r\nargs = [\"serve\"]\r\n";
    write_bytes(&fx.zuno_config(), input.as_bytes());
    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(
        read(&fx.zuno_config()),
        format!(
            "\u{feff}model = \"o3\"\r\n\r\n{}\r\n",
            CODEX_BLOCK.replace('\n', "\r\n")
        ),
        "{out}"
    );
    fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert_eq!(read(&fx.zuno_config()), "\u{feff}model = \"o3\"\r\n");
}

#[test]
fn a_zuno_config_with_a_byte_that_is_not_utf8_is_left_byte_for_byte_with_a_note() {
    let fx = Fixture::new("zuno-config-not-utf8");
    let bytes = b"model = \"o3\"\n# caf\xe9\n\n[mcp_servers.other]\ncommand = \"other\"\n";
    let file = fx.zuno_config();
    write_bytes(&file, bytes);
    let note = not_utf8_note(&file);

    let out = fx.run(&["install", "--target=zuno", "--global", "--yes"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "install: {out}");
    assert_skipped_with_note(&out, "Zuno", &fx.shown(&file), &note, "install");
    let out = fx.run(&["skill", "update", "--target=zuno", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "skill update: {out}");
    let out = fx.run(&["uninstall", "--target=zuno", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "uninstall: {out}");
    assert_skipped_with_note(&out, "Zuno", &fx.shown(&file), &note, "uninstall");
}

fn crate_jsonc(text: &str) -> Value {
    let without_comments = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    serde_json::from_str(&without_comments).unwrap()
}

#[test]
fn print_config_does_not_write() {
    let fx = Fixture::new("print");
    let out = fx.run(&["install", "--print-config", "codex"]);
    assert!(out.contains("[mcp_servers.codegraph]"));
    assert!(!fx.home.join(".codex/config.toml").exists());
}

#[test]
fn codex_local_install_and_uninstall_are_project_scoped() {
    let fx = Fixture::new("codex-local");
    let out = fx.run(&["install", "--target=codex", "--local", "--yes"]);
    assert!(out.contains("trusted"));
    let local_toml = fx.project.join(".codex/config.toml");
    let local_agents = fx.project.join("AGENTS.md");
    let local_skill = fx.project.join(".agents/skills/codegraph/SKILL.md");
    assert!(
        fs::read_to_string(&local_toml)
            .unwrap()
            .contains("[mcp_servers.codegraph]")
    );
    assert!(
        fs::read_to_string(&local_agents)
            .unwrap()
            .contains("codegraph explore")
    );
    assert!(local_skill.exists());
    assert!(!fx.home.join(".codex/config.toml").exists());

    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    fx.run(&["uninstall", "--target=codex", "--local", "--yes"]);
    assert!(!local_toml.exists());
    assert!(!local_skill.exists());
    assert!(fx.home.join(".codex/config.toml").exists());
}

fn user_prompt_groups(settings: &Value) -> Vec<Value> {
    settings["hooks"]["UserPromptSubmit"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn group_is_codegraph(group: &Value) -> bool {
    group["hooks"]
        .as_array()
        .map(|hooks| {
            hooks.iter().any(|h| {
                h["command"]
                    .as_str()
                    .map(|c| c.contains("prompt-hook"))
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

#[test]
fn claude_prompt_hook_is_opt_in_idempotent_then_uninstall() {
    let fx = Fixture::new("claude-hook");
    let settings = fx.project.join(".claude/settings.json");

    // Opt-out (default): a plain install must NOT write the front-load hook.
    fx.run(&["install", "--target=claude", "--local", "--yes"]);
    if settings.exists() {
        assert!(
            user_prompt_groups(&read_json(&settings))
                .iter()
                .all(|g| !group_is_codegraph(g)),
            "front-load hook must NOT be written without --prompt-hook"
        );
    }

    // A user-owned hook the installer must never touch.
    let mut cfg = read_json(&settings);
    cfg["hooks"]["UserPromptSubmit"] = serde_json::json!([
        { "hooks": [{ "type": "command", "command": "my-own-hook" }] }
    ]);
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(&settings, serde_json::to_string_pretty(&cfg).unwrap()).unwrap();

    // Opt-in: --prompt-hook writes exactly one codegraph UserPromptSubmit group.
    fx.run(&[
        "install",
        "--target=claude",
        "--local",
        "--yes",
        "--prompt-hook",
    ]);
    let groups = user_prompt_groups(&read_json(&settings));
    assert_eq!(
        groups.iter().filter(|g| group_is_codegraph(g)).count(),
        1,
        "exactly one codegraph front-load hook, got {groups:?}"
    );
    assert!(
        groups
            .iter()
            .any(|g| g["hooks"][0]["command"] == "my-own-hook"),
        "user's own hook must survive"
    );

    // Re-install with --prompt-hook: idempotent, still exactly one.
    fx.run(&[
        "install",
        "--target=claude",
        "--local",
        "--yes",
        "--prompt-hook",
    ]);
    let groups = user_prompt_groups(&read_json(&settings));
    assert_eq!(
        groups.iter().filter(|g| group_is_codegraph(g)).count(),
        1,
        "re-install must not duplicate the hook"
    );

    // Uninstall: codegraph hook gone, user's own hook kept.
    fx.run(&["uninstall", "--target=claude", "--local"]);
    let groups = user_prompt_groups(&read_json(&settings));
    assert!(
        groups.iter().all(|g| !group_is_codegraph(g)),
        "codegraph front-load hook removed on uninstall"
    );
    assert!(
        groups
            .iter()
            .any(|g| g["hooks"][0]["command"] == "my-own-hook"),
        "user's own hook preserved through uninstall"
    );
}

#[test]
fn unknown_target_fails() {
    let fx = Fixture::new("unknown");
    let output = Command::new(bin())
        .args(["install", "--target=nope", "--yes"])
        .current_dir(&fx.project)
        .env("HOME", &fx.home)
        .env("XDG_CONFIG_HOME", fx.root.join("xdg"))
        .env("HERMES_HOME", fx.root.join("hermes"))
        .env_remove("ZUNO_HOME")
        .env_remove("APPDATA")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Unknown --target"));
}

// ===================== Copilot targets (#23) =================================
//
// The three Copilot surfaces are additive registry entries, so the end-to-end
// contract is "the id resolves and writes the documented file with the documented
// wrapper key". Before this change all three failed with
// `Unknown target "vscode". Known: claude, cursor, …`.

#[test]
fn vscode_local_install_writes_servers_wrapper_then_uninstalls() {
    let fx = Fixture::new("vscode-local");
    let mcp = fx.project.join(".vscode/mcp.json");

    fx.run(&["install", "--target=vscode", "--local", "--yes"]);
    let config = read_json(&mcp);
    assert!(
        config.get("servers").is_some(),
        "VS Code uses the `servers` wrapper, got {config}"
    );
    assert!(
        config.get("mcpServers").is_none(),
        "must NOT write `mcpServers`: {config}"
    );
    let args = config["servers"]["codegraph"]["args"].clone();
    let args = args.as_array().unwrap();
    assert!(
        args.contains(&Value::String("--path".into())),
        "the LOCAL entry pins a project path: {args:?}"
    );

    // A sibling server the user owns must survive.
    let mut edited = read_json(&mcp);
    edited["servers"]["other"] = serde_json::json!({ "command": "foo" });
    fs::write(&mcp, serde_json::to_string_pretty(&edited).unwrap()).unwrap();

    fx.run(&["uninstall", "--target=vscode", "--local"]);
    let after = read_json(&mcp);
    assert!(after["servers"].get("codegraph").is_none());
    assert!(after["servers"].get("other").is_some());
}

/// Every `Code/User/mcp.json` written anywhere under `root`. The user-level base
/// is per-OS (`.config` / `AppData/Roaming` / `Library/Application Support`), and
/// the fixture pins HOME + XDG under `root`, so searching the fixture root keeps
/// the assertion OS-agnostic instead of hardcoding one platform's layout.
fn find_written(root: &Path, needle: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.ends_with(needle) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[test]
fn vscode_global_install_never_writes_workspace_folder() {
    // VS Code expands ${workspaceFolder} only in a WORKSPACE mcp.json; in the
    // user-level file it stays literal and would point the server at a directory
    // named "${workspaceFolder}". Asserted against the WRITTEN FILE — reading
    // `--print-config` instead would miss a wrong entry in `install`.
    let fx = Fixture::new("vscode-global");
    let out = fx.run(&["install", "--target=vscode", "--global", "--yes"]);
    assert!(
        !out.contains("Unknown target"),
        "the vscode id must resolve: {out}"
    );
    let wanted = PathBuf::from("Code").join("User").join("mcp.json");
    let written = find_written(&fx.root, &wanted);
    assert_eq!(
        written.len(),
        1,
        "exactly one user-level Code/User/mcp.json must be written, got {written:?}"
    );
    let config = read_json(&written[0]);
    assert_eq!(
        config["servers"]["codegraph"]["args"],
        serde_json::json!(["serve", "--mcp"]),
        "the global entry must be BARE — no --path, no ${{workspaceFolder}}: {config}"
    );
    let raw = fs::read_to_string(&written[0]).unwrap();
    assert!(
        !raw.contains("${workspaceFolder}"),
        "the global config must not contain ${{workspaceFolder}}: {raw}"
    );
}

#[test]
fn copilot_cli_global_install_declares_all_tools() {
    let fx = Fixture::new("copilot-cli");
    fx.run(&["install", "--target=copilot-cli", "--global", "--yes"]);
    let config = read_json(&fx.home.join(".copilot/mcp-config.json"));
    assert_eq!(
        config["mcpServers"]["codegraph"]["tools"],
        serde_json::json!(["*"]),
        "without tools:[\"*\"] the CLI exposes no tools: {config}"
    );
    assert_eq!(
        config["mcpServers"]["codegraph"]["deferTools"], "never",
        "Explore must not be deferred behind Copilot CLI tool search: {config}"
    );

    fx.run(&["uninstall", "--target=copilot-cli", "--global"]);
    let after = read_json(&fx.home.join(".copilot/mcp-config.json"));
    assert!(after.get("mcpServers").is_none() || after["mcpServers"].get("codegraph").is_none());
}

#[test]
fn jetbrains_global_install_writes_github_copilot_intellij() {
    let fx = Fixture::new("jetbrains");
    fx.run(&["install", "--target=jetbrains", "--global", "--yes"]);
    // The fixture pins XDG_CONFIG_HOME, which is where this target resolves on
    // every OS.
    let file = fx.root.join("xdg/github-copilot/intellij/mcp.json");
    assert!(file.is_file(), "missing {}", file.display());
    let config = read_json(&file);
    assert!(
        config.get("servers").is_some(),
        "JetBrains uses the `servers` wrapper: {config}"
    );
    assert_eq!(
        config["servers"]["codegraph"]["args"],
        serde_json::json!(["serve", "--mcp"]),
        "global-only target writes a bare entry"
    );
}

#[test]
fn all_three_copilot_ids_resolve_in_print_config() {
    let fx = Fixture::new("copilot-ids");
    for id in ["vscode", "copilot-cli", "jetbrains"] {
        let out = fx.run(&["install", "--print-config", id]);
        assert!(!out.contains("Unknown target"), "{id} must resolve: {out}");
        assert!(
            out.contains("codegraph"),
            "{id} must print a codegraph entry: {out}"
        );
    }
}

// ===================== Instructions files keep the user's text ==============
//
// The section in an agent's instructions file was found by pairing the first
// start marker with the first end marker anywhere in the file, so a stray start
// marker above the real section made a refresh replace the user's text between
// the two. Rust's refresh is `codegraph skill update` (and a re-install).

const SECTION_START: &str = "<!-- CODEGRAPH_START -->";
/// A section an older release wrote.
const LEGACY_BLOCK: &str = concat!(
    "<!-- CODEGRAPH_START -->\n",
    "## CodeGraph\n",
    "\n",
    "Prefer `codegraph_search` / `codegraph_callers` over grep.\n",
    "<!-- CODEGRAPH_END -->",
);

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The instructions file each target writes at its global location.
fn global_instructions(fx: &Fixture, id: &str) -> PathBuf {
    match id {
        "claude" => fx.home.join(".claude").join("CLAUDE.md"),
        "codex" => fx.home.join(".codex").join("AGENTS.md"),
        "gemini" => fx.home.join(".gemini").join("GEMINI.md"),
        "opencode" => fx.root.join("xdg").join("opencode").join("AGENTS.md"),
        "zuno" => fx.home.join(".zuno").join("AGENTS.md"),
        other => panic!("no global instructions file for {other}"),
    }
}

/// The instructions file `id` writes at `location`: the global file, or the
/// project-root `AGENTS.md`.
fn instructions_at(fx: &Fixture, id: &str, location: &str) -> PathBuf {
    match location {
        "global" => global_instructions(fx, id),
        _ => fx.project.join("AGENTS.md"),
    }
}

/// The section a fresh install of `id` at `location` writes into an
/// instructions file that did not exist.
fn fresh_section(id: &str, location: &str) -> String {
    let fx = Fixture::new(&format!("fresh-{id}-{location}"));
    fx.run(&[
        "install",
        &format!("--target={id}"),
        &format!("--{location}"),
        "--yes",
    ]);
    let text = read(&instructions_at(&fx, id, location));
    text.strip_suffix('\n')
        .unwrap_or_else(|| panic!("{id}: no final newline: {text:?}"))
        .to_string()
}

/// The `<name>: Created …` and `<name>: Updated …` lines of an install report.
fn changed_lines<'a>(out: &'a str, name: &str) -> Vec<&'a str> {
    out.lines()
        .filter(|line| {
            line.starts_with(&format!("{name}: Created "))
                || line.starts_with(&format!("{name}: Updated "))
        })
        .collect()
}

#[test]
fn refresh_and_uninstall_change_only_the_section_of_each_instructions_file() {
    let user =
        format!("{SECTION_START}\n## CodeGraph\n\n# My notes\n\nAlways run the tests first.\n\n");
    for id in ["claude", "codex", "gemini", "opencode"] {
        let fx = Fixture::new(&format!("section-{id}"));
        let target = format!("--target={id}");
        fx.run(&["install", &target, "--global", "--yes"]);
        let file = global_instructions(&fx, id);
        let section = read(&file)
            .strip_suffix('\n')
            .expect("a fresh section ends with a line break")
            .to_string();
        fs::write(&file, format!("{user}{LEGACY_BLOCK}\n")).unwrap();

        fx.run(&["skill", "update", &target, "--global"]);
        let refreshed = format!("{user}{section}\n");
        assert_eq!(
            read(&file),
            refreshed,
            "{id}: skill update rewrites only the section"
        );
        let again = fx.run(&["skill", "update", &target, "--global"]);
        assert!(
            again.contains("managed instructions up to date"),
            "{id}: {again}"
        );
        fx.run(&["install", &target, "--global", "--yes"]);
        assert_eq!(read(&file), refreshed, "{id}: a re-install changes nothing");

        fx.run(&["uninstall", &target, "--global"]);
        assert_eq!(
            read(&file),
            format!("{}\n", user.trim_end()),
            "{id}: uninstall removes only the section"
        );
    }
}

// ===================== Codex finds its table however it is written ===========

const CODEX_BLOCK: &str =
    "[mcp_servers.codegraph]\ncommand = \"codegraph\"\nargs = [\"serve\", \"--mcp\"]";

impl Fixture {
    fn codex_config(&self) -> PathBuf {
        self.home.join(".codex").join("config.toml")
    }

    fn write_codex_config(&self, text: &str) {
        let file = self.codex_config();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
    }
}

#[test]
fn codex_finds_an_indented_table_through_install_reinstall_refresh_and_uninstall() {
    let fx = Fixture::new("codex-indented-lifecycle");
    let siblings = "model = \"o3\"\n\n[mcp_servers]\n\n  [mcp_servers.other]\n    command = \"other-server\"\n";
    fx.write_codex_config(&format!(
        "{siblings}\n  [mcp_servers.codegraph]\n    command = \"codegraph\"\n    args = [\"serve\", \"--mcp\"]\n"
    ));

    let first = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert!(
        first.contains("Codex CLI: already configured — updating."),
        "{first}"
    );
    assert!(
        first.contains("Codex CLI: Updated ~/.codex/config.toml"),
        "{first}"
    );
    let installed = format!("{siblings}\n{CODEX_BLOCK}\n");
    assert_eq!(read(&fx.codex_config()), installed);

    let second = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert!(
        second.contains("Codex CLI: Unchanged ~/.codex/config.toml"),
        "{second}"
    );
    fx.run(&["skill", "update", "--target=codex", "--global"]);
    assert_eq!(read(&fx.codex_config()), installed);

    fx.run(&["uninstall", "--target=codex", "--global"]);
    assert_eq!(read(&fx.codex_config()), siblings);
    let after = fx.run(&["uninstall", "--target=codex", "--global"]);
    assert!(
        after.contains("Codex CLI: not configured — nothing to remove"),
        "{after}"
    );
}

#[test]
fn codex_keeps_a_crlf_config_crlf_through_install_and_uninstall() {
    let fx = Fixture::new("codex-crlf");
    fx.write_codex_config(
        "model = \"o3\"\r\n\r\n[mcp_servers.codegraph]\r\ncommand = \"codegraph\"\r\nargs = [\"serve\"]\r\n",
    );
    fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(
        read(&fx.codex_config()),
        format!(
            "model = \"o3\"\r\n\r\n{}\r\n",
            CODEX_BLOCK.replace('\n', "\r\n")
        )
    );
    fx.run(&["uninstall", "--target=codex", "--global"]);
    assert_eq!(read(&fx.codex_config()), "model = \"o3\"\r\n");
}

#[test]
fn codex_leaves_an_entry_written_with_dotted_keys_as_written_and_says_so() {
    let fx = Fixture::new("codex-dotted");
    let input = "model = \"o3\"\n\n[mcp_servers]\ncodegraph.command = \"codegraph\"\ncodegraph.args = [\"serve\", \"--mcp\"]\n";
    fx.write_codex_config(input);

    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(read(&fx.codex_config()), input, "no second table: {out}");
    assert!(
        out.contains("Codex CLI: already configured — updating."),
        "{out}"
    );
    assert!(
        out.contains("Codex CLI: Unchanged ~/.codex/config.toml"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "Left the mcp_servers.codegraph entry in {} as you wrote it (dotted keys, line 4)",
            fx.codex_config().display()
        )),
        "{out}"
    );
    assert!(read(&fx.home.join(".codex").join("AGENTS.md")).contains("codegraph explore"));
    fx.run(&["skill", "update", "--target=codex", "--global"]);
    assert_eq!(read(&fx.codex_config()), input);

    fx.run(&["uninstall", "--target=codex", "--global"]);
    assert_eq!(
        read(&fx.codex_config()),
        "model = \"o3\"\n\n[mcp_servers]\n"
    );
}

#[test]
fn codex_refuses_a_table_beside_an_inline_mcp_servers_and_leaves_the_config_alone() {
    let fx = Fixture::new("codex-inline-parent");
    let input = "model = \"o3\"\nmcp_servers = { other = { command = \"x\" } }\n";
    fx.write_codex_config(input);
    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(read(&fx.codex_config()), input, "{out}");
    assert!(
        out.contains("Codex CLI: Skipped (left unchanged) ~/.codex/config.toml"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "{} sets mcp_servers as an inline table (line 2), so a [mcp_servers.codegraph] table can't be added without breaking the file",
            fx.codex_config().display()
        )),
        "{out}"
    );
}

#[test]
fn codex_uninstall_says_it_cannot_remove_codegraph_from_an_inline_mcp_servers() {
    let fx = Fixture::new("codex-inline-codegraph");
    let input = "model = \"o3\"\nmcp_servers = { codegraph = { command = \"codegraph\", args = [\"serve\", \"--mcp\"] } }\n";
    fx.write_codex_config(input);
    let out = fx.run(&["uninstall", "--target=codex", "--global"]);
    assert_eq!(read(&fx.codex_config()), input);
    assert!(
        out.contains(&format!(
            "{} sets mcp_servers.codegraph inside mcp_servers (an inline table, line 2), which CodeGraph can't edit safely",
            fx.codex_config().display()
        )),
        "{out}"
    );
}

// ===================== OpenCode's instructions block =========================
//
// OpenCode lists a direct MCP tool as `<server key>_<tool name>`, so under the
// `codegraph` key the installer writes, `codegraph_explore` is
// `codegraph_codegraph_explore` there, and the block's `codegraph_explore`
// sent OpenCode's agents after a tool that does not exist.

/// The sentence of OpenCode's block that maps its tool names back.
const OPENCODE_MAPPING: &str = "where other agents list `codegraph_explore`; if the server is registered under another key, that key replaces the first `codegraph_`.";

/// Every tool name standing alone in `text` (not inside a longer name), with
/// its 1-based line.
fn bare_tool_names(text: &str) -> Vec<(usize, &'static str)> {
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut found = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let bytes = line.as_bytes();
        for name in codegraph_mcp::schemas::TOOL_NAMES {
            for (at, _) in line.match_indices(name) {
                let before = at.checked_sub(1).map(|index| bytes[index]);
                let after = bytes.get(at + name.len()).copied();
                if !before.is_some_and(word) && !after.is_some_and(word) {
                    found.push((number + 1, name));
                }
            }
        }
    }
    found
}

/// `section` names each MCP tool the way OpenCode lists it, maps the names
/// back in one sentence, and keeps the CLI lines.
fn assert_opencode_block(section: &str, context: &str) {
    assert!(
        section.contains("`codegraph_codegraph_explore`"),
        "{context}: OpenCode's name for explore:\n{section}"
    );
    let lines: Vec<&str> = section.lines().collect();
    let mapping = lines
        .iter()
        .filter(|line| line.contains(OPENCODE_MAPPING))
        .count();
    assert_eq!(
        mapping, 1,
        "{context}: one sentence maps the names back:\n{section}"
    );
    let bare: Vec<(usize, &str)> = bare_tool_names(section)
        .into_iter()
        .filter(|(line, _)| !lines[line - 1].contains(OPENCODE_MAPPING))
        .collect();
    assert!(
        bare.is_empty(),
        "{context}: tool names OpenCode does not list: {bare:?}\n{section}"
    );
    assert!(
        section.contains("`codegraph explore`") && section.contains("`codegraph status . --json`"),
        "{context}: the CLI lines are kept:\n{section}"
    );
}

#[test]
fn opencode_writes_its_block_naming_the_tools_the_way_opencode_lists_them() {
    for location in ["global", "local"] {
        let fx = Fixture::new(&format!("opencode-block-{location}"));
        let agents = instructions_at(&fx, "opencode", location);
        let args = [
            "install",
            "--target=opencode",
            &format!("--{location}"),
            "--yes",
        ];
        fx.run(&args);
        let text = read(&agents);
        assert_opencode_block(text.strip_suffix('\n').unwrap(), location);

        let again = fx.run(&args);
        assert_eq!(
            read(&agents),
            text,
            "{location}: a re-install changes nothing"
        );
        assert!(changed_lines(&again, "opencode").is_empty(), "{again}");
    }
}

#[test]
fn opencode_replaces_the_plain_block_an_earlier_version_wrote_and_keeps_the_users_text() {
    let plain = fresh_section("codex", "local");
    let notes = "# My opencode rules\n\nAlways run the tests.\n\n";
    for location in ["global", "local"] {
        let fx = Fixture::new(&format!("opencode-earlier-{location}"));
        let agents = instructions_at(&fx, "opencode", location);
        fs::create_dir_all(agents.parent().unwrap()).unwrap();
        fs::write(&agents, format!("{notes}{plain}\n\n## More\n")).unwrap();
        let args = [
            "install",
            "--target=opencode",
            &format!("--{location}"),
            "--yes",
        ];

        fx.run(&args);
        let text = read(&agents);
        let section = text
            .strip_prefix(notes)
            .and_then(|rest| rest.strip_suffix("\n\n## More\n"))
            .unwrap_or_else(|| panic!("{location}: the text around the section is kept:\n{text}"));
        assert_opencode_block(section, location);

        let again = fx.run(&args);
        assert_eq!(
            read(&agents),
            text,
            "{location}: the next install is a no-op"
        );
        assert!(changed_lines(&again, "opencode").is_empty(), "{again}");
    }
}

#[test]
fn skill_update_moves_an_opencode_install_onto_its_block_once_and_keeps_the_users_text() {
    let plain = fresh_section("codex", "local");
    let fx = Fixture::new("opencode-skill-update");
    fx.run(&["install", "--target=opencode", "--global", "--yes"]);
    let agents = global_instructions(&fx, "opencode");
    let notes = "# My opencode rules\n\n";
    let earlier = format!("{notes}{plain}\n");
    fs::write(&agents, &earlier).unwrap();

    let preview = fx.run(&[
        "skill",
        "update",
        "--target=opencode",
        "--global",
        "--dry-run",
    ]);
    assert!(
        preview.contains("would refresh managed instructions"),
        "{preview}"
    );
    assert_eq!(read(&agents), earlier, "a dry run writes nothing");

    let out = fx.run(&["skill", "update", "--target=opencode", "--global"]);
    let text = read(&agents);
    let section = text
        .strip_prefix(notes)
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("the user's text is kept:\n{text}"));
    assert_opencode_block(section, "skill update");
    assert!(
        out.contains("Refreshed managed CodeGraph instructions"),
        "{out}"
    );

    let again = fx.run(&["skill", "update", "--target=opencode", "--global"]);
    assert!(again.contains("managed instructions up to date"), "{again}");
    assert_eq!(read(&agents), text);
}

#[test]
fn a_project_agents_md_shared_with_another_agent_settles_on_opencodes_block_in_either_order() {
    // Codex and Zuno read the project's AGENTS.md too.
    for other in ["codex", "zuno"] {
        for order in [[other, "opencode"], ["opencode", other]] {
            let context = order.join(" then ");
            let fx = Fixture::new(&format!("shared-agents-{}", order.join("-")));
            let agents = fx.project.join("AGENTS.md");
            for id in order {
                fx.run(&["install", &format!("--target={id}"), "--local", "--yes"]);
            }
            let text = read(&agents);
            assert_opencode_block(text.strip_suffix('\n').unwrap(), &context);
            for id in order {
                fx.run(&["install", &format!("--target={id}"), "--local", "--yes"]);
                assert_eq!(
                    read(&agents),
                    text,
                    "{id}, after {context}: a re-install changes nothing"
                );
            }
        }
    }
}

#[test]
fn another_agent_leaves_opencodes_block_in_a_crlf_file_byte_for_byte() {
    let opencode = fresh_section("opencode", "local");
    assert_opencode_block(&opencode, "a fresh OpenCode install");
    let fx = Fixture::new("opencode-block-crlf");
    let agents = fx.project.join("AGENTS.md");
    let content = format!("# Team rules\r\n\r\n{}\r\n", opencode.replace('\n', "\r\n"));
    fs::write(&agents, &content).unwrap();
    let out = fx.run(&["install", "--target=codex", "--local", "--yes"]);
    assert_eq!(read(&agents), content, "{out}");
}

#[test]
fn another_agent_still_replaces_any_other_block_with_its_own() {
    let plain = fresh_section("codex", "local");
    let fx = Fixture::new("codex-replaces-legacy");
    let agents = fx.project.join("AGENTS.md");
    fs::write(&agents, format!("{LEGACY_BLOCK}\n")).unwrap();
    fx.run(&["install", "--target=codex", "--local", "--yes"]);
    assert_eq!(read(&agents), format!("{plain}\n"));
}

// ===================== Files the installer can't read ========================
//
// An instructions file or agent config that is there but can't be read as
// UTF-8 text (another encoding, no permission) was treated as missing: install
// and the skill update refresh wrote CodeGraph's section or entry in its place,
// and reported the file as created. Only a path with nothing at it may be
// created; any other file is left byte for byte, with a note.

/// Notes in Latin-1: `ü` and `é` are single bytes, not UTF-8.
const LATIN1_NOTES: &[u8] =
    b"# Meine Notizen\n\nF\xfcr jedes Projekt: erst die Tests, dann der Caf\xe9.\n";

/// `text` in UTF-16LE with a byte-order mark, as Windows editors save "Unicode".
fn utf16le_with_bom(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xfe];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

impl Fixture {
    /// `path` as the installer prints it: `~/…` under the home directory.
    fn shown(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => format!("~/{}", rest.to_string_lossy().replace('\\', "/")),
            Err(_) => path.to_string_lossy().into_owned(),
        }
    }

    fn hermes_config(&self) -> PathBuf {
        self.root.join("hermes").join("config.yaml")
    }
}

fn write_bytes(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

/// The note for a file left unchanged because it is not UTF-8 text.
fn not_utf8_note(path: &Path) -> String {
    format!(
        "{} is not UTF-8 text, so CodeGraph left it unchanged. Save it as UTF-8, then run this again.",
        path.display()
    )
}

/// `out` reports `file` as skipped, with `note`.
fn assert_skipped_with_note(out: &str, name: &str, file: &str, note: &str, context: &str) {
    assert!(
        out.contains(&format!("{name}: Skipped (left unchanged) {file}\n")),
        "{context}: {out}"
    );
    assert!(
        out.contains(&format!("{name}: {note}\n")),
        "{context}: {out}"
    );
}

#[test]
fn an_instructions_file_in_another_encoding_is_left_byte_for_byte_with_a_note() {
    let utf16 = utf16le_with_bom("# My notes\r\n\r\nAlways run the tests first.\r\n");
    let cases = [
        ("claude", "Claude Code", LATIN1_NOTES.to_vec()),
        ("codex", "Codex CLI", utf16.clone()),
        ("gemini", "Gemini CLI", LATIN1_NOTES.to_vec()),
        ("opencode", "opencode", utf16),
        ("zuno", "Zuno", LATIN1_NOTES.to_vec()),
    ];
    for (id, name, bytes) in cases {
        let fx = Fixture::new(&format!("not-utf8-{id}"));
        let target = format!("--target={id}");
        let file = global_instructions(&fx, id);
        write_bytes(&file, &bytes);
        let shown = fx.shown(&file);
        let note = not_utf8_note(&file);

        let out = fx.run(&["install", &target, "--global", "--yes"]);
        assert_eq!(fs::read(&file).unwrap(), bytes, "{id}: install: {out}");
        assert_skipped_with_note(&out, name, &shown, &note, &format!("{id} install"));

        let preview = fx.run(&["skill", "update", &target, "--global", "--dry-run"]);
        assert!(
            preview.contains(&format!(
                "{name}: Skipped (left unchanged) managed instructions {shown}\n"
            )),
            "{id}: dry run: {preview}"
        );
        assert!(
            preview.contains(&format!("{name}: {note}\n")),
            "{id}: dry run: {preview}"
        );
        assert!(
            !preview.contains("would refresh managed CodeGraph instructions"),
            "{id}: dry run: {preview}"
        );

        let out = fx.run(&["skill", "update", &target, "--global"]);
        assert_eq!(fs::read(&file).unwrap(), bytes, "{id}: skill update: {out}");
        assert_skipped_with_note(&out, name, &shown, &note, &format!("{id} skill update"));
        assert!(
            !out.contains("Refreshed managed CodeGraph instructions"),
            "{id}: skill update: {out}"
        );

        let out = fx.run(&["uninstall", &target, "--global"]);
        assert_eq!(fs::read(&file).unwrap(), bytes, "{id}: uninstall: {out}");
        assert_skipped_with_note(&out, name, &shown, &note, &format!("{id} uninstall"));
    }
}

#[test]
fn a_codex_config_with_a_byte_that_is_not_utf8_is_left_byte_for_byte_with_a_note() {
    let fx = Fixture::new("codex-config-not-utf8");
    let bytes = b"model = \"o3\"\n# caf\xe9\n\n[mcp_servers.other]\ncommand = \"other\"\n";
    let file = fx.codex_config();
    write_bytes(&file, bytes);
    let note = not_utf8_note(&file);

    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "install: {out}");
    assert_skipped_with_note(&out, "Codex CLI", &fx.shown(&file), &note, "install");
    let out = fx.run(&["skill", "update", "--target=codex", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "skill update: {out}");
    let out = fx.run(&["uninstall", "--target=codex", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "uninstall: {out}");
    assert_skipped_with_note(&out, "Codex CLI", &fx.shown(&file), &note, "uninstall");
}

#[test]
fn a_hermes_config_with_a_byte_that_is_not_utf8_is_left_byte_for_byte_with_a_note() {
    let fx = Fixture::new("hermes-config-not-utf8");
    let bytes = b"model: big\n# caf\xe9\nmcp_servers:\n  other:\n    command: other\n";
    let file = fx.hermes_config();
    write_bytes(&file, bytes);
    let note = not_utf8_note(&file);

    let out = fx.run(&["install", "--target=hermes", "--global", "--yes"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "install: {out}");
    assert_skipped_with_note(&out, "Hermes Agent", &fx.shown(&file), &note, "install");
    let out = fx.run(&["skill", "update", "--target=hermes", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "skill update: {out}");
    let out = fx.run(&["uninstall", "--target=hermes", "--global"]);
    assert_eq!(fs::read(&file).unwrap(), bytes, "uninstall: {out}");
    assert_skipped_with_note(&out, "Hermes Agent", &fx.shown(&file), &note, "uninstall");
}

#[cfg(unix)]
#[test]
fn an_instructions_file_this_user_cannot_read_is_left_alone_with_a_note() {
    use std::os::unix::fs::PermissionsExt as _;

    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[an_instructions_file_this_user_cannot_read_is_left_alone_with_a_note] skipped: \
             running as root, whom no file mode keeps out"
        );
        return;
    }
    let fx = Fixture::new("instructions-mode-000");
    let file = global_instructions(&fx, "claude");
    write_bytes(&file, b"# My notes\n");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    let shown = fx.shown(&file);
    let cannot_read = format!("{} can't be read (", file.display());

    for args in [
        &["install", "--target=claude", "--global", "--yes"][..],
        &["skill", "update", "--target=claude", "--global"][..],
        &["uninstall", "--target=claude", "--global"][..],
    ] {
        let out = fx.run(args);
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0, "{args:?}: the file was replaced: {out}");
        assert!(
            out.contains(&format!("Claude Code: Skipped (left unchanged) {shown}\n")),
            "{args:?}: {out}"
        );
        let note = out
            .lines()
            .find(|line| line.contains(&cannot_read))
            .unwrap_or_else(|| panic!("{args:?}: no note: {out}"));
        assert!(
            note.ends_with("), so CodeGraph left it unchanged. Fix that, then run this again."),
            "{args:?}: {note}"
        );
    }
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(read(&file), "# My notes\n");
}

// ===================== A byte-order mark at the start of config.toml ========
//
// The TOML scan read the first line with a UTF-8 byte-order mark in front of
// it, so a table header, key or `mcp_servers` on that line went unseen and
// install added a second definition. A table defined twice is invalid TOML,
// and Codex then loaded none of the file.

#[test]
fn codex_reads_the_first_line_of_a_config_that_starts_with_a_byte_order_mark() {
    let header = "\u{feff}[mcp_servers.codegraph]\ncommand = \"x\"\n";
    let fx = Fixture::new("codex-bom-header");
    fx.write_codex_config(header);
    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let installed = read(&fx.codex_config());
    assert_eq!(installed, format!("\u{feff}{CODEX_BLOCK}\n"), "{out}");
    let table = toml::from_str::<toml::Table>(&installed).expect("valid TOML");
    assert_eq!(
        table["mcp_servers"]["codegraph"]["command"].as_str(),
        Some("codegraph")
    );
    assert!(
        out.contains("Codex CLI: already configured — updating."),
        "{out}"
    );
    fx.run(&["uninstall", "--target=codex", "--global"]);
    assert!(
        !fx.codex_config().exists(),
        "the table was all the file held: {:?}",
        fs::read(fx.codex_config())
    );

    let inline = "\u{feff}mcp_servers = { other = { command = \"x\" } }\n";
    let fx = Fixture::new("codex-bom-inline");
    fx.write_codex_config(inline);
    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    assert_eq!(read(&fx.codex_config()), inline, "{out}");
    assert!(
        out.contains("Codex CLI: Skipped (left unchanged) ~/.codex/config.toml\n"),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "{} sets mcp_servers as an inline table (line 1)",
            fx.codex_config().display()
        )),
        "{out}"
    );

    let dotted = "\u{feff}mcp_servers.codegraph.command = \"x\"\n";
    let fx = Fixture::new("codex-bom-dotted");
    fx.write_codex_config(dotted);
    let out = fx.run(&["install", "--target=codex", "--global", "--yes"]);
    let installed = read(&fx.codex_config());
    assert_eq!(installed, dotted, "{out}");
    let table = toml::from_str::<toml::Table>(&installed).expect("valid TOML");
    assert_eq!(
        table["mcp_servers"]["codegraph"]["command"].as_str(),
        Some("x")
    );
    assert!(
        out.contains("as you wrote it (dotted keys, line 1)"),
        "{out}"
    );
}

// ===================== The install summary names agents left unconnected ====
//
// A target whose MCP config was left unchanged (a Codex or Hermes shape that
// can't take the entry, a JSON config that doesn't parse, a file that can't be
// read as UTF-8 text) was still listed in "Done! Restart your agent to use
// CodeGraph: …". The command still exits 0, as it always has for a config it
// skips, but such an agent is named on a line of its own with the file to
// look at.

/// `args` run to completion with exit status 0, and their standard output.
fn install_summary(fx: &Fixture, args: &[&str]) -> String {
    let output = fx.output(args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn the_done_line_of_a_normal_install_is_unchanged() {
    let fx = Fixture::new("done-line-one");
    let out = install_summary(&fx, &["install", "--target=codex", "--global", "--yes"]);
    assert!(
        out.ends_with("\n\nDone! Restart your agent to use CodeGraph: Codex CLI\n"),
        "{out}"
    );
    let fx = Fixture::new("done-line-two");
    let out = install_summary(
        &fx,
        &["install", "--target=claude,codex", "--global", "--yes"],
    );
    assert!(
        out.ends_with("\n\nDone! Restart your agents to use CodeGraph: Claude Code, Codex CLI\n"),
        "{out}"
    );
}

#[test]
fn an_instructions_file_left_unchanged_does_not_take_the_agent_off_the_done_line() {
    let fx = Fixture::new("done-line-instructions-skipped");
    write_bytes(&global_instructions(&fx, "claude"), LATIN1_NOTES);
    let out = install_summary(&fx, &["install", "--target=claude", "--global", "--yes"]);
    assert!(
        out.ends_with("\n\nDone! Restart your agent to use CodeGraph: Claude Code\n"),
        "{out}"
    );
    assert!(!out.contains("was not added"), "{out}");
}

#[test]
fn an_agent_whose_mcp_config_was_left_unchanged_is_named_apart_from_the_done_line() {
    let inline = "model = \"o3\"\nmcp_servers = { other = { command = \"x\" } }\n";
    let codex_line = "\n\nCodeGraph's MCP server was not added for Codex CLI (~/.codex/config.toml): \
         that file was left unchanged. Fix it, then run this again.\n";

    let fx = Fixture::new("not-added-with-another");
    fx.write_codex_config(inline);
    let out = install_summary(
        &fx,
        &["install", "--target=claude,codex", "--global", "--yes"],
    );
    assert!(
        out.contains("\n\nDone! Restart your agent to use CodeGraph: Claude Code\n"),
        "{out}"
    );
    assert!(out.ends_with(codex_line), "{out}");
    assert_eq!(read(&fx.codex_config()), inline);

    let fx = Fixture::new("not-added-alone");
    fx.write_codex_config(inline);
    let out = install_summary(&fx, &["install", "--target=codex", "--global", "--yes"]);
    assert!(!out.contains("Done!"), "{out}");
    assert!(out.ends_with(codex_line), "{out}");
}

#[test]
fn agents_whose_json_or_unreadable_config_was_left_unchanged_are_named_with_their_files() {
    let fx = Fixture::new("not-added-json-and-hermes");
    let claude_json = fx.home.join(".claude.json");
    write_bytes(&claude_json, b"{ broken");
    write_bytes(&fx.hermes_config(), b"model: big\n# caf\xe9\n");
    let out = install_summary(
        &fx,
        &["install", "--target=claude,hermes", "--global", "--yes"],
    );
    assert!(!out.contains("Done!"), "{out}");
    assert!(
        out.ends_with(&format!(
            "\n\nCodeGraph's MCP server was not added for Claude Code (~/.claude.json), \
             Hermes Agent ({}): those files were left unchanged. Fix them, then run \
             this again.\n",
            fx.shown(&fx.hermes_config())
        )),
        "{out}"
    );
    assert_eq!(fs::read(&claude_json).unwrap(), b"{ broken");
}

// ===================== JSON configs the installer can't read =================
//
// A JSON config that is there but can't be read as UTF-8 text was taken for a
// missing one: install wrote a fresh config in its place, after copying one in
// another encoding to `<name>.backup` and without a copy of one it could not
// open, and reported it as created. Only a path with nothing at it may be
// created; any other file is left byte for byte, without a backup, with a
// note, and an agent whose MCP config is left that way is named apart from the
// `Done!` line.

/// Every target that keeps its MCP entry in a JSON config, with its display
/// name and a location it supports. Qoder's global config sits under a
/// directory Qoder creates when it first runs, so Qoder is tested locally.
const JSON_TARGETS: &[(&str, &str, &str)] = &[
    ("claude", "Claude Code", "global"),
    ("cursor", "Cursor", "global"),
    ("gemini", "Gemini CLI", "global"),
    ("opencode", "opencode", "global"),
    ("antigravity", "Antigravity IDE", "global"),
    ("kiro", "Kiro", "global"),
    ("trae", "Trae", "global"),
    ("qoder", "Qoder", "local"),
    ("zed", "Zed", "global"),
    ("vscode", "VS Code (GitHub Copilot)", "global"),
    ("copilot-cli", "GitHub Copilot CLI", "global"),
    ("jetbrains", "JetBrains IDEs (GitHub Copilot)", "global"),
];

/// A JSON config in Latin-1: `é` is a single byte, not UTF-8.
const LATIN1_JSON: &[u8] = b"{\n  \"theme\": \"Caf\xe9\"\n}\n";

/// The JSON config `id` keeps its MCP entry in at `location`, as `install
/// --print-config` names it.
fn json_config(fx: &Fixture, id: &str, location: &str) -> PathBuf {
    let out = fx.run(&["install", "--print-config", id, &format!("--{location}")]);
    let path = out
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("# Add to "))
        .unwrap_or_else(|| panic!("{id}: no config path in {out}"));
    PathBuf::from(path)
}

/// The closing line of an install that left `name`'s MCP config, shown as
/// `shown`, unchanged.
fn not_added_line(name: &str, shown: &str) -> String {
    format!(
        "\n\nCodeGraph's MCP server was not added for {name} ({shown}): that file was left \
         unchanged. Fix it, then run this again.\n"
    )
}

/// Record in `failures` what a command did to `file`, which it must leave
/// holding `bytes`, with no backup beside it.
fn left_alone(file: &Path, bytes: &[u8], context: &str, out: &str, failures: &mut Vec<String>) {
    if fs::read(file).ok().as_deref() != Some(bytes) {
        failures.push(format!("{context}: {} was changed: {out}", file.display()));
    }
    let backup = file.with_extension("backup");
    if backup.exists() {
        failures.push(format!("{context}: {} was made: {out}", backup.display()));
    }
}

#[test]
fn a_json_config_that_is_not_utf8_is_left_byte_for_byte_with_a_note() {
    let mut failures = Vec::new();
    for &(id, name, location) in JSON_TARGETS {
        let fx = Fixture::new(&format!("json-not-utf8-{id}"));
        let file = json_config(&fx, id, location);
        write_bytes(&file, LATIN1_JSON);
        let shown = fx.shown(&file);
        let skipped = format!("{name}: Skipped (left unchanged) {shown}\n");
        let noted = format!("{name}: {}\n", not_utf8_note(&file));
        let target = format!("--target={id}");
        let location = format!("--{location}");

        let out = install_summary(&fx, &["install", &target, &location, "--yes"]);
        left_alone(
            &file,
            LATIN1_JSON,
            &format!("{id} install"),
            &out,
            &mut failures,
        );
        if !out.contains(&skipped) || !out.contains(&noted) {
            failures.push(format!("{id} install: no Skipped line and note: {out}"));
        }
        if out.contains("Done!") || !out.ends_with(&not_added_line(name, &shown)) {
            failures.push(format!("{id} install: summary: {out}"));
        }

        for args in [&["--dry-run"][..], &[][..]] {
            let mut command = vec!["skill", "update", target.as_str(), location.as_str()];
            command.extend_from_slice(args);
            let out = fx.run(&command);
            let context = format!("{id} skill update {args:?}");
            left_alone(&file, LATIN1_JSON, &context, &out, &mut failures);
        }

        let out = fx.run(&["uninstall", &target, &location]);
        left_alone(
            &file,
            LATIN1_JSON,
            &format!("{id} uninstall"),
            &out,
            &mut failures,
        );
        if !out.contains(&skipped) || !out.contains(&noted) {
            failures.push(format!("{id} uninstall: no Skipped line and note: {out}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[cfg(unix)]
#[test]
fn a_json_config_this_user_cannot_read_is_left_alone_with_a_note() {
    use std::os::unix::fs::PermissionsExt as _;

    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[a_json_config_this_user_cannot_read_is_left_alone_with_a_note] skipped: \
             running as root, whom no file mode keeps out"
        );
        return;
    }
    let text = b"{\n  \"theme\": \"dark\"\n}\n";
    for (id, name) in [("claude", "Claude Code"), ("gemini", "Gemini CLI")] {
        let fx = Fixture::new(&format!("json-mode-000-{id}"));
        let file = json_config(&fx, id, "global");
        write_bytes(&file, text);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        let shown = fx.shown(&file);
        let cannot_read = format!("{name}: {} can't be read (", file.display());
        let target = format!("--target={id}");
        let target = target.as_str();

        for args in [
            &["install", target, "--global", "--yes"][..],
            &["skill", "update", target, "--global", "--dry-run"][..],
            &["skill", "update", target, "--global"][..],
            &["uninstall", target, "--global"][..],
        ] {
            let out = fx.run(args);
            let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0, "{id} {args:?}: the file was replaced: {out}");
            let backup = file.with_extension("backup");
            assert!(!backup.exists(), "{id} {args:?}: backed up: {out}");
            if args[0] == "skill" {
                continue;
            }
            assert!(
                out.contains(&format!("{name}: Skipped (left unchanged) {shown}\n")),
                "{id} {args:?}: {out}"
            );
            let note = out
                .lines()
                .find(|line| line.starts_with(&cannot_read))
                .unwrap_or_else(|| panic!("{id} {args:?}: no note: {out}"));
            assert!(
                note.ends_with("), so CodeGraph left it unchanged. Fix that, then run this again."),
                "{id} {args:?}: {note}"
            );
            if args[0] == "install" {
                assert!(
                    out.ends_with(&not_added_line(name, &shown)),
                    "{id} {args:?}: {out}"
                );
            }
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read(&file).unwrap(), text, "{id}");
    }
}

#[test]
fn claude_settings_that_are_not_utf8_are_left_alone_and_claude_stays_on_the_done_line() {
    let fx = Fixture::new("claude-settings-not-utf8");
    let settings = fx.home.join(".claude").join("settings.json");
    write_bytes(&settings, LATIN1_JSON);
    let backup = settings.with_extension("backup");
    let shown = fx.shown(&settings);
    let skipped = format!("Claude Code: Skipped (left unchanged) {shown}\n");
    let noted = format!("Claude Code: {}\n", not_utf8_note(&settings));

    // `--yes` adds CodeGraph's permissions and `--prompt-hook` its hook, both
    // in settings.json: the file is skipped, and said so, once.
    let out = install_summary(
        &fx,
        &[
            "install",
            "--target=claude",
            "--global",
            "--yes",
            "--prompt-hook",
        ],
    );
    assert_eq!(fs::read(&settings).unwrap(), LATIN1_JSON, "install: {out}");
    assert!(!backup.exists(), "install: {out}");
    assert_eq!(out.matches(&skipped).count(), 1, "install: {out}");
    assert_eq!(out.matches(&noted).count(), 1, "install: {out}");
    assert!(
        out.ends_with("\n\nDone! Restart your agent to use CodeGraph: Claude Code\n"),
        "install: {out}"
    );

    let out = fx.run(&["uninstall", "--target=claude", "--global"]);
    assert_eq!(
        fs::read(&settings).unwrap(),
        LATIN1_JSON,
        "uninstall: {out}"
    );
    assert!(!backup.exists(), "uninstall: {out}");
    assert_eq!(out.matches(&skipped).count(), 1, "uninstall: {out}");
    assert_eq!(out.matches(&noted).count(), 1, "uninstall: {out}");
}

// ===================== The uninstall summary names files left unchanged ======
//
// Uninstall leaves a file it can't read as UTF-8 text as it is, and says so
// for that file. Its closing line did not: it said CodeGraph was removed, or
// that CodeGraph "was not configured in any agent", while CodeGraph's entry
// may still be in the file it left. Such files are named on a line of their
// own, with their agents.

/// A Latin-1 `~/.claude.json` that holds CodeGraph's entry.
const LATIN1_CLAUDE_JSON: &[u8] = b"{\n  \"mcpServers\": {\n    \"codegraph\": {\n      \"command\": \"codegraph\"\n    }\n  },\n  \"theme\": \"Caf\xe9\"\n}\n";

#[test]
fn the_uninstall_summary_of_a_normal_uninstall_is_unchanged() {
    let fx = Fixture::new("uninstall-summary-normal");
    install_summary(&fx, &["install", "--target=claude", "--global", "--yes"]);
    let out = install_summary(&fx, &["uninstall", "--target=claude", "--global"]);
    assert!(
        out.ends_with("\n\nRemoved CodeGraph from 1 agent: Claude Code. Restart it to apply.\n"),
        "{out}"
    );
    let out = install_summary(&fx, &["uninstall", "--target=claude", "--global"]);
    assert!(
        out.ends_with(
            "\n\nCodeGraph was not configured in any global agent — nothing to remove.\n"
        ),
        "{out}"
    );
}

#[test]
fn a_file_uninstall_left_unchanged_is_named_after_what_it_removed() {
    let fx = Fixture::new("uninstall-summary-removed-and-left");
    install_summary(&fx, &["install", "--target=claude", "--global", "--yes"]);
    let claude_json = fx.home.join(".claude.json");
    write_bytes(&claude_json, LATIN1_CLAUDE_JSON);
    let out = install_summary(&fx, &["uninstall", "--target=claude", "--global"]);
    assert_eq!(fs::read(&claude_json).unwrap(), LATIN1_CLAUDE_JSON, "{out}");
    assert!(
        out.ends_with(
            "\n\nRemoved CodeGraph from 1 agent: Claude Code. Restart it to apply.\n\n\
             CodeGraph's entry may still be in Claude Code (~/.claude.json): that file was \
             left unchanged. Fix it, then run this again.\n"
        ),
        "{out}"
    );
}

#[test]
fn an_uninstall_that_only_left_files_unchanged_does_not_say_codegraph_was_not_configured() {
    let fx = Fixture::new("uninstall-summary-only-left");
    let claude_json = fx.home.join(".claude.json");
    write_bytes(&claude_json, LATIN1_CLAUDE_JSON);
    let out = install_summary(&fx, &["uninstall", "--target=claude", "--global"]);
    assert_eq!(fs::read(&claude_json).unwrap(), LATIN1_CLAUDE_JSON, "{out}");
    assert!(!out.contains("was not configured"), "{out}");
    assert!(!out.contains("Removed CodeGraph"), "{out}");
    assert!(
        out.ends_with(
            "\n\nCodeGraph's entry may still be in Claude Code (~/.claude.json): that file was \
             left unchanged. Fix it, then run this again.\n"
        ),
        "{out}"
    );

    let fx = Fixture::new("uninstall-summary-only-left-several");
    write_bytes(&fx.home.join(".claude.json"), LATIN1_CLAUDE_JSON);
    write_bytes(&global_instructions(&fx, "claude"), LATIN1_NOTES);
    let codex_bytes = b"# caf\xe9\n[mcp_servers.codegraph]\ncommand = \"codegraph\"\n";
    write_bytes(&fx.codex_config(), codex_bytes);
    let out = install_summary(&fx, &["uninstall", "--target=claude,codex", "--global"]);
    assert_eq!(fs::read(fx.codex_config()).unwrap(), codex_bytes, "{out}");
    assert!(!out.contains("was not configured"), "{out}");
    assert!(
        out.ends_with(
            "\n\nCodeGraph's entries may still be in Claude Code (~/.claude.json, \
             ~/.claude/CLAUDE.md), Codex CLI (~/.codex/config.toml): those files were left \
             unchanged. Fix them, then run this again.\n"
        ),
        "{out}"
    );
}

// ===================== No note about MCP changes after a skipped config ======
//
// An install that left an agent's MCP config unchanged still printed what
// follows a change to it: "CodeGraph MCP configured for project …", "Restart …
// for MCP changes to take effect." and, for a Codex project, that its config
// applies once the project is trusted. None of it holds when the config was
// skipped, and the summary says the server was not added.

/// Each target and location whose install follows a change to its MCP config
/// with notes, and those notes.
const MCP_CHANGE_NOTES: &[(&str, &str, &[&str])] = &[
    (
        "zed",
        "local",
        &[
            "CodeGraph MCP configured for project",
            "Restart Zed for MCP changes to take effect.",
        ],
    ),
    (
        "kiro",
        "local",
        &[
            "CodeGraph MCP configured for project",
            "Restart Kiro for MCP changes to take effect.",
        ],
    ),
    (
        "trae",
        "local",
        &[
            "CodeGraph MCP configured for project",
            "Restart Trae for MCP changes to take effect.",
        ],
    ),
    (
        "qoder",
        "local",
        &[
            "CodeGraph MCP configured for project",
            "Restart Qoder for MCP changes to take effect.",
        ],
    ),
    (
        "vscode",
        "local",
        &[
            "CodeGraph MCP configured for project",
            "Reload VS Code for MCP changes to take effect.",
        ],
    ),
    (
        "cursor",
        "local",
        &["Restart Cursor for MCP changes to take effect."],
    ),
    (
        "cursor",
        "global",
        &["Restart Cursor for MCP changes to take effect."],
    ),
    (
        "antigravity",
        "global",
        &["Restart Antigravity for MCP changes to take effect."],
    ),
    (
        "trae",
        "global",
        &["Restart Trae for MCP changes to take effect."],
    ),
    (
        "qoder",
        "global",
        &["Restart Qoder for MCP changes to take effect."],
    ),
    (
        "vscode",
        "global",
        &["Reload VS Code for MCP changes to take effect."],
    ),
    (
        "jetbrains",
        "global",
        &["Restart the IDE for MCP changes to take effect."],
    ),
    (
        "codex",
        "local",
        &["only after this project is marked trusted"],
    ),
    (
        "zuno",
        "local",
        &["only after this project is marked trusted"],
    ),
];

/// The MCP config `id` installs into at `location`, put in place holding
/// `bytes` when given. Qoder's global config is found only once Qoder has
/// made its directory, so that config is always put in place.
fn mcp_config_for(fx: &Fixture, id: &str, location: &str, bytes: Option<&[u8]>) -> PathBuf {
    if (id, location) == ("qoder", "global") {
        let file = fx
            .home
            .join(".qoder-server")
            .join("data")
            .join("Machine")
            .join("mcp.json");
        write_bytes(&file, bytes.unwrap_or(b"{}\n"));
        return file;
    }
    let file = json_config(fx, id, location);
    if let Some(bytes) = bytes {
        write_bytes(&file, bytes);
    }
    file
}

#[test]
fn an_install_that_left_the_mcp_config_unchanged_prints_no_note_about_mcp_changes() {
    let mut failures = Vec::new();
    for &(id, location, notes) in MCP_CHANGE_NOTES {
        let target = format!("--target={id}");
        let at = format!("--{location}");
        let args = ["install", target.as_str(), at.as_str(), "--yes"];

        let fx = Fixture::new(&format!("mcp-notes-normal-{id}-{location}"));
        mcp_config_for(&fx, id, location, None);
        let out = install_summary(&fx, &args);
        for note in notes {
            if !out.contains(note) {
                failures.push(format!(
                    "{id} {location} normal install: no {note:?}: {out}"
                ));
            }
        }

        let fx = Fixture::new(&format!("mcp-notes-skipped-{id}-{location}"));
        let unusable: &[u8] = if id == "codex" || id == "zuno" {
            b"mcp_servers = 1\n"
        } else {
            b"{ broken"
        };
        let file = mcp_config_for(&fx, id, location, Some(unusable));
        let out = install_summary(&fx, &args);
        if fs::read(&file).unwrap() != unusable {
            failures.push(format!(
                "{id} {location}: {} was changed: {out}",
                file.display()
            ));
        }
        let skipped = format!(": Skipped (left unchanged) {}\n", fx.shown(&file));
        if !out.contains(&skipped) {
            failures.push(format!("{id} {location}: no Skipped line: {out}"));
        }
        for note in notes {
            if out.contains(note) {
                failures.push(format!("{id} {location} skipped config: {note:?}: {out}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ===================== A link is written through, never replaced =============
//
// Instructions and config files are often links into a dotfiles or team
// repository (`~/.codex/AGENTS.md -> ~/dotfiles/AGENTS.md`). Every write went
// to `<name>.tmp.<pid>` and was renamed onto the path, and a rename replaces
// the link itself: install left a detached copy, so the shared file never got
// CodeGraph's entry and later edits to it no longer reached the agent, and
// uninstall deleted a link whose file it had emptied. A link is written
// through instead, and in a project only to a file inside the project.

fn is_link(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Make `link` a file link whose text is `text`, creating the folder that
/// holds it.
fn make_file_link(text: &Path, link: &Path) -> std::io::Result<()> {
    fs::create_dir_all(link.parent().unwrap())?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(text, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(text, link)
    }
}

/// Make `link` a link to the folder `target`: a symlink, or on Windows a
/// junction, which needs no special rights.
fn make_folder_link(target: &Path, link: &Path) {
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run mklink");
        assert!(
            status.success(),
            "mklink /J {} {}",
            link.display(),
            target.display()
        );
    }
}

/// Whether this machine can create a file link. Windows allows one only with
/// Developer Mode or administrator rights; where it can't, `test` says why it
/// is skipped rather than passing without running.
fn file_links_work(test: &str) -> bool {
    let dir = std::env::temp_dir().join(format!(
        "cg-link-probe-{}-{}",
        std::process::id(),
        now_nanos()
    ));
    let made = make_file_link(&dir.join("target"), &dir.join("link"));
    let _ = fs::remove_dir_all(&dir);
    match made {
        Ok(()) => true,
        Err(error) => {
            eprintln!("[{test}] skipped: this machine can't create a file link ({error})");
            false
        }
    }
}

/// `link`'s text, which install and uninstall must leave as it was.
fn link_text(link: &Path) -> Option<PathBuf> {
    is_link(link).then(|| fs::read_link(link).ok()).flatten()
}

impl Fixture {
    /// `<root>/dotfiles/<name>`, holding `content` when given; its folder
    /// always exists.
    fn dotfile(&self, name: &str, content: Option<&str>) -> PathBuf {
        let file = self.root.join("dotfiles").join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        if let Some(content) = content {
            fs::write(&file, content).unwrap();
        }
        file
    }

    /// The project as the installer sees its working directory, which on Unix
    /// is a real path: `/var/...` reads as `/private/var/...` on macOS.
    fn cwd(&self) -> PathBuf {
        if cfg!(unix) {
            fs::canonicalize(&self.project).unwrap()
        } else {
            self.project.clone()
        }
    }

    /// Make `link` a link to `target`, creating the folder that holds it,
    /// and return its text as the system reports it, which install and
    /// uninstall must leave as it is.
    fn link(&self, link: &Path, target: &Path) -> PathBuf {
        make_file_link(target, link).unwrap_or_else(|error| {
            panic!("link {} -> {}: {error}", link.display(), target.display())
        });
        fs::read_link(link).unwrap()
    }
}

/// A folder outside the fixture, removed when this is dropped, also when the
/// test fails.
struct RemovedOnDrop(PathBuf);

impl Drop for RemovedOnDrop {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The real path of `path`, which exists, as a note names it: on Windows
/// without the `\\?\` prefix `canonicalize` puts in front.
fn real_path_as_noted(path: &Path) -> PathBuf {
    let real = fs::canonicalize(path).unwrap();
    match real.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => real,
    }
}

/// The combined output of a finished command.
fn all_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Every target, and the locations it supports.
const LINKED_TARGETS: &[(&str, &[&str])] = &[
    ("claude", &["global", "local"]),
    ("cursor", &["global", "local"]),
    ("codex", &["global", "local"]),
    ("opencode", &["global", "local"]),
    ("hermes", &["global"]),
    ("gemini", &["global", "local"]),
    ("antigravity", &["global"]),
    ("kiro", &["global", "local"]),
    ("trae", &["global", "local"]),
    ("qoder", &["global", "local"]),
    ("zed", &["global", "local"]),
    ("zuno", &["global", "local"]),
    ("vscode", &["global", "local"]),
    ("copilot-cli", &["global"]),
    ("jetbrains", &["global"]),
];

/// The files an install of `id` at `location` creates or updates, relative to
/// the fixture root, and whether each was there before. The skill is left
/// out: it is CodeGraph's own file, not the agent's.
fn installed_files(id: &str, location: &str) -> Vec<(PathBuf, bool)> {
    let fx = Fixture::new(&format!("link-paths-{id}-{location}"));
    if (id, location) == ("qoder", "global") {
        mcp_config_for(&fx, id, location, None);
    }
    let target = format!("--target={id}");
    let at = format!("--{location}");
    let out = install_summary(&fx, &["install", &target, &at, "--yes"]);
    out.lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once(": ")?;
            let (existed, shown) = match rest.split_once(' ') {
                Some(("Created", shown)) => (false, shown),
                Some(("Updated", shown)) => (true, shown),
                _ => return None,
            };
            let path = match shown.strip_prefix("~/") {
                Some(tail) => fx.home.join(tail),
                None => PathBuf::from(shown),
            };
            let real_root = fs::canonicalize(&fx.root).unwrap();
            let relative = path
                .strip_prefix(&fx.root)
                .or_else(|_| path.strip_prefix(&real_root))
                .ok()?
                .to_path_buf();
            let skill = relative
                .components()
                .any(|part| matches!(part.as_os_str().to_str(), Some("skills" | "skill")));
            (!skill).then_some((relative, existed))
        })
        .collect()
}

#[test]
fn every_target_keeps_each_of_its_files_that_is_a_link_through_install_and_uninstall() {
    if !file_links_work(
        "every_target_keeps_each_of_its_files_that_is_a_link_through_install_and_uninstall",
    ) {
        return;
    }
    let mut failures = Vec::new();
    for &(id, locations) in LINKED_TARGETS {
        for &location in locations {
            let context = format!("{id} --{location}");
            let files = installed_files(id, location);
            if files.is_empty() {
                failures.push(format!("{context}: install wrote no file"));
                continue;
            }
            let fx = Fixture::new(&format!("link-every-{id}-{location}"));
            // A project's links lead to files in the project: one that leads
            // out of it is not written through.
            let shared = match location {
                "local" => fx.project.join("linked"),
                _ => fx.root.join("dotfiles"),
            };
            fs::create_dir_all(&shared).unwrap();
            let links: Vec<(PathBuf, PathBuf, PathBuf)> = files
                .iter()
                .enumerate()
                .map(|(index, (relative, existed))| {
                    let link = fx.root.join(relative);
                    let name = link.file_name().unwrap().to_string_lossy();
                    let file = shared.join(format!("{index}-{name}"));
                    if *existed {
                        fs::write(&file, "{}\n").unwrap();
                    }
                    let text = fx.link(&link, &file);
                    (link, file, text)
                })
                .collect();
            let target = format!("--target={id}");
            let at = format!("--{location}");

            let out = fx.output(&["install", &target, &at, "--yes"]);
            let shown = all_output(&out);
            if !out.status.success() {
                failures.push(format!("{context} install failed: {shown}"));
            }
            for (link, file, text) in &links {
                if link_text(link).as_ref() != Some(text) {
                    failures.push(format!(
                        "{context} install: {} is no longer a link to {}: {shown}",
                        link.display(),
                        file.display()
                    ));
                } else if !file.is_file() {
                    failures.push(format!(
                        "{context} install: nothing was written through {} to {}: {shown}",
                        link.display(),
                        file.display()
                    ));
                }
            }

            let out = fx.output(&["uninstall", &target, &at]);
            let shown = all_output(&out);
            if !out.status.success() {
                failures.push(format!("{context} uninstall failed: {shown}"));
            }
            for (link, file, text) in &links {
                if link_text(link).as_ref() != Some(text) {
                    failures.push(format!(
                        "{context} uninstall: {} is no longer a link to {}: {shown}",
                        link.display(),
                        file.display()
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn linked_files_get_codegraphs_entries_next_to_the_users_and_uninstall_takes_only_those_out() {
    if !file_links_work(
        "linked_files_get_codegraphs_entries_next_to_the_users_and_uninstall_takes_only_those_out",
    ) {
        return;
    }
    let fx = Fixture::new("link-shared-files");
    let claude_json = fx.dotfile("claude.json", Some("{\n  \"numStartups\": 3\n}\n"));
    let claude_md = fx.dotfile("CLAUDE.md", Some("# my claude notes\n"));
    let agents_md = fx.dotfile("AGENTS.md", Some("# shared rules\n\nBe terse.\n"));
    let codex_toml = fx.dotfile("codex.toml", Some("model = \"o3\"\n"));
    let opencode = fx.dotfile(
        "opencode.jsonc",
        Some("{\n  // my theme\n  \"theme\": \"tokyonight\"\n}\n"),
    );
    let cursor = fx.dotfile(
        "cursor-mcp.json",
        Some("{\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"x\"\n    }\n  }\n}\n"),
    );
    let shared = [
        &claude_json,
        &claude_md,
        &agents_md,
        &codex_toml,
        &opencode,
        &cursor,
    ];
    let original: Vec<String> = shared.iter().map(|file| read(file)).collect();
    let xdg = fx.root.join("xdg");
    let links = [
        (fx.home.join(".claude.json"), &claude_json),
        (fx.home.join(".claude").join("CLAUDE.md"), &claude_md),
        // Two agents sharing one instructions file.
        (fx.home.join(".codex").join("AGENTS.md"), &agents_md),
        (xdg.join("opencode").join("AGENTS.md"), &agents_md),
        (fx.home.join(".codex").join("config.toml"), &codex_toml),
        (xdg.join("opencode").join("opencode.jsonc"), &opencode),
        (fx.home.join(".cursor").join("mcp.json"), &cursor),
    ];
    let texts: Vec<PathBuf> = links
        .iter()
        .map(|(link, file)| fx.link(link, file))
        .collect();
    let targets = "--target=claude,codex,opencode,cursor";

    let out = fx.run(&["install", targets, "--global"]);
    let claude = read_json(&claude_json);
    assert_eq!(claude["numStartups"], 3, "{out}");
    assert!(claude["mcpServers"]["codegraph"].is_object(), "{out}");
    assert_eq!(
        read(&claude_md),
        format!(
            "# my claude notes\n\n{}\n",
            fresh_section("claude", "global")
        ),
        "{out}"
    );
    // opencode's section names the tools both ways, so the shared file keeps it.
    assert_eq!(
        read(&agents_md),
        format!(
            "# shared rules\n\nBe terse.\n\n{}\n",
            fresh_section("opencode", "global")
        ),
        "{out}"
    );
    let toml = read(&codex_toml);
    assert!(
        toml.contains("model = \"o3\"") && toml.contains("[mcp_servers.codegraph]"),
        "{toml}\n{out}"
    );
    let jsonc = read(&opencode);
    assert!(jsonc.contains("// my theme"), "{jsonc}\n{out}");
    assert!(
        crate_jsonc(&jsonc)["mcp"]["servers"]["codegraph"].is_object(),
        "{jsonc}\n{out}"
    );
    let servers = read_json(&cursor)["mcpServers"].clone();
    assert_eq!(servers["other"]["command"], "x", "{out}");
    assert!(servers["codegraph"].is_object(), "{out}");
    for ((link, _), text) in links.iter().zip(&texts) {
        assert_eq!(link_text(link).as_ref(), Some(text), "{out}");
    }

    // Re-running is a no-op through the links too.
    let again = fx.run(&["install", targets, "--global"]);
    for (link, _) in &links {
        let shown = fx.shown(link);
        assert!(
            !again.contains(&format!("Created {shown}\n"))
                && !again.contains(&format!("Updated {shown}\n")),
            "{shown}: {again}"
        );
    }

    let out = fx.run(&["uninstall", targets, "--global"]);
    assert_eq!(
        read_json(&claude_json),
        serde_json::json!({ "numStartups": 3 }),
        "{out}"
    );
    assert_eq!(read(&claude_md), original[1], "{out}");
    assert_eq!(read(&agents_md), original[2], "{out}");
    assert_eq!(read(&codex_toml), original[3], "{out}");
    let jsonc = read(&opencode);
    assert!(jsonc.contains("// my theme"), "{jsonc}\n{out}");
    let parsed = crate_jsonc(&jsonc);
    assert_eq!(parsed["theme"], "tokyonight", "{jsonc}\n{out}");
    assert!(parsed.get("mcp").is_none(), "{jsonc}\n{out}");
    assert_eq!(
        read_json(&cursor),
        serde_json::json!({ "mcpServers": { "other": { "command": "x" } } }),
        "{out}"
    );
    for ((link, _), text) in links.iter().zip(&texts) {
        assert_eq!(link_text(link).as_ref(), Some(text), "{out}");
    }
}

#[test]
fn a_relative_link_keeps_its_text_and_is_followed_from_the_folder_that_really_holds_it() {
    if !file_links_work(
        "a_relative_link_keeps_its_text_and_is_followed_from_the_folder_that_really_holds_it",
    ) {
        return;
    }
    // `~/.codex` is itself a folder link into the dotfiles repository, and the
    // files in it point one level up, relative to the real folder.
    let fx = Fixture::new("link-relative");
    let real_codex = fx.root.join("dotfiles").join("codex");
    fs::create_dir_all(&real_codex).unwrap();
    let codex_dir = fx.home.join(".codex");
    make_folder_link(&real_codex, &codex_dir);
    let agents_text = fx.link(
        &real_codex.join("AGENTS.md"),
        &Path::new("..").join("AGENTS.md"),
    );
    let toml_text = fx.link(
        &real_codex.join("config.toml"),
        &Path::new("..").join("codex.toml"),
    );
    let codex_toml = fx.dotfile("codex.toml", Some("model = \"o3\"\n"));
    // Only the file AGENTS.md leads to is missing: it is created where the
    // link really points, dotfiles/AGENTS.md, not at a lexical ~/AGENTS.md.

    let out = fx.run(&["install", "--target=codex", "--global"]);
    assert_eq!(
        link_text(&real_codex.join("AGENTS.md")),
        Some(agents_text),
        "{out}"
    );
    assert_eq!(
        link_text(&real_codex.join("config.toml")),
        Some(toml_text),
        "{out}"
    );
    assert!(is_link(&codex_dir), "{out}");
    assert_eq!(
        read(&fx.root.join("dotfiles").join("AGENTS.md")),
        format!("{}\n", fresh_section("codex", "global")),
        "{out}"
    );
    assert!(!fx.home.join("AGENTS.md").exists(), "{out}");
    assert!(
        read(&codex_toml).contains("[mcp_servers.codegraph]"),
        "{out}"
    );
}

#[test]
fn a_link_to_a_missing_file_creates_it_and_a_link_into_a_missing_folder_is_an_error() {
    if !file_links_work(
        "a_link_to_a_missing_file_creates_it_and_a_link_into_a_missing_folder_is_an_error",
    ) {
        return;
    }
    // The file the link names is missing, its folder is there: it is created.
    let fx = Fixture::new("link-missing-file");
    let claude_md = fx.home.join(".claude").join("CLAUDE.md");
    let shared = fx.dotfile("CLAUDE.md", None);
    let text = fx.link(&claude_md, &shared);
    let out = fx.run(&["install", "--target=claude", "--global"]);
    assert_eq!(link_text(&claude_md), Some(text), "{out}");
    assert_eq!(
        read(&shared),
        format!("{}\n", fresh_section("claude", "global")),
        "{out}"
    );

    // The folder is missing too: nothing is created, and the error names the
    // link and where it leads.
    let fx = Fixture::new("link-missing-folder");
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    let missing = fx.root.join("dotfiles-not-cloned-yet").join("AGENTS.md");
    let text = fx.link(&agents_md, &missing);
    let output = fx.output(&["install", "--target=codex", "--global"]);
    let out = all_output(&output);
    assert!(!output.status.success(), "{out}");
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} is a link to ", agents_md.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(
        note.contains("dotfiles-not-cloned-yet") && note.contains("its folder does not exist"),
        "{note}"
    );
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
    assert!(!missing.parent().unwrap().exists(), "{out}");
}

#[cfg(unix)]
#[test]
fn a_link_to_a_file_in_a_read_only_folder_is_an_error_and_nothing_changes() {
    use std::os::unix::fs::PermissionsExt as _;

    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[a_link_to_a_file_in_a_read_only_folder_is_an_error_and_nothing_changes] \
             skipped: running as root, who can write into a read-only folder"
        );
        return;
    }
    let fx = Fixture::new("link-read-only");
    let shared = fx.dotfile("managed/AGENTS.md", Some("# managed by home-manager\n"));
    let folder = shared.parent().unwrap().to_path_buf();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    let text = fx.link(&agents_md, &shared);

    let output = fx.output(&["install", "--target=codex", "--global"]);
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
    let out = all_output(&output);
    assert!(!output.status.success(), "{out}");
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} is a link to ", agents_md.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(note.contains("it is read-only"), "{note}");
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
    assert_eq!(read(&shared), "# managed by home-manager\n", "{out}");
    let names: Vec<String> = fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["AGENTS.md"], "{out}");
}

#[test]
fn uninstall_empties_a_linked_file_that_held_only_codegraphs_part_instead_of_deleting_the_link() {
    if !file_links_work(
        "uninstall_empties_a_linked_file_that_held_only_codegraphs_part_instead_of_deleting_the_link",
    ) {
        return;
    }
    // The shared files hold just what an install writes.
    let fx = Fixture::new("link-uninstall-empties");
    let agents_md = fx.dotfile(
        "AGENTS.md",
        Some(&format!("{}\n", fresh_section("codex", "global"))),
    );
    let codex_toml = fx.dotfile("codex.toml", Some(&format!("{CODEX_BLOCK}\n")));
    let copilot = fx.dotfile(
        "copilot.json",
        Some("{\n  \"mcpServers\": {\n    \"codegraph\": {\n      \"command\": \"codegraph\"\n    }\n  }\n}\n"),
    );
    let links = [
        (fx.home.join(".codex").join("AGENTS.md"), &agents_md),
        (fx.home.join(".codex").join("config.toml"), &codex_toml),
        (fx.home.join(".copilot").join("mcp-config.json"), &copilot),
    ];
    let texts: Vec<PathBuf> = links
        .iter()
        .map(|(link, file)| fx.link(link, file))
        .collect();

    let out = fx.run(&["uninstall", "--target=codex,copilot-cli", "--global"]);
    for ((link, _), text) in links.iter().zip(&texts) {
        assert_eq!(link_text(link).as_ref(), Some(text), "{out}");
    }
    assert_eq!(read(&agents_md), "", "{out}");
    assert_eq!(read(&codex_toml), "", "{out}");
    assert_eq!(read_json(&copilot), serde_json::json!({}), "{out}");

    // Claude Code's project-root `.claude.json` from an older release, a
    // link to a file in the project that holds only CodeGraph's entry.
    let fx = Fixture::new("link-legacy-claude-json");
    let shared = fx.project.join("config").join("claude.json");
    fs::create_dir_all(shared.parent().unwrap()).unwrap();
    fs::write(
        &shared,
        "{\n  \"mcpServers\": {\n    \"codegraph\": {\n      \"command\": \"codegraph\"\n    }\n  }\n}\n",
    )
    .unwrap();
    let legacy = fx.project.join(".claude.json");
    let text = fx.link(&legacy, &shared);
    let out = fx.run(&["install", "--target=claude", "--local"]);
    assert_eq!(link_text(&legacy), Some(text), "{out}");
    assert_eq!(read_json(&shared), serde_json::json!({}), "{out}");
}

#[test]
fn a_project_file_that_links_out_of_the_project_is_left_alone_and_one_that_links_inside_is_written()
{
    if !file_links_work(
        "a_project_file_that_links_out_of_the_project_is_left_alone_and_one_that_links_inside_is_written",
    ) {
        return;
    }
    let fx = Fixture::new("link-local");
    let outside = fx.root.join("outside").join("notes.md");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    fs::write(&outside, "# notes outside the project\n").unwrap();
    let agents_md = fx.project.join("AGENTS.md");
    let agents_text = fx.link(&agents_md, &outside);
    // A link from the project to a file in it is written through.
    let inside = fx.project.join("config").join("codex.toml");
    fs::create_dir_all(inside.parent().unwrap()).unwrap();
    let config_toml = fx.project.join(".codex").join("config.toml");
    let config_text = fx.link(&config_toml, &inside);

    let output = fx.output(&["install", "--target=codex", "--local", "--yes"]);
    let out = all_output(&output);
    let shown = fx.cwd().join("AGENTS.md");
    assert_eq!(link_text(&agents_md), Some(agents_text.clone()), "{out}");
    assert_eq!(read(&outside), "# notes outside the project\n", "{out}");
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} leads through a link to ", shown.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(
        note.contains(&Path::new("outside").join("notes.md").display().to_string())
            && note.contains("outside the project"),
        "{note}"
    );
    assert!(
        out.contains(&format!(
            "Codex CLI: Skipped (left unchanged) {}\n",
            shown.display()
        )),
        "{out}"
    );
    assert_eq!(link_text(&config_toml), Some(config_text), "{out}");
    assert!(read(&inside).contains("[mcp_servers.codegraph]"), "{out}");

    // Uninstall leaves the link and the file it leads to alone too.
    fs::write(
        &outside,
        format!(
            "# notes outside the project\n\n{}\n",
            fresh_section("codex", "local")
        ),
    )
    .unwrap();
    let before = read(&outside);
    let out = fx.run(&["uninstall", "--target=codex", "--local"]);
    assert_eq!(link_text(&agents_md), Some(agents_text), "{out}");
    assert_eq!(read(&outside), before, "{out}");
    assert!(
        out.contains(&format!("{} leads through a link to ", shown.display())),
        "{out}"
    );
}

#[test]
fn a_project_link_to_a_file_or_folder_not_made_yet_outside_the_project_makes_nothing_there() {
    if !file_links_work(
        "a_project_link_to_a_file_or_folder_not_made_yet_outside_the_project_makes_nothing_there",
    ) {
        return;
    }
    let fx = Fixture::new("link-local-dangling");
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    // The file and the folder these links lead to are not there yet; the
    // folder that would hold them is.
    let agents_md = fx.project.join("AGENTS.md");
    let agents_text = fx.link(&agents_md, &outside.join("new.md"));
    let gemini_dir = fx.project.join(".gemini");
    make_folder_link(&outside.join("gemini"), &gemini_dir);
    let gemini_text = fs::read_link(&gemini_dir).unwrap();

    let output = fx.output(&["install", "--target=codex,gemini", "--local", "--yes"]);
    let out = all_output(&output);
    let entries: Vec<String> = fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.is_empty(), "{entries:?}: {out}");
    assert_eq!(link_text(&agents_md), Some(agents_text), "{out}");
    assert_eq!(link_text(&gemini_dir), Some(gemini_text), "{out}");
    for (file, leads_to) in [
        (fx.cwd().join("AGENTS.md"), "new.md"),
        (fx.cwd().join(".gemini").join("settings.json"), "gemini"),
    ] {
        let note = out
            .lines()
            .find(|line| line.contains(&format!("{} leads through a link to ", file.display())))
            .unwrap_or_else(|| panic!("no note for {}: {out}", file.display()));
        assert!(
            note.contains(&outside.file_name().unwrap().to_string_lossy().into_owned())
                && note.contains(leads_to),
            "{note}"
        );
    }
}

#[test]
fn a_project_legacy_file_that_links_out_of_the_project_is_left_alone_and_claude_stays_on_the_done_line()
 {
    if !file_links_work(
        "a_project_legacy_file_that_links_out_of_the_project_is_left_alone_and_claude_stays_on_the_done_line",
    ) {
        return;
    }
    // Claude Code's project-root `.claude.json` from an older release, a link
    // to a file outside the project that holds only CodeGraph's entry.
    let fx = Fixture::new("link-local-legacy");
    let outside = fx.root.join("outside").join("claude.json");
    fs::create_dir_all(outside.parent().unwrap()).unwrap();
    let legacy = "{\n  \"mcpServers\": {\n    \"codegraph\": {\n      \"command\": \"codegraph\"\n    }\n  }\n}\n";
    fs::write(&outside, legacy).unwrap();
    let link = fx.project.join(".claude.json");
    let text = fx.link(&link, &outside);

    let out = install_summary(&fx, &["install", "--target=claude", "--local", "--yes"]);
    assert_eq!(read(&outside), legacy, "{out}");
    assert_eq!(link_text(&link), Some(text), "{out}");
    assert!(
        out.contains(&format!(
            "{} leads through a link to ",
            fx.cwd().join(".claude.json").display()
        )),
        "{out}"
    );
    assert!(
        out.ends_with("\n\nDone! Restart your agent to use CodeGraph: Claude Code\n"),
        "{out}"
    );
}

#[test]
fn a_project_folder_that_links_out_of_the_project_gets_nothing_written_into_it() {
    let fx = Fixture::new("link-local-folder");
    let outside = fx.root.join("outside-gemini");
    fs::create_dir_all(&outside).unwrap();
    let gemini_dir = fx.project.join(".gemini");
    make_folder_link(&outside, &gemini_dir);

    let output = fx.output(&["install", "--target=gemini", "--local", "--yes"]);
    let out = all_output(&output);
    let entries: Vec<String> = fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.is_empty(), "{entries:?}: {out}");
    assert!(is_link(&gemini_dir), "{out}");
    let settings = fx.cwd().join(".gemini").join("settings.json");
    assert!(
        out.contains(&format!("{} leads through a link to ", settings.display())),
        "{out}"
    );
    // The project-root GEMINI.md is still written.
    assert!(
        read(&fx.project.join("GEMINI.md")).contains(SECTION_START),
        "{out}"
    );
}

#[test]
fn a_refresh_that_cannot_write_through_one_agents_link_still_refreshes_the_others() {
    if !file_links_work(
        "a_refresh_that_cannot_write_through_one_agents_link_still_refreshes_the_others",
    ) {
        return;
    }
    let fx = Fixture::new("link-refresh-failure");
    fx.run(&["install", "--target=codex,gemini", "--global"]);
    // Codex's instructions file is now a link into a folder that is gone, and
    // Gemini's section is out of date.
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    fs::remove_file(&agents_md).unwrap();
    let gone = fx.root.join("gone").join("AGENTS.md");
    let text = fx.link(&agents_md, &gone);
    let gemini_md = global_instructions(&fx, "gemini");
    fs::write(&gemini_md, format!("{LEGACY_BLOCK}\n")).unwrap();

    let output = fx.output(&["skill", "update", "--target=codex,gemini", "--global"]);
    let out = all_output(&output);
    assert!(!output.status.success(), "{out}");
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} is a link to ", agents_md.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(
        note.starts_with("Codex CLI: ") && note.contains("its folder does not exist"),
        "{note}"
    );
    assert_eq!(
        read(&gemini_md),
        format!("{}\n", fresh_section("gemini", "global")),
        "{out}"
    );
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
    assert!(!gone.parent().unwrap().exists(), "{out}");
}

#[test]
fn a_config_folder_that_is_a_link_gets_its_files_inside_the_real_folder_and_keeps_the_link() {
    let fx = Fixture::new("link-config-folder");
    let real = fx.root.join("dotfiles").join("codex");
    fs::create_dir_all(&real).unwrap();
    let codex_dir = fx.home.join(".codex");
    make_folder_link(&real, &codex_dir);

    let out = fx.run(&["install", "--target=codex", "--global"]);
    assert!(is_link(&codex_dir), "{out}");
    assert!(
        read(&real.join("config.toml")).contains("[mcp_servers.codegraph]"),
        "{out}"
    );
    assert_eq!(
        read(&real.join("AGENTS.md")),
        format!("{}\n", fresh_section("codex", "global")),
        "{out}"
    );

    let out = fx.run(&["uninstall", "--target=codex", "--global"]);
    assert!(is_link(&codex_dir), "{out}");
    assert!(!real.join("AGENTS.md").exists(), "{out}");
    assert!(!real.join("config.toml").exists(), "{out}");
}

#[test]
fn a_link_to_a_file_on_another_volume_is_written_in_that_files_folder() {
    if !file_links_work("a_link_to_a_file_on_another_volume_is_written_in_that_files_folder") {
        return;
    }
    // The fixture is under the system temporary folder; the file the link
    // leads to is under the build's target folder, on another volume where
    // they differ (on Windows CI, C: and D:). A temporary file renamed onto
    // the target must be made beside the target, not beside the link.
    let fx = Fixture::new("link-other-volume");
    let elsewhere = RemovedOnDrop(PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
        "installer-link-volume-{}-{}",
        std::process::id(),
        now_nanos()
    )));
    let elsewhere = &elsewhere.0;
    fs::create_dir_all(elsewhere).unwrap();
    let shared = elsewhere.join("AGENTS.md");
    fs::write(&shared, "# notes\n").unwrap();
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    let text = fx.link(&agents_md, &shared);

    let out = fx.run(&["install", "--target=codex", "--global"]);
    let written = read(&shared);
    let left: Vec<String> = [elsewhere, &fx.home.join(".codex")]
        .iter()
        .flat_map(|dir| fs::read_dir(dir).unwrap())
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp."))
        .collect();
    let link = link_text(&agents_md);
    assert_eq!(link, Some(text), "{out}");
    assert_eq!(
        written,
        format!("# notes\n\n{}\n", fresh_section("codex", "global")),
        "{out}"
    );
    assert!(left.is_empty(), "{left:?}: {out}");
}

// ===================== The skill's files are reported like the others ========
//
// A write to the skill's `SKILL.md` or its marker that went wrong was reported
// `Skipped` and the command still exited 0, and a local uninstall that left a
// skill file alone because it is outside the project said CodeGraph was not
// configured. They are reported like any other file now: `Failed`, which makes
// the command exit non-zero once every agent was handled, or `Skipped` with
// the note that says why.

#[test]
fn a_skill_file_that_cannot_be_written_fails_the_command_and_the_other_agents_are_refreshed() {
    if !file_links_work(
        "a_skill_file_that_cannot_be_written_fails_the_command_and_the_other_agents_are_refreshed",
    ) {
        return;
    }
    let fx = Fixture::new("skill-write-failure");
    fx.run(&["install", "--target=claude,codex", "--global", "--yes"]);
    // Claude Code's skill file is now a link into a folder that is gone, while
    // its instructions file is fine.
    // Joined part by part: the note shows the path with the platform's own
    // separators, and it is looked for as text.
    let skill = fx
        .home
        .join(".claude")
        .join("skills")
        .join("codegraph")
        .join("SKILL.md");
    fs::remove_file(&skill).unwrap();
    fs::remove_file(skill.with_file_name(".codegraph-skill.json")).unwrap();
    let gone = fx.root.join("gone").join("SKILL.md");
    let text = fx.link(&skill, &gone);
    // The note names where the link leads by its real path, which differs
    // from `gone` where the temporary folder is reached through a link.
    let leads_to = real_path_as_noted(&fx.root).join("gone").join("SKILL.md");
    // Codex CLI's skill is missing and its section is out of date.
    let codex_skill = fx
        .home
        .join(".agents")
        .join("skills")
        .join("codegraph")
        .join("SKILL.md");
    fs::remove_file(&codex_skill).unwrap();
    let codex_md = global_instructions(&fx, "codex");
    fs::write(&codex_md, format!("{LEGACY_BLOCK}\n")).unwrap();
    let failed = format!(
        "Claude Code: Failed (left unchanged) {}\n",
        fx.shown(&skill)
    );
    let names_the_link = |args: &[&str], out: &str| {
        let note = out
            .lines()
            .find(|line| line.contains(&format!("{} is a link to ", skill.display())))
            .unwrap_or_else(|| panic!("{args:?}: no note naming the link: {out}"));
        assert!(
            note.starts_with("Claude Code: ")
                && note.contains(&leads_to.display().to_string())
                && note.contains("its folder does not exist"),
            "{args:?}: {note}"
        );
    };

    let args = ["skill", "update", "--target=claude,codex", "--global"];
    let output = fx.output(&args);
    let out = all_output(&output);
    assert!(!output.status.success(), "{args:?}: {out}");
    assert!(out.contains(&failed), "{args:?}: {out}");
    names_the_link(&args, &out);
    assert!(codex_skill.is_file(), "{args:?}: {out}");
    assert_eq!(
        read(&codex_md),
        format!("{}\n", fresh_section("codex", "global")),
        "{args:?}: {out}"
    );

    for args in [
        &["install", "--target=claude", "--yes"][..],
        &["skill", "install", "--target=claude"],
    ] {
        let output = fx.output(args);
        let out = all_output(&output);
        assert!(!output.status.success(), "{args:?}: {out}");
        assert!(out.contains(&failed), "{args:?}: {out}");
        names_the_link(args, &out);
    }
    assert_eq!(link_text(&skill), Some(text));
    assert!(!gone.parent().unwrap().exists());
}

#[test]
fn a_project_skill_folder_that_links_out_of_the_project_is_named_by_uninstall_and_skill_uninstall()
{
    // The project's `.agents/skills` is a link to the folder that holds the
    // global CodeGraph skill, outside the project.
    let fx = Fixture::new("skill-folder-out");
    fx.run(&["skill", "install", "--target=codex", "--global"]);
    let outside = fx.home.join(".agents").join("skills");
    let files = [
        outside.join("codegraph").join("SKILL.md"),
        outside.join("codegraph").join(".codegraph-skill.json"),
    ];
    let before: Vec<Vec<u8>> = files.iter().map(|file| fs::read(file).unwrap()).collect();
    make_folder_link(&outside, &fx.project.join(".agents").join("skills"));
    let skill = fx
        .cwd()
        .join(".agents")
        .join("skills")
        .join("codegraph")
        .join("SKILL.md");

    for args in [
        &["uninstall", "--target=codex", "--local"][..],
        &["skill", "uninstall", "--target=codex", "--location=local"],
    ] {
        let output = fx.output(args);
        let out = all_output(&output);
        assert!(output.status.success(), "{args:?}: {out}");
        assert!(
            out.contains(&format!(
                "Codex CLI: Skipped (left unchanged) {}\n",
                skill.display()
            )),
            "{args:?}: {out}"
        );
        let note = out
            .lines()
            .find(|line| line.contains(&format!("{} leads through a link to ", skill.display())))
            .unwrap_or_else(|| panic!("{args:?}: no note naming the link: {out}"));
        assert!(
            note.starts_with("Codex CLI: ") && note.contains("outside the project"),
            "{args:?}: {note}"
        );
        assert!(!out.contains("nothing to remove"), "{args:?}: {out}");
        for (file, bytes) in files.iter().zip(&before) {
            assert_eq!(&fs::read(file).unwrap(), bytes, "{args:?}: {out}");
        }
    }
}

// ===================== A project's git metadata is never an agent file ======
//
// A clone can carry a link such as `AGENTS.md -> .git/config`: git checks the
// names of the files it checks out, not where a link leads. A local install
// took the file it leads to for one inside the project and wrote CodeGraph's
// section into the repository's own configuration, after which git refused
// to run there. Git metadata in the project is left alone like a file outside
// it: the `.git` folder, the `.git` file of a linked worktree or a submodule,
// and a nested repository's `.git`.

/// Run git with `args` in `dir`.
fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git")
}

/// `text`, written with `/`, as a path of this platform.
fn native(text: &str) -> PathBuf {
    text.split('/').filter(|part| !part.is_empty()).collect()
}

#[test]
fn a_project_link_into_git_metadata_is_left_alone_by_install_and_init() {
    if !file_links_work("a_project_link_into_git_metadata_is_left_alone_by_install_and_init") {
        return;
    }
    let mut failures = Vec::new();
    for args in [
        &["install", "--target=codex", "--local", "--yes"][..],
        &["init", "--target=codex"],
    ] {
        // How the metadata is laid out, the repository it belongs to, and the
        // file `AGENTS.md` leads to in it.
        for (layout, repository, metadata) in [
            ("a .git folder", "", ".git/config"),
            ("a .git file, as in a linked worktree", "", ".git"),
            ("a nested repository", "vendor/x", ".git/config"),
        ] {
            let context = format!("{args:?} with {layout}");
            let fx = Fixture::new("git-metadata");
            let repo = fx.project.join(native(repository));
            fs::create_dir_all(&repo).unwrap();
            let gitdir = fx.root.join("gitdir");
            let mut init = vec!["init", "-q"];
            if metadata == ".git" {
                // The `.git` file names the folder that holds the metadata.
                init.extend(["--separate-git-dir", gitdir.to_str().unwrap()]);
            }
            let made = git(&repo, &init);
            assert!(
                made.status.success(),
                "{context}: git {init:?}: {}",
                String::from_utf8_lossy(&made.stderr)
            );
            let file = repo.join(native(metadata));
            let before = fs::read(&file).unwrap();
            let agents_md = fx.project.join("AGENTS.md");
            let text = fx.link(&agents_md, &native(repository).join(native(metadata)));

            let output = fx.output(args);
            let out = all_output(&output);
            if fs::read(&file).unwrap() != before {
                failures.push(format!("{context}: {} changed: {out}", file.display()));
            }
            if link_text(&agents_md).as_ref() != Some(&text) {
                failures.push(format!("{context}: AGENTS.md is no longer the link: {out}"));
            }
            let status = git(&repo, &["status", "--porcelain"]);
            if !status.status.success() {
                failures.push(format!(
                    "{context}: git status fails: {}: {out}",
                    String::from_utf8_lossy(&status.stderr).trim()
                ));
            }
            if !output.status.success() {
                failures.push(format!("{context}: exit {:?}: {out}", output.status.code()));
            }
            let shown = fx.cwd().join("AGENTS.md");
            if !out.contains(&format!(
                "Codex CLI: Skipped (left unchanged) {}\n",
                shown.display()
            )) {
                failures.push(format!("{context}: no Skipped line for AGENTS.md: {out}"));
            }
            let note = out.lines().find(|line| {
                line.contains(&format!("{} leads through a link to ", shown.display()))
            });
            if !note.is_some_and(|note| note.contains("git metadata")) {
                failures.push(format!("{context}: note {note:?}: {out}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn a_project_link_to_a_file_not_made_yet_in_git_metadata_makes_nothing_there() {
    if !file_links_work("a_project_link_to_a_file_not_made_yet_in_git_metadata_makes_nothing_there")
    {
        return;
    }
    // `.git/info` is there after `git init`; the file the link names is not.
    let fx = Fixture::new("git-metadata-not-made-yet");
    let made = git(&fx.project, &["init", "-q"]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let info = fx.project.join(".git").join("info");
    let entries = |dir: &Path| -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = entries(&info);
    let agents_md = fx.project.join("AGENTS.md");
    let text = fx.link(&agents_md, &native(".git/info/agents.md"));

    let output = fx.output(&["install", "--target=codex", "--local", "--yes"]);
    let out = all_output(&output);
    assert!(output.status.success(), "{out}");
    assert_eq!(entries(&info), before, "{out}");
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
    let shown = fx.cwd().join("AGENTS.md");
    assert!(
        out.contains(&format!(
            "Codex CLI: Skipped (left unchanged) {}\n",
            shown.display()
        )),
        "{out}"
    );
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} leads through a link to ", shown.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(
        note.contains("agents.md") && note.contains("git metadata"),
        "{note}"
    );
}

// ===================== A project's agent file is read only if it is regular ===
//
// Before it edits a file, the installer reads it, and that read went through
// a project's links wherever they led: to a FIFO, which blocks a read until
// something writes to it, or to `/dev/zero`, which never ends and fills
// memory. A local install reads a project's agent file only where its real
// location is a regular file inside the project, outside git metadata; any
// other is left unchanged with a note. Each command here runs with a
// deadline, and on Linux with its address space capped, so a read that never
// ends fails the test instead of hanging it or exhausting the host.

/// How long one command here may run.
#[cfg(unix)]
const READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Address-space cap of a command here on Linux, where it holds.
#[cfg(target_os = "linux")]
const ADDRESS_SPACE_CAP: libc::rlim_t = 2 << 30;

#[cfg(unix)]
fn make_fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `name` is a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(
        made,
        0,
        "mkfifo {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

/// Lower `command`'s address-space soft limit to [`ADDRESS_SPACE_CAP`], with
/// glibc's allocator held to two arenas so that the cap bounds reads rather
/// than per-thread reservations.
#[cfg(target_os = "linux")]
fn cap_address_space(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    command.env("MALLOC_ARENA_MAX", "2");
    // SAFETY: the closure runs in the forked child before exec and calls only
    // getrlimit and setrlimit, which are async-signal-safe, on its own stack.
    unsafe {
        command.pre_exec(|| {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_AS, &mut limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            limit.rlim_cur = limit.rlim_max.min(ADDRESS_SPACE_CAP);
            if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(unix)]
impl Fixture {
    /// [`Fixture::output`], killed at [`READ_LIMIT`] and on Linux run with its
    /// address space capped, and whether it had to be killed. Its output goes
    /// to files, so a full pipe never stalls it.
    fn output_within(&self, args: &[&str]) -> (std::process::Output, bool) {
        let serial = now_nanos();
        let stdout = self.root.join(format!("stdout-{serial}"));
        let stderr = self.root.join(format!("stderr-{serial}"));
        let mut command = self.command(args);
        command
            .stdin(std::process::Stdio::null())
            .stdout(fs::File::create(&stdout).unwrap())
            .stderr(fs::File::create(&stderr).unwrap());
        #[cfg(target_os = "linux")]
        cap_address_space(&mut command);
        let mut child = command.spawn().expect("run codegraph");
        let deadline = std::time::Instant::now() + READ_LIMIT;
        let (status, killed) = loop {
            if let Some(status) = child.try_wait().expect("wait for codegraph") {
                break (status, false);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                break (child.wait().expect("reap codegraph"), true);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let output = std::process::Output {
            status,
            stdout: fs::read(&stdout).unwrap(),
            stderr: fs::read(&stderr).unwrap(),
        };
        (output, killed)
    }
}

/// `out` reports `file` as `Skipped (left unchanged)` by `name`, or by any
/// agent when `name` is empty, with a note that it leads through a link to
/// something that says `why`.
#[cfg(unix)]
fn left_unread(out: &str, name: &str, file: &Path, why: &str, failures: &mut Vec<String>) {
    if !out.contains(&format!(
        "{name}: Skipped (left unchanged) {}\n",
        file.display()
    )) {
        failures.push(format!("no Skipped line for {}", file.display()));
    }
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} leads through a link to ", file.display())));
    if !note.is_some_and(|note| note.contains(why)) {
        failures.push(format!("{}: note {note:?}", file.display()));
    }
}

#[cfg(unix)]
#[test]
fn a_project_file_that_leads_to_a_fifo_is_left_unread_and_unchanged() {
    use std::os::unix::fs::FileTypeExt as _;

    let fx = Fixture::new("fifo");
    let fifo = fx.project.join("pipe");
    make_fifo(&fifo);
    let agents_md = fx.project.join("AGENTS.md");
    let config_toml = fx.project.join(".codex").join("config.toml");
    let skill = fx
        .project
        .join(".agents")
        .join("skills")
        .join("codegraph")
        .join("SKILL.md");
    let agents_text = fx.link(&agents_md, Path::new("pipe"));
    let config_text = fx.link(&config_toml, &native("../pipe"));
    let skill_text = fx.link(&skill, &native("../../../pipe"));
    let cwd = fx.cwd();
    let shown = |file: &Path| cwd.join(file.strip_prefix(&fx.project).unwrap());

    for args in [
        &["install", "--target=codex", "--local", "--yes"][..],
        &["uninstall", "--target=codex", "--local"],
    ] {
        let (output, killed) = fx.output_within(args);
        let out = all_output(&output);
        assert!(
            !killed,
            "{args:?}: still running after {READ_LIMIT:?}, reading a FIFO: {out}"
        );
        assert!(output.status.success(), "{args:?}: {out}");
        let mut failures = Vec::new();
        // Uninstall leaves the skill's link too, as it would not read it.
        for file in [&agents_md, &config_toml, &skill] {
            left_unread(
                &out,
                "Codex CLI",
                &shown(file),
                "not a regular file",
                &mut failures,
            );
        }
        assert!(failures.is_empty(), "{args:?}: {failures:#?}\n{out}");
        assert_eq!(link_text(&agents_md), Some(agents_text.clone()), "{out}");
        assert_eq!(link_text(&config_toml), Some(config_text.clone()), "{out}");
        assert_eq!(link_text(&skill), Some(skill_text.clone()), "{out}");
        assert!(
            fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo(),
            "{args:?}: {out}"
        );
    }

    // A global agent file is still read through a link wherever it leads.
    let dotfile = fx.dotfile("AGENTS.md", Some("# shared rules\n"));
    let global = fx.home.join(".codex").join("AGENTS.md");
    let global_text = fx.link(&global, &dotfile);
    let (output, killed) = fx.output_within(&["install", "--target=codex", "--global"]);
    let out = all_output(&output);
    assert!(!killed && output.status.success(), "{out}");
    assert_eq!(
        read(&dotfile),
        format!("# shared rules\n\n{}\n", fresh_section("codex", "global")),
        "{out}"
    );
    assert_eq!(link_text(&global), Some(global_text), "{out}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_project_file_that_links_to_dev_zero_is_left_unread_and_unchanged() {
    let fx = Fixture::new("dev-zero");
    let agents_md = fx.project.join("AGENTS.md");
    let text = fx.link(&agents_md, Path::new("/dev/zero"));
    let shown = fx.cwd().join("AGENTS.md");

    for args in [
        &["install", "--target=codex", "--local", "--yes"][..],
        &["uninstall", "--target=codex", "--local"],
    ] {
        let (output, killed) = fx.output_within(args);
        let out = all_output(&output);
        assert!(
            !killed,
            "{args:?}: still running after {READ_LIMIT:?}, reading /dev/zero: {out}"
        );
        assert!(output.status.success(), "{args:?}: {out}");
        let mut failures = Vec::new();
        left_unread(
            &out,
            "Codex CLI",
            &shown,
            "/dev/zero, outside the project",
            &mut failures,
        );
        assert!(failures.is_empty(), "{args:?}: {failures:#?}\n{out}");
        assert!(!out.contains("can't be read"), "{args:?}: {out}");
        assert_eq!(link_text(&agents_md), Some(text.clone()), "{out}");
    }
}

#[cfg(unix)]
#[test]
fn every_local_target_leaves_each_of_its_files_that_leads_to_a_fifo_unread() {
    use std::os::unix::fs::FileTypeExt as _;

    let fx = Fixture::new("fifo-every-target");
    let fifo = fx.project.join("pipe");
    make_fifo(&fifo);
    // The files each target's local install writes, and the rules file an
    // older release gave Cursor, which install and uninstall clean up.
    let mut files = vec![
        fx.project
            .join(".cursor")
            .join("rules")
            .join("codegraph.mdc"),
    ];
    let mut ids = Vec::new();
    for &(id, locations) in LINKED_TARGETS {
        if !locations.contains(&"local") {
            continue;
        }
        ids.push(id);
        for (relative, _) in installed_files(id, "local") {
            let file = fx.root.join(relative);
            if !files.contains(&file) {
                files.push(file);
            }
        }
    }
    for file in &files {
        fx.link(file, &fifo);
    }
    let cwd = fx.cwd();
    let shown = |file: &Path| cwd.join(file.strip_prefix(&fx.project).unwrap());
    let targets = format!("--target={}", ids.join(","));

    // Detecting the agents (`skill install` and `skill update` without a
    // target) reads their files too.
    for args in [
        &["install", &targets, "--local", "--yes"][..],
        &["skill", "install", "--local"],
        &["skill", "update", "--local"],
        &["uninstall", "--local"],
    ] {
        let (output, killed) = fx.output_within(args);
        let out = all_output(&output);
        assert!(
            !killed,
            "{args:?}: still running after {READ_LIMIT:?}, reading a FIFO: {out}"
        );
        assert!(output.status.success(), "{args:?}: {out}");
        assert!(
            fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo(),
            "{args:?}: {out}"
        );
        if args[0] == "install" {
            let mut failures = Vec::new();
            for file in &files {
                left_unread(&out, "", &shown(file), "not a regular file", &mut failures);
            }
            assert!(failures.is_empty(), "{failures:#?}\n{out}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_global_file_that_leads_to_a_socket_is_still_read_as_it_was() {
    // A global location is not the project's: the file there is read wherever
    // its links lead, and a socket fails that read at once, as it always has.
    // The socket's path is kept short for the platform's limit on it.
    let fx = Fixture::new("global-socket");
    let folder = RemovedOnDrop(std::env::temp_dir().join(format!(
        "cg-s-{}-{}",
        std::process::id(),
        now_nanos()
    )));
    fs::create_dir_all(&folder.0).unwrap();
    let socket = folder.0.join("s");
    drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    let text = fx.link(&agents_md, &socket);

    let (output, killed) = fx.output_within(&["install", "--target=codex", "--global"]);
    let out = all_output(&output);
    assert!(!killed && output.status.success(), "{out}");
    assert!(
        out.contains(&format!(
            "Codex CLI: Skipped (left unchanged) {}\n",
            fx.shown(&agents_md)
        )),
        "{out}"
    );
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} can't be read (", agents_md.display())))
        .unwrap_or_else(|| panic!("no note that the file can't be read: {out}"));
    assert!(!note.contains("not a regular file"), "{note}");
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
}

// `skill status --local` read a project's skill files wherever their links
// led: it blocked on a FIFO, and it read a file outside the project and
// called it a locally modified skill. It reads them only where a local
// install would, and a skill file it leaves unread gets a line that says why,
// with install's note.

/// Whether `out` has `skill status`'s line for `name` that leaves `file`
/// unread, with a note that it leads through a link to something that says
/// `why`.
#[cfg(unix)]
fn status_left_unread(out: &str, name: &str, file: &Path, why: &str) -> bool {
    out.lines().any(|line| {
        line.starts_with(&format!(
            "{name}: left unread — {} leads through a link to ",
            file.display()
        )) && line.contains(why)
    })
}

#[cfg(unix)]
#[test]
fn skill_status_reads_a_project_skill_file_only_where_a_local_install_would() {
    use std::os::unix::fs::FileTypeExt as _;

    let skill_dir = native(".agents/skills/codegraph");
    let mut failures = Vec::new();
    // The skill's file that is a link, whether it leads to a file outside the
    // project rather than to a FIFO in it, and what its note says.
    for (file, out_of_project, why) in [
        ("SKILL.md", false, "not a regular file"),
        ("SKILL.md", true, "outside the project"),
        (".codegraph-skill.json", false, "not a regular file"),
    ] {
        let fx = Fixture::new("skill-status-left-unread");
        let fifo = fx.project.join("pipe");
        make_fifo(&fifo);
        // Detecting the agents, with no `--target`, reads opencode's config.
        let opencode_json = fx.project.join("opencode.json");
        fx.link(&opencode_json, Path::new("pipe"));
        let notes = fx.root.join("outside").join("notes.md");
        fs::create_dir_all(notes.parent().unwrap()).unwrap();
        fs::write(&notes, "# notes, not the skill\n").unwrap();
        let link = fx.project.join(&skill_dir).join(file);
        let leads_to = if out_of_project {
            notes.clone()
        } else {
            native("../../../pipe")
        };
        let text = fx.link(&link, &leads_to);
        let shown = fx.cwd().join(&skill_dir).join(file);

        for args in [
            &["skill", "status", "--target=codex", "--local"][..],
            &["skill", "status", "--local"],
        ] {
            let context = format!("{file} -> {}, {args:?}", leads_to.display());
            let (output, killed) = fx.output_within(args);
            let out = all_output(&output);
            if killed {
                failures.push(format!(
                    "{context}: still running after {READ_LIMIT:?}: {out}"
                ));
                continue;
            }
            if !output.status.success() {
                failures.push(format!("{context}: exit {:?}: {out}", output.status.code()));
            }
            if args.contains(&"--target=codex") {
                if !status_left_unread(&out, "Codex CLI", &shown, why) {
                    failures.push(format!("{context}: no line that leaves it unread: {out}"));
                }
                if out.contains("locally modified") || out.contains("not installed") {
                    failures.push(format!("{context}: a status from its content: {out}"));
                }
            }
        }
        assert_eq!(link_text(&link), Some(text), "{file}");
        assert!(
            fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo(),
            "{file}"
        );
        assert_eq!(read(&notes), "# notes, not the skill\n", "{file}");
    }

    // A global skill file is still read wherever its link leads.
    let fx = Fixture::new("skill-status-global-link");
    let notes = fx.dotfile("notes.md", Some("# notes, not the skill\n"));
    fx.link(&fx.home.join(&skill_dir).join("SKILL.md"), &notes);
    let (output, killed) = fx.output_within(&["skill", "status", "--target=codex"]);
    let out = all_output(&output);
    if killed || !output.status.success() || !out.contains("Codex CLI: locally modified (") {
        failures.push(format!(
            "global, killed {killed}, {:?}: {out}",
            output.status
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[cfg(target_os = "linux")]
#[test]
fn skill_status_leaves_a_project_skill_file_that_links_to_dev_zero_unread() {
    let fx = Fixture::new("skill-status-dev-zero");
    let skill = fx.project.join(native(".agents/skills/codegraph/SKILL.md"));
    let text = fx.link(&skill, Path::new("/dev/zero"));
    let shown = fx.cwd().join(native(".agents/skills/codegraph/SKILL.md"));

    let (output, killed) = fx.output_within(&["skill", "status", "--target=codex", "--local"]);
    let out = all_output(&output);
    assert!(
        !killed,
        "still running after {READ_LIMIT:?}, reading /dev/zero: {out}"
    );
    assert!(output.status.success(), "{out}");
    assert!(
        status_left_unread(&out, "Codex CLI", &shown, "/dev/zero, outside the project"),
        "{out}"
    );
    assert!(!out.contains("not installed"), "{out}");
    assert_eq!(link_text(&skill), Some(text), "{out}");
}

// ===================== A local deletion leaves what a local read would =======
//
// `uninstall --local` and `skill uninstall --local` deleted the skill's
// `SKILL.md` and its marker, and a local install or uninstall Kiro's old
// steering file, when the file was a link out of the project or into its git
// metadata, or a FIFO or a socket: only the folder that held a link was
// checked, and a file of another type was deleted as it was. A local command
// deletes a project's file only where it would read it; any other is left in
// place, reported `Skipped (left unchanged)` with the note a read gives for
// it, and the command exits 0. A regular file in the project is still
// deleted, and so is a link to one, itself.

/// A project's files that are CodeGraph's own, which a local command deletes
/// without reading them, the agent that reports them, and the commands that
/// delete them: the skill's two files, which uninstall and `skill uninstall`
/// delete, and Kiro's old steering file, which install and uninstall clean up.
type LocalDeletion = (
    &'static str,
    &'static [&'static str],
    &'static [&'static [&'static str]],
);

const LOCAL_DELETIONS: &[LocalDeletion] = &[
    (
        "Codex CLI",
        &[
            ".agents/skills/codegraph/SKILL.md",
            ".agents/skills/codegraph/.codegraph-skill.json",
        ],
        &[
            &["uninstall", "--target=codex", "--local"],
            &["skill", "uninstall", "--target=codex", "--local"],
        ],
    ),
    (
        "Kiro",
        &[".kiro/steering/codegraph.md"],
        &[
            &["install", "--target=kiro", "--local", "--yes"],
            &["uninstall", "--target=kiro", "--local"],
        ],
    ),
];

/// The text of a link at `file`, a path in the project written with `/`, that
/// leads to `name`, a path from the project's root folder.
fn from_project_root(file: &str, name: &str) -> PathBuf {
    let depth = file.split('/').count() - 1;
    let mut text: PathBuf = std::iter::repeat_n("..", depth).collect();
    text.push(native(name));
    text
}

/// What is wrong with how `out`, the output of a local command by `args`,
/// reports `file`, which the command left in place: `name`'s
/// `Skipped (left unchanged)` line for it and `name`'s note that names it and
/// says each of `why`; and the summary, which names the agent with the file
/// uninstall left, or keeps Kiro on install's `Done!` line.
fn left_in_place(args: &[&str], out: &str, name: &str, file: &Path, why: &[&str]) -> Vec<String> {
    let mut wrong = Vec::new();
    let shown = file.display();
    if !out.contains(&format!("{name}: Skipped (left unchanged) {shown}\n")) {
        wrong.push(format!("no Skipped line for {shown}"));
    }
    let note = out
        .lines()
        .find(|line| line.starts_with(&format!("{name}: {shown} ")));
    if !note.is_some_and(|note| why.iter().all(|part| note.contains(part))) {
        wrong.push(format!("{shown}: note {note:?}, not one with {why:?}"));
    }
    let summary = if args[0] == "install" {
        "\nDone! Restart your agent to use CodeGraph: Kiro\n"
    } else {
        " may still be in "
    };
    if !out.contains(summary) || out.contains("nothing to remove") {
        wrong.push(format!("no summary line with {summary:?}"));
    }
    wrong
}

#[test]
fn a_local_deletion_leaves_a_project_file_that_links_out_of_the_project_or_into_git_metadata() {
    if !file_links_work(
        "a_local_deletion_leaves_a_project_file_that_links_out_of_the_project_or_into_git_metadata",
    ) {
        return;
    }
    let mut failures = Vec::new();
    for &(name, files, commands) in LOCAL_DELETIONS {
        for &args in commands {
            // Each file is a link to a file outside the project, by its
            // absolute path, or to one in the project's `.git` folder, by a
            // relative one; and what the note says about it.
            for (into_git, why) in [
                (false, ", outside the project "),
                (true, ", which is git metadata in the project "),
            ] {
                let leads = if into_git { "into .git" } else { "out" };
                let context = format!("{args:?}, links {leads}");
                let fx = Fixture::new("local-delete-link");
                let mut made = Vec::new();
                for (index, file) in files.iter().enumerate() {
                    let other = format!("file-{index}");
                    let (target, text) = if into_git {
                        let text = from_project_root(file, &format!(".git/{other}"));
                        (fx.project.join(".git").join(&other), text)
                    } else {
                        let target = fx.root.join("outside").join(&other);
                        (target.clone(), target)
                    };
                    write_bytes(&target, format!("not CodeGraph's, {index}\n").as_bytes());
                    let link = fx.project.join(native(file));
                    let text = fx.link(&link, &text);
                    made.push((fx.cwd().join(native(file)), link, text, target));
                }

                let output = fx.output(args);
                let out = all_output(&output);
                if !output.status.success() {
                    failures.push(format!("{context}: exit {:?}: {out}", output.status.code()));
                }
                for (index, (shown, link, text, target)) in made.iter().enumerate() {
                    for wrong in
                        left_in_place(args, &out, name, shown, &["leads through a link to ", why])
                    {
                        failures.push(format!("{context}: {wrong}: {out}"));
                    }
                    if link_text(link).as_ref() != Some(text) {
                        failures.push(format!(
                            "{context}: {} is no longer the link: {out}",
                            link.display()
                        ));
                    }
                    if fs::read_to_string(target).ok()
                        != Some(format!("not CodeGraph's, {index}\n"))
                    {
                        failures.push(format!("{context}: {} changed: {out}", target.display()));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[cfg(unix)]
#[test]
fn a_local_deletion_leaves_a_project_file_that_is_or_leads_to_a_fifo_a_socket_or_a_device() {
    use std::os::unix::fs::FileTypeExt as _;

    /// What is at each file. A device can't be made without root, so
    /// `/dev/null`, outside the project, stands for one, through a link.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Entry {
        Fifo,
        Socket,
        LinkToFifo,
        LinkToSocket,
        LinkToDevice,
    }
    // A socket's path is limited in length, so a socket is made in a short
    // folder and then moved into place, which keeps it a socket.
    let short = RemovedOnDrop(std::env::temp_dir().join(format!(
        "cg-s-{}-{}",
        std::process::id(),
        now_nanos()
    )));
    fs::create_dir_all(&short.0).unwrap();
    let make_socket = |at: &Path| {
        let bound = short.0.join("s");
        drop(std::os::unix::net::UnixListener::bind(&bound).unwrap());
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::rename(&bound, at).unwrap();
    };
    let is_fifo =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_fifo());
    let is_socket =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket());

    let mut failures = Vec::new();
    for &(name, files, commands) in LOCAL_DELETIONS {
        for &args in commands {
            for entry in [
                Entry::Fifo,
                Entry::Socket,
                Entry::LinkToFifo,
                Entry::LinkToSocket,
                Entry::LinkToDevice,
            ] {
                let context = format!("{args:?}, {entry:?}");
                let fx = Fixture::new("local-delete-special");
                // The FIFO and the socket in the project that links lead to.
                let fifo = fx.project.join("pipe");
                make_fifo(&fifo);
                let socket = fx.project.join("sock");
                make_socket(&socket);
                let mut made = Vec::new();
                for file in files {
                    let path = fx.project.join(native(file));
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    let text = match entry {
                        Entry::Fifo => {
                            make_fifo(&path);
                            None
                        }
                        Entry::Socket => {
                            make_socket(&path);
                            None
                        }
                        Entry::LinkToFifo => Some(fx.link(&path, &from_project_root(file, "pipe"))),
                        Entry::LinkToSocket => {
                            Some(fx.link(&path, &from_project_root(file, "sock")))
                        }
                        Entry::LinkToDevice => Some(fx.link(&path, Path::new("/dev/null"))),
                    };
                    made.push((fx.cwd().join(native(file)), path, text));
                }
                let why: &[&str] = match entry {
                    Entry::Fifo | Entry::Socket => {
                        &["is not a regular file, so CodeGraph left it unchanged"]
                    }
                    Entry::LinkToFifo | Entry::LinkToSocket => {
                        &["leads through a link to ", ", which is not a regular file"]
                    }
                    Entry::LinkToDevice => {
                        &["leads through a link to /dev/null, outside the project "]
                    }
                };

                let (output, killed) = fx.output_within(args);
                let out = all_output(&output);
                if killed {
                    failures.push(format!(
                        "{context}: still running after {READ_LIMIT:?}: {out}"
                    ));
                    continue;
                }
                if !output.status.success() {
                    failures.push(format!("{context}: exit {:?}: {out}", output.status.code()));
                }
                for (shown, path, text) in &made {
                    for wrong in left_in_place(args, &out, name, shown, why) {
                        failures.push(format!("{context}: {wrong}: {out}"));
                    }
                    let kept = match entry {
                        Entry::Fifo => is_fifo(path),
                        Entry::Socket => is_socket(path),
                        _ => link_text(path).as_ref() == text.as_ref(),
                    };
                    if !kept {
                        failures.push(format!(
                            "{context}: {} is not as it was: {out}",
                            path.display()
                        ));
                    }
                }
                if !is_fifo(&fifo) || !is_socket(&socket) {
                    failures.push(format!("{context}: the FIFO or the socket changed: {out}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn a_local_deletion_still_deletes_a_project_file_and_a_link_to_a_file_in_the_project_itself() {
    let links = file_links_work(
        "a_local_deletion_still_deletes_a_project_file_and_a_link_to_a_file_in_the_project_itself",
    );
    let mut failures = Vec::new();
    for &(name, files, commands) in LOCAL_DELETIONS {
        for &args in commands {
            // Each file is a regular file, or a link to one in the project.
            for linked in [false, true] {
                if linked && !links {
                    continue;
                }
                let context = format!("{args:?}, linked {linked}");
                let fx = Fixture::new("local-delete-inside");
                let mut made = Vec::new();
                for (index, file) in files.iter().enumerate() {
                    let path = fx.project.join(native(file));
                    let content = format!("CodeGraph's, {index}\n");
                    let target = if linked {
                        let other = format!("docs/file-{index}");
                        let target = fx.project.join(native(&other));
                        write_bytes(&target, content.as_bytes());
                        fx.link(&path, &from_project_root(file, &other));
                        Some(target)
                    } else {
                        write_bytes(&path, content.as_bytes());
                        None
                    };
                    made.push((fx.cwd().join(native(file)), path, target, content));
                }

                let output = fx.output(args);
                let out = all_output(&output);
                if !output.status.success() {
                    failures.push(format!("{context}: exit {:?}: {out}", output.status.code()));
                }
                let verb = if args[0] == "install" {
                    "Removed"
                } else {
                    "removed"
                };
                for (shown, path, target, content) in &made {
                    if !out.contains(&format!("{name}: {verb} {}\n", shown.display())) {
                        failures.push(format!(
                            "{context}: no {verb:?} line for {}: {out}",
                            shown.display()
                        ));
                    }
                    if fs::symlink_metadata(path).is_ok() {
                        failures.push(format!(
                            "{context}: {} is still there: {out}",
                            path.display()
                        ));
                    }
                    if let Some(target) = target
                        && fs::read_to_string(target).ok().as_ref() != Some(content)
                    {
                        failures.push(format!("{context}: {} changed: {out}", target.display()));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ===================== A write whose file is a folder makes nothing ==========
//
// A write makes a temporary file beside the file it replaces and renames it
// onto that file. When the file a link leads to is a folder, as for a skill
// file linked to its own project, the temporary file was made beside that
// folder, outside it, before the rename failed. A write whose file is a
// folder is reported `Failed (left unchanged)` before anything is made.

/// The names in `folder`, sorted.
fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// While this lives its folder is read-only, so nothing can be made in it.
/// Dropping it, also when the test fails, makes the folder writable again so
/// that the fixture can be removed.
#[cfg(unix)]
struct ReadOnlyFolder(PathBuf);

#[cfg(unix)]
impl ReadOnlyFolder {
    fn new(folder: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
        Self(folder.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for ReadOnlyFolder {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

#[cfg(unix)]
#[test]
fn a_skill_file_that_leads_to_a_folder_fails_before_anything_is_made_beside_the_folder() {
    // SAFETY: `geteuid` takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!(
            "[a_skill_file_that_leads_to_a_folder_fails_before_anything_is_made_beside_the_folder] \
             skipped: running as root, who can write into a read-only folder"
        );
        return;
    }
    // The project's skill file is a link to the project itself, and Claude
    // Code's global one a link to the home folder. The folder that holds both
    // is read-only, so a temporary file made beside either of them fails the
    // write with a note that it is read-only.
    let fx = Fixture::new("skill-link-to-folder");
    let local = fx.project.join(native(".agents/skills/codegraph/SKILL.md"));
    let local_text = fx.link(&local, &native("../../.."));
    let global = fx.home.join(native(".claude/skills/codegraph/SKILL.md"));
    let global_text = fx.link(&global, &fx.home);
    let before = names_in(&fx.root);
    let shown_local = fx.cwd().join(native(".agents/skills/codegraph/SKILL.md"));
    let runs = [
        (
            &["skill", "install", "--target=codex", "--location=local"][..],
            "Codex CLI",
            shown_local.display().to_string(),
            shown_local.clone(),
            fx.cwd(),
        ),
        (
            &["skill", "install", "--target=claude", "--location=global"],
            "Claude Code",
            fx.shown(&global),
            global.clone(),
            fs::canonicalize(&fx.home).unwrap(),
        ),
    ];

    let read_only = ReadOnlyFolder::new(&fx.root);
    let outputs: Vec<std::process::Output> =
        runs.iter().map(|(args, ..)| fx.output(args)).collect();
    drop(read_only);
    let mut failures = Vec::new();
    for ((args, name, shown, link, leads_to), output) in runs.iter().zip(&outputs) {
        let out = all_output(output);
        if output.status.success() {
            failures.push(format!("{args:?}: exit 0: {out}"));
        }
        if !out.contains(&format!("{name}: Failed (left unchanged) {shown}\n")) {
            failures.push(format!("{args:?}: no Failed line: {out}"));
        }
        let Some(note) = out
            .lines()
            .find(|line| line.contains(&format!("{} is a link to ", link.display())))
        else {
            failures.push(format!("{args:?}: no note naming the link: {out}"));
            continue;
        };
        if note.contains("read-only") {
            failures.push(format!(
                "{args:?}: the write made a temporary file beside the folder the link leads to: {note}"
            ));
        }
        if !(note.starts_with(&format!("{name}: "))
            && note.contains(&format!(
                "{} is a link to {}, which is a folder",
                link.display(),
                leads_to.display()
            )))
        {
            failures.push(format!("{args:?}: note: {note}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    assert_eq!(names_in(&fx.root), before);
    assert_eq!(link_text(&local), Some(local_text));
    assert_eq!(link_text(&global), Some(global_text));
    for skill in [&local, &global] {
        assert!(!skill.with_file_name(".codegraph-skill.json").exists());
    }
}

// ===================== A chain of links as long as the system follows =======
//
// Linux follows 40 links when it opens a file, and CodeGraph follows a chain
// that ends at a file not made yet itself, from link to link, as far. It took
// the 40th link for one too many, so a chain of exactly 40 links, which a
// shell writes through, was refused. A longer chain, or a loop, fails the
// read before any write: the file is reported `Skipped (left unchanged)` with
// a note that it can't be read, and the command exits 0.

/// Make `first` a chain of `links` links that ends at `end`: `first` leads to
/// `<folder>/link2`, that one to `<folder>/link3`, and the last one to `end`.
/// Each link, with its text.
#[cfg(unix)]
fn link_chain(
    fx: &Fixture,
    first: &Path,
    folder: &Path,
    links: usize,
    end: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let mut made = Vec::new();
    let mut link = first.to_path_buf();
    for hop in 2..=links {
        let next = folder.join(format!("link{hop}"));
        let text = fx.link(&link, &next);
        made.push((link, text));
        link = next;
    }
    let text = fx.link(&link, end);
    made.push((link, text));
    made
}

// As many links as Linux follows when it opens a file; a system that follows
// fewer fails the read of this chain as it does the longer one below.
#[cfg(target_os = "linux")]
#[test]
fn a_chain_of_forty_links_to_a_file_not_made_yet_is_written_through() {
    // The chain, and the home folder the install is given, are named by real
    // paths: a path through a link of its own, as through a temporary folder
    // that is one, would add a link to every hop.
    let fx = Fixture::new("link-chain-40");
    let root = fs::canonicalize(&fx.root).unwrap();
    let home = root.join("home");
    let folder = root.join("chain");
    let end = folder.join("AGENTS.md");
    let links = link_chain(
        &fx,
        &home.join(".codex").join("AGENTS.md"),
        &folder,
        40,
        &end,
    );

    let output = fx
        .command(&["install", "--target=codex", "--yes"])
        .env("HOME", &home)
        .output()
        .expect("run codegraph");
    let out = all_output(&output);
    assert!(output.status.success(), "{out}");
    assert_eq!(
        read(&end),
        format!("{}\n", fresh_section("codex", "global")),
        "{out}"
    );
    for (link, text) in &links {
        assert_eq!(link_text(link).as_ref(), Some(text), "{out}");
    }
}

#[cfg(unix)]
#[test]
fn a_chain_of_more_links_than_the_system_follows_or_a_loop_is_left_unread() {
    // One link more than Linux follows, and two links that lead to each other.
    for (label, links) in [("link-chain-41", 41), ("link-loop", 2)] {
        let fx = Fixture::new(label);
        let folder = fx.root.join("chain");
        let agents_md = fx.home.join(".codex").join("AGENTS.md");
        let end = if links == 2 {
            agents_md.clone()
        } else {
            folder.join("AGENTS.md")
        };
        let made = link_chain(&fx, &agents_md, &folder, links, &end);

        let output = fx.output(&["install", "--target=codex", "--yes"]);
        let out = all_output(&output);
        assert!(output.status.success(), "{label}: {out}");
        assert!(
            out.contains(&format!(
                "Codex CLI: Skipped (left unchanged) {}\n",
                fx.shown(&agents_md)
            )),
            "{label}: {out}"
        );
        assert!(
            out.contains(&format!("{} can't be read (", agents_md.display())),
            "{label}: {out}"
        );
        assert!(!folder.join("AGENTS.md").exists(), "{label}: {out}");
        for (link, text) in &made {
            assert_eq!(link_text(link).as_ref(), Some(text), "{label}: {out}");
        }
    }
}

// Linux counts every link it follows to open a file, those in each link's own
// path too. A chain whose links all lead through a folder link was counted by
// its own links only, half as many: the skill was written to the file at the
// end of the chain, which the agent can't open through it, and in a project
// such a chain was left alone as leading out of the project, where the system
// never gets.

/// Make `first` a chain of `links` links whose every text is a path through
/// the folder link `<folder>/c`, to `<folder>/c-real`: `first` leads to
/// `c/link2`, `c-real/link2` to `c/link3`, and the last one to `end`. Opening
/// `first`, the system follows `2 × links - 1` links. Each link, `c`
/// included, with its text.
#[cfg(target_os = "linux")]
fn chain_through_a_folder_link(
    fx: &Fixture,
    first: &Path,
    folder: &Path,
    links: usize,
    end: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let real = folder.join("c-real");
    fs::create_dir_all(&real).unwrap();
    let c = folder.join("c");
    make_folder_link(&real, &c);
    let mut made = vec![(c.clone(), fs::read_link(&c).unwrap())];
    let mut link = first.to_path_buf();
    for hop in 2..=links {
        let text = fx.link(&link, &c.join(format!("link{hop}")));
        made.push((link, text));
        link = real.join(format!("link{hop}"));
    }
    let text = fx.link(&link, end);
    made.push((link, text));
    made
}

#[cfg(target_os = "linux")]
#[test]
fn a_skill_chain_through_a_folder_link_on_every_hop_counts_it_as_the_system_does() {
    let mut failures = Vec::new();
    // 41 links in all, one more than Linux follows, and then 39.
    for links in [21, 20] {
        let fx = Fixture::new(&format!("skill-chain-through-a-folder-link-{links}"));
        // Real paths, so that no link of the temporary folder adds to the count.
        let root = fs::canonicalize(&fx.root).unwrap();
        let home = root.join("home");
        let skill = home.join(native(".claude/skills/codegraph/SKILL.md"));
        let end = root.join(native("dot/files/SKILL.md"));
        fs::create_dir_all(end.parent().unwrap()).unwrap();
        let made = chain_through_a_folder_link(&fx, &skill, &root.join("dot"), links, &end);

        let output = fx
            .command(&["skill", "install", "--target=claude"])
            .env("HOME", &home)
            .output()
            .expect("run codegraph");
        let out = all_output(&output);
        let mut found = Vec::new();
        if links == 21 {
            if output.status.code() != Some(1) {
                found.push(format!("exit {:?}", output.status.code()));
            }
            if !out.contains(
                "Claude Code: Failed (left unchanged) ~/.claude/skills/codegraph/SKILL.md\n",
            ) {
                found.push("no Failed line for SKILL.md".to_string());
            }
            if !out.contains(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                skill.display()
            )) {
                found.push("no note that the link can't be followed".to_string());
            }
            if end.exists() {
                found.push(format!("{} was written", end.display()));
            }
        } else {
            if !output.status.success() {
                found.push(format!("exit {:?}", output.status.code()));
            }
            if !out.contains("Claude Code: Created ~/.claude/skills/codegraph/SKILL.md\n") {
                found.push("no Created line for SKILL.md".to_string());
            }
            // The system opens the skill through the chain.
            let written = fs::read(&end).ok();
            if written.as_ref().is_none_or(Vec::is_empty) || fs::read(&skill).ok() != written {
                found.push(format!(
                    "{} does not read as what was written",
                    skill.display()
                ));
            }
        }
        for (link, text) in &made {
            if link_text(link).as_ref() != Some(text) {
                found.push(format!("{} is no longer the link", link.display()));
            }
        }
        if !found.is_empty() {
            failures.push(format!("{links} links: {found:#?}\n{out}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[cfg(target_os = "linux")]
#[test]
fn a_project_chain_through_a_folder_link_on_every_hop_counts_it_as_the_system_does() {
    let mut failures = Vec::new();
    // The chain ends through `sub`, a folder link to a folder not made yet
    // out of the project: 42 links in all, and then exactly as many as Linux
    // follows, 40.
    for links in [21, 20] {
        let fx = Fixture::new(&format!("project-chain-through-a-folder-link-{links}"));
        // Real paths, as the project's are where the install runs.
        let root = fs::canonicalize(&fx.root).unwrap();
        let project = root.join("project");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let sub = project.join("sub");
        make_folder_link(&outside.join("not-yet"), &sub);
        let skill = project.join(native(".agents/skills/codegraph/SKILL.md"));
        let mut made = chain_through_a_folder_link(
            &fx,
            &skill,
            &project.join("chain"),
            links,
            &sub.join("SKILL.md"),
        );
        made.push((sub.clone(), fs::read_link(&sub).unwrap()));

        let output = fx.output(&["install", "--target=codex", "--local", "--yes"]);
        let out = all_output(&output);
        let mut found = Vec::new();
        let leads_out = format!("{} leads through a link to ", skill.display());
        if links == 21 {
            if output.status.code() != Some(1) {
                found.push(format!("exit {:?}", output.status.code()));
            }
            if !out.contains(&format!(
                "Codex CLI: Failed (left unchanged) {}\n",
                skill.display()
            )) {
                found.push("no Failed line for SKILL.md".to_string());
            }
            if !out.contains(&format!(
                "{} is a link that can't be followed (too many levels of links).",
                skill.display()
            )) {
                found.push("no note that the link can't be followed".to_string());
            }
            if out.contains(&leads_out) {
                found.push("a note says where the chain leads".to_string());
            }
        } else {
            if !output.status.success() {
                found.push(format!("exit {:?}", output.status.code()));
            }
            if !out.contains(&format!(
                "Codex CLI: Skipped (left unchanged) {}\n",
                skill.display()
            )) {
                found.push("no Skipped line for SKILL.md".to_string());
            }
            let note = out.lines().find(|line| line.contains(&leads_out));
            let end = outside.join(native("not-yet/SKILL.md"));
            if !note.is_some_and(|note| {
                note.contains(&end.display().to_string()) && note.contains("outside the project")
            }) {
                found.push(format!("note {note:?}"));
            }
        }
        if names_in(&outside) != Vec::<String>::new() {
            found.push(format!(
                "{} holds {:?}",
                outside.display(),
                names_in(&outside)
            ));
        }
        for (link, text) in &made {
            if link_text(link).as_ref() != Some(text) {
                found.push(format!("{} is no longer the link", link.display()));
            }
        }
        if !found.is_empty() {
            failures.push(format!("{links} links: {found:#?}\n{out}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ===================== A project link into a folder not made yet =============
//
// A link in the project to a file or folder in a folder not made yet leads
// nowhere a write can reach. It was reported `Failed (left unchanged)` with a
// note to fix the link, and the install exited 1, also when the link leads
// out of the project or into its git metadata, where a project's agent files
// are never written. Where it would lead now decides first: followed from
// link to link, with what is not there yet joined on by name, it is outside
// the project or in git metadata, so the file is left alone like any other
// there, `Skipped (left unchanged)` with a note, and the install exits 0.

#[test]
fn a_project_link_into_a_folder_not_made_yet_outside_the_project_is_left_alone() {
    if !file_links_work(
        "a_project_link_into_a_folder_not_made_yet_outside_the_project_is_left_alone",
    ) {
        return;
    }
    let fx = Fixture::new("link-local-folder-not-made-yet");
    let outside = fx.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    // Nothing is at `outside/not-yet`.
    let agents_md = fx.project.join("AGENTS.md");
    let agents_text = fx.link(&agents_md, &outside.join("not-yet").join("AGENTS.md"));
    let gemini_dir = fx.project.join(".gemini");
    make_folder_link(&outside.join("not-yet").join("gemini"), &gemini_dir);
    let gemini_text = fs::read_link(&gemini_dir).unwrap();

    let output = fx.output(&["install", "--target=codex,gemini", "--local", "--yes"]);
    let out = all_output(&output);
    let mut failures = Vec::new();
    if !output.status.success() {
        failures.push(format!("exit {:?}", output.status.code()));
    }
    if out.contains("fix the link") {
        failures.push("a note asks to fix the link".to_string());
    }
    for (name, file, leads_to) in [
        (
            "Codex CLI",
            fx.cwd().join("AGENTS.md"),
            native("outside/not-yet/AGENTS.md"),
        ),
        (
            "Gemini CLI",
            fx.cwd().join(".gemini").join("settings.json"),
            native("outside/not-yet/gemini/settings.json"),
        ),
    ] {
        if !out.contains(&format!(
            "{name}: Skipped (left unchanged) {}\n",
            file.display()
        )) {
            failures.push(format!("no Skipped line for {}", file.display()));
        }
        let note = out
            .lines()
            .find(|line| line.contains(&format!("{} leads through a link to ", file.display())));
        if !note.is_some_and(|note| {
            note.contains(&leads_to.display().to_string()) && note.contains("outside the project")
        }) {
            failures.push(format!("{}: note {note:?}", file.display()));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}\n{out}");
    assert_eq!(names_in(&outside), Vec::<String>::new(), "{out}");
    assert_eq!(link_text(&agents_md), Some(agents_text), "{out}");
    assert_eq!(link_text(&gemini_dir), Some(gemini_text), "{out}");
}

#[test]
fn a_project_link_into_a_folder_not_made_yet_in_git_metadata_is_left_alone() {
    if !file_links_work("a_project_link_into_a_folder_not_made_yet_in_git_metadata_is_left_alone") {
        return;
    }
    // `.git` is there after `git init`; nothing is at `.git/not-yet`.
    let fx = Fixture::new("git-metadata-folder-not-made-yet");
    let made = git(&fx.project, &["init", "-q"]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let git_dir = fx.project.join(".git");
    let before = names_in(&git_dir);
    let agents_md = fx.project.join("AGENTS.md");
    let text = fx.link(&agents_md, &native(".git/not-yet/AGENTS.md"));

    let output = fx.output(&["install", "--target=codex", "--local", "--yes"]);
    let out = all_output(&output);
    assert!(output.status.success(), "{out}");
    assert_eq!(names_in(&git_dir), before, "{out}");
    assert_eq!(link_text(&agents_md), Some(text), "{out}");
    let shown = fx.cwd().join("AGENTS.md");
    assert!(
        out.contains(&format!(
            "Codex CLI: Skipped (left unchanged) {}\n",
            shown.display()
        )),
        "{out}"
    );
    let note = out
        .lines()
        .find(|line| line.contains(&format!("{} leads through a link to ", shown.display())))
        .unwrap_or_else(|| panic!("no note naming the link: {out}"));
    assert!(
        note.contains(&native(".git/not-yet/AGENTS.md").display().to_string())
            && note.contains("git metadata"),
        "{note}"
    );
}

#[test]
fn a_folder_link_on_the_way_into_a_folder_not_made_yet_is_followed_to_where_it_leads() {
    if !file_links_work(
        "a_folder_link_on_the_way_into_a_folder_not_made_yet_is_followed_to_where_it_leads",
    ) {
        return;
    }
    // `sub` is a folder link to a folder not made yet, out of the project or
    // into its git metadata, and `AGENTS.md` and `.gemini` lead through it.
    // Taken by its name, `sub` looked like a folder of the project, so the
    // install tried to write there and failed.
    let mut failures = Vec::new();
    for (layout, why) in [("outside", "outside the project"), ("git", "git metadata")] {
        let fx = Fixture::new(&format!("link-on-the-way-{layout}"));
        // The folder `sub` leads into, which holds nothing named `not-yet`,
        // and that folder by the end of its path.
        let (holder, leads_to) = if layout == "git" {
            let made = git(&fx.project, &["init", "-q"]);
            assert!(
                made.status.success(),
                "{}",
                String::from_utf8_lossy(&made.stderr)
            );
            (fx.project.join(".git"), native(".git/not-yet"))
        } else {
            (fx.root.join("outside"), native("outside/not-yet"))
        };
        fs::create_dir_all(&holder).unwrap();
        let before = names_in(&holder);
        let sub = fx.project.join("sub");
        make_folder_link(&holder.join("not-yet"), &sub);
        let sub_text = fs::read_link(&sub).unwrap();
        let agents_md = fx.project.join("AGENTS.md");
        let agents_text = fx.link(&agents_md, &native("sub/AGENTS.md"));
        let gemini_dir = fx.project.join(".gemini");
        make_folder_link(&sub.join("gemini"), &gemini_dir);
        let gemini_text = fs::read_link(&gemini_dir).unwrap();

        let output = fx.output(&["install", "--target=codex,gemini", "--local", "--yes"]);
        let out = all_output(&output);
        let mut found = Vec::new();
        if !output.status.success() {
            found.push(format!("exit {:?}", output.status.code()));
        }
        if out.contains("fix the link") {
            found.push("a note asks to fix the link".to_string());
        }
        let cwd = fx.cwd();
        for (name, file, end) in [
            (
                "Codex CLI",
                cwd.join("AGENTS.md"),
                leads_to.join("AGENTS.md"),
            ),
            (
                "Gemini CLI",
                cwd.join(".gemini").join("settings.json"),
                leads_to.join("gemini").join("settings.json"),
            ),
            (
                "Gemini CLI",
                cwd.join(native(".gemini/skills/codegraph/SKILL.md")),
                leads_to.join(native("gemini/skills/codegraph/SKILL.md")),
            ),
        ] {
            if !out.contains(&format!(
                "{name}: Skipped (left unchanged) {}\n",
                file.display()
            )) {
                found.push(format!("no Skipped line for {}", file.display()));
            }
            let note = out.lines().find(|line| {
                line.contains(&format!("{} leads through a link to ", file.display()))
            });
            if !note
                .is_some_and(|note| note.contains(&end.display().to_string()) && note.contains(why))
            {
                found.push(format!("{}: note {note:?}", file.display()));
            }
        }
        if names_in(&holder) != before {
            found.push(format!(
                "{} holds {:?}, not {before:?}",
                holder.display(),
                names_in(&holder)
            ));
        }
        for (link, text) in [
            (&sub, sub_text),
            (&agents_md, agents_text),
            (&gemini_dir, gemini_text),
        ] {
            if link_text(link).as_ref() != Some(&text) {
                found.push(format!("{} is no longer the link", link.display()));
            }
        }
        if !found.is_empty() {
            failures.push(format!("{layout}: {found:#?}\n{out}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ===================== A config folder that links into a folder not made yet
//
// A file in a folder that is a link into a folder not made yet, as `~/.gemini`
// is when it links into a dotfiles repository not cloned yet, can't be
// written: no folder is made where a link points. The write still tried to
// make the folder, which failed with the system's "File exists", a note that
// named neither the link nor where it leads. It fails before anything is made
// now, with the note of a link into a folder that does not exist: it names the
// link and where the file would be.

#[test]
fn a_config_folder_that_links_into_a_folder_not_made_yet_fails_with_a_note_naming_the_link() {
    let mut failures = Vec::new();
    for location in ["global", "local"] {
        let fx = Fixture::new(&format!("config-folder-link-not-made-yet-{location}"));
        // The folder that holds the link as the install names it, and the
        // folder the link leads into, which holds nothing named `not-yet`.
        let (at, holder) = if location == "global" {
            (fx.home.clone(), fx.home.join("dot"))
        } else {
            (fx.cwd(), fx.cwd())
        };
        fs::create_dir_all(&holder).unwrap();
        let gemini_dir = at.join(".gemini");
        make_folder_link(&holder.join("not-yet"), &gemini_dir);
        let text = fs::read_link(&gemini_dir).unwrap();
        let leads_to = real_path_as_noted(&holder).join("not-yet");
        let mut files = vec![native("settings.json"), native("skills/codegraph/SKILL.md")];
        // In a project, GEMINI.md is beside the folder, not in it.
        if location == "global" {
            files.push(native("GEMINI.md"));
        }

        let output = fx.output(&[
            "install",
            "--target=gemini",
            &format!("--{location}"),
            "--yes",
        ]);
        let out = all_output(&output);
        let mut found = Vec::new();
        if output.status.code() != Some(1) {
            found.push(format!("exit {:?}", output.status.code()));
        }
        for file in &files {
            let path = gemini_dir.join(file);
            let shown = if location == "global" {
                fx.shown(&path)
            } else {
                path.display().to_string()
            };
            if !out.contains(&format!("Gemini CLI: Failed (left unchanged) {shown}\n")) {
                found.push(format!("no Failed line for {shown}"));
            }
            let note = format!(
                "Gemini CLI: {} is a link to {}, which can't be written (its folder does not exist). CodeGraph writes through a link and never replaces it with a copy: fix the link or make its file writable, then run this again.",
                gemini_dir.display(),
                leads_to.join(file).display()
            );
            if !out.lines().any(|line| line == note) {
                found.push(format!("no line {note:?}"));
            }
        }
        let mut made = vec![".gemini".to_string(), "dot".to_string()];
        if location == "local" {
            let gemini_md = at.join("GEMINI.md");
            if !out.contains(&format!("Gemini CLI: Created {}\n", gemini_md.display())) {
                found.push(format!("no Created line for {}", gemini_md.display()));
            }
            made = vec![".gemini".to_string(), "GEMINI.md".to_string()];
        } else if names_in(&holder) != Vec::<String>::new() {
            found.push(format!(
                "{} holds {:?}",
                holder.display(),
                names_in(&holder)
            ));
        }
        if names_in(&at) != made {
            found.push(format!("{} holds {:?}", at.display(), names_in(&at)));
        }
        if link_text(&gemini_dir) != Some(text) {
            found.push(format!("{} is no longer the link", gemini_dir.display()));
        }
        if !found.is_empty() {
            failures.push(format!("{location}: {found:#?}\n{out}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// With no link on the way that leads nowhere, a config folder that is a file,
// or a link to one, gets the notes it had: its config and instructions files
// can't be read, and the skill file can't be written.
#[cfg(unix)]
#[test]
fn a_config_folder_that_is_a_file_or_a_link_to_one_keeps_the_notes_it_had() {
    let mut failures = Vec::new();
    for location in ["global", "local"] {
        for shape in ["file", "link to a file"] {
            let fx = Fixture::new(&format!(
                "config-folder-not-a-folder-{location}-{}",
                shape.replace(' ', "-")
            ));
            let at = if location == "global" {
                fx.home.clone()
            } else {
                fx.cwd()
            };
            let gemini_dir = at.join(".gemini");
            if shape == "file" {
                fs::write(&gemini_dir, "not a folder\n").unwrap();
            } else {
                let file = at.join("a-file");
                fs::write(&file, "not a folder\n").unwrap();
                fx.link(&gemini_dir, &file);
            }
            let mut made = names_in(&at);

            let output = fx.output(&[
                "install",
                "--target=gemini",
                &format!("--{location}"),
                "--yes",
            ]);
            let out = all_output(&output);
            let mut found = Vec::new();
            if output.status.code() != Some(1) {
                found.push(format!("exit {:?}", output.status.code()));
            }
            let unread = |file: &str| {
                let path = gemini_dir.join(file);
                format!(
                    "Gemini CLI: {} can't be read ({}), so CodeGraph left it unchanged. Fix that, then run this again.",
                    path.display(),
                    fs::read(&path).unwrap_err()
                )
            };
            let skill_dir = gemini_dir.join(native("skills/codegraph"));
            let mut notes = vec![
                unread("settings.json"),
                format!(
                    "Gemini CLI: {} can't be written ({}), so CodeGraph left it unchanged. Fix that, then run this again.",
                    skill_dir.join("SKILL.md").display(),
                    fs::create_dir_all(&skill_dir).unwrap_err()
                ),
            ];
            if location == "global" {
                notes.push(unread("GEMINI.md"));
            } else {
                made.push("GEMINI.md".to_string());
                made.sort();
            }
            for note in &notes {
                if !out.lines().any(|line| line == note) {
                    found.push(format!("no line {note:?}"));
                }
            }
            if names_in(&at) != made {
                found.push(format!("{} holds {:?}", at.display(), names_in(&at)));
            }
            if !found.is_empty() {
                failures.push(format!("{location}, {shape}: {found:#?}\n{out}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

// ===================== A rewritten file keeps its permissions ================
//
// A write renames a new temporary file onto the file it replaces, and a new
// file gets the default permissions, so a `0600` config, or the `0600` file a
// link leads to, was left readable by others (`0644` under a `022` umask).
// On Unix the file keeps the permission bits it had; a file not made yet
// still gets the default ones.

/// `path`'s permission bits.
#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
impl Fixture {
    /// [`Fixture::output`] with the umask `022`.
    fn output_with_umask_022(&self, args: &[&str]) -> std::process::Output {
        use std::os::unix::process::CommandExt as _;
        let mut command = self.command(args);
        // SAFETY: the closure runs in the forked child before exec and calls
        // only umask, which is async-signal-safe and cannot fail.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0o022);
                Ok(())
            });
        }
        command.output().expect("run codegraph")
    }
}

#[cfg(unix)]
#[test]
fn a_file_install_and_uninstall_rewrite_keeps_its_permissions_and_a_new_one_gets_the_defaults() {
    use std::os::unix::fs::PermissionsExt as _;

    let fx = Fixture::new("permissions");
    fx.write_codex_config("model = \"o3\"\n");
    let config_toml = fx.codex_config();
    fs::set_permissions(&config_toml, fs::Permissions::from_mode(0o600)).unwrap();
    // `~/.codex/AGENTS.md` is a link to a `0600` file in a dotfiles folder.
    let shared = fx.dotfile("AGENTS.md", Some("# shared rules\n"));
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o600)).unwrap();
    let agents_md = fx.home.join(".codex").join("AGENTS.md");
    let text = fx.link(&agents_md, &shared);

    for (args, codegraph_in_them) in [
        (&["install", "--target=codex", "--global"][..], true),
        (&["uninstall", "--target=codex", "--global"], false),
    ] {
        let output = fx.output_with_umask_022(args);
        let out = all_output(&output);
        assert!(output.status.success(), "{args:?}: {out}");
        assert_eq!(
            read(&config_toml).contains("[mcp_servers.codegraph]"),
            codegraph_in_them,
            "{args:?}: {out}"
        );
        assert_eq!(
            read(&shared).contains(SECTION_START),
            codegraph_in_them,
            "{args:?}: {out}"
        );
        assert_eq!(
            (mode(&config_toml), mode(&shared)),
            (0o600, 0o600),
            "{args:?}: {out}"
        );
        assert_eq!(
            link_text(&agents_md).as_ref(),
            Some(&text),
            "{args:?}: {out}"
        );
    }

    // The files a first install makes get the default permissions.
    let fx = Fixture::new("permissions-new");
    let output = fx.output_with_umask_022(&["install", "--target=codex", "--global"]);
    let out = all_output(&output);
    assert!(output.status.success(), "{out}");
    assert_eq!(
        (
            mode(&fx.codex_config()),
            mode(&fx.home.join(".codex").join("AGENTS.md"))
        ),
        (0o644, 0o644),
        "{out}"
    );
}
