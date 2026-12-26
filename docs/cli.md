# CLI Subcommand Reference

`codegraph --help` is the authoritative command inventory. Every command accepts `--help` for usage details; the table below documents the current public surface without maintaining a separate unchecked count.

## Path Convention

- **Positional path only:** `init`, `uninit`, `index`, `sync`, `status`,
  `unlock`.
- **`-p/--path` only:** `search`, `files`, `serve`, `callers`, `callees`,
  `impact`, `implementations`, `affected`, `check`, `cycles`, `audit`,
  `export`, `explore`, `node`, `context`. The positional arguments of
  `affected` and `context` are changed files and task words, not a project path.
- **No project path:** `install`, `uninstall`, `skill`, `version`, `self-update`,
  `completions`, `http`, `mcp`.

---

## Full Subcommand Table

| Subcommand        | Purpose                                                                                                         | Key flags                                                                                                                                  |
| ----------------- | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `install`         | Write the codegraph MCP server into each AI agent's config                                                      | `-t/--target`, `-l/--location`, `--global`, `--local`, `-y/--yes`, `-i/--init`, `--no-permissions`, `--print-config <id>`, `--prompt-hook` |
| `uninstall`       | Remove codegraph from agent configs (inverse of `install`)                                                      | `-t/--target`, `-l/--location`, `--global`, `--local`, `-y/--yes`                                                                          |
| `skill`           | Install / update / uninstall / check the embedded agent skill                                                   | `<action>` (install, update, uninstall, status)                                                                                            |
| `skill install`   | Write the embedded SKILL.md into each agent's skill directory                                                   | `-t/--target`, `--global`, `--local`, `-y/--yes`                                                                                           |
| `skill update`    | Refresh the installed skill and marker-managed agent instructions                                               | `-t/--target`, `--global`, `--local`, `--force`, `--diff`, `--dry-run`                                                                     |
| `skill uninstall` | Remove the skill from agent skill directories                                                                   | `-t/--target`, `--global`, `--local`, `-y/--yes`                                                                                           |
| `skill status`    | Report install state per agent (up to date / locally modified / outdated / not installed)                       | `-t/--target`, `--global`, `--local`                                                                                                       |
| `init`            | Initialize `.codegraph/` and run the first full index                                                           | `[path]`, `-t/--target` (also write project-level MCP config; default `none`), `-y/--yes`, `--local-only`                                  |
| `uninit`          | Delete the project's `.codegraph/` index                                                                        | `[path]`, `-f/--force`                                                                                                                     |
| `index`           | (Re-)index in full                                                                                              | `[path]`, `-f/--force`, `-q/--quiet`, `-v/--verbose`                                                                                       |
| `sync`            | Incremental sync: re-index only changed files, drop deleted ones, re-resolve                                    | `[path]`, `-q/--quiet`                                                                                                                     |
| `status`          | Print index stats (files/nodes/edges/DB size/journal, files with symbols per language)                          | `[path]`, `-j/--json`, `--strict`                                                                                                          |
| `search`          | FTS5 + multi-signal scored symbol search                                                                        | `<search>`, `-p`, `-l/--limit`, `-k/--kind`, `-j/--json`, `--strict`                                                                       |
| `files`           | List indexed files (tree/flat/grouped/package)                                                                  | `-p`, `--filter <DIR>`, `--language <LANG>`, `--pattern`, `--tests`, `--no-tests`, `--format`, `--max-depth`, `-j`                         |
| `serve`           | Start the server; `--mcp` enters MCP stdio mode                                                                 | `-p`, `--mcp`, `--no-watch`, `--no-telemetry` (accepted, does nothing)                                                                     |
| `unlock`          | Clear a daemon record no daemon owns (keeps one a daemon may own)                                               | `[path]`                                                                                                                                   |
| `callers`         | Who calls a symbol (along calls/references/imports)                                                             | `<symbol>`, `-p`, `-l`, `-j`, `--strict`, `--file <FILE>`                                                                                  |
| `callees`         | What a symbol calls                                                                                             | `<symbol>`, `-p`, `-l`, `-j`, `--strict`, `--file <FILE>`                                                                                  |
| `impact`          | Blast radius of changing a symbol (incoming deps, transitive)                                                   | `<symbol>`, `-p`, `-d/--depth`, `-j`, `--strict`, `--file <FILE>`                                                                          |
| `implementations` | Types that implement or extend a trait, interface or class                                                      | `<symbol>`, `-p`, `--file <FILE>`, `-d/--depth <1..6>`, `-j/--json`                                                                        |
| `affected`        | Given changed files, the files and tests that depend on them, stopping at a process boundary                    | `[files...]`, `-p`, `-d/--depth`, `--filter <GLOB>`, `--cross-tier`                                                                        |
| `check`           | Detect circular dependencies over every edge kind (each as `a.ts -> b.ts -> a.ts`); `cycles` reads imports only | `-p/--path`, `-j/--json`                                                                                                                   |
| `cycles`          | List the groups of files that import each other in a circle; exits 1 when there are any                         | `-p/--path`, `-j/--json`                                                                                                                   |
| `audit`           | Read-only Godot resource audit: orphan resources, dangling references, impact                                   | `-p`, `--orphans`, `--dangling`, `--impact <path>` (≥1 required), `--verify-plan`, `--include <PREFIX>`, `--exclude <PREFIX>`, `-j/--json` |
| `export`          | Export the whole code graph as NetworkX node-link JSON                                                          | `-p/--path`, `-o/--out <file>`, `--no-centrality`                                                                                          |
| `explore`         | Explore an area with the same deterministic engine/output as `codegraph_explore`                                | `<query>`, `-p`, `--max-files <1..20>`, `-j/--json`                                                                                        |
| `node`            | Read a symbol name, exact node ID, or indexed file with the `codegraph_node` engine                             | `<target>`, `-p`, `-f/--file`, `--symbols-only`, `-j/--json`, `--strict`                                                                   |
| `context`         | Build task context: entry points, related symbols, code blocks and call paths, as Markdown or JSON              | `<task...>`, `-p`, `-f/--format markdown\|json`, `-n/--max-nodes <N>`, `--no-code`                                                         |
| `http`            | Inspect or stop detached HTTP MCP servers                                                                       | `<action>` (`list`, `status`, `stop`)                                                                                                      |
| `mcp`             | Inspect foreground stdio MCP processes                                                                          | `list`, optional `--json`                                                                                                                  |
| `ui`              | Open the browser viewer over the existing index (see [the viewer reference](ui.md))                             | `[path]`, `--port <N>`, `--host <IP>`, `--allowed-host`, `--frame-ancestors`, `--auth`, `--open`, `--no-open`, `--read-only`; alias `web`  |
| `version`         | Print the codegraph version (same as `--version`)                                                               | —                                                                                                                                          |
| `self-update`     | Update the binary in place from the latest GitHub release                                                       | `--check`, `--force`, `--tag <vX.Y.Z>`                                                                                                     |
| `completions`     | Print or install shell completions                                                                              | `<shell>` (bash, zsh, fish, powershell, elvish), `--install`                                                                               |

`query` remains a visible backward-compatible alias for `search`; new scripts,
documentation, and diagnostics should use `search`.

`status` performs a read-only, scope-aware source inventory against the current
index. It reports pending added, modified, and removed paths even after those
changes were committed (a clean `git status` is not treated as an up-to-date
CodeGraph index), after history rewrites, and in non-Git projects. The detector
reuses full-sync include/exclude/custom-extension rules and the same
`(size,mtime) → sha256` decision. JSON always includes counts plus
`addedPaths`/`modifiedPaths`/`removedPaths`; text lists the same paths only when
non-empty. Running status acquires only the normal read lease and does not mutate
the database.

In a git work tree, a full `index` or `sync` also records the commit it started at,
the sparse checkout it started under, and whether an index entry under the project
was `skip-worktree` or `assume-unchanged` then.
It records every path that may differ from that commit as well: paths git reported
dirty during the build, files whose size or mtime moved while it ran, paths a
fresh scan and the database disagree on, and every indexed file that commit does
not hold. Git lists an ignored path only while it exists, so a file
git ignores but the scan keeps, such as one under a nested `.gitignore`, deleted
after it was indexed, is named by the record alone. Incremental syncs add the
paths they handle. `status` then classifies only git's candidates and those
recorded paths, by the same rules: what changed between the recorded commit and
`HEAD`, plus what `git status` reports now. The full inventory still answers
whenever git might not see a change:

- there is no record, the commit no longer exists, or the repository has no commit;
- the work tree and prefix git reports are not the project's own folder, compared
  by device and inode (volume serial number and file id on Windows), so a link to
  the folder still counts as it: a folder whose name holds a line break splits
  the paths `git rev-parse` prints one per line, and `core.worktree` can name
  another folder. A full `index` or `sync` there neither runs `git status` nor
  leaves a record;
- the scope changed: config, root `.gitignore`, `.git/info/exclude`, extension
  overrides, index root, or binary version;
- the index was built through symlinks, or the repository has submodules. A
  symlink in the project that leads to a linked worktree counts too, though
  indexing skips it as it skips the worktree, without walking it: the full
  inventory answers while the link is there. In a repository with submodules, a
  full `index` or `sync` records the submodules without running `git status`,
  which would run `git status` in each submodule and with it the submodule's own
  clean filters;
- the repository is a partial clone (`extensions.partialClone`, or a
  `remote.<name>.promisor` that is true): reading an object it lacks makes git
  fetch it, running programs the repository names. Neither `status` nor a full
  `index` or `sync` runs a git command that reads objects there, and the full
  `index` or `sync` leaves no record;
- an untracked nested repository or an `assume-unchanged` or `skip-worktree` entry
  is present;
- the sparse checkout changed since the record: its patterns file (the one
  `git rev-parse --git-path info/sparse-checkout` names, which a linked worktree
  keeps for itself), `core.sparseCheckout` or `core.sparseCheckoutCone`. Widening
  a sparse checkout brings files in without a `skip-worktree` entry or a
  `git status` line, so the full inventory answers until the next full `index` or
  `sync` records the new checkout;
- an index entry under the project was `skip-worktree` or `assume-unchanged` when
  the record was made. A file such an entry hid can come back equal to the index
  with no `git status` line: git 2.36 and later drop the `skip-worktree` bit of a
  file put back outside the sparse patterns, and a file indexed while assumed
  unchanged reads as clean once it is checked out again. The full inventory
  answers until the next full `index` or `sync` finds no such entry;
- the repository ignores the project's own folder, as a root `.gitignore` that
  names `app/` ignores a project in `app/`: git lists nothing inside it;
- git ignores a path the scan keeps, such as one under a nested `.gitignore` or an
  `include` override;
- git writes anything on stderr while it walks the work tree (`git status`, or the
  listing of ignored paths), such as a warning that it cannot read a file in a
  directory that lost its search bit: git still exits 0 and leaves the file out. A
  full `index` or `sync` that meets such a warning records nothing, so the full
  inventory answers until one where git stays quiet;
- git might call changed bytes or names clean: `core.autocrlf`, any gitattributes
  source (`.gitattributes`, `info/attributes`, `attr.tree`, and the global and
  system attributes files git resolves, including `core.attributesFile`), or a
  case-insensitive or Unicode-precomposing name match (`core.ignorecase`, the
  macOS and Windows default; `core.precomposeunicode`). A `.gitattributes` that
  git's index holds, in the project or a folder above it, counts even once
  deleted from disk: git then reads the index copy. One on disk counts
  though git ignores it, when its folder or one below holds a tracked file, as
  does any tracked path whose name is not UTF-8. On those systems the full
  inventory answers, and a full `index` or `sync` neither runs `git status`,
  which would run the clean filters those attributes may name, nor leaves a record;
- a Shopify theme marker (`layout/theme.liquid`, `config/settings_schema.json`)
  is among the candidates, git may hide one (it ignores a marker, or a
  `config/` or `layout/` directory beside a `templates/` or `sections/` folder),
  or a theme the index records has lost every marker: a marker's coming or
  going makes the theme's unchanged JSON templates source or not;
- a folder's `.git` pointer came or went, so that the folder became a linked
  worktree, which indexing skips ([nested linked worktrees](#live-file-watch)),
  or stopped being one: a folder on the way to an indexed file now holds a
  `.git` file naming a linked worktree, a folder the last full `index` or
  `sync` skipped as one is still there and no longer is, or the watcher has
  handed a sync a `.git` below the project root since then. Git never lists a
  path named `.git`, so the folder's unchanged files have no candidate. The
  watcher's sync keeps or drops them, but only a full `index` or `sync` records
  the folders it skips, so the full inventory answers until the next full
  `index` or `sync`. A skipped worktree removed whole while no watcher runs
  changes nothing;
- git is missing, or has not exited with its output closed within 10 seconds. A
  process git leaves running that holds its output open, such as a background job
  a `git` wrapper script starts, counts as git still running. Only `git status`
  and the listing of ignored paths are read on stderr;
  every other git command's stderr goes to the null device, so a process holding
  it open delays nothing.

One change the full inventory reports is known to get past the fast path: a file
that can no longer be read while its size and modification time stay the same,
when git does not list the file (see
[Source files the index cannot read](#source-files-the-index-cannot-read)); the
next `sync` still finds it.

Git runs with `core.fsmonitor` off, without optional locks, without lazy fetches
(git 2.45 and later), never prompts, and reads nothing from its standard input;
`git diff` runs no external diff or textconv program. Git also starts without the
pathspec and attribute-source variables the caller's environment may set
(`GIT_LITERAL_PATHSPECS`, `GIT_GLOB_PATHSPECS`, `GIT_NOGLOB_PATHSPECS`,
`GIT_ICASE_PATHSPECS`, `GIT_ATTR_SOURCE`), so the checks above see every
attributes source git reads. No program the repository
configures for git runs: these switches turn the fsmonitor hook and, from git
2.45, the lazy fetch off, and the checks above keep git from reading objects in a
partial clone and `git status`, which would run a clean filter, from running
where one may apply. Where a full `index` or `sync` skips `git status` for that
reason, it leaves no record, or one the fast path declines, and the full
inventory answers. `status` never rewrites `.git/index`.

### Search query syntax

`search`, and the MCP `codegraph_search` tool, read field filters out of the
query; the other words are the text it searches for:

| Filter                                   | Keeps                                  |
| ---------------------------------------- | -------------------------------------- |
| `kind:<kind>`                            | symbols of that kind (`kind:function`) |
| `lang:<language>`, `language:<language>` | symbols in that language               |
| `path:<text>`                            | symbols whose file path contains text  |
| `name:<text>`                            | symbols whose name contains text       |

A `kind:` or `lang:` value that names no kind or language stays a word of the
text, so `lang:ts` is searched as the two words `lang` and `ts`, and
`-k/--kind` adds a kind as `kind:` does. `path:` and `name:` match a
case-insensitive substring, with Unicode case folded (`path:ünicode/` finds
`Ünicode/`), and read `%` and `_` as themselves; a value with spaces can be
quoted (`path:"my dir/"`). The values of one filter are alternatives, and
different filters must all hold: `path:src/ path:lib/ name:handler` keeps the
handlers under `src/` or `lib/`.

The text is matched as word prefixes in the full-text index (`auth` finds
`AuthService`), then, when that finds nothing, as a substring of names and
qualified names, then as a name within one or two typos. The filters apply in
each of these before its limit, so `search "authenticate path:product/" -l 1`
returns the best match under `product/` however many symbols elsewhere rank
higher, and a query of filters alone ranks the symbols they keep. In the
text, `(`, `)`, `^`, `"`, `'`, `*`, `:` and `::` separate words, as the index
separates them in stored text, so `render(props)` searches for `render` and
`props`; the words `AND`, `OR`, `NOT` and `NEAR` are dropped.

### Project-path argument contract

Lifecycle commands (`init`, `uninit`, `index`, `sync`, `status`, `unlock`)
accept the project as an optional positional `[path]`. Query and analysis
commands accept their query/target as the positional argument and require
`-p/--path` for the project:

```bash
codegraph status . --json
codegraph sync .

codegraph search "handle_node" -p . --json
codegraph explore "node lookup flow" -p .
codegraph node "handle_node" -p .
codegraph context "node lookup flow" -p . --format json
```

Do not append `.` as a second positional argument to `search`, `explore`, or
`node`; `context` takes every positional word as part of its task, so a `.`
there becomes a word of the query. On an argument error, use
`codegraph <command> --help`; a CLI-shape mismatch is not a reason to abandon
the index for grep.

`search --json` includes each result's stable internal `node.id`. That ID can be
passed directly to `node`, avoiding name ambiguity:

```bash
codegraph node "function:b8b1c4a981a1841066418516bc8ebf86" -p .
```

File mode accepts editor-style line selectors and uses them as an inclusive read
window:

```bash
codegraph node "src/main.rs:42" -p .        # start at line 42
codegraph node "src/main.rs:42-80" -p .     # lines 42 through 80
codegraph node "src/main.rs#L42-L80" -p .   # GitHub/editor spelling
```

The literal indexed path is resolved first, so a real filename ending in `:42`
is never reinterpreted. Only after a literal miss does `node` strip `:<line>`,
`:<start>-<end>`, `#L<line>`, or `#L<start>-L<end>`. Invalid, zero, reversed, and
overflowing selectors remain literal. Windows drive-relative `C:42` and `C:#L42`
also remain literal, while `C:\repo\src\main.rs:42` is unambiguous. CLI file mode
uses the selector directly; MCP callers can override its offset and limit as
described in [`mcp.md`](mcp.md).

`node` serves no source of a stored file that lies outside the project root,
lexically or through a link: the file view is one `not served` line and the
symbol view keeps the location and trail but gives no code, signature or
docstring. `explore` leaves such a file out. See
[Source outside the project root](mcp.md#source-outside-the-project-root).

Case-insensitive exact-name search probes seek through `idx_nodes_lower_name`
rather than scanning `nodes`. Explore separately supplements its context seeds
with camelCase/snake-case segments, including Variable and Constant definitions.
These are query-time changes only; they do not change the stored graph.

Explore treats a slashed, extensionless path that exists as a regular file
inside the project (for example `scripts/deploy`) as an explicit but unindexed
path. It removes the path fragments from FTS and reports the path caveat instead
of returning unrelated matches. Slashed prose such as `input/output` stays in
the query, and absolute, `..`, or symlink-escaping paths are never followed.

> **Note:** `serve --no-watch` and `CODEGRAPH_NO_WATCH=1` are fully equivalent —
> both disable the live file watcher. See
> [Daemon, watch & environment variables](#daemon-watch--environment-variables)
> for the full env-var reference.

> **Note:** `serve` accepts `--no-telemetry` so that an MCP configuration written
> for upstream CodeGraph, which passes it, starts this server. CodeGraph sends no
> telemetry, so the flag does nothing: it is not passed to the daemon, and
> `CODEGRAPH_TELEMETRY` is not read.

> **`init`, `index` and `sync` refuse a folder no index may be built in**, such
> as exactly `$HOME`, the filesystem root or a sensitive folder; see
> [Folders `init`, `index` and `sync` refuse](#folders-init-index-and-sync-refuse).

> **Unsupported-only projects are explicit.** If discovery sees files but none
> use a language CodeGraph indexes, `init`/`index` prints the total and the five
> most common extensions, then states that CodeGraph is inactive for the
> workspace. Empty projects keep the ordinary `No files found to index` output.
> When discovery finds source files but skips each one, for example because
> none can be read, the summary opens with `No files could be indexed` and then
> counts the skipped files, whatever other files the project holds.

> **`affected` output fields.** `codegraph affected` always emits JSON on stdout
> (there is no `--json` flag). Its keys are `changedFiles` (the input files),
> `affectedTests` (only the traversed dependents that look like test files, per
> `--filter` or the default test reading; see
> [which files count as tests](#codegraph-affected--which-files-count-as-tests)),
> `affectedFiles` (the sorted+deduped union of ALL traversed dependents plus the
> test set, so `affectedFiles ⊇ affectedTests`), and `totalDependentsTraversed`
> (the traversal count). `affectedFiles` LISTS the complete affected set —
> agreeing with `impact` / `audit --impact` — where previously only the count
> was surfaced.

### Folders `init`, `index` and `sync` refuse

`codegraph init`, `codegraph index`, `codegraph sync` and the `init` step of
`codegraph install --init` refuse a folder no index may be built in. They exit 1
and create or change nothing there:

- the filesystem root (`/`, or a drive root such as `D:\` on Windows) and
  exactly `$HOME`: an index there would be enormous and would make a
  home-launched `serve --mcp` peg a CPU;
- a folder above `$HOME`, such as `/home`, `/Users` or `C:\Users`;
- under WSL, a Windows drive root as WSL mounts it, exactly `/mnt/<letter>`
  (`/mnt/c/proj` is fine);
- a [sensitive folder](mcp.md#sensitive-folders): a system folder itself, such
  as `/etc`, `/tmp` or `C:\Windows` (`/tmp/proj` is fine), and a credential or
  configuration folder in the home directory (`.ssh`, `.gnupg`, `.aws`,
  `.config`, `.kube`, `.docker`) or anything inside one, whether the path names
  it directly, through a link or in another spelling.

There is no override, and `index --force` is refused the same way. Run these
commands inside a specific project directory.

On Windows, CodeGraph also refuses a project whose path, or real path, is a UNC
or device path: `\\server\share\…`, `\\localhost\C$\…`, `\\wsl$\…`, a mapped
network drive and `\\?\GLOBALROOT\…`. A share can lead back to any local folder,
and the path alone does not show which. Keep the project on a local drive; for a
project inside WSL, run CodeGraph inside WSL. `status`, `uninit` and the read
commands still accept such a path, so an index built by an earlier version can
be removed. A path argument that starts with two separators but names no share,
such as `\\server\` or `//server//share/x`, is refused by every command that
takes a project path, `status`, `uninit` and the read commands included, with
the refusal an MCP tool call gets for a network path
(`Refusing to operate on a network or device path: <path>`), before anything
is read: Rust would read it as a folder on the current drive (`C:\server`),
while Windows opens it on the server it names. The prompt hook stays silent for
such a `cwd` or `--path`. Device paths such as `\\?\C:\proj` and `\\.\C:\proj` are
read as before.

`init` checks the folder before it looks for an existing index, so an index an
earlier version built in such a folder is not reported as already initialized,
and `--target` writes no agent configuration there. `index` and `sync` check
the folder they are given, or the current one, before they look for an index in
or above it, and check the project they find as well. A sensitive folder and a
network or device path get the refusal an MCP tool call gets
(`Refusing to operate on sensitive directory: <path>` and its variants),
followed by one sentence of explanation and no offer of `codegraph init`. The
other folders get a `refusing to index <path>: …` message; for the filesystem
root and `$HOME` it is the one they always had. The refusal `sync` gives adds a
sentence naming `codegraph uninit --force <path>`, with the folder it refused as
`<path>`, to remove an index an earlier version built there.

An index an earlier version built in such a folder stays as it is: `sync` does
not update it, and no daemon, watcher or catch-up runs for it. MCP sessions and
the prompt hook read nothing from it when the folder is a sensitive one; for the
other folders, sessions answer from it without live services
([`mcp.md`](mcp.md#daemon--live-watch)).
`status`, `unlock`, `uninit` and the read commands (`search -p` and the others)
still accept the folder. Remove the index with
`codegraph uninit --force <folder>`;
[After `uninit --force`](#after-uninit---force) says what it leaves behind.

---

## `codegraph install` / `uninstall` — wire up AI agents

`install` writes the codegraph MCP server entry into each supported agent's
config file; `uninstall` reverses it. No hand-editing of JSON/TOML required.

Supported agents (`ALL_TARGETS` order): **Claude Code, Cursor, Codex CLI,
opencode, Hermes Agent, Gemini CLI, Antigravity IDE, Kiro, Trae, Qoder, Zed,
Zuno, VS Code (`vscode`), GitHub Copilot CLI (`copilot-cli`), JetBrains
(`jetbrains`).**
The written MCP command launches the Rust binary: `command: "codegraph"`, `args: ["serve",
"--mcp"]` (Cursor injects `--path`; Kiro injects `--path` only on a project-local
install).

> **Kiro global versus project-local.** A global Kiro install writes a bare
> `serve --mcp` entry with no `--path`. It can list tools and query any existing
> index when the agent supplies `projectPath` per call, but it does not own a
> project's live watcher. Run `codegraph init --target=kiro <project>` (or a
> local Kiro install from that project) to write a project-level entry with an
> absolute `--path` and enable live catch-up/watch; that entry answers only for
> its project ([`mcp.md`](mcp.md#a-server-started-with---path)). Kiro does not expand
> `${workspaceFolder}` in global `mcp.json`, so the installer never writes that
> literal placeholder.

> **Claude tool loading.** Claude entries carry `"alwaysLoad": true`, and the
> Explore tool also advertises `_meta["anthropic/alwaysLoad"] = true`. Together
> they keep the primary exploration tool available from the first prompt rather
> than hiding it behind tool search.

> **OpenCode 2.** The installer writes the native
> `mcp.servers.codegraph` entry with `disabled: false` and `codemode: false`.
> Reinstall migrates the older `mcp.codegraph` + `enabled` shape, and uninstall
> removes either shape while preserving JSONC comments and sibling servers.
>
> **The three GitHub Copilot targets.** They share the Copilot MCP surface but
> disagree on both the wrapper key and the available locations:
>
> | target        | file                                         | wrapper      | locations      |
> | ------------- | -------------------------------------------- | ------------ | -------------- |
> | `vscode`      | `.vscode/mcp.json` (local)                   | `servers`    | local + global |
> |               | `<config_base>/Code/User/mcp.json` (global)  | `servers`    |                |
> | `copilot-cli` | `~/.copilot/mcp-config.json`                 | `mcpServers` | global only    |
> | `jetbrains`   | `~/.config/github-copilot/intellij/mcp.json` | `servers`    | global only    |
>
> The VS Code **global** entry is a bare `serve --mcp` and deliberately does NOT
> use `${workspaceFolder}`: VS Code expands that variable only in a WORKSPACE
> `mcp.json`, so in the user-level file it would stay literal and point the server
> at a nonexistent directory. Run `codegraph init --target=vscode` per project for
> live watch. The Copilot CLI entry additionally carries `"tools": ["*"]`, without
> which the CLI registers the server but exposes none of its tools, plus
> `"deferTools": "never"` so Explore is not hidden behind tool search.

```bash
codegraph install --yes                          # auto-detect installed agents, global
codegraph install --yes --init                   # install, then initialize cwd
codegraph install --target=claude,cursor --yes   # explicit list
codegraph install --target=auto --local          # detected agents, project-local
codegraph install --target=codex --local --yes   # project .codex/config.toml + AGENTS.md + skill
codegraph install --print-config cursor          # print the snippet only, no write
codegraph install --prompt-hook                  # also add the Claude UserPromptSubmit hook (opt-in)
codegraph uninstall --target=claude --local      # remove one agent's local config
```

Behavior is idempotent (upsert by the `codegraph` key). `uninstall` removes only
codegraph's own entry and leaves other MCP servers intact.

**Files install can't read, and the summary.** Install and the `skill update`
refresh create an instructions file (below), Codex's `config.toml` or Hermes's
`config.yaml` only when nothing is at its path, or when the path is a link to a
file that does not exist yet (see **Linked files** below), and install does the
same with a JSON config: an agent's MCP config, or Claude Code's
`settings.json`. Such a
file that is there but can't be read as UTF-8 text, for example one saved as
Latin-1 or UTF-16 or one the user has no permission to read, is neither
written, deleted nor backed up by them or by uninstall: it is reported as
`Skipped (left unchanged)` with a note that names the file and the reason. The
sweeps of files an older release wrote elsewhere (a stale Cursor rules file,
opencode's legacy Windows folder, Claude Code's project-root `.claude.json`,
Antigravity's config at its other location) leave such a file alone without a
note. Install's closing `Done! Restart your agent to use CodeGraph: …` line,
printed when CodeGraph's MCP server was added for at least one agent, lists
those agents. It also still lists an agent skipped because it doesn't support
the selected `--location` (Hermes with `--local`, for example), as the line
always has. An agent whose MCP
config was left unchanged, because a JSON config doesn't parse, a Codex or
Hermes config has a shape that can't take the entry, or the config can't be
read, is named on a line of its own with that file, and the line says to fix
the file and run the same command again, as each file's note does. Such an
agent gets none of the notes that follow a change to its MCP config:
`CodeGraph MCP configured for project …`, the reminder to restart or reload
the agent, or Codex CLI's note that a project's config applies once the
project is trusted. When Antigravity's `~/.gemini/config/mcp_config.json` is
left unchanged, install also keeps the CodeGraph entry an older install wrote
to `~/.gemini/antigravity/mcp_config.json`, which it otherwise removes, and a
note says that neither file was changed. The command still exits 0. An
instructions file or Claude Code's `settings.json` left unchanged does not
take an agent off the `Done!` line. Uninstall names
the files it left unchanged the same way, with their agents, on a line after
its closing `Removed CodeGraph from …` line that says CodeGraph's entry may
still be in them; when it removed nothing, that line takes the place of
`CodeGraph was not configured in any … agent — nothing to remove.`
`skill uninstall` names a skill file it left in place the same way, on a line
that says the CodeGraph skill may still be in it, in place of
`The CodeGraph skill was not installed in any … agent — nothing to remove.`
when it removed nothing.

**Linked files.** An agent's instructions or config file that is a symbolic
link, for example into a dotfiles repository, is written through: install, the
`skill update` refresh and uninstall change the file at the end of the link, in
that file's folder, and leave the link as it was, relative or absolute. On
Windows a junction counts as a link. A link to a file that does not exist yet
gets that file when the folder it would be in exists; no folder is made where a
link points. A chain of links to a file not made yet is followed from the real
folder that holds each link, as the system follows it, for up to 40 links. On
Linux a chain is counted as the system counts it when it opens the file, with
the links in each link's own path, and one the system can't follow has too many
links. When uninstall empties a file that is a link, it keeps the link and
writes the emptied content through it; a regular file it empties is deleted. A
stale Cursor rules file or Kiro steering file is CodeGraph's own and is deleted
even when it is a link, and so are the skill's `SKILL.md` and its
`.codegraph-skill.json` marker: the link is deleted, not the file it leads to,
and in a project only a link to a regular file or a folder there is deleted. On
Linux and macOS a file these commands rewrite, through a link or not, keeps its
permission bits, so a `0600` config stays `0600`; a file they make for the
first time gets the default permissions. A
file that a change can't be written to, such as a link to a file in a read-only
folder or a link into a folder that does not exist, is reported
`Failed (left unchanged)` with a note that names the link and the file it leads
to, and so is the skill's `SKILL.md` or its `.codegraph-skill.json` marker that
can't be written or deleted. A file in a folder that is a link leading nowhere
yet, such as `~/.gemini` linked into a dotfiles repository not cloned yet, is
reported the same way before anything is made: the note names that link and
where the file would be. The other agents are still handled, and install,
uninstall, `skill install`, `skill update` and `skill uninstall` then end with
an error that names the files they could not change and exit 1. For a file that
is a folder or a link to one, a link loop, a chain of more links than the
system follows when it opens a file (40 on Linux, 32 on macOS), or a file in a
folder that is a link the system gives up on in one of these ways, the result
depends on the kind of file. An instructions or config file is read before it
is changed, and that read fails: the file is reported `Skipped (left unchanged)`
with a note that it can't be read, and the command exits 0. The skill's
`SKILL.md` or `.codegraph-skill.json` marker that install, `skill install` or
`skill update` writes is reported `Failed (left unchanged)` before anything is
made beside it, with a note that says it is a folder or that its link, or the
folder link on the way, can't be followed, and the command exits 1.

A local install, uninstall, skill install, skill uninstall, refresh or
`skill status` (`--local`, or `codegraph init --target`) neither reads,
changes nor deletes a file whose real location is outside the project or in
git metadata in it: a path with a part named `.git` in any case, which covers
the `.git` folder, the `.git` file of a linked worktree or a submodule, and a
nested repository's `.git`. For a link into a folder that is not made yet,
where the link would lead decides: its links, a folder link on the way
included, are followed as far as they are there, within the same 40 links
counted the same way, and the rest of the path is taken as written. In the
project it reads only a regular file. A file that is a link, or sits in a
folder that is a link, leading out of the project or into git metadata, and
one that is or leads to a FIFO, a socket or a device, is left unread and
unchanged: a command that would read, change or delete such a file reports it
`Skipped (left unchanged)` with a note that names it and where it leads, and
exits 0, as for a file install can't read; `skill status` prints the agent's
line as `left unread —` followed by that note. These checks are made before
each read, write and deletion. They do not cover another process that replaces
a folder or a link in the project while the command runs, nor hard links: a
file in the project that is a hard link to a file elsewhere is read as the
project's own, and a write gives the project a new file and leaves the other
name as it was. A global install reads and writes through links wherever they
lead.

**Instructions files.** Claude Code's `CLAUDE.md`, the `AGENTS.md` of Codex CLI,
opencode and Zuno, and Gemini CLI's `GEMINI.md` hold CodeGraph's instructions in
a section between `<!-- CODEGRAPH_START -->` and `<!-- CODEGRAPH_END -->` lines.
A marker counts only alone on its line (spaces, tabs, a byte-order mark at the
start of the file and the `\r` of a CRLF aside), and each end marker closes the
nearest start marker before it, so a stray marker, such as half of a section
deleted by hand or a marker quoted in a sentence, stays plain text. In a file
that reads as UTF-8, install and the `skill update` refresh rewrite only the
bytes between the first section's markers, in that section's own line breaks;
a file that doesn't is left unchanged, as described above. A further section
is a duplicate and is removed, and the text on either side is rejoined with
one blank line. With no section yet, the section is appended after the
existing bytes, which are left exactly as they were; a CRLF file gets CRLF.
Uninstall, and the sweep of a stale Cursor rules file, strip only well-formed
sections and delete a file left blank.

**opencode's section.** OpenCode lists a direct MCP tool as
`<server key>_<tool name>`, so under the `codegraph` key the installer writes,
`codegraph_explore` is `codegraph_codegraph_explore` there. opencode's section
names each MCP tool that way and ends with a sentence that maps the names back
for other agents and says that another server key replaces the first
`codegraph_`. The `codegraph` CLI lines are the same as in every other agent's
section. A target that writes the plain section keeps opencode's when it finds
it as the file's first section, whatever its line breaks, so a project
`AGENTS.md` that opencode shares with Codex or Zuno settles on opencode's
section in either install order, and a re-install changes nothing.

**One-shot bootstrap.** `install -i/--init` runs the normal `init` flow in the
current directory only after the installer succeeds. It still runs when no
target is selected (`--target=none`), but never runs for `--print-config`.
Without `--init`, install never creates or changes an index. `init -y/--yes` is
the non-interactive compatibility flag; the Rust init flow currently has no
confirmation prompt, so it is behavior-neutral. Therefore
`codegraph install --yes --init` is safe for unattended setup while retaining
all ordinary broad-root and existing-index guards.

**Claude and Codex profile roots.** Global Claude install follows a non-blank
`CLAUDE_CONFIG_DIR`: `.claude.json`, `settings.json`, `CLAUDE.md`, and the skill
directory all live inside that profile; without it the established
`~/.claude.json` plus `~/.claude/` layout remains. Global Codex MCP config and
managed instructions follow a non-blank `CODEX_HOME`, falling back to
`~/.codex/config.toml` plus `~/.codex/AGENTS.md`. Relative overrides resolve
against the install command's working directory. Detection, print-config,
reinstall, skill updates (Claude), and uninstall use the same resolved paths.
Local installs ignore both overrides.

**Codex CLI.** Local install writes `<project>/.codex/config.toml`,
the project-root `<project>/AGENTS.md`, and
`<project>/.agents/skills/codegraph`. Detection, `--print-config`, install, and
uninstall all honor the selected location. A local uninstall never edits the
global files. Codex loads the project layer only after that repository is
marked trusted; the installer prints this requirement instead of silently
claiming the local entry is active.

**Codex `config.toml`.** Install finds CodeGraph's `[mcp_servers.codegraph]`
table however its header is written: indented, with spaces inside the brackets
or around the dot, with quoted or escaped keys, or followed by a comment. A
header-shaped line inside a multiline string or array is not a header. Install
replaces the first table in place and removes further copies, so a file that a
second table made invalid parses again; it keeps sub-tables such as
`[mcp_servers.codegraph.env]`, and a comment above the next table stays with
that table. An entry written with dotted keys (`codegraph.command = …` under
`[mcp_servers]`), as an inline table or as `[[mcp_servers.codegraph]]` is left
as written, and install says so. When `mcp_servers` itself is a value, an
inline table or an array of tables, no table can be added without breaking the
file: install reports `Skipped (left unchanged)` for `config.toml`, with a note
that names the line and what to change, and, as for an unparseable JSON config,
exits 0 and names Codex CLI apart from the `Done!` line. Uninstall removes the
table, every copy, its sub-tables and any dotted or inline definition as whole
statements; it reports, and does not edit, an entry inside an inline
`mcp_servers` table. A UTF-8 byte-order mark at the start of the file is read
past, so a header or key on the first line is found, and it stays in front when
the file is written. The file keeps its line breaks.

**Hermes Agent.** Hermes is global-only: `$HERMES_HOME/config.yaml` (default
`~/.hermes/config.yaml`) gets one `mcp_servers.codegraph` entry and nothing
else. Install never writes `platform_toolsets`: by the Hermes source that
upstream's change cites, a platform whose list names no MCP server loads every
enabled one, and naming one turns the list into an allowlist that hides the
others. A `- mcp-codegraph` line an older install
added to `platform_toolsets.cli` is removed, or becomes `- codegraph` when the
list names other MCP servers; a list that names other MCP servers but not
CodeGraph gets a note, not an edit. An existing `mcp_servers.codegraph` entry is
the user's and is not changed, except that a block entry missing `command` or
`args` gets just those, at its own indent. A new entry uses the indent of its
siblings, the codegraph key is found quoted or written on one line, and
`mcp_servers: {}` becomes a block. A one-line `mcp_servers: {…}` that holds
other servers is reported `Skipped (left unchanged)` with a note; one that holds
codegraph is left as written, and uninstall says it can't remove it. A UTF-8
byte-order mark before the first line is read past, so an `mcp_servers:` there
is found, and it is kept. The file keeps its line breaks and is written only
when something changed. Uninstall also removes a `- codegraph` line from
`platform_toolsets.cli`.

**Zuno.** `--target=zuno` supports both locations and writes the same
`[mcp_servers.codegraph]` table as Codex CLI, with `command` and `args` only.
Global files are `$ZUNO_HOME/config.toml` and `$ZUNO_HOME/AGENTS.md`, or
`~/.zuno/config.toml` and `~/.zuno/AGENTS.md` when `ZUNO_HOME` is unset or
blank. Zuno resolves a relative `ZUNO_HOME` against the folder Zuno starts in
and requires that folder to exist; the installer resolves it against the
install command's working directory and prints a note, so set `ZUNO_HOME` to an
absolute path. Project files are `.codex/config.toml` and the project-root
`AGENTS.md`: Zuno reads the same project layer as Codex and applies it only
after the project is marked trusted, which a local install says. Because Zuno
and Codex share that file, a local uninstall of either target removes the entry
for both. Detection looks at the Zuno home for a global install and at the
project's `.codex` folder for a local one, so `--target=auto --local` in a
project set up for Codex CLI selects Zuno as well. The table is edited by the
rules of **Codex `config.toml`** above. When a global `AGENTS.override.md` holds
more than whitespace, Zuno reads it instead of `AGENTS.md`, and install says
that the CodeGraph block in `AGENTS.md` is not read.

Older Zuno releases read `mcp.codegraph` from
`$XDG_CONFIG_HOME/zuno/zuno.json[c]`, or `.zuno/zuno.json[c]` in a project,
where older installs wrote it (once as `mcp.codegraph-mcp-server`). Install
leaves such a file as it is and notes an entry it still holds. Uninstall removes
both keys from it, keeping JSONC comments and the other entries, and a global
uninstall also removes the CodeGraph block from
`$XDG_CONFIG_HOME/zuno/AGENTS.md`.

**`--prompt-hook` (opt-in, Claude Code only).** Passing `--prompt-hook` writes an
additional `UserPromptSubmit` hook into Claude Code's config. Before each prompt
the hook calls `codegraph prompt-hook`, which runs `codegraph_explore` against the
nearest index and prepends relevant structural context to the prompt. This flag is
**off by default** and is never implied by `--yes` — you must pass it explicitly.
No other agent configs are affected.

### Editor adaptation: agents that need a project `--path`

Some editors launch the MCP subprocess from a non-project working directory and
do not advertise the project root in the MCP `initialize` handshake. For those, a
bare `serve --mcp` cannot find the project and degrades to home safe mode, so the
installer pins an explicit `--path`:

- **Cursor** — `install` injects `--path` automatically (local install pins the
  project dir; global uses `${workspaceFolder}`, which Cursor expands).
- **Kiro** — global install writes a bare read-only entry; local install and
  `init --target=kiro` pin the concrete project path for live watch. Kiro does
  not expand `${workspaceFolder}` in global configuration.
- **Zed** — Zed's global `context_servers` config cannot inject a per-project
  path (no `${workspaceFolder}` expansion). A global `codegraph install --target=zed`
  writes a bare entry (read-only off any existing index). To pin a specific project,
  run `codegraph init --target=zed` inside the project — this writes
  `.zed/settings.json` with an absolute `--path` and is the **only** way to get
  live per-project indexing in Zed.

### `codegraph init --target` — index and wire an editor in one step

`init` accepts `-t/--target` to also write **project-level** MCP config right after
indexing — the project-scoped analog of `install --target=… --local`. It accepts
the same target values as `install` (csv ids such as `kiro,cursor`, plus `auto`,
`all`, `none`) and **defaults to `none`** (index only, no config written). The
config and its `--path` are written under the project being initialized, even when
the `[path]` argument differs from the current directory. It is idempotent.

When CodeGraph creates a previously absent index root, it first checks by file identity that the project folder it opened is the one the command resolved; when that folder, or a folder above it, was replaced in between, the command fails and creates nothing. Before it adds the lock to an index root that already exists with no lock and no index state, such as one holding only `config.toml`, it makes the same identity check; when the check fails, the command fails and adds nothing. When it creates a new index root, it also creates a nested `.gitignore` containing only `*` (`<project>/.codegraph/.gitignore` by default, or under the `CODEGRAPH_DIR` override). The file is created relative to a no-follow directory capability, without following or replacing an existing entry, and only after the new root's exclusive lease is held. `init`, `index` and `sync` never backfill a `.gitignore` into an index root that already existed, so unrelated files in a pre-existing custom root do not become hidden; [`init --local-only`](#codegraph-init---local-only--keep-the-index-folder-out-of-git) converts one when you ask for it. The project's own root `.gitignore` is never created or changed. Failure to create this convenience file logs a warning but does not abort indexing.

```bash
codegraph init                       # index only — no MCP config written (default none)
codegraph init --yes                 # same init flow, explicit non-interactive entry point
codegraph init --target=kiro         # index, then write this project's .kiro/settings/mcp.json with --path
codegraph init . --target=kiro,cursor  # index + wire both editors project-level
codegraph init /path/to/proj -t auto  # index that project + wire detected editors there
```

### `codegraph init --local-only` — keep the index folder out of git

`init --local-only` makes the index root's `.gitignore` (`.codegraph/.gitignore`,
or the one in the `CODEGRAPH_DIR` folder) a lone `*`, which ignores the file
itself too, so `git status` shows nothing of CodeGraph's and nothing asks to be
committed. A new index root gets that file anyway. The flag also converts an
index root that existed before:

- in a project that is already initialized, right after the `Already initialized`
  lines, without indexing again;
- after the first build of an index root that held only its config, such as
  `config.toml`.

What it does with the entry it finds, and the line it prints (`<root>` is the
index root's folder name):

| `.gitignore` before                                                                                                                                                               | Result    | Printed                                                                                                            |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------- | ------------------------------------------------------------------------------------------------------------------ |
| missing                                                                                                                                                                           | written   | `<root>/.gitignore now ignores itself, so nothing of CodeGraph's shows in git.`                                    |
| a lone `*`, with or without a final LF or CRLF                                                                                                                                    | unchanged | `<root>/.gitignore already ignores itself.`                                                                        |
| the shareable default upstream CodeGraph generates, or one of its older defaults (its `# CodeGraph data files` header and no `*` line), with LF or CRLF endings                   | written   | `<root>/.gitignore now ignores itself, …`                                                                          |
| such a default that git tracks                                                                                                                                                    | left      | `Left <root>/.gitignore as it is because it is committed to this repository, so changing it would show up in git.` |
| such a default, when git does not run, does not answer within 10 s, or fails for any reason but finding no repository (`not a git repository (or any of the parent directories)`) | left      | `Left <root>/.gitignore as it is because git could not say whether it is committed, …`                             |
| any other content, a file that is not UTF-8, or one over 64 KiB                                                                                                                   | left      | `Left <root>/.gitignore as it is because it has your own rules. …`                                                 |
| a link (dangling or not), a junction, a folder or another entry that is not a regular file                                                                                        | left      | `Left <root>/.gitignore as it is because it is a link or not a regular file, …`                                    |

To tell whether git tracks the file, init runs
`git ls-files --error-unmatch -- .gitignore` in the index root, with git's
repository-selection variables (`GIT_DIR`, `GIT_WORK_TREE` and the like) and
`GIT_CEILING_DIRECTORIES` removed and `GIT_DISCOVERY_ACROSS_FILESYSTEM=1`, so
git looks for the repository in every folder above the index root, across file
systems: an index root mounted on its own inside a checkout (a container
volume, a tmpfs) is still in that checkout. Outside a git repository the file
counts as untracked. A `.git` file naming a repository git cannot read (a
linked worktree whose main checkout moved, say) is not outside one, and the
file is left; git 2.55 and earlier word that case
`not a git repository: <path>`. Git looks past a `.git` it does not
recognize, whether a folder it may not read (mode `000`), a link to a
repository that is not there (on a disk that is not mounted, say) or a folder
without `HEAD`, and reports no repository in the same words as when there is
none, so the file counts as untracked there too. The entry is read without
following a link, and the new content is written to a new file in the index
root, named for this process (`.gitignore.<pid>.<random>.tmp`), and renamed
over the old entry, so nothing a link names is ever written and two inits
converting one folder at once never remove each other's file. Every case in
the table exits 0; an error reading or writing the file fails the command.
`sync`, `status`, `index` and a later `init` keep the file as it is.

```bash
codegraph init --local-only            # new project: index, .gitignore of a lone *
codegraph init . -y --local-only       # initialized project: convert, no reindex
```

---

## `codegraph skill` — install the agent skill into your agents

`codegraph skill` installs a bundled `SKILL.md` into each supported agent's skill
directory. The skill teaches the agent to use CodeGraph for code research and
project onboarding: reach for `codegraph_explore` before grep/read, use
`codegraph_node` instead of a plain file read on indexed source, inspect
`codegraph status` before lifecycle changes, run `codegraph init` when no usable
index exists, and use `codegraph sync` for ordinary manual catch-up.

Four actions:

```bash
codegraph skill install   --yes                         # install into all detected agents (global)
codegraph skill install   --target=claude,cursor --yes  # explicit target list
codegraph skill install   --target=auto --local         # project-local skill dirs
codegraph skill update                                  # version/+/- summary, then refresh
codegraph skill update    --diff                        # also show unified content diff
codegraph skill update    --dry-run --diff              # preview without writing files
codegraph skill update    --force                       # overwrite even locally-modified files
codegraph skill uninstall --target=claude --yes         # remove from one agent
codegraph skill status                                  # report state for all detected agents
codegraph skill status    --target=all                  # report state for every agent
```

Eleven of the fifteen install targets have a skill directory. `--target`
accepts those eleven agent ids (`claude`, `cursor`, `codex`, `opencode`,
`hermes`, `gemini`, `antigravity`, `kiro`, `trae`, `qoder`, `zuno`) plus
`auto`, `all`, and `none`. Zed and the three GitHub Copilot targets are valid
install targets but have **no skill directory** (MCP config only), so passing
them to `codegraph skill` is a no-op.
Default location is `--global`; pass `--local` to write into the project tree.
Hermes supports global only (no automatic project-scope for skills).

### Per-agent skill paths

| Agent       | Global skill dir                      | Local skill dir              |
| ----------- | ------------------------------------- | ---------------------------- |
| claude      | `~/.claude/skills/codegraph/`         | `.claude/skills/codegraph/`  |
| cursor      | `~/.cursor/skills/codegraph/`         | `.cursor/skills/codegraph/`  |
| codex       | `~/.agents/skills/codegraph/`         | `.agents/skills/codegraph/`  |
| opencode    | `~/.config/opencode/skill/codegraph/` | `.opencode/skill/codegraph/` |
| hermes      | `~/.hermes/skills/codegraph/`         | (global only)                |
| gemini      | `~/.gemini/skills/codegraph/`         | `.gemini/skills/codegraph/`  |
| antigravity | `~/.gemini/config/skills/codegraph/`  | `.agents/skills/codegraph/`  |
| kiro        | `~/.kiro/skills/codegraph/`           | `.kiro/skills/codegraph/`    |
| trae        | `Trae/User/skills/codegraph/`         | `.trae/skills/codegraph/`    |
| qoder       | `~/.agents/skills/codegraph/`         | `.qoder/skills/codegraph/`   |
| zuno        | `~/.agents/skills/codegraph/`         | `.agents/skills/codegraph/`  |

Note: opencode uses the singular `skill/` directory name (not `skills/`).
Codex, Antigravity, and Zuno may share `.agents/skills/` — writing more than one
of those targets to the same scope is idempotent (same content and hash). Zuno
uses the standard path intentionally because it already discovers that path;
installing a second copy under `zuno/skills` would make same-name lookup
ambiguous.

### Update semantics

`skill update` compares the installed file's content hash against the embedded
version using a git blob SHA-1:

- **Unchanged** — installed file matches the embedded version; nothing to do.
- **Update** — installed file was written by codegraph and is now outdated; the
  file is refreshed automatically.
- **Locally modified** — the file has been edited by hand (hash drifted from the
  recorded install hash); the file is **skipped** with a "locally modified — use
  `--force` to overwrite" note. Pass `--force` to overwrite anyway.

A small sidecar file (`.codegraph-skill.json`) next to `SKILL.md` records the
installed hash, version, and timestamp. Deleting the sidecar causes the update
check to treat the file as locally modified (conservative).

Before any write, `skill update` prints the installed-to-embedded version
transition and deterministic added/removed line counts. Add `--diff` for a
three-context unified diff. Add `--dry-run` to print the identical preview while
leaving both `SKILL.md` and its sidecar untouched. `skill status` includes the
same provenance, for example:

```text
Codex CLI: outdated (0.40.1 -> 0.47.0)
opencode: locally modified (base 0.40.1; embedded 0.47.0)
```

With `--local`, `skill status` reads a skill file only where a local install
would (see **Linked files** under
[`codegraph install`](#codegraph-install--uninstall--wire-up-ai-agents)): for
a `SKILL.md` or `.codegraph-skill.json` it leaves unread, the agent's line is
`left unread —` followed by the note install gives for that file.

The same `skill update` command also refreshes CodeGraph's marker-fenced
instructions for targets that install them: Claude Code, Codex CLI, opencode,
Gemini CLI, and Zuno. It follows the marker rules of
[`codegraph install`](#codegraph-install--uninstall--wire-up-ai-agents): only
the bytes between the first well-formed section's markers are replaced, in that
section's line breaks, a duplicate section is removed, a stray marker stays
text, and, in a file that reads as UTF-8, the user's instructions around the
section are kept byte for byte. A file that can't be read as UTF-8 text is
reported `Skipped (left unchanged)` with a note, with or without `--dry-run`.
An instructions file that is a link is written through it, as for
[`codegraph install`](#codegraph-install--uninstall--wire-up-ai-agents); one
the refresh can't write is reported `Failed (left unchanged)` with a note, the
other agents are still refreshed, and the command exits 1.
opencode's file gets opencode's section. For example:

```bash
codegraph skill update --target=zuno --global
# refreshes ~/.zuno/AGENTS.md by default
```

`--dry-run` previews this instructions action as well as the Skill change and
writes neither file. `--force` applies only to locally modified `SKILL.md`
content; the instructions block is already explicitly installer-managed by its
markers.

---

## `codegraph self-update` — upgrade in place from GitHub Releases

Detects your platform, downloads the matching
`codegraph-<version>-<target>.<ext>` asset from the
[Releases](https://github.com/sunerpy/codegraph-rust/releases) page, checks it
against the same release's `SHA256SUMS` and, when GitHub records one, the
asset's SHA-256 digest, and only then atomically replaces the current
executable. A plain `self-update` resolves the latest release directly and
upgrades in one run, regardless of how many versions behind you are.

```bash
codegraph self-update              # update to the latest release
codegraph self-update --check      # only report whether a newer version exists
codegraph self-update --force      # reinstall even if already current
codegraph self-update --tag vX.Y.Z # pin a specific release tag
```

The update fails and installs nothing when the release has no `SHA256SUMS`,
when `SHA256SUMS` has no entry for the archive, or when a digest disagrees with
the download, so `--tag` fails for releases published before `SHA256SUMS` was
added. These checks catch an archive corrupted or replaced in transit or on a
mirror. Both digests are published with the release itself, so a replaced
release passes them; to check who built an archive, download it and verify its
build provenance with `gh attestation verify` as shown under
[Prebuilt archives](../README.md#prebuilt-archives).

If codegraph lives on a root-owned path (e.g. `/usr/local/bin`), run with
appropriate privileges. Windows assets are `.zip`; if `self-update` cannot fetch
them automatically, reinstall via
`cargo install --git https://github.com/sunerpy/codegraph-rust codegraph-rs`.

---

## `codegraph context` — task context as Markdown or JSON

`codegraph context <task...>` builds what upstream's `codegraph context` builds
for a task: its entry points, the symbols around them, their code and the call
paths among them. The words of the task are joined with spaces. Scripts and
tools call it the way Memorix does:

```bash
codegraph context -p . --format json --max-nodes 8 --no-code "where is the token refreshed"
codegraph context "parseToken expiry handling" -p .
```

| Flag                         | Default                                                          | Meaning                   |
| ---------------------------- | ---------------------------------------------------------------- | ------------------------- |
| `-p/--path <PATH>`           | the current directory, or the nearest indexed directory above it | Project root              |
| `-f/--format markdown\|json` | `markdown`                                                       | Output format             |
| `-n/--max-nodes <N>`         | 20                                                               | Symbols at most           |
| `--no-code`                  | code blocks on                                                   | Leave the code blocks out |

The other limits are upstream's defaults and have no flag: 3 entry points, a
walk of one hop, and at most 5 code blocks of at most 1500 UTF-16 code units
each (a longer block is cut and ends with `... (truncated) ...`).

How the answer is built:

- **Entry points:** the first three results of the search `codegraph explore`
  runs for the same words (the high-value kinds, the identifier-segment
  seeds), with no score floor. Unlike explore, `context` keeps any path the
  task names as words of the query.
- **Subgraph:** explore's walk from the entry points, at context's limits:
  each class-like entry point's type hierarchy (its supertypes and its
  subtypes, past the one hop too, then the hierarchies of the types that
  brings in, at most `⌈N/4⌉` nodes and only the edges between the nodes it
  keeps), one hop over every edge kind onto the high-value kinds, the node
  budget, at most `max(5, ⌈0.2·N⌉)` nodes of one file, at most
  `max(3, ⌈0.15·N⌉)` nodes of test, example or fixture files unless the task
  mentions `test` or `spec`, then the `calls`,
  `extends`, `implements`, `references`, `overrides` and `navigates` edges
  among the kept nodes.
- **Code blocks:** the entry points, then the other functions and methods,
  then the other classes, in the subgraph's order. Source goes through the
  freshness check `codegraph node` uses: a file changed since the last sync
  gives no block, never one cut at the indexed lines, and a `warning:` line on
  stderr names it. A YAML or properties key gives its key alone, never the
  value on its line. A symbol in a file outside the project root gives no
  block, not even a key, and a `warning:` line on stderr names it
  ([Source outside the project root](mcp.md#source-outside-the-project-root)).
- **Call paths:** chains of three to six symbols along the `calls` edges
  between kept nodes that pass through at least two entry points, three at
  most. A hop a synthesis pass bridged reads
  `→[interface → impl @src/pdf-exporter.ts:5]`, in the wording of explore's
  Flow, and the footnote says so.
- **Low-confidence note:** when the task has two or more terms and no entry
  point is named in it as a distinctive identifier or carries two of its terms
  in its name or directory, the Markdown ends with
  `### ⚠️ Low-confidence match` and points to `codegraph_explore`,
  `codegraph_search` and `codegraph_files`. A distinctive identifier has an
  underscore, a digit or a capital after its first letter, or is a name in
  Han, kana or Hangul, which has no case to show it is one, so a task such as
  `注文処理 在庫確認` that names its entry points gets no note. For this rule the
  task's names with a letter outside ASCII are read whole (`état`, `寻路服务`), and a name
  that switches from Han, kana or Hangul to another script also by its parts
  (`NavMeshAgent类型` also names `NavMeshAgent` and `类型`).

Markdown has `## Code Context`, `**Query:**`, `### Entry Points` (generated
files last), `### Related Symbols` (up to ten other symbols outside generated
files, grouped by file), `### Code`, then `## Call paths` and the note.
`--format json` prints one object with `query`, `summary`, `entryPoints`,
`nodes`, `edges`, `codeBlocks`, `relatedFiles` and `stats`. A node has `id`,
`kind`, `name`, `qualifiedName`, `filePath`, `language`, `startLine`,
`endLine`, `signature`, `docstring`, `visibility`, `isExported`, `isAsync` and
`isStatic`; a missing `signature` or `docstring` leaves its key out and a
missing `visibility` is `null`. An edge has `source`, `target`, `kind`, `line`
and `column`, the last two left out when unknown. `relatedFiles` sorts by
UTF-16 code units and `stats.totalCodeSize` counts them. JSON carries neither
the call paths nor the note.

stdout holds the answer alone. Errors go to stderr with exit status 1:
`Unknown format "<x>" — use "markdown" or "json".` and
`--max-nodes expects a positive integer, got "<x>".`, both checked before the
project, then the shared lifecycle errors, which for a missing index begin
`CodeGraph not initialized in <path>`. `--max-nodes` reads its leading number
as JavaScript's `parseInt` does, so `5abc` is 5 and `1.9` is 1. A missing task
is a usage error (exit status 2). When the engine reports auto-sync recovering
or disabled, a `warning:` line says the context may be stale; stdout does not
change.

`context` is CLI-only, as upstream's is; there is no MCP context tool. Where
it differs from upstream's command, its entry points above all, is listed in
[KNOWN_DIFFS](upstream-sync/KNOWN_DIFFS.md#codegraph-context-tier-2-content-differences).

---

## `codegraph files` — list indexed files

Lists the files in the index (tree/flat/grouped/package). The filters are
independent and apply before any output format:

```bash
codegraph files -p .                            # all indexed files (tree)
codegraph files -p . --filter src/components     # only files UNDER this directory
codegraph files -p . --language gdscript         # only files of this language
codegraph files -p . --filter src --language go  # combine: Go files under src/
codegraph files -p . --no-tests                 # leave test files out
codegraph files -p . --format package           # by the package that owns each file
```

- **`--filter <DIR>`** — a **path-prefix** filter: keeps only files whose
  repo-relative path starts with `<DIR>` (a leading `./` is also matched). This
  is a directory filter, not a language filter (it is a faithful port of the
  upstream `--filter <dir>` flag and keeps that meaning).
- **`--language <LANG>`** — keeps only files whose language equals `<LANG>`,
  matching the exact names `status` prints (e.g. `gdscript`, `godot_scene`,
  `godot_resource`, `godot_project`, `python`, `rust`). The match is an exact,
  case-sensitive comparison; a `<LANG>` no file uses yields an empty result with
  no error and no hint.
- **`--tests` / `--no-tests`** — keep only the test files, or leave them out.
  A test file is one `files --json` marks `isTest` (below). Given both, the
  last one counts.
- **`--format package`** — groups the files by the package that owns them; see
  [Files by package](#files-by-package).

When the filters leave no file, the text formats print
`No files found matching the criteria.` and `--json` prints `[]`.

**Symbol count semantics.** The per-file "symbols" count shown by `files` is the
**live count of graph nodes for that file** (`COUNT(*)` over the `nodes` table),
so it stays consistent with what `search`/`callers`/`callees` see. This matters
for Godot `.tscn`/`.tres` files: their scene/resource marker nodes are added by
the framework resolver after the initial extractor, so the stored
`files.node_count` column (which records only the initial extractor's count) can
read `0` while the graph actually holds those nodes. `files` recomputes the
displayed count from the `nodes` table for display only — it never rewrites the
stored `files.node_count` column, so the golden output is unaffected.

`files --json` lists each file's `path`, `isTest`, `language`, `nodeCount`,
`size` and `errors`: the errors extraction recorded for it, such as a parse that
produced no symbols or a file over `max_file_size` (an empty array when it parsed
cleanly). A file the index could not read has `size` `-1` and the one error
`read failed: <kind>`
([source files the index cannot read](#source-files-the-index-cannot-read)).
`--json` ignores `--format`.

`isTest` is `true` for a file the
[default test reading](#the-default-test-reading) of `affected` counts as a test:
a name that reads as one (`test_foo.py`, `foo.spec.ts`, `FooTest.kt`) or a test
or test-support folder (`tests/`, `e2e/`, `mocks/`, `testdata/`). That section
lists the rules. `codegraph node <file>` says `· test file` after the path in
the header of a test file.

### Files by package

`--format package` groups the files by the nearest `package.json` or
`composer.json` above each one that names a package, so a monorepo splits into
its workspace members with no configuration:

```text
Files by Package (3 files, 2 packages):

@acme/web in packages/web (1 file):
  packages/web/src/app.ts (typescript, 2 symbols)

acme/api in packages/api (1 file):
  packages/api/src/Api.php (php, 2 symbols)

no owning package (1 file):
  tools/x.lua (lua, 2 symbols)
```

- A manifest names a package when its `name` is a non-blank string; the name is
  shown trimmed. A folder holding both manifests is settled by `package.json`.
  A manifest that names nothing (`{"type":"module"}`, a private root) does not
  stop the walk up to the project root. `Cargo.toml` and `pyproject.toml` are
  not read.
- Manifests are not indexed: each listing reads them from disk, so a renamed
  package shows without a re-index. A manifest is read only when its real path
  is inside the project, it is a regular file and it is no larger than
  `max_file_size`; a byte-order mark is ignored. A manifest that fails any of
  these, or is not JSON, names nothing, so a manifest reached through a link out
  of the project is never read.
- Packages are ordered by name, then by folder when two share a name, and the
  files of each by path. The files no manifest claims come last, under
  `no owning package`. The project root's own package reads `<name> (n files)`.
- `--filter` and the other filters apply first; a file left by `--filter`
  still finds its manifest above the filtered folder.

---

## `codegraph audit` — read-only Godot resource audit

`audit` is a separate, **read-only** analysis surface for Godot projects. It is
computed entirely from the existing graph plus on-disk existence checks — it adds
no extraction and writes no nodes/edges, so it is golden-neutral and never
perturbs `check` or any other output. It is its own subcommand (not a flag on
`check`), so `check`'s parser, `--help`, and output stay unchanged.

At least one mode flag is required:

```bash
codegraph audit --orphans -p .                 # .tres/.tscn resources nothing references
codegraph audit --dangling -p .                # path references whose target is missing on disk
codegraph audit --impact res://buff.tres -p .  # what references a given changed path
codegraph audit --orphans --dangling --json -p .   # combine modes; structured JSON output
codegraph audit --orphans --exclude addons/ -p .   # denoise: drop addons/ results
codegraph audit --dangling --include Data/ -p .    # narrow: keep only Data/ results
codegraph audit --impact res://player.gd --verify-plan --json -p .  # derived load/open plan
```

**`-p` is the project root, not a result filter.** `-p/--path` selects which
project to audit (consistent with every other subcommand). To narrow the
**results**, use the CLI-layer prefix filters:

- **`--include <PREFIX>`** — keep only results whose path is under `<PREFIX>`.
- **`--exclude <PREFIX>`** — drop results whose path is under `<PREFIX>`, e.g.
  `--exclude addons/` to denoise a Godot project's vendored plugin tree.

Both are repeatable and `/`-normalized; `--include` keeps a result if it matches
any include prefix, then `--exclude` drops any that match an exclude prefix. The
filters are applied in the CLI layer over the orphan / dangling / impact lists
(matching `filePath` for orphans, `fromFile` for dangling and impact rows); the
underlying graph functions stay pure, so the report is deterministic.

**How references resolve (why this is path-based).** Godot `.tres`/`.tscn`/
`project.godot` files have no tree-sitter grammar, so they get no `file:` graph
node, and their `ExtResource(...)` references stay in the `unresolved_refs` table
(they never become golden-compared `edges`). The audit therefore keys on the
resource's repo-relative **path** — the `files` row plus the path-shaped
`reference_name`s — not on incoming graph edges.

- **`--orphans`** — a `.tres`/`.tscn` whose path no reference names. Sorted by
  path. In `--json`, each orphan carries `reason` (`no_path_reference`),
  `confidence`, and an optional `note`. `confidence` is a **static** signal:
  `"low"` for Godot resource/scene files (whose inbound references can be
  data-driven numeric ids / DSL paths that static analysis does not follow, so
  "orphan" is not proof of zero use), `"high"` otherwise. It is a structural
  caveat, not a runtime guarantee.
- **`--dangling`** — a path-shaped reference (`reference_name` contains `/` and
  ends in `.tres`/`.tscn`/`.gd`/`.res`, or whose language is a Godot non-script
  language) whose target does not exist on disk under the project root.
  **Exclusion precedence:** (1) a normalized target under `.godot/` or `addons/`
  is excluded first (never dangling, regardless of disk state); (2) then a
  `godot:dynamic:` reference is excluded; (3) only the survivors get the
  disk-exists check. `--dangling` reports missing resource/script **paths**
  only — a reference must look like a path (contain `/`, or carry a resource
  extension) to be a candidate. A bare `[connection] method="_on_X"` signal
  handler name is not a path and is never reported, whether or not the handler
  method exists; signal-method resolution is out of scope.
- **`--impact <path>`** — the reverse-dependency list for a changed path: every
  reference whose normalized target equals it, plus any resolved incoming edges
  on that path's `file:` node (present for `.gd` / grammar-backed files). In
  `--json`, each affected site carries `fromFile`, `line`, `edgeKind`, `target`
  (the changed path, echoed onto every row), and an optional `edgeSubkind`.
  `edgeKind` surfaces the graph EDGE kind that links the site (`references` /
  `instantiates` for resolved edges; the reference's kind for unresolved refs) —
  it is the structural relation, not a domain-semantic label. `edgeSubkind` is a
  finer **structural** extraction label, present for Godot refs only:
  `script_attach`, `scene_instance`, `ext_resource`, `group_member`,
  `signal_method` (and the reserved `gdscript_load_path`). It records _how_ the
  reference was extracted, NOT a domain/business meaning. When `--impact`
  produces no affected sites for a Godot resource/script path, a `note` field
  (text and JSON) flags that data-driven numeric-id / DSL references are not
  included by default — so "nothing references X" is not proof of zero use.
- **`--verify-plan`** (used with `--impact`) — emits a derived
  `verifyPlan` view reshaping the impact result into a load/open plan:
  `{ changed, loadScripts: [res:// .gd], openScenes: [res:// .tscn], reasons:
[{file, line, edgeKind, edgeSubkind?}] }`. Pure CLI reshape of the impact
  data (no new graph queries); `reasons` carry `edgeSubkind` when present.

This is a static structural report. Runtime `ResourceLoader` load-verification
is out of scope (that is Godot MCP Pro's job).

---

## Symbol lookup failures and `--strict`

`callers`, `callees`, and `impact` require an exact symbol match. If the name
does not exist, they exit non-zero and suggest `codegraph search <name>` for
fuzzy search instead of silently substituting the highest-ranked result.
`--strict` retains its separate contract: after an exact match, an empty result
also exits non-zero.

A qualified name (one holding `::`, `.`, `/` or a single colon) is matched as
the MCP tools match it ([Tool Usage Notes](mcp.md#tool-usage-notes)). It must
end a definition's qualified name on a scope boundary, so `callers Format.Price`
selects `Format::Price` and never `LegacyFormat::Price`; a name holding a single
colon is matched as written first, so an Objective-C selector
(`callers initWithFrame:style:`) or a Kong admin route named by its qualified
name selects itself, as does any node whose qualified name is the whole name (an
Express route `examples/auth/index.js::GET:/login`, a file by its path), and
when that selects nothing each single colon reads as `::` in every language, so
`callers Account:deposit` selects `Account::deposit` and never
`OldAccount::deposit`, `callers pkg.mod:main` the Python function `main` of
`pkg/mod.py`, and `callers my_server:start` the Erlang `my_server::start/0`; in
Rust, Python, Go, Lua and Luau the leading qualifiers may name the definition's
folders or file (`callers kong.request.get_raw_path`, `callers net.http.fetch`);
a Go name may lead with its package (`uyuni.Discovery.refresh`, or
`gin.Context.Next` for a module's root package); a definition the search ranks
below its top 50 hits is still found by its name, which for a single colon read
as `::` is the part after the last colon (`callers Schema:validate` in Kong);
and a lower-case dotted name that Nix nodes answer (`launchd.user.agents`) names
the option's declaration and write sites. Before that matcher, a GDScript
`Class.member` whose `Class` is a `class_name` names the member in that class's
file alone, written `Class.member`, unless a node is named the whole query. When
that file defines no such member, or the name is written `Class::member`, the
name goes to the matcher, which reads a folder named for the class as a path
qualifier, as the MCP tools do: with `class_name Goblin` in
`enemies/Goblin/goblin.gd`, `callers Goblin.think` selects the `think` of the
helper script `enemies/Goblin/goblin_ai.gd`, and `callers Goblin::attack` both
files' `attack`. When the matcher names nothing, a qualified name is tried as a
bare name is, so a Godot resource path (`scenes/main.tscn`) still resolves. A
bare name selects the search's top 50 hits that are named exactly so, whose
qualified name is the name, or whose name ends with `.<name>` or `::<name>`; MCP
`codegraph_node` takes every definition of a bare name, so for a name defined
more than 50 times the CLI can list fewer. The CLI reads a Go file's `package`
clause only from a file inside the project, through its links, whose size and
modification time are the ones it was indexed with; after editing or checking
out a Go file, run `codegraph sync` before naming a symbol by its root package.

| Case                           | Default                              | `--strict` |
| ------------------------------ | ------------------------------------ | ---------- |
| No exact match (symbol absent) | Fails                                | Fails      |
| Exact match with results       | Succeeds                             | Succeeds   |
| Exact match with zero results  | Succeeds and prints the empty result | Fails      |

### Ancestor-index retargeting on mutating commands

`index`, `sync`, `uninit`, and `unlock` walk UP from the given path to find an
index, so running one inside an unindexed subdirectory operates on the nearest
indexed ANCESTOR. That is intentional — one index serves a whole tree — but it is
now announced on **stderr** instead of happening silently:

```
Warning: /repo/child has no CodeGraph index, so this command resolved to an
         ancestor index at /repo and will operate on THAT project, not on /repo/child.
         Run `codegraph init /repo/child` first if you meant to give it its own index.
```

It matters most for `uninit --force`, which would otherwise delete an index the
user never named. Stdout stays machine-readable and unchanged.

---

### `--file` — disambiguating same-named definitions

When two files define the same symbol, `callers` / `callees` / `impact` render
one section or blast radius per distinct `(filePath, qualifiedName)` definition;
same-definition overloads stay together. The backward-compatible top-level JSON
arrays remain an explicitly labelled union. A qualified name narrows first
(`callers Format.Price` selects `Format::Price` alone). `--file <FILE>` keeps
only the definition declared in that file:

```bash
codegraph callers target --file src/alpha.ts      # only alpha.ts's callers
codegraph callees target --file alpha.ts          # a trailing path suffix works
codegraph impact  target --file src/alpha.ts --json
```

The filter matches the whole project-relative path or any **segment-aligned**
trailing suffix, so `other.ts` never selects `my_other.ts`. Windows separators
and a leading `./` are normalized.

A filter that matches no definition does not fabricate an empty answer. It
falls back to all definitions and sets `filteredOut: true` plus a human-readable
`note`. JSON also exposes `targets`, `ambiguous`, `aggregation`, and
`definitions[]`; caller/callee definitions carry their own `total`, `limit`,
`truncated`, relation list, and contributing edges. The legacy top-level union
has the same three truncation fields. Human output says `Showing N of M` whenever
`--limit` hides rows.

---

## `callers` and `callees` — call-site lines

`callers` lists each caller once, at the lines its calls of the symbol sit on,
ascending and once each: the first ten, then `+N more`. These are the lines to
edit when the symbol changes. A caller whose edges carry no line is listed at
its declaration. `callees` lists each callee at its own declaration line, where
a call leads. A symbol that calls itself is listed among its own callers and
callees, marked `(calls itself)`:

```text
method      build
  src/report.ts:9, 10

function    busy
  src/busy.ts:4, 5, 6, 7, 8, 9, 10, 11, 12, 13, +20 more

method      walk (calls itself)
  src/report.ts:18
```

Under `--json`, each row of `definitions[].callers` or `definitions[].callees`
and of the top-level union also carries `lines`, every line its edges sit on
(for a callee, the lines the symbol calls it from), ascending and once each,
and `recursive`, `true` for the row of the symbol itself. Each definition's
`edges` keeps every edge, one per call site, where it kept the first edge of
each caller and kind before. The other fields are unchanged.

---

## `codegraph impact` — edge counts in `--json`

`impact --json` emits `symbol`, `depth`, `targets`, `ambiguous`, `aggregation`,
`file`, `filteredOut`, `note`, `definitions`, `nodeCount`, `edgeCount`,
`resourceEdgeCount`, `affected`, and `godotDynamic`, plus `truncated` when the
safety budget below cut the walk. Each definition contains
its own roots, affected set, edges, and counts; the top-level values remain their
deduplicated union. The two edge counts split like this:

- **`edgeCount`** — **all** impact edges: the graph-traversal edges reached from
  the matched symbols, **plus** the Godot static resource edges (a `.tscn` /
  `.tres` / `project.godot` referrer of the target file). It is the total, not
  the code-only figure.
- **`resourceEdgeCount`** — just the resource share of that total. Code edges are
  therefore `edgeCount - resourceEdgeCount`; no third field is needed.

The resource count comes from the same referrer set that gets appended to
`affected` — sorted, deduped, and restricted to files the graph traversal did not
already reach — so the count and the list can never contradict each other, and a
referrer that also has a real graph edge (a GDScript `preload`, say) is counted
once rather than twice. A pure-code target reports `resourceEdgeCount: 0` and an
`edgeCount` identical to what earlier versions produced.

This matters for Godot projects, where the referrers of a `.gd` script live in
resource files that have no tree-sitter grammar and so no graph edges of their
own. Such a target used to report `nodeCount: 13, edgeCount: 0` while listing 12
referrers under `affected`; it now reports `edgeCount: 12` with
`resourceEdgeCount: 12`. See [`godot.md`](godot.md#resource-audit-codegraph-audit).

### The safety budget

The walk from each declaration stops at 10,000 symbols and 50,000 edges, which
is not configurable. A definition with same-file overloads walks from each of
them and merges the walks with no further cap, so its answer can hold more
than 10,000 symbols (`codegraph_impact` holds the merged answer to the same
budget, see [`mcp.md`](mcp.md#tool-usage-notes)). Only a new symbol or a newly
recorded edge spends the budget; re-expanding a symbol from a nearer depth is
free, and `contains` edges into a dependent never take a slot. Each read is
ordered by edge kind, dependent, line and column before it spends the budget,
so the same graph is always cut the same way, and `affected` lists dependents
in that order. A cut walk prints one line on stderr, with or without `--json`:

```text
warning: Result truncated at the safety limit (10000 symbols or 50000 edges for the walk from each declaration). Narrow it with --file or a smaller --depth.
```

and `--json` sets `truncated: true` on each cut definition and at the top
level. An answer the budget did not cut has no `truncated` key. The Godot
resource referrers appended to `affected` are not part of the walk and do not
spend the budget.

---

## `callers`, `callees` and `impact` — files changed since the last index

These three commands print line numbers from the index. After a file is
edited, and before `codegraph sync` or a running daemon indexes it again, those
lines can point at other code. Each command therefore checks the files whose
lines its answer shows: the file of each definition and of each listed row. The
check is the one the MCP tools make before they serve source. A file with the
size and millisecond modification time the index keeps is unchanged and is not
read. Otherwise its content hash decides, so a file written again with the same
bytes is not a change. A file that changed or is gone is named in one warning
line on stderr, with or without `--json`, and so is one whose size or
modification time differs and that cannot be read, such as a directory in its
place:

```text
warning: src/direct.ts changed on disk after it was last indexed, so line numbers from it may be off; run `codegraph sync` to update the index
warning: 2 files changed on disk after they were last indexed (src/helper.ts, src/direct.ts), so line numbers from them may be off; run `codegraph sync` to update the index
```

The files are named in this order: first the files of the definitions, in the
order of `targets`, then those of the rows. Text output can print them in
another order: it shows each definition followed by its rows, and `impact`
lists its rows by file name. Past five, the line names the first five and
counts the rest (`… and 3 more`). A path is written as text output writes it
([escaped control characters](#color-and-progress-output)). Nothing else
changes: stdout holds the same answer, and the exit status is the same. A
stored path that leads outside the project root, itself or through a link, is
never read and is not flagged.

Since size and modification time decide first, a file that cannot be read but
still has the size and modification time the index keeps is taken as unchanged.
The MCP tools read every file they serve, so they report such a file as
possibly changed.

Under `--json`, every entry that carries a `filePath` also carries
`changedOnDisk`: `true` when that file changed on disk since it was last
indexed, `false` otherwise. Those entries are each of `targets`, each
`definitions[].definition`, each row of `definitions[].callers`,
`definitions[].callees` or `definitions[].affected`, and each row of the
top-level `callers`, `callees` or `affected` list. The other fields are
unchanged.

---

## `codegraph implementations` — types that implement or extend a type

`codegraph implementations <symbol>` lists the types that implement or extend a
trait, interface or class. It answers the question a call through a trait or
interface raises, which `impact` answers only among every dependent and test of
the type.

```bash
codegraph implementations Store -p .                 # the direct implementors
codegraph implementations Shape -p . --depth 2       # and their subtypes
codegraph implementations Store -p . --file api/src/lib.rs --json
```

The symbol is looked up as `callers` and `impact` look it up
([Symbol lookup failures](#symbol-lookup-failures-and---strict)): an unknown
name exits non-zero with the same message, same-named definitions are answered
one by one, and `--file` keeps one of them, falling back to all of them with a
`note` when it matches none
([`--file`](#--file--disambiguating-same-named-definitions)). Only a
definition that can have subtypes is answered: a class, interface, struct,
trait, protocol, enum, type alias or union. A name with no such definition is
answered with one sentence and exit status 0, such as
`"measure" is function measure (typescript) - ts/shapes.ts:4 - not a type something can implement or extend.`;
under `--json` that sentence is the `note` of an answer with no definitions.

Each definition's subtypes come from the type-hierarchy walk the viewer draws:
`extends` and `implements` edges followed inward, breadth-first, so every
subtype at one level comes before the next level. `--depth` (1 to 6, default 1;
0 counts as 1 and a value above 6 as 6; a negative value, or one that is not a
whole number, is a usage error) sets how many levels are listed, and 1 lists
the direct implementors. A type that both extends and implements the one asked
about is listed once, as `extends`. The walk stops at 400 subtypes or 6 levels;
an answer it cut ends with `…the walk stops at 400 subtypes or 6 levels; more
exist.`, and `--json` sets `bounded: true` on that definition. The text answer
has a header for each definition and a line for each subtype:

```text
Implementations of trait Store (rust) - api/src/lib.rs:1 - 2 direct:

  struct      MockStore  implements  store-real/src/lib.rs:8  [test]
  struct      RealStore  implements  store-real/src/lib.rs:2
```

From depth 2 on, a line is indented two spaces per level and names the
supertype it is reached through (`extends Square`), and the header counts the
subtypes listed (`2 direct, 3 within 2 levels`). `[synthesized]` marks a subtype
whose edge a resolver inferred rather than parsed, such as a Go type that
implements an interface without naming it. `--json` emits `symbol`, `depth`,
`targets`, `ambiguous`, `file`, `filteredOut`, `note` and `definitions`. Each
definition holds `definition`, `roots`, `directSubtypes`, `bounded` and
`implementations`, whose rows carry `name`, `kind`, `filePath`, `startLine`,
`qualifiedName`, `language`, `relation`, `depth`, `via` (from depth 2 on),
`test` and `synthesized`.

`[test]` (`"test": true`) marks test code, read as explore's blast radius reads
a caller ([`mcp.md`](mcp.md#tool-usage-notes)): a file that the engine's wide
test reading counts as a test or example, a qualified name with a test scope,
or, in Rust, a type inside a module declared under `#[cfg(test)]`, or
`#[cfg(all(…))]` with `test` among its conditions, whether the module is inline
or a module file its parent declares so. The Rust reading reads a file only
when it lies inside the project through its links, is within the project's
`indexing.max_file_size` and at most 256 KiB, and is the file the index holds:
one with the size and modification time it was indexed with or, failing that,
with the content hash, as in the
[line drift check](#callers-callees-and-impact--files-changed-since-the-last-index),
so a file written again with the same bytes is still read. A file whose
content changed since the last sync, one a link takes outside the project, or
a larger one is judged by its path and qualified name alone. A file over
`indexing.max_file_size` is indexed as a size stamp without its content, so a
module file its parent declares under `#[cfg(test)]` is judged by its own path
when the parent is over that limit, as explore's blast radius judges it, with
or without a touch of the parent. After an edit, a mock in a test module is
marked again once `codegraph sync` has run.

The command opens the index read-only and lists what the index holds. A
TypeScript interface that extends another interface, and a JavaScript class
that extends another class, are listed as its subtypes with the relation
`extends`, as a TypeScript class that extends a class is.

---

## `codegraph affected` — which files count as tests

`affected <files...>` follows the files that depend on the changed ones, up to
`--depth` levels (5 by default), and prints JSON: `affectedFiles` lists them
all and `affectedTests` the tests among them, a changed file that is a test
included. The walk stops at a process boundary unless `--cross-tier` is given
([links across a process boundary](#links-across-a-process-boundary)). A file
counts as a test by the [default test reading](#the-default-test-reading) or,
with `--filter <GLOB>`, by the glob alone. The glob is matched against the whole
stored path, which always uses `/`:

| `--filter`                      | Matches                                                                  | Does not match                                |
| ------------------------------- | ------------------------------------------------------------------------ | --------------------------------------------- |
| `test_*.py` (no `/`)            | the file name, at any depth: `test_a.py`, `tests/unit/test_a.py`         | `tests/unit/a_test.py`, `tests/test_a.py.bak` |
| `e2e/*.spec.ts`                 | from any folder boundary: `e2e/a.spec.ts`, `apps/web/e2e/a.spec.ts`      | `xe2e/a.spec.ts`, `e2e/flows/a.spec.ts`       |
| `tests/**/*.py`                 | `tests/a.py`, `tests/unit/deep/a.py`, `other/tests/a.py`                 | `tests.py`, `contests/a.py`                   |
| `/tests/*.py` or `./tests/*.py` | from the project root only: `tests/a.py`                                 | `other/tests/a.py`, `tests/unit/a.py`         |
| `tests/`                        | everything under any `tests/` folder: `tests/a.py`, `other/tests/b/c.md` | `tests.py`, `contests/a.py`                   |

`*`, `?` and every class stay inside one folder: none of them matches a `/`,
not a class that leaves out its members (`[!a]`, `[^a]`), nor one that names
it (`[/]`, or the range `[.-0]`). A POSIX class inside the brackets, as in
`[[:digit:]]`, is the characters it names. A `**` that is a whole folder name,
as in `tests/**/*.py` or `tests/**`, crosses any number of folders, none
included; one beside other characters, as in `tests/**.py`, is a `*`. A name that starts with a dot is matched like any
other, and upper and lower case differ. `?` and a class such as `[abc]` or
`[!a]` match one byte, not one character, so they are reliable for ASCII names
only: `src/?.ts` does not match `src/é.ts`, whose `é` takes two bytes in UTF-8,
`src/??.ts` does, and `[é]` matches neither.

A `[...]` or `{...}` matches two ways: as glob syntax, where `[abc]` is one of
the letters, `[!abc]` or `[^abc]` any other character but `/`, and `{a,b}`
either word, and as the characters themselves. Read as the characters
themselves, everything from a `[` or `{` to the `]` or `}` that closes it is
literal, a `*`, `?` or `,` inside included, and so is everything after a `[`
or `{` that nothing closes. A class closes at its first `]`, but for a `]`
right after its `[`, or after its `!` or `^`, which is a member. So
`src/routes/[slug]/` takes everything under a folder named `[slug]`, as
SvelteKit names a route, `[*]` matches a `*` or the name `[*]` and no other
name in brackets, such as a Next.js route folder `[id]`, and a stored path is
its own filter. Each reading covers the whole glob: `[ab]{c,d}` matches `ac`
and the name `[ab]{c,d}`, but not `[ab]c`. A glob with a `{` or a `}` that has
no pair, an inverted range such as `[z-a]`, or braces nested too deeply to
compile has the literal reading only. Braces nested more than 100 deep are
never compiled as glob syntax; when every level holds both a comma and more
than the next pair of braces, as in `{a,b{a,b{…}}}`, the regex they compile to
reaches its own nesting limit sooner, past 83 levels. A `[` that no `]` closes
is literal.

A `\` reads as `/`, as Windows writes a path, so `tests\*.py` is `tests/*.py`
on every platform. The glob therefore has no escape character; `[*]` matches a
literal `*`. The filter reads an escaped control character back as every path
argument does ([path arguments](#color-and-progress-output)).

`--filter ""` is no filter: the default reading decides. Otherwise the filter
is used as given, not trimmed. One that ends with a line break (CR or LF), such
as the CR that `"$(cat file)"` keeps from a file with CRLF line endings, stops
the command before it reads the project: it exits 1 with
`Error: invalid --filter glob "tests/**/*.py\u{000D}": it ends with a line break (CR or LF), such as the CR a line read from a file with CRLF line endings keeps`.
No stored path ends with a line break: a file whose name does is not indexed.
A line break anywhere else is part of the glob, as a stored name can hold one,
at its start too. A glob too long to compile stops the command the same way,
ending in `too long to compile`.

These rules replaced a matcher that compared the glob with the whole path from
the project root and let `*` cross `/`, so a filter written for it can answer
differently:

- `tests/*` took every file below the root's `tests/` folder, at any depth. It
  now takes the files directly in any `tests/` folder; `/tests/` gives the old
  answer.
- `tests/**/*.py` missed the files directly in `tests/`, a changed one
  included, and those under `other/tests/`. It takes them now.
- `e2e/*.spec.ts` matched below the root's `e2e/` at any depth. It now
  matches `apps/web/e2e/a.spec.ts` too, but no longer `e2e/flows/a.spec.ts`;
  `e2e/**/*.spec.ts` takes both, and `/e2e/*.spec.ts` keeps to the root's
  folder.
- A pattern without a `/`, such as `test_*.py`, matched only from the root,
  and one that starts with `/` or `./`, or ends with `/`, matched nothing.
- A `[...]` or `{...}` matched its characters, a `*` or `?` between them still
  a wildcard. It now also matches as a class or as alternatives, so
  `src/[ab].ts` takes `src/a.ts` as well, and a `*` or `?` between them is a
  character in the literal reading: `pages/[*]/*.test.tsx` no longer takes
  `pages/[id]/a.test.tsx`.
- `--filter ""` counted no file as a test. It is now no filter.
- A filter that ends with a line break matched no stored path. It now stops
  the command with the error above.

### Links across a process boundary

By default the walk does not follow a link whose stored metadata carries a
`tier`: a client's HTTP call onto the route that serves it, and a socket event
between a client and its server, in either direction. A test on the other side
of such a link mocks that boundary, so a change to a route selects the server's
tests and not those of a client that calls it. `--cross-tier` follows these
links as well. Every other link between files is followed either way, among
them a queue job onto its consumer and an in-process event onto its handler,
which carry no `tier`. Upstream's links for those carry none either, so its
`affected` follows them by default too, although its `--cross-tier` help names
them. Only `affected` stops at the boundary: the file view of `codegraph node`
and `codegraph_node`, dead-code detection and the viewer's file details still
count every link as a dependent.

Before, `affected` always followed these links, as `--cross-tier` does now. In
a project where the index links a client to its server, the default
`affectedTests`, `affectedFiles` and `totalDependentsTraversed` of a change no
longer count the files reached only through such a link; `--cross-tier` gives
the old answer.

### The default test reading

Without `--filter`, a file counts as a test when its name reads as one
(`test_foo.py`, `foo_test.go`, `foo.spec.ts`, `foo_unittest.cc`, `FooTest.kt`,
`BarTests.swift`) or it is under a test or test-support folder: `test/`,
`tests/`, `spec/`, `specs/` and `e2e/` at any depth; `__tests__/`, `testlib/`
and `testing/` below another folder (a file anywhere under a top-level
`__tests__/` or `testing/` is not a test, as upstream); and test-support folders
such as `testdata/`, `testutil/`, `fakes/`, `mocks/`, `__mocks__/`, `stubs/` or
a `*-test` module. Case does not matter in these folder names, in a `test_`
prefix or in a suffix after a `.`, `_` or `-`: `Tests/` and `TESTS/` count as
`tests/` does, and `Foo.Spec.js` as `foo.spec.js`. A file under a CamelCase
source-set folder whose name ends in `Test`, `Tests` or `Spec`, such as
`androidTest/`, `jvmTest/` or `MyLibTests/`, is a test too. A unit-test folder,
`unittests/` or one named `<name>_unittest/`, `<name>-unittest/`,
`<name>_unittests/` or `<name>-unittests/`, counts too, as upstream's (#2484); a
bare `unittest/` does not.

This reading replaced one that took a name holding `.test.`, `.spec.`, `_test.`
or `_unittest.` anywhere and the `test/`, `tests/`, `__tests__/`, `spec/` and
`e2e/` folders at any depth, each in lower case only, so `Tests/` was no test
folder to it. The default `affectedTests` now also holds, for example, a
`test_util.py` or a `FooTest.kt` outside a test folder and the files under
`specs/`, `testdata/`, `fakes/`, `mocks/` or `Tests/`. It no longer holds a file
anywhere under a top-level `__tests__/` folder whose name does not read as a
test, or one such as
`a.test.helpers.js`, whose `.test.` does not end its name before the extension.

The walk does not go on past a file it counts as a test, as upstream's does
not, so the new reading also moves where the walk stops, and the default
result changes in both directions. A file under `mocks/`, `fakes/`,
`testdata/`, `testutil/`, `stubs/`, a `testing/` below another folder or a
`*-test` module is a test now, and so is a production file whose name reads as
one, such as `ConnectionSpec.js`, `IndexSpecs.java` or `useTests.ts`. The walk
stops at such a file: a test that reaches the change only through it is no
longer selected, and a change to the file itself selects only that file. A
helper anywhere under a top-level `__tests__/` folder goes the other way: it is
no test now, so the walk goes on through it and selects the tests that use it,
where it selected the helper before. To keep the walk going through such
files, as it did before, give `--filter` a glob that names only the project's
tests, such as `*.test.js`: the walk then stops only at the files the glob
matches.

---

## `codegraph cycles` — circular imports between files

`cycles` lists the groups of files that all import each other, directly or
through other files. A group is a strongly connected component of the file
import graph: two files that import each other are a group of two, and a knot
that several loops run through is one group holding every file in it. Only
`imports` edges count, the edges import resolution makes from an import
statement. An interface call that reaches a test's fake, two pages that link
to each other and the files of one Go package that call each other are not
circular imports.

```bash
codegraph cycles -p .            # one line per group, its first 12 files
codegraph cycles -p . --json     # {"count": N, "cycles": [[file, ...], ...]}, every file
codegraph cycles -p . || exit 1  # a pre-commit or CI check
```

The command exits 1 when there is a group and 0 when there is none, with the
whole report on stdout either way. An error, such as a project without an
index, exits 1 too, with its message on stderr and nothing on stdout. It opens
the index read-only and takes the project with `-p/--path`, the current
directory by default. Files are sorted inside a group by UTF-16 code units, as
upstream sorts them, and groups by size, then by first file under the port's
locale order, so the report does not depend on the order the index stores its
edges in. A group whose first file starts with a non-ASCII letter or mark can
sit elsewhere in the list than upstream's ICU order puts it. The text of a project with
two groups:

```text
Circular imports: 2 groups, 5 files

  1. 2 files: src/x.ts, src/y.ts
  2. 3 files: src/a.ts, src/b.ts, src/c.ts
```

A group of more than 12 files ends its line with
`... and N more (--json lists them all)`. A project without circular imports
prints `No circular imports found`.

`check` answers a different question. It and the MCP tool `codegraph_check`
walk every cross-file edge kind except `contains`, calls and references
included, report one list per loop their walk closes, and exit 0. `cycles`
reads imports only and reports one group per knot. The viewer's map lists the
same groups as `cycles` when it shows the whole repository. Under a narrower
root it finds the groups again among the imports whose two files are both under
that root, so a group that runs through a file outside the root keeps only the
files that still import each other in a circle inside it, and can shrink, split
or drop out.

A loop through a barrel file is reported without the barrel. The index holds
no edge from a file that re-exports (`export * from './a'`) to the module it
re-exports; an import from the barrel gets an edge to the barrel and one to the
module that declares the name. When `src/index.ts` re-exports `./a`, `src/a.ts`
imports `./helper` and `src/helper.ts` imports `a` from `./index`, the group is
`src/a.ts` and `src/helper.ts`, without `src/index.ts`.

---

## `codegraph export` — whole-graph export + centrality

Exports the entire code graph as **NetworkX node-link JSON**
(`{directed, multigraph, graph, nodes, links, edges}`).

```bash
codegraph export --path . --out graph.json   # with deterministic centrality (default)
codegraph export --path .                    # print to stdout
codegraph export --path . --no-centrality    # skip the PageRank pass (faster on huge graphs)
```

**Node fields:** `id`, `label` (=name), `kind`, `file_type` (`File` -> `"file"`,
other symbols -> `"code"`), `source_file` (=file_path), `qualified_name`,
`language`, `start_line`, `end_line`, `signature`; with centrality, also
`pagerank`, `god_score` (=pagerank), `in_degree`, `out_degree`.

**Edge fields** (under both `links` and `edges`): `source`, `target`,
`relation` (=kind), `kind`, `line`, `metadata`.

Centrality is a deterministic pure-Rust PageRank (damping 0.85, 30 iterations,
id-sorted order — byte-reproducible), computed over dependency edges only
(excluding structural `contains` edges). Higher `god_score` = more central
("god node"), i.e. higher change-risk and read priority.

---

## `codegraph completions` — shell completions

Generates shell completion scripts. Without `--install`, the script prints to
stdout so you can pipe or redirect it wherever you want. With `--install`, the
command writes the script to the standard per-shell location and tells you where.

```bash
codegraph completions bash        # print to stdout
codegraph completions zsh
codegraph completions fish
codegraph completions powershell
codegraph completions elvish

codegraph completions bash --install        # write to the standard location + report path
codegraph completions zsh --install
codegraph completions fish --install
codegraph completions powershell --install
codegraph completions elvish --install
```

`--install` is **idempotent** — re-running it overwrites the completion file in
place and never adds duplicate lines to any rc or profile file. Safe to run again
after a codegraph upgrade.

The design writes a **completion file** and, where needed, a single
**source/dot-source reference** in the shell rc — it does not paste the full
completion script inline into rc files. This keeps rc files small, makes upgrades
a simple file-overwrite, and avoids the PowerShell `UsingMustBeAtStartOfScript`
error that fires when `using namespace` lines land in the middle of a non-empty
`$PROFILE` (see the PowerShell section below).

### Bash

**One command:**

```bash
codegraph completions bash --install
```

Writes to `${XDG_DATA_HOME:-~/.local/share}/bash-completion/completions/codegraph`.
The bash-completion package auto-loads every file in that directory — no `.bashrc`
edit required. Open a new shell and Tab completion works.

**Manual fallback:**

```bash
codegraph completions bash > ~/.local/share/bash-completion/completions/codegraph
```

Or, for the current session only (not persisted across reboots):

```bash
source <(codegraph completions bash)
```

### Zsh

**One command:**

```bash
codegraph completions zsh --install
```

Writes to `~/.zfunc/_codegraph`. If `~/.zfunc` is not yet on your `$fpath`, add
this line to `~/.zshrc` **before** the `compinit` call (the command reminds you
if it detects it's missing):

```zsh
fpath+=~/.zfunc
```

Then open a new shell or run `exec zsh`.

**Manual fallback:**

```bash
codegraph completions zsh > ~/.zfunc/_codegraph
# then ensure fpath+=~/.zfunc is in ~/.zshrc before compinit
```

### Fish

**One command:**

```bash
codegraph completions fish --install
```

Writes to `~/.config/fish/completions/codegraph.fish`. Fish auto-loads every
file in that directory — no `config.fish` edit needed. Open a new shell and Tab
completion works immediately.

**Manual fallback:**

```bash
codegraph completions fish > ~/.config/fish/completions/codegraph.fish
```

### PowerShell

**One command:**

```powershell
codegraph completions powershell --install
```

This does two things:

1. Writes the completion script to a **separate file**:
   `%LOCALAPPDATA%\codegraph\completion.ps1`
2. Appends a single idempotent dot-source line to `$PROFILE`:
   `. "<absolute-path-to-completion.ps1>"`

Re-running keeps exactly one dot-source line in `$PROFILE`.

**Why a separate file, not inline?** The script generated by clap_complete begins
with `using namespace System.Management.Automation`. PowerShell requires `using`
statements at the very start of a script; appending them to a non-empty `$PROFILE`
raises `UsingMustBeAtStartOfScript`. Writing to a separate `.ps1` file (where
`using` is legal at the file's start) and dot-sourcing it sidesteps this entirely.

**Manual fallback:**

```powershell
# 1. Write the script to its own file
codegraph completions powershell > "$env:LOCALAPPDATA\codegraph\completion.ps1"

# 2. Add a dot-source line to $PROFILE (run once)
Add-Content $PROFILE "`n. `"$env:LOCALAPPDATA\codegraph\completion.ps1`""
```

**Tab-completion tip:** PowerShell's default Tab key cycles through candidates one
at a time. To get a menu listing all options at once, press `Ctrl+Space`, or add
this to `$PROFILE`:

```powershell
Set-PSReadLineKeyHandler -Key Tab -Function MenuComplete
```

### Elvish

**One command:**

```bash
codegraph completions elvish --install
```

Writes to `~/.config/codegraph/completion.elv`. Elvish does not have an
auto-load directory for completions, so you need to source the file manually.
Add this line to `~/.config/elvish/rc.elv`:

```elvish
eval (slurp < ~/.config/codegraph/completion.elv)
```

**Manual fallback:**

```bash
codegraph completions elvish > ~/.config/codegraph/completion.elv
# then add: eval (slurp < ~/.config/codegraph/completion.elv) to ~/.config/elvish/rc.elv
```

---

## `codegraph http` — list and stop detached HTTP MCP servers

Each `serve --http` server registers itself under its bind address in a global
registry: `CODEGRAPH_HTTP_REGISTRY_DIR` when set, otherwise
`$XDG_STATE_HOME/codegraph/http`, `~/.local/state/codegraph/http`, or
`%LOCALAPPDATA%\codegraph\http` on Windows. `codegraph http` reads it back:

```bash
codegraph http list            # ADDR, PID, MODE, PROJECT, STARTED, LOG
codegraph http status [addr]   # one server's details, or the list and a count
codegraph http stop <addr>     # stop the server on <addr>
```

An entry whose pid is dead is removed as the registry is read. A live pid is not
enough either: once a server is gone, the OS can give its pid to another
program. Each command therefore asks the OS what the pid runs, for at most 2 s
(Linux reads `/proc`, other Unix systems run `ps`, and Windows reads the image
name and creation time but no command line). The pid counts as the registered
server when its executable's file name starts with `codegraph`, its command line,
where the OS gives one, runs `serve --http`, and it started when the entry says.
On Linux an entry records the boot its server started in (`bootId`) and its start
in clock ticks after that boot (`startTicks`), and the pid must match both, so
setting the wall clock does not change the answer. Elsewhere, and for an entry
without them, the pid's start time, where the OS gives one, must be no more than
2 s after the entry's `startedAt`.

- `list` and `status` leave out an entry whose pid is provably not that server,
  and keep the entry on disk. An entry whose pid the OS tells nothing about is
  listed.
- `stop` signals only the registered server (SIGTERM on Unix, `TerminateProcess`
  on Windows), waits up to 5 s for it to exit, and removes its entry. A pid that
  runs another program, or a CodeGraph process that started too late to be the
  registered server, gets no signal: `stop` removes the entry and says why, as in
  ``Process <pid> runs `<command>`, which is not a CodeGraph HTTP server; it was sent no signal.``
  A pid the OS tells nothing about gets no signal and keeps its entry; `stop`
  prints the pid, `kill <pid>` (on Windows `taskkill /PID <pid> /F`) for the
  server, and the entry's path to delete if the process is not the server.

Every branch exits 0, including `No HTTP MCP server running on <addr>.`

---

## `codegraph mcp list` — see the running stdio MCP servers

`serve --mcp` runs in the foreground, so several stdio MCP processes can be alive
at once — one per client window — with nothing tying them to a project directory.
Each foreground `serve --mcp` registers itself in a global, PID-keyed registry, and
`mcp list` reads it back:

```bash
codegraph mcp list          # table
codegraph mcp list --json   # machine-readable
```

The table columns are `PID`, `STARTED`, `VERSION`, `LAUNCH PROJECT`.
`LAUNCH PROJECT` is last and never truncated — it is the field a human reads to
recognize a stale row. A server launched without `--path` (the Kiro / Qoder shape)
shows `<none>`.

`LAUNCH PROJECT` is the `--path` the server started with. Such a server answers
only for its project ([`mcp.md`](mcp.md#a-server-started-with---path)): the
index `--path` resolves to, or, for a `--path` such as the home directory, the
workspace root it adopts from its client. A server shown as `<none>`, or one of
an older codegraph, reaches any indexed project a client's absolute
`projectPath` names. Nothing in the CLI filters on this field; it is there to
tell rows apart.

Two other renderings:

- Nothing registered: `No stdio MCP servers registered.` plus a note that older
  codegraph versions do not register at all, so they never appear here — find
  those with your OS process tools.
- Registry unreadable: `registry unavailable at <path>: <error>` plus the same
  process-tool fallback. A missing directory is **not** an outage; it is the
  normal state before the first `serve --mcp` ever runs, and renders as the empty
  case above.

**Every branch exits 0**, the outage included. This is a diagnostic command, and
failing it while someone is debugging would only get in the way.

`--json` output always carries `servers` as an array, so a consumer never has to
branch on shape:

```jsonc
{
  "servers": [
    {
      "pid": 41287,
      "project": "/w/proj",
      "startedAt": 1753900000000,
      "transport": "stdio",
      "version": "0.41.0",
    },
  ],
}
```

`project` is the launch `--path` and is omitted entirely when the server was
started without one. On an outage the array is empty and an extra
`registryUnavailable` key appears:

```jsonc
{ "servers": [], "registryUnavailable": { "path": "…/codegraph/mcp", "error": "…" } }
```

**Why there is no `codegraph mcp stop`.** The HTTP registry is keyed by bind
address and does offer `http stop`; this one is keyed by PID, and that difference
is the whole reason. An entry that outlived a crash names a PID the OS may since
have handed to an unrelated process, and codegraph has no portable way to prove
process instance identity — the daemon lock is an atomic-create placeholder plus a
recorded PID, not an OS advisory lock. Terminating by registered PID could kill an
innocent process, so `list` leaves the decision to a human: it asks you to confirm
the PID really is codegraph (`ps -p <pid> -o command=` on unix,
`tasklist /FI "PID eq <pid>"` on Windows) and only then offers the stop command
(`kill <pid>` on unix, `taskkill /PID <pid> /F` on Windows). A listed row means
"registered, and that PID is alive" — never "that PID is proven to be codegraph".
A `stop` subcommand is gated on landing instance-identity verification first, not
on anything else. Closing the client that launched the server is cleaner than
either way.

**`index` pre-warning.** Before rebuilding an index — a destructive step that
deletes `codegraph.db`, `-wal`, and `-shm` — `codegraph index` checks the same
registry and warns when **any** stdio server is registered, naming each PID, its
launch project, and the stop command. A process still holding those files makes
the delete fail; that is the Windows-only failure mode, since unix can unlink an
open file. The warning goes to stderr, respects `-q/--quiet`, never changes the
exit code, and is silent when the registry holds nothing. The same guidance is
appended when the delete does fail.

The warning deliberately does **not** narrow to servers whose launch project
contains the one being rebuilt. A server started without `--path`, or one of an
older codegraph, can be asked to open any indexed project, and a launch at the
home directory answers for the root its client reports, so narrowing would hide
the holder in exactly the case the check exists for — a server launched
elsewhere that a client has since pointed at this project. It is
observability, not a fix: registries only see servers that register, so an absent
holder is still not proof there is none.

## `codegraph ui` — browser viewer

`codegraph ui [path]` serves a local, read-only reader of the project's
existing index on `127.0.0.1` and opens it in the browser. It never indexes or
syncs; the one thing it writes is a trail a reader saves, under the index root's
`ui/trails/` (`--read-only` refuses that too). Without `--port` it takes 4747 or
the next free of the 20 ports after it; an explicit `--port` never moves.
`CODEGRAPH_BROWSER` picks the browser, `--no-open` prints the URL only.

`--host <IP>` listens on another address (`0.0.0.0` or `::` for every
interface, which needs an `--allowed-host`), `--allowed-host <HOST[:PORT]>`
names a host clients use, and `--frame-ancestors <SOURCE>` lets another page
frame the viewer; both repeat. Off loopback, or with either of the last two, the
viewer wants a token: the printed URL carries it, the browser trades it for a
cookie, and scripts send `Authorization: Bearer <token>`. Such a URL opens in
the browser only with `--open`. `--auth token` asks for the token anywhere;
`--auth none` asks for none anywhere and makes the viewer read-only, with a
warning on stderr. The rules, the token flow and the risks of plain HTTP are in
[Serving to other machines](ui.md#serving-to-other-machines).

`ui` and its alias `web` are listed in `--help`. Earlier releases needed
`CODEGRAPH_UI=1`; it is now ignored. The boundary, the live channel, the API and
the differences from upstream are documented in [the viewer reference](ui.md).

## `codegraph status` — files missing their symbols

A content-hash comparison calls a file up to date even when its stored row holds
none of its symbols, so `status` also reads the stored rows (upstream #2336).
`status --json` reports three counts under `index`:

- `filesNeedingReindex`: files stored with no nodes and no recorded reason.
  Every parse stores at least the file node, so such a row was wiped; a
  hash-based `sync` does not revisit it, and `codegraph index` rebuilds it.
- `filesWithParseErrors`: files whose recorded parse failure left them without
  symbols. They stay that way until the file or the parser changes;
  `codegraph files --json` shows the errors.
- `filesWithReadErrors`: files the index could not read, in any language
  ([source files the index cannot read](#source-files-the-index-cannot-read)).
  Every `sync` reads them again and indexes each one once a read succeeds.

A file over `max_file_size` and a file-level-only language (YAML, Twig,
properties, Godot scenes, resources and project files) are empty on purpose and
are counted in neither of the first two groups. When such a file could not be
read, it counts in `filesWithReadErrors` like any other. Human output names up
to three files of each group in a warning, and says the index is up to date only
when all three groups are empty and no change is pending. `codegraph_status`
gives the same warnings ([MCP reference](mcp.md#tool-usage-notes)).

A language's file count says what its files are, not whether anything came of
them, so `status` also counts, for each language, the files that yielded a
symbol, a node other than the file's own (upstream #3096). A row gains
`(N with symbols)` only when the two counts differ, and a language none of whose
files yielded a symbol gets a warning that names up to three of the files it was
judged by (below), in path order and escaped:

```text
Files by Language:
  lua             1  (0 with symbols)
  typescript      1

⚠ No symbols came from any lua file — fine if they hold no code, otherwise its parser isn't working: tools/x.lua
```

The warning does not change whether the index is up to date: a configuration
file with no code in it reads the same as a parser that is not working, and the
file names tell them apart. Files whose parse failed and files the index could
not read have warnings of their own and are left out of this judgment: a
language all of whose files are among them gets no such warning, though its row
still counts them, and the warning names, and counts past three, only the
language's other files. A file over `max_file_size` counts as a file but not
as one that yielded a symbol. The file-level-only languages above, XML (where
only MyBatis mappers yield symbols) and files of no known language are not
expected to yield symbols: their rows gain no count and they get no warning.
`status --json` adds three keys beside `languages`, and every other key keeps
its value:

- `filesByLanguage`: each language with files, and how many.
- `parsedFilesByLanguage`: for each language expected to yield symbols, how
  many of its files did.
- `unparsedLanguages`: those languages none of whose files did, in name order,
  judged by the files with no recorded parse or read error only.

`status --strict` prints what `status` prints, in either output mode, and exits
1 when the index is not complete:

- no index has been built, or its state is not `current` (`outdated` among
  them), or a database nothing may read sits in its place;
- another process is rebuilding or syncing it (`State: rebuilding` or
  `syncing`, [while another process writes the index](#read-commands-and-status-while-another-process-writes-the-index));
- a resolution pass was interrupted (`index.partial`);
- source changes are pending;
- a file needs a re-index (`filesNeedingReindex`);
- a language expected to yield symbols yielded none (`unparsedLanguages`),
  judged only by the files with no recorded parse or read error.

Files whose parse failed and files the index could not read do not fail it, not
even when they are all the files of their language: one bad file should not
fail a whole project. When it fails, the last line on
stderr names each reason:

```text
Error: codegraph status --strict: the index is not complete: no symbols came from lua
```

Without `--strict`, `status` exits 0 in each of these cases.

## `codegraph status` — WAL diagnostics

`journalMode` in `status --json`, and the `Journal:` line of the human output,
is `wal` for a database whose header marks it a write-ahead-log database, as
every index CodeGraph builds is. `status` reads the database through a
read-only connection that never opens the log, so for any other database it
reports the mode that connection reports: `delete` for a rollback-journal
database. The viewer's `GET /api/stats` reports `index.journalMode` the same
way.

`status` reports the SQLite write-ahead log only when a non-empty `-wal` sidecar
exists. Human output adds `WAL Size` immediately after `DB Size`; JSON adds the
top-level integer `walSizeBytes` in raw bytes. A healthy sidecar-free index omits
`walSizeBytes`, preserving the existing JSON key set.

A leftover WAL blocks the strict `Current` read gate, so `status` switches to a
read-only degraded diagnostic instead of querying uncorroborated database rows. It
reports `initialized: false`, `extractionStatus: "current"`, the typed refusal in
`extractionStatusDetail`, and the trustworthy path and DB/WAL size fields; it omits
file/node/edge counts and `journalMode`. Human output identifies this as
`current (blocked by SQLite sidecar)`. `status` never checkpoints, deletes, or
otherwise heals the sidecar. A running daemon does: when one of its MCP reads of
its own project meets a log that no connection holds, it folds the log back
into the database, so `status` reports the index as current again after that
([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)). A database beside the leftover WAL that records
another binding than the one its state slot names is the exception: `status`
reports it as [replaced](#codegraph-status--a-replaced-database), without the
WAL fields. One that records no binding or has lost its extraction stamp is
reported as above, since the published database's last rows can still be in
the log; `codegraph sync` rebuilds it.

A `Current` index beside the uninit tombstone, which an `init` that published
`Current` but could not remove the tombstone leaves, is reported the same way,
with `recoveryCommand` set to `codegraph init <project>`; human output shows
`current (blocked by the uninit tombstone)` and that recovery. Reads refuse such
an index until `init` rebuilds it; `uninit --force` discards it instead and keeps
the tombstone.

When the WAL is larger than both the database and the configured WAL limit,
`status` warns that live CodeGraph processes must be stopped before running:

```bash
codegraph sync /path/to/project
```

`sync` and `index` attempt the recovery synchronously before their ordinary writer
acquisition, and a starting daemon does before its startup check. Each attempts
it only once nothing of the project is left running: no process holds its writer
slot, nothing listens at its rendezvous candidates (a candidate that accepts a
connection counts, whoever answers), and its `daemon.pid` is missing or names a
dead pid, another program, or a CodeGraph server that started more than 2 s after
the record was published. A bounded exclusive lease must then succeed, and the
store folds the log only after proving that no other SQLite connection has the
database open. An open connection, a `sqlite3` shell included, leaves everything
as it was, and the read gate keeps refusing the index while that connection stays
open. SQLite itself removes `-wal` and `-shm` as the recovering connection
closes. A live or contended owner is never folded underneath
([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)).

## `codegraph status` — a replaced database

A current index's state slot names the database it published, and a database
that is not that one is `replaced`: it records another binding or none, or it
has lost its extraction stamp. A database without the `project_metadata` table
that holds both, such as another tool's SQLite file, has neither, so its reason
is that it records no binding, or that it has lost its extraction stamp when
the slot names no binding. `status --json` reports a replaced database with
`extractionStatus: "replaced"` and `initialized: false`, and
`extractionStatusDetail` gives the reason and the command that rebuilds the
index:

```text
the database is not the one this index published (its binding differs); run `codegraph sync /path/to/project` to rebuild it from the project's files
```

The reason is one of:

- `the database is not the one this index published (its binding differs)`
- `the database is not the one this index published (it records no binding)`
- `the database has lost its extraction stamp`

The JSON carries no counts, sizes or `recoveryCommand`. Human output shows
`replaced: <reason>` on the `State:` line, then says that nothing is read from
the database and names the same `codegraph sync` recovery.

A replaced database that records a schema newer than this binary's is reported
as [an index a newer CodeGraph wrote](#an-index-a-newer-codegraph-wrote)
instead, by `status` and by each command that refuses it, since the rebuild
would refuse it; `uninit --force` still discards it.

No command serves it. `search` and the other reads exit 1 naming the state, its
reason and `codegraph sync`; MCP tools answer
`Failed to open project at <path>: …` with the same text; the viewer answers
`index-unusable`.

Every sync rebuilds it from the project's files, the way it migrates an
outdated index: `codegraph sync`, the catch-up of a session run with
`CODEGRAPH_NO_DAEMON=1`, and a watcher's sync. In the default daemon mode a
starting daemon that finds it rebuilds it the same way before it serves. Until
that rebuild finishes, a tool call may answer with the refusal, wait for the
rebuild, or fail; a later call succeeds once it is done. A daemon whose rebuild
fails does not start and logs why to `.codegraph/daemon.log`, and tool calls
are still refused. `codegraph index` and `codegraph init` rebuild it as well,
and `uninit --force` discards it. Each of these rebuilds refuses a replaced
database whose schema version cannot be read and changes nothing; only
`uninit --force` removes that one, and `codegraph init` then rebuilds the index.

An index whose slot names no binding yet, such as one an older release built,
is served without the comparison, and its first sync binds it
([`data-model.md`](data-model.md#database-binding)). That sync writes the bound
slot over the index's other state slot and then removes the unbound one, which
leaves the bound slot as the only one. An index that then loses that slot has
none left: `status` reports it as `missing`, reads and `sync` refuse it, and
each names `codegraph init`, which rebuilds the index.

## `codegraph status` — paths that are not UTF-8

`status --json` gives each path it reports (`projectPath`, `indexPath`,
`dbPath`, `legacyIndexPaths`, `daemonPidPath`, `daemonSocketPath` and
`daemonLogPath`) as a JSON string. A path that is not valid Unicode, such as a
Linux folder name holding a byte that is not UTF-8, is given lossily: each
such byte reads as U+FFFD (`�`), as in the text output. Such a string does
not name the folder, so it cannot be used to open the project again. A UTF-8
path is given as it is.

## `codegraph status` — an index from another git worktree

`status` reads the nearest index at or above the folder it is given (or the
working directory). When that folder is in a linked worktree of the index
root's repository, and the index holds none of the worktree's files, the index
belongs to another working tree: a worktree nested in the main checkout and
ignored by it is answered from the main checkout's code, often another branch.
The text output then prints, after `Project:`, a warning that names both
folders and ends `Run "codegraph init" in this worktree for a worktree-local
index.`, and `status --json` reports
`"worktreeMismatch": {"worktreeRoot": …, "indexRoot": …}`, both real paths. In
every other case `worktreeMismatch` stays `null`: in the main checkout or a
folder of it, in a submodule or an embedded clone, for a worktree whose files
the index holds, and once the worktree has an index of its own. `explore` and
`node` start their output with a one-line notice in the same case, worded for
an agent, as the MCP tools do; the prompt hook's explore carries it too. The
worktree is recognised from fixed `.git` names, without running git
([`mcp.md`](mcp.md#an-index-from-another-git-worktree)).

---

## Daemon, watch & environment variables

### How stdio chooses the default project

Before choosing Direct/daemon mode, `serve --mcp` resolves one default root:

1. walk upward from `--path` (or cwd) to the nearest usable index;
2. when that misses, scan downward only if the launch directory contains a
   workspace manifest or `.git`;
3. adopt the child only when exactly one indexed project is found.

The downward scan is deterministic and bounded: depth 4, at most 64 candidates
and 10,000 directory entries (plus a 500 ms backstop for slow filesystems),
sorted directory traversal, no descent below an indexed child, and no
`node_modules`, VCS metadata, build output, vendor, virtualenv, cache, or temp
directories. It never runs from `$HOME` or a filesystem root. A scan that stops
at its entry budget or backstop adopts nothing and says so, because it cannot
know the child it found is the only one. An adopted child
enters the ordinary daemon/watcher/catch-up path, so the daemon socket and watch
scope are keyed to the child rather than the unindexed workspace container.

Zero or multiple candidates remain unresolved. stderr reports the no-default
state and lists sorted candidates when present; tool calls without
`projectPath` return success-shaped guidance rather than guessing. On a server
started without `--path`, an explicit `projectPath` always bypasses the
ambiguity: a path inside an indexed project, a file included, is answered by
that project ([`mcp.md`](mcp.md#how-an-explicit-projectpath-resolves)). A
server started with `--path` answers only for its project, so with several
indexed children below its `--path` it answers no `projectPath`
([`mcp.md`](mcp.md#a-server-started-with---path)). While no default exists, the
upward probe runs on each relevant request and the bounded child scan runs at
most once every five seconds, allowing an index created after startup to be
adopted.

A [sensitive folder](mcp.md#sensitive-folders) is never the default project. A
launch directory that is one is neither walked up from nor scanned below, and
neither the walk nor the scan adopts one; stderr says why once.

The first call for an explicit path to an **existing** index lazily starts or
attaches that project's shared daemon, retains one connection for the MCP
session, and waits for catch-up before returning the tool result. Subsequent
edits use the daemon's watcher. Multiple MCP sessions share the same per-project
daemon, and one session closing does not stop synchronization retained by
another. The session cap is 32 explicit projects; no candidate becomes an
implicit default, and an explicit path creates no index. The one exception is
[automatic initialization](mcp.md#automatic-initialization-opt-in): when the
user turned it on, a `projectPath` that names the session's launch folder
itself, a git repository root without an index, may start that folder's build.
`CODEGRAPH_NO_DAEMON=1` opts out of this lazy lifecycle, while `--no-watch`
keeps first-access catch-up but disables later watch events.

### How `serve --mcp` chooses a run mode

The launcher selects a mode in this exact order:

1. The resolved root is one no index may be built in
   ([Folders `init`, `index` and `sync` refuse](#folders-init-index-and-sync-refuse))
   → **no services**: tools answer from an existing index the MCP layer still
   opens, no daemon is spawned or proxied to, and no watcher or catch-up runs
   (see [`mcp.md`](mcp.md#daemon--live-watch) for the client roots it can still
   adopt)
2. `CODEGRAPH_NO_DAEMON=1` is set → **Direct** (foreground, no daemon ever spawned)
3. No `.codegraph/` directory in the project → **Direct read-only/no-services**
   for that launch root (an explicit `--path` pins queries and creates no index
   state; a later per-call path to a different existing index may still
   acquire its own lazy shared-daemon services). The exception is
   [automatic initialization](mcp.md#automatic-initialization-opt-in): with
   `CODEGRAPH_MCP_AUTO_INIT=1`, a tool call may build the launch root's index
   in a detached `codegraph init` when the root is a git repository root, and
   the session then serves that index with the same lazy shared-daemon
   services
4. Otherwise → **SpawnOrProxy**: spawn a new shared detached daemon, or proxy to one already running

> `CODEGRAPH_DAEMON_INTERNAL=1` is **internal-only** — it is set automatically on
> the daemon child process by the spawner. Do not set it yourself.

> `CODEGRAPH_AUTO_INIT_INTERNAL=1` is **internal-only** too. A stdio session
> sets it on the `codegraph init` it starts for
> [automatic initialization](mcp.md#automatic-initialization-opt-in). That
> `init` builds quietly and only an index that is still missing, waits at most
> 5 s for each lease on the index, and exits 75 when another process holds the
> index or is creating it. Do not set it yourself.
>
> `CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY` is **internal-only** as well. The
> session sets it on the same `init` to the project identity of the folder it
> checked. That `init` reads it only with `CODEGRAPH_AUTO_INIT_INTERNAL=1`, and
> exits 1 without building when it is unset or empty, or when the folder it
> resolves has another identity, checked each time the folder is resolved, just
> before the index lock is taken and again under it. Do not set it yourself.

### Detached daemon lifecycle

When the daemon starts, it detaches from the parent process group (Unix:
`setsid`, a session of its own; Windows: `DETACHED_PROCESS |
CREATE_NEW_PROCESS_GROUP`). Its stdout and stderr are appended to
`.codegraph/daemon.log`, and it holds none of the standard streams of the
process that started it: on Windows that process first makes its own standard
handles uninheritable, so a host that waits for a session's pipes to close is
not kept waiting by the daemon the session started. The Unix socket
is at `.codegraph/daemon.sock`; the pid/lock file lives alongside it.

Sessions and daemons check each other's operating-system user. A session
attaches only to a daemon that runs as its own user and whose hello names the
same project; a daemon closes a connection from another user without
answering. The Unix socket has mode `0600`, and the Windows named pipe admits
only the daemon's user. A session that cannot prove the process at its
project's rendezvous sends it nothing, leaves the socket and `daemon.pid` in
place, and serves in-process after
`[CodeGraph MCP] The process at this project's daemon rendezvous is not proven to run as this user for this project; serving in-process.`
on stderr: it takes the writer slot and syncs itself when the slot is free, and
otherwise serves reads without auto-sync
([`mcp.md`](mcp.md#daemon--live-watch)). Such a daemon is never asked to drain.

The daemon also takes an OS kernel exclusive lock on `.codegraph/writer.pid`
before it publishes the rendezvous. That stable file is never unlink/recreated as
part of ordinary ownership: the lock follows the open handle and is released by
the OS on exit; the JSON payload is only diagnostic. The permanent `index.lock`
still guards each individual read/write operation. Keeping these capabilities
separate means many proxy clients can share one watcher while two long-lived
direct writers cannot alternate syncs.

The lock stays on the file a writer opened, so a pull or a checkout that
replaces or removes `writer.pid` would let a second writer lock the new file. A
writer therefore keeps checking that `writer.pid` still names its file: a
daemon on every lifecycle tick (250 ms), a direct writer before each sync and
every 5 s.

- A regular file that took its place and no other process holds is taken
  over: the writer locks it, releases the old file and logs
  `writer.pid was replaced; this writer took the new file over`. A link, FIFO
  or device there is first replaced with a fresh regular file, as at startup
  ([`writer.pid` below](#files-codegraph-reads-from-the-project-and-index-directory)).
- When another process holds the file `writer.pid` names, or `writer.pid` is
  now a directory, the writer gives the slot up at once.
- A missing `writer.pid` is never created again. The writer gives the slot up
  once it has stayed missing for 30 s; one that comes back sooner is checked as
  above.

A daemon that gives the slot up drains and exits, logging
`daemon exiting: it no longer holds the project's writer slot` with the reason,
and a later session starts a new one. A direct session stops its watcher and
catch-up, keeps answering reads, and prints
`[CodeGraph MCP] Serving reads in-process without auto-sync: <reason>.` on
stderr; `codegraph_status` no longer reports `Auto-sync:` for it.

Cold-start latency remains bounded: after a successful fire-and-forget daemon
spawn, the first foreground stdio process answers MCP directly but starts no
watcher/catch-up of its own. If the child cannot be spawned, that foreground
process falls back to direct writer mode and takes `writer.pid` itself.

That cold-start session still depends on the daemon for live sync, so once the
daemon's socket is up it retains a passive client connection to it for as long
as the session runs. The daemon therefore never idle-exits under an open
session. The connection belongs to the daemon whose hello answered it (on Linux
the hello's pid must also be the process the kernel reports at the other end of
the socket, or the rendezvous is unproven), and it stays live while that process
runs, `daemon.pid` names it, and the index database is still the file it
attached to. If the connection stops being live — the daemon crashed or was
replaced, its record names another process, or the index was removed or
re-created — the session waits
`CODEGRAPH_DAEMON_RETRY_MS`, starts a daemon if none owns the project, and
attaches again, doubling the wait after each miss up to
`CODEGRAPH_DAEMON_RETRY_MAX_MS`. It never starts a daemon for a project whose
index is gone, and `CODEGRAPH_DAEMON_RETRY_MS=0` turns the retries off.

A daemon serves only a current index. Before it publishes its socket it upgrades
a complete index an older extraction version built, as
[Extraction-version upgrades](#extraction-version-upgrades) describes, and
rebuilds a [replaced](#codegraph-status--a-replaced-database) database from the
project's files. It refuses to start when either fails or the index is
otherwise not current, logging the reason to `.codegraph/daemon.log`.

A daemon keeps running the code it started with, so after an upgrade the
project's daemon can be an older build than the session that finds it. A stdio
session that finds a daemon of another build already running for the project it
resolved at startup reads the version from the
daemon's hello and replaces it only when it is an older plain `X.Y.Z` release,
or of the session's own version with a hello that names no project (it predates
the project check: v0.56.2 and earlier, or an unreleased build that still
reports their version): it asks the daemon to drain over its control channel, which is bound to this
project's identity, so no process is ever signalled by pid, then starts a daemon
from its own install and attaches to it. Sessions attached to the old daemon end
when it drains, and their clients reconnect. A daemon of a newer release, a
prerelease or an unknown version is never stopped, so two installs cannot take
turns replacing each other's daemon. Neither is one that does not answer the
drain request. In those cases the session serves reads without auto-sync and
says so on stderr (`Serving reads in-process without auto-sync: …`); the daemon
keeps the writer slot. On Windows a daemon of v0.56.2 or earlier that runs
elevated is not replaced either: its pipe belongs to the Administrators group,
so until that daemon exits a session cannot prove it runs as the session's user
and serves in-process, as described above. Independently, every daemon checks
its own executable every `CODEGRAPH_DAEMON_INSTALL_CHECK_MS` and drains and
exits once the file is replaced or removed, so the next session starts one from
the current install.
A cold-start session whose own install changed stops starting daemons, keeps
serving reads, and asks on stderr to be restarted.

A daemon also leaves once the project it serves is gone. On every lifecycle tick
it checks that the project directory and the index directory are still
directories, that its record `daemon.pid` is in place, and on Unix that its
socket path still names the socket it bound. Once one of them has stayed gone
for 30 s, the daemon drains and exits; state that comes back sooner, such as a
network share that dropped out for a moment, keeps it running. A socket path
that names another entry ends the daemon at once, and that entry is left alone.
A record that is missing or names no live process is published again at once,
and one that names another live process is judged: the daemon steps aside for
another daemon that answers for the project, and otherwise publishes its own
record again ([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)).
`daemon.log` records
`daemon state looks gone; exiting if it stays gone for the grace period`, then
`daemon state is back` or `daemon exiting: it no longer serves this project`
with the reason.

On filesystems that reject binding an `AF_UNIX` socket inside the project
directory (ExFAT/FAT, some network mounts, WSL DrvFs), the daemon falls back
through a deterministic candidate chain — first the project-dir
`.codegraph/daemon.sock`, then a hashed socket under the system temp dir — and
records the socket it actually bound in the lock file. The pid/lock file always
stays at `.codegraph/daemon.pid`, and clients read the recorded socket from the
lock, so they attach to whichever candidate the daemon chose. A client uses the
recorded socket only when it is one of the candidates the client computes for
the project itself. A client whose `TMPDIR` differs from the daemon's therefore
does not attach to a daemon bound on the temp-dir candidate, and serves the
session directly instead.

`status` reports `Daemon: running` (`daemonRunning: true` with `--json`) only
while a daemon of this user answers at one of the project's rendezvous
candidates with a hello that names the project. Each candidate gets at most
500 ms, so a daemon that does not answer reads as stopped, whatever pid its
record names. A daemon that answers sees a session that closes at once.

If a daemon crashed and left its record behind:

```bash
codegraph unlock [path]   # removes a record no daemon owns; a running daemon's record stays
```

`unlock` judges `.codegraph/daemon.pid` the way a daemon start does. It removes
the record when no daemon answers for the project and the record's pid is dead
or, as the OS reports, runs another program or a CodeGraph server that started
more than 2 s after the record was published, which is a process the OS gave the
dead daemon's pid to. It also removes an entry that is
no daemon's record: a link (dangling or not), a FIFO, a device, a socket, or a
regular file that is too large, not UTF-8, or not a record. It removes the entry
itself, never what a link names, and only while the entry is still the one it
judged. It keeps the record and prints `Left the daemon record in place:` with
the reason when a daemon answers for the project, a live writer holds the
project's writer slot, the record was published in the last 10 s, the process
at the project's rendezvous is not proven to be this user's daemon, or the
record cannot be read. When the record names a live process that runs a
CodeGraph server, started no later than that, and does not answer, or one the OS
tells nothing about,
`unlock` keeps the record and prints the pid, what the process runs, and how to
clear it: stop the process with `kill <pid>` (on Windows
`taskkill /PID <pid> /F`), or delete `.codegraph/daemon.pid`. See
[Files codegraph reads from the project and index directory](#files-codegraph-reads-from-the-project-and-index-directory)
for what a daemon start does with each kind of record.

To suppress the daemon entirely in CI or scripted contexts:

```bash
CODEGRAPH_NO_DAEMON=1 codegraph serve --mcp --path /path/to/project
```

Only one such direct process may run background services for the same indexed
project. A second exits immediately and names the current holder. Prefer default
daemon mode when several agents or editor windows need the same live index.

### Live file watch

The daemon watches the project for file changes and re-indexes automatically.
Changes are debounced before the re-index triggers: a save of one or two files
re-indexes after a 300 ms quiet window (the debounce, when that is shorter), a
larger burst after the whole debounce, and every event that queues a change
restarts the wait. An event the index keeps nothing of, such as a log written at
the project root or another process reading the index's own files, does not, so
a steady stream of them cannot hold a sync back. On
WSL2, watching files under `/mnt/` is automatically disabled because recursive
`fs.watch` is too slow on those paths; the reason is surfaced in the log. On
such a Windows drive WSL also keeps its own index: SQLite's locking does not
hold across the Windows/WSL bridge, so with `CODEGRAPH_DIR` unset an existing
`.codegraph-wsl/` is used, then an existing `.codegraph/codegraph.db` is kept,
and otherwise a fresh index goes in `.codegraph-wsl/` (`init` says so). A disk
I/O error on a shared `.codegraph/` index explains how to give WSL its own.

The watcher registers per-directory watches only on non-ignored directories,
pruning `node_modules`, `.venv`, `__pycache__`, `target`, `dist`, `.godot`,
`.cache`, `.git`, `.codegraph`, and everything else in the default ignore set at
any nesting depth, so a `node_modules` buried several levels deep is never walked.
A `build` directory that is a Java, Kotlin or Scala package under a source root
(`src/<sourceSet>/{java,kotlin,scala}/…/build`) is source rather than build
output, so it stays indexed and watched. A `build` directory below a `src`
directory (`src/build/`, `packages/app/src/core/build/`; `src` in any case,
`build` as written) is walked too, for the source a project keeps there: only
its TypeScript (`.ts`, `.tsx`, `.mts`, `.cts`, `.ets`, not a `.d.ts`), JSX, Vue,
Svelte, Astro, Go, C# and Rust files are indexed (Cargo writes its output to
`target/`), and what a build writes there (JavaScript, declarations, CSS,
source maps) stays out. A root `.gitignore`
line that re-includes such a file, or its folder from the `build` folder down
(`!src/build/`), keeps every type, and `indexing.include` still forces a file
in. The default `addons` skips a folder only where the directory holding it has
a `project.godot` (a Godot project's vendored plugins, see
[`godot.md`](godot.md)); an `addons/` anywhere else is indexed, and one moves in
or out of the index as its `project.godot` goes or comes. The defaults also
skip, at any depth, a directory named `*.egg-info`, `cmake-build-*` or
`bazel-*` (a `*` standing for any run of characters): setuptools' metadata,
CLion's CMake build trees and Bazel's output links. A custom
`indexing.ignore_dirs` list replaces the defaults, these readings with them.
A linked worktree nested in the project (one `git worktree add` made inside
it, such as an agent's `.claude/worktrees/<name>/`) is a second copy of a tree,
so indexing and the watcher skip it whole, whatever the ignore settings: a
directory whose `.git` is a regular file, not a link, of at most 4 KiB whose
first line is `gitdir: <path>`, the path ending at a worktree's own entry,
`worktrees/<name>`, and running through `.git/worktrees/` or a submodule's
`.git/modules/<module>/worktrees/`, with `/` or `\`, a drive prefix such as
`C:/` and a trailing separator. Only the text is read, so a pointer into
another repository's worktrees counts too. A submodule's checkout stays
indexed, in a main checkout (`.git/modules/<path>`) and in a project that is
itself a linked worktree (`.git/worktrees/<wt>/modules/<path>`): git names a
submodule's git directory by the submodule's name, which is its path unless
`git submodule add --name` or a later `git mv` made them differ, so a gitdir
that ends at `modules/` and then the last
one or more segments of the directory's own path, each compared whole, is read
as the submodule checked out there, even at a path such as
`deps/worktrees/three` that ends like a worktree's entry. A worktree checked
out at a path whose last segments repeat its gitdir after `modules/` (the
worktree `three` of the submodule `deps` checked out at
`deps/worktrees/three`) is indexed for that reason. In a project that is a
folder below its repository's root, git names a submodule by its path from the
repository's root, which holds more than the directory's path in the project,
so a submodule there whose path ends in `worktrees/<name>` is skipped in a
linked worktree, and in a main checkout when the project folder sits directly
below the repository's root and the submodule at `worktrees/<name>`. A
submodule whose name differs from its path and ends in `worktrees/<name>` is
skipped as well. An
embedded clone (a `.git` directory) and a directory whose `.git` is a link,
larger, unreadable, or without such a first line stay indexed too. In a main
checkout, a worktree of a nested submodule or of a submodule whose name holds a
`/` is indexed too, as upstream's pattern reads it. A folder moves out of or
into the index when only its `.git` comes, goes or changes: the watcher watches
a skipped worktree's folder itself, not below it, for its `.git`, and hands a
changed `.git` to the next sync, which keeps or drops the folder's files as
indexing would, and watches the folder again once it is back.
The root `.gitignore` prunes the index
and the watcher alike, with git's own rules: a slash-less rule applies at any
depth, a leading or inner `/` anchors it to the project root, `*` and `**` glob,
and `!` re-includes a path unless a directory above it is ignored. A backslash
escape, a POSIX class such as `[[:digit:]]`, a `]` or `!` first in a bracket,
trailing spaces and a run of three or more asterisks read as git reads them,
and a lone `!` line is no rule. The
repository's own `.git/info/exclude` prunes them the same way. git ranks a
`.gitignore` above it, so a `.gitignore` rule wins a conflict with an exclude
rule. It is read only from a real `.git` directory at the project root, never
through a link: a linked worktree or submodule, whose `.git` is a file naming a
git directory elsewhere, and a project below its repository's root read no
exclude file, and the user-wide `core.excludesFile` is never read.

An `indexing.ignore_dirs` entry is one directory name. Indexing and the watcher
both compare it with the whole name of each directory at any depth, so `dist`
skips `dist/` and `pkg/dist/` with everything below them, but not `distro/`.
Both also skip a file whose whole name equals an entry, such as `src/gen.ts` for
an entry `gen.ts`. An entry holding a `/` or a `\`, such as `a/b`, `/dist`,
`dist/` or `a\b`, matches nothing, and a `*` in an entry is an ordinary
character, not a wildcard.
Put a path or a pattern in `indexing.exclude` or `indexing.ignore_paths`
instead. For example, `exclude = ["a/b/"]` skips `a/b` at the project root and
everything in it. A list in `ignore_paths` replaces its default Android `res/`
patterns. Loading a config whose `ignore_dirs` holds a `/`, a `\` or a `*` logs a
warning on stderr, or in `daemon.log` for the daemon, naming the file and those
entries. A long-running server loads the config again for every request and
every sync, so each process warns only once per project root.

Indexing follows symlinked files and directories, including targets outside
the project, and indexes their files under the link's own path. A directory is
indexed once, under the path that reaches it through the fewest symlinks; a tie
goes to the alphabetically first path. So a real directory always wins over a
link to it, and of two links to one target the first path wins. A link is not
followed to the project root or a directory above it, into the project's `.git`
or index root, or to a target that is missing or unreadable. On Linux and macOS
it is not followed into `/proc`, `/sys` or `/dev` either, unless the project
itself lies under that directory. Ignore rules judge
a link at its own path, so a link named `node_modules` is skipped like the
directory. Each full index records the links it followed. A later `sync` re-reads
every file behind a link that is new or now points elsewhere, even when the size
and modification time look unchanged. An index built before that record
existed is re-read once below every link. The watcher watches the directories
indexing reached through a link. Creating, removing or retargeting a link
schedules one full reconcile. A creation or a change reported at a link, or at
a directory that was already there and holds one, schedules none when the
links are as they were and every directory link still leads to the same
directory, not another one made at its path: the FSEvents backend, for one, can
report a link that was made just before the watcher started after the watcher
has started. A directory that arrives holding a link still schedules a full
reconcile, which finds the files in it. An edit to a file that a file symlink
points at also re-indexes the symlink. One exception is not watched: a file
symlink whose target lies outside every indexed directory. Edits to that target
are picked up by the next full `sync`. No watch covers a directory above the
target of a link that leads outside the project either, so a change to its
permissions or its name sends no event, though it can make the link stop or
start resolving: the directory above the link's target loses its search bit or
is renamed, or gets the bit or the name back. The same goes for a link below a
followed directory link, and for a link outside the project that a file
symlink leads through when it is made to lead to another file. On Linux and
macOS an idle watcher therefore reads again, once a minute, every link that
indexing met, followed or not, and every link in a watched directory, judging
each as indexing does, and finds such a change within one of those rechecks,
also one made while the watcher reads the links from indexing. One change can
still wait for the next full `sync`: a link that indexing met and did not
follow, made to lead to another target of the same kind, a file or a directory,
between indexing meeting it and the watcher reading it. A link that indexing skips by
its name alone, such as a link named `node_modules`, is never read. A link that
indexing skips for what it leads to is one that indexing meets, also below a
followed directory link, and is read too: a link named `build` in a
Java, Kotlin or Scala package path or below `src/`, which indexing follows only
while it leads to a directory, a link to a directory a default ignore pattern
such as `bazel-*` names, and a link to a linked git worktree. Each read also
judges the link as indexing does, so a link whose target directory gains or
loses a linked worktree's `.git` file reads differently. Of such a link the
watcher reads only what indexing reads, whether it leads to a file or a
directory and how that rule judges it, so a target made again, as a clean
build does, or another target that indexing skips alike reads as before. When the
links the index follows, or the directories they lead to, then differ, the
watcher watches the links again and runs one full reconcile; when they do not, a
followed file symlink that now leads to another file runs one full reconcile
too, as a link retargeted in a watched directory does, and the watches stay as
they are. A link event in a watched directory that reads the links again before
the next recheck finds such a file symlink the same way. A link that reads as
before schedules nothing and costs a dozen or so system calls per recheck, more
the deeper its path, because resolving a link reads each directory on its path
as a possible link; a link that indexing skips for what it leads to is not
resolved and costs a few. A project without a symlink is not rechecked. On Windows,
which runs no link recheck, such a change waits for the drift sentinel's next
check or the next full `sync`.

On macOS a followed directory link that leads out of the project needs an
FSEvents stream root of its own, as the project root does, and the FSEvents
backend lets one process hold stream roots up to a twelfth of its soft
open-file limit (`ulimit -n`), counted across every watcher in the process.
So the first watcher a process starts raises a lower soft limit to the hard
limit (`ulimit -Hn`), capped at `OPEN_MAX` and at `kern.maxfilesperproc`. The
process keeps the raised limit, and the processes it starts from then on, such
as `git`, inherit it. A link past the budget is still indexed, but its watch is
refused with a warning in the log while the other watches keep working, and
edits under it are picked up by the next full `sync`. To watch more such links,
start the process with a higher soft limit, raise its hard limit when that is
below `OPEN_MAX`, or link fewer directories outside the project.

The watcher needs the watch of the project root itself. When the backend
refuses that watch, for a watch limit (inotify's `fs.inotify.max_user_watches`,
or the FSEvents budget above) or for any other reason, the watcher does not
start: `serve` and `codegraph ui` log `file watcher failed to start` with the
reason, the daemon logs `daemon failed to start project watcher` to
`daemon.log`, and the project is served without auto-sync, so
`codegraph_status` reports no `Auto-sync:` line. A refusal of any other watch
is a warning in the log, and the watcher keeps the watches it has. A process
out of file descriptors is the exception to both: any watch it cannot add
disables watching (`Auto-sync: DISABLED`). On macOS the FSEvents backend runs
one stream for all of a watcher's watches, so a stream that fails to start
leaves every watch without events. The watcher asks again a few times, waiting
longer each time, with the retries counted for the whole start or link change
rather than per watch, and watches the project root again when removing a
link's watch found the stream stopped. A later watch that succeeds starts the
stream again with every watch, the failed one's included, so only a stream
still stopped once the start or link change has asked for every watch disables
watching (`Auto-sync: DISABLED`, `file watcher could not start watching`). A
stream that does not start at the root's own watch fails the start as above.

A file or directory whose name the index cannot store exactly is skipped: a
name with a backslash, a name that is not valid UTF-8, or on Windows a name with
`:`. Indexing does not store it, follow it as a link or descend into it, the
watcher ignores its events, and `status` does not report it as pending. `init`,
`index` and `sync` print one line on stderr,
`warning: skipped N path(s) whose names CodeGraph cannot store exactly (a backslash, or not valid UTF-8): …`,
listing at most five of the paths with control characters escaped. `--quiet`
leaves it out, and stdout, `--json` included, does not change. A catch-up sync
in the daemon or in `serve` logs the same text as a warning; the watcher and
`status` log it at debug level.

This keeps the total watch count well inside the OS inotify limit on large trees
and makes daemon startup fast. A directory that arrives whole, created, moved or
copied in, or filled before its watch exists, is watched as soon as its event
arrives, and the files already in it go to the next sync under the same ignore
rules, as if each had sent its own event. One kind of ignored
directory is still watched, itself and not below it: a `config/` or `layout/`
directory, which may hold a Shopify theme marker (`config/settings_schema.json`,
`layout/theme.liquid`). A marker counts though ignored, since it only tells a
theme's JSON templates apart, and the watcher hands its events to the sync; a
marker folder removed or moved away takes its marker with it.

A settled burst normally syncs exactly the paths its events named. These cases
make it run one full project reconcile instead, the same pass `codegraph sync`
runs:

- the burst named more than 500 paths, as a branch switch or a mass rename does;
- a directory arrived holding more than 500 files the watcher would hand on;
- the backend said events may have been dropped: inotify's queue overflowed,
  FSEvents asked for a rescan, the Windows change buffer overflowed or held a
  change record that could not be decoded, or an event arrived without naming
  any path;
- on Linux and macOS, the file system mounted at a watched directory, or at
  the project root itself, was unmounted, which takes the files it held away
  without an event for each; on Linux the directory left at the mount point, or
  the project root's directories, are watched again. When the project root's
  own volume goes, its index goes with it, and the reconcile indexes what is
  left at the mount point, usually nothing;
- on macOS, a file system was mounted at a watched directory, which brings the
  files it holds without an event for each;
- on Windows, an idle watcher compares the index with the disk every
  `CODEGRAPH_WATCH_SENTINEL_MS` (60 s by default; `0` turns this off) and found
  changes no event reported. It also registers its root watch and each
  followed directory link's watch again: when a read of directory changes
  fails, the backend reports the failure, which the watcher logs as a warning,
  and ends that watch, so no later change under it is reported.

In each case the watcher reports RECOVERING, naming the cause, until that full
reconcile commits; a reconcile that fails is retried like any other failed sync.

A watched directory that is removed or moved away also makes the burst run the
full reconcile, without RECOVERING, since the tracked files under it may send no
events of their own. So does a change of a watched directory's permissions or
owner on Linux and macOS, a followed link's target directory included: it can
let the index read the files in it, or stop it, and the backend names the
directory alone. inotify reports every attribute change of a directory the same
way, so on Linux a change of its times or extended attributes runs the
reconcile too. On macOS a change of a directory's mode, owner or access control
list runs it, and so does a change of its times; a change of its extended
attributes or Finder information alone does not, though FSEvents gathers a
directory's recent changes into one report, so an extended attribute written
seconds after a mode change can run it again. Creating, writing, renaming or
removing files in a directory is no such change on either system. On ReFS, a Dev Drive included, a tree removed with Rust's
`std::fs::remove_dir_all` reports only its files' removals, so a removal whose
known directory is gone when the burst settles counts as that directory's
removal. A directory removed that way and replaced by another tree at the
same path within one burst is not seen as removed; on Windows the syncing
watcher's idle drift sentinel finds the files it missed.

Four project-control files are recognized before ordinary include/exclude
filtering: the selected index root's `config.toml` and `codegraph.json`, the
project-root `.gitignore`, and `.git/info/exclude`. Editing one reloads the
effective Config, extension overrides, and watch policy, atomically replaces the
live scope, reconciles per-directory OS watches, and schedules one full project
reconcile. Per-directory backends watch `.git/info` for its exclude file when
that directory exists as the watcher starts. That full
reconcile dominates queued path events, while every later incremental sync
re-checks the current scope, so an old event cannot re-add a newly excluded
file. Invalid TOML keeps the last valid runtime scope and reports the error;
malformed JSON retains the existing tolerant empty-override behavior.

The watcher is also auto-disabled when the resolved project root is one no
index may be built in: the filesystem root (`/`), the current user's home
directory (`$HOME`) or a folder above it, a Windows drive root as WSL mounts it
(exactly `/mnt/<letter>`), or a [sensitive folder](mcp.md#sensitive-folders)
(see
[Folders `init`, `index` and `sync` refuse](#folders-init-index-and-sync-refuse)).
This commonly happens when an IDE or agent (e.g. Kiro) launches `codegraph serve
--mcp` with no `--path` and its working directory resolves to `$HOME`. In that
case the watcher is disabled and the reason is logged. Clients that advertise
MCP roots support are asked for `roots/list`; once the server adopts their first
indexed workspace root, it starts or attaches to that root's shared daemon and
proxies the current stdio session to it. The remedy for clients that do not
support roots: open a specific project folder, let the client send its workspace
root via the MCP `initialize` handshake, or pass `--path <project>` explicitly.
`CODEGRAPH_FORCE_WATCH=1` does **not** override this guard (it only overrides the
WSL2 `/mnt/` disable).

Three escape hatches:

- `CODEGRAPH_FORCE_WATCH=1` — override the WSL2 `/mnt/` auto-disable only. Does
  **not** override the root guard above or an explicit `CODEGRAPH_NO_WATCH=1`.
- `CODEGRAPH_NO_WATCH=1` (or `serve --no-watch`) — disable watching entirely.
  `--no-watch` and `CODEGRAPH_NO_WATCH=1` are fully equivalent.
- `--path <project>` — pin the server to a specific project root instead of the
  directory it was started in. The root guard above still applies to that root.

### Environment variable reference

| Variable                            | Default      | Clamp range                   | Meaning                                                                                                                                                                                                                                                                                            |
| ----------------------------------- | ------------ | ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CODEGRAPH_NO_DAEMON`               | —            | —                             | Force foreground Direct mode; one indexed-project writer only, enforced by `writer.pid`                                                                                                                                                                                                            |
| `CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS`  | `300000`     | 1000–3600000                  | Exit after this long with no connected clients                                                                                                                                                                                                                                                     |
| `CODEGRAPH_DAEMON_MAX_IDLE_MS`      | `1800000`    | 1000–3600000                  | Hard cap on total daemon lifetime when idle                                                                                                                                                                                                                                                        |
| `CODEGRAPH_DAEMON_CLIENT_SWEEP_MS`  | `30000`      | 50–600000                     | How often the daemon sweeps for dead clients                                                                                                                                                                                                                                                       |
| `CODEGRAPH_DAEMON_RETRY_MS`         | `5000`       | ≥0; `0` disables              | How long a cold-start stdio session waits before starting or re-attaching the shared daemon after its connection was lost; doubles after each miss. Empty, malformed, or negative values use the default                                                                                           |
| `CODEGRAPH_DAEMON_RETRY_MAX_MS`     | `300000`     | ≥ `CODEGRAPH_DAEMON_RETRY_MS` | Cap for that doubling wait                                                                                                                                                                                                                                                                         |
| `CODEGRAPH_DAEMON_INSTALL_CHECK_MS` | `30000`      | ≥0; `0` disables              | How often a daemon checks whether its own executable was replaced or removed, and then drains and exits. Empty or malformed values use the default                                                                                                                                                 |
| `CODEGRAPH_WATCH_DEBOUNCE_MS`       | `2000`       | 100–60000                     | File-change debounce window before a re-index triggers; one or two changed files wait at most 300 ms                                                                                                                                                                                               |
| `CODEGRAPH_WATCH_SENTINEL_MS`       | `60000`      | 0 or 1000–3600000             | Windows only: how often an idle watcher checks the index for changes no event reported; `0` disables. Empty or malformed values use the default                                                                                                                                                    |
| `CODEGRAPH_NO_WATCH`                | —            | —                             | Disable the live file watcher (equivalent to `serve --no-watch`)                                                                                                                                                                                                                                   |
| `CODEGRAPH_FORCE_WATCH`             | —            | —                             | Override WSL2 `/mnt/` auto-disable; does not override `NO_WATCH`                                                                                                                                                                                                                                   |
| `CODEGRAPH_NO_WAL_DEFER`            | —            | `1` enables opt-out           | Keep SQLite's default WAL autocheckpoint interval during bulk indexing and incremental syncs, so a sync's committed transactions become durable against power loss at each 1000-page checkpoint ([data model](data-model.md))                                                                      |
| `CODEGRAPH_WAL_VALVE_MB`            | `256`        | >0; invalid→default           | Shared MB threshold for the active WAL valve, resetting `journal_size_limit`, and `status` WAL warning                                                                                                                                                                                             |
| `CODEGRAPH_PHASE_TIMINGS`           | —            | `1` enables                   | Print one stderr line per timed phase of `init`, `index`, and `sync`, in microseconds (see [Index diagnostics](#index-diagnostics))                                                                                                                                                                |
| `CODEGRAPH_MCP_TOOL_TIMEOUT_SECS`   | `60`         | ≥0; `0` disables              | How long an MCP client waits for one tool call, in seconds; past it the call returns an `isError` result while its work finishes in the background. Empty or malformed values use the default                                                                                                      |
| `CODEGRAPH_MCP_AUTO_INIT`           | —            | `1` enables                   | Let a stdio `serve --mcp` session build the index of the git repository root it started in when a tool call finds none ([automatic initialization](mcp.md#automatic-initialization-opt-in)); any other value leaves it off. The daemon is started without it, and `serve --http` never reads it    |
| `CODEGRAPH_MCP_AUTO_INIT_WAIT_MS`   | `15000`      | 0–120000                      | How long the tool call that starts an automatic initialization waits for the build before it answers that the index is being built; always at least one second less than `CODEGRAPH_MCP_TOOL_TIMEOUT_SECS`. Empty, malformed, or negative values use the default                                   |
| `CODEGRAPH_MCP_MAX_OUTPUT_BYTES`    | `45000`      | 4096–1048576                  | The most bytes of text one MCP tool answer holds, its notices included; `codegraph_export` is never cut. Read by the process that gives the answer, which reports a malformed, empty or out-of-range value on its stderr (`daemon.log` for a daemon) and uses the default. The CLI never reads it  |
| `CODEGRAPH_MCP_NODE_IDS`            | `ambiguous`  | off, ambiguous, all           | Which symbol lines of an MCP answer end with their node id: `ambiguous`, when the answer or the index has more than one symbol of the name (files, imports and parameters aside); `off`; `all`. Read by the process that answers, which reports another value on stderr. The CLI never reads it    |
| `CODEGRAPH_MCP_REGISTRY_DIR`        | —            | —                             | Override the stdio MCP registry directory read by `mcp list`                                                                                                                                                                                                                                       |
| `CODEGRAPH_BROWSER`                 | —            | —                             | The program `codegraph ui` opens its URL with; `none`, `0`, `false`, `off` or empty open nothing                                                                                                                                                                                                   |
| `CODEGRAPH_UI_BASE_URL`             | —            | —                             | The `http(s)://` address of a `codegraph ui` viewer that MCP answers about the default project link their symbols to, as `<address>#/s/<id>`. Read by the process that answers, which reports an address it cannot use on its stderr and links nothing. The CLI never reads it                     |
| `CODEGRAPH_DIR`                     | `.codegraph` | —                             | Select one non-empty project-local directory name; absolute paths, separators, `.`, `..`, and aliases are rejected. Unset on a WSL Windows drive (`/mnt/<drive>/`), the default is `.codegraph-wsl` unless `.codegraph/codegraph.db` already exists, so WSL never shares Windows CodeGraph's index |

Timeout/debounce values outside their clamp range are silently clamped to the
nearest bound. `CODEGRAPH_WAL_VALVE_MB` instead falls back to `256` when it is
empty, non-numeric, zero, or too large to convert safely to bytes.

### Color and progress output

codegraph's own output has no color: every command prints plain text whether
stdout is a terminal or a pipe, so `NO_COLOR`, `FORCE_COLOR` and `CI` change
nothing in it. `init`, `index` and `sync` draw a progress bar only on a terminal
stderr; piped, they print plain lines (`Scanning files…` on stderr, the summary
on stdout) with no carriage-return rewrites. The help and error text clap prints
is colored on a color terminal (not `TERM=dumb`) or under `CLICOLOR_FORCE`, and
`NO_COLOR` turns that off too. Upstream's `--color` and `--no-color` are not
flags here: passing either is an argument error.

Text output writes the control characters of a stored file path or file name
(U+0000-U+001F, U+007F-U+009F, U+061C, U+200E, U+200F, U+2028-U+202E and
U+2066-U+2069) as `\u{XXXX}`, so `src/a<LF>b.ts` prints as `src/a\u{000A}b.ts`
and a file name cannot add lines or run an escape sequence in a terminal, while
symbol names and source text are shown as they are. A qualified name is escaped
whole, as many start with the stored path: for the Vue component in
`src/x<LF>y/Button.vue`, the heading of `callers`, `callees` and `impact` names
it `src/x\u{000A}y/Button.vue::Button`. An error or a warning that names a file
or directory of the project writes its path the same way, as when `init` or
`sync` cannot read a file,
`warning: 1 file could not be read, so its symbols are missing: src/a\u{000A}b.ts`,
or `status` or `sync` cannot list a directory,
`Error: read dir /repo/src/x\u{000A}y: Permission denied (os error 13)`.

A path argument reads that form back, so `node src/a\u{000A}b.ts` reads
`src/a<LF>b.ts`: the `node` target and its `-f`, the `--file` of `callers`,
`callees` and `impact`, `files --filter` and `--pattern`, `affected` and its
`--filter`, `audit --impact`, `--include` and `--exclude`, and a path in an
`explore` query. Read with its `\` as a separator, the same argument names
`src/a/u{000A}b.ts`; where that file is stored too, the argument is ambiguous:
the answer lists both files, and `audit --impact` stops with an error that
names both.

JSON output keeps the stored name: the `--json` of `search`, `callers`,
`callees`, `impact`, `files`, `status`, `check`, `cycles` and `audit`, and
`affected`, `export` and `context --format json`. `node --json` and
`explore --json` are the exception: they print
`{command, query, output, isError}`, where `output` is the Markdown
`codegraph_node` or `codegraph_explore` returns, escaped as text output is,
and `query` echoes the argument as given. For a file's exact stored path, read
`node.filePath` from `search --json` or `path` from `files --json`.

### Output to a closed pipe

On Unix, a command whose stdout reader goes away, as in
`codegraph search add | head -1`, ends at its next write by `SIGPIPE`, without a
message, the way a Unix filter does (bash and zsh report status 141). `serve`,
`ui`, `self-update` and `uninit` also write to sockets, so they keep ignoring
`SIGPIPE`: a peer that goes away stays a write error they report or recover
from instead of ending the process. Once the reader of their own stdout is
gone, these four stop with `failed printing to stdout` on stderr and exit status
101; an MCP stdio session ends on its own instead
([`mcp.md`](mcp.md#when-a-stdio-session-ends)). Windows has no `SIGPIPE`, so
there every other command stops that way too.

### Custom extension mapping (`.codegraph/codegraph.json`)

Place a `codegraph.json` inside the `.codegraph/` directory of any project to
teach CodeGraph how to treat files with non-standard extensions:

```json
{
  "extensions": {
    ".x": "lua",
    ".blade": "php"
  }
}
```

Rules:

- Keys are normalized before matching: the leading `.` is stripped and the result
  is lowercased (so `.X` and `.x` are the same key).
- Language names must match the internal `Language` enum (serde names). Unknown
  language names are **silently skipped**.
- Exactly one file is read: the resolved project's own `codegraph.json` under
  the selected index root. There is no directory-tree walk and no cross-project
  inheritance, so one project can never adopt another's overrides.
- A malformed JSON file is ignored and the error is logged; it does not abort
  indexing.
- A running watcher reloads this file on change and performs one full reconcile,
  so adding or removing an extension override takes effect without restarting
  the MCP server.

### Ranking-only path de-prioritization

Keep peripheral source indexed and directly retrievable while ranking it below
first-party code:

```toml
[app]
name = "my-project"

[indexing]
deprioritize = ["vendor/**", "generated/**"]
```

The compatibility JSON form shares `.codegraph/codegraph.json` with extension
overrides:

```json
{
  "extensions": {
    ".x": "lua"
  },
  "deprioritize": ["vendor/**"]
}
```

Rules are project-root-relative, evaluated in order, and use last-match-wins;
prefix a rule with `!` to clear an earlier match. JSON rules are evaluated
first, then TOML rules, so TOML has final authority. Blank, invalid, or
non-string JSON rules are ignored. A rule without a `/` matches a file or folder
name at any depth, with everything under such a folder, and a literal path also
covers everything under it; globset compiles each of these forms as a glob of
its own. A glob that globset cannot compile, such as one whose braces nest too
deeply for its regex, is skipped with a warning of its own, and the rule's other
globs and the other rules still apply. A rule whose braces nest more than 100
deep is not handed to globset at all: it is skipped whole, with one warning. A
rule longer than 4,096 bytes once normalized (with surrounding whitespace and a
leading `!`, `./` or `/` removed, backslashes read as `/`, doubled slashes
merged and a trailing `/` read as `/**`) is skipped whole the same way, before
its braces are counted. At most 1,024 rules are kept, and the rules kept may
take 65,536 bytes in total once normalized: the rule that would take them past
either limit and every rule after it are skipped, with one warning for them
all. These limits bound the memory compiling the rules takes, not what ranking
with them takes: each glob that globset matches with a regex has a lazy DFA
cache of its own, of up to 10 MiB, that fills as it matches the paths ranked.

This policy affects only `search`/`explore` ranking: path relevance loses 15
points and the exact-name bonus is multiplied by `0.75`. A file that is both
test-like and explicitly de-prioritized is docked once; a test-oriented query
may waive only the inferred test penalty, never an explicit rule. Files, nodes,
edges, exact path pins, and direct node/file reads are unchanged. MCP engines
reload the addressed project's config for every request, so a long-running
server observes edits on the next search/explore call.

### Custom Lua module loaders (`[lua]`)

A Lua code base that loads its modules through a function of its own,
`Require("Script/Activity/ActivityMgrC.lua")` or `Include "ui.button"`, where
other code calls `require`, names those functions, and the folders its modules
are looked up in first, in the `[lua]` table of `config.toml`:

```toml
[app]
name = "my-game"

[lua]
loader_functions = ["Require", "Include"]
module_roots = ["Script"]
```

The compatibility JSON form is the `lua` object of `.codegraph/codegraph.json`:

```json
{
  "lua": {
    "loaderFunctions": ["Require", "Include"],
    "moduleRoots": ["Script"]
  }
}
```

These rules are this port's own: upstream issue #1617 asked for loader
functions and has no implementation upstream.

Sources and precedence:

- The TOML table comes from the same file as every other `config.toml`
  section: the file `APP_CONFIG` names when it is set, which replaces the
  project's `config.toml` whole (that file's `[lua]` is then not read),
  otherwise the selected index root's `config.toml`. The JSON object always
  comes from the selected index root's `codegraph.json`. Neither is looked for
  in a parent directory or in another project.
- A TOML key written as an array, an empty one included, replaces the JSON
  key of the same meaning whole; the two lists are never joined.

Validation never stops indexing:

- A loader name is a Lua name or a dotted path of names
  (`[A-Za-z_][A-Za-z0-9_]*`, then any `.` and another), ASCII, matched as
  written: case counts and nothing is trimmed. A name written twice counts
  once.
- A module root is a folder inside the project, relative to its root and
  written with `/`: one leading `./` and one trailing `/` are dropped, and `.`
  (or `./`, or an empty string) is the project root itself. A root that is
  absolute (`/x`, `C:`), holds a `\`, or has an empty, `.` or `..` segment is
  refused. Roots are compared as text, never looked up on disk, and one
  written twice counts once.
- An element that is not a valid name, a key that is not an array, an unknown
  key, and a `lua` entry that is not a table are each ignored with one warning
  on stderr naming the file, the key and the element. stdout is unaffected.

What a loader call is:

- The call's function is exactly a configured name: `Require(...)`, or the
  whole dotted path of `Script.Load(...)`, whatever spaces or comments stand
  between its names. A method call (`Script:Load(...)`), a bracket index and
  the result of another call are none.
- Its first argument is one plain string literal: `Require("m")`,
  `Require "m"` or `Require [[m]]`, the text between the quotes trimmed and its
  escapes kept as written, the other arguments unread. A concatenation, a
  variable, a parenthesized string, a table constructor, an empty string and a
  Luau backtick string are none, and such a call is what it is without the
  setting.
- A loader call is extracted as a `require` is: an `import` node named the
  literal, an `imports` reference of that name, and no `calls` reference. The
  literal is resolved as a `require` of the same string is (below).
- It is one where a `require` is one: anywhere outside the body of a named
  function (`function f()`, `local function f()`, `function M.f()`), so in a
  top-level statement or block and in an anonymous callback such as busted's
  `describe("…", function() … end)`; a function value written in a top-level
  declaration or assignment keeps it as its call too. In a named function's
  body a loader call stays a `calls` reference, as a `require` there does.

How a module is found, for a loader call and a `require` alike (the resolver
cannot tell them apart):

- The candidates are the literal with its dots read as `/` (`ui.button` is
  `ui/button`) and `.lua`, `.luau`, `/init.lua` or `/init.luau` appended, in
  that order. In a project with any `[lua]` setting, one valid loader or one
  valid root, the literal as written comes first, and only a Lua or Luau file
  answers it: `Require("Script/Activity/ActivityMgrC.lua")` is that file.
  Without settings, `require("foo.lua")` is the module `foo/lua`, as upstream
  reads it.
- Each module root is looked in first, in the order written, each candidate in
  turn: the indexed file at `<root>/<candidate>` (the candidate itself for the
  project root) wins, unless it is the requiring file.
- Then the whole project, as without settings: for each candidate in turn, the
  indexed files whose path is the candidate or ends with `/<candidate>`, the
  one sharing the longest path prefix with the requiring file winning; when
  that is the requiring file itself, the next candidate is tried.
- A module no candidate finds stays an unresolved `imports` reference.

A call through a `local` alias of a loader call (`local m = Require("m")`) is
followed into the module only when the loader is a single name ending in
`require`, `Require`, `import`, `Import` or `_module` after at least one other
character (`myRequire`, `reload_module`), the names upstream's alias rule reads
beside `require`; an alias of another loader's call (`Require`, `Include`,
`Script.Load`) is not followed.

Every full index records the settings it ran under, a project naming no loader
included. A sync compares them with the current settings before it changes
anything: when the loader names changed, every Lua and Luau file is extracted
and resolved again, and a sync that stops partway leaves the next one to do it.
When only the roots changed, nothing is extracted again: every Lua and Luau
import is resolved again where it is written, and every Lua file whose `local`
aliases `require` a module is resolved again whole, since a call through such
an alias follows the module. A running watcher reloads either file on change
and runs one full reconcile.

### A sync that would extract most of the index again

`codegraph sync` rebuilds the index from source, as `index --force` does, when
it would otherwise extract at least half the files the index holds again,
rounded up and never fewer than 200. Before it changes a file it counts the
files its scan finds new or changed, and every other Lua and Luau file when the
`[lua]` loader names changed; a file it removes does not count. When the
frameworks the project uses change, it counts again once it has synced the
changed files: every file it has not extracted yet would be extracted again. A
rebuild runs on at most four threads, and a process with a single thread
syncs file by file.

Before it rebuilds, `sync` prints one line on stderr, then its usual `Synced`
line:

```text
Rebuilding the index: 201 of 402 indexed files need re-extracting (the threshold is 201)
```

After a rebuild the `Synced` line counts every file the rebuild indexed as
reindexed and reports no skipped or removed files: a file that was deleted is
simply not in the new index. The diagnostics log's `filesRemoved` is 0 for the same
reason.

`--quiet` prints neither. While the index is rebuilt its state is `building`,
as during `index --force`
([Read commands and `status` while another process writes the index](#read-commands-and-status-while-another-process-writes-the-index)),
and a rebuild that stops partway leaves it as a stopped `index --force` does
([An index whose last build did not finish](#an-index-whose-last-build-did-not-finish)).
Either way the result equals a fresh `init`. The watcher's syncs, the daemon's
and a catch-up sync always sync file by file, however many files changed.

### Extraction-version upgrades

After upgrading the binary, let diagnostics choose the least destructive path:

```bash
codegraph status /path/to/project --json
codegraph init /path/to/project          # no usable index
codegraph sync /path/to/project          # ordinary changes or a supported upgrade
codegraph index --force /path/to/project # only when the CLI explicitly requires recovery
```

An index built by an older extraction version is a supported `sync` upgrade:
`status` reports it as outdated, and `sync` rebuilds it from source into the
current namespace, applying any pending schema migration on the way. The result
equals a fresh `init`. What an older version's `uninit --force` left is not an
index to upgrade: `status` reports it as uninitialized, as it does after this
version's own `uninit --force`, and `sync`, `index --force` and the daemon leave
it alone. Only `codegraph init` brings the index back, and `uninit --force` can
finish one that was interrupted. A read command such as `search` or `explore`
refuses an outdated index and names the upgrade:

```text
Error: CodeGraph index in /path/to/project is outdated (built with extraction version <n>); run `codegraph sync /path/to/project` to rebuild it with this version
```

An MCP tool call refused for an outdated index, as when a session without a
daemon names such a project in `projectPath`, ends its answer with
``run `codegraph sync` to rebuild the index with the running CodeGraph version``.
An outdated index that still carries the uninit tombstone is not a `sync`
upgrade, since `sync` refuses an index beside the tombstone: the read command
says the index ``still carries an uninit tombstone; run `codegraph init <path>`
to rebuild it``, and the MCP answer ends with
``still carries an uninit tombstone; run `codegraph init` to rebuild it``.
A daemon does not start on such an index, and the refusal it writes to
`daemon.log` names `codegraph init` the same way.
An MCP session upgrades a complete older index
as well:
in the default daemon mode the project's daemon rebuilds it the same way before it
starts serving, and with `CODEGRAPH_NO_DAEMON=1` the session's own catch-up does.
Until the rebuild finishes, a tool call may wait for it, up to 30 seconds, or
fail; a later call succeeds once it is done. If the rebuild fails, the daemon
does not start. A failure before the rebuild begins replacing the index leaves
the older index as it was; a later one can leave it `building`, as an
interrupted `sync` does. The daemon also refuses to start on an older index that
is not complete (an interrupted build or a missing database), and leaves it
alone. Either way, run `codegraph status` for the state
the index is in and the recovery it needs. Do not run `index --force` solely because the extraction version
changed. `uninit --force` removes an older index as it is, without upgrading it
first. An older binary refuses an index a newer extraction version wrote and
leaves it untouched.

If a supported grammar reports tree errors and extraction collapses to only the
synthetic file node, `init`/`index`/`sync` still succeed but print and persist
`parse produced no symbols (tree has errors)`. Files with useful surviving
symbols stay quiet even when the grammar tree contains recoverable error nodes.

A file over `indexing.max_file_size` (1 MiB by default) is recorded without
being read: no symbols, a `File exceeds max size` error, and a size stamp in
place of its content hash, so a same-size rewrite is not a change while crossing
the limit in either direction is. The setting has a ceiling of 16 MiB
(16777216 bytes). A larger value in the project's `config.toml`, a `--config`
file or `APP_CONFIG` is clamped to the ceiling, and a warning names the file and
the configured value. A Godot scene or `.gd.uid` sidecar over the limit is not
read for its `uid://` handle either, so a `uid://` reference to it resolves as
an unknown uid. On Linux, a file that resolves into a pseudo filesystem
such as procfs or sysfs is refused once opened: none of its content is read
or stored, and it has no row. A `.ts` file whose head is an MPEG transport
stream is video rather than TypeScript: it is neither indexed nor counted, and a
tracked file that turns into one leaves the index. Bytes that are not valid
UTF-8 are decoded with U+FFFD replacements, so a Latin-1 or binary source file
is indexed like any other instead of failing the run.

### Source files the index cannot read

A source file that is there but cannot be read, for example because its
permissions refuse the read or a directory on its path lost its search bit,
does not stop the run. `init`, `index` and `sync` record the file without its
content, index the rest of the project and exit 0, unless they come to a
directory they cannot list (see below). The file has no symbols and the one
error `read failed: <kind>`, the error's kind as Rust names it, such as
`PermissionDenied`; [`data-model.md`](data-model.md#files) describes its row.
Rust names no kind for some failures, such as an I/O error (`EIO`) on Linux.
Such a failure is recorded with the operating system's error code after
`Uncategorized`, as in `read failed: Uncategorized (os error 5)`. On Windows a
sharing violation (another program holds the file open without sharing it) and
a lock violation (another program has locked it) are recorded as
`read failed: SharingViolation` and `read failed: LockViolation`.
`init` and `index` count it among the skipped files of their summary, which
opens with `No files could be indexed` when every source file was skipped. Each
of the three commands prints one line on stderr that counts such files and
names at most five, in path order, with control characters escaped:

```text
warning: 1 file could not be read, so its symbols are missing: src/locked.ts
warning: 7 files could not be read, so their symbols are missing: a.ts, b.ts, c.ts, d.ts, e.ts (+2 more)
```

`--quiet` leaves the line out. A sync that the daemon, the watcher or an MCP
session runs records the same row without the warning.

Every `codegraph sync` reads such a file again and warns about it while it
stays unreadable. Once a read succeeds, the file is indexed like any other.
While the read fails the same way, the sync keeps the row, and `status`
reports nothing pending for the file.

`status` counts such files apart from the files whose parse failed:
`status --json` reports them as `index.filesWithReadErrors`
([files missing their symbols](#codegraph-status--files-missing-their-symbols)),
and human output names up to three, in path order and escaped, on a line of
their own that is absent when there are none:

```text
⚠ 1 file could not be read, so its symbols are missing: src/locked.ts — `codegraph files --json` shows the errors
```

`codegraph_status` adds the same line to its answer. Such files do not make
`status --strict` fail, nor make their language one that yielded no symbols.

A file that can no longer be opened is a pending change even when its size and
modification time stay the same, as they do after a `chmod` or `chown`. A sync
and the full inventory of `status` call a file whose stamp matches its row
unchanged only once they have opened it the way the read does. They open it
without reading it, so a file that still opens but whose read then fails passes
that check, such as one under another process's byte-range lock on Windows or
one whose read fails with an I/O error. A sync keeps such a file's old row and
symbols until it reads the file again, while a fresh index of the same tree
records it as a file it could not read. A sync reads the file again when its
size or modification time changes. It also reads files whatever their stamps,
this one among them, once the detected frameworks change (every file), once
the `[lua]` loader functions change or the index has no intact record of the
ones it was built under (every Lua and Luau file), once a link the file is
reached through is new or points elsewhere (every file behind the link), and
when it rebuilds the index from source, as it does one an older extraction
version built (every file, see
[Extraction-version upgrades](#extraction-version-upgrades)). A file over
`max_file_size` is never opened, so it keeps its size-stamp row. The git fast
path of `status` sees the change only when git lists the file: git can miss a
mode change made within the second of the change time it recorded for the file,
and misses every one under `core.trustctime=false`. The next `sync` still
finds it. When a directory on the file's path lost its search bit, `git status`
warns on stderr that it cannot read the file, so the full inventory answers
instead.

A path that names no regular file is not a read failure and gets no row, as a
deleted file gets none: a file removed after the scan, a path under a directory
that was replaced by a file, a link that loops, and an entry that is no regular
file once opened. Nor is a path through a link that indexing cannot follow,
because a directory on the way to the link's target refuses the lookup or the
linked directory cannot be listed. Indexing skips such a link as it skips a
link to a missing target, so the files behind it get no row, and a `sync`
removes the rows they had. A directory that lost its search bit refuses a
lookup of every entry in it, but still lists them with their types, which
indexing goes by, and so does a `sync` whose stat of a stored path in such a
directory is refused: a regular file listed there keeps an error row, while a
link, a FIFO or a name the directory no longer lists gets no row.

A directory that cannot be listed does stop the run: `init`, `index` and `sync`
exit 1 with `Error: read dir <directory>: Permission denied (os error 13)`. Such
a directory lacks read permission, as with mode 0000 or 0100, or sits inside a
directory that lost its search bit, such as one with mode 0644, because that
directory refuses the lookup needed to open it. So the source files of a
directory that lost only its search bit get the error row as long as it holds
no subdirectory that indexing descends into. A link to a directory that cannot
be listed does not stop the run: indexing skips the link, as described above.

`status` and `status --json` stop on such a directory too: they exit 1 with the
same error, and the MCP `codegraph_status` tool answers with an `isError` result,
`Error: Tool execution failed: read dir <directory>`, because their full
inventory scans the tree the same way. A git repository is no exception:
`git status` warns on stderr that it cannot open or read the directory, so the
fast path declines and the full inventory answers.

### An index whose last build did not finish

A build that stops before it finishes, because it was killed or failed, leaves
the index `building`: `status` reports that state, and the reads and MCP tools
refuse the index. `codegraph init`, and the `init` step of
`codegraph install --init`, first check, as `status` does, whether another
process holds the index lock:

- If one does and the index is still `building` when the check gives up, after
  100 ms, that process is rebuilding the index. `init` changes nothing and exits
  1 at once with
  `another process is rebuilding the CodeGraph index in <project>; wait for it to finish or try again later`.
  When the holder has published another state by then, as `uninit` and a build
  that just finished do before they let the lock go, `init` waits for the lock
  as usual.
- If none does, the build that left the state ended without finishing. `init`
  prints `The previous index build in <project> did not finish; rebuilding the index`
  on stderr, then rebuilds the index as a first `init` does.

An index left `building` without its permanent lock cannot be checked this
way: `init` refuses it with a message that says to run `codegraph status`.

A `codegraph sync` that stops while it rebuilds the index
([A sync that would extract most of the index again](#a-sync-that-would-extract-most-of-the-index-again))
leaves it the same way as a stopped `index --force`: the next
`codegraph sync` rebuilds it, and until then a daemon refuses to start on it.

### Read commands and `status` while another process writes the index

A rebuild (`init`, `index`, or a `sync` that rebuilds) and an incremental sync
(`codegraph sync`, a watcher's or a daemon's sync, a catch-up) hold the index
lock exclusively while they write. The index state is `building` during a
rebuild and stays `current` during an incremental sync. Nothing reads the
index while a writer holds the lock:

- A read command (`search`, `callers`, `explore`, `node`, `context` and the
  others that read the index) checks a `building` index as `init` does. If
  another process holds the lock and the index is still `building` after
  100 ms, the command exits 1 at once with
  `another process is rebuilding the CodeGraph index in <project>; wait for it to finish or try again later`.
  A `building` index that no process holds is an
  [interrupted build](#an-index-whose-last-build-did-not-finish), and the read
  says so.
- Otherwise a read command tries the lock for 100 ms. If another process holds
  it, the command prints one line on stderr that names the writer by the index
  state, `syncing` for `current` and `rebuilding` for `building`:
  `Another process is syncing the CodeGraph index in <project>; waiting up to 30 s for it to finish`.
  It then waits until 30 s have passed since it first tried, and answers once
  the lock is free. Stdout is unchanged, so `--json` output is still JSON
  alone. If the lock is still held after 30 s, the error says
  `another process is still syncing the CodeGraph index in <project> after 30 s; try again once it finishes`,
  followed by the lock timeout. When the state is neither `current` nor
  `building`, the command prints no line and fails with the lock timeout
  alone.
- `status` tries the lock for 100 ms. If another process holds it, `status`
  reads only the state slots and reports no statistics. The text output prints
  `State:   syncing` for a `current` index and `State:   rebuilding` otherwise.
  `status --json` reports `initialized: false`, `rebuilding: true`,
  `extractionStatus: null` and `extractionStatusDetail: "rebuilding"`, as it
  always has while the index is busy, and adds `writer`: `"rebuild"` for a
  `building` index, `"sync"` for a `current` one and `null` for any other
  state. `rebuilding` means that some process holds the lock, whichever it is.
  `writer` appears only while the lock is held.
- The prompt hook injects nothing while the lock is held
  ([`--prompt-hook` detail](#--prompt-hook-detail)).

A rebuild that has not yet published `building` holds the lock while the
state is still `current`, so for that moment it reads as a sync.

The 100 ms bound covers only the wait for another holder. However long
opening the lock file takes, as on a slow network disk, the command tries the
lock once, so a free lock is never taken for another process: a read names no
writer, an interrupted build keeps its `codegraph index --force` hint, and
`status` reports the index as it is.

### After `uninit --force`

`uninit --force` deletes the database and leaves `.codegraph/` holding its
state slots, its lock and an `uninitialized` tombstone, so nothing rebuilds the
index on its own: `status` reports `uninitialized`, and `sync`, `index --force`,
an MCP session and the daemon refuse it.
[Automatic initialization](mcp.md#automatic-initialization-opt-in) refuses it as
well, before it starts a build and again in that build under the index lock,
so `uninit --force` keeps a repository from being indexed automatically.
`codegraph init` rebuilds it and then removes the tombstone. Until that `init`
finishes, every other rebuild refuses the index, even one an interrupted `init`
left `building`, because only `init` removes the tombstone; `status` and the
read errors name `codegraph init` as the recovery then. A `sync`, a watcher or
a catch-up refuses such an index before it runs git or reads the project, so it
holds the index lock only for that check, and an `init` started meanwhile
rebuilds the index.

### An index a newer CodeGraph wrote

A database recording a schema newer than this binary's is left alone: `search`
and the other reads, `sync`, `init`, `index --force`, MCP tools and the daemon
refuse it, change nothing, and name both schema versions. `status` reports it as
`current` with `initialized: false` and the versions in `extractionStatusDetail`.
Upgrade CodeGraph to use it again. To discard it instead, run `codegraph uninit
--force` and then `codegraph init`; the refusal offers that only where `uninit`
would succeed: a state it accepts and, for a current index, a readable database
with this binary's extraction stamp or a
[replaced](#codegraph-status--a-replaced-database) one. The newer schema is
reported before a leftover uninit tombstone, whose `init` recovery would refuse
such an index, and before the reason a database is replaced, since the rebuild
that is its `codegraph sync` recovery would refuse it too. A sync and a
starting daemon refuse such a database before they run git or scan the
project, even where they would otherwise upgrade an outdated index or rebuild a
replaced one.

### Files codegraph reads from the project and index directory

CodeGraph reads project configuration and index state only from regular
files, and never more than a read limit of each. A FIFO, device, socket or
directory is refused without being opened, and no read waits for data.
[`architecture.md`](architecture.md#reading-project-and-index-files) describes
the readers.

- **Project inputs.** Root and member `package.json`, `pnpm-workspace.yaml`,
  `go.mod`, `tsconfig.json` and `jsconfig.json` with their `extends` chains, the
  project-root `.gitignore`, and `.codegraph/codegraph.json` are read through
  links, like source files. One that is not a regular file, is larger than
  4 MiB, or (where it is read as text) is not UTF-8 counts as absent, as a
  missing file does. A reader that already had a size limit keeps it. Godot
  scenes and their `.gd.uid` sidecars are read from regular files only, with no
  size limit. A workspace member is a folder inside the project: a `workspaces`
  or `pnpm-workspace.yaml` entry that leaves it (`../shared`, `../*`, an
  absolute path) names none, and no `package.json` or folder outside the
  project is read for one
  ([`architecture.md`](architecture.md#resolution)).
- **The project `config.toml`.** The selected index root's `config.toml` gives
  the defaults when it is missing, a dangling link included. When it is not a
  regular file or is larger than 4 MiB, the command fails, as it already does
  for a directory there:
  `reading config file: <path>: not a regular file (fifo)`. A file `APP_CONFIG`
  names replaces it and is read as before.
- **`daemon.pid`.** Only a regular file of at most 64 KiB that holds a daemon
  record counts as one. Any other entry there, such as a link (dangling or not)
  or a FIFO, is a stale record: the next daemon start removes the entry itself
  and starts this project's daemon, and `codegraph unlock` removes it too. A
  directory there cannot be removed this way, and the daemon start fails
  naming it. A record whose pid is alive is judged by what answers at the
  project's rendezvous and by what the OS says the process runs
  ([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)). When no
  daemon answers, no writer holds the project's writer slot, and the process
  runs another program, or a CodeGraph server that started more than 2 s after
  the record was published, the record is stale as well: the next daemon start
  removes it, and the process is never signalled. A
  running daemon publishes its own record over such a record within a few
  seconds. A record that names a live process running a CodeGraph server that
  started no later than that and does not answer, or a process the OS tells
  nothing about, stays: no daemon
  starts, `daemon.log` and the session's stderr name the pid, what it runs and
  how to clear it (`kill <pid>`, on Windows `taskkill /PID <pid> /F`, or
  deleting `.codegraph/daemon.pid`), and sessions serve reads without
  auto-sync.
- **`writer.pid`.** A link (dangling or not), a FIFO or a device there is
  replaced, never followed: the writer creates a fresh file
  `writer.pid.<pid>.<random>.tmp` exclusively, renames it over the entry and
  takes the slot as usual. A running writer that finds such an entry does the
  same. A directory there, on Windows a directory link or junction as well, is
  never replaced: a direct session (`CODEGRAPH_NO_DAEMON=1`) exits with
  `writer lock path is not a regular physical file: <path> (a directory is never replaced; remove it)`,
  and in default daemon mode the daemon exits with the same message in
  `daemon.log` while sessions serve reads without auto-sync. Remove the
  directory to recover. Its JSON companion `writer.json` is diagnostic: one
  that is not a regular file or is larger than 64 KiB counts as no record.
- **State slots.** An `index-state.0.json` or `index-state.1.json` that is
  present but is a link, a directory or another non-regular entry, is larger
  than 64 KiB, or holds malformed JSON makes `status` report `corrupt`; `sync`,
  `index --force` and `uninit --force` refuse the index. Remove that entry, then
  run `codegraph init`.
- **The `uninitialized` tombstone.** When it is not a regular file,
  `uninit --force` refuses with
  `refusing to remove non-file v2 lifecycle child <path>`. Remove it, then run
  `codegraph init`.
- **The database.** A `codegraph.db` that is a FIFO, device or socket is
  refused before SQLite opens it, and the command reports it as not a regular
  file.

### Files codegraph writes in the index directory

CodeGraph writes each file in the index directory itself and never through a
link it finds there. It creates new files exclusively and opens existing ones
without following a link, so an entry that appears at the name in between is not
followed either. When `.codegraph` itself is a link, every command refuses the
index directory before writing anything.
[`architecture.md`](architecture.md#writing-index-directory-files) describes
the helpers.

- **Index spill files.** A full index first removes whatever holds
  `.index-edges.spill` and `.index-refs.spill`: a file, a FIFO, or a link
  (dangling or not), which is removed itself, never what it names. It then
  creates both files, reads them back through the handles it wrote, and removes
  them when it ends. A directory at either name fails the index; remove it and
  run the command again.
- **`daemon.log`.** The daemon's output is appended only to a regular file,
  created when no entry has the name. When `daemon.log` is a link (dangling or
  not), a FIFO, a device, a socket or a directory, the daemon still starts, its
  output is discarded, and the process that starts it logs
  `cannot append to the daemon log; discarding the daemon's output`. Remove the
  entry to get the log back.
- **Debug logs.** The default `--debug` log goes into `diagnostics/` only when
  that is a real directory, which is created one level deep when missing. When
  `diagnostics` is anything else, such as a link (dangling or not) or a file,
  the command warns
  `Warning: could not write the debug log in the index directory` and writes the
  log to `.codegraph-debug-<command>-<stamp>-<pid>` in the project root. `init`
  moves its log into `diagnostics/` under the same check. When the move fails,
  the warning ends with `it stays at <path>` and the log stays in the project
  root. A path given with `--debug-log` is written as before.
- **Temporary daemon records.** The daemon writes `daemon.pid.<pid>.tmp`,
  `daemon.pid.<pid>.bound` and `daemon.pid.<pid>.reassert` the same way as the
  spill files, then renames them over `daemon.pid`. A directory at one of
  these names makes that write fail: at `.tmp` the daemon does not start, and
  at the other two it keeps running without updating its record. Remove it.
- **Saved trails.** The viewer creates a trail's temp file exclusively under a
  name with its pid and a random part, then renames it over the trail, so no
  entry at a name it could predict makes a save fail; see
  [`ui.md`](ui.md#what-it-reads-and-what-it-writes).

The database and its `-wal` and `-shm` files, `index.lock`, the state slots,
`.gitignore`, the `uninitialized` tombstone and `writer.pid` were already
written without following a link.

### Index diagnostics

`init`, `index`, and `sync` share `--debug` and `--debug-log <FILE>`.
`--debug-log` implies `--debug`; otherwise the log is written under
`.codegraph/diagnostics/`. These JSONL diagnostics are opt-in and do not change
parse, resolution, or persistence decisions. See
[`troubleshooting.md`](troubleshooting.md) for the event schema, privacy
boundary, slow-file watchdog behavior, and the files to attach to a report.

`CODEGRAPH_PHASE_TIMINGS=1` makes the same three commands print one stderr
line per timed phase as the phase ends, with or without `--debug` and
`--quiet`. Each line has four fields separated by tabs (`\t` below):

```text
codegraph-phase\t<command>\t<phase>\t<microseconds>
```

`<command>` is `init`, `index`, or `sync`, and `<microseconds>` is an integer.
Each phase name appears once per command:

- `init` and `index` report the ten phases of the JSONL log (`scan`,
  `parse_write`, `node_write`, `edge_write`, `reference_write`,
  `framework_extract`, `framework_finalize`, `reference_resolution`,
  `synthesis`, `publish`) and these parts of them:
  - `parse_write.store_busy`: the time the single index writer spent storing
    the parsed files; the rest of `parse_write` it waited for them;
  - `reference_resolution.<part>`, each summed over the batches: `setup`
    (the incomplete marker, the cache warm-up, the counts), `read` (reading a
    batch of references), `snapshot` (each batch's resolution context, the
    node snapshot included), `resolve` (the first batch's resolution, then the
    wait for each next batch's, which runs while the batch before it is
    written), `create_edges`, `insert_edges`,
    `move_refs` (moving the resolved rows to `resolved_refs`), `wal_fold` (the
    WAL valve), and the two passes after the batches, `conformance` and
    `this_members`;
  - `synthesis.<part>`: `read` (the indexed files' text), one line for each
    prerequisite step and pass that ran, under its upstream name (for example
    `synthesis.fieldEdges`; a pass whose language gate is closed does not run
    and prints nothing), then `merge`, `replace` (the edges and the step
    records, in one transaction), and `inputs` (encoding the records).
- `sync` reports `sync`, its six consecutive parts `sync.scan` (the index
  lease, opening the index, and the scan), `sync.files` (re-extracting and
  writing the changed files, and the change checks before the framework
  pass), `sync.frameworks` (the framework extract and cross-file
  finalization), `sync.resolve` (the dependents' references, re-resolution,
  the lane rows and markers, and the orphan sweep), `sync.synthesis`, and
  `sync.finish`, and the stage's `synthesis.<part>` lines when the stage ran.
  When the sync kept steps' recorded outputs, the stage's lines add
  `synthesis.decide` (reading the records and the sync's changes) and a
  `synthesis.<pass>.reused` line for each step kept, with the time its
  decision took; a step that ran again keeps its `synthesis.<pass>` line,
  which then includes its decision, and `read` is zero unless a step that
  ran scans files. When it kept every step, `synthesis.restore` is the
  writing back of the edges the re-extraction's cascade dropped, and `merge`
  and `replace` are zero. A sync that rebuilds the index, an outdated one or
  one it would otherwise extract most of again
  ([A sync that would extract most of the index again](#a-sync-that-would-extract-most-of-the-index-again)),
  prints only `sync`.

When the stage runs its passes at once on several threads
([architecture](architecture.md#synthesis)), each `synthesis.<pass>` line is
that pass's own run, from its start to its end on its thread. The lines then
overlap, and together they can add up to more than `synthesis` or
`sync.synthesis`.

The parts are printed only on stderr, never into the JSONL log, so its
`phase_end` durations still add up to the command. Stdout and the index are
the same with the variable as without it; unset, or set to anything but `1`,
no line is printed.

### `--prompt-hook` detail

`codegraph prompt-hook` is a hidden subcommand (not shown in `--help`). It accepts
a query as an argument or reads one from stdin, runs `codegraph_explore` against
the nearest index, and prints structured context. HIGH-tier Explore text is
capped at 9,000 UTF-8 bytes so the complete wrapper stays below Claude Code's
10,000-byte inline hook-output limit; truncation never splits a multi-byte
character.

Before anything else, the hook removes the `<system-reminder>` blocks Claude
Code's desktop app puts in front of a prompt, host status such as which local
sessions are linked, whether the prompt comes as an argument, in the stdin
payload or as raw stdin. Each complete block, an opening tag (bare or with
attributes) through the next `</system-reminder>`, is replaced by a line break,
and then leading and trailing whitespace is trimmed, so the gate and explore see
only what the user typed: a question behind reminders gets what it gets alone,
and a reply such as `yes` behind them gets nothing. The project is chosen from
the payload's `cwd`, `--path` or the process's working directory, never from the
prompt. A `<system-reminder>` the user only mentions, with no closing tag after
it, stays. A prompt that is then empty, or entirely a host envelope past leading
and trailing whitespace, is skipped before index work: a `<task-notification>`
task completion, an `<agent-message …>` subagent hand-back, or a
`<cross-session-message …>` message from another local session. A real prompt
that mentions one of these tags, or adds a question after the envelope, is not
suppressed. If no index is found or no query is provided, the hook exits cleanly
and silently. Stdin that is JSON is the payload, and only a string `prompt` and
a string `cwd` are read from it: a `prompt` that is empty or blank, not a string
or missing, or JSON that is not an object, provides no query, and a `cwd` that
is not a string is not used. Only stdin that is not JSON is read whole as the
query. It is silent too when the folder it starts from, or the index it finds
above it, is a [sensitive folder](mcp.md#sensitive-folders), and it does not
look above such a folder.

While another process writes the index, a rebuild or an incremental sync that
holds the index lock, the hook injects nothing: as `status` does, it stops
waiting for the lock after 100 ms and exits 0 without opening the database,
where a read command would wait up to 30 seconds. A prompt submitted during a
sync therefore gets no context.

`codegraph install --prompt-hook` writes a `UserPromptSubmit` hook into Claude
Code's config that calls `codegraph prompt-hook` before each prompt. This is
**off by default**. `--yes` never implies it — you must pass `--prompt-hook`
explicitly. The hook entry is delimited by the same
`<!-- CODEGRAPH_START -->`/`<!-- CODEGRAPH_END -->` markers used for the MCP
entry. No other agent configs are touched.

---

## Supported languages

The complete source-derived taxonomy, extension map, extraction tiers, and
static-analysis boundaries are maintained in [`languages.md`](languages.md).
Grammar/custom ownership and ABI smoke coverage are in
[`grammar-manifest.md`](grammar-manifest.md). Do not duplicate that inventory in
the CLI reference: `Language::ALL`, `spec_for_language`, embedded detection, and
`builtin_language_for_ext` are the runtime authorities.

## Scope and non-goals

**Does:** deterministic code-structure extraction, cross-file resolution, graph
traversal, FTS5 search, whole-graph export / centrality, MCP/CLI surfaces, and
golden byte-stable output.

**Does not:**

- No AI / vector / embedding / LLM path anywhere inside the binary (hard
  constraint, guardrail-enforced; LLM combination happens in the orchestration
  layer).
- No semantic search; search is FTS5 + deterministic scoring only.
- Concrete `FrameworkResolver`s exist for NestJS, React, Vue, Nuxt, Godot, and Tauri;
  other framework resolution remains explicitly deferred.
- No languages beyond the fixed `LANGUAGES` set.
