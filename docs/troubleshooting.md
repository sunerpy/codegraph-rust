# Troubleshooting

## Slow or apparently stalled indexing

`init`, `index`, and `sync` can write an opt-in JSONL diagnostic log:

```bash
codegraph init /path/to/project --debug
codegraph index /path/to/project --debug
codegraph sync /path/to/project --debug

# Choose the output path explicitly; this also enables diagnostics.
codegraph index /path/to/project --debug-log /tmp/codegraph-index.jsonl
```

The default path is:

```text
.codegraph/diagnostics/<command>-<UTC timestamp>-<pid>.jsonl
```

The CLI prints the selected path once, including with `--quiet --debug`.
`init` does not create `.codegraph` early: it starts the log in a temporary
project-root file, then moves it into `diagnostics/` after the rebuild owns a
valid index root. When `diagnostics` is not a real directory, every command
keeps its log in such a project-root file instead
([`cli.md`](cli.md#files-codegraph-writes-in-the-index-directory)).

The log records phase timings, ordered parse/persist progress, one-second
heartbeats, files that remain in one stage for more than five seconds, and
batched reference-resolution mode/progress. Paths are project-relative. It
does not record source text, file contents, environment-variable values, or the
absolute project path. Logs are flushed after every JSON line and are not
deleted automatically.

Tree-sitter parsing is deliberately not timed out, skipped, or cancelled by the
watchdog. A `slow_file` event identifies where work is spending time; it does
not change the index result. A successful index still fully parses every
admitted file. If the user terminates a rebuild, the existing atomic rebuild
protocol leaves it in `phase=building` rather than publishing a partial index.

`--debug` controls the structured JSONL diagnostics. Existing tracing controls
remain separate and compatible:

```bash
CODEGRAPH_DEBUG=1 codegraph index /path/to/project
RUST_LOG=codegraph_resolve=debug codegraph index /path/to/project
```

When reporting an indexing problem, include both:

```bash
codegraph --version
```

and the generated JSONL file. The most useful records are `heartbeat`,
`slow_file`, `file_complete`, `resolution_setup`, and the final `session_end`.

## SQLite cannot open the index

When SQLite cannot open or read a project's index database
(`.codegraph/codegraph.db`), the command exits 1 and stderr has two parts: the
error, which names the database and what SQLite reported, and a line that
starts with SQLite's name for the result code and says what to check. The
hint goes to stderr only, so `--json` output does not change. An MCP tool call
that meets the same database answers with the same text as an `isError` result,
also in the default daemon mode, where the project's daemon refuses to start on
such a database; when the hint names files to remove, the answer adds that
removing them is the user's decision, so an agent does not run the command
([`mcp.md`](mcp.md#error-channels)).

```text
Error: failed to open SQLite database /repo/.codegraph/codegraph.db: unable to open database file: …
SQLITE_CANTOPEN: Check that the folder exists and that you can read and write it, and that no other program (a backup or antivirus scan, say) holds the file open.
```

| Code              | What to check                                                                                                                       |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `SQLITE_BUSY`     | Another process has the database locked; retry when it is done.                                                                     |
| `SQLITE_PERM`     | That you can read and write the database file and its folder.                                                                       |
| `SQLITE_READONLY` | The database or its folder is read-only, and CodeGraph has to write its index there.                                                |
| `SQLITE_IOERR`    | SQLite could not read or write the file. On a network share, or another filesystem without reliable file locking, use a local disk. |
| `SQLITE_CORRUPT`  | The database is damaged: see the recovery below.                                                                                    |
| `SQLITE_FULL`     | The disk is full; free some space, then retry.                                                                                      |
| `SQLITE_CANTOPEN` | That the folder exists, that you can read and write it, and that no other program (a backup or antivirus scan) holds the file open. |
| `SQLITE_NOTADB`   | The file is not a SQLite database, for example another file was copied over it: see the recovery below.                             |

Other result codes print the error alone. An I/O error on a project on a
Windows drive that Windows and WSL share prints the WSL guidance instead of the
`SQLITE_IOERR` line, from `index --force` and `uninit --force` too
([`cli.md`](cli.md#live-file-watch)).

**Recovering a database SQLite cannot read.** For `SQLITE_CORRUPT` and
`SQLITE_NOTADB` no CodeGraph command can recover the index: `codegraph index
--force`, `init`, `sync` and `uninit --force` refuse a current index whose
database SQLite cannot read, change nothing, and print the same hint. Remove
the database, its two SQLite sidecar files and both index-state slots, then
build a new index. The index directory stays, with everything else in it: your
`config.toml` and `codegraph.json`, and on a Windows drive under WSL the
`.codegraph-wsl` directory, so the new index is built there again. Do this only
once no CodeGraph process uses the index (the project's daemon, an MCP server,
`codegraph ui`; `codegraph mcp list` shows the running stdio MCP servers). The
message names each file and the project:

```bash
rm -f -- "/repo/.codegraph/codegraph.db" "/repo/.codegraph/codegraph.db-wal" "/repo/.codegraph/codegraph.db-shm" "/repo/.codegraph/index-state.0.json" "/repo/.codegraph/index-state.1.json" && codegraph init "/repo"
```

Run it in the same environment as the CodeGraph that printed it: the same
`CODEGRAPH_DIR`, and for an MCP server the environment your agent's
configuration starts it with. When the index directory is not `.codegraph`
(`CODEGRAPH_DIR` names another one, or WSL uses its own `.codegraph-wsl`), the
command also names it for `codegraph init`, so a shell without `CODEGRAPH_DIR`
rebuilds the same directory instead of creating a `.codegraph`:

```bash
rm -f -- "/repo/.cgx/codegraph.db" "/repo/.cgx/codegraph.db-wal" "/repo/.cgx/codegraph.db-shm" "/repo/.cgx/index-state.0.json" "/repo/.cgx/index-state.1.json" && CODEGRAPH_DIR=".cgx" codegraph init "/repo"
```

In PowerShell, with the index directory and the project the message names:

```powershell
$index = "C:\repo\.codegraph"
"codegraph.db", "codegraph.db-wal", "codegraph.db-shm", "index-state.0.json", "index-state.1.json" |
  ForEach-Object { Join-Path $index $_ } |
  Where-Object { Test-Path -LiteralPath $_ } |
  ForEach-Object { Remove-Item -Force -LiteralPath $_ }
codegraph init "C:\repo"
```

For an index directory other than `.codegraph`, set `$index` to it and put
`$env:CODEGRAPH_DIR='.cgx';` (with the name the message gives) before
`codegraph init`; the variable then stays set for the rest of that PowerShell
session.

On a Windows drive under WSL, an index that WSL kept in the `.codegraph` it
shares with Windows (built before WSL got its own `.codegraph-wsl`) is used only
while `.codegraph/codegraph.db` exists. Once the command removes that file,
`codegraph init` in WSL builds the new index in `.codegraph-wsl`. Your
`config.toml` and `codegraph.json` stay in `.codegraph`, where WSL no longer
reads them: copy them into `.codegraph-wsl` and run `codegraph index --force`
for WSL's index to use them. Putting `CODEGRAPH_DIR=.codegraph` before
`codegraph init` keeps WSL on the shared `.codegraph` instead, which is what
leads to the I/O errors the WSL guidance describes.

The same recovery applies when the index state says current but the database
file is missing.
