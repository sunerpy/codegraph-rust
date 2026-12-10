//! Our tool names the way OpenCode lists them.
//!
//! OpenCode registers a direct MCP tool as `<server key>_<tool name>`. With the
//! server under the key `codegraph`, which is what `codegraph install` writes,
//! its model sees `codegraph_explore` as `codegraph_codegraph_explore`, and text
//! that names `codegraph_explore` sends it after a tool that does not exist
//! there. The tools keep their names, which every other agent uses; text meant
//! for an OpenCode agent names them OpenCode's way instead.
//!
//! The server answers a client whose `clientInfo.name` is OpenCode's
//! ([`is_opencode_client`]) with these texts: the `initialize` instructions
//! ([`opencode_instructions`], chosen by
//! [`crate::instructions::instructions_for_client`]) and the `tools/list`
//! descriptions ([`tools_for_client`]).
//!
//! Pure functions with no server state, so the installer can build OpenCode's
//! instructions block without starting an MCP server. Ports
//! `src/mcp/opencode-tool-names.ts` and OpenCode's half of
//! `src/mcp/server-instructions.ts` and `src/mcp/session.ts` (upstream #3403).

use serde_json::Value;

use crate::schemas::TOOL_NAMES;

/// The key `codegraph install` registers the server under in OpenCode's config.
const OPENCODE_SERVER_KEY: &str = "codegraph";

/// The sentence an OpenCode client reads under the instructions' title: why
/// every tool name starts with the server's key, and what changes when the
/// server is registered under a key other than the one `codegraph install`
/// writes. Upstream's `OPENCODE_SERVER_KEY_NOTE`.
pub const OPENCODE_SERVER_KEY_NOTE: &str = "In OpenCode each tool's name starts with this server's key, so the tool names below begin with `codegraph_codegraph_`; if the server is registered under another key, that key replaces the first `codegraph_`.";

/// Whether an `initialize` request's `clientInfo.name` (or a 2026-07-28
/// request's) is OpenCode's. OpenCode identifies itself as `opencode`; the
/// match ignores case and the white space around the name.
pub fn is_opencode_client(name: Option<&str>) -> bool {
    name.is_some_and(|name| name.trim().eq_ignore_ascii_case("opencode"))
}

/// A tool's name as OpenCode lists it: `codegraph_explore` becomes
/// `codegraph_codegraph_explore`.
pub fn opencode_tool_name(tool: &str) -> String {
    format!("{OPENCODE_SERVER_KEY}_{tool}")
}

/// `text` with each of our tool names ([`TOOL_NAMES`]) written as OpenCode
/// lists it. Only a whole name is rewritten, never one inside a longer
/// identifier: a name rewritten already stays as it is, and `CODEGRAPH_*`
/// variables and the `codegraph explore` command never match. Longer names
/// are tried first. Upstream matches with a lookbehind regex, which the
/// `regex` crate does not support, so the boundaries are checked by hand.
pub fn with_opencode_tool_names(text: &str) -> String {
    let mut names = TOOL_NAMES;
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        let starts_name = at == 0 || !is_name_byte(bytes[at - 1]);
        let found = names.iter().find(|name| {
            starts_name
                && bytes[at..].starts_with(name.as_bytes())
                && bytes
                    .get(at + name.len())
                    .is_none_or(|next| !is_name_byte(*next))
        });
        match found {
            Some(name) => {
                out.push_str(&text[copied..at]);
                out.push_str(&opencode_tool_name(name));
                at += name.len();
                copied = at;
            }
            None => at += 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// A byte that can continue an identifier: `[A-Za-z0-9_]`.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The instructions `base` as an OpenCode client gets them: each tool named
/// the way OpenCode lists it ([`with_opencode_tool_names`]) and
/// [`OPENCODE_SERVER_KEY_NOTE`] in a paragraph of its own under the title
/// line. Nothing else changes, so the `codegraph` CLI commands and the
/// `CODEGRAPH_*` variables read as they do for every other client.
pub fn opencode_instructions(base: &str) -> String {
    let renamed = with_opencode_tool_names(base);
    match renamed.split_once('\n') {
        Some((title, rest)) => format!("{title}\n\n{OPENCODE_SERVER_KEY_NOTE}\n{rest}"),
        None => format!("{renamed}\n\n{OPENCODE_SERVER_KEY_NOTE}"),
    }
}

/// The `tools/list` tools `defs` for a client named `client`: as they are,
/// except that an OpenCode client gets every tool's `description` and every
/// parameter's `description` naming our tools the way OpenCode lists them.
/// Each tool keeps its `name`, since OpenCode adds the prefix itself. `defs`
/// is the caller's own copy (each call of [`crate::schemas`] parses the
/// embedded definitions afresh), so no other client's answer can change.
pub fn tools_for_client(mut defs: Value, client: Option<&str>) -> Value {
    if !is_opencode_client(client) {
        return defs;
    }
    let rename = |text: &mut Value| {
        if let Some(renamed) = text.as_str().map(with_opencode_tool_names) {
            *text = Value::String(renamed);
        }
    };
    for tool in defs.as_array_mut().into_iter().flatten() {
        if let Some(description) = tool.get_mut("description") {
            rename(description);
        }
        let properties = tool
            .get_mut("inputSchema")
            .and_then(|schema| schema.get_mut("properties"))
            .and_then(Value::as_object_mut);
        for property in properties.into_iter().flat_map(|map| map.values_mut()) {
            if let Some(description) = property.get_mut("description") {
                rename(description);
            }
        }
    }
    defs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_name_gets_the_server_key_in_front() {
        assert_eq!(
            opencode_tool_name("codegraph_explore"),
            "codegraph_codegraph_explore"
        );
    }

    #[test]
    fn the_rewrite_touches_whole_tool_names_only_and_is_stable() {
        let text = [
            "call `codegraph_explore`, then codegraph_node.",
            "my_codegraph_explore codegraph_explorer CODEGRAPH_EXPLORE_DEDUP=1 CODEGRAPH_MCP_TOOLS",
            "run `codegraph explore \"x\"` or codegraph init",
        ]
        .join("\n");
        let once = with_opencode_tool_names(&text);
        assert_eq!(
            once,
            [
                "call `codegraph_codegraph_explore`, then codegraph_codegraph_node.",
                "my_codegraph_explore codegraph_explorer CODEGRAPH_EXPLORE_DEDUP=1 CODEGRAPH_MCP_TOOLS",
                "run `codegraph explore \"x\"` or codegraph init",
            ]
            .join("\n")
        );
        assert_eq!(
            with_opencode_tool_names(&once),
            once,
            "a rewritten name stays"
        );
    }

    #[test]
    fn every_tool_name_is_rewritten() {
        for name in TOOL_NAMES {
            assert_eq!(
                with_opencode_tool_names(&format!("({name}),{name}")),
                format!(
                    "({}),{}",
                    opencode_tool_name(name),
                    opencode_tool_name(name)
                )
            );
        }
    }

    #[test]
    fn opencode_is_recognised_in_any_case_with_spaces_around_it_only() {
        for name in [
            "opencode",
            "OpenCode",
            "OPENCODE",
            " opencode ",
            "\topencode\n",
        ] {
            assert!(is_opencode_client(Some(name)), "{name:?}");
        }
        for name in [
            "",
            "open code",
            "opencodex",
            "opencode-cli",
            "my opencode",
            "claude-code",
        ] {
            assert!(!is_opencode_client(Some(name)), "{name:?}");
        }
        assert!(!is_opencode_client(None));
    }

    #[test]
    fn opencode_instructions_put_the_key_note_under_the_title() {
        assert_eq!(
            opencode_instructions("# Title\n\nCall codegraph_explore.\n"),
            format!("# Title\n\n{OPENCODE_SERVER_KEY_NOTE}\n\nCall codegraph_codegraph_explore.\n")
        );
        assert_eq!(
            opencode_instructions("codegraph_node only"),
            format!("codegraph_codegraph_node only\n\n{OPENCODE_SERVER_KEY_NOTE}")
        );
    }

    #[test]
    fn tools_for_an_opencode_client_rename_descriptions_and_keep_names() {
        let defs = serde_json::json!([
            {
                "name": "codegraph_search",
                "description": "Use codegraph_explore instead.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "See codegraph_node." },
                        "limit": { "type": "number" }
                    }
                },
                "annotations": { "title": "codegraph_search" }
            },
            { "name": "codegraph_status" }
        ]);
        let renamed = tools_for_client(defs.clone(), Some("OpenCode"));
        assert_eq!(
            renamed,
            serde_json::json!([
                {
                    "name": "codegraph_search",
                    "description": "Use codegraph_codegraph_explore instead.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "query": {
                                "type": "string",
                                "description": "See codegraph_codegraph_node."
                            },
                            "limit": { "type": "number" }
                        }
                    },
                    "annotations": { "title": "codegraph_search" }
                },
                { "name": "codegraph_status" }
            ])
        );
        for client in [None, Some("claude-code"), Some("opencodex")] {
            assert_eq!(tools_for_client(defs.clone(), client), defs, "{client:?}");
        }
    }

    #[test]
    fn text_around_non_ascii_characters_is_kept() {
        assert_eq!(
            with_opencode_tool_names("é codegraph_search — ü"),
            "é codegraph_codegraph_search — ü"
        );
        assert_eq!(
            with_opencode_tool_names("codegraph_status"),
            "codegraph_codegraph_status"
        );
        assert_eq!(with_opencode_tool_names(""), "");
    }
}
