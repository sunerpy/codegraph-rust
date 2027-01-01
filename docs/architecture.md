# CodeGraph architecture

This page describes the current Rust implementation. It covers ownership and
data flow; detailed CLI, MCP, storage, and golden contracts live in their owning
references.

## Workspace graph

The root `Cargo.toml` workspace list and each crate manifest are authoritative.
The following diagram shows normal (shipped) intra-workspace dependencies; test
and benchmark-only development dependencies are omitted.

```mermaid
graph TD
    core[codegraph-core]
    extract[codegraph-extract]
    store[codegraph-store]
    resolve[codegraph-resolve]
    graph[codegraph-graph]
    mcp[codegraph-mcp]
    watch[codegraph-watch]
    daemon[codegraph-daemon]
    ui[codegraph-ui]
    cli[codegraph-rs / codegraph binary]
    bench[codegraph-bench]

    extract --> core
    store --> core
    resolve --> core
    resolve --> extract
    resolve --> store
    graph --> core
    graph --> extract
    graph --> store
    mcp --> core
    mcp --> graph
    mcp --> resolve
    mcp --> store
    watch --> core
    watch --> extract
    watch --> resolve
    watch --> store
    daemon --> core
    daemon --> mcp
    daemon --> watch
    ui --> core
    ui --> extract
    ui --> store
    ui --> resolve
    ui --> graph
    ui --> mcp
    ui --> watch
    cli --> core
    cli --> extract
    cli --> store
    cli --> resolve
    cli --> graph
    cli --> mcp
    cli --> watch
    cli --> daemon
    cli --> ui
    bench --> core
    bench --> extract
```

| Crate               | Responsibility                                                        |
| ------------------- | --------------------------------------------------------------------- |
| `codegraph-core`    | shared types, node IDs, configuration, classification, logging        |
| `codegraph-extract` | source discovery, language/custom extraction, unresolved references   |
| `codegraph-store`   | SQLite/FTS5 schema, migrations, persistence, queries, leases          |
| `codegraph-resolve` | generic import/name matching and framework-aware resolution           |
| `codegraph-graph`   | traversal, impact, query parsing, search ranking                      |
| `codegraph-mcp`     | tool schemas/engine, `context`, rmcp stdio/streamable-HTTP transports |
| `codegraph-watch`   | incremental reconciliation and filesystem watcher                     |
| `codegraph-daemon`  | detached shared process, IPC, and process registries                  |
| `codegraph-ui`      | browser viewer: loopback JSON API, live channel, embedded `ui/` build |
| `codegraph-rs`      | clap CLI, agent installer, orchestration, shipped binary              |
| `codegraph-bench`   | equivalence oracle and benchmark harness; not shipped                 |

The dependency direction keeps extraction independent of persistence and keeps
storage independent of query presentation. The CLI is the product assembly root.

## Indexing data flow

```mermaid
graph LR
    source[Project files] --> scan[scan policy + language detection]
    scan --> extract[tree-sitter / custom extraction]
    extract --> facts[nodes + structural edges + unresolved refs]
    facts --> store[(SQLite + FTS5)]
    store --> resolve[generic + framework resolution]
    resolve --> edges[resolved edges]
    edges --> store
    edges --> synth[dispatch-edge synthesis]
    synth --> store
    store --> query[graph traversal + search]
    query --> cli[CLI]
    query --> mcp[MCP]
    watcher[watch events] --> reconcile[incremental reconcile]
    reconcile --> extract
    reconcile --> resolve
```

### Discovery and extraction

`codegraph-extract` applies project configuration, ignore rules, extension
overrides, generated-file signals, and deterministic path ordering before
parallel file parsing. A file then follows one of these paths:

1. a custom/embedded extractor (Vue, Svelte, Astro, Razor, Liquid, MyBatis XML,
   DFM/FMX);
2. a grammar-backed `LanguageSpec` and generic tree-sitter walker; or
3. file-level handling for formats that intentionally expose no language symbols.

The walker emits file/symbol nodes and structural ownership edges immediately,
and so the value references of a file, which need nothing outside it (see
[`data-model.md`](data-model.md#edges)). Calls, imports, type relationships, decorators, and framework evidence that need
global knowledge are stored as unresolved references. Per-file extraction is
fail-closed: an unsafe tree depth or fatal parse condition cannot leave a partial
replacement graph for that file.

File parsing can run in parallel because each input is independent. Persistence
and later resolution restore stable order before output; scheduler completion
order is never a graph contract.

Every path the index stores is in **stored form**: a project-relative path whose
segments are joined by `/`, each a stored name. A stored name is valid Unicode,
is not empty, `.` or `..`, and contains no `/`, NUL or backslash, and on Windows
no `:` ([`data-model.md`](data-model.md#files)). The rule lives in
`codegraph_core::project_path`, beside the lexical `check_within_root` and
`join_within_root`, which refuse a path with a parent, root or prefix
component. The scan, scope membership, the watcher's path normalization,
the git fast path of `status`, the extraction entry point and the Godot uid
walks accept stored names only. A directory entry whose name is not one is
skipped before any other decision: it is not stored, followed or descended
into, and the CLI names it in a warning
([`cli.md`](cli.md#live-file-watch)). The spelling of an ordinary path is
unchanged. On Linux and macOS the scan also does not follow a link into
`/proc`, `/sys` or `/dev`, unless the project root itself lies under one.

A reader that opens a file named by a stored row checks the row first, since a
database is not proof of its own contents. The watch lanes read through
`read_stored_source`, which refuses a path that is not in stored form without
touching the filesystem. Resolution readers fold the path lexically inside the
root and read nothing outside it. The walks that name the path-alias config
folders above a file, and the manifest folders a control-input row lists, name
none for a path not in stored form; the manifest reader reads a `\` in the path
as `/` first and then does the same. Godot's dangling-reference probe and the
dead-code source reader prove lexical containment before any probe, so a
reference that leads outside the root is reported dangling rather than probed.
The control-input rows a sync compares are computed from the stored rows in
stored form only, and each project path they digest or list passes
`join_within_root` first, or, for the Angular workspace markers (`angular.json`,
`nx.json`) and the `package.json` files framework detection reads,
`lexical_relative`, as their readers do
([control inputs](#daemon-and-watch-lifecycle)). The git fast path's record, the dependent and
binding lanes of a sync, and the Shopify theme lane check a stored row or a
recorded theme root the same way before they stat or list it. A row that fails
is read as unreadable. On Linux, the handle check every
reader shares also refuses an opened file on a pseudo filesystem (procfs,
sysfs, debugfs, cgroup and similar) before reading a byte. Serving source to a client adds a check
through the links on disk, `codegraph_core::containment`
([`mcp.md`](mcp.md#source-outside-the-project-root)); a project install of
agent files makes the same check before it writes
([`cli.md`](cli.md#codegraph-install--uninstall--wire-up-ai-agents)).

### Storage

`codegraph-store` owns a project-local SQLite database with FTS5. Fresh databases
start at the current schema; older supported databases advance through ordered,
transactional migrations. Foreign keys, WAL behavior, indexes, FTS triggers, and
lease/state gates are configured by the store rather than by callers.

See [`data-model.md`](data-model.md) for the current schema version, tables,
indexes, and migration history.

### Reading project and index files

`codegraph-core`'s `source_file` module holds the readers for every file a
project or its index directory supplies. Source files go through
`read_source_file`. Every other such file goes through one of two families:

- `open_regular_file`, `read_regular_file` and `read_regular_to_string` follow
  links, as indexing does. They read project inputs: manifests, `go.mod`,
  `tsconfig.json` and its `extends` chain, the root `.gitignore`,
  `codegraph.json`, `config.toml`, Godot scenes, and the source a stored row
  names.
- `read_regular_file_nofollow` refuses a link, dangling or not. It reads the
  state files codegraph publishes in the index directory itself, which are
  never links: `daemon.pid` and `writer.json`.

Both families refuse a FIFO, device, socket or directory from its `stat`
without opening it, open without waiting (on Unix with `O_NONBLOCK` and
`O_NOCTTY`, plus `O_NOFOLLOW` for the second family), and check the opened
handle again, so an entry replaced in between is refused as well. On Linux
that handle check, which `read_source_file` shares, also refuses a file on a
pseudo filesystem (`fstatfs`), so no reader returns content from procfs or
sysfs, links followed or not. On Windows the no-follow reader also refuses a
reparse point, and the handle check first asks the handle's type
(`GetFileType`): a handle that is not a disk file, such as a named pipe or a
character device like `NUL`, whose metadata can pass for a regular file's, is
refused with `InvalidInput` before a byte is read. A read that would wait fails
instead. No reader returns more than its limit, whatever size the file reports:
reaching the limit plus one byte is an error. A reader that already had a limit
keeps it; one that had none uses `CONFIG_READ_LIMIT` (4 MiB) for a project input
or configuration file and `STATE_READ_LIMIT` (64 KiB) for a state file. Godot
scenes and their `.gd.uid` sidecars are read under the project's
`indexing.max_file_size`, the limit they are extracted under as source files,
so one larger than that stays out of the uid maps. Each caller
keeps its decoding: strict UTF-8 stays strict, and lossy stays lossy.

A project input that cannot be read this way counts as absent, as a missing one
does. The project's `config.toml` is the exception: reading it fails the command
([`cli.md`](cli.md#files-codegraph-reads-from-the-project-and-index-directory)).
The index-state slots keep their own link check and are read through
`open_regular_file` within `STATE_READ_LIMIT`; a slot that is present but is
not a regular file, is larger than that, or cannot be read makes the index
`corrupt`. A database path that is a FIFO, device or socket is refused before
SQLite opens it. A read opens the index database itself through SQLite, where
it is: SQLite reads the pages each query needs, and nothing copies the file
into memory first ([`data-model.md`](data-model.md#connection-policy)).

An indexing pass sorts a failed source read with `SourceText::of_failed_read`.
A path that names no regular file any more (`NotFound`, `NotADirectory`, a
link that loops, or `InvalidInput`, the refusal of an entry that is no regular
file) gets no row, as a deleted file gets none. Any other failure is
`SourceText::Unreadable`: the file is recorded with how its read failed and no
content ([`data-model.md`](data-model.md#files)), and the rest of the project
is indexed. The scan takes each entry's type from its directory's listing and
admits a file only at a regular file reached through directories and links it
can follow: it passes by a file link whose target cannot be looked up, a
directory link that cannot be listed, and any entry that is neither a regular
file nor a directory. When a sync's stat of a stored path is refused, as it is
in a directory that lost its search bit, the sync first walks the path the
same way and removes the row where the scan would admit no file. It tells each
entry by the entry's own `lstat` or, when a directory above refuses that lookup
too, by the directory's listing, which such a directory still gives; it lists
each directory once a sync. Only where a directory cannot be listed, so that a
full scan fails as well, does it tell a link by the record of the links the
last full build followed.
`probe_source_file` opens a file the way `read_source_file` does and closes it
unread; it never opens a file over the size limit. A sync and the
pending-change inventories ask it before they take an unchanged size and
modification time for an unchanged file, since a change of mode or owner moves
neither.

### Writing index-directory files

A repository can commit entries under `.codegraph/`, and a pull can replace
them, so any name codegraph writes there may hold a link to a file or directory
outside the project, a dangling link, or a FIFO. `codegraph-core`'s
`managed_file` module writes the entry itself and never what a link names:

- `create_fresh` removes whatever holds the name (a file, a FIFO, or a link,
  dangling or not, removed itself) and then creates the file exclusively, for
  reading and writing. A directory is refused rather than removed. An entry
  that appears in between makes the create fail instead of being followed.
- `open_append_regular` appends to an existing regular file or creates one when
  no entry has the name. A link (dangling or not), FIFO, device, socket or
  directory is refused without being opened.
- `ensure_real_dir` creates a missing directory one level deep and accepts an
  existing one only when it is a real directory, not a link.

The two file helpers open without following a link and without waiting (on
Unix with `O_NOFOLLOW` and `O_NONBLOCK`) and check the opened handle again. On
Windows all three count a reparse point as a link, which covers a junction, and
the file helpers open with `FILE_FLAG_OPEN_REPARSE_POINT`; a directory link or
junction cannot be removed as a file, so `create_fresh` refuses it.

The callers are the index spill files, which are read back through the handle
that wrote them instead of being opened again by path; `daemon.log`, which
falls back to discarding the daemon's output; the default `diagnostics/`
directory and the debug logs moved into it, which fall back to a temporary name
in the project root; and the daemon's temporary records `daemon.pid.<pid>.tmp`,
`.bound` and `.reassert`. Every one is renamed or removed as the entry itself.
The viewer's trail temp file is created exclusively under a name with the pid
and a random part, `<slug>.json.<pid>.<random>.tmp`, so a name that is taken is
passed over rather than removed. The database and its sidecars,
`index.lock`, the state slots, `.gitignore`, the uninit tombstone and
`writer.pid` keep their own no-follow handling. When `.codegraph` itself is a
link, `IndexPaths::resolve` refuses it before any of these writes, including
the debug log and `daemon.log`, which are opened before the index lease is
taken. A new index directory is created by `IndexLease::create_exclusive`
relative to the project folder it opens without following a link in the last
component. Before it creates anything, it reads the physical identity of the
open folder from the handle (`project_identity_of_open_directory` in
`codegraph-core`, encoded and hashed as `IndexPaths::project_identity` is) and
compares it with the identity the paths were resolved with. A folder replaced
since the paths were resolved, or one a replaced folder above it leads to, is
refused with `IndexLeaseError::ProjectReplaced`, and nothing is created in it,
for `init`, `index` and automatic initialization alike. The lock of an index
directory that exists with no lock and no index state, such as one holding only
`config.toml`, is added by `IndexLease::create_exclusive_in_existing_root` after
the same check, relative to the index directory it opens without following a
link from the opened project folder. [`cli.md`](cli.md#files-codegraph-writes-in-the-index-directory) lists
what each case looks like to a user.

### Resolution

`ReferenceResolver` reads the complete extracted snapshot (or the bounded
streaming path for very large graphs), then applies deterministic strategies.
On the snapshot path a full index resolves its references in batches, and the
next batch resolves on the thread pool while the one before it is written; that
batch's `extends`/`implements` edges join the snapshot's inheritance adjacency
before the next batch's context is built, and the batches' edges are inserted in
batch order, so the graph is the one a batch-by-batch loop writes.
Every entry (the full index's batches, the serial pass, a sync's scoped pass)
resolves and persists the wiring references first, imports and `extends`/
`implements` supertypes, and the rest after them, so a call on a receiver
typed as a subclass reaches a method its base declares within one pass. A C
or C++ base is resolved only by C++ name lookup (the scopes around the
deriving class, its file's namespace aliases and `using` lines, a
translation unit's own classes), never by the strategies below:

1. language-aware imports, re-exports, packages, and paths (a CommonJS
   `require('./x')` imports its file, and a call through a `require` binding
   follows `module.exports`, `exports.name = …`, a `require(…).member` and a
   `.default` the way the module exports them; `export * as ns` exports the
   namespace alone, a namespace import's `z.core.fn()` continues into it, and
   `import { default as X }` is the default import; a Python name imported
   from a package follows the package's named and star re-exports to its
   definition, three modules deep; a call on a value another file exports
   (`store.add()` after `import { store }`, with `export const store = new
Store()` there) reaches the method of the class that file imports or
   declares when several classes share the name, in a component's script too
   (upstream #2644); an import, an include or a module path
   takes the first of its candidates, in its language's order, that the index
   holds, never a file only on disk, such as one the configuration excludes,
   nor a directory);
2. qualified, scoped, receiver/type, lexical, and exact-name matching (a
   receiver written as, or inferred to be, a type the project does not declare
   stops the name guesses, except that a C# call still reaches the one
   project extension method in scope that takes that type as `this` and fits
   its arguments; a class-name receiver also reaches the class
   methods its declared supertypes provide; a receiver-word guess never takes
   a framework-dispatched handler, an unnamed test double or, through
   another object, the caller itself (below); in a language that overloads
   by arity, a call then moves to the same-owner overload its argument count
   fits, or in Swift its argument labels), then a
   last-resort fuzzy match that ignores case only in PHP, Pascal and CFML,
   whose identifiers do;
3. detected `FrameworkResolver` implementations; and
4. bounded follow-up passes for relationships that require graph conformance.

A reference from code that is no test (`is_test_path`), in a project that
indexes Jest or Vitest manual mocks (files under a `__mocks__/` directory),
resolves on a mockless view: a twin of the snapshot or store context, built
the first time such a reference asks, whose lookups by name, lower name,
qualified name and kind, and the method and callable lookups over them,
answer as if no mock were indexed, in the whole graph's order. The twin
keeps run caches of its own, so every table derived from those lookups is
the view's; lookups by file, id, file list and basename, and the
conformance pass, read the whole graph. Test code, a mock included,
resolves on the whole graph. A mock that comes or goes needs no sync lane:
the nodes it adds or removes touch the names it declares, which re-opens
the references to them as any declaration does, and they resolve again on
the view.

A TypeScript, TSX, JavaScript, JSX or ArkTS reference, or one in a Vue,
Svelte or Astro script, written outside every named class expression
(`register(class Widget {…})`), or naming one it is not written in,
resolves the same way on a class-expression-free view: a twin, built
the first time such a reference asks, whose lookups by name, lower name,
qualified name, kind and file, and the method and callable lookups over
them, leave out the classes those expressions declare and their members,
and whose name pre-filter drops a name only they carry. The classes are
read from the whole graph once per pass: class nodes with a signature (a
class expression's head; a declaration has none), less one a CommonJS
module exports (`module.exports = class Router {…}`), which importers bind
as a declaration. A mockless view's twin hides both. A reference inside
a class expression resolves on the whole graph.

Exact-name matching scores its pick by the evidence that decided it. The one
candidate its scope filters leave scores 0.9, or 0.5 in another language
family (a `.tsx` call to a `.ts` helper stays in one, as does Kotlin calling
Java or C++ calling C); a survivor the filters cut out of several, in another
language family, is declined instead when its language or the reference's has
no code family: the language gate after the pipeline would let it through.
Of several candidates, the pick (ranked by file, directory proximity, language,
kind and export, with C, C++ and Objective-C ranking as one language and the
very language only breaking a tie) scores 0.9 when it is the one candidate in
the reference's own file, is not the caller itself, and, as a member of a
type, module or namespace, belongs to one the caller is inside; 0.8 when the
candidates ranked as the reference's language are all copies of one symbol
(the same qualified name, kind and file name) and it is the copy whose path
shares the most leading directories with the reference's, unless it is the
caller itself; else 0.7 when the two paths share two leading directories and
0.4 when they do not. Directory proximity is capped, so on a deep tree the
copies of a symbol tie; wherever the ranking is used, a tie goes to the copy
that shares more leading directories with the reference than any other.

Before that ranking, and before its ceiling on candidates, a call that means a
member of the class it is written in is looked up by scope (upstream
`25776014`, `enclosing_members.rs`): a receiver-less call in Java or Scala, or
a `this.`, `self.` or `super.` call in TypeScript, JavaScript or Python
(Python's `cls.` too), whose receiver is read back from the call's line. The
caller's own class's member comes first, then what the class inherits through
its resolved `extends` and `implements` edges, at most four levels up (five
for Python, as a call through a class name reads them), a
class's member before an interface's or an abstract declaration; then, for a
bare call only, the classes it is nested in. The supertypes are walked breadth
first, in the order the clauses write them; a Python class's in its method
resolution order (C3, formed from those edges), where `self.m` is looked up. A
`super.` call skips its own class and never reaches an abstract declaration.
The member found scores 0.9; when its class declares the name more than once,
the ranking picks among those overloads only, so a sibling class's namesake
declared nearer the call stays out. A bare call stops at a type that has no
resolved supertype edge but whose head names a supertype, which may declare
the member, and the call keeps the ranking's answer; so does a call the edges
reach no member through, a Python class whose bases have no consistent order
(or lead back to a type being ordered, or reach past the five levels: a type
read at the last level has resolved bases of its own), a JS `self.` (the browser's global
unless the file binds it), a line too long around the call's column to read, a
class with more supertypes than the walk's budget, and C, C++ and Objective-C,
which keep their own lookups. Each type's supertypes are read once a pass, and
a call reads only the innermost scopes of a very long qualified name.

A receiver-word guess whose one candidate is the method making the call, on
a receiver that is another object, gives no edge: that guess would otherwise
make a wrapper handing its call on (`wrapped.unbind(value)` inside `unbind`)
look recursive, and a method value taken the same way (`later(wrapped.once)`
inside `once`) is matched as that call is. Recursion through another
instance of the caller's own type gets no edge either. The guess stays for a
receiver naming the current object (`this`, `self`, `Self`, `super`, `cls`;
such a call reaches the guess only when the owner's name has that word); for
a Go call, which reaches it only on a local the resolver could not type,
mostly a range variable over the type's own children; and for a C# extension
method calling itself on an element a lambda of its body receives
(`Select(value => value.LiteralValue())`). Only the guess's self loop goes:
a Scala or Swift call down a receiver chain (`holder.wrapped.unbind(value)`
inside `unbind`) then matches its bare name, and the exact-name match links
it to the caller itself, as upstream's does.

The selected target then passes fail-closed correctness gates: language/module
visibility, C-family macro and translation-unit scope, Go local bindings,
external-import locality, and target-kind eligibility. A JS-family import is
from outside the repository only when the importing file's package.json, or
an enclosing one, declares the package (a `workspace:`, `file:` or `link:`
dependency is the repository's own, and a Deno import map counts), or it is a
Node built-in, `@std/…`, a runtime scheme (`node:`, `npm:`, `jsr:`) or a
framework's virtual module (`$app/…`, `astro:…`); an alias the resolver does
not follow (`$lib/…`, `~/…`) stays the project's. A JS-family import's path
alias comes from the `tsconfig.json` or `jsconfig.json` nearest the importing
file below the root that declares `paths` or a `baseUrl` (a monorepo app's own
`@/*`, upstream #2165; a nested Vite app's `"baseUrl": "src"`, #2649), then from
the root's. A specifier shaped like a package is also read through that config
(the most specific `paths` pattern, then a declared `baseUrl`; a rooted
`/imports/x` through `paths` only), binding only an indexed file and, for a
package a manifest declares, only a declaration file the project keeps for it.
A sync that adds files resolves again, where it is written, each failed import of
a scoped package (`@acme/common`), of the importing file's own folder or the
one above (`.`, `..`), or of a Python module written relative to the importer's
package (`...`, `.models`), whose stem key a crowded tail would leave out: no
added file's name key finds those, or none past the per-key ceiling, so each distinct
name, directory and language is resolved once over the written store, and a
file whose import now names an added file is re-resolved whole. So is a file holding
a Python from-import under an alias (`from . import helpers as h`) when the
submodule it names has just appeared. The alias can already point into a star
re-export. The retry checks the original name against the added files' path keys
and resolves each matching submodule once per importing directory. So is every file, at any count, holding a failed undotted
Python import (`from config import DEBUG`, `import config as cfg`, `import config`)
of a module or package the sync adds at the project root (`config.py`,
`config/__init__.py`): those names' failed references are read by name, one lookup
for all of them. A bare JS-family import of a workspace member's
package resolves into the member's folder. The members are the folders the root
`package.json`'s `workspaces` (an array, or Yarn's `{ "packages": [...] }`) and
`pnpm-workspace.yaml`'s `packages` name, a glob matched folder by folder: `*`,
`?` and `{a,b}` within a name, `**` across folders, breadth-first with each
folder's names in name order, so a member nearer the root keeps a name a deeper
one also declares. A wildcard never matches a dot folder, `node_modules` or
`bower_components`, and a `**` also skips `test` and `tests`; a folder the glob
writes out is entered whatever its name. One load reads each entry once, by its
normalized text, lists each folder once, however many globs reach it, and reads
each folder's manifest once; its globs together list at most 10,000 folders,
none more than eight levels below its glob's literal prefix, and the load counts
its work against one budget of 200,000 steps: a glob matching a folder's name,
each place a negated glob may be at matching a folder of a member's path, and
an exact entry, or a `**` that matches no folder, naming its folder each take
one; a wildcard match takes one for each 32 of its byte pairs (the segment's
bytes times the name's), the first of them that step, so `*` on a name of up to
32 bytes still takes one; compiling a wildcard segment's expression, a negated
glob's too, takes 500 for each 32 bytes of the segment; and probing a member
folder's manifest, or an ohpm member's for its `main`, takes 18, its first
4 KiB included, and each further 4 KiB it reads 220. These rates follow the
costs measured: the worst for a match, a compile and a piece, and a small
manifest's for a probe. So one load compiles at most 12,800 bytes of segment
(and at most 400 expressions), matches at most 6.4 million byte pairs beyond
the first 32 of each match, probes at most about 10,500 member manifests (each
after the step that names its folder) and, with ohpm members' probes, which
take no such step, at most 11,111 manifests (200,000 / 18), and reads at most
about 3.6 MiB of them past their first 4 KiB. A monorepo whose members'
manifests each pass 4 KiB therefore stops at the step budget after about 840
members (each takes 1 + 18 + 220 steps or more), with the warning below. A
charge past those first steps is taken only when the budget holds it whole,
and otherwise its work is not done: a walk stops there, keeping the members it
found, and no later walk lists a folder, as none does once the steps are
spent; a folder whose negation check, probe or read the budget refuses is no
member, and no import of an ohpm name whose `main` probe or read it refuses
resolves, so nothing is guessed in its folder, which stays a member's folder,
and later entries go on with the steps left. Folders a walk queued before it stopped
stay counted among the 10,000 though unlisted; since no later walk lists, none
loses a folder to them. A run of `**` is read as one. When an index's or a sync's control-input read of the workspace
stops at either budget, the process logs a warning, once for each project, and
each later read that stops logs it at debug level (a daemon reads the
workspace again on every sync). A load whose budget is spent finds no member
past the point it stopped. What a negated glob (`!**/example`) matches is no
member. An entry is read with `\` as `/` and
normalized lexically (`lexical_relative`): one that could leave the root
(`../x`, `../*`, `packages/../../x`, an absolute, drive or UNC path) names no
member, and nothing outside the project is read or listed for it. Every folder
the loader reads is joined to the root under the same rule, which also refuses
a first segment shaped like a drive (`C:web`). A member folder an entry writes
out, or a glob's literal prefix before its first wildcard, that is a link inside
the project to a folder outside it still counts: the rule is lexical, and
indexing follows such a link too. A wildcard, and the literal segments after it,
never step into a link, as upstream's walk does not. An ArkTS import resolves as a TypeScript
one, with ArkTS's own extensions and ohpm's `Index.ets` entry, and a bare name an
`oh-package.json5` `file:` dependency declares is the workspace member it
names, which resolves to the member's `main`: a bounded walk reads every
`oh-package.json5` of the project, a member's manifest is read for its `main`
under the same step budget, once a load however many names, or paths through
links inside the project, point at the file, and a name two manifests point at
different directories, or a target or entry outside the project, is no member.
No import of a name whose manifest probe or read the budget refuses resolves,
neither the bare name nor a path into its folder, and no shorter member's
folder takes its imports; the folder, which the `file:` dependency names
without the read, is still a member's, so the ArkUI router and emitter bridges
scope its files by it as they do when the read fits. Nix has
no ambient cross-file namespace: a static relative path import (`import
./x.nix`, `callPackage ./pkgs/hello`, a module's `imports = [ ./a.nix ]`)
resolves by import alone, to the indexed file its path names or a directory's
`default.nix`, and a name match from Nix into another file is dropped, as is
another language's name match onto a Nix node. Terraform's scope is a module
directory: a Terraform reference resolves only through the `terraform`
resolver, to a declaration of its own directory, or, for a `.tfvars`
assignment and a provider configuration, of the nearest ancestor directory; a
module block's `:`-scoped references bridge to the entry file, variables and
outputs of its local source directory, and a cloudposse remote-state output to
the one directory of the component's name that declares it; a registry or git
source stays unresolved. An Erlang `-behaviour(m)`, and each name an OTP
application resource file writes, resolves only to an Erlang module, and a
macro use only to a `-define` of its name, the file's own or that of the one
header defining it. Calls in Vue, Svelte and
Astro components follow the JS/TS rules and, like ArkTS, see the JS
built-ins, unless the file imports its own binding of the built-in's name.
A result that lands on
the referencing node itself is kept only when nothing rules it out: a call
written through `super` / `base` / `parent::`, on another object's value, or
from a value's initializer is not a self-call, and a type never inherits from
itself (the other type of its name its written qualifier leads to is taken
instead, or none). A name match from non-test code never reaches a symbol
in a test suite (a test source set, a `tests/` / `spec/` / `e2e/` tree, a
`FooTest.kt` / `test_foo.py` / `foo.test.ts` / `foo_unittest.cc` file): test
support a project ships (`testing/`, `fakes/`, a `*-test` module) stays in
reach, and so does a C or C++ file the reference's translation unit
includes. No name match reaches a route, which is named by the URL it serves: a
Django URL that reads like a name (`path('path', …)`) answers no call or
import of `path`, and no call's name match reaches a Spring config key, a
YAML or Properties `constant` (upstream #1180). Nor does name matching offer
or count the component and prop nodes a native view manager mints (an
Objective-C Paper manager's, a Java or Kotlin one's), which share the names of
the view class and its properties; a JavaScript-family spec's component and
props are name-match targets. A type name a declaration around the reference declares as a type
parameter (`class Foo<T>`, `def f[A]`, `<T> T max(`, `template <typename T>`) is
that parameter, never a project type of its name; a Scala def's value
parameter is that parameter, and a bare Scala type name reaches another
type's member only from inside it, a subtype, or a file importing its members
(otherwise the type of that name in scope is taken). A function or type
declared inside a function is reached only from inside it, and a Python name
passed as a value that its function binds (a parameter, an assignment, a
`for` / `as` target) is that local, unless a pytest fixture of its name is in
reach (its own module, or a `conftest.py` above it); a JS/TS name the calling
function binds itself (a parameter of any type, or a `var` / `let` / `const`
above the reference) is that local, never a same-named function elsewhere in
its file, and a parameter, local or nested declaration in scope where the
reference is written, in the calling function or one around it, shadows the
file's import of the name too (read from the calling file's blanked code,
`js_call_scope.rs`); a name destructured from a call's result
(`const { login } = useAuth()`) is the function the callee returns under
that key.
A name match from another file never reaches an ES module's top-level binding
the module does not export (the `export` keyword, an `export { … }` list,
`export default x` and `export default { … }` export it; classic scripts,
CommonJS and `.d.ts` files keep their globals), nor a declaration in a Svelte
instance `<script>` or a Vue `<script setup>` (a `<script module>`, a plain
Vue `<script>` and a type a `<script setup>` exports stay importable); the
blocks are the `<script>` elements the extractors read, so a self-closing
`<script … />` opens none. A name
match from another file never reaches into a minified script (`*.min.js`, `*-min.js`, a script
whose text is mostly code on lines of a thousand characters, or a webpack
build), though what an import names still binds and calls inside the script
still resolve; a sync that changes such a script re-resolves the references
naming its symbols, since its verdict can flip with no symbol moving. Pure JS-family alias
bindings may forward to a unique callable; wrappers and ambiguity stop at the
binding. A framework-resolved edge carries its own reachability proof and is not
erased by ordinary source-language visibility (for example Tauri IPC to a
private Rust command).

The registered framework candidates are Laravel, Drupal, Express, NestJS, React, Vue, Godot, Tauri,
Nuxt, React Router, TanStack Router, Next.js, Svelte, SvelteKit, Vue Router, Angular Router, Astro, Django, Flask, FastAPI, Rails, Spring, Play, the React Native bridge, Expo modules' JavaScript side, Expo Router, Go, GoFrame, Rust (axum and actix), ASP.NET, SwiftUI, UIKit, Vapor, the Swift–Objective-C bridge, Expo modules' Swift and Kotlin declarations, Fabric's view components and Terraform. Strategy 1 asks them in this order: the first to answer `>= 0.9` wins, and among lower answers the most confident, the earlier on a tie. An answer of the React Native or the Swift–Objective-C bridge below `0.9` only fills in: any other candidate whose target is in the reference's own language (TypeScript, TSX, JavaScript and JSX counting as one) takes its place, even a less confident one. A port takes the place upstream's `FRAMEWORK_RESOLVERS` gives it among its ported neighbours (Laravel and Drupal first, Express before NestJS, Astro between Angular Router and Expo Router, Django, Flask and FastAPI after Astro, Rails after FastAPI, Spring and Play after Rails, Go between Expo Router and GoFrame, Rust and ASP.NET after GoFrame, SwiftUI, UIKit and Vapor after ASP.NET, the React Native bridge and Expo modules' JavaScript side just before Expo Router, the Swift–Objective-C bridge, Expo modules and Fabric after Vapor, Terraform last), and one placed ahead of others answers below `0.9` or only for references they do not claim. Each activates only when its detection guard
matches, and resolves only references written in its own languages (React
and Vue their scripts', Express and NestJS TypeScript and JavaScript, Django, Flask and FastAPI Python, Rails Ruby, Spring Java, Kotlin, YAML and
Properties, Play Scala, Java and YAML, Laravel PHP, Drupal PHP and YAML, ASP.NET C# and Razor, the Go resolver Go, the `rust` resolver Rust, SwiftUI, UIKit and Vapor Swift, the React Native bridge and Expo modules' JavaScript side the JS family, the Swift–Objective-C bridge Swift and Objective-C, Expo modules and Fabric none (they extract their nodes from Swift and Kotlin, and from JS-family, Objective-C, Java and Kotlin files), Tauri the JS-family
`invoke` sites and Rust; Godot and Astro stay universal), and a resolver's
claim takes a reference past the name prefilter only in those languages
(upstream `frameworksFor`, #2415); Laravel's claim takes only a Laravel
route's references, and Drupal's only a routing file's and the `hook_X`
names, where upstream claims the names wherever they are written. React and NestJS detect a
dependency in any `package.json` detection reads (upstream #2395): the root's
and up to 24 nested ones, first those one or two directories down on the path
to an indexed file, then those deeper above JavaScript-family code
(`src/Web/ClientApp/`), shallowest first, never one inside `node_modules`. A
framework may name the packages its apps declare (upstream #2129); when some
manifest declares one, its extractor runs only on files whose nearest
`package.json` naming any such framework names it, so a router reads its own
app in a monorepo. Nuxt names `nuxt`, `nuxt3` and `@nuxt/kit`, Next.js `next`, Vue Router `vue-router`, `nuxt` and `nuxt3`, Expo Router `expo-router`. Nuxt is detected by one of them or a `nuxt.config.*` file (upstream #2130) and reads its file routes: a `pages/` file is a screen route (a top-level `pages/index.vue` is `/`) that `calls` its own file's component (#2267), never a same-named one; `server/api/` files are endpoints and `middleware/` files functions. Vue resolves component references, compiler macros and Nuxt's auto-imports and extracts nothing. Next.js is detected by its dependency or a `next.config.*` beside a route file and reads `app/` and `pages/` file routes (F3): a page is a route named by its path (a `(group)` dropped, `[slug]` as `:slug`, `[...all]` as `:all*`) that `calls` its default export; a `route.ts` handler is one `GET /path`-style endpoint per exported method, referencing it; a `pages/api/` file is `ANY /path`; layouts, parallel and intercepting routes are none. A Next navigation call (`router.push`, `replace`, `prefetch`, `redirect`, `permanentRedirect`, `NextResponse.redirect`) under a Next app whose href names a page becomes a `navigates` edge with the `href` and `navMethod`, one per arm of a conditional; a path two apps serve goes to the calling app's page. Expo Router is detected by its dependency or an `app/_layout` beside an `app.config.*` and reads the files under `app/` (or `src/app/`) as screens (F2): a screen is a route named by its path (a `(group)` dropped, `[id]` and `[...rest]` kept, `index` the directory's own path) that `calls` its default export; layouts, `_` and `+` files other than `+not-found` are none, and a `+api` file is one `GET /path`-style endpoint per exported method (#2135). A navigation call (`router.push`, `replace`, `navigate`, `dismissTo`, or a project wrapper named like `safePush`) becomes a `navigates` edge to the screen its href names, a relative href read from the calling screen's directory; the call matches only the screens of its own Expo app (the longest directory above an `app/` that holds it), so a file under no Expo app is not read, and a path two screens of that app serve stays unresolved. React extracts only React Router routes, from `.tsx`/`.jsx` files too (components and hooks are the tree-sitter extractor's, upstream #841): a JSX-capable file's `<Route>` elements and, in a file that makes a router (`createBrowserRouter`, `createRoutesFromElements`, `useRoutes`, …), its route objects, each a route named by its path with nesting composed (F4). An index route is the page at its parent's address, a route around others is the layout they render inside (a reference whose edge carries `layout: true`), a route that renders `<Outlet />` renders nothing of its own, a `lazy: () => import('./x')` route renders the module's default export or else its `Component` export, through barrels (#2400), a loader that picks an export (`const { Page } = await import('./x'); return { Component: Page }`, a `.then` callback, `(await import('./x')).Page`, an `async lazy()` method, React Router 7's object of lazy properties) renders that export (#2480), one that hands back `Outlet` renders nothing of its own, one that hands over only a `loader` makes no page, and a path built from a constant (`paths.app.root.path`) is named from the constant's object literal before anything resolves, keeping its id; the route's language is tsx in a `.tsx` file and jsx elsewhere. A table another file hands the router is read too (#2400, #2423, #2668, #2672): from each non-test file that imports React Router and hands a table to `useRoutes` or `create*Router`, or maps an array into `<Route>`s from each item's own fields (`AppRoutes.map(({ element, ...rest }) => <Route {...rest} … />)`), the table is found where it is declared, imported or re-exported, or as what a function a value calls returns (each `return` of its own, through `useMemo`), and its route objects and the tables they name (`...authRoutes`, `children: adminRoutes`) become routes under the path they are mounted at, inside the layouts around them when the table is written in the same file; a `{ path, element }` menu nothing hands the router is none. These routes (`route:<file>:<line>:table:<path>`) are cross-file nodes: after the constant naming, a pass compares the routes every table gives now with the ones stored, inserts the new ones with their references and replaces one whose name or references changed, the edges that reached a removed one re-resolved, before anything resolves, in an index, a migration, every sync and the orphan sweep. A PascalCase module-level value a file declares is, wherever that file uses it, the component of the module its lazy wrapper loads (`Loadable(lazy(() => import('./x')))`, `dynamic(…)`, either branch of a conditional), else the function it wraps, else the declaration itself (#2420). React leaves a name the file imports to import resolution, but for a component tag imported from a module of the project: it renders what that module exports under the name, through an `index` that forwards it, past a wrapper around it (`export default observer(AppSidebar)`, `memo(Blurhash)`) or a value holding another module's component (#2563), where import resolution's answer differs or is missing. React reaches a hook or context by name only in the file that declares it (#2120, #2240). React Router is detected by `react-router`, `react-router-dom` or `react-router-native`: a navigation call (`history.push`, `history.replace`, `navigate`, `router.navigate`, `redirect`) whose href names a route of its own app (the directory above the file's first `src`, `pages`, `app` or `routes` segment, else its own) becomes a `navigates` edge with the `href` and `navMethod`, a route-config helper's href (`paths.x.getHref(id)`) and a local's static initializer read too, one edge per arm of a conditional; a path two routes of that app serve stays unresolved. TanStack Router is detected by `@tanstack/react-router`, `@tanstack/solid-router`, `@tanstack/router`, `@tanstack/react-start` or `@tanstack/start` and reads each file's own routes (F5): `createFileRoute('/posts/$postId')` names its route by the pattern, `$id` written `:id`, a bare `$` a splat, `_layout` and `(group)` segments dropped and an index's trailing `/` its parent's address, and `createRoute({ path, getParentRoute })` composes its address through the parents its file declares; a pathless layout, a root route, a route whose index child renders its address, and a file route in a file that renders `<Outlet />` or is named `*.route.tsx` are no address of their own, one address of a file is one route with its index winning, and each route `calls` the component it names. A navigation call (`navigate({ to })`, `router.navigate`, `Route.navigate`, `throw redirect({ to })`) whose `to` pattern names a route of its own app becomes a `navigates` edge with the `href` and `navMethod`; a computed `to`, a search-only navigation and a path two routes of that app serve stay unresolved. Vue Router is detected by `vue-router`, `nuxt` or `nuxt3` and reads the routes tables (F6) of a file that builds a router (`createRouter`, `new Router`, a `create*History` call), imports `vue-router`, writes a `routes` array or sits in a `router/` or `routes/` directory: a `routes: [` field or a declaration named for routes (`constantRoutes`, `const routes: RouteRecordRaw[]`, `tableRouter`) holds route objects, each entry a route of its own named by its path, a child's joined onto its parent's (`children` read only from an array written in place), that `calls` the component it names and references each parent's component as a layout (`layout: true`); a parent that a child's path claims or that redirects is a frame, not a page, and a top-level path not starting with `/` is none (#2130). The component is what the router file's import of an identifier takes (a named import the module-level node exported under that name, at its declaration or through an export list or the modules that re-export it, a default import the module's default export), or the default export of the module a lazy `() => import(…)` names, a `.vue` file's own component; the module is found as the router file resolves the import or else, for an alias, as the one file of its app whose path ends as the specifier does. A route names an identifier through a reference only Vue Router answers (`component:<name>`): where the import names a module that is not found or holds no such component, the route renders nothing, and only an identifier no import reaches is looked up by name (a declaration of the routes file, else a component of that name). A navigation call (`router.push`, `router.replace`, `this.$router.push`, `$router.push`, `navigateTo`) reaches by name the route of its own app that the table names so (`{ name: 'login' }`, an edge with `by: name`), and otherwise by its path a config route or a Nuxt page of that app. The destination is read whole: a string, a template whose holes fill whole segments (`` `/posts/${id}` ``), a conditional of them or a local initialized to one, and of an object destination only its own `name` and `path`; a concatenation (`'/redirect' + fullPath`, a comment between the two or not) or a hole sharing a segment (`` `/redirect${fullPath}` ``) reaches nothing, and a name or path two entries of the app carry stays unresolved. A bare `navigateTo` is the Vue resolver's Nuxt auto-import first, as in colby at `e8ddc4e2`: it binds to its own caller and navigates nowhere. Svelte is detected by `svelte` or `@sveltejs/kit` in the root `package.json` or by any `.svelte` file and reads a SvelteKit page's route: a `+page.svelte` under a `routes/` directory is a route named by its directory below the first `/routes/`, a `(group)` folder and a parameter's `=matcher` dropped (#2131: `[slug]` is `:slug`, `[[lang]]` `:lang?`, `[...rest]` `*rest`); a layout, error page, endpoint or loader is none. It resolves a Svelte 5 rune to its own caller, `$store` in a component to the one variable or constant of that name its file declares, an import of `$lib/x` to the file `src/lib/x` of the importing file's app (as written, or with `.ts`, `.js`, `.svelte`, `/index.ts` or `/index.js`), an import of `$app/…` or `$env/…` to its own file, as colby does, and a capitalized call to the one component of that name in the calling file's directory or below, else to the one anywhere. SvelteKit is detected by `@sveltejs/kit` in any `package.json` detection reads: a `goto(path)` or `redirect(status, path)` whose destination names a page of its own app becomes a `navigates` edge with the `href` and `navMethod`, one per arm of a conditional; the destination is read whole, as Vue Router reads it (for `goto` also a local initialized to one), and a `[[optional]]` page also serves its path without the parameter unless a page serves that path. A rest page, a computed destination, an absolute URL and a path two pages of the app serve stay unresolved. Angular Router is detected by `@angular/router` or `@angular/core` and reads the routes arrays of each TypeScript file (no declaration file) that imports `@angular/router` (upstream #2113): an array typed `Routes` or `Route[]`, handed to `RouterModule.forRoot`, `RouterModule.forChild` or `provideRouter`, a file's `export default [`, or a `const` whose array says `as Routes` or `satisfies Routes` holds route objects, their fields in any order, each child's path joined onto its parent's (`children` read only from an array written in place). Each screen is a route (`route:<file>:<line>:<path>:angular`) that references the component it renders, a `component` class through import resolution or the `@Component` class a `loadComponent` import picks (the member `.then(m => m.X)` or `(await import(…)).X` takes, else the file's default-exported component, else its only one, else its default-exported class), and references the component of each layout around it in its own file (`layout: true`; the layouts around a mount are not carried into the file it loads). A route with `children` is a layout, a screen only where no child claims its address; a `redirectTo` entry, a `**` path, a custom `matcher` and a computed path are no screens, and of two entries of a file at one path the first is the route. A file's routes are named as if the file were mounted at `/` and renamed after extraction under the path that lazy-loads the file (#2133): a `loadChildren` import, followed through barrels (an Nx library's `src/index.ts`, up to four hops) and through the routing modules an NgModule imports, a file mounted from two places under the first mount in path order, as in colby, and each file of a cycle of mounts under its own chain up to the file that repeats. A constant path segment (`internalRoutes.account.path`, an enum member, a class's static field or the object it holds, a destructured or plain alias, a `$localize` default, a `+` of strings and constants, a template whose holes are constants) is read from its declaration, through the barrels that forward it, and a constant's nested object only where it is written in place. A navigation call (`router.navigate`, `navigateByUrl`, `createUrlTree` or `parseUrl`, on `this.router` or `this._router` too) whose destination names a route of its own app becomes a `navigates` edge with the `href` and `navMethod`: the app is the nearest directory above a routes file that holds an `angular.json` or an `nx.json`, else its conventional app root, and a file under no app's root uses the only app's routes. The destination is a command array (`['/article', slug]`: a hole for each computed element, a matrix-params object ignored, and for a call a bare first segment such as `['project', 'issue', id]` read from the root), a static string, `'/editor/' + slug`, a route constant (`internalRoutes.zen.routerLink`, or one whose arrow function builds the commands), a property of the calling class, or any of those `.concat(…)`, one segment per argument; a conditional or a template is read whole, a relative arm or one that leaves the site (`//auth.example.com/login`) drops out first, and a call with `relativeTo` reaches nothing. A redirect gives its path the route it leads to, followed through the other redirects at most four hops, and `/` that no route or redirect serves takes the route of the app's root `**` redirect; a path two routes serve, or whose redirects lead to two routes, stays unresolved, and a route or a redirect whose path holds a constant the cross-file pass could not read is in no table, though its app still counts among the apps. Its templates' `routerLink`s are the synthesis stage's Angular pass's. Astro is detected by a truthy `astro` among the root `package.json`'s `dependencies` and `devDependencies` (a dev dependency overriding) or by any `.astro` file. Each `.astro`, `.ts`, `.js` or `.mjs` file under a `src/pages/` directory, but for one with a segment starting with `_` below it and a `*.config.*` file, is a route `route:<file>:<path>:1` named by its path (`index` its directory's, `[slug]` as `:slug`, `[...rest]` as `*rest`): a page `calls` its own file's component (#2267), never a same-named one, and an endpoint references each HTTP method it exports (`export const GET`, `export async function POST`). Astro resolves the `Astro` global and its members (`Astro.redirect`, `Astro.cookies.has`), which it claims ahead of the name prefilter, and an `astro:*` module import (`astro:content`, `astro:assets`, …) to their own source node, and, in a `.astro` file only (#2245), a PascalCase name it references or calls to the one component of that name in the file's directory or a directory below it, directories compared whole, else to the one component of that name in the project; two candidates resolve nothing. Express is detected by `express`, `fastify`, `koa`, `hapi` or `@hapi/hapi`, or by a file whose path holds `routes`, `controllers` or `middleware` and whose text holds `express`, `app.get` or `router.get`, and reads the routes of each `.js`, `.mjs`, `.cjs` and `.ts` file (#1957): an `app.get('/path', …)`-style call on `app` or `router` (a `use` only with a `/` path), and each method of a `router.route('/path').get(…).put(…)` chain, is a route `route:<file>:<line>:<METHOD>:<path>` named `METHOD /path`. The handler alone, the last non-empty argument (a trailing options object dropped, an array read as its last element), decides what the route references: an inline arrow, or a `function` that opens the argument, wrapped in calls or not (`asyncHandler(function …)`), lends the route the calls its body makes, each once, a member call keeping its receiver (`userService.lookup`, `c.text`; #2200, #2261), with keywords, a nested declaration's name, an expression's members and upstream's framework-noise names (`json`, `status`, `find`, …) skipped and each reply (`res.status(404).json(…)`) a call at its own line and column; any other handler is a reference to its last name. A string, template or regex literal never ends an argument (a regex told from a division by upstream's `regexLiteralEndAt` rules, its windows counted in UTF-16 code units), and neither does a comma in a type-argument list (`asyncHandler<Req, Res>(`). After extraction each mount `X.use('/prefix', …, target)` whose last argument names a project file (an inline `require('./x')`, an imported name, or one the file binds to `require('./x')`, with `.default`, `.router` or `.routes` after it or not) composes its prefix down the mount tree, and the mounted file's own Express routes are renamed `METHOD /prefix/path`, keeping their ids: a file mounted at two prefixes keeps its names, another framework's route in a mounted file keeps its name, and a route that no mount renames any more gets its file's name back, in an index and in every sync. Express resolves three name patterns, each through the one candidate of the reference's own file (#2243): a middleware name (`auth`, `cors`, `logger`, `validate…`, `…Middleware`, …) to the file's function, method, variable, constant or class of that name, never an import (#2244); `xController.m` to the method or function `m` whose path names the controller; and `xService.m` (or `Helper`, `Util`, `Utils`) to the one whose path names the service. Its answers are below `0.9`, and a pattern with two candidates answers nothing, leaving the reference to import and name resolution. NestJS takes a provider by its naming convention (`*Service`, `*Controller`, …) only from the reference's own file or the convention file beside it (#2246), and names each route by the path a request takes to it: its module's `RouterModule` prefix and its app's global prefix and URI version (#2117), where a test's `NestFactory.create` (an e2e spec) configures only its own feature's app and never one with an entry point of its own. The routes are renamed in place after extraction, keeping their ids, and a route nothing renames any more gets the name its file gives it back. This finalization runs after framework extraction and before resolution, in an index and in every sync. Django is detected by `django` (in any case) in the root `requirements.txt`, `setup.py` or `pyproject.toml`, or by a root `manage.py`; Flask by the word `flask` in a root `requirements.txt`, `pyproject.toml`, `Pipfile` or `setup.py`, or by an entry script (`app.py`, `application.py`, `main.py`, `wsgi.py` or `__init__.py`, at the root or below; the first 50 in path order) that imports `flask` and calls `Flask(`; FastAPI by the word `fastapi` in a root `requirements.txt` or `pyproject.toml`, by `FastAPI(` in a root `app.py`, `main.py` or `api.py`, or by either below the root (`950686de`): a `requirements.txt`, `requirements-dev.txt` or `pyproject.toml` at any depth, or such a script at most four path segments deep, at most 40 of them read in path order. The root files are read whether or not they are indexed. Each reads its routes from `.py` files, comments and docstrings blanked, columns and the 4,000-unit argument window counted in UTF-16 code units. Django: a `path`, `re_path` or `url` call is a route named by its URL that references the handler's last name, a trailing `.as_view(…)` or other method call dropped (`views.handler.decorated()` references `handler`), or, for `include('app.urls')`, imports that module, which import resolution maps to its `urls.py`; a DRF `router.register(r'prefix', XViewSet)` of a `…View` or `…ViewSet` is a `VIEWSET /prefix` route referencing it. Flask: an `@x.route('/path', methods=…)` decorator is `METHOD /path` with the first method it lists (`GET` without one) and references the next `def`, past other decorators; a Flask-RESTful `add_resource` (or a variant such as `add_org_resource`) makes one `ANY /path` route per path, referencing the resource class; and an `add_url_rule('/path', …)` call, or a call handing a list of paths and a `view_func=` over (a project's wrapper, #2154), makes one route per `/` path and listed method, each once, `ANY` for a class-based view and `GET` for a function when `methods=` lists nothing, referencing the target's last name. FastAPI: an `@x.get('/path')`-style decorator is `METHOD /path` (`/` for an empty path), referencing the next `def`. After extraction each FastAPI router's prefix composes down its mount tree (`bc45e907`): its own `APIRouter(prefix=…)` and each literal `X.include_router(router, prefix=…)` whose router is the file's own or, through a relative import, a module's (`items.router`) or an alias import's (an absolute import's module is not followed yet), and FastAPI's own routes are renamed `METHOD /prefix/path`, keeping their ids: a computed prefix leaves its mount out, a router mounted at two paths keeps its names, another framework's route keeps its name, and a route that nothing renames any more gets its file's name back, in an index and in every sync. Django resolves a model (`…Model`, or one capitalized word), a view (`…View` or `…ViewSet`, a class or a function) and a form (`…Form`), each preferring a file whose path holds `models`, `views` or `forms`, and claims an `…urls` module name past the name prefilter for import resolution; Flask a blueprint variable (`…_bp`, `…_blueprint`); FastAPI a router variable (`router`, `…_router`, preferring a path that holds `/routers/`, `/api/`, `/routes/` or `/endpoints/`) and, at `0.75`, a dependency function (`get_…`, `Depends…`, preferring `/dependencies/`, `/deps/` or `/core/`), the others at `0.8`, none of them for a name the reference's file imports, which import resolution answers. Their name heuristics share one pick (#2225): of the declarations of the name and the resolver's kinds that the reference can see (none inside a function body, a type nested in another file's type only from its own file, one another file may name under its language's rules, no test suite from code that is no test, and for an `extends` never the reference's own type), the one in the reference's file, else in its directory, else in a preferred folder, else in the project; a tier with two or more answers nothing and stops the search, and a pick in another code family than the reference answers nothing. Rails is detected by a root `Gemfile` naming the `rails` or `railties` gem, read whether or not it is indexed, by a root `config/application.rb`, `app/controllers/application_controller.rb` or `config/routes.rb`, or by an indexed `config/routes.rb` at any depth (an engine's), and reads each `.rb` file on its comment-stripped text (`=begin`…`=end` blocks and `#` comments blanked, strings kept). A routes file, one whose text calls `routes.draw` or that sits in a `config/routes/` directory, is read with its blocks (#2155): `namespace` prefixes the paths and controllers of the routes inside it and `scope` their paths (a leading string or `path:`) or controllers (`module:`), a `resources … do` block nests its children under the parent's `:<singular>_id`, `member` and `collection` blocks add actions to the member and collection paths, a statement whose `[` or `(` stays open takes the following lines, and `root`, a verb route (`to:` or `=>`, or bare inside a resource) and `match` (method `ANY`) are routes `route:<file>:<line>:<METHOD>:<path>:<target>` named `METHOD /path`, qualified `<file>::route:<target>` and recorded once per id. Any other `.rb` file contributes its explicit `get 'path', to: 'c#a'` routes (`route:<file>:<line>:<METHOD>:<path>`, qualified `<file>::route:<path>`) and its `resources :x` lines (seven REST routes, six for `resource`; `route:<file>:<line>:<VERB>:<controller>#<action>`, qualified `<file>::route:<controller>#<action>`). Both read `only:` and `except:` in each form Rails accepts (#2269: an array, `%i[]` or `%w()`, a symbol, a string, `:only =>`), and every route references its `controller#action` at its line, column 0. Rails resolves `controller#action` at `0.85` to the action, a Ruby method or function, in `app/controllers/<controller>_controller.rb`, else to the one in the files of the Ruby classes named for the controller's last segment (`ZonesController` for `admin/zones`), of those whose path ends with `/<controller>_controller.rb` when the controller has a module and some do; two answer nothing. A CamelCase name resolves at `0.8` to the model class in `app/models/<snake>.rb`, then `app/models/concerns/<snake>.rb`, else to the one Ruby class of its name in a path holding `app/models/`; a `…Controller` at `0.85` to the class in `app/controllers/<snake>.rb`, `app/controllers/api/<snake>.rb` or `app/controllers/api/v1/<snake>.rb`, else to the one Ruby class of its name in a path holding `controllers/`; a `…Helper` at `0.8` to the module in `app/helpers/<snake>.rb`, and a `…Service` or `…Job` to the class in `app/services/`, `app/jobs/` or `app/workers/`. Spring is detected by `spring-boot` or `springframework` in a root `pom.xml`, `build.gradle` or `build.gradle.kts`, or by an indexed `.java` file holding `@SpringBootApplication`, `@RestController`, `@Service` or `@Repository` (read 256 at a time in path order, the first batch holding one ending the scan); Play by `playframework`, `"play"`, `sbt-plugin`, `PlayScala` or `PlayJava` (ASCII letters in any case) in a root `build.sbt`, by a root `conf/routes` or `conf/application.conf`, or by any indexed Play routes file (#2156): `conf/routes`, a path ending in `/conf/routes` or one ending in `.routes`, matched case-sensitively, which is indexed as a YAML file whether or not Play is detected. The root files are read whether or not they are indexed. Spring reads its config files and the `.java` and `.kt` files, comments blanked, columns and the 600-unit method window counted in UTF-16 code units. A `@GetMapping`-style annotation (`Get`, `Post`, `Put`, `Patch`, `Delete`) or a method's `@RequestMapping` (the HTTP method its `method =` names, else `ANY`) is a route `route:<file>:<line>:<METHOD>:<path>` named `METHOD /path`, one per path of the file's first class-level `@RequestMapping` (an empty prefix without one) joined with each path it lists (`value`, `path` or the unnamed argument, each a string or a `static final String` constant of the same file; #1461, #1811), that references the first method declared (`fun name(`, or `public … name(` and the like) in the 600 units after it. A config file (`application` or `bootstrap`, with a `-profile` suffix or not, `.yml`, `.yaml` or `.properties`) holds a `constant` per leaf key, `spring-config:<file>:<line>:<key>`, qualified by its dotted key, and never its value (#722). An `@Value("${key}")` or `@ConfigurationProperties("prefix")` is a binding constant (`spring-value:…`, `spring-cp:…`) whose reference only Spring resolves: to the key spelt alike once lower-cased with `-` and `_` dropped (relaxed binding), one at `0.9` and of several the base file's (`application.yml`, `bootstrap.properties` and the like, without a profile), else the shortest file name's, at `0.75`, and for a prefix to the shortest key under it at `0.85`, of keys alike in rank the one whose file shares the most directories with the binding's; a key no config file holds, or one without a dot (#1180's gate), leaves the binding unresolved. A Java or Kotlin name other than an `extends` or `implements` is, by Spring's conventions (#1827), the declaration of that name the shared name pick above finds: a class or interface for `…Service` and `…Repository` and a class for `…Controller`, at `0.85`, preferring a `/service/`, `/repository/` or `/controller/` folder (or its plural), a class for one capitalized word at `0.7` (`/entity/`, `/model/`, `/domain/`), and a class for `…Component` or `…Config` at `0.8` (`/component/`, `/config/`); a rule whose pick answers nothing ends the conventions. Play reads each line `METHOD /path pkg.Controller.action(…)` of a routes file (`GET` to `OPTIONS`; a comment or a `->` include is none) as a Scala route `route:<file>:<line>:<METHOD>:<path>` named `METHOD /path` that references `Controller.action`, and resolves that name at `0.9` to the first method or function `action` in the file of a class `Controller`, of those classes the one whose file shares the most directories with the reference's; two at that distance, or a pick in another code family than the reference, answer nothing. Only a routes file's references are Play's, and they take no other strategy's answer: a line Play answers nothing for stays unresolved, and a `Controller.action` that Scala or Java code writes is import and name resolution's. Laravel is detected by a root `artisan` or `app/Http/Kernel.php`, read whether or not they are indexed, and reads each `.php` file holding `Route::` on its comment-stripped text (#2099): a `Route::get` call (to `options`, and `any`) is a PHP route `route:<file>:<line>:<METHOD>:<path>` named `METHOD /path`, and a `Route::resource` or `apiResource` call one named `resource:path`, each path under the prefixes of the groups around it (`Route::prefix('admin')->…->group(…)`, `Route::group(['prefix' => …], …)`; a computed prefix is the segment `{prefix}`) and qualified `<file>::route:/path`. A verb route references its handler as `Controller@action` (`[C::class, 'm']` drops C's namespace; a string `'Ns\C@m'` keeps it below `App\Http\Controllers\`, #2271), and a resource route imports its controller, its options array skipped. Each route is then renamed, keeping its id, by the prefix its file is served under: a group whose last argument is no closure mounts the file that argument names under its prefixes, a `require`, `include` or `loadRoutesFrom` under the prefixes of the groups around it, and Laravel 11's `withRouting` its `web:` file at the root and its `api:` file under `apiPrefix:` (`api` by default), a mount naming an existing `.php` file inside the project by `base_path('x')`, `__DIR__.'x'`, `dirname(__DIR__).'x'` or `'x.php'`, and read from each `routes/` file and each other `.php` file naming `routes/` or `withRouting(`; `routes/api.php` is served under `/api` when nothing mounts it and no `withRouting(using:)` loads routes by code, prefixes compose down the include tree (eight rounds at most), a file reached at two prefixes keeps its in-file paths, and every name is recomputed from the qualified name, so a mount that goes away is undone, in an index and in every sync. Laravel resolves `Controller@action` at `0.9` to the method in `app/Http/Controllers/<path>.php`, else to the one method of that name in the files of the PHP classes so named in a path holding `Controllers`, those whose file ends with a written namespace path first, and a resource route's controller at `0.9` to the one such class whose file ends with the written path, else to the only one of its name; two candidates answer nothing. Its `Model::method`, facade and helper rules, ported from upstream, answer no reference an extractor writes. Drupal is detected by a root `composer.json`, read whether or not it is indexed, whose `name` starts with `drupal/`, whose `type` starts with `drupal-` or whose `require` or `require-dev` names a `drupal/` package, or by an indexed `*.info.yml` beside a `*.routing.yml`, `.module`, `.install` or `.theme` file (#271). Each route of a `*.routing.yml`, a name line a `path:` follows, is a YAML route `route:<file>:<line>:<path>` named by its path (`/hello [GET,POST]` with a `methods:` list) and qualified `<file>::<route name>`, referencing its `_controller`, `_form`, `_entity_form`, `_entity_list` and `_entity_view` handlers; each procedural hook implementation in a `.module`, `.install`, `.theme`, `.inc` or `.php` file references `hook_X` from the function's node, by an `Implements hook_X()` docblock or, failing one, by its module's name prefix (`mymodule_form_alter` is `hook_form_alter`). Drupal resolves a routing file's `\Drupal\…\Class::method` (or a service's `name:method`) at `0.9` to the method in the file of the one PHP class so named, or of several the only one whose file holds it, and at `0.7` to the class when its file has none; a bare namespaced class at `0.85` to the one PHP class of its last segment; and `hook_X` at `0.75` to the one PHP function of a hook file whose name ends with `_X`, which a definition `function hook_X` (in an `*.api.php`) outranks at name matching's exact `0.9`. Go is detected by a root `go.mod` that reads and is not empty (one holding only spaces counts, as upstream's truthy string does), read whether or not it is indexed, or by an indexed `.go` file. It reads each `.go` file on its comment-stripped text (block and line comments blanked; interpreted, raw and rune literals kept; columns counted in UTF-16 code units): a call `x.GET("/path", handler)` on any identifier, with Gin's and Echo's `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS` and `HEAD`, Chi's and Fiber's `Get`, `Post`, `Put`, `Patch` and `Delete`, or `net/http`'s `Handle` and `HandleFunc`, whose first argument is a string starting with `/`, is a route named `METHOD /path` (`ANY` for `Handle` and `HandleFunc`), `route:<file>:<line>:<METHOD>:<path>` qualified `<file>::route:<path>`, at the line the call starts (columns 0 to the call's length, as upstream), that references the last identifier of its handler expression at that line, column 0 (`h.Follow` is `Follow`; a function literal, read up to the call's first `)`, is its last parameter's type, `Context` for `func(c *gin.Context) {…}`, as upstream). On `Handle` and `HandleFunc` a Go 1.22 pattern, `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`, `HEAD`, `CONNECT` or `TRACE` and white space before the path (`"GET /users/{id}"`), names the route's method instead (`e1f339f`, #1308); a call whose first argument is neither is no route (`cache.Put("key", v)`, #1259), and a group's prefix is not applied. Go resolves a Go name written bare (#2408), never an embedded type, which name matching and the import resolver link (#2397), by its conventions, in upstream's order, each through the shared name pick among the declarations of the reference's own package, its own file's first: a function for `…Handler` or `Handle…` at `0.8`, a struct or interface for `…Service`, `…Repository` or `…Store` at `0.8`, a function for `…Middleware`, `Auth…` or `Log…` at `0.75`, and a struct, interface or type alias for a name of two or more ASCII letters that starts with a capital at `0.7`; a rule with no candidate hands over to the next, and one whose pick answers nothing ends them. GoFrame is detected by `github.com/gogf/gf` in the root `go.mod` and reads each Go file's request types (#747): a type whose first field is a `g.Meta` with a `path:` tag is a route named `METHOD /path` (`ANY` when the tag names no method), its request type qualified by the file's package kept for the synthesis stage, which joins the route to the method serving it; it resolves no reference, and an addon's routes under `addons/` are read only where a project re-includes that directory, which the default skips for Godot. Rust (the `rust` resolver, upstream `rust.ts`: axum's and actix's routes) is detected by a root `Cargo.toml`, read whether or not it is indexed. It reads each `.rs` file holding `.route`, `#[` or `web::resource` on its comment-stripped text (nested `/* */` and `//` comments blanked byte for byte, strings kept; an attribute's end column and a resource chain's window counted in UTF-16 code units) for three kinds of route, each named `METHOD /path`, `route:<file>:<line>:<METHOD>:<path>` qualified `<file>::route:<path>`: an attribute (`#[get("/users")]`, actix's and rocket's) on its line, referencing the next `fn` declared after it at that line, column 0; an axum `.route("/users", get(list_users).post(create_user))`, a route on the `.route` line for each method router at the call's top level (a `get(` inside a closure handler is none, #2359); and actix's builder API, each `web::get().to(handler)` of a `web::resource("/path")` chain on the line of its `web::get()`, else a chain's leading `.to(handler)` as `ANY` on the resource's line (the chain reaching 500 units, the next resource, or the `)` that closes the call it is an argument of), and an App-level `.route("/path", web::get().to(handler))` on its line. An axum or builder route references its handler expression's last `::` segment where that name is written, on its line and at its byte column (#2359), which the Rust scope rule reads. It resolves a Rust name by upstream's conventions, in order, the first three through the shared name pick under the Rust scope rule, so a pick is an item the reference can name and never one inside a function body (#2214, #2224): a function for `…_handler` or `handle_…` (`/handlers/`, `/handler/`, `/api/`, `/routes/`, `/controllers/`) and a struct or trait for `…Service` or `…Repository` (`/services/`, `/service/`, `/repository/`, `/domain/`) at `0.8`, and a struct for a letters-only capitalized name at `0.7` (`/models/`, `/model/`, `/entities/`, `/entity/`, `/domain/`, `/types/`); a rule with no candidate hands over to the next, and one whose pick answers nothing ends them, the module rule's too. A name of lowercase letters and underscores then names a module: the file node of the root's `src/<name>.rs` or `src/<name>/mod.rs` at `0.6`, else of the `src/lib.rs` or `src/main.rs` of the Cargo workspace crate `<name>` at `0.95` (#151), the first the index holds. The workspace's crates come from the root manifest's `[workspace] members`, read by lines and quotes as upstream reads them (a glob member walks the project's directories, sorted by name, at most six levels below its static prefix, skipping `target`, `node_modules`, `.git`, `dist`, `build` and every directory whose name starts with `.`), each named by its manifest's `[package] name` and by that name with `-` read as `_`; a member outside the project root is neither read nor listed, and a name two members give names neither. ASP.NET is detected by an indexed `.csproj` naming `Microsoft.AspNetCore`, `Microsoft.NET.Sdk.Web` or `System.Web.Mvc` (the index holds no project file, here or in upstream, unless a configuration adds one), by a root `Program.cs` holding `WebApplication`, `CreateHostBuilder` or `UseStartup`, or a root `Startup.cs`, both read whether or not they are indexed, or by an indexed controller, entry point, endpoint or extension file (`…Controller.cs`, `Program.cs`, `Startup.cs`, `…Endpoint.cs`, `…Endpoints.cs`, `…Extensions.cs`, or a file directly in an `Endpoints/` folder) whose source holds an `[ApiController]`, `[Route` or `[HttpGet`-style attribute or one of `ControllerBase`, `: Controller`, `MapControllers`, `WebApplication`, `Microsoft.AspNetCore`, `IEndpointGroup`, `EndpointGroupBase` and `RouteGroupBuilder` (read 256 at a time in path order, the first batch holding one ending the scan). It reads each `.cs` file holding `Http`, `Route`, `AcceptVerbs`, `.Map` or `Configure` on its comment-stripped text (stripped as Java is; columns and windows counted in UTF-16 code units) for four kinds of C# route, each named `METHOD /path` and referencing its handler at its line, column 0: an action's attribute routes, read as ASP.NET Core builds them (#3389) in one pass over the text with its preprocessor lines blanked and its string and char literals skipped, from a public method's (neither static, abstract nor generic) `[HttpGet]` … `[HttpOptions]`, `[AcceptVerbs]` and `[Route]` attributes (in one list or several, its head starting within 600 units of the last) under each of its class's own `[Route]` templates, else its nearest base's in the file (a nested class is a class of its own): a verb attribute with a template is a route of its own, those without one take the class's template, and an action's `[Route]` takes their verbs or serves every verb (`ANY`); a template starting with `/` or `~/` stands alone; `[controller]` (the class's own `[ControllerName]`, else its name without a `Controller` suffix in any case), `[action]` (`[ActionName]`, or the method's name without `Async`) and `[area]` are replaced; a `[NonAction]` method, a template that is no string literal, or a `[ControllerName]` that is none, or an abstract or generic class (ASP.NET Core makes no controller of it), under a template reading `[controller]` (or one a base's template in another file joins) gives none; `route:<file>:<line>:<METHOD>:<path>` (the attribute's line, its list's length the end column) qualified `<file>::route:<path>`, or `<file>::aspnet-base:<base>:<controller>:<action>:<METHOD>:<the action template as JSON>` for a class whose template would come from a base in another file (a controller name, action or verb holding a `:` or a line terminator gives no such route); a minimal API (`app.MapGet("api/todos", GetTodos)`, its path from the root, #2158) that references its handler expression's last identifier, a lambda none; an endpoint group's handler-first call (`group.MapPost(CreateTodoItem)`, `group.MapPut(UpdateTodoItem, "{id}")`, `bc45e907`), its group the last class declared before it, served under the file's first `RoutePrefix` literal or `/<group>` and qualified `<file>::group:<group>:<METHOD>:<sub-path>`; and a FastEndpoints endpoint's verb calls (#2158), from its class's `void Configure() {` on, within 3000 units and up to the first one past that method's closing brace, one route per string literal (`{nameof(X)}` read as `X`) or, for a lone `X.Y` constant, one named `METHOD X.Y` and qualified `<file>::fastendpoint:<METHOD>:const:X.Y`, each referencing the first `HandleAsync` or `ExecuteAsync` from the class on. Each pass then renames, keeping the id, a constant route by the one value the C# classes and structs named `X` give their `const`, `static readonly` or `static` string field `Y`, the group routes of a file with no `RoutePrefix` literal under the app's head, `/api/` in `MapGroup($"/api/{groupName}")`, which the first of the `.cs` files holding `MapGroup` (400 at most, in path order) that writes one gives, and an `aspnet-base` route by the first template of the nearest base class that declares one, followed from file to file for five files at most, each step's name naming exactly one C# class (with no template, the name its own file gives it, without the area); every name is recomputed from the qualified name, so a constant, head or base template that goes away is undone, in an index and in every sync. ASP.NET resolves a C# or Razor name (a page's `@model IndexModel`, #2415) by its conventions, in upstream's order, each through the shared name pick: a class for `…Controller` (`/Controllers/`), a class or interface for `…Service` or `I…` (`/Services/`, `/Service/`, `/Application/`) and for `…Repository` (`/Repositories/`, `/Repository/`, `/Data/`, `/Infrastructure/`), at `0.85`, a class for a letters-only name at `0.7` (`/Models/`, `/Model/`, `/Entities/`, `/Entity/`, `/Domain/`), and a class for `…ViewModel` or `…Dto` at `0.8` (`/ViewModels/`, `/ViewModel/`, `/DTOs/`, `/Dto/`); a rule with no candidate hands over to the next, and one whose pick answers nothing ends them. SwiftUI is detected by an indexed `.swift` file holding `import SwiftUI` or an indexed path ending in `.xcodeproj` or `.xcworkspace` (Xcode's are directories, so the second holds only where a configuration indexes a file so named, in upstream too), UIKit by an indexed `.swift` file holding `import UIKit`, `UIViewController` or `UIView` (a comment's and `UIViewRepresentable`'s count), and Vapor by a root `Package.swift` holding `vapor`, read whether or not it is indexed, or an indexed `.swift` file holding `import Vapor`; each reads the `.swift` files 256 at a time in path order, the first batch holding one ending the scan. The three resolve only Swift names (#2242: an Objective-C reference takes no Swift convention), each by its conventions in upstream's order through the shared name pick: SwiftUI a struct for a capitalized `…View` (`/Views/`, `/View/`, `/Screens/`, `/Components/`, `/UI/`) and a class for `…ViewModel`, `…Store` or `…Manager` (`/ViewModels/`, `/ViewModel/`, `/Stores/`, `/Managers/`, `/Services/`), at `0.85`, then a struct or class for a capitalized letters-only name at `0.7` (`/Models/`, `/Model/`, `/Entities/`, `/Domain/`); UIKit a class for `…ViewController` (`/ViewControllers/`, `/ViewController/`, `/Controllers/`, `/Screens/`) at `0.85`, for `…View` (`/Views/`, `/View/`, `/UI/`, `/Components/`) at `0.8` and for `…Cell` (`/Cells/`, `/Cell/`, `/Views/`, `/TableViewCells/`, `/CollectionViewCells/`) at `0.85`, then a protocol for `…Delegate` or `…DataSource` at `0.8` in any folder (a Swift `protocol` is an interface node, so only an Objective-C `@protocol` is one); Vapor a class or struct for `…Controller` (`/Controllers/`, `/Controller/`, `/Routes/`) at `0.85`, a class for a capitalized letters-only name at `0.75` (`/Models/`, `/Model/`, `/Entities/`, `/Database/`) and a class or struct for `…Middleware` at `0.8` (`/Middleware/`, `/Middlewares/`); a rule with no candidate hands over to the next, and one whose pick answers nothing ends them. Vapor reads each `.swift` file holding `use:`, `.get`, `.post`, `.put`, `.patch`, `.delete`, `.head`, `.options`, `.webSocket` or `.on` on its comment-stripped text (stripped as Java is; columns counted in UTF-16 code units) for three kinds of Swift route, each named `METHOD /path` (`/` when the path is empty), `route:<file>:<line>:<METHOD>:<path>` qualified `<file>::route:<path>`, from column 0 to the end of its match, its path the receiver's group prefix (`let todos = routes.grouped("todos")`, `routes.group("todos") { todos in`, under the group it is made from) and its arguments' string literals: `builder.get([segments,] use: handler)` (#1547's linear pattern) and `builder.on(.POST, "x", body: …, use: handler)` (only an argument that is a string literal alone is a segment), each referencing its handler at its line, column 0, by the type the route names (`use: API.PackageController.get` as `API.PackageController@get`; `self.index`, `Self.index` and a bare `index` as `@index`; `todos.index` as `TodoController@index` where the file writes `let todos = TodoController(` or `var todos: TodoController = …(`), and a trailing closure's route (#2157: `app.get("hello") { req in … }`, `app.webSocket("chat") {` named `WS`, `routes.on(.GET, "x") {`) written as a statement of its own, with no `use:`, no `client` receiver and no `"http:` or `"https:` first argument, whose closure, paired past string literals, lends the route its calls (#2273), each `name(` or `receiver.name(` once at the route's line, column 0, but a keyword (`if`, `guard`, `switch`, `return`, …) and a bare call right after a `)`, `.` or `]`, even a line before, as upstream reads them. A handler resolves at `0.9` to a Swift method or function of its method's name on the type it names (#2106), and to nothing else when none is found: for `@m`, of the innermost class, struct, enum or protocol holding the route, its own method in the route's file, else the method of another extension of it, or, for a route outside any type, the function of that name in the route's file, else the project's one function of it; for `A.B@m`, the method whose type is `A::B`, else the one whose type ends in `::A::B`, else (an `extension A.B` names its methods `B::m`) the one in a type whose first three lines write `extension A.B`. Candidates on two types give none, and of one type's overloads only the sole one whose first lines declare a `Request` parameter is taken (Rust's own; upstream takes the earliest). Godot also extracts project/scene/resource relationships; Tauri bridges
literal JS-family `invoke` calls to uniquely registered Rust commands. Ambiguous
or dynamic targets remain unresolved rather than falling through to a global
same-name guess.

The static/runtime boundaries for supported languages and Godot are documented in
[`languages.md`](languages.md), [`godot.md`](godot.md), and the upstream-difference
ledger in [`upstream-sync/KNOWN_DIFFS.md`](upstream-sync/KNOWN_DIFFS.md).

### Synthesis

After resolution, `codegraph_resolve::synthesis` adds the dispatch edges no
reference names: a dispatcher reaching the callbacks registered elsewhere through
a shared store (upstream `callback-synthesizer.ts`). The stage reads the base
graph (every edge without `metadata.synthesizedBy`, the nodes,
`resolved_refs`, and for Go the `extends` rows resolution left in
`unresolved_refs`) and the indexed files whose size and modification time, or
content hash, are still the ones their file rows record; a file that drifted
since it was indexed reads as absent until its own sync. It reads every indexed
file once before its first step, the file rows in one query and the files in
parallel. The C function-pointer pass also reads the files an `#include "…"`
names that the index does not hold, such as a `.def` table, and the Angular
template pass a component's `templateUrl` template the index does not hold: a
file within the project root that the scan's rules admit whatever its extension (the default
ignores, the root `.gitignore`, `.git/info/exclude` and the configured
include and exclude), reached through no symbolic link and no larger than
`indexing.max_file_size`. The stage records every such path it probed with
its text's hash, or null, in `synthesis_unindexed_inputs`. When the index has
Go files it first runs upstream's two prerequisite steps, whose edges the
passes read as base edges and the replacement writes beside the merged ones:
a Go type's `contains` edge to each method of its package that extraction
left with its file alone (`go-method-contains`, no provenance, as a parsed
`contains` edge has), and a Go struct's or defined type's `implements` edge to
each interface its method set covers, embeddings and the methods of embedded
standard-library types included, at the interface's parameter and result
counts (`go-implements`). It runs its passes, at once on several threads
when it can (the end of this section says when), merges their edges in
upstream's registry order (the first pass to pair a source and a target keeps
the pair; an edge from a node of code that is no test into a node a manual
mock declares is dropped, whichever pass drew it, as the Vue template pass
and the emitter's handler lookup leave a mock out for such code), and
replaces the synthesized edges in one transaction, an edge whose identity a
base edge holds being ignored while its
pair stays taken. It writes only the difference: an edge it makes again
unchanged keeps its row and id, the stored ones it no longer makes, or makes
differently, go, and the new ones come, so the rows are the ones deleting
every synthesized edge and inserting the new ones would leave, and an
unchanged stage writes nothing. A query that lists a node's edges of one kind
by row id can then list a kept synthesized edge before a base edge the same
sync rewrote, as it already lists the base edges a sync rewrote after the
ones it kept; a fresh index's stage writes into an empty set. The ported
passes are the field observer (`callback`), the Swift and Kotlin closure
collection (`closure-collection`),
the string-keyed emitter (`event-emitter`), the cross-tier channels
(`http-client`, `queue-job`, `event-bus`) and test requests (`test-request`)
described below, and the structural ones: a React
class component's or a Flutter `State`'s re-render (`react-render`,
`flutter-build`), an ArkUI struct's method writing one of the struct's
reactive properties (`@State`, `@Prop`, `@Link` and the other V1 and V2 state
decorators) reaching its `build()` (`arkui-state`), an `@ohos.events.emitter`
emit reaching each handler `on` or `once` registers for its statically
recovered event key, a numeric key within its file and a named one within its
workspace module, a key with more than eight emit or handler sites none
(`arkui-emitter`, with `event`), a literal `router.pushUrl` or `replaceUrl`
reaching the `@Entry` struct of its page under `src/main/ets/`, the caller's
module's when several modules have the page (`arkui-route`), the components a function's JSX tags render
and the component a wrapper component (`styled(Base)`, `memo(Base)`) wraps,
which its file declares at its top or imports from a project module
(`jsx-render`, with `wrapped` on a wrapper's), a C++ virtual override (`cpp-override`), a call through
an interface or a base type reaching the same-named methods of the types that
implement or extend it (`interface-impl`). A Java method declared `static` or
`private` cannot be either endpoint, including in a mixed-language hierarchy.
It still counts as a declaration when deciding whether the name is overloaded,
but cannot win parameter matching or consume the edge limit. Direct calls to these
methods are unchanged. An eligible method declared once on each side pairs by name.
For Java, Kotlin, C# and Scala overloads, each base method first selects
implementations of the same arity. Exact parameter
types take precedence over possible matches: generic arguments, nullable
spelling and the base declaration's type parameters may be indistinguishable.
Across languages only arity is compared. C# parameter lists come from the
indexed declarations, with the lines read recorded for incremental sync.
For TypeScript, TSX, JavaScript and JSX classes, only methods of the same
static or instance kind pair. A Go interface's unexported method pairs only
within its package; a Go struct also dispatches to the methods its embeddings
promote into it (`promotedInto`). Other passes link a Kotlin Multiplatform
declaration's `actual`s (`kotlin-expect-actual`), a generated gRPC server
stub's methods reaching the same-named methods of each hand-written Go struct
declaring all of them (`go-grpc-stub-impl`), React Native's event channel: the
function around a native send (`sendEventWithName:@"x"`,
`sendEvent(withName: "x"`, `.emit("x", …)`, a `sendEvent(…, "x"` wrapper, or
the constant naming one) reaching each JavaScript handler an `.on`, `.once`
or `.addListener` registers for the event, by name, inline or under a
constant, at most six of each an event (`rn-event-channel`, with `event` and
`registeredAt`), a Fabric or Paper view component reaching the Objective-C,
Kotlin, Java or C++ class named for it (`fabric-native-impl`, with
`viaSuffix` and `componentName`), an Expo module function's Swift and Kotlin
declarations reaching each other (`expo-cross-platform`, with `via`), a Java,
Kotlin, Objective-C or C++ method that JavaScript calls reaching each method
of its name in another of those languages, both ways (`rn-cross-platform`,
with `via`), a Delphi form's unit
(`pascal-form`), a MyBatis mapper method's statement (`mybatis-java-xml`),
gin's handler-chain dispatcher (a Go method calling into a `handlers` slice
by index) reaching each named handler a `Use`, `GET` or other registration
passes, a shared name only when the registration's file or the project holds
one Go function or method of it (`gin-middleware-chain`), a redux-thunk
constant reaching each thunk or action creator its body dispatches, a name
only when the first kind holding it (a thunk, a constant, a callable of the
same file, any callable) holds one node of it (`redux-thunk`), each handler
an object-literal registry maps, reached from
a function that calls the registry with a runtime key (`object-registry`),
a hook RTK Query generates reaching its endpoint, the one function of the
hook's file its name names (`useLazyGetPostsQuery` names `getPosts`;
`rtk-query`), a Pinia action called on the store a file binds
(`const cart = useCartStore(); cart.add(…)`) reached from the function around
the call, a name only when one file defines the factory, the file binds the
variable to one store and the store's file holds one function of it
(`pinia-store`), a Vuex `dispatch` or `commit` of a string key reaching the
action or mutation its last segment names in a file that reads like a store,
the one whose path has the key's namespace as a segment or, for a root key,
the one of the dispatching file, else the project's only one
(`vuex-dispatch`),
the function around a Celery `.delay` or `.apply_async` reaching the
decorated task (`celery-dispatch`), a Spring `publishEvent(new X(…))`
reaching every `@EventListener`, `@TransactionalEventListener` or
`ApplicationListener` method of `X` (`spring-event`), a MediatR `Send` or
`Publish` reaching the `Handle` of each handler of the sent type
(`mediatr-dispatch`), a Sidekiq `perform_async`, `perform_in` or
`perform_at` reaching the worker's `perform`, a name only when one worker
class has it, by its qualified name, else by its last segment
(`sidekiq-dispatch`), an Erlang call through a variable module
(`Mod:handle_thing(X)`) reaching each in-repo implementer's exported function
of its name and arity when exactly one behaviour declares that callback with
`-callback`, at most 24 implementers (`erlang-behaviour`, with `via` and
`registeredAt`), a Laravel
`event(new X(…))` reaching each listener's `handle` for `X`, typed or
registered in a `$listen` map (`laravel-event`), a C or C++ call through a
struct's function-pointer field reaching each function a table, a designated
initializer or a field-to-field assignment registers in that field of that
struct definition, the struct a name means read in the dispatching file's
translation unit and an ambiguous one left unlinked, and a call through a
bare array of function pointers reaching each function the array lists
(`fn-pointer-dispatch`, with `via` and `registeredAt`), a GoFrame route
reaching the controller method that takes its request type by pointer, the
package-qualified type first and the bare one for a same-package or aliased
parameter that is no other route's, narrowed to the controller directories
and then to the route's own addon, one handler or none (`goframe-route`, with
`route`, `requestType` and `registeredAt`), and a Go call through a
struct field holding a function, reaching each function or method value a
composite literal or an assignment puts in the field or in the func field it
is copied from, the receiver typed by its scope at most one field or one
embedding away (`go-func-field`, with `field`, `via` and `registeredAt`), and a Nix
module's config write (`launchd.user.agents.yabai = …`) reaching the option
declaration (`options.launchd.user.agents = mkOption …`) of the longest
static prefix of its path, two to six segments, that one file declares, a
submodule's own options registering nothing and a longest prefix two files
declare linking nothing (`nix-option-path`, with `optionPath`).
The link passes read navigation the routers' resolvers never see, because
it is markup or a helper's return value rather than a call: a navigation
fed by a helper's call (`router.push(await pick())`) reaches each Expo
screen of the navigation's own app that a string literal in the helper's
body names, the helper the one function of its name in the navigation's
file, else the project's, and at most eight screens a helper and app
(`expo-router-return`, the edge from the helper with the literal's line
and column); a Next.js `<Link href>`, `<NextLink href>` or internal
`<a href>` (`next-link`), a React Router `<Link to>`, `<NavLink to>`,
`<Navigate to>`, v5 `<Redirect to>`, react-router-bootstrap's
`<LinkContainer to>` or a `styled(Link)` or `styled(NavLink)` wrapper a
file importing React Router declares, used where it is declared or
imported (`react-router-link`, a `to={…}` read as a navigation call's
argument is, else as a route-config helper's href), a TanStack `<Link to>`
or `<Navigate to>` read as a route pattern (`tanstack-link`), a Vue
`<router-link>`, `<RouterLink>` or `<NuxtLink>` by path or, bound to
`{ name }`, by name (`vue-router-link`, `by: name`), and a SvelteKit
internal `<a href>`, a `{expr}` in it a hole (`sveltekit-link`), each a
`navigates` edge from the function or component the link is written in to
the route its destination names in the link's app, with `href`, `navMethod`
and `registeredAt`, at most 24 a component, a pair already drawn not
counted again. Only a destination starting with `/` is read: a computed,
relative or external destination, one no route serves, a path or name two
routes of the app carry and a link in a test file draw nothing. The link
passes read the routers' own route tables, and resolve the imports a
route-config object or a link wrapper comes through, through a view
context: the texts of indexed files the stage reads, no edge, and the
store's node, file and configuration lookups for the rest, whose
`tsconfig.json`, `jsconfig.json`, workspace and `package.json` files are
JavaScript's control inputs, so a change to one recomputes the stage.
The cross-tier pass joins the programs of a web app, which talk over a wire
the graph cannot see with a string on both sides of each hop (upstream
`tier-synthesizer.ts`). It reads each indexed JavaScript or TypeScript file
that is no test or generated file, through its comment-stripped text
aligned byte for byte with the source, so a column counts the source's
UTF-16 code units. A client call inside a function (`fetch`, `$fetch`,
`ofetch`, `axios`, `ky`, `got`, `useFetch`, `useSWR`, or a member call on a
client: an instance `axios.create(…)` or `ky.extend(…)` binds in the file or
in the file an import of its head resolves to, or a receiver whose last
segment names a client and whose head and last segment name no router)
whose first argument is a
literal path reaches the one route node `METHOD /path` the path denotes
(`http-client`): the path is joined to the instance's base URL, a template
hole fills a route parameter and a hole before the path matches a route by
its tail, while a tie, a variable URL, a path no route serves and a call on
a registration's line draw nothing. A job a function adds to a queue, named
by a `new Queue('…')` or `@InjectQueue('…')` binding or by a receiver shaped
like a queue, reaches the queue's most specific consumers, at most six
(`queue-job`): an `@Process('job')` method of the `@Processor('queue')`
class, else its `process` method, a `new Worker('queue', handler)` or a
`queue.process('job', handler)`. An event a function emits on a bus or a
socket reaches the handlers of its name, at most six, an event dispatched
more than six times drawing nothing (`event-bus`): a bus's `@OnEvent`
handlers, globs honoured, and for a socket client's emit the server's
`@SubscribeMessage` and `socket.on` handlers, for a socket server's the
client's. A handler a registration names is the one function or method of
that name in its file (several there: none), else in the file its head is
imported from, else in the project. The test-request pass reads each Java, Kotlin or PHP test file
the same way: a MockMvc builder in a file naming `MockMvcRequestBuilders`,
Kotlin's MockMvc DSL, `WebTestClient`, RestAssured and `restTemplate` calls,
a Laravel request on `$this` (`$this->postJson(…)`, `->json('POST', …)`, or
a test's own helper whose body makes one, directly or one call deeper) and,
in a file naming `Pest\Laravel`, Pest's request functions, each reaching
the route its literal path names from the test method, or from the file
node for a Pest closure (`test-request`). Both read an imported file and a
helper's body as the view holds them, and resolve an import as resolution
does.
Two SvelteKit passes join the halves of a route the file system pairs: a
`+page.svelte` or `+layout.svelte` component calls each function and method
of the loaders beside it (`+page.server.ts`, `.server.js`, `.ts` or `.js`
with its prefix), and their `load` and `actions` of any kind
(`sveltekit-load`, with `via` and `registeredAt`), and each SvelteKit page
route calls the component of its own file (`sveltekit-page`, with
`registeredAt`); both read only paths and nodes.
A Vue pass reads each `.vue` file's root template: a kebab-case tag
(`<el-button>`, as `ElButton`) or a PascalCase one renders the component,
function or class of that name, a component nested in a `components/`
directory also under the name Nuxt auto-imports it by
(`components/media/Card.vue` as `<MediaCard>`; `jsx-render`, with `via`, the
tag as written); a bare `@event` or `v-on:event` handler calls the method or
function it names, and a handler the script destructures from a composable
(`const { close: closeSidebar } = useSidebar()`) that member of the
composable's file (`vue-handler`, with `event` and, for a composable's member,
`via`), at most 30 a component. A name is the one node of the file, else of
the project; a name several nodes answer, and a name the file imports from a
package a `package.json` declares, render and call nothing.
An Angular pass reads, in a project that depends on `@angular/core`, the
template of each `@Component` class of an indexed `.ts`, `.cts` or `.mts`
file that is no declaration or test file: its `templateUrl` file, from the
component's directory, or its inline `template:` when that is a string or
template literal. A template file the index holds is read as it holds it,
any other as the C pass reads an include, recorded. From the class it draws
a `calls` edge to each child component a tag renders, the one component of
that element selector, else the one of the parent's app (`angular-template`,
with `via`, the tag); a `calls` edge to each of the class's own methods an
event binding's statement calls, the last declared of that name
(`angular-event`, with `via`, the event, and `trigger`), at most 40 children
and 40 handlers a template; an edge to each own member a property binding,
interpolation, structural directive, control-flow block or `@let` reads at
render, `calls` for a call or a getter and `references` for another method,
`fnRef` for a function handed over (`angular-binding`, with `via`, the
binding); and a `navigates` edge to each route of the component's app that
a `routerLink:` field of the class or a `routerLink` of the template names,
read as a navigation call's destination is and a plain link's <span v-pre>`{{ … }}`</span> a
hole (`angular-router-link`, with `href` and `navMethod` `routerLink`), at
most 24 a component, the fields first. A pair already drawn is not counted
again. Each edge carries `registeredAt`, where in the template, or for a
field in the class, it is written, and its line is the tag's in an inline
template and the class's for a template file.
Each walks its candidates in upstream's order (nodes by file, line and id,
edges by their other end, line and column); the Flutter, ArkUI, C++, interface,
Kotlin, gRPC, React Native, Expo, MyBatis, gin, redux-thunk, RTK Query, Pinia, Vuex, Celery,
Spring, MediatR, Sidekiq, Erlang behaviour,
Laravel, C function-pointer, GoFrame, Go func-field, cross-tier, test-request, link, Vue, Angular, SvelteKit and Nix passes run only when the index
has files of their languages, as upstream's gates have them. A full index and a migration run
the stage after resolution. A sync runs it last, after the orphan sweep,
whenever it changed the index, bootstrapped a lane, swept, found a recorded
file the last run read beside the index reading differently (its text, its
presence or its scan scope moved), or found the `synthesis_version` marker
missing or at another version, and writes the marker as its last write; the
sync's site machinery never selects or deletes a synthesized edge. The
watcher hands an event for a recorded path to the next sync, as it does a
control input's.

Every stage run records what each step read and emitted (`synthesis_pass:{pass}`
and its `:edges` row in `project_metadata`, `data-model.md`): the `View` and its
resolution context, the only way a step reads the base graph, record the key of
each lookup's rows, its pattern lookups, the files its per-file text checks pass
(a file a check fails is read and dropped), the node lines it reads with their
hash, and the files beside the index. A sync that finds the marker current when
it begins, read before its first change as the lanes' markers are, turns a
change log on: TEMP triggers on its one write connection record every `nodes`,
`edges`, `unresolved_refs`, `resolved_refs` and `files` row it writes, old image
and new, a synthesized edge's whole row apart from the base graph's, and the net
change by content is read before the stage. The stage then runs step by step
(W9-00 row 27): a step keeps its recorded raw output when its record is
reusable, no changed row's key is among its keys, no changed node matches its
patterns, no changed file is one its checks passed or passes its check now, its
recorded lines read the same, and its files beside the index read as recorded; a
prerequisite step that ran again and emitted other edges moves those edges' keys
for the steps after it. The decision reads each step's footprint row; its raw
output has a row of its own (the JSON deflated, in base64), read only to be
merged and used only when it is the row the footprint row names by length and
SHA-256. When a step runs again, the kept and the new outputs are merged and the
stored synthesized edges replaced as a whole run does, which writes back the
edges a re-extraction's cascade dropped. When every step keeps its output, and
the sync removed no base edge, added no node under a new id and wrote no
synthesized edge, the stored edges are already the merge but for the ones the
cascade dropped: those are written back from the change log, and no output row
is read. Only the rows of the steps that ran and changed are rewritten. The
stage runs whole, as before, when the marker was away or another version, when
the records were written by another build (a digest of the sources taken at
compile time), over another schema, options, languages or steps, when a lane
bootstrapped, a control input or the frameworks moved, the Dart manifests moved,
the orphan sweep ran, the change log passed its cap of 100,000 images, or a
step's record does not vouch for itself: a footprint row missing, unreadable or
of another version, or an output row missing, of another length than named, or,
once read, another text or one that does not decode. A step that probed the
disk, listed a directory, read a table built from the store, or read a drifted
file is never kept. The TEMP objects live in the connection's temporary schema
and never reach the database file.

The prerequisite steps run one after another, each adding its edges to the
overlay the next one and the passes read. The passes whose gates open then run
on up to six threads: the stage's own thread and threads of the rayon pool the
stage runs in, the process's pool or a rebuild's bounded one, as many in all as
the pool has threads. They run at once when two of them or more run, the pool
has more than one thread and the index holds 32 files or more; otherwise one
after another. Each of those threads takes the next pass from one queue,
ordered by a cost table measured on this engine, the heaviest first, as
upstream's full index hands its passes to its worker pool of at most six. The
heaviest pass bounds the stage, and more threads only contend for the one
store connection and the CPU. The stage's own thread takes the heaviest pass
before the others start. With glibc, the C library of builds for the
`linux-gnu` targets, each thread allocates from an arena of its own and memory
one arena frees is not another's, so that pass allocates from the memory the
stage's thread freed earlier in the run, as a run one after another does. With
other allocators, such as the mimalloc the static Linux release builds use, the
choice does no harm: the same number of threads run passes either way. The
outputs are merged in registry
order whatever order the passes finished in, so the edges, each step's record
and the steps run and kept are those of a run one after another. A sync's
step-by-step stage runs the steps it runs again the same way, and reads the
kept steps' outputs as before.

A stage whose passes fail fails as a run one after another does, which stops at
the first pass that fails in registry order. Run at once, the passes' errors
and panics are kept per pass. The first failure in registry order wins, even
when a later pass failed first in time: an error is the stage's error, and a
panic goes on with that pass's payload. A thread does not start a pass that
comes after a failure already seen, and a pass already started runs to its end
and its result is dropped. This relies on panics unwinding, as in every
profile of the workspace (the release profile sets `panic = "unwind"`). Under
`panic = "abort"`, the first panic in time would end the process, even after an
earlier pass's error.

The steps share one stage state:

- the store, through the writer's one connection behind a lock, one query at a
  time; the stage opens no other connection. A view's own reads hold the lock
  for one store call each. The resolution context a step reads through is the
  plain one, kept apart from the store between calls: each call holds the lock
  for the whole of the context's method, the configuration files it may read
  from disk included, and runs the context's code over the store. That code is
  compiled once, so reference resolution and every other caller of the plain
  context run it over their own borrow of the store, with no lock and no
  branch;
- the overlay, which only the stage adds to, between the prerequisite steps;
- the files' rows, and their texts: those read before the first step are read
  without a lock, and any other read is cached under one, the first read of a
  file being the one every later read is given;
- the reader of the files the index does not hold;
- the route tables, each built once under the tables' lock, with what its build
  read. They are of the type the plain context holds, so the routers' table
  code is compiled once for reference resolution and the stage. A step's view
  names the step's recorder for its thread when it hands the tables out, and
  each build or reuse on that thread is told to that recorder.

Each step reads that state through a `View` of its own, with its own recorder,
so steps that run at once record apart, and a route table's build joins the
footprint of every step that reads the table, whichever step built it. The
view also keeps a line index of each text the step reads by line, a node's
lines or the line of a match: the text's line breaks, found once and only as
far as the step's reads have needed, so a step that reads many nodes or
matches of one text scans it once rather than once a read. An index is used
only over the very text it was built from and goes with the view, so steps
share none and none outlives the stage.

A new or changed pass keeps to the same rules:

- It reads the base graph and the files only through its `View` and the context
  the view hands out. The view is `Send` and `Sync`, and a test keeps it so. The
  context is `Send` but not `Sync`, so a pass uses it only on its own thread.
- It keeps its working state in its own values and writes nothing another pass
  reads.
- It reads no other pass's output.
- It reads a node's lines and a match's line through the view's line index
  (`text_lines`, `text_line`, `lines_of`, `line_of`) or a line table built once
  for a text of its own (a `LineAt`, or the C function-pointer pass's line
  starts of a file's comment-stripped text), never by splitting or counting a
  text from its start for each node or match.
- It holds no lock across rayon work of its own, since a thread that waits
  inside that work may run another pass meanwhile. The Go func-field pass masks
  files in parallel this way.
- A route table's build runs under the tables' lock, so it runs no rayon work
  and reads no other table. A router reads the tables as soon as the context
  hands them out, on that thread (`context.route_tables().get_or_build(…)`),
  and keeps no handle on them; a read that no view named fails the step.
- It has a fixture in the stage's per-pass guard (`PASS_FIXTURES` in
  `synthesis/stage.rs`) over which it draws an edge while it runs at once with
  other passes. The guard compares runs at once on 2, 3 and 32 threads, and
  with the passes started in reverse order, against a run one after another on
  one thread. A test fails while a registered pass draws no edge at once over
  any fixture, unless the guard's list of passes without edges names it with
  the reason no fixture can give it one.

## Query layer

`codegraph-graph` operates on persisted nodes and edges. It owns callers,
callees, impact, paths, hierarchies, cycle detection, FTS candidates, fallback
matching, filters, and deterministic scoring. Generated/ambient/deprioritized
paths can affect ranking without removing graph facts. It also reads, from the
caller's current source with the extractor's grammars, the conditions a call
site runs under (`branch_guards`) and, for the viewer's Steps and Screens, the
call as written, its arguments, what fires it, the loops around it, and a
definition's returns, decorators and member types (`call_sites`); nothing of
that is stored in the index. Whether a symbol is test code (`testcode`) is
read the same way: by its path, its qualified name and, in Rust, the
`#[cfg(test)]` modules of the source its caller hands over.

The CLI and MCP share the same query engine for `search`, `explore`, and `node`,
so source selection, staleness handling, and relationship rendering do not drift
between interfaces.

## CLI assembly

The `codegraph-rs` package builds the `codegraph` binary. The CLI owns:

- lifecycle commands (`init`, `sync`, full index, status, recovery);
- query and analysis commands;
- MCP process launch and HTTP/stdio observability commands;
- agent/IDE configuration and Skill installation;
- shell completion and self-update; and
- human/JSON output contracts.

The CLI directly uses `codegraph-watch` for one-shot incremental synchronization
and `codegraph-daemon` for shared MCP service. It keeps logs on stderr so JSON and
MCP stdout remain protocol-clean. The complete command contract is
[`cli.md`](cli.md).

## MCP architecture

`codegraph-mcp` uses rmcp and Tokio for MCP protocol handling over stdio and
streamable HTTP. The source schema defines a known callable tool set and a smaller
default `tools/list` surface; an allowlist can expose any known tool. The current
source-derived counts are validated by `scripts/docs-check.py`, not maintained as
an unchecked architecture constant.

Each tool call resolves its project independently. A pinned server uses its
launch project; an unpinned server can use an explicit `projectPath`, client MCP
roots, or bounded deterministic workspace adoption. Engine caches are reopened
when the database is replaced and do not grant filesystem authority outside a
validated project.

Explicit project routing has a separate, bounded lifecycle layer. The first
access to an existing index goes through a session broker (maximum 32 projects),
which starts or attaches that project's shared daemon, retains a client
connection, and completes one catch-up before query execution. The daemon, not
the MCP handler, owns the watcher and long-lived writer lock. This keeps multiple
child indexes independent without choosing a default or creating state, while
several MCP sessions converge on one watcher owner per project.

Opt-in automatic initialization is the one way a session leads to a new index,
and even then the session's own process does not create it. The CLI reads
`CODEGRAPH_MCP_AUTO_INIT` once in `cmd_serve` and gives the stdio handler it
builds a policy that names the launch folder. `codegraph-mcp` reads no switch,
so the daemon's sessions, `serve --http` and the hand-rolled server for a root
no index may be built in have no policy. A tool call that finds no index asks
the `auto_init` module, which checks the launch folder, the client's roots, the
root guard, the main-checkout git root and the index namespace, without writing
or running git. A call that resolves to the launch folder's index while it is
`building` asks the module too, and is answered without opening the index
while another process holds its lock or after this session's build failed.
To build, it calls the `AutoInitializer` the CLI supplies, as it
supplies a `ProjectServiceStarter`, because the indexing pipeline lives in the
CLI binary. That initializer starts `codegraph init <folder>` detached
(`spawn_detached_auto_init` in `codegraph-daemon`) with
`CODEGRAPH_AUTO_INIT_INTERNAL=1`, `CODEGRAPH_AUTO_INIT_PROJECT_IDENTITY` set to
the `IndexPaths::project_identity` of the folder the session checked, and every
standard stream on the null device; a thread waits for it and sends how it
exited over a watch channel. The `init` compares that identity with the folder
it resolves, before it creates anything and again before it scans, and its
rebuild (`begin_auto_init_rebuild` in `codegraph-store`) resolves the folder
again and compares once more just before it takes the outer exclusive lease and
as soon as it holds it; a mismatch ends it with
`RebuildError::NotTheCheckedProject` and exit status 1 before any database or
state is written. In between, the lease of a missing namespace, or of an index
directory with no lock and no state, compares the folder it opened before it
creates the index directory or the lock, and the rebuild maps its
`IndexLeaseError::ProjectReplaced` to the same error, so a refusal before the
lease is held creates nothing. The `init` builds as `RebuildKind::AutoInit`:
under the outer exclusive lease it accepts only a missing namespace, returns
`RebuildError::AlreadyCurrent` without changing a byte when another process
published the index first, and refuses every other state before it writes. The
kind lives only in memory; the state slots do not record it. The behavior a
client sees is in
[`mcp.md`](mcp.md#automatic-initialization-opt-in).

Protocol revisions, default methods, tool schemas, project selection, staleness,
and HTTP headers are specified in [`mcp.md`](mcp.md).

## Daemon and watch lifecycle

`serve --mcp` chooses direct mode or the per-project shared daemon. A daemon owns
one project rendezvous, accepts multiple client sessions, starts the watcher, and
exits after its last client has been idle for the configured period, or sooner
once it no longer holds the writer slot or the project it serves is gone. IPC
uses Unix local sockets or Windows named pipes. Project lock/state files stay under the
selected index root; long Unix socket paths may use a deterministic temporary
socket location recorded in the rendezvous metadata.

The watcher maintains per-directory watches outside ignored trees (the scan's
own reading, a linked worktree nested in the project among them, read from
its `.git` file when the watch policy is asked; such a worktree's folder is
watched itself for that file, whose coming or going moves the folder's files
in or out of scope), debounces
bursts, reloads project control files, and reconciles additions, modifications,
deletions, and scope changes through `codegraph-watch`. Only an event that
queues a change the index keeps restarts the debounce: one it keeps nothing of
(a log written at the project root, another process reading the index's own
files) leaves a pending sync when it was due, as upstream's watcher filters an
event before it reschedules. A burst past 500 paths, a backend's sign of
dropped events, a file system unmounted from a watched directory or the project
root (Linux and macOS) or mounted at a watched directory (macOS), or (on
Windows) drift found by an idle sentinel, which also registers the root's and
the followed links' watches again, escalates to one full reconcile, reported as
RECOVERING until it commits. On macOS a watch whose FSEvents stream fails to
start is asked again a few times, and a later watch that succeeds starts it
again with every watch; only a stream still stopped once a start or a link
change has asked for every watch reports DISABLED. A directory that arrives
whole is walked and its files join the batch; one holding more than 500
escalates like a dropped event. On Linux and macOS an idle watcher that knows a
symlink reads each link again once a minute, as the scan reads it: each link
the scan met, followed or not, and each in a watched directory, but none the
scan prunes by its name alone. The scan meets a link it prunes for what the
link leads to (a JVM package `build` or a `build` below `src/` that leads to no
directory, a directory a default glob names, a linked worktree), so the recheck
reads it, as far as the scan does: what it leads to, a file or a directory, and
how the scan prunes it, not where it leads. So a link whose target gains or
loses a linked worktree's `.git` reads differently, while one whose target is
made again, or that is made to lead to another target the scan prunes alike,
reads the same, and the watcher does not read the links from the scan again. A
change to a directory above a link target outside the project sends no
event: a link that stopped or started resolving that way
makes the watcher read the links from the scan again, and when they differ it
watches them again and runs one full reconcile, without RECOVERING; when they
do not, a followed file link that now leads to another file runs one full
reconcile too, also when a link event reads the links again before the recheck
does; no watch changes. A link read only after the scan is compared with what
the scan read of it, and the next recheck is due at once when they differ: a
followed link by its kind and target and the scan's prune keeping it, a link
the scan did not follow by its kind, once it resolves, and one the scan left as
a linked worktree by the prune still leaving it as one. So a link the scan did
not follow, made to lead to another target of the same kind in between, waits
for the next full sync; one whose target gains a linked worktree's `.git` in
between stays unfollowed, as the scan would leave it. A
watched directory that is removed or moved away, or whose permissions or owner
change, escalates to the full reconcile as well, without RECOVERING, because the
tracked files under it may send no events
of their own. On Linux, where inotify reports every attribute change alike, a
time or extended attribute change does too. On macOS a time change does, as a
mode, owner or access control list change does; a change of a directory's
extended attributes or Finder information alone does not. On ReFS, a Dev Drive
included, a tree removed with `std::fs::remove_dir_all` reports only its files'
removals and none of its directories', so a removal whose known directory is
gone when the batch goes out counts as that directory's removal, and the batch
waits the whole debounce like any other
that owes the full reconcile. A directory removed that way and replaced by
another tree at the same path before the batch goes out is not seen as
removed; on Windows the syncing watcher's idle drift sentinel finds the files
it missed. A sync re-resolves the references that name what it changed, a
qualified one (`User.create`) by its last segment as well (at most 500 per
segment; a JS/TS call on an element of a field or on a constructed object,
`this.items[].save` or `new Item().save`, however many share it, as the bare
name it was recorded under before), and one written with `::` (an Erlang `util::double/1`, a MyBatis
include's `app.CommonMapper::userColumns`) by the whole qualified name of a node
that came, went or changed, however many share its segment, since a node's id
holds no qualified name (a mapper namespace renamed in place keeps every id);
a PHP node that only moved (its id changed with its line, nothing a
reference reads did) changes no name: the edges into its file re-resolve at
their sites, and the references elsewhere to a node of its name keep their
targets unless the order of that name's nodes in its file changed (as upstream
pairs a re-indexed file's old and new nodes and keeps the edges whose target
only moved), while a moved node of another language still touches its name,
since resolution there reads declaration text no node records (a C function's
`static`); an Erlang function that came, went or changed touches its name with
its arity as well (`do_get/3`), the name a bare call is written and parked
under, so a call waiting for the module it imports from or a header to declare
the function is retried however many share it; a node whose holder changes
(the nearest function or method, and the nearest Java, Kotlin or Scala field,
constant or variable, that its qualified name is filed under and whose lines
hold it: a class moving from a property's initializer, a value's block or a
function's body to an `object` or class of the same name at the same lines)
touches its name, though nothing else of it changed, since a holder keeps a
node from a reference elsewhere; a Java type whose owner, the node of its
owner's qualified name whose span holds it, turns between a type and another
node at the same lines (a class moving between an enum constant's body and a
nested type of the constant's name) touches its name, since a bare name
elsewhere does not reach a type nested in a type; a Python import statement that comes or goes counts the names it
can re-export as changed (what it binds, and for a star import every name the
module offers, as deep as the re-export walk looks), since an importer's name
then moves with no node of it changing; and a changed Python file refreshes the
method values that read through a module global it declares or can write, in
that module and its importers (those an edge reaches, and those that import it by
its undotted name, whose statement links no file below the root), and the calls through such a global in its own
module, since the global's type is read from statements no node records; a package
`__init__.py` that comes to define a name, or stops (a top-level def, class or
value), or whose import statement re-exporting it comes or goes, and a package
re-resolved for a file it imports from, or holding a parked import of a touched
name (what its from-imports re-export is what the files they reach hold),
re-resolve the edges into the submodules of those names beside it (`name.py`,
`name/__init__.py`), since `from pkg import name` takes the package's own
binding, where one is found, before the submodule; a star import binds no name
before a submodule, so the names it offers move no importer there; a changed `conftest.py`, or a module one pulls in, refreshes
the functions under its reach that take a parameter named like one of its
fixtures, since a fixture's return type types that parameter; a
JavaScript-family file whose module surface moved (its re-exports, export
aliases and lists, CommonJS default, what its `export default` statements
declare or name, the imports its own exports forward,
sealed-ness or component scripts, and whether each declaration of a name its
default is bound to binds it for the module, kept as a digest per file in
`project_metadata`), a JavaScript-family file a name of whose default export
(what an `export default` statement, an `export { X as default }` clause or
`module.exports = X` names) gained or lost a declaration that can be the
default (an interface `X` that becomes a class `X` leaves the digest as it
was), or one of whose nodes of such a name came to be named by a container
or stopped (`App::useToken`, which the text the digest reads doesn't tell),
and every file that came or went,
sends the direct dependents of it and of the barrels that forward it (by the
targets their rows recorded or what their sources resolve to now) down the
whole-file lane and touches the names it declares, since no node records any
of that text; a sync withdraws the surface marker before its first mutation
and restores it last, so one that fails in between leaves the next sync to
reconcile every JavaScript-family file; a changed C or C++ header (`.h`,
`.hpp`, `.hxx`) sends its same-stem sources (`.c`, `.cc`, `.cpp`, `.cxx`) down
the whole-file lane, since receiver inference reads a member's declared type
from it, and a C or C++ file whose type surface moved (an alias that came,
went or names another type by its recorded declaration, a class-like type or
enum that came or went under an alias's name, a class whose bases changed),
compared with one snapshot of the store taken before the sync first changed a
C or C++ file, sends every unchanged C or C++ file whose text mentions a
touched name (one of its words, a word read as the resolver's Unicode `\w`
reads one; an ASCII run inside a word outside ASCII, as the resolver's ASCII
readers read a name, past the digits it starts with right after a character
outside ASCII; or a word that starts outside ASCII, or with a digit right after
a character outside ASCII, read from its first ASCII letter or `_` on, as the
declarator pattern's `[A-Za-z_][\w:]*`, which has no left boundary, reads a
type: `Größe` of `ÖGröße`) down the same lane, the names closed over the aliases whose
declarations mention them and over the classes deriving from a class whose
bases changed, since an alias lookup reads those declarations by name across
the project; a class-like type or enum that came or went under any name, with
the classes deriving from it and the aliases whose declarations may name it
or whose constructions may pick it as the only class of the type they write
(the alias's type read by the resolver's own alias reading),
re-resolves, in each unchanged C or C++ file whose text or whose same-stem
header's text mentions one, only the references whose lookup may now find it,
or no longer find it, at their sites: a base naming it, looked up from the
class's scope; a construction of it, by the constructor's owner choice; a
qualified reference through it, by its qualified tail (one past it only when
it has a member of the reference's last name); and a member call
through a receiver that a line mentioning it declares (the line read as
receiver inference reads it, by the resolver's own line reading, a type's
qualifiers read both as written and as its declarator pattern reads them, with
no white space around their `::`s (on a line outside ASCII also by ASCII runs,
past the digits a run starts with right after a character outside ASCII, as a
range-`for` type is read, and as any when the path starts outside ASCII,
which the declarator pattern reads from its first ASCII name character on), a `::` that white space parts from the name
before it read both as global (past a keyword, `static ::ns::Slice`) and through
that name, a variable right after `auto` taking the types its initializer
writes (the statement read on, as receiver inference reads an `auto`
local's initializer, from the `auto` to the `;` that ends it outside
brackets, at most four more lines, and looked up from the `auto`'s line,
so a reading that may find a type otherwise there may on every line past
it, whatever usings come between) and any type when its initializer reads
another variable so declared (`auto jt = it;`, until none is added),
with the line after it and the lines a template argument list left open since
the last statement end runs on to, a declaration whose type a line above opens
read also as the text receiver inference joins for it (by the resolver's own
joining of up to six lines, read once for all the names of a line, so a
qualifier that ends a line above counts), a line or a run of lines that a
declaration runs on over reading as any declaration past sixteen bytes of
written paths read back and copied for each of its bytes,
through a typedef or using alias the file
writes of it, and on through the range-`for` loops over `auto` elements of
such a receiver, a loop over a name taking the readings of that name's own
declaration as the first template argument of a container, looked up from
the calling function and from its class, and a loop over anything else any
class), on a line receiver inference may read for the call (the
calling function's own lines up to the call, a class body of the caller's
class, a line in no function, or a function's own declaration line),
when the lookup from the calling function may reach it as the resolver's C++
name lookup does: from a scope around the call, through a using of the file
(read by the resolver's own using reading) or a namespace alias of a qualifier's
first segment (the file's or the project's, for a name written with a leading
`::` too, where a using-declaration counts only without it),
from the global scope, or by the only-namesake fallback when no scope around
the call holds another declaration of the name. Before any of that, each such
file is told as a whole, from its text and the nodes the store holds for all
of them at once (and, when its text may change it, again from its code as a
C++ lexer reads it and from each line as receiver inference reads it, the file
left alone only when both leave it, a name or a mark in a comment being none;
its usings are read from the text either way, by the resolver's own using
reading, so a using a string or a raw string holds, one on the rest of a line
past `'"'`, one past a line comment whatever it ends in, and one spaced by
Unicode white space count): a file is left alone when none of its or its same-stem
headers' nodes is in the type's namespace, no text writes a path through the
namespace to the type or ends a using or a namespace alias with the
namespace, no text writes the type `::`-qualified alone, as a template's
member or after a first segment an alias or a using may bring in (that
qualifier read on the name's own line), and no
function, class or alias outside every scope that holds an unchanged C++
class of the name in a header writes the name alone on its lines; when its
own text writes the name next to a member access or as a qualifier of a name
one of the types holds, its
stored references doing so decide by their own site test, as they do when its
code leaves a bracket unclosed and writes the name at all, since the extractor's
parser may join the name to a member access the text writes apart as it
recovers. A type nested in a
class, oddly named, declared under its qualified name in another unchanged
file, global, or in a file that uses a namespace macro counts at every
mention, since a receiver's declared or held type and a base are looked up
by name and a class's bases decide whether it surely lacks a method. A
method a C or C++
class gains re-resolves, at their sites and however many references share
its name's tail, the parked calls of its name through receivers the same
reading types with the class, a class deriving from it or an alias naming
them, and those qualified past such a class (`Foo::Make()`, `&Foo::Make`),
the method it gained being the member they reach, since a typed call on a
class that surely lacks a method waits unresolved; these lanes keep to a work
budget, counting in every build each item of a loop over files, nodes, lines,
names or targets, each byte of a text read or copied, each scope, using and
name a class lookup reads, and each byte a closure, a reading or a kept answer
holds as it grows (a class's declaring files once, one list shared by every
copy of its target however many methods it gained, each copy's names, and the
keys a file is read by, which number each list of files and each set of names
once rather than spell them out for every method), against what they read (each file's
bytes once, each node and reference read from the index): at most 64 units for
each unit read, plus 2^20, past which the charge unwinds out of the lane and the
sync re-resolves whole every unchanged C or C++ file the change may reach (the
name lane's files, and every file whose text writes a type that came or went, a
class that gained a method or a name joined to one, a class deriving from it by
its base's name or an alias whose declaration writes it, closed with nothing
told apart, with a header's same-stem sources), or, when the budget runs out while
the site lane tells a file's references, every file of the site lane, which
holds every file the lanes would send and more, so the answers stay a fresh
index's while the lanes' work and what they hold stay linear in what they read
(a sync logs the lanes' work, what they read, the limit and whether it was
passed at debug level); a second limit rests on nothing the lanes count: while
a lane runs, the process's own memory is read every 8,192 units of work (on
Linux its resident pages less those shared with files, from `/proc/self/statm`;
on macOS its physical footprint, from `proc_pid_rusage`; on Windows its private
committed bytes, from `GetProcessMemoryInfo`), and once it has grown since the
sync's first lane began by 32 bytes for each unit read plus 128 MiB, the lane
stops and the sync goes the same way as past the budget; the process is shared
with other threads (a daemon serves other projects and requests), so whether a
sync reaches this watermark may differ between runs of one edit, but the files
it then re-resolves whole hold every file the lanes would send, so the graph
comes out the same either way (the debug line adds the readings, the most the
memory grew by at one, the watermark and whether the lanes stopped at it); a C or C++ file whose namespace row moved (a namespace alias or a
namespace macro definition that came, went or changed, with the names its body
writes, or a changed use of an opener or closer, with the namespaces it opens,
closed over every alias and macro whose body names a seed) sends every
unchanged C or C++ file mentioning a seed down the same lane, together with the
bare names (an operator's or destructor's first identifier) of the
declarations whose effective name, macro prefix plus qualified name, moved in
the changed files that use an opener or closer and in the unchanged files that
use a seed macro, since a qualified name and a call from the global scope read
those namespaces from text (a sync whose rows were current when it began
resolves with the namespace aliases and macros its rows record, the changed
files' new ones, in path order, rather than reading them again from every
file's text); the `cpp_type_surface_version` marker is withdrawn
and restored with the surface marker, and an index without it, or with an
older version, re-resolves every C and C++ file once and rebuilds the namespace
rows (a base that becomes a namesake in another namespace, and a class gaining
or losing its `template <…>` head while no alias's text changes, are not
detected); a C or C++ file whose member row moved (a function or method whose
written return type is readable came, went, moved to another qualified name or
reads otherwise: the return type its declaration writes, its own template
parameters, those in scope and how many of the file's usings come before it;
or a name a class's own lines may declare as a data member whose lines, with
the parentheses open where each starts and a type written alone above, came,
went or changed; a method a class present before and after came to declare in
its own lines, or no longer declares; every such name of a file whose usings
changed) seeds its name, with every function whose written return type, and
every member whose lines, in an unchanged file's row or a changed file's new
one, write a name the other C and C++ lanes saw change, a name that became or
stopped being a segment of some C/C++ type's qualified name (which decides
whether a type written under it is from outside the project; the declared-type
lane re-resolves the receivers whose declarations write one at their sites), or
the name of a class that gained a method a waiting call names, or of a class
deriving from one (by its base's name, through an alias of it too, as the
budget's fallback closes them), and every member
of a class named so (a class that came or went, whose bases changed or that
derives from one, one whose base started or stopped depending on its template
parameters, with that base and the bases it derives from, four deep); and, for
a file whose includes changed or whose include spells the name or stem of a
file that came or went (a file added, removed, or gaining or losing its nodes
across `max_file_size`), the names whose member readings differ among the
declarations of a class declared in two files or more where its moved includes
may lead on either side of the sync, through the edges the resolver's include
walk follows (`CppIncludeWalk`, the walk `cpp_members` reads a caller's file's
includes by), less what it reaches on both sides through includes the walk
follows to the same file before and after (past 64 such files in one sync,
nothing is taken off), as data members' entries, with the members of their
bases when the declarations write different bases, into the member-site lane,
since an `auto` local's initializer, a
chained call, an `auto` loop's range, a call on a member of the caller's class
and a member chain read that text across files: of the unchanged C and C++
files writing one, it re-resolves at their sites the references whose chain,
read from the call's column over at most four lines, outside the argument lists
and subscripts it opens and up to the call's own name, writes one, or writes a
local that an `auto` statement or an `auto` loop of the file's own text gives
from one (and so on through the locals so given), from the line it is given on;
a name only a data member's entries seeded counts where the chain reads it as
an object, not as the call's own name nor where an argument list follows it,
since resolution reads a data member only so, and its member entries read
through a using-declaration seed it as any name (the texts writing a seed are
told on the pool as they are read, and each file's statements, loops and seed
lines are read on the pool, a batch at a time, the work charged to the lanes'
budget in file order);
it reads them from the store, on the lines writing one and the three above
each, and sends a file whose references it cannot read from the store whole,
as it does every such file once the lanes' budget is spent (the debug line
counts the files and stored references it read and the sites it sent; the rows
are kept per file in `project_metadata` and rebuilt with the namespace rows); a
Java file whose head row moved (a class, interface or enum whose
head names other types, by the two readers resolution uses and in file order,
came, went or now names others, or the file's package or imports changed, which
decide the types each name its heads write can mean, touching every name the
file's heads carry; the rows are kept per file in `project_metadata`), sends
every unchanged file declaring a Java type of a touched name, or an anonymous
class instantiating one, down the whole-file lane, the names closed over every
head that names one, since a bare call's scope walk and a type name's ancestor
walk read those heads by name across the project; one whose named Java types
changed (a type came, went, took another qualified name or is now read in
another package, which moves the types a name some head writes means while no
row's entries do; the row records the package a file is read in where
resolution reads another than the one its package declaration gives the
qualified names, a text block's `package zz;` line in a file of no package or a
package line it does not read; a type moving to another changed file read in
the same package moves nothing) touches only the heads writing such a name
whose meaning of it moved, compared by the types in it whose heads write a name
(one whose head writes nothing adds no name to a walk, so renaming gson's
`TypeToken` touches none); closed over every head naming a touched name, the
references inside each unchanged type of a touched name and each anonymous
class instantiating one go down the site lane, picked by line, since a site
walks up from the types around it by line; a
package the sync makes the project declare, or stop declaring (only Java and
Kotlin files declare one), sends every unchanged Java file with an import from
under it down the same lane, since an import from outside the project owns its
name; the `java_type_heads_version` marker is withdrawn and restored with the
others, and an index without it re-resolves every Java file once and rebuilds
the head rows (a call through a receiver typed as a subtype of a changed head,
in a file declaring no type of a touched name, is not detected); a Kotlin file
whose surface row moved re-resolves, whole, the unchanged Kotlin files whose
walks can start from a name the changed heads reach (closing over the heads
naming a reached name and Android's platform ancestry in one queue) or whose
lambdas are passed to a function whose receiver moved, and touches, for the name
lane, the members of every type that joined or left the project-wide receiver
types and of every owner a Gradle script reads that came or left as a project
class name, since none of those facts is a node; the `kotlin_surface_version`
marker is withdrawn and restored with the others; a Scala file whose surface row
moved re-resolves, whole, the unchanged Scala files whose walks start from a
name its changed heads or package objects reach (closing over every head and
package object naming a reached name), and touches, for the name lane, the
functions and `val`s whose `extension` or block reading flipped (by node id),
every name of the file when the package its package object opens changed, and
its top-level types when the package holding them changed, sending the unchanged
files with references to those names written with a receiver down the
whole-file lane too, however many there are, since none of those facts is a
node; the `scala_surface_version` marker is withdrawn and restored with the
others; a C# file whose `global using`s or `global using static`s changed
re-resolves every unchanged C# file whole, since every file of a project reads
the first and every file the second, and the project is a `.csproj`, which is
no source file (a `.csproj` or `.props` change is the control-input lane's, below); one
whose surface row's heads moved re-resolves, whole, the unchanged files
declaring a C# type of a name those heads reach (closing over every head
listing a reached name as a base to either reader), since a nested type is
reached from a type deriving from its owner, and a bare member from the types
around it and their bases, through heads read by name; and a C# type
that keeps its node while its owner turns from a type into a namespace of the
same name, or back, has its name touched for the name lane; a C# method that
came, went or changed the type it is declared to return, and a method a changed
head's closure newly reaches through its bases, retries the C# references
parked under that name as their tail in unchanged files (`this.Ping`,
`_maybe.Send`, `worker.Run`, `Make().Send`) at their sites, each alone,
however many there are; a C# property, field, constant or event that went or
moved to another type (one hides its bases' methods of its name from a method
group), and a value member of a type the closure no longer reaches, retries
the method groups parked under that name the same way, since no value member
moves a call; a value member that came, went or moved has its name touched for
the name lane, since an event has no node (a value member that only came
hides, so it retries nothing); the
`csharp_surface_version` marker is withdrawn and restored with the others; a
C#, Java, Kotlin, Swift or Dart file whose member surface row moved (a class's head, type
parameters or member-level lines changed, by a digest, or a class came or went)
re-resolves, whole, the unchanged files declaring a class of a name the changed
classes reach (closing over every head naming a reached name), since a call
through an inherited member reads its type from the classes it inherits by
name; a Dart class that neither came nor went narrows that: when its head,
supertypes and qualified name stayed, the types of its members are read from
its member lines before and after, and when its head changed, every member a
class of its ancestry declares, before the change or after it, counts; an
unchanged file below it then re-resolves whole only when it writes such a
member as a receiver (`shape.` or `shape?.`); a method body edit changes no row; the `member_surface_version` marker is
withdrawn and restored with the others; a Ruby file whose head row moved (a
class or module came or went, or its superclass or mixins changed) re-resolves,
whole, the unchanged files declaring a class or module the changed qualified
names reach (closing over every declaration writing a constant whose last
segment is a reached name's), since a bare call in a class reads the class's
ancestry from its declarations' source; the `ruby_heads_version` marker is
withdrawn and restored with the others; a `.cfc` file whose component row moved
(it came or went, declares other classes, or extends something else)
re-resolves, whole, the unchanged components whose `extends` names a class the
changed files declare (closing over every component extending a reached name),
since a bare call in a component reads its `extends` chain from the components'
text, and the unchanged CFML files holding a reference written with a receiver
whose last segment names a method a changed component gained or lost (every
method of one that came, went or was renamed) re-resolve whole, however many
there are, since a typed call waits while components of its type's name in
several files declare the method; the `cfml_heads_version` marker is withdrawn
and restored with the others; a Solidity file whose head row moved (a type
came or went, or its `is` clause names other bases) retries, at their sites,
the calls in the unchanged Solidity files declaring a type of a moved name or
one below it (closing over every head naming a reached name) that name a
method of a type which entered or left the chain of a type the file declares,
resolved or parked, since a bare call reads its contract's `is` chain from the
declarations' heads (a file with a chain at the resolver's limit of 60 names
re-resolves whole); the `solidity_heads_version` marker is withdrawn and
restored with the others; a Shopify theme root that came or went (a
`layout/theme.liquid` or `config/settings_schema.json` appeared in or left the
directory holding a theme's folders, read against the `shopify_themes` row)
hands the theme's JSON templates, on disk and indexed, in its `templates/` and
`sections/` folders of any case, to the per-path pass, which keeps or drops
each as a scan would, and re-resolves the theme's unchanged Liquid files whole,
since a JSON template is Liquid, and a section or snippet reference links its
file, only inside a theme; the moved roots are recorded before the pass, so a
sync that stops partway leaves them to the next; a marker counts though
ignored, so the watcher hands its events to the sync whether or not it is
source or in scope, watches an ignored `config/` or `layout/` itself for one,
and counts a marker folder removed or moved away as its marker gone; the
`shopify_themes_version` marker is withdrawn and restored with the others; a
`project.godot` a sync is handed, while the default `ignore_dirs` reads
`addons` only beside one, hands the files of the `addons/` beside it, indexed
and on disk, to the per-path pass, which keeps or drops each as a scan would,
and the watcher meets that folder as if it had an event of its own, so a
folder back in scope is watched and walked again; the git fast path for
pending status declines such a file among its candidates; a
Swift file whose head row moved (a type
declaration came or went, became or stopped being an extension, moved to
another qualified name, names other supertypes, writes another nested path, or
became or stopped being a `@Reducer` enum) re-resolves, whole, the unchanged
Swift files holding a reference to a name the changed declarations reach,
resolved or parked, or declaring a type of one (closing over every head naming
a reached name), and touches every name the file declared or declares (a
changed Swift file whose row stayed touches each name it now declares under
other qualified names than before, as when a standalone extension gains or
loses a member), sending the unchanged Swift files with unresolved references
written with a receiver ending in one down the whole-file lane however many
there are, since a type reference, a bare call's hierarchy and a type-path call
read whether a node is an extension, its scope, its heads and the path its
extension writes from the declarations' text; the `swift_heads_version` marker
is withdrawn and restored with the others; an Objective-C file whose head row
moved (a class came or went or its `@interface` names another superclass, a
property is declared with another type) touches the names of the members of
every class above a changed class or type, before the change and after it, and
every name declared in a file named after one, sending the unchanged
Objective-C files with unresolved messages written with a receiver ending in
one down the whole-file lane however many there are, since a message to `self`
or `super`, an untyped receiver and a typed local read a hierarchy from the
heads' text; the `objc_heads_version` marker is withdrawn and restored with the
others; a Go file whose head row moved for a type declaration (it came or went,
or its text or the imports its qualifiers are bound to changed) touches the
methods of every type its old and new declarations mention and of the types
those embed, before the change and after it, sending the unchanged Go files with
unresolved calls written with a receiver ending in one down the whole-file lane
however many there are, since a receiver's embeddings, an alias's target and a
field chain's field type are read from the declarations' text; one whose row
moved for a package-level variable or constant retries, at their sites, the
calls written through that value in the unchanged Go files of its package, the
only ones that read its spec, each file's references read once for all the values
(each such file whole when the stored references do not stand in for extraction); a Go file whose methods came or went retries at
its site every unresolved Go call of such a method's name in an unchanged file,
however many there are, whose receiver may be read as a type reaching the method
(its file names the type, one embedding it, or a field or package-level value
declared with one, a layer further out for each dot of the receiver; a call on
its way returns such a type; or the receiver shares a word with the type's name)
or is a parameter or local named like a standard-library package, since such a
call waits for the project's one method of the name, but never one written
through an import of a package from outside the project, which no project
method settles; the types that moved one method are read together, so each such
call is tested once, and a file's waiting calls are read once for all the names a
site decides; a Go file whose functions' first results moved (a bare one
with the paths its file dot-imports), of those that may name no project type
before or after (a predeclared type, a type through an outside import, an
alias), or whose type alias moved (its head entry changed, or it became or
stopped being an alias), which the functions returning the alias in its package
or in a file dot-importing it read, re-resolves whole every unchanged Go file
binding such a local from a call of one of them, a file read for its scopes only
once one of its `:=` or `=` has a standard-library package's name among the
names right before it and the function's name, read as the scope reader's `\w`
words, after it on its line; these questions are put to the resolver's own readers over the
synced store; the `go_heads_version` marker is withdrawn and restored with the others;
a PHP file whose head row moved (a type came, went or changed kind, or its `extends` or
trait `use`s name other types, read through its file's imports) touches the names of the
methods of every type a changed type's ancestry gained or lost and of a type that changed kind,
re-resolves whole every unchanged PHP file declaring a type the ancestry gained or lost or a type
below a changed one whose ancestry starts or stops leaving the repository, and retries at its site
every unresolved call written with a receiver named after a class at or below a changed one,
however many there are, since a `$this`, `self`, `static` or `parent` call and an untyped receiver
read an ancestry from the heads' text (where an ancestry below a changed type reaches the
resolver's 80-type walk limit, every file declaring a type above or below it re-resolves whole);
the `php_heads_version` marker is withdrawn and restored with the others;
a touched name also retries every parked PHP, Pascal and CFML reference whose name equals it in
ASCII lowercase and re-resolves at its site every edge from those languages to a node whose
lowercased name equals it, since their names ignore case and a namesake in another case coming
or going changes the one candidate a case-insensitive match keeps; those retries live in the
sync's memory, so the `case_folded_names_version` marker is withdrawn and restored with the
others, and a sync that finds it missing re-resolves every PHP, Pascal and CFML file;
a Dart file whose head row moved (a type came, went, became or stopped being an extension, names
other supertypes, or sits `on` another type) touches the names of the members of every type of a
changed type's ancestry, before the change and after it, and of every extension `on` one of those,
and retries at its site every parked Dart call written with a receiver to a member of such a name,
however many there are, since a bare call's class hierarchy and an extension's owner are read from
the heads' text; a non-extension type whose head moved, came or went has the unchanged Dart files
that reference it or a type below it (an edge to such a type before the change or after it, or a
reference left unresolved, by its name or through it as a receiver), and the files declaring a
type below one such a file declares, retry at their sites the references written with a receiver
to a member of a type whose distance from it changed or of an extension `on` one, parked or
resolved, since a member read or a call on a receiver typed by it reaches members through its
lineage and the receiver is typed by what its file writes or by a field of a class it extends; a getter, an extension's member or a type's constant that a
changed file newly declares (no declaration of the file had its qualified name, kind and signature
before) on a type that existed before, or on an extension, retries at its site every parked Dart
reference written with a receiver to its name, however many there are, since a member read, a
typed call and a call through a type wait for one by name; the `dart_heads_version` marker is withdrawn and restored with the others, and a
sync that finds it missing, or a row it cannot read, withdraws it before changing anything and
re-resolves every Dart file;
a Dart file whose library row moved, or a Dart file added or removed, has the sync read the Dart
library model twice, from the rows before the change and after it: an unchanged Dart file whose
scope (its library and the files its imports apply from), imported libraries (an unprefixed import
naming no project library left out) or directive targets moved re-resolves whole; since a `_name`
is its library's, read from `part` and `part of` alone, pubspec or none (upstream #2832), so does
every unchanged Dart file that joined or left a library or whose library changed, and in every
unchanged Dart file that stays in a library whose files changed the references naming a `_name`
declared in the files that joined or left re-resolve at their sites (from the stored references, or
the file's extraction when those are not its extraction's; when a file that joined or left was
itself changed, added or removed, the staying files re-resolve whole); and, library by
library, every name a namespace brings in or lets out before against after (a file joining or
leaving it touches its top-level names and its unnamed extensions' members) is touched for the
name lane, since a receiver-less Dart name reaches what its library and the libraries it imports
export along export chains read from the files' heads; a type whose reach moved for a file that
writes it in an `extends` or `implements` (for a `_` type, whether the type's file is of that
file's library, pubspec or none; the inheritance clauses of a file that joined or left a library,
changed or not, are read too) touches, too, the names of the members of its ancestry
and of the extensions `on` one of those types (read from the head rows), and retries at its site
every parked Dart call written with a receiver to such a name, however many there are, since a
call on a subclass reaches them through that edge; an added Dart file retries at its site every
parked Dart import whose URI ends in its name, however many there are; a moved Dart import
node touches no name, since no resolution reads one and its URI, written as a bare file name,
names every file of that name; the `dart_libraries_version` marker is withdrawn and restored with
the others, and a sync that finds it missing, or a row it cannot read, withdraws it before
changing anything and re-resolves every Dart file; the `pubspec.yaml` and `pubspec_overrides.yaml`
files a Dart file's package and `path:` dependencies are read from are no source files, so every
index and sync also keeps a `dart_pubspec:` row per folder above a Dart file that holds one, with
both texts, and a sync re-reads them (a CLI sync always, a watcher's when a path it was handed is
named like one, or a Dart file came or went): when they moved, the before and after library models
each read their own state's manifests, and the same comparison re-resolves what a package renamed,
a folder becoming a package or a `path:` dependency moved, rather than every Dart file;
a changed Dart file moves the later links of the call chains in unchanged Dart files through the
names its declarations changed (a member or top-level declaration, as the member surface rows keep
it, came, went or reads otherwise; a member of an extension whose head changed, came or went; a
name a library's visibility moved; and what a constant or field whose untyped initializer names
one declares, until none is added) and through a class whose head changed, came or went, which
moves every lookup on it and on the types below it: what every declaration whose type names such
a class declares joins it (a member typed by one, a subtype, whose head names it, an untyped
initializer naming one, never a constructor, until none is added), and a chain reading one of
those names moves only when it also reads a name the class's ancestry declares, before the change
or after it, or an extension on a type of it (every extension's, for a class that came or went),
since a chain's typing reads other files only through names its file writes or a declaration it
read on the way names; in each unchanged Dart file writing such names, the parked chain links and
the call edges of the chain links whose typing reads them are retried at their sites, read as the
typing reads them: the chain's head, links and type arguments, not a call's arguments, the type it
is written in, and for a local or a parameter the declaration the typing's own lookup finds (its
declared type, or what its initializer reads in turn), its name read only as a type's; every chain
link is retried when a `call` method is among the names; the lane rides on the member surface rows,
so a sync that rebuilds them re-resolves every Dart file;
a changed R file touches each name of a base function it binds as a variable or constant, before
the change and after it, since whether such a binding is what a call of its name means is read
from its line, which no node records (`c <- list(f = function(x) x)`, upstream #2239); the
`r_base_bindings_version` marker is withdrawn and restored with the others, and a sync that
finds it missing re-resolves every R file;
a Terraform module block's `:`-scoped references read what no node records
and no reference's name matches: a block's `source`, `component` and
`component = var.X` lines, a variable's `default`, the module, variable and
output names a directory declares, and the `.tf` and `.tofu` files it holds;
each Terraform file declaring a module, a variable or an output keeps a
`terraform_wiring` row of those declarations, and a sync re-resolves whole
every file holding a `module.M:` reference only when a changed file's row
moved, a `.tf` or `.tofu` file came or went or gained or lost its file node,
or the `terraform_wiring_version` marker is missing;
a Lua file whose module row moved touches the name of each declaration that became or stopped
being `local`, since a `local` is invisible outside its file, and when the digest of what an
alias through it reads changed (its functions, its variables and their locality, in source
order, each name's first export), or it came or went, re-resolves whole every unchanged Lua
file whose aliases `require` it and the files requiring those, four modules deep, passing
through the files the sync changed by what they read before the change and after it; an
unchanged Lua file whose aliases or exports read a touched name through a global table
(`local snooze = ngx.sleep` reads every node named `sleep`) re-resolves whole and counts as
such a module, and so does a changed one for the files requiring it; the
`lua_modules_version` marker is withdrawn and restored with the others, and a sync that finds
it missing, or a row it cannot read, withdraws it before changing anything and re-resolves
every Lua file; a sync whose custom Lua loader names differ from the `lua_loaders` row, or
that finds no row, deletes the row before changing anything and extracts every Lua and Luau
file again;
a Rust enum variant that came, went or changed touches its enum's name, since a variant path
reaches an enum only while it declares the variant; a Rust type, trait or alias name that came, went or changed re-resolves, in every unchanged
Rust file whose text writes it as a path receiver (`Name::`, `Name.`), the references written
through it, since a CamelCase path receiver is an outside type unless the project declares a
type of its name, and the `rust_receivers_version` marker is withdrawn and restored with the
others; a bare Rust name's scope, and a Rust `use` or module path, read other files' module
structure (upstream #3014): each Rust file's `rust_module:<path>` row records its module-level
`use`s and how far each `pub` reaches (the second and later `use`s of one name in one module, and its second and
later globs, by their order as `x#2` and `*#2`, since a path from another file walks the first `use` of a name that
names a module and links the first item they bring in), the names its `use`s rename, its `mod` declarations (and which reach outside
their module, and the block of each `mod` line of a name an inline module declares by one) and `#[path]` attributes (with the block of
each `#[path]` module of a name an inline module declares with one), its inline modules (the second and later of one name in one module, cfg alternatives, keyed apart as `name#2`, …, since a path from another file reads the first), its module-level items (and which have a restricted `pub`, each by its block and its place among its namesakes there, since a glob from outside sees each by its own reach)
and whether its braces close and its `use`s read, and a sync compares a changed
file's row before and after the change and touches the names whose reach moved — the name
and item of a module-level `use` that came or went, and what a path finds in the module of
its name the module's globs bring in, which the `use` shadows or no longer does (`use std::q;`
beside `pub use crate::c::*;`; a module name such a `use` binds from `std` or an outside crate is
no module of the project to a step past a path's head or to another module's glob or `use`, so the
files that reach it so need no touch); for a glob, and for a `use` that binds a
module (`pub use crate::a as m;`, whose paths end in the module's items or walk on into the
modules it holds, `m::r::take` for `src/a/r.rs`), the items (and what they pass on, through
their own globs, and for the `use` what each holds below it) of the modules named like the path's last segment,
or like a name a `use` renames to it, a file's own (a file named `lib.rs` or `main.rs` for `lib` or `main`, a
target root or not) or one declared inline in any file (all of
that file's items count), and of a crate of that name (none for a path from `std`,
`core`, `alloc` or `proc_macro`), a glob's read as the resolver's lookup reads them: at each
module's own level, all of a module the glob's file is inside (`use super::*;` sees its parent's
private `use`s), the `pub` part of any other; for a `#[path]` attribute or a `cfg_attr` path that came or went (on a `mod`
line, or with a `mod` line or a file that holds one), or such a module that moved between the file's top level and an
inline module, or between two (a glob from outside reads the block of a private one), every Rust file re-resolves whole, as for a manifest edit, since a
walk through such a module can't be followed and what any Rust name reaches through it may move; so it does where the lane's walks would read more
than 256 row entries per entry of the rows they can read, plus about four million, the globs and files their scans of the project go through counted
with them: they stop there, and a fresh index's answers come from the whole re-resolve; for an inline module that came or went, or braces that stopped closing or a `use` that stopped reading, the
file's own items and those of the file the module shadows, and for the braces or the `use`, the names
its `use`s bind, the items they rename and what its globs bring in, which a path through it, or through a module that
globs it, reaches only while the walk follows it; for a module that came or went (an inline module, a `pub`
declaration, a `mod` line or a Rust file) in a module whose `use` binds its name, which a path finds ahead of the import
(`use crate::a::x;` beside `mod x {}`), what the `use` binds, as for a `use` that came or went (for a `mod` line, what
each `use` of that name in the file binds, at the top level or in an inline module, whether the file has a glob or not);
a `mod` line that moved between a file's top level and an inline module, or between two, which a row records by its
block for a name an inline module declares by a `mod` line, counts as one that came or went at either block, and a
`use` that moved past another `use` of its name in its module, or a glob past another glob, which a row records by their
order, counts as one that came and went; for a Rust
file that
came or went, which
a module path walks through or no longer can whatever the file declares, what each Rust file below
its module's directory passes on, and those files re-resolve whole, since a walk up out of them
(`super::super`) climbs through it; for an item that moved into or out of an inline module, its
name; for an item whose restricted `pub` changed reach (`pub(super)` to `pub`), beside a namesake of the same reach
or not (in another inline module or at the same level, which the row tells apart by block and place), its name; for a
`mod` line that came or went in the root of a binary, a test, an example, a bench or a build script
(`src/main.rs` too, and one named `lib.rs` or `mod.rs`: `tests/lib.rs`, `[[test]] path =
"tests/mod.rs"`), whose modules the resolver reads by those lines alone, what the file it names and
the files below it pass on, and those files re-resolve whole, as for a file that came or went (the file
looked for in the root's own directory and, for a root not named `mod.rs`, in the directory of its name:
`tests/lib/` for `tests/lib.rs` under `mod lib;` in `tests/it.rs`); a name a module neither holds nor passes on needs no touch when
the module's file comes or goes or its braces flip, since a walk through a module the project
does not hold finds nothing, as through an empty one or one that can't be told; a module holds, and has
inside it, the Rust files below the directory the resolver places its modules in, the directory of its
name for a file's own module (`src/sync/` for `src/sync.rs` and `src/sync/mod.rs`) and a Cargo target's
root's own directory whatever the file is named (`src/` for `src/lib.rs`, `lib/` for `[lib] path =
"lib/root.rs"`, `tools/` for `[[bin]] path = "tools/x.rs"`), and for such a root not named `mod.rs`
the directory of its name as well, where the modules of the module another file makes of it live
(`src/bin/cli/` for `src/bin/cli.rs` under `mod cli;` in `src/bin/tool.rs`, `tests/lib/` for
`tests/lib.rs` under `mod lib;` in `tests/it.rs`, `src/lib/` for the library's `src/lib.rs` under `mod
lib;` in `src/main.rs`, `src/main/` for `src/main.rs` that the library reads as `crate::main`), which
every one of these rules reads beside the root's own (for a root named `lib.rs` or `main.rs` it is below
the root's own directory, which a rule that reads the files below a directory covers either way, but a
rule that looks for a module's file at its place, `tests/lib/x.rs` for a `pub mod x;` that came in
`tests/lib.rs` or `src/lib/x.rs` for an inline module `x` that came over it, finds it only there; a root
named `mod.rs` has no second directory, its own being that of its name),
while a `lib.rs` or a `main.rs` that is no target's root is a module of that name (`src/util/lib.rs` under
`pub mod lib;` in `src/util.rs`), which every rule that looks a module up by its name knows by `lib` or `main`
(the modules a path may name, whether a step of a glob's path names a module of the project, the namesakes of a
module that comes or goes, the module a Rust file that comes or goes shadows), as it knows a target root so named,
and the root of a
test, a bench, an example, a build script
or a binary the manifest doesn't place (`tests/it.rs`, `src/bin/tool.rs`, `build.rs`) has inside it
only the files below the directory of its name, whose paths alone reach it (by `super`; no other file's
path names it as its crate), and a path through it walks into the modules its `mod` lines declare and
those files, while such a root named `lib.rs`, `main.rs` or `mod.rs` (`tests/lib.rs`, `[[test]] path =
"tests/mod.rs"`) has its whole directory inside it, since `super` from below that directory names it
(the resolver reads a directory's `mod.rs` first); wherever these rules read what a
module passes on, or what it and the files below it hold, they read what a path through the module
finds there, as the resolver reads it for the paths the rule moves (written in the module of a `use`
or glob with no `pub` that came or went, unless an import with a `pub` written there reads it and
passes it on, `pub use super::q;` in a child for `use super::q;`, or a module that globs it from
inside passes it on by `pub`; anywhere for one with a `pub` of any form, for one so passed on and for
the other rules): the module's items, the names its module-level `use`s bind, what each of its globs brings in
from where it is written, and in turn the same of the modules such a glob may name, of a module such a
`use` binds (`pub use crate::z as zz;`, `use crate::zz;`, which a path through it walks on into) and of
the files below them; a `use` or glob with no `pub` gives them only to paths written inside its
module, as Rust keeps a private import there, so a `use` coming in `src/sync/mutex.rs` that binds
`crate::runtime::task` reads `task`'s `pub` imports alone and a path from outside a module never steps
on through its private module `use` (`super::q::zz::w` below a glob that brings `q` in names nothing),
and where only some of a rule's paths are written inside the module (those of a rule whose paths may
be written anywhere, or inside a module around it), the names the `use` or glob binds count and, in
place of a walk through what it binds or brings in, the files the module holds re-resolve whole
(`crate::p::m::q::zz::w()` in `src/p/q/r.rs` through `q`'s `use crate::zz;`, as `src/p/m.rs` gains
`pub use super::*;`), unless the walk reads every file it would go on to past the import for those
paths anyway (a test module's `use super::*;`), whose names it already gives; a glob of any
module brings in the modules it may see there (all of a module it is written inside, the part of
another that reaches the glob's module: `pub`, `pub(crate)` within its crate, `pub(super)` and `pub(in
path)` within the module they name), and when a glob comes or goes, `pub` or not, a path's head in
its module and below it, and a step through that module written inside it, may find another module
through it: what a path finds through the modules it brings in (what each module the glob may name
holds below it, in turn through the modules its `use`s bind and its own globs bring in), the names of
those modules (from inside a library's module, every module it holds by its file alone, `mod` line or
not, as the resolver reads it; a root of another target holds only those its `mod` lines declare) and
the namesakes of those names the module's other globs bring in, and those the other globs of a
module that sees what the glob brings in through a glob of its own bring in there (one whose glob
may name the module, from inside it, or from anywhere where what it sees passes on by `pub`, in
turn), or of a module that binds one of those modules by a `use` through the glob's module (`use
super::q;`, in turn through a module that passes it on), which two of one name leave to name
matching and a `use` takes ahead of a glob, are touched; for a private glob that no module
passes on by `pub` (none of those modules globs it by `pub`), a path's head or step finds the
modules it brings in only where it reads the glob's module, so what a path's head or step finds
through them re-resolves at its sites in the files that module holds alone (the edges to those
names, the unresolved references by their tails, the names a rename or a `let` written there takes
from them), and those files re-resolve whole where the lane can't read a module the glob may name,
while the names the glob brings in, those of its modules, and what a `use` or another glob written
in the module or below it gives whose walk reads them (its head one of them in a module that sees
them, or a step to one past a part that may name such a module; for a glob such as `pub use q::*;`
or a child's `use super::q::*;`, what each module it may name passes on and holds) are touched
everywhere, a superset of the files that module holds, where alone a lookup of a path's last segment
or of a `use`'s name reads its private glob; for any other glob
where the lane can't read a
module the glob may name (a glob path from
`std` or an outside crate, through a `#[path]` module, through a step that names no module of the
project, or whose head the module binds by such a `use`; no module the lane knows by the path's last
segment; a module whose braces don't close or a `use` of which doesn't read, or that declares a
`#[path]` module; a `use` it passes on that binds a module from outside the project), a path through
it may fall back to name matching for any name, and the files below the glob's module re-resolve
whole as well, beside what the rest of the walk, read on past that module, tells (a path or a glob written outside that module finds no item of the project that only a
glob or `use` of it leaving the project may bring in, and no path, wherever it is written, finds a
module past its head, or through another module's glob, that only such a one may hold, so those
files need no touch for a glob of `std` or an outside crate, or one through a step only they may
fill); a `pub` glob passes those
modules on to a path through its module from anywhere, so the names a path finds in them (the
items of their inline modules and what every Rust file below them passes on, through the `pub`
`use`s and globs of the modules it names, in turn) are touched too; when a module declared `pub`
comes or goes (a `mod` line turning `pub` or private, or its inline module), what its file
passes on and what the module and the files below it hold are touched, as when its declaration's reach
changes; a module that comes or goes in a
module with a glob (an inline module, a Rust file, a `pub` declaration, or a `mod` line in a
file with a glob) shadows, or no longer shadows, the module of its name the glob brings in,
so what a path finds in that one (the module each glob's module declares under the name, and
in turn the one its own globs and its `use`s of the name bring in) is touched, and so is what a
path finds in the namesakes the other globs bring in of a module that reaches it otherwise (one
whose glob may name the module it comes or goes in, from inside or outside, in turn one whose glob
may name such a one, or one whose `use` path ends in the name past a path that may name that
module, in turn through those that pass it on), which it shadows there or no longer does; with no other module of the name in the project
(a file, an inline module, a module a `use` renames to the name), none is read; where a crate's bare `use` paths start (its root in a Rust 2015 crate, the `use`'s
module from 2018 on) is its manifest's `edition`, or its workspace root's for one that inherits
it, and a manifest is a Rust control input, whose change re-resolves every Rust file (below);
a glob of `self`s and `super`s alone names the module that many
levels up from the one its `use` is written in, an inline module's parent being the module around
it; a name a `use` renames, or a local a `let` binds to an item's path, is touched with its
path's item, by this lane or by a node that came or went; the edges inside one unchanged Rust
file to a name this lane touches re-resolve at their sites, as the edges into other files do for
every touched name; and the unresolved module-path references (`crate::util::take`) whose tail
is a touched name re-resolve at their sites however many share the tail, and so do the edges a bare
name's module convention links to the file of a module of that name (`z()` to `src/z.rs`,
`src/z/mod.rs` or a project crate's root), from the unchanged Rust files, when the lane or the sync
touches the name; the `rust_modules_version` marker is
withdrawn and restored with the others, and a sync that finds it missing or at another version
re-resolves every Rust file and rebuilds the rows; the `Cargo.toml` files at or above a Rust file are no source files
(a `Cargo.toml` change is the control-input lane's, below);
a Spring config file (`application.yml`, `bootstrap-dev.properties`, …) that a sync of a
Spring project rebuilds or removes re-resolves every reference a key can bind (a Java or
Kotlin `references` whose name holds a `.` and no `::`, and each `…:prefix` one), the
unresolved ones by their whole names and the resolved ones at their sites, since a relaxed
spelling (`token-head` for `tokenHead`) or a second profile file's key moves a binding
without touching its name;
a Play routes reference `C.m` reads, in each file declaring a class `C`, the names and
languages of its methods and functions and the file's path, so a sync of an index that
recorded Play compares each changed file's classes and actions, in any language, before
the change and after it, and retries each `C.m` the change moves: the unresolved ones by
their whole names, past the 500 a tail retries, and the resolved ones at their sites, an
edge's target naming only the action; the `play_routes_version` marker is withdrawn and
restored with the others, and a sync that finds it missing re-resolves every Play routes
file;
a Laravel route's `Controller@action` and a resource route's controller wait under their
whole names, which no new symbol's name matches, and read `app/Http/Controllers/<path>.php`,
the PHP class names of the files whose path holds `Controllers` and those files' method
names, so a sync of an index that recorded Laravel compares each changed such file's class
and method names before the change and after it and retries the route references that
read a file that moved, the unresolved ones by their whole names and the resolved ones at
their sites; a Drupal routing file's handler reads the PHP classes of its name and their
files' methods, and `hook_X` the PHP functions of the hook files whose name ends with
`_X`, so a sync of an index that recorded Drupal compares each changed file's PHP class,
method and hook function names the same way, retries the handlers naming a class of a
file that moved and every `hook_X` a hook function that came or went answers, and
re-resolves at their sites the resolved `hook_X` references named like a node that came
or went (a definition outranks the implementation); the `laravel_routes_version` and
`drupal_refs_version` markers are withdrawn and restored with the others, and a sync
that finds one missing re-resolves every file holding a Laravel route's reference, or
every routing file and every file holding a `hook_X` reference;
a Rails route's `controller#action` waits under its whole name too, and reads
`app/controllers/<controller>_controller.rb`, the Ruby class names of every file and
those files' method and function names, so a sync of an index that recorded Rails
compares each changed file's Ruby class, method and function names before the change
and after it and retries the route references naming a class of a file that moved, or
naming that file as their `app/controllers/<controller>_controller.rb`, the unresolved
ones by their whole names and the resolved ones at their sites; the
`rails_routes_version` marker is withdrawn and restored with the others, and a sync
that finds it missing re-resolves every file holding a Rails route's reference;
a Vapor route's handler (`TodoController@index`, `@index`) waits under its whole name
too, and its choice reads the Swift methods and functions of its method's name, the
types around them and the first lines of both, which no name moves, so a sync of an
index that recorded Vapor reads each changed file's Swift method and function names
before the change and after it and retries the route handlers whose method is one of
them, the unresolved ones by their whole names and the resolved ones at their sites,
however many; the `vapor_routes_version` marker is withdrawn and restored with the
others, and a sync that finds it missing re-resolves every file holding a Swift route's
reference;
the Rust module rule's target is the file node of the root's `src/<name>.rs` or
`src/<name>/mod.rs`, or of a workspace crate's `src/lib.rs` or `src/main.rs`, which
no reference's name matches, so a sync of an index that recorded `rust` reads, for
each such file it added or removed, and for each it kept whose file node came or
went (a file over `indexing.max_file_size` is recorded without nodes), the names
the rule may answer with it (`<name>`
for a root module, every name and alias the workspace gives the member for a crate
root) and retries the references of those names, the unresolved ones by their whole
names and the resolved ones at their sites; the workspace's manifests are the Rust
control inputs (a change to one is the control-input lane's, below); the
`rust_crate_roots_version` marker is withdrawn and restored with the others, and a
sync that finds it missing re-resolves every Rust file;
an import names a file, a folder or a namespace rather than a symbol, so the parked
imports an added file, a kept file whose file node came or went across
`indexing.max_file_size`, or a changed file's namespace can satisfy (by the
file's name and stem, its folder's, or the namespace's whole name), and the
parked references written as a path (a Liquid `{% render 'price' %}` waits under
`price` for `snippets/price.liquid`), send their files
down the whole-file re-resolution lane, which rebuilds an unchanged file's
resolved edges and keeps what its extraction produced (`contains` edges and
same-file value references). The resolved imports and path references those
keys name are resolved again over the synced index, and one whose answer is
not the target its edge holds (an added `api.ts` ahead of the `api/index.ts`
that `./api` took) sends its file down that lane too, since the import's
bindings and the calls through them follow its answer. A C or C++ translation
unit's include walk takes each include's first indexed candidate and decides
by what it reads whether a call is a macro expansion, so when the index holds
a function-like macro, the files whose `#include` spells the name or stem of
a file the sync added, removed or carried across the size limit go down the
lane as well, with every file whose include spells one of those in turn. A
route's reference to the module it lazily loads (React Router's
`lazy-import:./pages/Team`, the `import:./pages/Team#TeamPage` a loader
picks, Vue Router's and Angular's `import:<path>#<export>`, each also behind
`layout:`) and a navigation call (`navigate('/login')`, `history.push`) name
no symbol a changed file declares, so they have lanes of their own, read once
the sync's files and framework nodes are written (W7-23). A parked module
reference goes back when its module path's stem is an import path key of a
module file the sync added, re-extracted or removed (a file of a language
with a module surface), or of a barrel forwarding one, found through the
module-surface rows, which record what each barrel forwards; a
resolved one when its module now resolves into those files. A `references`
reference naming a module-level constant or variable of its own file
(`const Docs = lazy(() => import('./pages/Docs'))`, rendered by a route's
`element` or a JSX tag), in a file holding a dynamic `import(…)`, goes back
when the files React's lookup reads through the value
(`FrameworkResolver::lazy_modules`: the module and each barrel on the way,
read after the change) include a changed file. The route nodes of the
navigation routers' languages are read before the sync's first mutation and
compared with those after its framework passes, by file and path: each
detected router that binds navigation (`FrameworkResolver::navigation`)
scopes a changed route to the calls of its app, Vue Router and Angular count
each route of a routes file the sync re-extracted or removed as changed
(their tables read a route's name or a redirect from the file's text), and
Angular adds the app of a rewritten file that only lazy-loads routes files;
the parked calls with the routers' method tails and the `navigates` edges
their resolvers drew, in that scope and claimed by the router, go back.
Angular and React Router read a destination through constants another file
holds, so their calls in the files whose references into a rewritten file
the sync refreshes go back too. Each goes back at its site, with no ceiling;
a file the sync re-extracted is left out, and a sync that re-resolves the
JavaScript family whole (a framework change, a JavaScript control-input
change, a module-surface bootstrap) runs none of these lanes. A reference
written through an import binding (`logger.info()` after `import { logger }
from './logging'`, `setTimeout(api.getUser)` after `import { api } from
'./api'`) reads the bound module's own text: which of its declarations the
binding names, the value's initializer or annotation and that file's import
of the class it names (#1292, upstream #2644), the binding an object
literal names (#1932), or a member of a namespace merged with the function
it names (upstream #3345). No edge into the module and no touched name reaches
it, so a sync that removes a module of a language with a module surface, or
a Python module, or re-extracts one whose binding facts moved, reads the
`imports` edges other files of those languages hold into it before its nodes
go, and sends the references each importer writes through a binding's local
name (`log.info()` after `import { logger as log }`, of any kind but an
import) back at their sites with the binding (W7-31). The facts are a
`binding_facts:` digest row per file (OD-B72): the import mappings
resolution extracts from the file's text, its module-level values with their
full lines, and each module-level declaration that shares its name with
another, in the store's order, then outside Python each `namespace` block at
the file's top level with the kind and name of each declaration written
directly in it. A missing row counts as moved, and a
re-extracted module whose facts did not move still counts when the
module-surface lane walked in the same sync, since that lane re-resolves no
re-extracted file and a barrel the module imports through may have moved.
The references are read from the importer's stored references while the
stored-references marker holds, and from its extraction otherwise, as the
dependent refresh reads them; a binding whose site holds no import reference
sends the importer whole. A module the module-surface lane re-resolves
whole, because a barrel it imports a class through moved, counts as
rewritten too. There is no ceiling, and an importer the sync re-extracts or
re-resolves whole is left out. A TS/JS typed receiver reads more of an edited
file: a local annotated as one of a type's properties (`ed:
Widget['inputEditor']`) reads the property's declaration in the file declaring
`Widget`, and a local typed through a namespace import (`cache:
lib.LRUCache`), an alias or a default import waits, while the module declares
no such class or method, under a method name many parked calls may share. No
row records either: a dependent TS/JS file one of whose references into an
edited file the sync refreshes at its site, on a line that writes an indexed
type (`Name['key']`, `Name<T>["key"]`), is re-resolved whole, and one whose
refreshed reference is on a line that writes a namespace import (`* as lib`),
an alias (`A as Named`, `default as X`) or a default import (`import T from`)
has its parked member calls retried at their sites, however many share a name.
The property's class may come through a barrel: when the module-surface lane
re-resolves a file whole (a barrel it imports through moved), the files with a
reference into it on a line that writes an indexed type go whole too. The
class such a call reaches past the file it imports may gain the method (a
supertype of the class the import binds, a class a barrel renames, a
property's class read through a namespace barrel), and the call holds no edge
into the edited file: when a re-extracted file's class gains a method (a
qualified name it did not declare), every parked call of the JavaScript family
whose method's name is one gained is retried at its site, however many share
the name. So is every call of the family through an imported value whose
declaration types it (`export const sys: ts.System`, `new System()`): while the
class lacks the method the call links the value itself (`resolvedBy`
`import`), an edge into the value's file rather than the class's. That costs
one scan of the parked names written with a `.` or `:`, then a row read and a
retry per parked reference whose name ends in a gained name, and one pass over
the `calls` edges import resolution made into constants and variables, with a
site read per edge and a retry per one whose reference ends in a gained name;
it runs only when a method was gained. The files these typed calls
send whole go whole after the class-head lane, which compares their supertype
edges at their refreshed sites, as for any site dependent (B-TS3). A sync that
fails after its first write
leaves the class-heads marker away, and its bootstrap re-resolves every file
of both languages once. Framework nodes (a React Router route) are made
by passes that run after a file's re-extraction, so comparing a
changed file's stored nodes with its re-extracted ones touches their names; when
that comparison is all that touched names in a sync, and once the passes have
run each compared file's nodes, compared again with its stored ones, touch
none, the sync retries no reference by name. A name touched any other way (by a
lane above, by a removed file), a framework node made or changed in a file the
sync did not compare, a cross-file route table that changed, or compared files
holding more stored nodes than the check keeps, leave the retry as it was. A
call through a class name (`User.create()`)
reads the supertypes each class head names, at most five levels up, which no
node records: every index and sync keeps a `class_heads:` row per file declaring
such a type, with what each declaration's own head writes, and a sync seeds the
types whose entries came, went or changed, re-resolves at their sites the edges
to methods named like those of a seed's old or new supertypes (five levels up),
and retries the calls parked through a seed or a type up to four levels below
it, however many there are. A Python head is read to the `)` that closes its
base list, past a PEP 695 type parameter list and without type arguments, so a
change on a wrapped list's second line seeds the class and a change of a type
argument alone does not. A TS/JS head is read from its keyword to its body,
past its type parameters, and a TS/JS call typed by a declaration below a seed
climbs that declaration's own `extends` and `implements` edges, so the calls
parked under the name of a TS/JS supertype's method, through any receiver, are
retried at their sites too, however many there are. A call on the caller's own
class or what it inherits (Java, Scala, Python, TS/JS) climbs the resolved edges
above its class, not the rows' names (`class_heads/walks.rs`): the lane reads
the supertype edges the change moves, as the sync will resolve them (a changed
file's types with their new references, an unchanged type whose edge led into a
changed file, or whose reference names a type that came, went or was renamed,
and the moved types of the dependents re-resolved whole or at sites that hold
a reference to a supertype, as a Python import whose module now re-exports
another class under that class's own name, a seed's namesakes among them), and
compares each with what it held before, in the order the walk reads them,
whenever a seed moved; a type whose targets keep their nodes and move their order
is a seed (two import aliases swapped in a changed file, or a barrel swapping
two names a whole dependent's head writes, leave its heads and the set of its
supertypes and reverse their order). What the changed files themselves move is
read once a sync, however many times the dependents are compared. The types whose
direct supertypes differ, and those below one along the stored edges and the
new ones (so a head naming its base through an import alias is reached), as
many edges as their own walk climbs levels (five for Python, whose walk also
reads whether the types at its last level have bases, four for the others),
have their walks read before and after. In each, the calls that may now answer otherwise are retried
at their sites, resolved or not, however many share a name: those named like a
member, of any kind, of a supertype in the part of the walk that differs
(between what both sides start and end with alike), or of any supertype when
its Python order is formed on one side only or its walk is cut at its budget on
one side only, and every Java or Scala call when the walk's stop moves (the
type gains its first resolved supertype or loses its last, or crosses the
budget). A file whose sites are more than half of its references is
re-resolved whole instead. A TS/JS, Java,
Scala or Python
type whose head reads the same is a seed as well when its `extends` or
`implements` references,
resolved again over the store the sync has written, lead to other nodes than its
edges did (an import naming another module, or one removed), or to the same nodes
in another order by site (two import aliases swapped, which a typed call and the
walks read in order), with the types
those edges led to and lead to among its supertypes: a type of a changed file,
or of an unchanged file the sync re-resolves whole, such as an importer of a
barrel whose re-exports moved, of a file that now answers its parked import, or
of a module that now comes ahead of its import's answer, or at sites that hold
such a reference (a Python import through a module whose re-exports moved).
A Python module that binds an import alias to another class instead (`from
pkg.y import Y as First` for `from pkg.x import X as First`, or two such aliases
swapped) leaves an importer the sync does not otherwise re-resolve with its own
`imports` and `extends` edges, and the walks below it, at the old class. The unchanged files are
compared once every lane has sent its files whole, before their edges are
refreshed, and again for the files the moved types' sites send whole, until none
joins; no lane sends a file whole after that point. The refresh itself still
re-resolves whole a file whose recorded site matches no stored reference, but
its `extends` target can move only with an import answer that moved, whose lane
sent the file whole before the comparison, or with a name the changed files'
rows and the moved types already retry. The edges into a changed file's
types, gone with its old nodes, count among what such an importer's edges led
to; while it resolves, a sync whose rows were current
as it started reads the heads of a file it neither rebuilds nor removes from
that file's row rather than its source; the `class_heads_version` marker is
withdrawn and restored with the others.

For Python, a class entry also records attributes assigned in the class body or
on `self` and `cls` and the identity of a directly bound function, when known.
A sync retries a changed attribute's call sites below the class, including
parked calls beyond the usual name-tail limit. It follows import aliases down
the class hierarchy. A change in a base's assignment, the import providing
its value, or the presence of that imported function can change a call in an
otherwise unchanged subclass. The resolver reads assignments in the class
and up to four levels of project bases.
For a single edit that adds or removes an opaque attribute assignment,
a sync can skip parked calls that provably have no target. This requires
current stored references, one class of that name, stable bases and imports,
and no same-named node, potential import alias, previous answer or known
function binding for the attribute anywhere in the project.

A Python call through a module-level
instance (`_svc.delete(obj)` after `_svc = SceneService()` in the same module)
reads the heads of its class and of the supertypes above it, the files that
bind the names those heads write, and each one's body, the method, an
attribute or a property of the name, which may change with no head changing: a
sync re-resolves, at their sites and however many there are, the calls through
the instances of a seed or a type below it, of every Python class a changed
file declares before or after the change, of each name a Python import
statement that came or went binds or re-exports, and of the classes below one
of these at most five levels down the rows' heads, each level read through the
names stored imports bind its classes to (`class Child(B)` after `from base
import Base as B`), each in the instance's own module. The
instances are found by the stored values of the modules' variables (`=
SceneService(…)`, or `= Svc(…)` where a stored import binds the class, or a
name it is imported as, as `Svc`), never by reading a file, and the calls among
the module's stored references, or the module whole while those do not stand
in for its extraction; the rows keep their format. Resolution also reads control files, which are no
source files: the JS/TS path-alias configs along their `extends` chains (the
root's, and those in each directory above a JavaScript-family file), the
workspace manifests and each folder a workspace glob's walk lists, the
`oh-package.json5` manifests the ohpm walk reads and those a member's `main`
is read from (once for each file, a missing one included), the `package.json`
and Deno manifests above each JavaScript-family file and the `package.json`
files framework detection reads, the `angular.json` and `nx.json` in each
directory above a JavaScript-family file (an Angular app's root is the
nearest one holding either), the C# project files
above each C# file, the `Cargo.toml` files above each Rust file, and the
`go.mod` files at the root and above each Go file; the root files Django,
Flask and FastAPI are detected by (`requirements.txt`, `setup.py`, `pyproject.toml`,
`Pipfile`, `manage.py`, `app.py`, `main.py` and `api.py`, indexed or not), and those
Spring and Play are (`pom.xml`, `build.gradle`, `build.gradle.kts`, `build.sbt`,
`conf/routes` and `conf/application.conf`, indexed or not), and those Laravel and
Drupal are (`artisan`, `app/Http/Kernel.php` and `composer.json`, indexed or not), and
those Rails is (`Gemfile`, `config/application.rb`,
`app/controllers/application_controller.rb` and `config/routes.rb`, indexed or not), and
those ASP.NET is (`Program.cs` and `Startup.cs`, indexed or not), and the one
Vapor is (`Package.swift`, indexed or not); and the
frameworks it detects. Each reader reports what it read or probed in the same
traversal, and every index and sync keeps a `control_inputs:` row per kind
(`js`, `csharp`, `rust`, `go`, `python`, `jvm`, `php`, `ruby`, `dotnet`, `swift`) holding each input's digest by path (the sha256 of
its text or, for the configs below, of what its readers read of it; of a listed
folder's names; `null` for a missing one, or for a
project path that could leave the root and that none of its readers reads; one outside
the project by the absolute path its reader used), and a `frameworks_detected`
row (the detected frameworks, sorted, and, when a framework runs only in its
own apps, a digest of where it runs). The `angular.json` and `nx.json` markers
and the `package.json` files framework detection reads are probed only where
`lexical_relative`, the rule their readers apply, keeps them; it also refuses a
first segment shaped like a Windows drive (`C:web`) on every host. The workspace
loader applies the same rule to its entries and to every folder it reads, so a
member's `package.json` is read, and given a digest, only where the rule keeps
it. Of the workspace loader's inputs, the `js` row holds, under
`workspace:members`, the digest of the member map it found (each member's name
and folder, and each entry an ohpm manifest names, in name order, as upstream's
`workspaceFingerprint` digests them, then, when the budget refused an ohpm
member's read, each refused name and its folder), and the digest of each file
that makes the map: the root's `package.json` and `pnpm-workspace.yaml`, each
ohpm manifest, and each member folder's own `package.json`, a refused ohpm
name's folder included. Each folder a glob's walk
lists, each manifest the loader looks for and finds no file at, and each other
manifest the walk probes in a folder that names no member, whatever name it
declares (such as a build's `{"type":"module"}` marker in `dist/esm`, or a copy
of the package's manifest in `dist`, whose name the member keeps), holds
`"trigger"`, which no sync compares: it only has the kind read again. Another
reader of the `js` kind that reads such a manifest keeps its own digest for it.
A folder or a manifest that comes into the walk and names no member so
re-resolves no file, and the sync still writes the row as a fresh index writes
it.
A `tsconfig.json`, a `jsconfig.json` or a config an `extends` chain reaches is
digested by what the alias loaders read of it, parsed as they parse it (comments
and trailing commas stripped, then JSON whose top level is an object): its
`extends` parents, `compilerOptions.baseUrl` and `compilerOptions.paths` (its
patterns in the order the config declares them, which decides between two of
one specificity), as `fields1:` and the sha256 of those values
(`alias_config_fields`). A `go.mod`
below the root is digested the same way by its module path, the one line the
module readers read (`go_module_path`). An edit that moves none of them, such as
a `strict` flag, a comment, a line-ending change or a requirement, moves no row:
nothing re-resolves and the synthesis stage does not run. The root `go.mod`
keeps its whole text's digest, since framework detection reads all of it
(GoFrame's requirement, Go's non-empty file), and so does a config the loaders
cannot parse (a byte-order mark, a missing brace), a file that is not UTF-8,
and a config another JavaScript reader records too (an `extends` that names a
`package.json`, also one the workspace walk probes as a trigger): any edit to one
of them counts. A digest without the prefix
is of the whole text, as engines before this one recorded every file's: a sync
counts one that still matches the file's text as unchanged and rewrites the
row in the new digests, also in a sync that writes no other row; once the text
moved, the input counts as changed, so the first such edit after an upgrade
re-resolves the kind once.
A sync re-reads a kind's inputs (a CLI sync always; a watcher's when a
path it was handed is a recorded input, a control file of the kind, or a folder
coming into a workspace glob's listing, or when a file of the kind came, went
or changed language), whole, with no size or time shortcut; a kind whose inputs
moved (its triggers aside) re-resolves every file of its languages whole (the `python`, `jvm`, `php`,
`ruby`, `dotnet` and `swift` kinds have none: a move, or a row missing from an older index, only has the sync detect
the frameworks again), and a framework that came
or went, or an app that moved onto or off a framework that runs only in its
apps, re-extracts every file, since framework nodes are made at extraction.
A sync about to re-extract every file for a framework change, or every Lua
and Luau file because the custom Lua loader names changed or the `lua_loaders`
row is missing, first removes the rows of those files that are gone from disk
or at a path where the scan admits no file, judged by a stat; when one went, it
reads the control inputs, the Dart pubspec manifests and the frameworks again
from the files left, and when that shows a framework change it judges every
other file the same way. The rows it records then describe the files it
leaves, as a fresh index's do, except for a file the stat still passes that the
re-extraction drops when it reads it (a `.ts` file that became an MPEG-TS
stream, say): what the sync read there stays in the rows until a later sync
reads those inputs again, as the CLI's full sync always does.
`codegraph sync` alone weighs a sync against a rebuild: when the files it
would extract again (the new and changed files its scan finds, every other Lua
and Luau file for new loader names, and, once a framework change shows after
the changed files are synced, every file not extracted yet) reach half the
files the index held when the sync opened it, rounded up and never fewer than
200, and the process may use more than one thread, its writer hands the
exclusive lease back (`Store::into_rebuild_authorization`) and the index is
rebuilt from source under that lease, as an outdated index is migrated. The
rebuild runs in a pool of at most four threads, which the batched resolution's
own thread joins too (`ReferenceResolver::with_resolution_pool`): resolving
the whole graph takes more memory the more threads it runs on. It publishes
`building` before it removes the database, so a rebuild that stops leaves the
index as a stopped `index --force` does. The watcher's, the daemon's and a
catch-up sync always go file by file
([CLI reference](cli.md#a-sync-that-would-extract-most-of-the-index-again)).
The `control_inputs_version` marker is withdrawn and restored with the others,
and `frameworks_version` only by a sync re-extracting for a framework change.
The watcher hands a control file's event to the sync, ignored or not, and an
event for a recorded input, reading the rows at start and after each of its
syncs; an input in a folder it does not watch (a config an `extends` chain
reaches in `node_modules`), or one another process's sync comes to record
before the watcher's next sync, sends no event that reaches a sync: the next
CLI sync, or a daemon's catch-up sync at start, compares it. An edited JavaScript-family module sends down the
same lane each importer whose statement of it holds a binding the import did not
resolve, parked or matched by its name (`W` of `import { Widget as W }` while
the module declares no `Widget`), read before the module's old nodes go: the
edit may give the module what the binding imports under another name, which no
name lookup finds. A dependent a sync refreshes keeps its nodes and has its
references read again: while the `resolved_refs_version` marker a full index
wrote holds for the current extraction inputs, the ones stored for it (the rows
resolution moved into `resolved_refs` and the ones still in `unresolved_refs`),
only at the sites it refreshes unless the file goes whole, and otherwise, and
always for `project.godot`, whose extraction reads other files, an in-memory
extraction, run in parallel across the dependents. Every dependent's new
resolution state is then written in one transaction. Each mutation holds the
store's `index.lock` writer authority, an exclusive lease, for as long as it
writes: briefly for a sync of a few files, and up to minutes for a sync of a
whole project or a rebuild. Readers use corroborated state and shared leases,
and a read command or `status` that cannot get its lease within 100 ms names
the writer from the state slots, a rebuild for `building` and a sync for
`current`
([CLI reference](cli.md#read-commands-and-status-while-another-process-writes-the-index)).
A lease's deadline bounds only the wait for another holder: every acquisition
checks and opens `index.lock`, then tries its kernel lock at least once, and
times out only when a try found the lock held and the deadline had passed. A
lock file that is slow to open, as on a slow network disk,
therefore never reads as another process writing the index, and a deadline
that passed before the call still gets its one try.
A separate persistent `writer.pid` file carries an OS kernel
exclusive lock for the lifetime of the ONE process allowed to run watcher/catch-up
services for that project. Its JSON (`pid`, mode, start time) is diagnostic only;
the kernel lock is authority and is released automatically on process exit.

The kernel lock sits on the file, not on the path, and a pull can replace or
remove `writer.pid` under a live writer. A writer's `WriterSlotKeeper` therefore
checks the path again (`WriterLockGuard::revalidate`): the daemon on every
lifecycle tick, a direct writer before each watcher sync and every 5 s
(`WRITER_SLOT_CHECK_INTERVAL`). The path still naming the held file is `Held`.
A regular file in its place that this process can lock is `Rebound`: the writer
moves its lock to that file and publishes `writer.json` again. A file another
process holds, a directory, or a file this process cannot take is `Lost`. A
missing path is `Missing` and is never created again, since `uninit --force`
and `rm -rf .codegraph` leave it missing on purpose; missing at every check for
the grace period (`GONE_GRACE`, 30 s) counts as lost. A writer that loses the
slot releases its lock. A daemon then drains and exits. A direct session cancels
its catch-up, stops its watcher, which asks its `writer_gate` before each sync,
and serves reads only. A guard removes `writer.json` on exit only while the
record there is its own.

Taking the slot repairs a `writer.pid` that is a link, a FIFO or a device: a
fresh `writer.pid.<pid>.<random>.tmp`, created with `create_new`, is renamed over
the entry itself, never through it, and on Unix the slot file is opened with
`O_NOFOLLOW`. Revalidation repairs such an entry the same way before it takes the
new file. Two writers that repair at once each rename their own file, and only
the one whose file the path names last passes the check after its lock, so the
project ends with one writer. A directory, which a rename cannot replace (on
Windows also a directory link or junction), stops the acquisition. Until the
next check after a replacement, two processes may each hold a lock; every sync
still takes the exclusive `index.lock` lease before it writes.

Default daemon mode multiplexes every MCP client onto the project's one writer.
On a cold start the foreground stdio session answers immediately without its own
background services while the detached daemon takes ownership. Once the
daemon's socket is up, the session retains a passive lease on it, the same
client connection an explicit `projectPath` service holds, so the daemon does
not idle-exit while the session lives. A lease belongs to the daemon whose hello
answered it, identified by the pid in that hello. A hello without a usable pid,
or on Linux one whose pid is not the listener's pid the kernel reports for the
connection, fails the attach as unproven before the client writes a byte. The
lease is live while that pid runs, the record still names it, and the database
file keeps the identity it had at the attach. If that lease stops being live
(the daemon died, was replaced, its record names another process, or the index
was re-created), the session starts or re-attaches a daemon with
exponential backoff, and never creates an index that is gone. A session that
meets a daemon of an older plain `X.Y.Z` release asks it to drain over the
project-bound control channel and starts one from its own install; a daemon of
any other version keeps the project. Each daemon also exits once its own
executable is replaced or removed. Explicit direct mode
(`CODEGRAPH_NO_DAEMON=1`) may own the writer instead; a second direct process fails
fast rather than alternating sync mutations. An unindexed explicit path remains
state-free: only `codegraph init` creates an index namespace, including the
detached one a stdio session starts for its launch folder when the user turned
on [automatic initialization](mcp.md#automatic-initialization-opt-in). That
`init` takes the same leases with a 5 s budget instead of 30 s and exits 75
when another process holds the namespace or creates its root or lock first, so
the session asks again on a later call instead of counting it as a failure.

Every daemon connection checks the operating-system user at the other end
before any byte moves, in `codegraph-daemon`'s `peer` module. A client checks
the listener: on Unix the effective uid of the peer credentials must equal its
own (Linux also reports the peer pid; macOS reports only the uid), and on
Windows the owner SID of the connected pipe must equal the user SID of the
client's token, whichever process serves the pipe. A daemon of v0.56.2 or
earlier creates its pipe with the default descriptor, so when it runs elevated
the pipe's owner is the Administrators group. Until that daemon exits, a session
counts its rendezvous as another user's, unproven as described below: the
session does not replace the daemon, removes nothing, and serves in-process. A
daemon checks each accepted client the same way, on Windows through the token of
the client's process, and closes a connection it cannot prove without sending
its hello; such a connection does not count as the daemon's first client.
Credentials that cannot be read count as unproven, the same as another user's.
On Unix the daemon sets its socket to mode `0600` right after binding it and
gives up that candidate when it cannot. On Windows it creates the pipe with a
security descriptor whose owner is the daemon's user and whose protected DACL
allows only that user. That DACL is what keeps other users away from a Windows
daemon. The daemon's check of a client's token is a second check, because the
client process id a pipe records names the process that opened the connection,
which need not be the one using it. The first pipe instance is
created exclusively (`FILE_FLAG_FIRST_PIPE_INSTANCE`), so a name another process
holds makes the daemon's bind fail instead of sharing the name. A Windows client
opens the pipe itself (`CreateFileW` with `SECURITY_SQOS_PRESENT |
SECURITY_IDENTIFICATION`) rather than through interprocess, whose open sets no
impersonation level. The listener's token for the client is therefore an
identification token: before the owner check runs, a listener that took the name
first can read which user connected but cannot act as that user, even with
`SeImpersonatePrivilege`. While every instance of the pipe is busy, the client
waits for a free one for at most 2 s in all, the same bound as on the hello
(`DAEMON_HELLO_TIMEOUT_MS`); interprocess's own open would wait without limit.
A rendezvous whose instances stay busy that long is unproven: whoever holds the
name lets no client in, so nobody can be asked which user it runs as.

The client reads the daemon's hello with bounds: at most `MAX_HELLO_LINE_BYTES`
(4096) bytes plus one, within `DAEMON_HELLO_TIMEOUT_MS` (2 s) in total, and one
byte at a time, so nothing after the line is consumed; a hello past either
bound fails the attach. The hello carries the
project's `projectIdentity`. A hello of the client's own version and protocol
attaches only when that identity equals the one the client computes for its
project; a hello of another version goes to the replacement rules above
unchanged. So does a hello of the client's own version and protocol without
`projectIdentity`: its daemon predates the field (v0.56.2 and earlier, or an
unreleased build that still reports their version) and counts as an older
release. Only a stdio session that finds such a daemon already running for the
project it resolved at startup replaces it; while a daemon of another build
keeps the project, an explicit `projectPath` call for that project fails
([`mcp.md`](mcp.md#daemon--live-watch)). A rendezvous that fails either check
is unproven. The client sends it
nothing more, never removes it or its record, and does not retry the attach. A
session then serves in-process: with the writer slot free it takes the slot and
runs the watcher and catch-up itself; with the slot taken, most likely by this
user's daemon, it serves reads only. A cold-start session's lease keeper tries
the slot at most three times on its backoff. A replacement keeps an unproven
daemon and sends it no drain request. See [`mcp.md`](mcp.md#daemon--live-watch).

Once the daemon's hello passed these checks, a proxy sends one line of its own
before any JSON-RPC, the client hello: `hostPid`, the process it serves, and
`startPath`, the absolute folder the session started in, which its default
project was resolved from. The daemon reads a first line of at most
`MAX_HELLO_LINE_BYTES` bytes that parses with a `hostPid` as the client hello
and hands any other first line on, intact, as the first JSON-RPC frame. So the
proxy sends `startPath` only when the path is UTF-8 and the whole line stays
within those 4096 bytes; otherwise it leaves the field out. The daemon takes
only an absolute path given as a string; a field of any other kind is no start
path, and the line is still the hello. It uses the start path for two things:
an answer to a call without `projectPath` says when its index belongs to
another git worktree than the one the session started in
([`mcp.md`](mcp.md#an-index-from-another-git-worktree)), and a relative
`projectPath` is read against it rather than against the daemon's own current
folder, the folder of whichever process started the daemon
([`mcp.md`](mcp.md#how-an-explicit-projectpath-resolves)). A daemon that
predates the field ignores it. A session whose proxy predates it, or left it
out, gets no such notice, and its relative `projectPath` is used only when it
names an index root.

A daemon publishes its rendezvous record, `daemon.pid`, by writing a regular
file and renaming it into place, so only a regular file there is a record. Every
read goes through one classifier in `codegraph-daemon`'s `lock` module. A link
(dangling or not), a FIFO, a device, a socket, a directory, or a regular file
larger than `STATE_READ_LIMIT`, not UTF-8, or not a record is no daemon's
record: it is never decoded, followed or judged live. Clearing a stale record
removes that entry itself, never what a link names; a directory stays. A start
that clears a stale record and claims again does so at most three times, then
fails naming `daemon.pid`. The `socketPath` of a record is used only when it is
byte for byte one of the rendezvous candidates the reader computes for the
project itself (on Windows, the project's pipe name); otherwise the reader uses
the project's default rendezvous. A client whose `TMPDIR` differs from the
daemon's therefore does not attach to a daemon bound on the temp-dir candidate
and serves the session directly.

A live pid in a record proves nothing once the OS has given that number to
another program, so who owns a project's rendezvous is judged in one place,
`daemon_owner` in `codegraph-daemon`'s `lock` module. A session deciding whether
to attach or start a daemon, a start that lost the claim, the heal, `unlock` and
`status` all use it. It reads the record, then asks the project's rendezvous
candidates for a hello, first the one a client of the record connects to, over a
connection that proves the listener's user; each candidate gets at most 500 ms,
and all of them 2 s. A daemon of this project that answers makes the owner
`Live`, whatever pid or socket the record names, and a session attaches at the
candidate it answered at; a process not proven to be one at that
first candidate makes it `Unproven`. When no daemon answers, the record decides.
No record is `Absent`, and a dead pid or an entry that is no record is `Stale`.
For a live pid, a held writer slot is `Busy` (a daemon still starting, or a
direct session), a record published in the last 10 s (or up to 1 s ahead of the
clock) is `Starting`, and otherwise the OS says what the process runs. Another
program makes the record `Stale`, and so does a CodeGraph server that started
more than 2 s after the record was published: a daemon publishes its record after
it starts, so that process was only given the dead daemon's pid. A live daemon
holds its writer slot and is `Busy` before its start is compared, so a wall clock
set forward since it started cannot make its record stale. Any other CodeGraph
server, or a process the OS says nothing about, is `Unresponsive`: its record
stays, and the refusal names the
pid, what it runs, and how to clear it. A daemon starts only over `Stale` or `Absent`, and a stale
record is removed only while the entry still holds the bytes that were judged.
`status` reports a running daemon only for `Live`.

`process_identity` asks the OS, within 2 s per lookup. Linux and Android read
the `exe` link, `cmdline` and `stat` of `/proc/<pid>` through one handle on the
directory, so every read describes the same process, and the running boot's
`boot_id`, which with the start tick in `stat` places the process's start on the
boot clock; other Unix systems run
`ps -ww -o lstart= -o command= -p <pid>`; Windows reads the image path and the
creation time, and no command line, and a process that has exited counts as
gone though its pid still opens. A process runs a CodeGraph server when its
executable's file name starts with `codegraph`, ASCII case ignored, and its
arguments, where the OS gives them, hold `serve` and the role's flag (`--mcp`
for a daemon, `--http` for an HTTP server). When the executable cannot be read,
as for another user's process on Linux, the program the arguments name
decides. A lookup that says nothing is `Unknown`, which is never evidence, and
this process is never another process. `codegraph http stop` uses the same
lookup: it signals a registered pid only when the process runs a CodeGraph HTTP
server that started when the entry says. A Linux entry records its server's boot
and start tick, and both must match, so setting the wall clock, which moves the
start times Linux derives from the boot time, changes nothing. Elsewhere, and for
an entry without them, the process must have started no more than 2 s after the
entry was written, where the OS gives a start time
([`cli.md`](cli.md#codegraph-http--list-and-stop-detached-http-mcp-servers)).

Socket removal follows one rule. A daemon removes the socket it bound itself
when it exits. Any other cleanup removes the entry at a socket path only after
proving that nothing listens there, in two steps. First, holding no claim on
the project's record, it confirms the socket dead: the entry is itself a socket
(not a link to one), keeps its device and inode, and refuses a non-blocking
connect at every probe of a window. On Linux and Android the window is one
probe, because a live listener there never refuses a connect; one whose accept
backlog is full makes the connect wait. On other Unix systems such a listener
refuses the connect too (measured on macOS), so the window is five probes
250 ms apart, about one second. Second, holding the claim, it removes the entry
only when it is still that socket and refuses one more connect. Any other
connect result, including success, a connect that would wait or a permission
error, leaves the entry. No window runs while any claim is held, so a start
never waits on one: a start that meets a heal's claim reports `daemon already
running for this project (pid N)` at once. On Windows no cleanup removes a
rendezvous; a named pipe goes with its owner. A daemon that finds the writer
lock held never bound a socket, so it withdraws only its own record. When it
binds, a daemon removes a link, a regular file or another non-socket entry at
a candidate path, skips a directory, and removes a socket only when it
confirmed that socket dead before its claim. A start confirms the candidates
only while no live pid owns the record, and keeps what it confirmed across its
claims, so a crashed daemon's socket costs one window. Any other socket at a
candidate stops the start with
`a codegraph daemon is already listening at <path>; not replacing it`, after the
new daemon withdraws its own record, so one project never has two daemons.

Outside Linux and Android one case is still taken for dead: a listener that
accepts nothing for a whole window while its backlog stays full, because a
process of this user fills it on purpose or a daemon's accept loop stalls that
long. Such a socket refuses every new client in the same way, so it gives no
new connection either way. Sessions already connected keep working until the
daemon leaves: it exits once its socket has stayed missing for the grace period,
or at once when another socket takes the path, as the self-check below says.

A live daemon checks itself on every lifecycle tick (250 ms), right after its
writer slot, in `codegraph-daemon`'s `self_check` module. The project directory
and the index directory must still be directories, looked at without following
a link, and its record must be in place; on Unix its socket path must still
name the socket it bound, compared by device and inode with what it saw right
after the bind. A failure to look, other than a missing path, counts as
present. Once one of them has stayed gone for the grace period (`GONE_GRACE`,
30 s), the daemon drains and exits; state that comes back sooner, as a network
share that dropped out for a moment does, keeps it running. A socket path that
names another entry ends the daemon at once, since no client reaches it, and
the entry is left alone. On its way out, a daemon whose socket path no longer
names its socket removes only its own record, and its listener does not remove
the path as it drops.

The record is checked on the same tick. The daemon publishes its own record
again at once when the record is missing, is not a record, or names a dead pid,
so a missing record counts as gone only while it cannot be published: under an
uninit tombstone in the index root, or when the write fails. It leaves alone a
record that names itself, an empty one (a record being published) and an
unreadable one. A record that names another live process is judged as
`daemon_owner` judges one, with the daemon's own socket not asked and a hello
naming the daemon itself not counted, on a blocking thread, one judgement at a
time and at most every 2 s. When another daemon of the project answers, this one
drains and exits. Otherwise it publishes its own record again, and only while
the judged record is still in place. So when a live daemon's record is replaced,
by one that names a dead pid or another program, its socket is not removed: it
keeps accepting connections, its watcher keeps syncing, and the record names it
again within a tick, or after one judgement for a live pid. A heal clears only
the replaced record. A daemon started meanwhile either attaches to the running
one and exits with `daemon already running`, or meets the writer lock, withdraws
its own record and exits; neither touches the socket.

A daemon killed with a database connection open can leave `-wal` and `-shm`
behind, and the strict read gate refuses an index with them. A starting daemon,
`sync` and `index` fold such a log back into the database first, but only once
nothing of the project is left running (`previous_daemon_owner_may_be_live` in
the CLI). No process may hold the writer slot: `writer.pid` is missing, or its
lock is free when taken for a moment; any other entry there counts as held.
Nothing may listen at any of the project's rendezvous candidates: on Unix each
is missing, is neither a socket nor a link, or refuses a non-blocking connect
(made through a link, as a client's is), while a connect that goes through
counts whoever accepts it, and so does one that would wait; on Windows no pipe
of the project's name exists. And the record must be missing, or `daemon_owner`
must find it stale by its pid, dead, running another program, or a CodeGraph
server that started after the record; an entry that
is no record keeps the recovery off, and a daemon start removes it as stale and
runs the check again. The fold then runs under a bounded exclusive lease, on a
connection that first proves it is the only one with the database open. After
that connection has opened the WAL in normal locking mode, it sets
`busy_timeout(0)` and `locking_mode=EXCLUSIVE` and runs the empty transaction
`BEGIN IMMEDIATE; COMMIT`, which in WAL mode takes the main file's exclusive
lock and keeps it until the connection closes. Any connection that has read the
database keeps a shared lock on that file until it closes, so the step fails
while one is open, and the recovery then closes its connection without
migrating, checkpointing or removing anything.
Once the proof holds, the log is checkpointed with `TRUNCATE` and the connection
closes; SQLite removes `-wal` and `-shm` in that close. Nothing is removed by
path, and a sidecar still there afterwards is reported as not recovered. A
connection that has only opened the database holds no lock and has no log state
to lose, so it does not stop the recovery. Outside Linux and Android a listener
whose accept backlog is full refuses a connect too, so the candidate check
counts it as nobody; a daemon holds its writer slot for as long as it runs, and
that and the exclusive lock still stop the recovery.

A running daemon makes the same recovery for its own project when the read gate
refuses one of its MCP reads for a sidecar. Sidecars no connection holds can
appear while it runs: a read-only connection of another SQLite client (a
`sqlite3` shell, a script, a database browser) that reads the index and closes
last always leaves `-wal` and `-shm`, and two connections that close at the same
moment can each leave them to the other. Until the daemon's next sync, every
read would be refused. The daemon skips the owner check, since it is that
owner, and relies on what makes the recovery safe in the first place: the
bounded exclusive lease, which no other request, sync or writer of the project
holds meanwhile, and the proof that no other connection has the database open.
Sidecars that a connection still holds are left alone, and the read is refused
as before. The attempt stops waiting 500 ms after it starts, for the lease and
for SQLite's locks alike: while its connection is configured, it waits for a
lock another connection holds only until then, and a lock still held at that
point, such as the one a connection in SQLite's exclusive locking mode keeps,
means that connection has the database open, so nothing is changed. (The
recovery before a daemon starts, `sync` and `index` waits SQLite's ordinary five
seconds there.) Once it holds the lease, the attempt looks for the sidecars
again, and so does one whose wait for the lease ran out: when another read's
attempt has folded them meanwhile, it opens nothing. Each refused read makes
one attempt at most; when it folded the log, or found the sidecars gone, the
project is opened again and the unchanged read gate decides once more, otherwise
the read gets the first refusal, word for word. A refused read waits for another
read's fold only until its own 500 ms bound: when a fold takes longer than that,
as one can on a large index, the reads refused alongside the one that folds
still get the sidecar refusal. A read that arrives once the fold has begun waits
for the index lease, as it would during a sync, and is answered once the fold is
done, as are the reads after it. A fold is logged at `info` in
`.codegraph/daemon.log`. Only the daemon's own sessions fold, and only for the
daemon's project: a read of another project through an explicit `projectPath`,
direct sessions, the HTTP server, CLI read commands and `status` stay read-only
and keep refusing until the daemon answers one of its reads or a sync runs.

Streamable HTTP is different: a server is keyed by bind address and can be pinned
to one project or globally accept explicit per-call projects. Detached HTTP and
foreground stdio processes use global observability registries. Those registries
do not replace project authorization or database leases.

Operational details and environment variables are in [`cli.md`](cli.md) and
[`mcp.md`](mcp.md).

## Determinism boundary

The durable compatibility boundary is the canonical graph, not SQLite file bytes
or process scheduling. Tests lock:

- node ID inputs and file-node IDs;
- canonical nodes, edges, unresolved references, files, and schema;
- incremental/full-index convergence;
- deterministic candidate and output ordering;
- structural MCP compatibility; and
- installer/release asset contracts.

See [`equivalence.md`](equivalence.md). Performance evidence is a separate
measurement discipline described in [`benchmark.md`](benchmark.md).
