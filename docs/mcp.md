# MCP Server Reference

`codegraph serve --mcp` runs a newline-delimited JSON-RPC MCP server over
stdin/stdout. It does **not** use LSP `Content-Length` framing.

Protocol handshake: `initialize` returns `serverInfo.name: "codegraph"`, the
name hosts key on, and `serverInfo.title: "CodeGraph"`, the name a host may show
instead. `serverInfo.version` reports the running binary's crate version (from
`CARGO_PKG_VERSION`), so it tracks releases automatically rather than being
hardcoded. `serverInfo.icons` holds one icon: the CodeGraph mark (the viewer's
BrandMark, the website's `codegraph-logo.svg` without its comment) as an
embedded `data:image/svg+xml;base64,` URI with `mimeType: "image/svg+xml"`, so
no host has to fetch it. The icon has no `sizes`: the field says nothing about
an SVG, and an SDK that typed it as a string, as `@modelcontextprotocol/sdk` 1.18
did, fails the handshake on the array form. `title` and `icons` are optional
fields of the MCP schema, and whether a host shows them is up to the host. The
direct server and the daemon proxy, which answers `initialize` itself, send the
same `serverInfo`.

An OpenCode client reads the tool names the way OpenCode lists them. OpenCode
registers a direct MCP tool as `<server key>_<tool name>`, so under the key
`codegraph` that `codegraph install` writes, its model sees `codegraph_explore`
as `codegraph_codegraph_explore`. When the client's `clientInfo.name` is
`opencode` (in any case, with white space around it ignored), the `initialize`
instructions and the `tools/list` descriptions name every tool
`codegraph_codegraph_<tool>`, and a sentence under the instructions' title says
that a server registered under another key has that key in place of the first
`codegraph_`. Each tool keeps its `name`, since OpenCode adds the prefix
itself, and nothing else in the text changes: the `codegraph` CLI commands and
the `CODEGRAPH_*` variables read as they do for every other client. A
2026-07-28 client names itself in each request's `_meta`
(`io.modelcontextprotocol/clientInfo`), and `server/discover`, which carries
the instructions there, and `tools/list` follow the same rule. The direct
server and the daemon proxy, the `tools/list` it answers itself and the ones it
forwards, give the same client the same text. Over `codegraph serve --http`,
a client of a revision before 2026-07-28 sends each POST without a session
(the legacy session mode is off, below), so only its `initialize` carries its
name: an OpenCode client there reads the rewritten instructions, and its
`tools/list` descriptions keep the plain names. Every other client, and one
that gives no name, gets the plain text byte for byte.

`protocolVersion` is negotiated, not fixed. The server is built on `rmcp`, with
its default features off.

- **`initialize`.** It echoes back the revision the client asks for, as long as it
  is one it knows that has an `initialize` handshake: **2024-11-05**,
  **2025-03-26**, **2025-06-18** or **2025-11-25**.
- **2026-07-28.** This revision has no `initialize`. A 2026-07-28 client sends
  every request statelessly: the protocol version and client capabilities go in
  the request's `_meta` (`io.modelcontextprotocol/protocolVersion`,
  `io.modelcontextprotocol/clientCapabilities`), alongside the SEP-2243 headers.
- **Fallback.** An `initialize` that asks for 2026-07-28 falls back to
  `2024-11-05`, like any unrecognized request.

What the revision changes:

| client sends                   | served at  | `resultType` in results | streamable-HTTP session          |
| ------------------------------ | ---------- | ----------------------- | -------------------------------- |
| `initialize` for 2024-11-05    | 2024-11-05 | absent                  | no `Mcp-Session-Id` (our config) |
| `initialize` for 2025-03-26    | 2025-03-26 | absent                  | no `Mcp-Session-Id` (our config) |
| `initialize` for 2025-06-18    | 2025-06-18 | absent                  | no `Mcp-Session-Id` (our config) |
| `initialize` for 2025-11-25    | 2025-11-25 | absent                  | no `Mcp-Session-Id` (our config) |
| `initialize` for 2026-07-28    | 2024-11-05 | absent                  | no `Mcp-Session-Id` (our config) |
| a stateless 2026-07-28 request | 2026-07-28 | `"complete"`            | no `Mcp-Session-Id` (per spec)   |

Results carry the SEP-2322 discriminator `resultType: "complete"` only for a
2026-07-28 peer; older peers get the key stripped, and per spec a missing
`resultType` means `"complete"`. At 2026-07-28 the streamable-HTTP transport is
stateless (SEP-2567): no `Mcp-Session-Id`, no standalone GET/DELETE stream, no
`Last-Event-ID` resumption. At the four pre-2026 revisions the spec would allow a
session id, but this server is configured with legacy session mode off, so it
sends none there either: don't write session-resumption handling against it. Only
the cause differs — legacy statelessness is our configuration and could be
reversed, while 2026-07-28 statelessness is mandated and cannot. That transport also
validates the SEP-2243 standard headers — a request whose `MCP-Protocol-Version`
is missing, or whose `Mcp-Method`
or `Mcp-Name` disagrees with the body, is rejected with HTTP 400 and JSON-RPC
error code `-32020`. A request body that is not valid JSON-RPC also gets HTTP 400
with a JSON-RPC error: `-32700` (parse error) when the body is not JSON, or
`-32600` (invalid request) when it is JSON but not a valid JSON-RPC message.

The server advertises only the **tools** capability, and every tool call returns
a complete result; it never constructs the task or input-required response forms,
so Tasks (SEP-2663) and MRTR / elicitation-in-tool are not implemented.
Subscriptions are also unimplemented: the handler accepts no subscription filter,
and the legacy subscribe methods return method-not-found. The mandatory
`initialize` handshake and `server/discover` are rmcp's defaults with one
change: the server replaces the instructions in their answer with the OpenCode
text for an OpenCode client (above). Version negotiation therefore still happens
automatically on top of our `get_info()`, the `2024-11-05` there is only a
fallback, and discovery returns rmcp's known protocol versions plus this
server's `get_info()`. These inherited defaults also answer successfully
despite that narrow capability advertisement: completion returns an empty
default result; `prompts/list`, `resources/list`, and
`resources/templates/list` each return an empty list rather than an error, so
probing for prompts or resources gets a successful response with nothing in it;
and `ping` succeeds on the legacy revisions (it is method-not-found at
2026-07-28). Completion, the prompt and resource lists and `ping` are not our
implementations — they are inherited SDK defaults we do not override, and they
add no advertised capability. Logging
`setLevel`, `prompts/get`, and `resources/read` return method-not-found.

---

## Quick-Register

Add to your agent's MCP config file, or run `codegraph install --yes` to write
it automatically:

```jsonc
{
  "mcpServers": {
    "codegraph": {
      "command": "codegraph",
      "args": ["serve", "--mcp"],
    },
  },
}
```

**Default (no `-p`):** `tools/list` always returns the full tool surface, even
before a project is resolved. When the server resolves a default project — the
working directory is at or inside an indexed project (find-up), an unindexed
workspace root contains exactly one indexed child, or the client sends
`rootUri`/`workspaceFolders`/`roots` — all tools work with `projectPath`
optional. When it cannot resolve one, tools are still listed but `projectPath`
is marked required in each tool's schema; the agent must then pass it per call.
Multiple indexed children are listed and never guessed. See
[Project resolution](#project-resolution) for the full three-case breakdown.
**Optional `-p <path>` / `--path <path>`:** pin the server to one fixed project
regardless of cwd (e.g.
`"args": ["serve", "--mcp", "-p", "/abs/path/to/project"]`). A pinned server
answers only for that project: a `projectPath` naming another one is refused
([A server started with `--path`](#a-server-started-with---path)).

Supported agents: Claude Code, Cursor, Codex CLI, opencode, Hermes Agent,
Gemini CLI, Antigravity IDE, Kiro, Trae, Qoder, Zed, Zuno, VS Code
(GitHub Copilot), GitHub Copilot CLI, JetBrains IDEs (GitHub Copilot).

---

## Codex CLI — global and project-local config

Codex accepts the same TOML entry at two locations:

- global: `~/.codex/config.toml`, with managed instructions in
  `~/.codex/AGENTS.md`;
- local: `<project>/.codex/config.toml`, with managed instructions in the
  project-root `AGENTS.md` and the Skill in `.agents/skills/codegraph`.

Run `codegraph install --target=codex --local --yes` from the project root for
the local form. `--print-config=codex --local` prints the project snippet
without writing. Local uninstall removes only local CodeGraph markers/files and
does not touch the global entry. Codex disables project-layer configuration for
untrusted repositories, so mark the project trusted in Codex before expecting
the local MCP server to appear. Install finds the `[mcp_servers.codegraph]`
table however `config.toml` writes it, never adds a second one, and leaves an
entry written with dotted keys or as an inline table as it is;
[`codegraph install`](cli.md#codegraph-install--uninstall--wire-up-ai-agents)
lists the shapes it leaves alone. A `config.toml` or `AGENTS.md` that is a link,
for example into a dotfiles repository, is written through and stays a link; in
a project, one that leads out of the project is left unchanged with a note.

---

## Zuno — `config.toml`

Zuno reads the same `[mcp_servers.codegraph]` table as Codex CLI:

```toml
[mcp_servers.codegraph]
command = "codegraph"
args = ["serve", "--mcp"]
```

Run `codegraph install --target=zuno --global` for `$ZUNO_HOME/config.toml`
(`~/.zuno/config.toml` when `ZUNO_HOME` is unset), or `--local` for the
project's `.codex/config.toml`, which Zuno shares with Codex and applies only to
a trusted project. Set `ZUNO_HOME` to an absolute path: Zuno resolves a relative
one against the folder Zuno starts in. Other tables, comments and line breaks
are preserved, and
[`codegraph install`](cli.md#codegraph-install--uninstall--wire-up-ai-agents)
lists the entry shapes install leaves alone. An entry that an older install
left in `$XDG_CONFIG_HOME/zuno/zuno.json[c]`, which current Zuno does not read,
is left there by install with a note and removed by
`codegraph uninstall --target=zuno`.

The installer also manages only the fenced CodeGraph block in Zuno's
`AGENTS.md`: global `$ZUNO_HOME/AGENTS.md` (`~/.zuno/AGENTS.md`), or the
project-root `AGENTS.md` for a local install. Zuno reads a global
`AGENTS.override.md` that holds more than whitespace instead, and install says
so. `codegraph skill update --target=zuno` refreshes that block together with
the shared `.agents/skills/codegraph/SKILL.md`.

---

## Zed — `context_servers` config

Zed uses a different MCP config shape than other agents. Instead of `mcpServers`,
it uses a `context_servers` key, and the entry has **no `type` field**:

```jsonc
{
  "context_servers": {
    "codegraph": {
      "command": "codegraph",
      "args": ["serve", "--mcp"],
      "env": {},
    },
  },
}
```

**Global vs. project-level path constraint.** Zed's global user settings
(`~/.config/zed/settings.json` on Linux and macOS; `%APPDATA%\Zed\settings.json`
on Windows) cannot inject a per-project `--path` — there is no `${workspaceFolder}`
expansion in Zed's `context_servers` args. A global entry therefore runs
read-only off whatever index the working directory resolves to.

To pin a project's server to an absolute path and get live per-project indexing,
run `codegraph init --target=zed` inside the project. This writes a
**project-level** `.zed/settings.json` with the absolute `--path` baked in:

```jsonc
{
  "context_servers": {
    "codegraph": {
      "command": "codegraph",
      "args": ["serve", "--mcp", "--path", "/absolute/path/to/project"],
      "env": {},
    },
  },
}
```

This is the **only** way to give Zed a per-project path. Without it the server
falls back to home safe mode if Zed's CWD cannot find an indexed project via
find-up.

Run `codegraph install --target=zed` to write the bare global entry, or
`codegraph init --target=zed` inside a project to write the project-level entry.

### Zed over SSH (remote development)

**Symptom.** You open a remote SSH project in Zed (Zed UI on your local machine,
code and `.codegraph/` index on a remote Linux host). All codegraph MCP tools
return empty — "No relevant code found" — even after the index built successfully.

**Root cause.** Zed currently executes `context_servers` entries on the **local
machine**, not on the remote host. This is true even when a remote SSH project is
open: the `command: "codegraph"` runs locally, cannot reach the remote
`.codegraph/` index, and returns nothing. Native remote MCP execution — running
the server on the remote host — is not yet implemented in Zed (tracked in Zed's
GitHub issues; status as of mid-2026).

**Recommended fix — streamable-HTTP over a forwarded port.** Run the MCP server
on the remote host with the HTTP transport, forward its port through SSH, and give
Zed a `url` instead of a `command`. Zed then talks to a local port that SSH pipes
to the remote server, so the process reading the index runs where the index lives.

On the **remote** host:

```bash
codegraph serve --http --detach --path /abs/path/to/project
```

`--http` binds `127.0.0.1:8111` by default (override with
`--http-addr <host>:<port>`); `--detach` runs it in the background and prints its
pid and log path. The background server holds none of the command's standard
streams, so whatever reads the command's output sees it end when the command
exits. `codegraph http list` shows running servers and
`codegraph http stop 127.0.0.1:8111` terminates one. With `--path`, the project
must already be indexed — run `codegraph init /abs/path/to/project` first — and
the server answers only for that project
([A server started with `--path`](#a-server-started-with---path)); a server
started without `--path` answers for any indexed project each call names in
`projectPath`.

Forward the port from your **local** machine:

```bash
ssh -N -L 8111:127.0.0.1:8111 <your-ssh-host-alias>
```

Then in `.zed/settings.json` on the **local** machine:

```jsonc
{
  "context_servers": {
    "codegraph": {
      "url": "http://localhost:8111/mcp",
    },
  },
}
```

**Why forward rather than expose the port.** The default bind is loopback-only,
so nothing is reachable from the network — the SSH tunnel is what makes the remote
server visible, and it makes the endpoint genuinely _local_ from Zed's point of
view. That matters because MCP hosts commonly permit plain `http` only for
localhost and require `https` for anything remote (Kiro enforces exactly this).
Forwarding keeps you on the localhost side of that rule without terminating TLS.

`codegraph install --target=zed` writes this HTTP entry into your `settings.json`
as a `//`-commented alternative next to the active stdio entry, marked RECOMMENDED
for remote — uncomment it rather than typing it out.

**Fallback — SSH stdio bridge.** If you cannot forward a port, make Zed's local
`command` be `ssh` into the remote host and run codegraph there. SSH proxies
stdin/stdout transparently, so the MCP JSON-RPC stream flows through the tunnel
without any change to the codegraph binary itself.

In your project's `.zed/settings.json` on the **local** machine:

```jsonc
{
  "context_servers": {
    "codegraph": {
      "command": "ssh",
      "args": [
        "-T",
        "<your-ssh-host-alias>",
        "cd /abs/path/to/project && /abs/path/to/codegraph serve --mcp --path /abs/path/to/project",
      ],
      "env": {},
    },
  },
}
```

**Why each part matters:**

- `command: "ssh"` — runs on the local machine (satisfying Zed's
  "MCP runs locally" constraint) while the actual codegraph process runs on the
  remote host and reads the remote index.
- `-T` — disables PTY allocation. Without it, SSH allocates a pseudo-terminal
  whose control sequences corrupt the MCP JSON-RPC byte stream.
- `<your-ssh-host-alias>` — use the host alias from your local `~/.ssh/config`
  (e.g. `code-server`). An alias lets you keep key/port/ProxyJump options out of
  this config and reuse an existing entry.
- Absolute path to codegraph — a non-login SSH shell may not source
  `~/.cargo/env`, so `~/.cargo/bin` is often absent from `PATH`. Use the full
  path to the binary (e.g. `/config/.cargo/bin/codegraph` or wherever you
  installed it on the remote host).
- `--path /abs/path/to/project` — pins the server to the right project
  explicitly, so resolution never depends on the remote cwd or the MCP roots
  handshake over the tunnel.

**Bridge caveats.** Each Zed window opens a fresh SSH session (the shared daemon is
not reused across them), so startup is slightly slower than a local connection. The
remote codegraph daemon does still run for the duration of that session and serves
queries normally. The HTTP transport avoids this — one detached server handles every
window — which is why it is the recommended path. Both are stopgaps until Zed ships
native remote MCP support.

---

## Default vs. Full Tool Set

`tools/list` surfaces only the **4 default tools** by default
(`explore`, `node`, `search`, `callers` — the `DEFAULT_MCP_TOOLS` set). All 10
tools remain callable via `tools/call`. To expose additional tools in `tools/list`,
set the `CODEGRAPH_MCP_TOOLS` environment variable to a comma-separated list of
short names, e.g.:

```bash
CODEGRAPH_MCP_TOOLS=explore,node,search,callers,impact,check codegraph serve --mcp
```

---

## All 10 Tools

| Tool                | Purpose                                                                                                                                 |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `codegraph_explore` | PRIMARY tool: named-symbol call flow + blast radius + relationship map + dispatch boundaries + source blocks (output is size-adaptive). |
| `codegraph_search`  | FTS5 + multi-signal scored symbol search.                                                                                               |
| `codegraph_node`    | Node detail (symbol view) or file view (line-numbered source). A smarter `Read`.                                                        |
| `codegraph_callers` | Callers of a symbol (along calls/references/imports edges).                                                                             |
| `codegraph_callees` | Targets a symbol calls.                                                                                                                 |
| `codegraph_impact`  | Blast radius of changing a symbol (transitive incoming deps).                                                                           |
| `codegraph_status`  | Index status summary (files/nodes/edges/DB size/versions/stale files).                                                                  |
| `codegraph_files`   | List/tree indexed files under a path.                                                                                                   |
| `codegraph_check`   | Circular-dependency detection. Returns each cycle as `a.ts -> b.ts -> a.ts`.                                                            |
| `codegraph_export`  | Whole-graph NetworkX node-link JSON export with optional PageRank centrality.                                                           |

Every tool is query-only, so each carries MCP tool **annotations** in
`tools/list` — `readOnlyHint: true`, `destructiveHint: false`,
`idempotentHint: true`, `openWorldHint: false`. Hosts that respect these hints
can call codegraph tools freely without write-confirmation prompts. The hint
describes the caller's environment: a tool never writes a source file or any
path outside the project's index directory. The first call with an explicit
`projectPath` may start that project's shared daemon and bring its
**existing** derived index up to date (see the explicit-project lifecycle
below; a server started with `--path` starts none for a project it refuses); that is cache maintenance inside `.codegraph/`, never the creation of
an index or a change to user files, so the hint stays `true`.

Tool results write the control characters of a stored file path or file name
(U+0000-U+001F, U+007F-U+009F, U+061C, U+200E, U+200F, U+2028-U+202E and
U+2066-U+2069) as `\u{XXXX}`, so `src/a<LF>b.ts` reads `src/a\u{000A}b.ts` and
a file name cannot add lines or Markdown structure to an answer, while
`codegraph_export` keeps the stored name and symbol names and source text are
shown as they are. A qualified name is escaped whole, as many start with the
stored path: for the Vue component in `src/x<LF>y/Button.vue`, the definition
heading of `codegraph_callers`, `codegraph_callees` and `codegraph_impact`
names it `src/x\u{000A}y/Button.vue::Button`. A tool error that names a file or
directory of the project writes its path the same way, as when
`codegraph_status` cannot list a directory
(`Tool execution failed: read dir /repo/src/x\u{000A}y`), and so do the
session's log lines on stderr. A path argument reads that form
back, so the `file` `src/a\u{000A}b.ts` names `src/a<LF>b.ts`: the `file` of
`codegraph_node`, `codegraph_callers`, `codegraph_callees` and
`codegraph_impact`, the `path` and `pattern` of `codegraph_files`, and a path in
a `codegraph_explore` query. Read with its `\` as a separator, the same argument
names `src/a/u{000A}b.ts`; where that file is stored too, the argument is
ambiguous and the answer lists both files.

---

## Tool Usage Notes

Every tool answer but `codegraph_export` holds at most 45,000 bytes of text by
default, all of it counted: the staleness, sync and worktree notices put in
front of it, a not-indexed or refused `projectPath` it names, and the closing
note of a cut answer. When more than four fifths of the limit come before the
last line break inside it, a longer answer is cut at that line break;
otherwise it is cut after the last whole character that fits. A cut answer
ends with `... (output truncated)` after an empty line. As read from the
source of Zuno 0.162.1, Zuno keeps about 48,000 bytes of a tool answer with
the models of its built-in catalog (47,964 of its first text block, after its
own timing line) and cuts a longer one in the middle. Codex CLI shares that
code, so the same figures follow for it, though they were not measured there.
The default limit stays below them.

`CODEGRAPH_MCP_MAX_OUTPUT_BYTES` sets another limit, a whole number of bytes
from 4096 to 1048576
([environment variables](cli.md#environment-variable-reference)); with any
other value, an empty one included, 45,000 applies. The process that gives an
answer reads the variable from its own environment the first time it needs
it, and reports a value it cannot use a single time:

- A session served in its own process, such as one run with
  `CODEGRAPH_NO_DAEMON=1` or a cold-start session, uses its own value and
  reports a bad one on its stderr.
- The shared daemon has the environment of the session that started it. It
  holds that value for every session it serves until it exits, and reports a
  bad one in `.codegraph/daemon.log`.
- A session proxied to a daemon that is already running passes the daemon's
  answers on as they are. Its own value applies only to the refusals it gives
  itself as a server started with `--path`
  ([below](#a-server-started-with---path)), and it reports a bad one on its
  stderr the first time it gives one.

To give one session its own limit, run it with `CODEGRAPH_NO_DAEMON=1`, or give
every client the same value.

File mode of `codegraph_node` stops at the last whole line that fits the limit
less 2 KiB, which stay free for the notices, as well as after 2,000 lines, and
its page hint `(lines X–Y of N — pass offset/limit …)` comes last. When the
first line of the requested range does not fit by itself, the answer is the
file's header and a line saying how long that line is, with none of it shown.
Notices longer than 2 KiB still push an answer past the limit, which then cuts
it at a line break and ends it with `... (output truncated)`.

`codegraph_export` is never cut, since it answers the whole graph: such a host
cuts a large export in the middle, and what it passes on is no longer valid
JSON. Read the graph with the CLI's
[`codegraph export`](cli.md#codegraph-export--whole-graph-export--centrality)
instead. For a model it does not know, Zuno 0.162.1 keeps only 12,000 bytes of
every tool answer; raise that for one tool with `output_token_limit` under
`[mcp_servers.codegraph.tools.<tool>]` in Zuno's configuration.

The CLI is not affected: `codegraph node`, `codegraph explore` and the prompt
hook keep 50,000 bytes of an answer before its closing note, read a file 2,000
lines at a time, and never read `CODEGRAPH_MCP_MAX_OUTPUT_BYTES`.

**`codegraph_search`** reads the query syntax of CLI `search`
([Search query syntax](cli.md#search-query-syntax)): its `kind:`, `lang:`,
`path:` and `name:` filters narrow the results before `limit` applies, so
`authenticate path:product/` at `limit` 1 answers with the best match under
`product/`, and `(`, `)`, `^`, `"`, `'`, `*` and `:` separate words, so a
pasted call such as `render(props)` finds `render`.

**`codegraph_explore`** is the primary entry point for agent queries. One call
returns the symbols relevant to a query, their verbatim source grouped by file,
plus the call/impact graph around them. Prefer it over individual `callers`/
`callees` chains when surveying an unfamiliar area.

`maxFiles` caps how many files an answer shows source from, between 1 and 20.
Its schema has no `default`: left out, it is sized to the project, 4 files
below 150 indexed files, 5 below 500 and 8 otherwise. The answer is also capped
in characters by project size, from 13,000 to 24,000, so a higher `maxFiles`
spreads that budget over more files rather than returning more text.

**A query that names one symbol.** A query that names one symbol and nothing
else but question words, such as `toValidURL`, `` `Engine.ServeHTTP` callers ``,
`who calls toValidURL()` or `what would break if BaseStorage changed`, gets that
symbol's own answer instead of the ranked one. The name needs one to three
definitions among the functions, methods, classes and other types, variables,
constants, fields and enum members, counting only hand-written definitions when
it has any and only non-test ones when it has any. A query that also names a
file or a line, names two symbols or carries other words keeps the ranked
answer, and so does a name with no definition or more than three. The answer
holds, for each definition:

- a line with its name, kind and location, and how many sites depend on it;
- its numbered source: all of it when it fits half of the answer's size cap, a
  definition of up to three lines with two lines either side, a long body cut
  with the `codegraph_explore` query that returns the rest, a class too long for
  it with its head and a list of its members;
- each line that depends on it, grouped as **Extended by**, **Implemented by**,
  **Overridden by**, **Instantiated by**, **Called by** and **Used by**, each as
  `` `symbol` — `file:line`: `the line` ``, the ones past the list's cap counted
  by file; a value that holds the definition (`var Query = queryBinding{}`)
  adds a line naming who uses that value, and a subclass or implementer names
  the members it also defines;
- where it is imported or re-exported;
- **In tests**: the sites in test code apart, each test by name with its lines,
  or, when no test names it, whether tests reach it through its callers;
- the references with its name that the resolver could not tie to any
  definition, found by the last part of the name they are written with;
- for a function or method, what it calls.

The lines come from the graph's edges. An edge without a line is placed by
finding the name in the code of the symbol it comes from, a file whose only edge
to the definition is an import is read for its uses, and a reference the
resolver left unresolved that is written with the definition's class or Go
package in front (`binding.Query`) is a use. A comment, docstring or string that
names the symbol is not. A line's text is quoted only from a file inside the
project that matches what the index holds: a file changed since it was indexed
is listed by its locations alone, and when the definition's own file changed,
the ranked answer answers. While auto-sync is recovering or disabled
([auto-sync health](#auto-sync-health)), the answer is refused whole, as the
graph answers are: when a file it checks changed or disappeared since its last
sync, it names those files instead. It checks a definition's file, the file of
each use it lists by relation, of each production use it lists for a value that
holds the definition, and of each unresolved reference it lists; the test
sites, imports and re-exports, callees, and the files a `+N more` line counts
are named but not checked, as in upstream's answer. The lists are halved until the answer fits the size
cap above. `CODEGRAPH_EXPLORE_ONE_SYMBOL=0` turns this answer off. The process
that answers reads it once when it starts (`codegraph explore`, `codegraph
serve`, the daemon), so a session the daemon answers follows the environment
the daemon was started with, which is the environment of the session that
started it.

When the query names two or more callables that a call chain of three or more
connects, the response opens with a **Flow** section: the longest chain among
them, one numbered line per symbol (`2. run (src/app.ts:3)`) and one `↓` line
per hop. At most one unnamed symbol may bridge two named ones. Each symbol
keeps every route to it that no other route beats, one that gets there in no
more hops, through as many named symbols, ending on no more unnamed ones, so a
longer route through a named symbol is kept beside a shorter one through an
unnamed symbol: where `entry` calls `mid1` and `mid2`, `mid1` calls `deep`, and
`deep` and `mid2` both call `leaf`, the Flow of `entry deep leaf` is `entry →
mid1 → deep → leaf`. Of two equally long routes the Flow takes the one through
more of the symbols the query names, and no route passes a symbol twice. The
query's names are read as explore reads them (**What explore gathers** below),
in any script, so a call chain named in Chinese (`入口 末端`) has a Flow too; the
search is the viewer's Flow search. A hop reads as its edge kind (`calls`,
`navigates`), or, for a synthesized hop, as `dynamic: <mechanism> @<wiring
site>`, and names the conditions its call runs under, read from the caller's
current source: `↓ calls (when !busy && ready)` lists the branches around the
call site up to the enclosing function, with the early exits before it negated.
Conditions are read for JavaScript, TypeScript, Swift, Python, Java, Kotlin,
C#, Go, C, C++ and Objective-C callers; a caller file that changed since it was
indexed, or one above 256 KiB, gets none rather than one read at a stale line.

A **Dynamic-dispatch links among your symbols** section follows the Flow, or
stands alone when there is none: one line per synthesized edge at a symbol the
query names, whether or not it names the other end, such as
`- Shape.area → Square.area   [dynamic: interface → impl @square.ts:4]`. It also
lists the links of a query that names one callable, or only non-callable
endpoints such as RTK thunks. Two same-name ends are each named by their owner
(`Owner.member` for a method). An edge with both ends on the Flow is left out,
and so is a line that reads like a Flow hop or a line already listed. At most
six lines are listed. Links into test, example, icon and translation files
through an end the query did not name go last; before them, links whose ends
the query names more precisely come first: a symbol a token picks out (at most
three definitions) before a candidate of an ambiguous name. Links of one rank
take turns by the named symbol they hang from, so one long fan-out cannot fill
the list, and the graph's edge order settles the rest, so a synced index and a
fresh one list the same lines.

A **Dynamic boundaries** section lists the sites in the bodies of the symbols
the query picks out whose call target is chosen at runtime (a computed member call, a
dynamic import, a `send`, reflective or `Proxy` dispatch, a string-keyed or
typed message dispatch, an Objective-C selector, Python's `getattr`): the
symbol, its file and line, the form and the site's source line, and, for a
site whose key the source spells, the candidates the key suggests. Each body
is read with its comments and string contents blanked, in its language's
forms, an ArkTS body as a TypeScript one; a file that changed since it was
indexed is not read.

Explicit source paths in the query are resolved before fuzzy search and pinned
to the front of the result. Quoted/backticked paths, `./`, and Windows
separators are normalized; exact matches precede segment-aligned suffix
matches. Extensionless kebab basenames are accepted only when they resolve to at
most three indexed files, so ordinary hyphenated prose remains prose. When a
path or basename matches several files and the query also names symbols in a
code shape (camelCase, PascalCase, snake_case, `$` or qualified), only the
matches defining one of them are pinned, and the summary names the files set
aside; a basename shared by more than three files resolves the same way when
the named symbols narrow it to three or fewer. The
resolver examines at most eight path spans, drops at most eight leading
segments, pins at most eight files (also bounded by `maxFiles`), and reports at
most four unresolved explicit paths. Resolved or clearly missing explicit paths
are removed from the normal query, preventing route parameters and basenames
from becoming noisy symbol seeds. Pinned files survive low-score filtering and
receive a protected source budget.

Line references on a path that resolved to exactly one file are kept as
anchors: `compiler.py:776`, `foo.ts:12-40`, `foo.ts#L88-L120`, and prose ranges
bound to the nearest such path (`compiler.py lines 900-1003`,
`L900-L1003 in compiler.py`, `lines 900 to 1003`). A bare number counts only
after `line`/`lines` or directly after the path, and numbers above 1,000,000
are ignored. A single-line anchor selects the innermost method, function, or
component enclosing it; a range, or a line no callable encloses (with 15 lines
either side), renders as that span. Those, and a qualified name
(`SQLCompiler.as_sql`, `Engine::ServeHTTP`) with at most three non-test
definitions, are **exact targets**: they lead the blast radius, their files rank
ahead of incidental files, and their clusters render first. An exact body is
returned whole when it fits the file's budget, and otherwise from its own head
plus windows on the anchored line and on its calls into the other symbols the
query names. The symbols around it join while they fit: the ones the query asked
for (named, entry points, the Flow's chain) before the rest, the chain's own
first, then by importance, a definition the query named ahead of a search match
of the same importance, then the shorter and the earlier. A named neighbour
that no longer fits beside it is listed in the file header instead.

Each file's source is held to a per-file ceiling of 1.5 × the tier's per-file
budget. A file the query names (by path, by an exact target, or by a symbol it
defines), or one holding a node of the Flow's chain, that this ceiling clipped
is rendered again into whatever budget the rest of the response left unspent,
so a question about one file can use the whole response while every other file
keeps exactly the section it was given.

**Windows that cut a body.** When a cluster is too long for the ceiling and
cannot be cut down to whole members, or an exact body is longer than its room,
it is sent as whole-line windows: from its head, and around its focus lines
when the head would miss them. A window that ends inside a definition says so
on the line after the last one it shows:

```text
… lines 156-210 of `build_report` elided — codegraph_explore `report_gen.py:156-210` returns them
```

The range runs from the first line left out to the end of the innermost
definition the window cut, or to the line before the next window. A line range
is a query explore renders as exactly that span, so the rest is one call away;
asking for the symbol by name again returns the same window. The note is paid
for by the window's own last lines, never its definition's first line, a focus
line, one of the window's first 12 lines or a line of a definition the window
shows whole, so the note never makes its window longer; the bytes it frees go to
gap names and to the files rendered after it, within the same per-file ceiling.
A window that cannot pay goes out without one; the `... (gap) ...` marker after
it still says lines were left out. Nor is a note written unless explore, sent
its follow-up, would read it back as this file and exactly this line range, with
no other word left over; such a window goes out as it was, with the bare marker.
That leaves out every path but the last in path order among paths that differ
only in case (the last answers them all), a root path under four characters (no shorter query
word is read as a path), a path opening with a quote or bracket explore strips
when what is left also names another file, and a path holding whitespace that
text output writes as it is, since explore splits a query there. A tab or a line
separator is written as an escape, which reads back.

**What explore gathers.** The entry points are the search's eight best matches
among functions, methods, classes and the other declaration kinds, variables
and constants included; imports, exports, files, properties and parameters
are not entry points. A long query, such as a pasted log the prompt hook
hands over, is searched by at most 128 terms, and at most 64 more from its
words shaped like a symbol name. Terms are counted as the full-text search
splits words, at whitespace and at `(`, `)`, `^`, `"`, `'`, `*`, `:` and
`::`, so a compact JSON paste without spaces is thousands of terms and
`Engine::ServeHTTP` is two. The query's distinct words come camelCase,
snake_case and qualified or dotted ones first, then the others in the order
they come, so its identifiers and its opening words are searched and a plain
word deep in it is not; the word that would pass a bound, such as a pasted
JSON blob, is searched by the terms that fit, in the order it holds them.
The index reads every term as a prefix, so a term of one letter or digit costs
the search a read of every indexed word that starts with it, and a number such
as `10.0,`, read as the phrase `10 0*`, costs as much. Explore leaves out
three kinds of term where a syntax character cut it off a longer word: a term
of one letter or digit (the `s` of `what's`, the `t` of `doesn't`, the `x` of
`{"x":1}`), a term of digits alone (the `10.0,` and `3}` of
`{"x":10.0,"retry":3}`, so a pasted list of points is searched by the question
around it), and the end of a contraction right after a `'` (`s`, `t`, `d`,
`m`, `ve`, `re` or `ll` in any case, such as the `ve` of `should've` and the
`ll` of `we'll`). Every other term is searched whole, so `Point.x`, `i18n.t`,
`a.b.c` and `x86_64` keep their parts, and a word that is one term, such as
`a`, `(x)`, `42` or `10.0,`, is searched as typed. A query that holds nothing
but such terms (`f(x)`, or a pasted list of points alone) is searched as typed
too, so it can still give the search up to 128 such prefixes. Beside a word
that keeps something to search, a word of nothing but such terms and the
characters around them (`12:5`, `127.0.0.1:8080`, `x:1`, `I'd`, `f(1)`) goes
whole rather than leave its `:`, `'` or `()` behind as a word of its own, so
`createSourceFile 12:5` is searched and ranked as `createSourceFile` and finds
its definitions first; a word that loses no term stays as typed (`->`). A
query within both bounds is searched as typed but for those terms, a word
holding a `"` included; past a bound the text is the words kept, each without
them. The query is parsed once, as typed: the filter words of the
[search query syntax](cli.md#search-query-syntax), `kind:`, `lang:`,
`language:`, `path:` and `name:`, hold none of the 128 or 64 terms and are
never cut, and no word of the text is read as a filter, past the bounds either
(a `path:` inside a quoted log message stays text). `lang:`, `path:` and
`name:` narrow the entry points wherever they stand, after a long paste too. A
`kind:` or `lang:` value that names no kind or language is text, as in search:
`lang:ts` is searched as the words `lang` and `ts`, and `lang:x` as `lang`, so
it adds the symbols those words match to the entry points instead of narrowing
them. A `kind:` filter does not narrow them either, unlike in search: it adds
its kind to the kinds explore and `codegraph context` take entry points from.
From the entry points explore walks the graph
the way upstream's `findRelevantContext` does: the type hierarchy of a class,
interface, struct, union, trait or protocol entry point (its supertypes and its
subtypes, each direction walked to the end, then the hierarchies of the types
that brings in), adding at most a quarter of the 200-node budget and only the
edges between nodes it keeps; then three hops in both directions from each
entry point, which shares the 200-node budget evenly with the others, keeping at most 40 nodes from one file
and 30 from test and other non-production files unless the query mentions
tests or specs, and then the edges among what was kept. The entry
points' callers and callees in the files already gathered join, and so does
every definition a query token names: a camelCase, PascalCase, snake_case or
qualified token always, a bare lowercase word only where another query token
is defined in the same file, so an ordinary English word in a question does not
seed its namesake. A token is a name in any script, or names joined by `.` or
`::`, of at least three characters, or two in Han, kana or Hangul (`入口`,
`로그인`); a word is cut where Han, kana or Hangul meets another script, so
`NavMeshAgent类型` names `NavMeshAgent` and `类型`. A word holding a single colon
(`Account:deposit`, `pkg.mod:main`, `localhost:8080`) is searched but names no
symbol, though the lookup a named
token goes through reads a single colon as a scope, as the **Which definitions a
written name selects** paragraph under `codegraph_node` below describes.

**How explore orders the files.** Each file scores by how its symbols reached
the subgraph (named by the query, an entry point, one edge from one, or
around them), weighted by kind: a function or class outweighs a field, and a
variable or constant nothing uses counts as a name collision. A `references`
edge between two type declarations, such as a Go alias and the struct it
names, is not that one edge in either direction. Generated files,
declaration-only shims and test, example, icon and translation files are
damped, and the test, example, icon and translation files leave the ranking
unless the query is about tests. Tests and examples are the engine's wide
reading of a path, the one the gather caps them by: any ecosystem's test file
names and folders (`FooTest.cpp`, `foo_unittest.cc`, `e2e/`, `__mocks__/`, a
Gradle `foo-test/` module, a Kotlin `jvmTest/` source set) and the
`examples/`, `samples/`, `fixtures/`, `benchmarks/`, `demos/` and
`integration/` folders above a path's first `src/`; explore's ranking also
treats a singular `__test__/` folder as a test folder. Icon and translation
files have `icon`, `icons` or `i18n` as a whole word in their path, so
`lexicon.ts` is none. A floor
relative to the best file's score drops the weak files, and backfills to three
when it leaves fewer. Graph relevance is a random walk with restart from the
entry points over the subgraph's call, reference, type and import edges,
except the `references` edges of a C, C++ or Objective-C type declaration (to
a member's type, or what an alias names); a file stays when it holds a meaningful share of the top file's walk mass,
holds an entry point, is one of the one or two most central files that match
a query word, or matches two query words. A named callable's signature type
is added when its file has next to no walk mass and matches fewer than two
query words. Files named by path come first, then files defining a symbol the
query named, then entry or central files that two query words corroborate,
then the rest by walk mass. `CODEGRAPH_RANK_NO_MULTITERM=1` turns the
corroboration tier off. The summary line counts the files whose source the
response shows and their listed symbols.

**The Flow's chain in the source.** A symbol the query named ranks its cluster
above the gathered context around it, even when the gather missed its
definition. A cluster holding a node of the Flow's chain ranks after exact
targets and before the rest, its members are kept ahead of incidental ones,
and a window of it reaches the line where it calls the next hop; a chain
method longer than 200 lines renders as its signature head and a window on
that call. The one or two most central files come back whole up to 280 lines,
the others up to 220.

**Skeletons.** When the Flow has a chain, a file that holds no node of it and
is one of several interchangeable implementations (a type in it implements or
extends a supertype that at least three types do) renders symbol by symbol,
and so does a file the chain runs through once its chain and uniquely named
bodies overrun its ceiling while it also holds a uniquely named method off the
chain. A file holding a callable the query names uniquely (at most three
definitions) is spared and renders as usual, unless it defines such a
supertype itself, as a base class with its subclasses does. In this view every
symbol is its signature line except the bodies the question is about, within
the per-file ceiling: exact targets and named chain steps first, windowed
rather than dropped when too long, then the chain's other steps, uniquely
named methods, and in a supertype's own file the methods the query names. The
header ends with `· skeleton (signatures only — codegraph_explore a name for
its full body; do NOT Read)` when no body is kept, else with `· focused (the
methods you named in full, the rest as signatures — codegraph_explore a
signature by name for its body; do NOT Read)`. A windowed body names each hole
with the same ``… lines X-Y of `name` elided`` note, or with a bare
`... (gap) ...` where that note's follow-up would not read back, and signatures
past a cap end in `… +N more (signatures elided)`. `CODEGRAPH_ADAPTIVE_EXPLORE=0`
(or `false`) turns the view off.

Explore also resolves prose and camelCase query segments against indexed symbol
names, then merges the resulting callable, Variable, and Constant names as
dampened exact seeds. This recovers names such as `feedAtBottom` from "feed
bottom" while keeping ordinary `codegraph_search` on its fast SQL/FTS path.

The blast-radius block that `explore` prints reports **measured** test coverage.
When no test file calls a root directly, codegraph walks UP the caller graph
before saying anything — up to 3 hops (direct callers are hop 1), bounded by 64
caller lookups per root. The three outcomes, verbatim:

| Outcome                                | Suffix                                  |
| -------------------------------------- | --------------------------------------- |
| A test was reached through callers     | ``; tested via callers: `f1`, `f2` +N`` |
| Nothing found, budget survived         | `; no tests found within 3 caller hops` |
| Nothing found, lookup budget exhausted | `; no test calls this directly`         |

At most two test file names are shown; the `+N` tail counts the rest. The
traversal frontier itself is uncapped, so the display cap never hides a hop.
Neither not-found form carries a warning glyph any more: the note states what was
searched instead of implying the symbol is untested, which for anything reached
through a helper it usually was not.

Both the direct callers and the note's further callers are told apart one by
one, not by file. A caller is a test when its path is a test or example by the
engine's wide reading (above; a `__test__/` folder, which only explore's
ranking adds, does not count), when its qualified name has a test
scope (`tests`, `spec`, `testing`), or, in Rust, when it sits in a module
declared under `#[cfg(test)]`, or `#[cfg(all(…))]` with `test` among its
conditions. Such a module is either inline (`#[cfg(test)] mod tests { … }`) or
a module file, such as a `src/store/tests.rs` or `src/store/tests/mod.rs`, that
its parent (`src/store.rs`, `src/store/mod.rs` or a crate root in `src/store/`)
declares at its top level under that `cfg`; a file such a module declares
plainly is a test too, at most four parents up. `not(test)` is no test, a
`#[path]` declaration or one inside an inline block is not followed, and only a
file name Rust can declare is a module, so `odd(name.rs` is none and
`mod r#type;` loads `type.rs`. The Rust reading reads a file of at most 256 KiB
that lies inside the project and matches the index, each file once per call,
and parses it only when a test `cfg` in it could change the answer: a caller on
a line up to the file's first such attribute is in no test module, and a parent
that spells the module's name only before it declares it under none. The
files the direct callers need parsed, and those of each further hop, are parsed
side by side on up to four threads. A file edited since the last sync, one a
link takes outside the project, or a larger one is judged by its path and
qualified name alone. A file holding both
production code and a `#[cfg(test)]` module can be listed among the callers
and among the tests.

**`codegraph_node`** accepts a symbol name, qualified name, exact node ID (for
example, `node.id` from CLI `codegraph search --json`), or a file path. `file`
and `line` can pin an overloaded symbol to one definition. When given a file
path without a symbol it returns the file's source with line numbers, which is a
more accurate alternative to a plain `Read` tool call. Its trail tags a
synthesized hop with the Flow's wording: `exportReport (src/pdf-exporter.ts:5)
[dynamic: interface → impl @src/pdf-exporter.ts:5]`. The trail's `Calls →`
names each callee at its declaration line; its `Called by ←` names each caller
once, at the lines its calls sit on, at most three then `+N more`
(`busy (src/busy.ts:4, 5, 6, +27 more)`), and a symbol that calls itself once,
under `Called by ←` only (`factorial (src/math.ts:2, calls itself)`). A caller
whose edges carry no line reads at its declaration. The file view of a test file
says so after the path in its header
(`**src/app.test.ts** · test file — …`), by the predicate
`codegraph files --json` reports as `isTest`
([`cli.md`](cli.md#codegraph-files--list-indexed-files)).

**A name with several definitions.** `codegraph_node` on a name that more than
one definition has (overloads, or same-named methods of different types)
answers with all of them. With `includeCode`, it renders up to 16 full bodies
within four fifths of the answer limit, 36,000 bytes over MCP by default and
40,000 in the CLI, in index order; then each language that has no body yet
gets its first hand-written definition rendered too, while the whole answer
stays within the limit. `Returning N in full; M more listed below`
counts what it rendered. The rest are listed by location under **Other
definitions**, at most 20 lines, and so is the answer without `includeCode`
once a name has more than 20 definitions. A capped list's lines go first to
the first definition of each language, then to the first of each top-level
folder within a language, and keep index order; a last line names what it
left out by language and folder, largest first (`- … +365 more: 365
typescript in aaa_client/`), and the answer says how to get the others: pin
one with `file` or `line`, or find a folder's with `codegraph_search` and
`path:`. Generated files stay behind every hand-written definition. A name
whose definitions fit every cap reads as it always did, with each
definition's node id after its title and its list line
([below](#node-ids-and-viewer-links)). Upstream caps the whole answer at 15,000
characters; Rust's MCP answers keep 45,000 bytes.

File mode also accepts pasted editor/GitHub locations: `src/app.ts:42`,
`src/app.ts:42-80`, `src/app.ts#L42`, and `src/app.ts#L42-L80` (the final `L` is
optional). Resolution tries the literal indexed filename first; only a literal
miss may strip a valid positive selector. A single line supplies the default
`offset`; a closed range supplies the default inclusive `limit`. Explicit MCP
`offset` and `limit` fields override the suffix independently, so
`{"file":"src/app.ts:42-80","offset":5,"limit":2}` reads lines 5–6. Invalid,
zero, reversed, overflowing, and ambiguous Windows-drive spellings stay literal.

**`codegraph_callers`**, **`codegraph_callees`**, and **`codegraph_impact`** do
not silently merge unrelated same-named definitions. Results are grouped by
`(filePath, qualifiedName)`; same-definition overloads stay together, while two
apps that each define `handle` get separate sections/blast radii. Pass `file`
with an exact project-relative path or suffix to select one definition. A
non-matching filter is disclosed and falls back to all definitions instead of
returning a misleading empty result. Caller/callee limits apply per definition;
when a cap hides rows, the response reports `Showing N of M` and tells the host
to widen `limit` (up to 100).

Each caller is one row, at the lines its calls of the symbol sit on, ascending
and once each, the first ten then `+N more`: `- build (method) -
src/report.ts:9, 10`. These are the lines to edit when the symbol changes. A
caller whose edges carry no line reads at its declaration. A callee reads at
its own declaration line, where a call leads. A symbol that calls itself is
listed among its own callers and callees, marked `— calls itself`
(`- factorial (function) - src/math.ts:2 — calls itself`).

**Which definitions a written name selects.** `codegraph_node`,
`codegraph_callers`, `codegraph_callees`, `codegraph_impact`, explore's named
symbols, exact targets and Flow, and the CLI's `callers`, `callees` and `impact`
read a qualified name through one matcher. A bare name, one with no `::`, `.`,
`/` or single colon, is matched by its name alone, from one of two candidate
lists: `codegraph_node` and explore's named symbols and Flow take every
definition of that name (`codegraph_node` falls back to the search's top hit
when no definition has it), while `codegraph_callers`, `codegraph_callees`,
`codegraph_impact` and the CLI take the search's top 50 hits and keep those of
that name (the CLI also keeps a few name endings, see [Symbol lookup
failures](cli.md#symbol-lookup-failures-and---strict)), so a name defined more
than 50 times is answered from the definitions the search ranks first. A
qualified name (`Format.Price`, `Format::Price`, `stage_apply::run`,
`Billing\Format::price`) must end a definition's qualified name on a scope
boundary, with `::`, `.`, `/` and `\` read as one separator and an Erlang arity
compared on its own: `Format.Price` selects `Format::Price` and never
`LegacyFormat::Price`. A name holding a single colon, one that is not half of a
`::`, is matched as written first, so a name that holds such a colon itself
selects its definition: an Objective-C selector (`initWithFrame:style:`,
`View.initWithFrame:style:`), a TypeScript event key (`user:created`), or a Kong
admin route by its qualified name
(`api_routes./upstreams/:upstreams/targets/:targets::PATCH`). When the name as
written selects nothing, each single colon reads as `::` in every language,
under the same rules: `Account:deposit` selects `Account::deposit` and never
`OldAccount::deposit`, a Python entry point `pkg.mod:main` or
`http.client:HTTPResponse` the function or class of that module,
`utils:formatDate` the function of `src/utils.ts`, and an Erlang
`my_server:start` or `my_server:start/0` selects `my_server::start/0`. The name
as written is tried against every language's definitions at once, so a node
named exactly so in any language, such as the TypeScript key `user:created`,
keeps the colon reading from running. Explore's named symbols and Flow take a
query's words only when they are names joined by `.` or `::`, so a word
holding a single colon names no symbol there. As written, a node whose qualified
name is the whole name is selected too, beside the matcher's selection, though
its name is not the last part: an Express route
`examples/auth/index.js::GET:/login` (named `GET /login`), a Go route
`http/triv.go::route:/flags`, a file by its path. In Rust, Python, Go, Lua and
Luau, whose modules live in paths, the leading qualifiers may name the
definition's folders or file instead (`format.price`, `app.models.Model.save`,
`kong.request.get_raw_path` for `_REQUEST::get_raw_path`, which
`function _REQUEST.get_raw_path()` defines in `kong/pdk/request.lua`, or
`net.http.fetch` for `M::fetch` in `src/net/http.luau`), and a function outside
any type is named by its file or folder in every language (`utils.formatDate`);
elsewhere a file named for one type does not stand for another type it holds,
and a file name written with its extension does not name the members of the type
it holds, so in gson `JsonPrimitive.java:getAsBigInteger` and
`JsonPrimitive.java.getAsBigInteger` select nothing: write
`JsonPrimitive:getAsBigInteger` or `JsonPrimitive.getAsBigInteger`. A Go name
may lead with its package: `uyuni.Discovery.refresh` is method `refresh` of type
`Discovery` in package `uyuni`, and a module's root package, which has no folder
of its own, is the one its files' `package` clause declares
(`gin.Context.Next`). The clause is read from the first 8 KiB of a Go file, only
where it decides the match, and only when the file is inside the project through
its links and proven the same as the index holds; any other file is judged by
its path. A qualified name, or one holding a single colon, is looked up among
the search's top 50 hits and, when none of them matches, among every definition
named like its last part, so a definition the search ranks below that cut
(`binding.Default`) is still found. As written, that last part keeps its single
colons (a selector's whole name); read with `::`, it is the part after the last
colon, so in Kong `Schema:validate`, `schema.Schema:validate` and
`db.schema.Schema:validate` select `Schema::validate`, which the search ranks
below its top 50. In `codegraph_callers`, `codegraph_callees`,
`codegraph_impact`, explore and the CLI, a lower-case dotted name that Nix nodes
answer (`launchd.user.agents`) names the option: the `options.<path>`
declaration, the node of that name and at most 12 write sites that extend the
path, at most ten Nix nodes in all.

**`codegraph_impact`** returns the transitive incoming dependency set — every
symbol that would break if the queried symbol changed. Use it before a refactor
to understand the blast radius instead of walking callers manually.

The walk from each declaration stops at a safety budget of 10,000 symbols and
50,000 edges, which is not configurable. Only a new symbol or a newly recorded
edge spends it; re-expanding a symbol from a nearer depth is free, and
`contains` edges into a dependent never take a slot. Each read is ordered by
edge kind, dependent, line and column before it spends the budget, so the same
graph is always cut the same way, and dependents are listed in that order.
Same-file overloads are one definition with a walk from each of them, and their
merged answer is held to the same 10,000 symbols and 50,000 distinct edges
(source, target and kind): once it holds that many, a later walk's new symbols
and edges are left out and the answer is cut. A cut answer says
`affects N symbols (truncated at safety limit)` in its heading and adds a line
saying the result was truncated and to narrow it with `file` or a smaller
`depth`.

**`codegraph_check`** returns cycles as ordered lists of file paths. It's
additive: most projects have zero cycles; run it after a large dependency
restructuring to confirm no new cycles were introduced.

**`codegraph_status`** appends a `Pending sync` section when the current source
scope differs from the persisted file inventory. It sees committed-but-unindexed
work as well as working-tree and non-Git changes, applies the same project scope
and content-hash gates as whole-tree sync, and lists each added/modified/removed
path. The check is read-only and holds the engine's existing shared index lease.
In a git work tree it takes the same git fast path as `codegraph status`, and it
falls back to the full inventory under the same conditions.

Between `**Backend:**` and `**Journal mode:**`, `codegraph_status` names the
engine that built the index and the one answering, as upstream does since
737ee961:

```text
**Index built with:** CodeGraph v<version> (extraction <n>)
**Running CodeGraph:** v<version> (extraction <n>)
**Re-index recommended:** no
```

The first line reads `an earlier CodeGraph version (extraction <n>)` for an
index that records no CodeGraph version. The third is `codegraph status
--json`'s `index.reindexRecommended`, and it reads `no` for every index the tool
answers from: the read gate admits only an index the running extraction version
built. For the session's own project, and for any project in a session without
a daemon (Direct mode, `CODEGRAPH_NO_DAEMON=1`), an older index is upgraded
before it is read or refused with
``run `codegraph sync` to rebuild the index with the running CodeGraph version``,
or with ``run `codegraph init` to rebuild it`` while it still carries the uninit
tombstone ([extraction-version upgrades](cli.md#extraction-version-upgrades)).
In the default daemon mode, a `projectPath` naming an older index that the
project's daemon does not upgrade (one that still carries the uninit tombstone,
or one an older version left mid-build) is answered with
`Failed to prepare live synchronization for <project>: <reason>`, the project's
daemon not being reachable, since no daemon starts on such an index; that
answer predates these lines and is unchanged. No answer opens with upstream's
one-time warning about an older index.

A row under `### Languages:` gains `(N with symbols)` when not every file of the
language yielded a symbol, and a `**No symbols from:**` line names the languages
none of whose files did, with the exceptions `codegraph status` makes
([files missing their symbols](cli.md#codegraph-status--files-missing-their-symbols)):

```text
- lua: 1 (0 with symbols)
- typescript: 1

**No symbols from:** lua — those files are indexed, but nothing in them can be searched or traced; Read them directly.
```

After the pending changes, it gives the warnings `codegraph status` gives for
files whose symbols are missing, each line starting with `⚠`: rows that need
a re-index, files whose parse failed, and files the index could not read
([source files the index cannot read](cli.md#source-files-the-index-cannot-read)).
Each line is absent when it would name no file.

**`codegraph_export`** dumps the complete graph as NetworkX node-link JSON.
Useful for external visualization tools, custom analysis scripts, or feeding an
LLM a high-level structural summary of the entire codebase.

**`codegraph_files`** lists in the `format` asked for: `tree` (the default),
`flat`, `grouped` (by language) or `package`, which groups the files by the
nearest `package.json` or `composer.json` above each one that names a package,
read from disk when asked, exactly as
[`codegraph files --format package`](cli.md#files-by-package) reads them. Its
headings follow `grouped`: `## Files by Package (3 files, 2 packages)`, then
`### @acme/api in apps/api (1 file)` for each package and
`### no owning package (1 file)` last. An absent, `null` or empty `format` is
the tree. Any value other than those and the four names, a value that is not
a string included, is an `isError` result naming the formats it allows:
`Error: Unknown format "bogus": use one of tree, flat, grouped, package.`

### Node ids and viewer links

When two symbols share a name, an answer names each one's node id, the value
`codegraph_node` takes as `symbol` to answer for that one node. The id comes
last on the line, after `· id:`:

- `codegraph_search`: a result's title, `### run (function) · id: function:9f…`;
- `codegraph_callers` and `codegraph_callees`: an entry,
  `- main (function) - src/main.ts:3 · id: function:4c…`;
- `codegraph_node`: a section's title, `## run (function) · id: function:9f…`,
  each line of a multi-definition list, and in file mode each line of the
  symbol map;
- `codegraph_impact`: an entry, written `run:1 (id: function:9f…)`.

A list's last line (`- … +N more: …`), a `**Location:**` line, the group
headers of a callers, callees or impact answer about several definitions, the
trail, a container's member list and every `codegraph_explore` answer name no
id. An id that holds a stored path, as a file node's `file:<path>` does, is
written escaped as text output writes a path. An id written with an escape
does not read back as an exact id: `codegraph_node` then looks the text up as
a name, as it does any value that is not a stored id, and answers not found
unless a name matches it. Ask for such a node by its name or with `file`.

`CODEGRAPH_MCP_NODE_IDS` says which lines name their id:

- `ambiguous`, the default: a line whose name the same answer shows for another
  symbol too, or whose name more than one symbol of the index carries. File,
  import and parameter nodes do not count toward the index's number: a file
  node is named by its file, whose path the line shows already; an import node
  by what it imports, once per importing file; a parameter by a local name such
  as `path`. A function and an import of the same name in one answer both name
  their ids, while the function shown alone names none. An answer asks the
  index about every name it does not already show for two symbols in one
  batched read.
- `off`: no line.
- `all`: every line of the list above.

Any other value, upper case included, is reported once on stderr and
`ambiguous` applies.

`CODEGRAPH_UI_BASE_URL` names a running viewer of the project
([`codegraph ui`](ui.md#links-from-mcp-answers)). With it set, an answer about
the session's default project ends each search result's title, callers and
callees entry, node section title and multi-definition list line with
` · view: <base>#/s/<id>?hl=<line>`, after the id when the line names one.
Each part of the id between its `/` is encoded as `encodeURIComponent` encodes
it, as the viewer's own links are, so `function:9f…` reads `function%3A9f…`; a
node without a line gets no `?hl=`. An answer is about the default project
when the call names no `projectPath`, or its `projectPath` resolved to the
default project's directory; a server started with `--path` answers about no
other project. Impact entries, symbol maps and explore answers carry no link.
The address starts with `http://` or `https://`, names a host and may give a
port and a path, and a `/` is added when it does not end with one. An address
with a user name, a query, a fragment, a space or a control character, or any
other value, is reported once on stderr and nothing links. A link carries no
token.

Both variables are read like `CODEGRAPH_MCP_MAX_OUTPUT_BYTES`
([above](#tool-usage-notes)), by the process that gives the answer, the first
time it answers a tool call: a session served in its own process reads its
own environment; the shared daemon reads the environment of the session that
started it, holds those values for every session it serves until it exits,
and reports a bad one in `.codegraph/daemon.log`; a session proxied to a
running daemon passes the daemon's answers on as they are. The CLI never reads
them: `codegraph node`, `codegraph explore`, `codegraph search` and the other
commands name no id and no link. Upstream's answers name neither
([`KNOWN_DIFFS.md`](upstream-sync/KNOWN_DIFFS.md#node-ids)).

---

## Error Channels

Three error channels:

- **Unknown tool name, or `arguments` that is not an object** — JSON-RPC error
  `-32602` (invalid params); no tool runs.
- **Missing or invalid required argument** — tool result with
  `{content: ..., isError: true}` and `Error: <message>` body.
- **A project whose index cannot be opened** — the same `isError` tool result,
  `Failed to open project at <path>: <reason>`. An index a newer CodeGraph wrote
  is one: the reason names both schema versions and nothing in the index changes
  ([`cli.md`](cli.md#an-index-a-newer-codegraph-wrote)). When SQLite itself
  failed with one of the result codes an open meets in practice (busy, no
  permission, read-only, I/O error, damaged, disk full, cannot open, not a
  database), the next line names the code and what to check, the line the CLI
  prints on stderr
  ([`troubleshooting.md`](troubleshooting.md#sqlite-cannot-open-the-index)).
  When that line names files to remove (a damaged database, or a file that is
  not a database), the answer goes on with
  `Removing those files is the user's decision: do not run that command yourself.`,
  which the CLI does not print. The answer ends with
  `Retry the call once; if it fails again, stop using CodeGraph for this and tell the user the message above.`
  An I/O error on an index Windows and WSL share gets the WSL guidance instead,
  without the retry sentence. A call with `projectPath` first prepares the
  project's live synchronization ([Daemon & live watch](#daemon--live-watch)),
  and a daemon refuses to start on an index it cannot open. When that
  preparation fails, the index is opened read-only once, without waiting for a
  process that is writing it. If that open fails with one of the SQLite codes
  above, or with the I/O error of an index Windows and WSL share, the call gets
  this same answer. Otherwise (the index opens, a writer holds it, or the open
  fails some other way) the call keeps
  `Failed to prepare live synchronization for <project>: <reason>`.

A `tools/call` passes its arguments as an object. A missing `arguments`, `null`
and `{}` mean no arguments, and so does `""`, which some clients send for none:
that call gets the answer of the same call without `arguments`. Every other
value gets `-32602` with the message `tools/call arguments must be an object`:
a non-empty string, a number, a boolean or an array, `0` and `false` included.
The arguments are checked before the tool is looked up, so a call that names an
unknown tool with such arguments gets this error too. Every stdio session, one
launched at `$HOME` included, and the Streamable HTTP server answer the same
way.

A file whose source is not served because it lies outside the project root is
not an error: the view says so in an ordinary result
([Source outside the project root](#source-outside-the-project-root)).

A `projectPath` in a [sensitive folder](#sensitive-folders) is refused with the
same `isError` result, `Error: Refusing to operate on …`, before any index is
opened.

A tool whose handler panics answers that call with the same `isError` result,
`Error: tool handler panicked`, and the session answers the next call as usual.
Every stdio session, one launched at `$HOME` included, and the Streamable HTTP
server answer this way.

---

## Daemon & live watch

When the project is indexed (`.codegraph/` exists), `serve --mcp` does not run
inline. Instead it spawns — or proxies to — a single shared detached daemon
process per project. Multiple agent clients (e.g. Claude Code + Cursor open
simultaneously) all attach to the same daemon, so the index is loaded and
maintained once.

A session that attaches to a running daemon is a proxy, and it answers as a
direct server would. It answers `initialize` itself, at once, with the
`protocolVersion` the direct server negotiates (the requested version when it
has an `initialize` handshake, 2024-11-05 for 2026-07-28 or an unknown one), and
also forwards it to prime the daemon. A `tools/list` after that `initialize`
that names no protocol version in its `_meta` is answered by the proxy too. A
2026-07-28 session opens with `server/discover` instead and names its version
in every request's `_meta`; the proxy forwards its `tools/list`, like every
other request, and the daemon's handler answers it with
`resultType: "complete"`.

A session attaches only to a daemon it can prove: one that runs as the same
operating-system user, read from the connection's peer credentials (the pipe's
owner on Windows), and whose hello names this project's identity. A daemon of
the session's own version whose hello names no project predates that check and
counts as an older release. Only a stdio session that finds such a daemon
already running for the project it resolved at startup replaces it; an explicit
`projectPath` call leaves it running (see below). On Windows a daemon of
v0.56.2 or earlier that runs elevated leaves its pipe to the Administrators
group, so until that daemon exits a session cannot prove it: the session does
not replace it and serves in-process, as below. A daemon in
turn serves only clients of its own user. When the process at the project's
rendezvous is not proven, the session sends it nothing, leaves the rendezvous
and its record in place, neither polls it nor starts a daemon to compete for
it, and serves in-process. stderr says so:
`[CodeGraph MCP] The process at this project's daemon rendezvous is not proven to run as this user for this project; serving in-process.`
If the project's writer slot is free, no process of this user is writing the
index, so the session takes the slot and runs the watcher and catch-up itself.
If the slot is taken, most likely by this user's own daemon, the session serves
reads without auto-sync and says so on stderr
(`Serving reads in-process without auto-sync: …`). A cold-start session decides
the same way the first time its lease connection meets an unproven rendezvous,
trying the writer slot up to three times on its retry backoff, since the
daemon it just started holds the slot until its bind fails. The checks are in
[`architecture.md`](architecture.md#daemon-and-watch-lifecycle).

The daemon runs a file watcher (`codegraph-watch`) that live-reindexes changed
files. Events are debounced (default ~2 s; tunable via
`CODEGRAPH_WATCH_DEBOUNCE_MS`) so a burst of saves triggers one incremental
rebuild rather than many; a save of one or two files waits only a 300 ms quiet
window, or the debounce when that is shorter. A burst of more than 500 paths, or any sign that the
OS dropped events, runs one full project reconcile instead (see
[`cli.md`](cli.md#live-file-watch)). The watcher is auto-disabled on WSL2 `/mnt/` drives
where recursive watch is too slow; set `CODEGRAPH_FORCE_WATCH=1` to override.
The selected index root's `config.toml` and `codegraph.json`, the project root
`.gitignore`, and `.git/info/exclude` are live control files: their events bypass ordinary
include/exclude filtering, reload the running scope, reconcile OS watch targets,
and trigger one full scan that supersedes queued path deltas. Invalid TOML keeps
the last valid scope and is reported; malformed JSON keeps the existing tolerant
empty-override semantics. Every later incremental sync re-checks the current
scope, preventing stale events from re-admitting excluded files.
Ranking-only `deprioritize` rules are loaded separately from watcher scope.
Each request-scoped engine loads the addressed project's JSON rules followed by
its authoritative TOML rules, so a long-lived stdio or HTTP process observes
edits on its next search/explore request without changing the graph.

Project configuration and index state are read only from regular files
([`cli.md`](cli.md#files-codegraph-reads-from-the-project-and-index-directory)).
A project file that resolves to a device or a FIFO, the server's own standard
input included, is refused without being opened, so a stdio server never reads
its protocol input through a project file.

Exactly one process owns background writes for each indexed project. Besides the
short-lived `index.lock` leases taken by individual mutations, the daemon holds an
OS kernel exclusive lock on `.codegraph/writer.pid` for its whole watcher/catch-up
lifetime. The file's JSON is diagnostic; process death releases the kernel lock
without trusting PID reuse or deleting/recreating the authority path. On a cold
daemon start, the foreground stdio process answers the first handshake directly
but starts no second watcher. It then retains a passive connection to the daemon
it started, so the daemon keeps live sync running for as long as the session is
open instead of idle-exiting under it; if that connection is lost, the session
starts or re-attaches a daemon with backoff (`CODEGRAPH_DAEMON_RETRY_MS`, see
[`cli.md`](cli.md#detached-daemon-lifecycle)). A daemon left running by an older
release is drained and replaced by one from the session's own install; a newer or
unresponsive one is left alone, and the session then serves reads without
auto-sync and says so on stderr. When `CODEGRAPH_NO_DAEMON=1` is used, the foreground
process owns this writer lock; a second direct server for the same project exits
with actionable guidance. Read-only/no-default sessions take no writer lock.
When the resolved root is one no index may be built in, the server first
disables the daemon, the file watcher, AND catch-up sync — not just the watcher.
Those roots are exactly `$HOME` or the filesystem root (`/`), a folder above
`$HOME` (`/home`, `/Users`, `C:\Users`), a Windows drive root as WSL mounts it
(exactly `/mnt/<letter>`), and every [sensitive folder](#sensitive-folders).
The common case is an IDE or agent (e.g. Kiro) that launches
`codegraph serve --mcp` with no `--path` and its CWD is the home directory;
without the guard, the server would spawn a daemon that indexes the entire home
tree and peg a CPU at 99%. In this initial safe mode the server still answers the
handshake, but it will not start background services against such a root,
attach to a daemon already running for it, or take its writer slot. The session
adopts the indexed project its client names: the workspace in its `initialize`
(`rootUri`, `rootPath` or `workspaceFolders[0].uri`) or, if the client
advertises MCP roots support, the first indexed root of its answer to the
`roots/list` the server sends ([Project resolution](#project-resolution)). The
server then starts or attaches to that root's shared project daemon and proxies
the rest of the stdio session to it. With `CODEGRAPH_NO_DAEMON=1`, or when it
cannot attach to that daemon, it serves the adopted project's index in this
process instead, without live sync. Either way the session goes on serving: the
server that takes it over reads the client's `initialize` and
`notifications/initialized` first, and its reply to that `initialize` is
dropped, so the client gets one answer. That lets a single global config
recover the real project even when the launch CWD was home, without hardcoding
`--path`. An `initialize` is answered with the
protocol version a direct session would negotiate. A client on MCP 2026-07-28
opens with `server/discover` instead and names its protocol version in each
request's `_meta`; such a session is answered throughout by the handler a direct
session uses, still with no background services for the broad root. That
lifecycle has no roots, so the session never adopts the client's workspace: its
tools list `projectPath` as required, and a call that passes one still gets that
project's shared daemon and watcher (see below). `CODEGRAPH_FORCE_WATCH` does **not**
override this guard (it only overrides the WSL2 `/mnt/` disable). A real project
nested under `$HOME` outside the sensitive folders (e.g. `~/projects/myapp`) is
unaffected and gets the full daemon, watcher, and catch-up. To guarantee
per-project services for clients that
do not support roots, pin the root via `--path <project>` in the client's MCP
config args (e.g. a workspace-level `.kiro/settings/mcp.json`), or open the
project folder as the working directory.

For a normal unindexed workspace container, stdio startup has one additional
safe path before entering no-default mode: if the launch directory has a
workspace manifest or `.git`, CodeGraph scans downward to depth 4, inspects at
most 64 indexed candidates and 10,000 directory entries in all (with a 500 ms
backstop for slow filesystems), skips dot/heavy/build/vendor/venv/cache/temp
directories, and stops below an indexed child. Exactly one candidate is adopted
and gets the full daemon/watcher/catch-up lifecycle. Zero or multiple candidates
are never guessed, and a scan that stops at its entry budget or backstop adopts
nothing, because it cannot know the candidate it found is the only one. This
scan is forbidden at `$HOME` and filesystem roots. `serve --mcp` runs it once
before it chooses direct or daemon mode, and the MCP server runs its own on the
first `tools/list` or tool call rather than before answering `initialize`, so a
large launch directory delays the handshake by at most the backstop.

Multiple indexed children do not need duplicate MCP registrations on a server
started without `--path`; one started with it answers only for its project and
refuses any other `projectPath` before anything below runs
([A server started with `--path`](#a-server-started-with---path)). On the first
tool call that supplies an explicit `projectPath`, CodeGraph starts or attaches
that **existing** project's shared daemon, retains one connection for the MCP
session, and waits for a whole-project catch-up before executing the tool. Later
saves are handled by that daemon's single watcher. A second MCP session reuses
the same daemon; closing either session drops only its retained connection, so
the other keeps live sync active. Each session retains at most 32 explicit
projects. A retained service is re-checked on every call: if its daemon has
exited, or the project's index was removed or re-created since the service
attached, the stale connection is released and the next call attaches and
catches up again instead of answering without live synchronization. When the
rendezvous of an explicit project is not proven (see above), its calls are
answered directly without live services for the rest of the session (on
Streamable HTTP, until the server exits), and no daemon is started or attached
for that project again in the meantime. When an explicit project's daemon is
another build (another version or protocol, or the server's own version with a
hello that names no project), it is neither attached nor replaced: until that
daemon exits, every call with that `projectPath` returns the `isError` result
`Failed to prepare live synchronization for <project>: shared daemon at <rendezvous> has an incompatible version/protocol: <hello>`
instead of its answer. This never
creates an index, selects a default, or eagerly watches all discovered
children. `CODEGRAPH_NO_DAEMON=1` explicitly opts out of this lazy daemon-backed
lifecycle; `--no-watch` still permits the first catch-up but disables later
file watching. Streamable HTTP global/no-path mode does not adopt a cwd child;
because HTTP requests carry no session, one explicit-project service broker is
shared by the whole server process, so the 32-project bound and the retained
connections last until the server exits.

### When a stdio session ends

A stdio session ends when its host closes the session's stdin. It also ends when
the host stops reading the session's stdout but keeps stdin open: the first
reply the session cannot write because nothing reads the other end any more
ends it. That failure is `EPIPE` on a pipe, a reset or aborted connection on a
socket, and on Windows a broken, closing or disconnected pipe. The session then
exits with status 0, as at the end of its input. A session served in this
process releases what it holds; under `CODEGRAPH_NO_DAEMON=1` that is the
project's writer slot, watcher and catch-up, so the next direct session for the
project is accepted. A session proxied to the shared daemon closes only its own
daemon connection, and the daemon serves its other sessions on. Other write
failures do not end a session served in this process. When one hits a reply
from the daemon in a proxied session, the session does not end, but it delivers
no later reply from the daemon and runs until its host closes stdin. When one
hits an answer a
proxied session writes itself, to `initialize` or `tools/list`, the session
ends with status 1. A host that reads slowly only holds replies back, and one
that stops reading while the session is idle is noticed at the next reply.

A session proxied to the shared daemon also ends when its connection to the
daemon closes while the host still talks to it: the daemon drained because
another install replaced it or it gave up the writer slot, its sweep closed the
session, or the daemon exited. The session answers each request it forwarded
that the daemon had not answered with the JSON-RPC error `-32603`
`The connection to the CodeGraph daemon closed before this request was answered; the session ends. Restart the MCP server to attach again.`,
writes
`[CodeGraph MCP] The connection to this project's CodeGraph daemon closed while this session was attached to it; the session ends with status 1. Restart the MCP server to attach again.`
to stderr, and exits with status 1. A notification gets no answer. The next
session for the project attaches to its daemon or starts one. Only a session
that fails to attach, before it reads the host's first message, serves the host
in its own process instead. A cold-start session, which serves in its own
process from the start, keeps serving and starts or re-attaches a daemon (see
[Daemon & live watch](#daemon--live-watch)).

A session launched at a root no index may be built in (see above) holds no
writer slot. Until it adopts a project, the first reply it cannot write ends it
with status 1. Once it serves an adopted project in this process, or answers a
2026-07-28 client, a host that stops reading does not end it: it runs until
stdin closes.

---

## Project resolution

`tools/list` **always** returns the full default tool surface (4 tools by
default, or the `CODEGRAPH_MCP_TOOLS` allowlist). What changes depending on
whether a default project was resolved is which tool parameters are required:

- **`projectPath` optional** — the server resolved a default project. Tools just
  work with no per-call path argument.
- **`projectPath` required** — no default project was resolved. Tools are still
  listed, but the schema marks `projectPath` required on every tool so the
  agent knows to supply it per call. You can also pin a single project with
  `-p`/`--path` instead. A server started with `--path` never marks it
  required, since it answers no `projectPath` outside its project.

The stdio server resolves a default project from these sources:

1. **`--path` flag** — explicit pin; always wins, and the server answers only
   for the project it resolves to
   ([A server started with `--path`](#a-server-started-with---path)). On
   Windows a `--path` that starts with two separators and names no share, such
   as `\\server\`, is refused as a network path
   ([Sensitive folders](#sensitive-folders)), and `serve` exits with that error
   instead of starting.
2. **find-up from cwd** — ascends from the working directory to the nearest
   `.codegraph/` index root. A cwd at or inside an indexed project resolves it
   here, and `projectPath` is optional.
3. **bounded workspace child scan** — if find-up yields nothing and the launch
   directory contains `.git` or a workspace manifest, scan at most four levels,
   64 candidates and 10,000 entries. Exactly one indexed child of a complete
   scan is adopted; multiple candidates are sorted and reported, never selected,
   and a scan cut short adopts nothing. HOME and filesystem roots are not
   scanned.
4. **MCP `initialize` handshake** — if startup resolution yields nothing, the server reads
   the `initialize` message sent by the client and adopts the workspace it
   advertises (`rootUri`, `rootPath`, or `workspaceFolders[0].uri`) — provided
   that path is already indexed. If the client does not include those fields but
   advertises `capabilities.roots`, the server sends a `roots/list` request and
   adopts the first indexed root from the response. A `file://` URI is
   percent-decoded; what follows `file://` up to the next `/` is its host, and a
   URI with no `/` there is read as the path it holds (`file://C:\repo`). On
   Windows a drive letter after an empty or `localhost` host starts the path
   (`file:///C:/repo` is `C:/repo`, and `file:///c%3A/repo`, as VS Code writes
   it, is `c:/repo`), as does a drive letter written as the host
   (`file://C:/repo`); a host that is `.`, or that holds, once decoded, one of
   `\ / ? * : " < > |` or a control character, names no path; and any other host
   followed by a share name names a UNC share (`file://server/share/repo` is
   `\\server\share\repo`), which is refused as a network path
   ([Sensitive folders](#sensitive-folders)), while one followed by no share name
   (`file://server/`, `file://server//repo`) names no path. Elsewhere a host is
   dropped.

A [sensitive folder](#sensitive-folders) is never the default project, whichever
source names it.

If all sources yield nothing, the server serves the full tool list with
`projectPath` marked required. This is the case for roots-less clients that use
a fixed launch directory not inside any project — for example, 通义灵码/Lingma
configured with a single global MCP entry whose working directory is the home
directory. In that scenario the tools are listed and the agent can still call
them by passing an explicit `projectPath`; for single-project setups, pinning
`-p /path/to/project` in the MCP config args is the simpler alternative.

With no default, a tool call that omits `projectPath` returns normal
success-shaped text explaining the remedies. If the child scan found several
indexes, that text and stderr list the sorted candidates. On a server started
without `--path`, a caller-supplied absolute `projectPath` is authoritative and
bypasses the ambiguity: any path inside an indexed project, a file included, is
answered by that project
([How an explicit `projectPath` resolves](#how-an-explicit-projectpath-resolves)),
and an explicit path that resolves to no index remains an `isError` tool
result. A `--path` folder that holds several indexed projects is no single
project, so its server answers no `projectPath`, and its no-default text and
stderr say so instead of asking for one
([A server started with `--path`](#a-server-started-with---path)). The cheap upward
probe runs again on relevant requests, while the downward scan is throttled to
once per five seconds so a project initialized after server startup can be
adopted without walking the workspace on every call.

The no-default text and the explicit-path error never tell the agent to run
`codegraph init` on its own. Where one mentions it, it says that if the project
has no CodeGraph index yet, the agent should tell the user so, offer to run
`codegraph init .` in the project directory, and not run it without the user's
consent. The server instructions in the `initialize` response give the same
rule. When the user turns on
[automatic initialization](#automatic-initialization-opt-in), the server itself
may build the index of the git repository root a stdio session started in. The
agent's rule stays the same: the instructions do not change, an answer given
during the build tells the agent to retry, and an answer for which no build ran
says why in one sentence just before the consent sentence, which stays last.

For an explicit path that **does** resolve to an existing index, the first call
is also the live-service boundary: it waits for catch-up and retains that
project's shared daemon/watcher as described above. Query routing therefore does
not imply default selection, while synchronization no longer depends on having a
default project.

> **Note:** the guard on roots no index may be built in (see
> [Daemon & live watch](#daemon--live-watch) above) also skips the normal
> watcher and catch-up sync **against those roots**. An explicit `projectPath`
> naming one of them that is not a [sensitive folder](#sensitive-folders), for
> example `$HOME` unless it is a system folder such as `/root`, is answered
> from its existing index only under `CODEGRAPH_NO_DAEMON=1`;
> otherwise its live services are refused, and the call returns
> `Failed to prepare live synchronization for <root>: refusing live services for <root>: …`.
> A real indexed project nested under `$HOME` (e.g. `~/projects/myapp`) is
> unaffected: find-up/default adoption or an explicit `projectPath` gives that
> project its own daemon and watcher.

The daemon exits automatically after all clients disconnect and an idle timeout
elapses. Logs are appended to `.codegraph/daemon.log`. A stale lock (e.g. after
a crash) can be cleared with `codegraph unlock`.

On Unix, the detached daemon calls `setsid` to become a session leader, so when
the short-lived proxy that spawned it exits the daemon is reparented to `init`
and reaped automatically — no `<defunct>` zombie appears in the process table.
The daemon exits when its real host (the IDE or agent running `serve --mcp`)
dies, detected via `host_pid` liveness; raw parent-pid divergence is not used
for this check because a deliberately daemonized process legitimately reparents
to `init`. The daemon's standard streams are the null device and the daemon
log, so it holds none of the pipes the host gave the session that started it
for its standard streams. Other descriptors the session inherited from the host
without close-on-exec still pass to the daemon, and stay open until it exits.

On Windows the daemon starts detached, with no console and in a process group
of its own. Before it starts the daemon, the session makes its own standard
handles uninheritable, so the daemon holds none of the pipes the host gave the
session for its standard streams: the host sees them close when the session
exits while the daemon runs on. Other handles the host let the session inherit
still pass to the daemon, and stay open until it exits.

On Windows a session has no parent pid to watch, so a proxied session ends when
its host closes its stdin; a host pid of 0 is never taken for a host that
exited. On Unix a proxied session started from outside its pid namespace, for
example by `docker exec`, also reads a parent pid of 0; neither the session nor
the daemon's client sweep takes that for a host that exited, so the session
ends when its host closes its stdin.

A proxied session reports a host pid of 0 in its hello on Windows, and on Unix
when it reads a parent pid of 0, so the daemon cannot prove that it is alive; a
cold-start session, which serves in its own process, reports its own pid, and
the max-idle backstop leaves the daemon running while that session is alive.
Otherwise the daemon may exit 30 minutes after the last session connected or
disconnected (`CODEGRAPH_DAEMON_MAX_IDLE_MS`) while a session is still
attached, and that session then ends as
[When a stdio session ends](#when-a-stdio-session-ends) describes: it answers a
request in hand with an error and exits with status 1.

To disable the daemon entirely and run the MCP server in the foreground, set
`CODEGRAPH_NO_DAEMON=1`. Run only one such writer per indexed project; additional
clients should leave daemon mode enabled and proxy to the shared process. For the
full set of env-var knobs — timeouts, sweep intervals, watch settings — see
[`docs/cli.md`](cli.md).

### A server started with `--path`

A server started with `-p`/`--path` answers only for one project: a call whose
`projectPath` names that project is answered, and any other is an `isError`
result. This holds for a stdio session served in its own process, a session
proxied to the project's shared daemon, the session a launch at a folder such as
the home directory hands over once it adopts a workspace root, and every session
of `serve --http --path`. A server started without `--path`, over stdio or
streamable HTTP, still answers for any indexed project a call names. Upstream
has no such limit
([`KNOWN_DIFFS.md`](upstream-sync/KNOWN_DIFFS.md#--path-pins-the-project)).

The project is the session's default project, when a call without `projectPath`
is served from it: the index root `--path` resolves to, the one indexed
sub-project a workspace `--path` holds, or the indexed workspace root the
session adopts from its client ([Project resolution](#project-resolution),
item 4). A session adopts that root for a `--path` such as the home directory,
and for a `--path` with no index at or above it that is also the folder the
server process runs in. The session is then pinned to the adopted root, even
when that root is outside the `--path` folder, and the `--path` folder itself
is then another folder.

A `projectPath` is answered when, made absolute and with `.` and `..` folded,
it is the project, a folder or a file inside it, its folder name alone, or `.`.
A relative path is read against the `--path` folder when that folder is in the
project, and against the project otherwise; the resolution below reads it the
same way. This check runs before anything asks about the folder the path names,
so an indexed and an unindexed folder outside the project get the same text,
and for such a folder no index is opened or built and no daemon is started. It
compares the path given as spelled with the project as spelled and by its real
path, and with the `--path` folder by its real path when that is in the
project's. So on macOS a `projectPath` spelled `/private/tmp/x/...` is in a
project pinned as `/tmp/x`, but one spelled `/tmp/x/...` is another folder for a
project pinned as `/private/tmp/x`, as is any spelling through a link for a
project pinned by its real path. On Windows it ignores ASCII case and the verbatim
prefix of a real path; any other case difference, and an 8.3 short name, count
as another folder. A path that passes is checked again once it resolves: an
index root other than the project, such as a nested project with an index of
its own, is another project.

The refusal names the project and quotes the `projectPath` as given, escaped,
at most its first 200 characters, with `…` after the quotes when it is cut:

`Error: This server was started with --path and answers only for <project>; projectPath "<path>" names another project. Omit projectPath to query <project>, or start another server for that project.`

A `--path` folder with no usable index at or above it, below which the search
for indexed sub-projects finds none, and which CodeGraph may index, is the
session's project before it has an index. A `projectPath` naming that folder itself, as spelled or by its real
path, with `.` and the empty path naming it too, gets what a call without
`projectPath` gets: the not-indexed answer with its consent sentence, as an
`isError` result like any explicit `projectPath` that resolves to no index, or,
with [automatic initialization](#automatic-initialization-opt-in) on, the
build.
Once the folder is indexed, the session answers for it as for any project. A
folder below it, its name alone and any other folder are refused, before
anything is asked about them:

`Error: This server was started with --path and answers only for <folder>, which has no CodeGraph index yet; projectPath "<path>" names another folder. Omit projectPath to query <folder>.`

Its not-indexed answers, with or without `projectPath`, say
`This server was started with --path and answers only for <folder>, which has no CodeGraph index yet.`
and then the consent sentence, and ask for no `projectPath`.

A session with no project answers no `projectPath`, except one naming the
`--path` folder itself where CodeGraph may index it. That is a `--path` folder
that has no usable index at or above it and below which the search finds
several indexed projects, a folder CodeGraph never builds an index in (the
home directory, the filesystem root, a folder above the home directory, or a
[sensitive folder](#sensitive-folders)), or a launch at the home directory
that adopted no root. A `projectPath` naming the folder with several indexed
projects below it gets the not-indexed answer that lists them, as an `isError`
result; any other is refused:

`Error: This server was started with --path <folder> and has no project to answer for; projectPath "<path>" is not served. Start a server for that project instead.`

Its answers to a call without `projectPath` and its stderr notices do not ask
for one either: where an unpinned server would tell the agent to pass
`projectPath`, they say
`This server was started with --path, so it answers no projectPath either; start it in one project's folder, or without --path to pick a project per call.`
A pinned server's `tools/list` never marks `projectPath` required. The tool
schemas stay upstream's byte for byte, so the `projectPath` description, `Use
this to query other codebases`, does not hold for a pinned server.

A session proxied to the shared daemon says it is pinned in its client hello
(`"pinned": true`), and the daemon checks its calls as above. The proxy also
runs the lexical check on each `tools/call` of the `initialize` lifecycle that
names a tool the server has, with its arguments an object, and answers a
refused one itself, with the result the daemon would give, without forwarding
it; a call of an unknown tool or without a name goes to the daemon, which
answers it with a JSON-RPC error as it would for any session. A daemon of an earlier build of the same version, which only a
development build can meet since a proxy attaches only to a daemon of its own
version, ignores the hello field: through it the proxy still refuses a single
outside path, but a nested project with its own index, a call of the 2026-07-28
lifecycle and a JSON-RPC batch are refused only by a daemon that reads the
field.

### How an explicit `projectPath` resolves

The server builds a call's candidates in one order: the path itself when it is
absolute; otherwise the path joined to the session's folder, then, except in a
proxied session that names its start folder, the path as given, made absolute
against the server process's current folder; then the default project when the
path's last component is the default project's folder name. A direct stdio
session's folder is its working directory. A session a proxy attaches to the
project's daemon reads a relative path against the folder it started in (its
`--path`, or its working directory), which the proxy names in its client hello:
the daemon's own current folder is the folder of whichever process started it,
another session's or another project's. Each candidate has `.` dropped and `..`
folded into the folder before it, without asking the file system, as the CLI and
upstream fold a path: `proj/../other` names `other`, and so does `../../other`
from a session that started in `proj/src`; an index of `proj` answers neither. A
candidate that names a regular file stands for the folder holding it, so a file
gets the answer its folder gets. The first candidate that is an index root
answers, as it always has. When none is, the nearest indexed folder above each
candidate, taken in the same order, answers; a path that does not exist yet
resolves the same way. The walk goes up the folded path, never from where a link
leads, and it creates and writes nothing:
[automatic initialization](#automatic-initialization-opt-in) still runs only
for a `projectPath` that names the launch folder itself, folded as above.

A session that does not know the folder it started in reads a relative path
against the server's own current folder and uses it only when it names an index
root itself, as before the walk: neither a file's folder nor the walk answers
it, and the not-indexed error says why. Such a path is probed as spelled, never
replaced by a file's folder, so the two file checks below do not apply to it: a
relative path that names a file in a sensitive folder, or a link to one, gets
the not-indexed error, while its absolute spelling is refused. Such a session
is a streamable-HTTP session, or a proxied session whose client hello names no
start folder: an older proxy, a session adopted from a client root, a start
folder too long for the hello or not valid UTF-8, or one the
[sensitive-folder](#sensitive-folders) check refuses. An absolute path resolves
the same way in every session.

Before any candidate is built, the path as given is checked against the
[sensitive folders](#sensitive-folders), and a refused one ends the call. The
check reads it as Windows does, so an NT-namespace path (`\??\C:\x`) or a drive
designator that is not a letter (`+:\x`), which Rust's `Path` reads as relative
and a join would turn into a folder below the session's folder, gets the
refusal its Windows reading gets. This check does not fold `.` and `..`: the
real path it compares reads a `..` after a link from where the link leads. So
`link/..` is refused when the folder above the link's target is one the check
refuses, `~/.ssh` when `link` leads to `~/.ssh/sub` or `/etc` when it leads to
`/etc/ssl`, although its candidate folds to the folder holding `link`; the
refusal names that folder, followed by `(resolves to <real path>)`. A proxied
session's relative path is joined to the folder it started in for this check,
since the check would otherwise read it against the daemon's current folder.
Every candidate, folded, is then checked the same way before anything else asks
the file system about it, so on Windows a network path is refused untouched.
When a file
stands for its folder, that folder is checked again before it is probed, so
`/etc/hosts` is refused as `/etc` is, and so is the folder holding the file's
real path: a link in a project to `/etc/hosts` is refused as `/etc` is, and a
link to a file in `~/.ssh` as `~/.ssh` is. A refused candidate is never
probed. The walk only asks the folders above a candidate whether they hold an
index, and the folder it lands on is checked like a candidate before it is
opened.

The walk crosses git repository boundaries. When the folder the `projectPath`
names is inside a git repository of its own below the index root that answers
(an embedded clone, a submodule, a checkout of another repository) and that
index holds none of the repository's files, typically because a `.gitignore`
of the parent leaves it out, the call is an `isError` result that says the
folder is inside its own git repository and that the nearest index holds none
of its files, never an answer from the parent's code (upstream #2110). When the
index does hold files of that repository, as for a submodule or embedded clone
the parent indexes, the index answers. A linked worktree of the index root's
own repository is not such a repository: the index answers it, with
[the notice below](#an-index-from-another-git-worktree). This check applies to
an explicit `projectPath` only; the default project and the CLI's read commands
walk up as they did before it.

Which repository a folder is in is read from fixed names, without running git:
each folder from the named one up to, not including, the index root is asked,
innermost first, about its `.git` entry with `lstat`. A `.git` directory, a link
or anything else that is not a regular file is a repository of its own. A
regular `.git` file of at most 4 KiB is read without following a link, and its
`gitdir:` line is compared as a path, never opened: it names a linked worktree
of the index root's repository when it is `<that repository's git
directory>/worktrees/<name>`, and another repository otherwise. The index
root's git directory is its `.git` directory, or the folder its own `.git` file
names. When that folder is `<common>/worktrees/<name>` and `<common>` is named
`.git` or ends in `.git`, the index root is itself a linked worktree and the
git directory is `<common>`. Any other `<common>` could as well be a folder
that holds separate git directories, so the folder named is then the git
directory, and a worktree of `<common>` nested in the index root counts as a
repository of its own. Both ends are
compared by their real paths; on Windows a drive however it is written, both
separators, and on Windows and macOS any case name one folder. Whether the
index holds the repository's files is one probe of its file table per call, so
an index that comes to hold them answers without a restart.

### An index from another git worktree

A linked worktree nested in the main checkout (some tools put worktrees under
ignored folders such as `.claude/worktrees/<name>/`) has no index of its own,
so a call about it walks up to the main checkout's index and is answered from
that tree's code, often another branch. When the folder a call is about is in a
linked worktree of the index root's repository and the index holds none of the
worktree's files, the answer says so (upstream #155, #3067):

- every read tool's successful answer starts with one line, followed by a blank
  line:
  `⚠ CodeGraph results below come from a different git worktree (<index root>), not where you're working (<worktree>) — they may reflect another branch, and symbols changed only here are missing. The user can run "codegraph init" in this worktree for a worktree-local index.`
- `codegraph_status` shows the warning, quoted, after its heading:
  `This CodeGraph index belongs to a different git working tree.`, the two
  folders, and the same sentence about the user's option.

Indexing stays the user's decision, so the agent is told the user can build a
worktree-local index, never to build one. For a call with `projectPath` the
folder is the one it names; for a call without one it is the folder the stdio
session started in (its `--path`, or its working directory). A session a proxy
attaches to the project's daemon tells the daemon that folder in its client
hello ([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)); a
proxy that predates this, or a start folder too long for the hello, gives the
session no notice. A streamable-HTTP server has no start folder, so only its
calls with `projectPath` can carry the notice. The CLI's `explore` and `node`
and the prompt hook's explore carry the same line, and `codegraph status`
prints the warning for the user ([`cli.md`](cli.md#codegraph-status--an-index-from-another-git-worktree)).

Nothing is said in the main checkout or a folder of it, in a submodule or an
embedded clone, for a worktree whose files the index holds, or once the worktree
has an index of its own and answers. The index holds a nested worktree's files
only when the main checkout does not ignore it and its `gitdir:` does not run
through `.git/worktrees/` (or a submodule's `.git/modules/<module>/worktrees/`),
as for a worktree of a repository made with `--separate-git-dir`; indexing skips
the others, a plain `git worktree add` worktree among them, whatever the ignore
settings ([`cli.md`](cli.md#live-file-watch)). A call with `projectPath` is
answered by the worktree's new index at once. A session already running in the
worktree keeps the default project it resolved when it started, the main
checkout's index, and its notice, until it is restarted, as upstream's does. The
folders are classified as in
[How an explicit `projectPath` resolves](#how-an-explicit-projectpath-resolves),
without git; a session remembers the classification for each pair of folder
and index root, so a worktree that gains an index is classified again.

### Sensitive folders

CodeGraph never opens a sensitive folder as a project. These are refused:

- **A system folder itself:** on Linux and macOS `/`, `/etc`, `/usr`, `/bin`,
  `/sbin`, `/var`, `/tmp`, `/dev`, `/proc`, `/sys`, `/root`, `/boot`, `/lib`,
  `/lib64` and `/opt`; on Windows `C:\`, `C:\Windows` and
  `C:\Windows\System32`, plus `%SystemRoot%` and its `System32` when the
  variable names a drive path. A folder below one of them, such as `/tmp/proj`
  or `/opt/app`, is an ordinary project.
- **A credential or configuration folder in the home directory, or anything
  inside one:** `.ssh`, `.gnupg`, `.aws`, `.config`, `.kube` and `.docker` in
  `$HOME` (`%USERPROFILE%` on Windows; when the variable is unset or empty, the
  home the system records for the account). `~/.config/nvim` is refused too, and
  no setting allows it.
- **On Windows, a path that is not on a drive letter:** a UNC share
  (`\\server\share\…`, `\\localhost\C$\…`, `\\wsl$\…`, `\\wsl.localhost\…`), a
  mapped network drive, whose real path is a share, and a device or volume path
  (`\\.\UNC\…`, `\\?\GLOBALROOT\…`, `\\?\Volume{…}\…`). A workspace root the
  client reports, a `projectPath`, a command-line path or `--path` that starts
  with two separators and has no prefix Rust's `Path` can parse is a share even
  when it names no share, such as `\\server\` or `\\server\\share`, since Windows
  opens it on the server it names. It is refused as given, before it is joined
  to the current directory, where Rust would read `\\server\` as `C:\server`; a
  `projectPath` is refused before any of its candidates is tried. A share can
  lead back to any local folder, and the path alone does not show which, so the
  host and share names make no difference.

The home directory itself is not a sensitive folder, unless it is one of the
system folders above, such as `/root`. It and the folders above it get no
background services (see [Daemon & live watch](#daemon--live-watch)).

A path is compared in two forms. One is the path as spelled, made absolute
against the current directory with `.` and `..` folded, without asking the file
system; on Windows a path that starts with two separators and has no prefix
Rust's `Path` can parse is taken exactly as given. The other is the folder it
really names: its real path, or for a path that does not exist yet, the real
path of its nearest existing ancestor with the rest appended. So a link to
`~/.config` is refused, and so is the dotfiles checkout that a linked `~/.ssh`
points into. The system folders are also compared by their own real paths (macOS
keeps `/etc`, `/tmp` and `/var` under `/private`), and each home folder as
spelled, under the home directory's real path and by its own real path. The home
folders are compared by physical identity too (device and inode; volume serial
number and file id on Windows), so an alias that no spelling matches, such as a
bind mount, is refused. Paths compare by whole components (`/a/bc` is not inside
`/a/b`), ignoring case on Windows and macOS. On Windows `\\?\C:\x`, `\\.\C:\x`
and the NT-namespace `\??\C:\x` compare as `C:\x`, a drive designator that is
not a letter (`+:\…`, which `subst` can define) is a device path, and a network
or device spelling, `\??\UNC\…` included, is refused before anything asks the
share. The home folders' real paths and identities are read again after two
seconds, the system folders' once per process.

Every place that would serve a folder checks it first:

- **`projectPath`:** the path as given is checked first, then each candidate,
  in the order they are tried, before it is probed (see
  [How an explicit `projectPath` resolves](#how-an-explicit-projectpath-resolves)).
  A refused path, or a refused candidate ahead of an indexed one, ends the call
  with an `isError` result:
  `Error: Refusing to operate on sensitive directory: <path>`, with
  `sensitive system directory` for a system folder and, on Windows,
  `a network or device path` for a path off the drive letters. When another
  form of the path decided, `(resolves to <real path>)` follows. No index is
  opened and no live service is prepared. The text does not offer
  `codegraph init`, which refuses the folder too.
- **The default project:** a session has none when its launch folder (the cwd or
  `--path`) is sensitive, when the walk up from it lands on a sensitive folder,
  or when the downward scan finds only sensitive folders. A refused launch
  folder is neither walked up from nor scanned below. A refused child is neither
  listed nor adopted, and it still counts, so another child found beside it is
  listed but not adopted. A workspace root the client reports in `initialize`
  (`rootUri`, `rootPath`, `workspaceFolders`) or in its `roots/list` answer is
  not adopted when it is sensitive. stderr says each refusal once, ending
  ``No default project; pass `projectPath` per call.`` or, for a client's root,
  `The client's workspace root is not adopted as the default project.`
  `tools/list` marks `projectPath` required, and a call without it gets
  success-shaped text that starts with `No default project:` and names the
  refusal. On a server started with `--path`, which then has no project and
  answers no `projectPath`, the notice ends `No default project.` and both end
  with the sentence that says so, and `tools/list` leaves `projectPath`
  optional ([A server started with `--path`](#a-server-started-with---path)). A session that refused its own folder still adopts an ordinary
  indexed root the client reports, even when the folder came from `--path`.
  The exception is a Windows `--path` that starts with two separators and names
  no share, such as `\\server\`: `serve` exits with the network-path refusal
  instead of starting ([Project resolution](#project-resolution), item 1).
- **Sessions pinned to one project** (the daemon's sessions and
  `serve --http --path`): the project is checked on every call, and the HTTP
  server also says it once at startup. A refused `--path` is pinned as given,
  so the server does not walk up from it to an index above it, and it has no
  project to answer a `projectPath` for
  ([A server started with `--path`](#a-server-started-with---path)). A Windows
  `--path` that starts with two separators and names no share is not pinned:
  `serve --http` exits with the network-path refusal before it listens.
- **Background services:** no daemon, watcher or catch-up runs for a sensitive
  folder.

The [prompt hook](#claude-prompt-hook-confidence-tiered-gate) and the
[viewer](ui.md#boundary) use the same check, and `codegraph init`,
`codegraph index` and `codegraph sync` refuse these folders
([`cli.md`](cli.md#folders-init-index-and-sync-refuse)). An index an earlier
release built in a sensitive folder stays as it is: `sync` does not update it
and names `codegraph uninit --force` instead, and no MCP session or daemon
serves it. `status`, `unlock`, `uninit --force` and the read commands still
accept the folder, so the index can be removed. The check is about the project
root: a link inside an ordinary project to a sensitive folder is followed when
indexing, like any other link
([`SECURITY.md`](../SECURITY.md#security-boundaries)).

### Automatic initialization (opt-in)

A session builds no index unless the user turns this on. To let stdio sessions
index the git repository they start in, set `CODEGRAPH_MCP_AUTO_INIT=1` in the
environment the MCP host gives the server:

```jsonc
{
  "mcpServers": {
    "codegraph": {
      "command": "codegraph",
      "args": ["serve", "--mcp"],
      "env": { "CODEGRAPH_MCP_AUTO_INIT": "1" },
    },
  },
}
```

Only the exact value `1` turns it on. `serve --mcp` reads it once, when the
stdio session starts. The project's shared daemon is started without it, and
neither the daemon's sessions nor `serve --http` ever build an index; nor does a
session launched at a root no index may be built in, which serves without
background services ([Daemon & live watch](#daemon--live-watch)). CodeGraph has
no project setting for it. A host configuration file in a repository, such as
Claude Code's project `.mcp.json`, can set the variable too; the host decides
whether to start that server, and a session starts a build only for the folder
it starts in.

With the switch on, a tool call that finds no index starts a build when all of
these hold:

- **It is about the launch folder.** The launch folder is the `--path` the
  session was given, or else its working directory. A call without
  `projectPath` qualifies when the default project is the launch folder. A call
  with one qualifies when the path, taken as absolute or relative to the
  working directory, with `.` and `..` folded as
  [resolution](#how-an-explicit-projectpath-resolves) folds them, is the launch
  folder itself, compared by file identity, so a link to it or another spelling
  of it counts: `<launch>/link/..` is the launch folder wherever `link` leads,
  and `x/link/..` is `x`. The path as given is still checked first, as
  resolution describes, so `link/..` is refused, and nothing is built, when the
  folder above where `link` leads is a sensitive folder. A call about any other
  folder starts no build: not a parent, not a child, not another `projectPath`.
  A server started with `--path` refuses a `projectPath` outside the folder it
  answers for before this check
  ([A server started with `--path`](#a-server-started-with---path)). While
  that folder has no index yet, it admits only a `projectPath` naming the
  launch folder itself, as spelled or by its real path, read against the
  launch folder (`.`, the empty path, `<launch>/x/..`), so such a call, or one
  without `projectPath`, may start the build; another spelling of the launch
  folder, such as a link to it, is refused there.
- **The client's roots allow it.** When the session asks the client for its
  roots with `roots/list` (source 4 above), a call about the launch folder
  first waits for the answer, at most 3 seconds in the whole session and no
  later than one second before the tool timeout
  (`CODEGRAPH_MCP_TOOL_TIMEOUT_SECS`). A call about another folder does not
  wait, and neither does any call when the launch folder, as the session was
  given it, is one that **An index may be built there** below refuses. An
  indexed root in the answer is adopted as usual, and nothing is built: a call
  without `projectPath` is answered from that root, and a call whose
  `projectPath` names the launch folder gets the not-indexed answer, which
  says that the session adopted the client's indexed root.
  Otherwise the launch folder must be one of the roots: an answer without it,
  an empty answer, a failed request or no answer by then refuses the build. A
  root whose URI names no folder on this machine, such as a `vscode-vfs:` root
  or a `file:` URI without a path, is not the launch folder; when no root in the
  answer names a folder, the refusal says so.
  When no answer came, the refusal says whether the 3 seconds or the tool
  timeout ended the wait. A root that is a
  [sensitive folder](#sensitive-folders) is not adopted and does not count as
  the launch folder, and on Windows a network or device spelling of a root is
  refused before anything asks the share. A 2026-07-28 request has no handshake
  and no roots to wait for.
- **The session serves nothing else.** Its default project is not another
  indexed project, and the bounded child scan found no indexed sub-project
  below the launch folder. A call without `projectPath` then keeps the answer
  that lists the candidates.
- **An index may be built there.** The folder is not one `codegraph init`
  refuses
  ([Folders `init`, `index` and `sync` refuse](cli.md#folders-init-index-and-sync-refuse)):
  a filesystem or drive root, the home directory or a folder above it, a WSL
  drive root, a [sensitive folder](#sensitive-folders), or on Windows a network
  or device path. Under WSL it is not a Windows user folder either:
  `/mnt/<letter>/Users` or a folder directly in it, such as `/mnt/c/Users/me`,
  with `Users` in any case, as spelled or as the real path behind a link. An
  index there would be as large as one of a home directory. `codegraph init`
  does not refuse these folders, so you can still run it there yourself.
- **It is the root of a main git checkout.** Its `.git` is a real directory, not
  a link, a junction or a file, with no `commondir` entry, real `objects` and
  `refs` directories, and a regular `HEAD` file of at most 256 bytes that names
  a branch under `refs/` or a 40- or 64-digit object id. CodeGraph looks at
  those names only and reads only `HEAD`. It runs no git, never looks above the
  folder, and never reads a `.git` file or what one points to. A subdirectory
  of a checkout, a bare repository, a linked worktree, a submodule and a
  `--separate-git-dir` checkout are therefore refused; run `codegraph init`
  there yourself.
- **Its index is plainly missing.** The index directory (`.codegraph`, the
  directory `CODEGRAPH_DIR` names, or `.codegraph-wsl` on a WSL Windows drive)
  holds no state, no database file or `-wal`/`-shm` sidecar, and no
  `uninit --force` tombstone. While the lock of the index is held and the
  index is missing or `building`, as during a build, the call answers that the
  index is being built or changed and starts nothing; a later call checks
  again. A call that finds an index another process finished
  meanwhile is answered from it. Every other state (`building` with no build
  running, `outdated`, written by a newer CodeGraph, corrupt, replaced, or
  copied from another folder) is refused, and `codegraph status` reports it and
  its recovery as before.
- **The session may still build.** The CodeGraph installation it runs from was
  not replaced after it started, and this session has neither built this index
  before nor failed to. When the session starts, it records its executable
  file, with links resolved, and that file's identity, size and modification
  time. Replaced means that the file was rewritten, replaced or removed since,
  or that the running executable's path, as the operating system reports it,
  no longer leads to that file. On macOS that path is the one the session was
  started through, so a package manager that points a link the session was
  started through at a new release counts as replacing it, even when it keeps
  the old release. On Linux the path is the running file itself, so pointing
  that link elsewhere does not count. A session that could not record its
  executable file counts it as replaced.

The build is `codegraph init <folder>` of the executable file the session
recorded, the release the session itself runs. It runs as a detached
process: no shell, no console window on Windows, and every
standard stream on the null device, so the session's stdout carries only the
protocol and a host that ends the session or its process group does not stop
the build. It inherits the session's environment, `CODEGRAPH_DIR` included, and
builds the index a manual `codegraph init` would. It writes only in the index
directory, whose new `.gitignore` keeps the index out of git, and writes no
agent configuration. Under the index lock it builds only an index that is
still missing. When another process finished one meanwhile, it changes nothing
and the session uses that index. When another process is rebuilding the index,
holds its lock for 5 seconds, or creates the index directory or its lock first,
it steps aside and a later call checks again. A session builds an index once at
most. The build has no time limit; the session learns how it ended when the
process exits. On Windows the session makes its own standard handles
uninheritable before it starts the build, so the build holds none of the pipes
the host gave the session for its standard streams and a host sees them close
when the session exits; other handles the host let the session inherit still
pass to the build.

The session also hands the build the identity of the folder it checked. The
build checks by file identity that the folder is the one the session checked,
the same physical directory: before it scans the folder, again just before it
takes the index lock, when it opens the folder to create the index directory or
to add the lock to an index directory that has none, and once more while it
holds the lock. When it is not, as when the folder was replaced by a link to
another folder after the session checked it, the build writes no database and
no index state and ends as a failed build (`exit status 1`). Refused before it
creates the index directory or the lock, it creates nothing. Refused while it
holds the lock, what it created stays in the folder the session checked: a new
index directory with its lock and `.gitignore`, or the lock it added to an
index directory that had no lock and no index state. Taking the lock of an
index directory that already has one still goes by path. If the project folder,
or a folder above it, is replaced after the project was resolved and before the
lock is taken, and the folder the path then leads to already holds a locked
index, automatic initialization refuses before it writes anything. An explicit
`init` rebuilds that index, replacing what was there. `index` and `sync` refuse
it when its index state names that other folder, and work on it only when it
holds a lock and no index state.

The `initialize` instructions and `tools/list` are the same with the switch on
or off. The call that starts a build waits for it for up to
`CODEGRAPH_MCP_AUTO_INIT_WAIT_MS` milliseconds (default 15000, at most 120000),
and stops waiting at least one second before the tool timeout
(`CODEGRAPH_MCP_TOOL_TIMEOUT_SECS`), counting the time the call already spent.
If the build succeeds by then, the call gets the tool's normal answer. If it
is still running, the call gets this answer, and so does every later call that
reaches the folder while the build runs:

`CodeGraph is building the index for <folder> because automatic initialization is on (CODEGRAPH_MCP_AUTO_INIT=1). It started <n> s ago. Retry this call shortly; codegraph_status reports when it is ready.`

While the lock of the launch folder's index is held and the index is missing
or `building`, a call about the folder gets this answer at once instead of
waiting for the lock. The lock is held, for example, during a build by another
session's automatic initialization or by a `codegraph init` run in a terminal,
and also while this session's own catch-up rebuilds an index an older
CodeGraph wrote, after an upgrade; the answer does not say which. With the
switch off, a call during that catch-up waits for the lock instead and then
answers from the rebuilt index. A call that finds no database file in the
folder is the exception, as one does in the short moment of the catch-up after
it removed the old database and before it created the new one. With the switch
off it gets the not-indexed answer at once. With the switch on it gets this
answer unless an earlier check stops automatic initialization, for example
because the launch folder is not the root of a git checkout; then it gets the
not-indexed answer, whose `Automatic initialization did not run` sentence
gives the reason:

`The CodeGraph index for <folder> is being built or changed now, so this session did not start a build. Retry this call shortly; codegraph_status reports when it is ready.`

The call whose own build stepped aside for the holder of the lock gets the
same answer, except that it says that the build this session started stepped
aside:

`The CodeGraph index for <folder> is being built or changed now, so the build this session started stepped aside. Retry this call shortly; codegraph_status reports when it is ready.`

Like the not-indexed answers, all three are success-shaped text for a call
without `projectPath` and an `isError` result, with the usual `Error: ` prefix,
for a call with one. Calls about other indexed projects are answered as usual
meanwhile.

When a call that finds no index starts no build for any other reason, it gets
the not-indexed answer with one more sentence just before its consent sentence,
which stays last: `Automatic initialization did not run: <reason>.` For
example:
`Automatic initialization did not run: /work/app/src is not the root of a git checkout (it has no .git directory).`
After the session adopted an indexed root its client reported, a call about the
launch folder gets
`Automatic initialization did not run: this session adopted the indexed workspace root the client reported, <root>, so it builds no index for <folder>.`
A call without `projectPath` whose answer lists indexed sub-projects keeps that
answer unchanged.

A build that does not succeed (it could not start, it failed, or it left an
index that is not current) is not retried in that session. The call that
started the build, if it was still waiting, gets the not-indexed answer with
this sentence before the consent sentence, and so does every later call about
the folder that finds no index or finds the `building` index a failed build
leaves:
`Automatic initialization of <folder> did not finish (<how>); it is not retried in this session.`,
where `<how>` is, for example, `exit status 1`. While the lock of the
`building` index is then held, as during a build, a call that finds it gets the
answer that the index is being built or changed instead. Once the
index is current, calls are answered from it, and an index left in any other
state gets the answer it gets with the switch off. A new session tries again
when the folder still qualifies. A build that was stopped partway leaves the
index `building`, which other sessions refuse until `codegraph init` rebuilds it
([An index whose last build did not finish](cli.md#an-index-whose-last-build-did-not-finish)).

Paths in these answers have their control characters escaped. stderr says when
the switch is on and the launch folder has no index, when a build starts, and
how it ended.

After a build, the next call without `projectPath` adopts the folder as the
default project. Every call that reaches it gets the live services an explicit
`projectPath` gets: the project's shared daemon, its watcher and one catch-up
([Daemon & live watch](#daemon--live-watch)). If they cannot start, stderr says
so once, and the calls still answer from the index. Under
`CODEGRAPH_NO_DAEMON=1` the session answers from the new index without live
sync, which starts with the next session.

To turn the feature off, remove the variable from the server's environment. To
keep one repository without an index while it stays on, run
`codegraph uninit --force` there once it has one, a session's included: the
tombstone it leaves is refused like any other state, until `codegraph init`
builds the index again
([After `uninit --force`](cli.md#after-uninit---force)). Deleting the index
directory by hand instead makes the index missing again, so a session builds it
again.

---

## Claude prompt-hook (confidence-tiered gate)

`codegraph install --prompt-hook` writes a Claude Code `UserPromptSubmit` hook
that pipes each user prompt into `codegraph prompt-hook` on stdin. Claude sends a
JSON payload — `{prompt, cwd}` (the `"prompt"`/`"cwd"` object) — so the hook reads
`.prompt` as the query and resolves the project from `.cwd` (falling back to
`--path`, then the process cwd). A raw-string argument or raw-string stdin still
works for direct invocation (`codegraph prompt-hook "how does X work"`).

The hook is a **three-tier confidence gate** — it decides not just _whether_ to
inject context but _how much_:

- **Structural question or named symbol → full context.** A structural /
  flow / impact / "where-how" question in any of ~29 covered languages (across
  Latin, Cyrillic, Greek, CJK, Hangul, Arabic, Hebrew, Thai, and Devanagari
  scripts), OR a code-shaped token (`getUserId`, `get_user`, `Counter()`,
  `user.login`) that is verified as a real symbol in the index, runs
  `codegraph_explore` and injects its full output (capped at 9,000 UTF-8 bytes,
  leaving wrapper headroom under Claude Code's 10,000-byte inline limit).
- **Plain words matching indexed symbols → short hint.** When the prompt has no
  structural keyword or verified token but its prose words match indexed
  symbol-name segments (e.g. `checkout state machine` → `CheckoutStateMachine`),
  the hook injects a short **pointer** naming the matching symbols and letting the
  agent write the explore query itself — it never runs explore, so a fuzzy match
  can't flood the prompt with the wrong feature's source.
- **Everything else → silent.** Ordinary prose (`please fix this typo`) is a
  zero-cost **silent no-op** — nothing is printed.

The gate is a pure, deterministic function of the prompt plus the current
indexed node-name set: the plain-words tier is derived at query time from the
existing symbol names (no extra table, no schema change), and there is **no
telemetry or tracking of any kind**. Set `CODEGRAPH_NO_PROMPT_HOOK=1` (or
`CODEGRAPH_PROMPT_HOOK=0`) to disable the hook without editing the config. Every
failure path — kill-switch, non-matching prompt, no index, engine error — exits 0
with no output; the hook is degradable by contract and never breaks the prompt.
It is silent the same way when the folder it starts from (the payload's `cwd`,
else `--path`, else the process cwd), or the index it finds above that folder,
is a [sensitive folder](#sensitive-folders); it does not look above such a
folder.
The `<system-reminder>` blocks Claude Code's desktop app puts in front of the
prompt, host status such as which local sessions are linked, are removed before
classification, so only what the user typed is gated and explored: a reply such
as `yes` behind them injects nothing, and a question behind them gets what it
gets alone. A `<system-reminder>` mentioned without a closing tag stays.
Host-generated task completions, subagent hand-backs and messages from other
local sessions are also discarded before classification when the whole prompt,
past the reminders, is a `<task-notification>`, an `<agent-message …>` or a
`<cross-session-message …>` envelope; the same text inside a real user
discussion does not match that anchored gate. While another process writes the
index (a rebuild, or an incremental sync), the hook injects nothing: it stops
waiting for the index lock after 100 ms, as `status` does, instead of holding
the prompt for the 30 seconds a read command waits
([`--prompt-hook` detail](cli.md#--prompt-hook-detail)).

---

## Stale Index Warning

The index typically lags file writes by ~1 second when the daemon is running. In
that window a file's stored line ranges can point at the wrong bytes, so every
tool that emits source first checks the file it is about to read.

### What counts as drift

A referenced file is compared against its stored record before its text is used.
Freshness is fail-closed: **proven fresh** is an earned state, not the default:

1. **The file record loads and size + millisecond mtime match** → proven fresh,
   no hashing. This is the same fast path `codegraph sync` uses.
2. **Stat mismatch** → the file's sha256 content hash is computed and compared.
   A matching indexed hash also proves freshness; a hash mismatch is possibly
   drifted.

Every outcome that cannot prove either condition is **possibly drifted**: the
file record is absent or unreadable, the source read fails, or an oversized file
has a stat mismatch. Oversized files are never read or hashed, so only their
size + millisecond mtime fast path can prove freshness.

So a `touch`, or a rewrite that produces identical bytes, is not drift — the
hash check absorbs it. The probe is memoized per tool call, so one `explore` never
stats the same file twice.

### A drifted file ships whole or not at all

Stored line numbers are unsafe once the bytes moved, so codegraph will not slice a
drifted file at them. Instead:

- **`codegraph_node`** on a symbol in a drifted file emits the file's full
  **current** source when it fits under the 2000-line whole-file cap
  (`FILE_MODE_MAX_LINES`, the same ceiling normal file mode uses). Over the cap,
  the body is omitted with a notice; the location and signature are still shown,
  flagged as possibly shifted. Like every answer, the result is then held to the
  answer limit ([Tool Usage Notes](#tool-usage-notes)), which cuts a longer
  one at a line break.
- **`codegraph_explore`** flags a drifted file and disables the per-symbol
  skeleton view and cluster slicing for it. Whole-file rendering is correct by
  construction, so a small file still comes back in full; a large one is
  omitted rather than sliced.

Byte size stays gated separately by `indexing.max_file_size` (1 MiB default) —
a file over that limit was never extracted, so its text is not served either way.

### The banner

A response is prefixed with:

```
⚠️ Some files referenced below were edited since the last index sync — their codegraph entries may be stale:
  - path/to/file.rs
For accurate content of those specific files, Read them directly. The rest of this response is fresh.
```

only when that response actually serves or cites current bytes from a
possibly-drifted file. An unreadable or oversized file whose content is omitted
is still not treated as fresh, but it does **not** fabricate a banner entry for
bytes the response never exposed. A response with no cited possibly-drifted bytes
gets **no** banner, which is what makes "trust everything not listed" a real
guarantee rather than an assumption — the agent instructions had described this
banner before anything produced it. Run `codegraph sync`, or wait for the watcher,
if you see it on a hot codebase; ordinary drift does not require a full rebuild.

### Auto-sync health

When the server runs the project's live watcher in-process, every answer also
reports its health, since edits the index never heard about cannot reach the
per-file banner above:

- **RECOVERING** — a full reconcile is owed and has not committed yet, and the
  banner names why. Either another process held the index past the sync's
  contention budget (a long foreground `index`), in which case the reconcile is
  retried every 30 s, or the watcher saw a sign that file events were lost (an
  overflowed or dropped event stream, an event without a path, a burst of more
  than 500 paths, a file system unmounted from a watched directory or from the
  project root on Linux and macOS, a file system mounted at a watched directory
  on macOS, or, on Windows, drift its sentinel found), in which case it runs
  right away.
  Watching continues and changes are still collected; until the reconcile
  commits each response starts with `⚠️ CodeGraph auto-sync is RECOVERING …`.
- **DISABLED** — watching stopped (watch resources exhausted, a macOS watch
  stream still stopped after its retries once a start or link change asked for
  every watch, or syncs failing
  persistently). Responses start with `⚠️ CodeGraph auto-sync is DISABLED …` and
  the reason; run `codegraph sync` and restart the server.

In either state `codegraph_search`, `codegraph_callers`, `codegraph_callees`
and `codegraph_impact` check every indexed file they would name against disk,
and the [one-symbol answer](#tool-usage-notes) of `codegraph_explore` checks the
files that section lists; when one changed or disappeared since its last sync
they name those files instead of answering from the frozen graph. Explore's
ranked answer is not refused: it keeps its per-file drift gate, which serves or
omits current bytes. `codegraph_status` reports the
state as `Auto-sync:`.

### Source outside the project root

Every view that returns source reads it through the same probe as the drift
check: `codegraph_node` (symbol and file view), `codegraph_explore`, the CLI's
`node`, `explore` and `context`, the Claude prompt-hook, and the same tools over
HTTP or a daemon session. Before that probe reads a file, it checks the stored
path twice:

1. **Lexically**, without touching the filesystem: the stored path must be
   relative, with no `..` component, no root, and no drive or UNC prefix.
2. **Through the links on disk**: the canonical path of the file must lie inside
   the canonical project root, compared component by component, so
   `/a/proj2` is not inside `/a/proj`. A file that does not resolve on disk is
   unreadable, as it was before this check.

A file that fails either check is not served. The view is still an ordinary
result (`isError: false`) and gives no source, outline, signature, docstring or
`Read` suggestion for it:

- the file view, with or without `symbolsOnly`, is the single line
  `**<path>** — not served: <reason>`, where the reason says whether the stored
  path leads outside the root or a link on disk takes it there;
- a symbol view keeps the heading, `**Location:**`, a
  `> Source not served: <reason>` line and the trail;
- `codegraph_explore` leaves the file out, as it does an unreadable one;
- `codegraph context` gives no code block for its symbols and names them on
  stderr in one `warning:` line.

A refused file is not drift: it adds no staleness banner, and while auto-sync is
recovering or disabled it does not make `codegraph_search`, `codegraph_callers`,
`codegraph_callees`, `codegraph_impact` or the one-symbol `codegraph_explore`
answer refuse to answer. The check changes
what a view serves, not the index. Its rows stay in the index and in list
results until a rebuild drops them. Indexing never stores a path outside the
root, and an index from an older extraction version is rebuilt by `sync`
([extraction-version upgrades](cli.md#extraction-version-upgrades)).

A link inside the project to a directory outside it is still followed when
indexing ([live file watch](cli.md#live-file-watch)), so the files behind it
stay in the index under the link's path. Their names, signatures (including a
variable's initial value) and docstrings appear in `codegraph_search`,
`codegraph_callers` and the other list results; their source bodies and file
views are not served.
