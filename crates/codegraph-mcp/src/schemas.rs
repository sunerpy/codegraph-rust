//! The MCP tool definitions (`tools/list` payload).
//!
//! The first 8 entries are embedded VERBATIM from the upstream live `tools/list`
//! response (`upstream mcp/tools.ts:378-568`), captured into
//! `tools_list.json`, so their names + input schemas are byte-identical to
//! the upstream (`codegraph_trace`/`codegraph_context` do NOT exist in the pinned
//! snapshot). `codegraph_check` is an ADDITIVE, non-upstream analysis tool (cycle
//! detection) that runs ahead of the v1.0.1 pin; it is NOT part of the default
//! surface, so the golden default `tools/list` stays byte-equal.

use serde_json::Value;

/// The raw tool-definition array (8 verbatim upstream tools + additive
/// `codegraph_check`).
const TOOLS_JSON: &str = include_str!("tools_list.json");

/// Every known tool name, in definition order. The first 8 are the upstream's
/// (`tools.ts:378-568`); `codegraph_explore` is the PRIMARY tool.
/// `codegraph_check` (cycle detection) and `codegraph_export` (full node-link
/// graph dump) are additive, non-upstream analysis tools.
pub const TOOL_NAMES: [&str; 10] = [
    "codegraph_search",
    "codegraph_callers",
    "codegraph_callees",
    "codegraph_impact",
    "codegraph_node",
    "codegraph_explore",
    "codegraph_status",
    "codegraph_files",
    "codegraph_check",
    "codegraph_export",
];

/// Returns the `tools/list` array exactly as the upstream serves it.
///
/// Mirrors `ToolHandler.getTools()` → the static `tools` array
/// (`tools.ts:378`, dispatched by the session at `session.ts:197-202`).
pub fn tool_definitions() -> Value {
    serde_json::from_str(TOOLS_JSON).expect("embedded tools_list.json is valid JSON")
}

/// Short names of the tools served by DEFAULT (`DEFAULT_MCP_TOOLS`,
/// `tools.ts:740`). The other tools stay fully functional and callable; they
/// are just not LISTED unless re-enabled via `CODEGRAPH_MCP_TOOLS`.
const DEFAULT_MCP_TOOLS: [&str; 4] = ["explore", "node", "search", "callers"];

fn short_name(name: &str) -> &str {
    name.strip_prefix("codegraph_").unwrap_or(name)
}

/// Optional allowlist parsed from `CODEGRAPH_MCP_TOOLS` (comma-separated short
/// names). `None` when unset/empty. Ports `toolAllowlist` (`tools.ts:711`).
fn tool_allowlist() -> Option<std::collections::HashSet<String>> {
    let raw = std::env::var("CODEGRAPH_MCP_TOOLS").ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    let set: std::collections::HashSet<String> = raw
        .split(',')
        .map(|s| short_name(s.trim()).to_string())
        .filter(|s| !s.is_empty())
        .collect();
    (!set.is_empty()).then_some(set)
}

/// The `tools/list` surface: the default 4-tool set, or — when
/// `CODEGRAPH_MCP_TOOLS` is set — exactly that allowlist (any known tool).
/// Ports `ToolHandler.getTools()` allowlist branch (`tools.ts:733-740`).
pub fn visible_tool_definitions() -> Value {
    let all = tool_definitions();
    let arr = match all.as_array() {
        Some(a) => a,
        None => return all,
    };
    let allow = tool_allowlist();
    let visible: Vec<Value> = arr
        .iter()
        .filter(|tool| {
            let name = tool
                .get("name")
                .and_then(Value::as_str)
                .map(short_name)
                .unwrap_or("");
            match &allow {
                Some(set) => set.contains(name),
                None => DEFAULT_MCP_TOOLS.contains(&name),
            }
        })
        .cloned()
        .collect();
    Value::Array(visible)
}

/// True if `name` is one of the 8 known tools. Used to reject unknown tool
/// names with a JSON-RPC `-32602` error (`session.ts:217-225`).
pub fn is_known_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// Clone `tools` and ensure every tool's `inputSchema.required` array contains
/// `"projectPath"`. Used when no default project is resolved so a roots-less
/// client's agent is nudged to supply the path per call. Ports colby
/// `withRequiredProjectPath` (`tools.ts:736-746`, #993 / PR#1007). Pure +
/// idempotent: applying twice equals applying once (never duplicates
/// `"projectPath"`). Does NOT mutate the embedded `tools_list.json` or the
/// caller's value — operates on a clone.
fn with_required_project_path(tools: Value) -> Value {
    let Value::Array(arr) = tools else {
        return tools;
    };
    let mapped: Vec<Value> = arr
        .into_iter()
        .map(|mut tool| {
            if let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut) {
                match schema.get_mut("required").and_then(Value::as_array_mut) {
                    Some(required) => {
                        if !required.iter().any(|v| v == "projectPath") {
                            required.push(Value::String("projectPath".to_string()));
                        }
                    }
                    None => {
                        schema.insert(
                            "required".to_string(),
                            Value::Array(vec![Value::String("projectPath".to_string())]),
                        );
                    }
                }
            }
            tool
        })
        .collect();
    Value::Array(mapped)
}

/// The visible tool surface with `projectPath` marked required in every tool's
/// `inputSchema.required` — served when no default project is resolved (#94 /
/// colby #964 always-expose + #993 required-projectPath).
pub fn visible_tool_definitions_requiring_project_path() -> Value {
    with_required_project_path(visible_tool_definitions())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that read or mutate the process-global
    /// `CODEGRAPH_MCP_TOOLS`, so an env value one test sets never bleeds into a
    /// reader running in parallel under nextest's in-process threads.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn tools_list_has_upstream_eight_plus_additive_check() {
        let tools = tool_definitions();
        let arr = tools.as_array().expect("tools is an array");
        assert_eq!(
            arr.len(),
            10,
            "8 verbatim upstream tools + additive codegraph_check + codegraph_export"
        );
        let names: Vec<&str> = arr
            .iter()
            .map(|t| t["name"].as_str().expect("each tool has a name"))
            .collect();
        assert_eq!(names, TOOL_NAMES);
        assert_eq!(
            &names[..8],
            &TOOL_NAMES[..8],
            "first 8 stay byte-identical to the golden pinned tools/list"
        );
        assert!(
            !DEFAULT_MCP_TOOLS.contains(&"check"),
            "codegraph_check is additive, not part of the default surface"
        );
        let node = arr
            .iter()
            .find(|tool| tool["name"] == "codegraph_node")
            .expect("node tool exists");
        assert!(
            node["inputSchema"]["properties"]["symbol"]["description"]
                .as_str()
                .expect("node symbol description")
                .contains("exact node ID"),
            "the public schema must advertise exact-ID lookup"
        );
    }

    /// `codegraph_explore` picks its default `maxFiles` by project size, so the
    /// schema has no `default` (a client that fills defaults in would send it
    /// over the size-based one), and the description's file counts, tier
    /// bounds and character caps are the budget's own.
    #[test]
    fn explore_max_files_states_the_size_based_default() {
        use crate::explore_budget::get_explore_output_budget;
        let tools = tool_definitions();
        let max_files = &tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "codegraph_explore")
            .expect("explore tool exists")["inputSchema"]["properties"]["maxFiles"];
        assert!(
            max_files.get("default").is_none(),
            "no schema default: {max_files}"
        );
        let description = max_files["description"].as_str().expect("description");

        let files = |count: i64| get_explore_output_budget(count).default_max_files;
        assert_eq!(files(0), files(149), "one tier below 150 files");
        assert_eq!(files(150), files(499), "one tier from 150 to 499 files");
        assert_eq!(files(500), files(i64::MAX), "one default from 500 files");
        assert_ne!(files(149), files(150));
        assert_ne!(files(499), files(500));
        let sizes = [0, 149, 150, 499, 500, 4999, 5000, 14_999, 15_000, i64::MAX];
        let chars: Vec<usize> = sizes
            .iter()
            .map(|count| get_explore_output_budget(*count).max_output_chars)
            .collect();
        let (least, most) = (chars.iter().min().unwrap(), chars.iter().max().unwrap());
        for stated in [
            "1–20".to_string(),
            format!("{} files below 150 indexed files", files(149)),
            format!("{} below 500", files(499)),
            format!("{} otherwise", files(500)),
            format!("about {}K–{}K by project size", least / 1000, most / 1000),
        ] {
            assert!(
                description.contains(&stated),
                "the maxFiles description must state {stated:?}: {description}"
            );
        }
    }

    /// `codegraph_files` offers the by-package listing (upstream #3090).
    #[test]
    fn files_format_offers_package() {
        let tools = tool_definitions();
        let format = &tools
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "codegraph_files")
            .expect("files tool exists")["inputSchema"]["properties"]["format"];
        assert_eq!(
            format["enum"],
            serde_json::json!(["tree", "flat", "grouped", "package"]),
            "{format}"
        );
        assert!(
            format["description"]
                .as_str()
                .is_some_and(|text| text.contains("\"package\"")),
            "{format}"
        );
    }

    #[test]
    fn trace_and_context_tools_do_not_exist() {
        let tools = tool_definitions();
        let arr = tools.as_array().unwrap();
        for forbidden in ["codegraph_trace", "codegraph_context"] {
            assert!(
                !arr.iter().any(|t| t["name"] == forbidden),
                "{forbidden} must NOT exist in the pinned snapshot"
            );
        }
    }

    fn required_of<'a>(tools: &'a Value, name: &str) -> &'a Vec<Value> {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} present"))["inputSchema"]["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} has a required array"))
    }

    #[test]
    fn with_required_project_path_covers_all_three_shapes() {
        let fixture = serde_json::json!([
            { "name": "with_keys", "inputSchema": { "type": "object", "required": ["query"] } },
            { "name": "empty", "inputSchema": { "type": "object", "required": [] } },
            { "name": "absent", "inputSchema": { "type": "object" } }
        ]);
        let out = with_required_project_path(fixture);

        let with_keys = required_of(&out, "with_keys");
        assert!(with_keys.iter().any(|v| v == "query"), "keeps existing key");
        assert!(with_keys.iter().any(|v| v == "projectPath"), "appends");

        assert_eq!(
            required_of(&out, "empty"),
            &vec![Value::String("projectPath".to_string())],
            "empty required gains projectPath"
        );
        assert_eq!(
            required_of(&out, "absent"),
            &vec![Value::String("projectPath".to_string())],
            "absent required key is inserted as [\"projectPath\"]"
        );
    }

    #[test]
    fn with_required_project_path_is_idempotent() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let once = with_required_project_path(visible_tool_definitions());
        let twice = with_required_project_path(once.clone());
        assert_eq!(once, twice, "applying twice equals applying once");
        for tool in twice.as_array().unwrap() {
            let count = tool["inputSchema"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| *v == "projectPath")
                .count();
            assert_eq!(count, 1, "no duplicate projectPath in {}", tool["name"]);
        }
    }

    #[test]
    fn visible_definitions_unchanged_by_required_transform() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let plain = visible_tool_definitions();
        let _ = visible_tool_definitions_requiring_project_path();
        assert_eq!(
            plain,
            visible_tool_definitions(),
            "the transform must not mutate the embedded definitions"
        );
        for tool in plain.as_array().unwrap() {
            let has_pp = tool["inputSchema"]["required"]
                .as_array()
                .map(|r| r.iter().any(|v| v == "projectPath"))
                .unwrap_or(false);
            assert!(
                !has_pp,
                "plain visible tool {} keeps projectPath OPTIONAL",
                tool["name"]
            );
        }
    }

    #[test]
    fn explore_always_load_metadata_survives_every_schema_surface() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        for surface in [
            tool_definitions(),
            visible_tool_definitions(),
            visible_tool_definitions_requiring_project_path(),
        ] {
            let explore = surface
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == "codegraph_explore")
                .expect("explore remains visible");
            assert_eq!(
                explore["_meta"]["anthropic/alwaysLoad"],
                serde_json::json!(true)
            );
        }
    }

    #[test]
    fn is_known_tool_rejects_unknown_and_accepts_known() {
        assert!(is_known_tool("codegraph_search"));
        assert!(is_known_tool("codegraph_export"));
        assert!(!is_known_tool("codegraph_trace"));
        assert!(!is_known_tool(""));
    }

    #[test]
    fn short_name_strips_prefix_and_passes_through() {
        assert_eq!(short_name("codegraph_explore"), "explore");
        assert_eq!(short_name("explore"), "explore");
    }

    #[test]
    fn allowlist_env_restricts_visible_tools() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::set_var("CODEGRAPH_MCP_TOOLS", "status,files");
        }
        let visible = visible_tool_definitions();
        let names: Vec<&str> = visible
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["codegraph_status", "codegraph_files"]);
        unsafe {
            std::env::remove_var("CODEGRAPH_MCP_TOOLS");
        }
    }

    #[test]
    fn allowlist_env_accepts_full_names_and_ignores_blanks() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::set_var("CODEGRAPH_MCP_TOOLS", " codegraph_search , , explore ");
        }
        let visible = visible_tool_definitions();
        let names: Vec<&str> = visible
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"codegraph_search"));
        assert!(names.contains(&"codegraph_explore"));
        assert_eq!(names.len(), 2, "blanks dropped, only the two listed");
        unsafe {
            std::env::remove_var("CODEGRAPH_MCP_TOOLS");
        }
    }

    #[test]
    fn blank_allowlist_env_falls_back_to_default_surface() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: serialized by ENV_LOCK; single-threaded within this body.
        unsafe {
            std::env::set_var("CODEGRAPH_MCP_TOOLS", "   ");
        }
        let visible = visible_tool_definitions();
        assert_eq!(
            visible.as_array().unwrap().len(),
            4,
            "blank allowlist → default 4-tool surface"
        );
        unsafe {
            std::env::remove_var("CODEGRAPH_MCP_TOOLS");
        }
    }

    #[test]
    fn with_required_project_path_non_array_passthrough() {
        let value = serde_json::json!({ "not": "an array" });
        assert_eq!(
            with_required_project_path(value.clone()),
            value,
            "non-array input is returned unchanged"
        );
    }
}
