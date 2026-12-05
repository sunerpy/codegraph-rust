//! Our tool names the way OpenCode lists them.
//!
//! OpenCode registers a direct MCP tool as `<server key>_<tool name>`. With the
//! server under the key `codegraph`, which is what `codegraph install` writes,
//! its model sees `codegraph_explore` as `codegraph_codegraph_explore`, and text
//! that names `codegraph_explore` sends it after a tool that does not exist
//! there. The tools keep their names, which every other agent uses; text meant
//! for an OpenCode agent names them OpenCode's way instead.
//!
//! Pure functions with no server state, so the installer can build OpenCode's
//! instructions block without starting an MCP server. Ports
//! `src/mcp/opencode-tool-names.ts` (upstream #3403).

use crate::schemas::TOOL_NAMES;

/// The key `codegraph install` registers the server under in OpenCode's config.
const OPENCODE_SERVER_KEY: &str = "codegraph";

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
