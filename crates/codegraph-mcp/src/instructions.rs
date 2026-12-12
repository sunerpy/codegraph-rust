//! Server-level instructions emitted in the MCP `initialize` response.
//!
//! Ported from the upstream `SERVER_INSTRUCTIONS`
//! (`upstream mcp/server-instructions.ts:18-78`), captured from the
//! LIVE built server (`upstream bin/codegraph.js serve --mcp`) so
//! the byte content matches what `initialize` returned. The MCP client surfaces
//! this in the agent's system prompt (see that file's doc comment).
//!
//! One section is NOT upstream text: "Supported languages" (#671) is GENERATED
//! from this build's own [`Language`] registry by [`server_instructions`], so it
//! can never drift from what the binary actually parses. Upstream hardcodes a
//! "30+" prose count; a copied number would silently go stale the next time a
//! grammar lands.
//!
//! The Limitations bullet for a project without an index is this repository's
//! own wording as well (sunerpy/codegraph-rust#269): the agent tells the user,
//! offers `codegraph init .`, and runs it only with the user's consent. Upstream
//! (`461a5d87`) instead tells the agent to stop calling codegraph tools for that
//! project and never to run `codegraph init` itself.

use codegraph_core::types::Language;
use std::sync::OnceLock;

use crate::opencode::{is_opencode_client, opencode_instructions};

/// The instructions returned in `initialize.result.instructions`: the static
/// body plus the generated supported-language section.
pub fn server_instructions() -> &'static str {
    static RENDERED: OnceLock<String> = OnceLock::new();
    RENDERED
        .get_or_init(|| format!("{SERVER_INSTRUCTIONS_BODY}{}", render_supported_languages()))
        .as_str()
}

/// The instructions a client named `client` gets: [`server_instructions`],
/// which an OpenCode client gets with each tool named the way OpenCode lists
/// it ([`opencode_instructions`]). The rmcp handler's `initialize` and
/// `server/discover`, the hand-rolled server and the daemon proxy's local
/// `initialize` all answer with this, so a client reads the same text
/// whichever way it reaches the server; every other client, and one that
/// gives no name, gets [`server_instructions`] byte for byte.
pub fn instructions_for_client(client: Option<&str>) -> &'static str {
    if !is_opencode_client(client) {
        return server_instructions();
    }
    static OPENCODE: OnceLock<String> = OnceLock::new();
    OPENCODE
        .get_or_init(|| opencode_instructions(server_instructions()))
        .as_str()
}

/// The languages this build extracts, in [`Language::ALL`] order.
///
/// Excludes `Unknown` (the not-a-language sentinel) and the three Godot
/// non-script file kinds (`.tscn` / `.tres` / `project.godot`), which are Godot
/// PROJECT artifacts parsed as part of GDScript support rather than languages a
/// user would name.
pub fn supported_language_names() -> Vec<&'static str> {
    Language::ALL
        .iter()
        .copied()
        .filter(|l| *l != Language::Unknown && !l.is_godot_non_script_file())
        .map(Language::as_str)
        .collect()
}

fn render_supported_languages() -> String {
    let names = supported_language_names();
    format!(
        "\n## Supported languages\n\n\
         Codegraph extracts these {} languages ({}). A file outside this set is \
         not indexed, so no codegraph tool can see it — reach for Read there.\n",
        names.len(),
        names.join(", ")
    )
}

/// The static, upstream-derived body of the instructions.
const SERVER_INSTRUCTIONS_BODY: &str = r#"# Codegraph — code intelligence over an indexed knowledge graph

Codegraph is a SQLite knowledge graph of every symbol, edge, and file in
the workspace — pre-computed structure you would otherwise re-derive by
reading files (cached intelligence: thousands of parse/trace decisions you
don't pay to re-reason each run). Reads are sub-millisecond; the index lags
writes by ~1s through the file watcher. Reach for it BEFORE *and* while
writing or editing code — not just for questions: one call returns the
verbatim source PLUS who calls it and what it affects, so you edit with the
blast radius in view. More accurate context, in far fewer tokens and
round-trips than reading files yourself.

## Use codegraph instead of reading files — for questions AND edits

Whether you're answering "how does X work" or implementing a change (fixing
a bug, adding a feature), reach for codegraph before you Read. For
understanding, answer DIRECTLY — usually with ONE `codegraph_explore` call.
`codegraph_explore` takes either a natural-language question or a bag of
symbol/file names and returns the verbatim source of the relevant symbols
grouped by file, so it is Read-equivalent and most often the ONLY
codegraph call you need. Codegraph IS the pre-built search index — so
delegating the lookup to a separate file-reading sub-task/agent, or
running your own grep + read loop, repeats work codegraph already did and
costs more for the same answer. Reach for raw Read/Grep only to confirm a
specific detail codegraph didn't cover. A direct codegraph answer is
typically one to a few calls; a grep/read exploration is dozens.

## Tool selection by intent

- **Almost any question — "how does X work", architecture, a bug, "what/where is X", or surveying an area** → `codegraph_explore` (PRIMARY — call FIRST; ONE capped call returns the verbatim source of the relevant symbols grouped by file; most often the ONLY call you need)
- **"How does X reach/become Y? / the flow / the path from X to Y"** → `codegraph_explore`, naming the symbols that span the flow (e.g. `mutateElement renderScene`) — it surfaces the call path among them, including dynamic-dispatch hops (callbacks, React re-render, JSX children) grep can't follow
- **"What is the symbol named X?" (just its location)** → `codegraph_search`
- **"What calls this?" / "What does this call?" / "What would changing this break?"** → `codegraph_callers` / `codegraph_callees` / `codegraph_impact`
- **Reading a source FILE (any time you'd use the `Read` tool)** → `codegraph_node` with a `file` path and no `symbol`. It returns the file's **current source with line numbers — the same `<n>\t<line>` shape `Read` gives you, safe to `Edit` from** — narrowable with `offset`/`limit` exactly like `Read`, PLUS a one-line note of which files depend on it. Same bytes as `Read`, faster (served from the index), with the blast radius attached. Use it **instead of `Read`** for indexed source files; fall back to `Read` only for what codegraph doesn't index (configs, docs). Pass `symbolsOnly: true` for just the file's structure.
- **About to read or edit a symbol you can name (or whose exact node ID you have)** → `codegraph_node` with that `symbol` (SECONDARY — the after-explore depth tool): the verbatim source (`includeCode: true`) PLUS its caller/callee trail, so before changing it you see what calls it and what your edit would break. For an OVERLOADED name it returns EVERY matching definition's body in one call, so you never Read a file to find the right overload
- **"What's in directory X?"** → `codegraph_files`
- **"Is the index ready / what's its size?"** → `codegraph_status`

## Common chains

- **Flow / "how does X reach Y"**: ONE `codegraph_explore` with the symbol names spanning the flow — it surfaces the call path among them (riding dynamic-dispatch hops) AND returns their source. No need to reconstruct the path with `codegraph_search` + `codegraph_callers`.
- **Onboarding / understanding any area**: ONE `codegraph_explore` is usually the whole answer. Only follow up — `codegraph_node` for a specific symbol — if something is still unclear.
- **Refactor planning**: `codegraph_search` → `codegraph_callers` → `codegraph_impact`. The blast-radius answer comes from impact, not from walking callers manually.
- **Debugging a regression**: `codegraph_callers` of the suspected symbol; widen with `codegraph_impact` if an unexpected call appears.

## Anti-patterns

- **Trust codegraph's results — don't re-verify them with grep.** They come from a full AST parse; re-checking with grep is slower, less accurate, and wastes context.
- **Don't grep first** when looking up a symbol by name — `codegraph_search` is faster and returns kind + location + signature.
- **Don't chain `codegraph_search` + `codegraph_node`** to understand an area — ONE `codegraph_explore` returns the relevant symbols' source together in a single round-trip.
- **Don't loop `codegraph_node` over many symbols** — one `codegraph_explore` call returns them all grouped by file, while each separate call re-reads the whole context and costs far more. Use `codegraph_node` for a single symbol.
- **Don't reach for the `Read` tool on an indexed source file** — `codegraph_node` with a `file` reads it for you (same `<n>\t<line>` source, `offset`/`limit` like Read, faster, with its blast radius), and with a `symbol` it returns the source plus the caller/callee trail. Reach for raw `Read` only for what codegraph doesn't index (configs, docs) or when the staleness banner flags a file as pending re-index.
- **After editing, check the staleness banner.** When a tool response starts with "⚠️ Some files referenced below were edited since the last index sync…", the listed files are pending re-index — Read those specific files for accurate content. Every file NOT in that banner is fresh, so still trust codegraph. `codegraph_status` also lists pending files under "Pending sync".

## Limitations

- If a tool reports the project isn't initialized (no `.codegraph/` directory), tell the user the project has no CodeGraph index yet, offer to run `codegraph init .` to build it, and do not run it without the user's consent.
- Index lags file writes by ~1 second. A burst of many changes (a branch switch, a mass rename) or a sign that the OS dropped file events makes the watcher re-scan the whole project on its own, and responses can start with "⚠️ CodeGraph auto-sync is RECOVERING" until that catch-up commits. Renames never need a rebuild: `codegraph sync` reconciles the whole project when no watcher is running.
- Cross-file resolution is best-effort name matching; ambiguous calls may return multiple candidates.
- Explore matches names and indexed code words lexically, not by meaning; an empty result reports word matches and may suggest indexed candidate names to retry with `codegraph_explore`.
- No live correctness validation — that's still the TypeScript compiler / test suite / linter's job. Codegraph supplements those with structural context they don't have.
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_languages_excludes_unknown_and_godot_artifacts() {
        let names = supported_language_names();
        assert!(
            !names.contains(&"unknown"),
            "the sentinel is not a language"
        );
        for artifact in ["godot_scene", "godot_resource", "godot_project"] {
            assert!(
                !names.contains(&artifact),
                "{artifact} is a Godot project artifact, not a language"
            );
        }
        assert!(names.contains(&"gdscript"), "GDScript itself IS a language");
        assert_eq!(
            names.len(),
            Language::ALL.len() - 4,
            "exactly `unknown` + the three Godot artifact kinds are excluded"
        );
    }

    #[test]
    fn supported_language_names_are_unique_and_ordered_like_the_registry() {
        let names = supported_language_names();
        let mut deduped = names.clone();
        deduped.dedup();
        assert_eq!(names, deduped, "no duplicates");
        let from_registry: Vec<&str> = Language::ALL
            .iter()
            .copied()
            .filter(|l| *l != Language::Unknown && !l.is_godot_non_script_file())
            .map(Language::as_str)
            .collect();
        assert_eq!(
            names, from_registry,
            "the list must be derived from the registry, not a hand-kept copy"
        );
    }

    /// #671 — the instructions must NAME the supported languages, and the count
    /// must come from this build's registry rather than upstream's "30+" prose.
    #[test]
    fn instructions_list_the_supported_languages_from_the_registry() {
        let text = server_instructions();
        assert!(
            text.contains("## Supported languages"),
            "instructions must carry a supported-language section"
        );
        let names = supported_language_names();
        assert!(
            text.contains(&format!("these {} languages", names.len())),
            "the count must be the registry's, got: {text}"
        );
        for name in names {
            assert!(text.contains(name), "language {name} must be named");
        }
        assert!(
            !text.contains("30+"),
            "upstream's hardcoded count must not be copied"
        );
    }

    #[test]
    fn instructions_keep_the_upstream_body_and_end_with_one_newline() {
        let text = server_instructions();
        assert!(
            text.starts_with("# Codegraph — code intelligence over an indexed knowledge graph"),
            "the upstream body must still lead"
        );
        assert!(
            text.contains("## Tool selection by intent"),
            "the upstream body must be preserved in full"
        );
        assert!(
            text.ends_with('\n') && !text.ends_with("\n\n"),
            "single trailing newline"
        );
    }

    #[test]
    fn only_an_opencode_client_gets_other_instructions() {
        for client in [None, Some("golden"), Some("claude-code"), Some("opencodex")] {
            assert_eq!(
                instructions_for_client(client),
                server_instructions(),
                "{client:?}"
            );
        }
        for client in ["opencode", "OpenCode", " opencode "] {
            assert_eq!(
                instructions_for_client(Some(client)),
                opencode_instructions(server_instructions()),
                "{client:?}"
            );
        }
    }

    /// sunerpy/codegraph-rust#269: when a tool reports a project without an
    /// index, the agent tells the user and offers `codegraph init .`, and does
    /// not run it without the user's consent.
    #[test]
    fn instructions_offer_init_only_with_the_users_consent() {
        let text = server_instructions();
        let bullet = text
            .lines()
            .find(|line| line.contains("isn't initialized"))
            .expect("the Limitations section covers a project without an index");
        assert!(
            bullet.contains("tell the user the project has no CodeGraph index yet"),
            "{bullet}"
        );
        assert!(
            bullet.contains("offer to run `codegraph init .`"),
            "{bullet}"
        );
        assert!(
            bullet.contains("do not run it without the user's consent"),
            "{bullet}"
        );
        assert!(
            !text
                .replace("offer to run `codegraph init .`", "")
                .contains("codegraph init"),
            "every mention of `codegraph init` must be an offer"
        );
    }
}
