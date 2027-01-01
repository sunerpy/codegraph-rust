# SQLite and FTS5 data model

This is the AS-BUILT storage contract owned by `codegraph-store`.

- Current schema version: **10**
- Base DDL: `crates/codegraph-store/src/schema.rs`
- Ordered migrations: `crates/codegraph-store/src/migrations.rs`
- Connection and lease policy: `crates/codegraph-store/src/connection.rs`
- Canonical schema oracle: `reference/golden/*/schema.sql` and
  `crates/codegraph-store/tests/schema_parity.rs`

`scripts/docs-check.py` derives the version from source and checks this document,
so version prose cannot silently drift.

## Initialization and migration

A new database is configured before its first page is written, then receives the
complete base schema. The base DDL inserts schema row `1`; initialization also
records the current version with description `Initial schema includes all
migrations`. Existing databases run every missing migration in ascending order,
each in its own transaction, when a write-capable connection opens a current
index (a sync, a mutation, a stale-sidecar recovery), under its exclusive lease
and before its first write; a full rebuild starts a new database at the current
schema instead. Each migration's transaction takes SQLite's write lock as it
begins (`BEGIN IMMEDIATE`) and reads the recorded version again while it holds
the lock. A migration that a writer outside the lease protocol committed in the
meantime is skipped and the later ones still run, and a version newer than this
binary's found there is refused, as it is on open. A read-only open never
migrates, and nothing it runs reads `resolved_refs`.

Migrations that add a column first inspect `PRAGMA table_info`. This makes replay
safe when a newer base schema already contains the column while still failing
loudly if the table itself is absent.

| Version | Change                                                                       |
| ------: | ---------------------------------------------------------------------------- |
|       1 | Core nodes, edges, files, unresolved references, FTS5, triggers, and indexes |
|       2 | `project_metadata`; unresolved-ref file/language context; edge provenance    |
|       3 | `idx_nodes_lower_name` expression index                                      |
|       4 | Drop redundant single-column edge source/target indexes                      |
|       5 | `nodes.return_type` for receiver-type inference                              |
|       6 | `unresolved_refs.reference_subkind` for structural/framework evidence        |
|       7 | Deduplicate edges and add their unique semantic identity index               |
|       8 | `files.generated` plus the partial generated-file index                      |
|       9 | `synthesis_inputs` plus the partial synthesized-edge site index              |
|      10 | `resolved_refs`, the references resolution took out of `unresolved_refs`     |

Schema version and extraction version are independent. A DDL change needs a
schema migration; a change in graph meaning may need an extraction-version move
even when DDL is unchanged.

A database whose `schema_versions` records a version above this binary's was
written by a newer codegraph, and this binary neither reads, writes nor replaces
it. Reads, `status`, a sync, an MCP session, a daemon, `init` and `index --force`
refuse it before they change a byte, and a sync and a starting daemon refuse it
before they run git or scan the project, even where the index is outdated or
its database [replaced](#database-binding), which they would otherwise
rebuild. The check sees what the database's next
opener would see, including a version that is only in an un-checkpointed
write-ahead log: where a log may exist, the main file and the log's committed
frames are read into memory and checked there, as SQLite's recovery would apply
them, so no `-wal` or `-shm` is created or folded. A sync whose `-wal` is
missing or is an empty regular file reads the version through its read-only
open of the main file ([Connection policy](#connection-policy)). A `-wal` that
is a FIFO, a socket or a folder is not read, so the version cannot be read
either. A `-wal` that is a link is followed and the log it leads to is read,
but SQLite's writable open then refuses the link, so that sync fails too. A
database whose version cannot be read is refused as well. A
rebuild still replaces a file that is not a SQLite database at all.
`uninit --force` skips the schema check and removes such an index from the
states it accepts (current, replaced, building, outdated, uninitialized).

## Application tables

### `schema_versions`

| Column        | Type                | Contract               |
| ------------- | ------------------- | ---------------------- |
| `version`     | INTEGER primary key | applied schema version |
| `applied_at`  | INTEGER not null    | epoch milliseconds     |
| `description` | TEXT nullable       | migration description  |

### `nodes`

| Column                                                | Type              | Contract                                     |
| ----------------------------------------------------- | ----------------- | -------------------------------------------- |
| `id`                                                  | TEXT primary key  | stable node ID                               |
| `kind`                                                | TEXT not null     | serialized `NodeKind`                        |
| `name`                                                | TEXT not null     | display/local name                           |
| `qualified_name`                                      | TEXT not null     | language/container-qualified name            |
| `file_path`                                           | TEXT not null     | stored-form project-relative path            |
| `language`                                            | TEXT not null     | serialized `Language`                        |
| `start_line`, `end_line`                              | INTEGER not null  | 1-based source lines                         |
| `start_column`, `end_column`                          | INTEGER not null  | extractor columns                            |
| `docstring`                                           | TEXT nullable     | documentation text                           |
| `signature`                                           | TEXT nullable     | callable/declaration signature               |
| `visibility`                                          | TEXT nullable     | language visibility                          |
| `is_exported`, `is_async`, `is_static`, `is_abstract` | INTEGER default 0 | boolean flags                                |
| `decorators`, `type_parameters`                       | TEXT nullable     | JSON arrays                                  |
| `return_type`                                         | TEXT nullable     | normalized result type (migration 5)         |
| `updated_at`                                          | INTEGER not null  | epoch milliseconds; canonicalizer removes it |

The ordinary symbol ID formula is documented in
[`equivalence.md`](equivalence.md). Framework-created nodes with an explicitly
documented compatibility ID are the exception, not a second general formula.
The React Native, Expo modules and Fabric bridges' nodes take upstream's ids
(W7-21): an Objective-C method a module exports to JavaScript
`rn-export:{file}:{module}.{jsName}`, an Expo module's function, property or
constant `expo-module:{file}:{module}:{name}:{line}`, a view component
`fabric-component:{file}:{name}:{line}` and a prop of it
`fabric-prop:{file}:{prop}:{line}`.

### `edges`

| Column             | Type                              | Contract                                       |
| ------------------ | --------------------------------- | ---------------------------------------------- |
| `id`               | INTEGER primary key autoincrement | row identity; not semantic                     |
| `source`, `target` | TEXT not null                     | foreign keys to `nodes(id)`, cascade on delete |
| `kind`             | TEXT not null                     | serialized `EdgeKind`                          |
| `metadata`         | TEXT nullable                     | JSON object                                    |
| `line`, `col`      | INTEGER nullable                  | source location when known                     |
| `provenance`       | TEXT nullable default NULL        | resolution/synthesis provenance                |

A synthesized edge, one the resolver infers rather than reads from a call site
(dynamic dispatch, callbacks, cross-tier channels), carries
`provenance = 'heuristic'` and a `metadata` object with `synthesizedBy` (the pass
that made it) and, when the wiring happens elsewhere, `registeredAt`
(`path:line` of the registration). Consumers such as the type hierarchy and the
named-symbol flow recognize synthesized edges by that provenance value. The
one exception is `go-method-contains`: its `contains` edge from a Go type to a
method of its package declared outside the type's file has no provenance, as
a parsed `contains` edge has, and only its `synthesizedBy` marks it. Only the
synthesis stage writes them: it replaces the edges whose metadata names
`synthesizedBy` in one transaction, keeping the row and id of each one it
makes again unchanged, and a sync's reference-site queries and
deletions leave such edges alone, so the rest of the graph is what a fresh index
resolves before any synthesized edge exists.

A link pass's `navigates` edge (W7-18a: `next-link`, `react-router-link`,
`tanstack-link`, `vue-router-link`, `sveltekit-link`, `expo-router-return`)
carries `href`, the destination as the arm that named the route writes it (a
template's hole `${…}`), `navMethod` (`link`, `a`, `navigate` or `redirect`,
and for `expo-router-return` the navigation call's own method: `push`,
`replace`, `navigate` or `dismissTo`) and `registeredAt`, the `path:line` of
the link or, for `expo-router-return`, of the navigation call. A Vue link to
a route by its name carries `by: "name"`, the name as its `href`. Its `line`
is the link's; an `expo-router-return` edge goes from the helper and its
`line` and `col` are the literal's in the helper's body, `col` in UTF-16 code
units, while the other link edges have no column.

The SvelteKit passes' `calls` edges (W7-18b) have no column. A
`sveltekit-load` edge goes from a `+page` or `+layout` component to a hook of
its loader at the component's `line`, with `via`, the hook's name, and
`registeredAt`, the hook's `path:line`; a `sveltekit-page` edge goes from a
page route to its own file's component at the component's `line`, with
`registeredAt`, the file's path.

The Vue template pass's `calls` edges (W7-18c) go from a `.vue` file's
component, at its `line`, with no column: a `jsx-render` edge to what a tag
renders, with `via`, the tag as written (`el-button`, `MediaCard`), and a
`vue-handler` edge to a handler, with `event`, the event it is bound to
(`click`), and, for a member a composable returns, `via`, the composable's
name.

The Angular template pass's edges (W7-18d) go from a component's class with
no column, at the tag's line in an inline template and at the class's for a
template file, and carry `registeredAt`, the `path:line` the template, or
for a `routerLink:` field the class, writes it at: an `angular-template`
`calls` edge to a child component, with `via`, the tag; an `angular-event`
`calls` edge to a method, with `via`, the event (`(click)`), and `trigger`,
`{"kind": "prop", "name": "(click)", "of": "button"}` with the element the
binding is written on; an `angular-binding` `calls` or `references` edge to
a member, with `via`, the binding as written (`[name]`, <span v-pre>`{{ }}`</span>, `*ngIf`,
`@if`, `@let`) and `fnRef: true` for a function handed over; and an
`angular-router-link` `navigates` edge to a route, with `href`, `navMethod`
`routerLink` and, for a template's link, `template: true`.

The tier passes' `calls` edges (W7-20) carry the call's `line` and `col`,
`col` in UTF-16 code units, `channel`, the wire crossed, and `callee`, the
call as written without white space or a trailing type argument. An
`http-client` edge goes from the function making a client call to the route
its path reaches, with `channel` `http`, `tier` `client→server`, `method`,
`href`, the path joined to its client's base URL (a hole as `${…}`), and
`registeredAt`, the route's `path:line`. A `queue-job` edge goes from the
function adding a job to a consumer, with `channel` `queue`, `event`, the
job's name, `queue` when the producer or the consumer names one, and
`registeredAt`, the `path:line` of the consumer's registration. An
`event-bus` edge goes from the function emitting an event to a handler, with
`channel` `event` for a bus and `socket` for a socket, `event`, a socket's
`tier` (`client→server` or `server→client`), and `registeredAt`, the
handler's registration. A `test-request` edge goes from a test method, or a
Pest file's file node, to the route its request names, with `channel`
`http`, `method`, `href` and `registeredAt`, and no `tier`; the viewer leaves
these out of a node's fan-in.

An edge a framework resolver made (`resolvedBy: "framework"`) names that
resolver in `metadata.framework` (`react`, `vue`, `nuxt`, `nestjs`, `godot`, `tauri`),
as a synthesized edge names its pass. When one reference reaches several
targets, only the edge to the first carries it; the others carry the metadata
the resolver gave each.

A value reference is a `references` edge the extractor emits from a symbol to a
constant or variable of the same file that the symbol reads (upstream #895,
#897), so `impact` on a shared value reaches its readers. It carries `metadata`
`{"valueRef": true}` and no location. Only a constant or variable declared at
file, class, module, struct or enum scope with a distinctive name (three or more
characters, one of them an uppercase letter or `_`) is a target, and none whose
name the file binds again in an inner scope. In Java, a constant's name read
through a qualifier (`Other.PARSER`) counts only when the qualifier is `this`
or the name of the type that declares the constant (upstream #3189); a bare
read counts as in every language. Generated files have none. The
languages are TypeScript, JavaScript, TSX, ArkTS, Go, Python, PHP, Scala, Rust,
Ruby, C, Pascal (whose targets are its `const`s only), Java, C#, Kotlin, Swift
and Dart, and the scripts of Vue, Svelte and Astro components through the
extractor they delegate to.

An edge's semantic identity is:

```text
(source, target, kind, IFNULL(line, -1), IFNULL(col, -1))
```

`idx_edges_identity` is unique on that tuple. `INSERT OR IGNORE` therefore
removes repeat-pass duplicates, including coordinate-less edges.

### `files`

| Column                      | Type                       | Contract                                        |
| --------------------------- | -------------------------- | ----------------------------------------------- |
| `path`                      | TEXT primary key           | stored-form project-relative path               |
| `content_hash`              | TEXT not null              | full SHA-256 content digest                     |
| `language`                  | TEXT not null              | serialized language ID                          |
| `size`                      | INTEGER not null           | bytes                                           |
| `modified_at`, `indexed_at` | INTEGER not null           | epoch milliseconds                              |
| `node_count`                | INTEGER default 0          | extracted nodes for the file                    |
| `errors`                    | TEXT nullable              | JSON array of extraction errors                 |
| `generated`                 | INTEGER not null default 0 | path/header generated-file signal (migration 8) |

`files.path` and `nodes.file_path` hold a path in **stored form**: the segments
of a project-relative path joined by `/`, each a stored name. A stored name is
valid Unicode, is not empty, `.` or `..`, and contains no `/`, NUL or backslash,
and on Windows no `:`. A stored-form path is never absolute, never has a leading
`./`, an empty segment or a `..` segment, and so never leaves the project root
lexically. Indexing skips a file or directory whose name is not a stored name
instead of translating it, and readers treat a row that is not in stored form as
unreadable ([`architecture.md`](architecture.md#discovery-and-extraction)).

A file that is there but that the index could not read gets a row with a fixed
stamp that no file on disk has: `size` `-1`, meaning its content is unknown,
`modified_at` `0`, an empty `content_hash`, and the `language` and `generated`
flag its path alone gives. Its `node_count` is `0` and `errors` holds the one
error `read failed: <kind>`, where `<kind>` is the name Rust gives the error's
`std::io::ErrorKind`, such as `PermissionDenied`. A failure Rust names no kind
for, such as an I/O error (`EIO`) on Linux, is `Uncategorized` followed by the
operating system's error code, such as `Uncategorized (os error 5)`. On Windows
a sharing violation and a lock violation are `SharingViolation` and
`LockViolation`, names CodeGraph gives them itself. The file has no nodes, and
no lane in `project_metadata` keeps a row for it. A full index, a migration rebuild
and a sync write the same row for the same failure. The stamp never matches, so
every sync reads the file again: once the read succeeds the row is replaced
like any changed file's, and while it fails the same way the sync keeps the row.
A path that names no regular file any more gets no row, as a deleted file gets
none ([`cli.md`](cli.md#source-files-the-index-cannot-read)).

Migration 8 deliberately does not read source to backfill `generated`; older rows
remain zero until re-extraction. Readers combine the stored flag with compatible
path classification where required.

### `unresolved_refs`

| Column                             | Type                              | Contract                                      |
| ---------------------------------- | --------------------------------- | --------------------------------------------- |
| `id`                               | INTEGER primary key autoincrement | row identity                                  |
| `from_node_id`                     | TEXT not null                     | foreign key to source node, cascade on delete |
| `reference_name`, `reference_kind` | TEXT not null                     | unresolved target evidence                    |
| `line`, `col`                      | INTEGER not null                  | reference location                            |
| `candidates`                       | TEXT nullable                     | JSON array                                    |
| `file_path`                        | TEXT not null default `''`        | source file context (migration 2)             |
| `language`                         | TEXT not null default `unknown`   | source language (migration 2)                 |
| `reference_subkind`                | TEXT nullable                     | structural/framework label (migration 6)      |

### `resolved_refs`

The columns of `unresolved_refs`, with `id` the row's id there (an INTEGER
primary key, not autoincrement), `from_node_id` cascading with its node.

Resolution moves each reference it takes out of `unresolved_refs` (the ones it
resolves and the C++ internal-constructor references it accounts for) into this
table, the whole row in the same transaction; an id listed twice moves once.
Re-extracting a file deletes its rows from both tables, replacing a dependent's
resolution state deletes them at the replaced sites or for the whole file, and
a deleted source node cascades. So a file's rows in the two tables are every
reference of its last extraction, the multiset at each site unchanged, which
the `resolved_refs_version` marker below vouches for. Migration 10 creates the
table empty and writes no marker.

### `synthesis_inputs`

| Column      | Type             | Contract                                                      |
| ----------- | ---------------- | ------------------------------------------------------------- |
| `file_path` | TEXT primary key | a file that fed a synthesis pass; cascades with `files(path)` |

Migration 9 creates it for upstream's per-file recompute gate. This engine
never writes the table, which stays empty: what each synthesis step read,
the files the index does not hold included, is recorded in `project_metadata`
instead (`synthesis_pass:{pass}` and `synthesis_unindexed_inputs`, below), and
a sync decides step by step from those.

### `project_metadata`

| Column       | Type             | Contract           |
| ------------ | ---------------- | ------------------ |
| `key`        | TEXT primary key | metadata name      |
| `value`      | TEXT not null    | serialized value   |
| `updated_at` | INTEGER not null | epoch milliseconds |

`indexed_with_extraction_version` is the extraction stamp: the extraction
version that built the database. A `current` namespace is served only when it
equals this binary's. `namespace_binding` is the database's binding, 32
lowercase hex digits, which its `current` state slot names as
`databaseBinding` ([Database binding](#database-binding)). A full index writes
both before the checkpoint that carries them into the main database file; the
first sync of an index whose state slot names no binding writes a new
`namespace_binding`. The binding is random, so two indexes of the same source
differ in this row. Neither is a canonical surface.

Module-surface rows record what other files' resolution reads from a
JavaScript-family module's own text, which no node records: its re-exports and
export aliases, the CommonJS default, whether it has an `export default`
statement and what each one declares or names, each of its own exports that leads to an import (the binding it
names, the constants that binding holds in turn, the import's specifier and
imported name, as React reads them for a tag imported from the module), each
namespace import an export clause hands on (`import * as z from './x'; export
{ z }`, which an importer of `z` reads as that module), the
names its export lists give, whether it is a sealed module, a Vue or Svelte
component's `<script>` blocks, and, for each name its default is bound to by
a binding, whether each declaration of the name binds it for the module and
how many places its node can start at (one for a destructured binding, a
decorated class's first decorator among them; none read for a file whose
braces, as the reader reads them, do not balance), in
order and without positions (a function, a statement block, a `namespace` or
`module` block or a function expression around a declaration decides, which no
node records; a bodiless signature is no declaration). `js_module_surface:<path>`
holds the JSON
`{"digest", "sources", "targets"}`: the sha256 of the canonical encoding of
those facts, the specifiers the module forwards (its re-exports' and those
imports'), and every project file they
resolved to when the row was written, in each language an import following them
can be written in (TypeScript, TSX, JavaScript, JSX, Vue, Svelte, Astro, ArkTS
order extensions differently), sorted. A file whose surface is the default one
(an ES module none of whose text another file reads) has no row.
`js_module_surface_version` records the row format (6).

A full index and a migration write every row and the marker once the file rows
are stored, before resolution. A sync withdraws the marker before its first
mutation and writes the rows it changed, then the marker, only after resolution
is persisted. A sync that finds the marker missing, or another format,
reconciles every JavaScript-family file before writing it. These rows are no
canonical surface; the sync matrix checks that a sync leaves them as a fresh
index writes them.

Namespace rows record what a qualified C or C++ name reads from a file's own
text: its namespace aliases (`namespace py = pybind11;`, in `.h`, `.hh`,
`.hpp`, `.hxx`, `.inl`, `.c`, `.cc`, `.cpp`, `.cxx` files), the namespace
macros a header defines (`.h`, `.hh`, `.hpp`, `.hxx`, `.h++`, `.inl`, `.ipp`,
`.tcc`: openers with their body as written, single-parameter openers, closers
with the scopes they close, identifier macro aliases), and, for a C or C++ file,
the lines that use an opener or closer the project defines (line, macro, its
argument). `cpp_namespace_surface:<path>` holds the JSON `{"facts": {"aliases",
"macros"}, "usage"}`; a file with none of these has no row. A full index and a
migration write them with the module-surface rows; a sync writes the rows it
changed last, with the module-surface rows. When an alias or a macro is defined
in several files, the first by path wins, and within a file its first
definition.

C/C++ member rows record what typing a receiver in one file reads of another
C or C++ file's text: `cpp_member_surface:<path>` holds the JSON `{"r": [[name,
qualified_name, reading]], "m": [[name, class qualified_name, reading]],
"u", "d": [[class qualified_name, [method]]], "b": [[class qualified_name,
[[base name, dependent]]]], "i": [include]}`: one `r` entry per function and method in file order, its reading the
return type its declaration writes, its own template parameters, the template
parameters in scope there and how many of the file's usings come before it,
joined by `U+0001`; one `m` entry per name a class's own lines may declare as
a data member, by class in file order, its reading the class's template
parameters, how many usings come before the class and each own line that may
declare the name (the parentheses open where it starts, a type written alone
on the line above, and its code), in order; `u` the usings, using
directives and namespace aliases the file writes, in order; one `d` entry per
class in file order, with the methods its own lines declare (a name an
argument list follows, after a type, outside parentheses), in order; one `b`
entry per class writing a base, with each base's last name and whether it
depends on the template parameters around the class; and `i` what the file's
`#include`s spell, in order. A file with no function, no class, no using and
no include has no row. A full index and a
migration write them with the other rows; a sync writes the rows it changed
last.

`cpp_type_surface_version` (7) records that no sync left a C or C++ reference
unrefreshed whose resolution reads another file's text (a same-stem header's
declarations, the aliases and class heads an alias lookup walks, the namespace
aliases and macros a qualified name reads, the return types functions are
declared with, the data members classes declare) or the classes a declared
type, an `auto` local's initializer or a base names, by name, in another
file, and that the namespace and
member rows are current. A full index and a migration write it with the
module-surface marker; a sync withdraws it before its first mutation and
writes it back last, after resolution is persisted, and a sync that finds it
missing or at another version re-resolves every C and C++ file and rebuilds the namespace and member
rows before writing it. None of them is a canonical surface.

Head rows record what Java resolution reads of a Java file's type declarations:
for each class, interface and enum, the names the scope walk of a bare call
reads from the lines of its head and the names its ancestor walk reads, by the
same readers, and the file's package and imports, which tell the ancestor walk
which types a name its heads write can mean. `java_type_heads:<path>` holds the
JSON `{"entries": [{"name", "qualified_name", "supertypes", "ancestors"}],
"scope": {"package", "single", "demand"}, "read_package"}`, the entries in the
order of the declarations in the file (the walk reads same-named declarations
in that order, across files by path), `single` and `demand` the single-type and
on-demand imports, sorted; `read_package`, present only for a file declaring a
Java type whose package as resolution reads it (the first line outside comments
that reads `package` and an ASCII dotted name, a text block's line included) is
not the one its package declaration gives the types' qualified names, is that
package, by which the ancestor walk parts
the file's types among their namesakes; a declaration whose head names nothing
has no entry, and a file with no entry and no `read_package` has no row. A full
index and a migration write them with the namespace rows; a sync writes the rows
it changed last, with the other rows.
`java_type_heads_version` (3) records that no sync left a Java reference
unrefreshed whose resolution reads another file's heads or the project's
packages, and that the head rows are current; it is written, withdrawn and
checked as `cpp_type_surface_version` is, and a sync that finds it missing or at
another version re-resolves every Java file and rebuilds the head rows. Neither
is a canonical surface.

Kotlin surface rows record what Kotlin resolution reads of a Kotlin file (`.kt`,
`.kts`) by the readers it uses: `kotlin_surface:<path>` holds the JSON
`{"heads", "function_types", "extensions", "lambdas", "aliases", "starts",
"lambda_calls"}`: each class, struct, interface and enum head's name, qualified
name and supertypes, the receivers its function types and extension functions
name, each function's name and last parameter type as written, each typealias's
name and right side (each list in file order), and, sorted, the names a
hierarchy walk in the file can start from (type names, member owners, brace
heads, a Gradle script's `Project` or `Settings`) and the calls its lambdas are
passed to. A file with none of these has no row. They are written, withdrawn and
checked like the head rows under `kotlin_surface_version` (1); a sync that finds
it missing or at another version re-resolves every Kotlin file and rebuilds the
rows. Neither is a canonical surface.

Scala surface rows record what Scala resolution reads of a Scala file by the
readers it uses: `scala_surface:<path>` holds the JSON `{"heads",
"package_objects", "starts", "extension_functions", "block_locals",
"object_package", "holder"}`: each type head's name and the supertypes that
declaration names (in node order), each `package object X extends …`'s name and
supertypes (in text order, `.scala` files only), sorted, the names the file's
own walks start from (its type names, every type a `new … with …` names, the
objects it imports whole, its package segments), the functions an `extension`
line marks and the `val`s a block of a class body scopes (by node id and name),
the package its package object opens and the last segment of its last package
clause. A file with none of these has no row. They are written, withdrawn and
checked like the head rows under `scala_surface_version` (1); a sync that finds
it missing or at another version re-resolves every Scala file and rebuilds the
rows. Neither is a canonical surface.

C# surface rows record what C# resolution reads of a C# file by the readers it
uses: `csharp_surface:<path>` holds the JSON `{"globals", "global_statics",
"heads", "methods", "values"}`: sorted, the namespaces its `global using`s import and the
types its `global using static`s name; each class, interface, struct and enum
head's name, qualified name and the bases each of the two readers reads from it
(`bases`, seven lines; `supers`, nine lines with `<…>` and `(…)` dropped; in
node order; a head listing no base to either has no entry); and, sorted, each
method's `name` with the type it is declared to return (`returns`, left out for
`void`, a keyword or an array type; `methods` is left out when the file declares
none); and, sorted, the qualified names of its properties, fields, constants
and events (an event, which has no node, under the innermost type around its
declaration; `values` is left out when the file declares none). An explicit
interface implementation (`void IFoo.Run()`, `int IA.Level`) is left out of
both.
A file with none of these has no row. They are written,
withdrawn and checked like the head rows under `csharp_surface_version` (3); a
sync that finds it missing or at another version re-resolves every C# file and
rebuilds the rows. Neither is a canonical surface.

Member surface rows record what a C#, Java, Kotlin or Swift call through a declared
member, or a Dart member read, reads of a file's classes: `member_surface:<path>`
holds the JSON `{"classes": [{"name", "qualified_name", "supers", "digest"}]}`,
one entry per class, struct, interface and enum in node order, with the
supertypes its head names and a digest of its member-level lines, its head (nine
lines, cut at the first `{`) and the type parameters it declares. A Dart entry
also holds `head`, the digest of its head and type parameters alone,
`lines`, its member-level lines as `<depth>\t<text>`, so a sync can read the
type a member had before and the members its ancestry declared, and
`statements`, its member declarations as a chain's typing reads them
(whitespace collapsed, a block shown as `{}`, an argument or parameter list as
`()`, a function's arrow body as `=> ;`); a Dart file's row also holds `top`,
its top-level declarations the same way, a type's body shown as `{}`. A file with no such declaration has no row. They are
written, withdrawn and checked like the head rows under `member_surface_version`
(4); a sync that finds it missing or at another version re-resolves every C#,
Java, Kotlin, Swift and Dart file and rebuilds the rows.
Neither is a canonical surface.

Ruby head rows record what a bare Ruby call reads of a file's classes and
modules: `ruby_heads:<path>` holds the JSON `{"entries": [{"qualified_name",
"kind", "superclass", "mixins"}]}`, one entry per class and module in file
order, with the superclass its first line writes (`::` kept when it roots the
name) and every `include`, `extend` and `prepend` constant a line of its body
writes, as written. A file with no class or module has no row. They are
written, withdrawn and checked like the head rows under `ruby_heads_version`
(1); a sync that finds it missing or at another version re-resolves every Ruby
file and rebuilds the rows. Neither is a canonical surface.

CFML component rows record what a bare call in a component reads of a `.cfc`
file: `cfml_heads:<path>` holds the JSON `{"components", "extends"}`, the
lowercased names of the classes the file declares and the `extends` path its
text writes before its first function, as written. A `.cfc` file with neither
has no row. They are written, withdrawn and checked like the head rows under
`cfml_heads_version` (1); a sync that finds it missing or at another version
re-resolves every CFML file and rebuilds the rows. Neither is a canonical
surface.

Solidity head rows record what a bare Solidity call reads of a file's type
declarations: `solidity_heads:<path>` holds the JSON `{"types": [{"name",
"supers"}]}`, one entry per contract, interface, library and struct, sorted,
with the bases its `is` clause names as resolution reads them. A file with no
type has no row. They are written, withdrawn and checked like the head rows
under `solidity_heads_version` (1); a sync that finds it missing or at another
version re-resolves every Solidity file and rebuilds the rows. Neither is a
canonical surface.

The Shopify theme row records which directories hold a Shopify theme whose
files the index holds: `shopify_themes` holds the sorted JSON array of the theme
roots the indexed Liquid files sit in (project-relative, `""` for the project
root), read from the theme markers on disk. Every full index, migration and sync
writes it, last, under the `shopify_themes_version` marker (1), withdrawn and
restored like the head rows; a sync that finds the marker missing or at another
version hands every indexed JSON template to its per-path pass, re-resolves
every Liquid file and rebuilds the row. A sync records the roots it found moved
under `shopify_themes_pending` before its per-path pass and deletes the key once
it finishes; the next sync takes up any roots a stopped one left there. None of
them is a canonical surface.

Swift head rows record what Swift type resolution reads of a file's type
declarations: `swift_heads:<path>` holds the JSON `{"entries":
[{"qualified_name", "kind", "extension", "supertypes", "inherits", "written",
"reducer"}]}`, one entry per class, struct, enum, protocol and type alias,
sorted, with whether the declaration is an `extension`, the last segments of
the supertypes its own head names (up to the brace opening its body, past
comments and strings, never a nested type's clause) by the two readers
resolution uses, the nested
path an extension writes (`API::PackageController` for `extension
API.PackageController`) and whether an enum is a TCA `@Reducer`. A file with no
type declaration has no row. They are written, withdrawn and checked like the
head rows under `swift_heads_version` (3); a sync that finds it
missing or at another version re-resolves every Swift file and rebuilds the
rows. Neither is a canonical surface.

Objective-C head rows record what a message reached by name reads of a file's
classes and properties: `objc_heads:<path>` holds the JSON `{"entries":
[{"kind", "name", "written"}]}`, one entry per class (`@interface`,
`@implementation` and category alike) and property, sorted, with the
superclass a class's first line names after `@interface Name :` and the class
a property's `@property` line declares it as, or `null`. A file with neither
has no row. They are written, withdrawn and checked like the head rows under
`objc_heads_version` (1); a sync that finds it missing or at another version
re-resolves every Objective-C file and rebuilds the rows. Neither is a
canonical surface.

Go head rows record what a Go call reads of a file's type declarations and
package-level values: `go_heads:<path>` holds the JSON `{"entries": [{"name",
"embeds", "mentions", "digest", "imports"}]}`, one entry per struct, interface
and type alias (a defined type `type A B` or an alias `type A = B`) and per
package-level variable and constant, sorted, with the names of the types a type
declaration embeds (none for a value), every name its text mentions, a 64-bit
FNV-1a digest of that text (comments stripped; a value's text is the lines its
type is read from, its spec's line or for a constant alone in its group the
lines up to the spec it repeats, digested with the file's `package` clause),
and the import path each package qualifier that text writes binds in its file
(`dep=example.com/app/store1`). A file with no type declaration and no
package-level value has no row. They are written, withdrawn and checked like
the head rows under `go_heads_version` (2); a sync that finds it missing or at
another version re-resolves every Go file and rebuilds the rows. Neither is a
canonical surface.

PHP head rows record what a PHP call reads of a file's types: `php_heads:<path>`
holds the JSON `{"entries": [{"qualified_name", "kind", "supers"}]}`, one entry
per class, trait, interface and enum, sorted, with the qualified names
(`App\\Models::Entity`) its `extends` clause and its body's trait `use`s name,
each read through the file's `namespace` and `use` imports. A file with no type
has no row. They are written, withdrawn and checked like the head rows under
`php_heads_version` (1); a sync that finds it missing or at another version
re-resolves every PHP file and rebuilds the rows. Neither is a canonical
surface.

Dart head rows record what a bare Dart call reads of a file's types:
`dart_heads:<path>` holds the JSON `{"entries": [{"name", "extension", "supers",
"on"}]}`, one entry per class, mixin, enum and extension in source order, with
whether it is an extension, the names its head extends, mixes in, implements or
sits `on` (comments and type arguments dropped), and the type the first line of
its name's first declaration puts an extension `on`, type arguments kept. A file
with no type declaration has no row. They are written, withdrawn and checked
like the head rows under `dart_heads_version` (1); a sync that finds it missing
or at another version, or a row it cannot read, withdraws the marker before
changing anything, re-resolves every Dart file and rebuilds the rows. Neither is
a canonical surface.

Dart library rows record what a Dart name or import reads of a file's
directives: `dart_library:<path>` holds the JSON `{"library", "part_of_uri",
"part_of_name", "parts", "imports", "exports"}`, each key only when the file has
it: the `library` name, the URI or library name its `part of` gives, its `part`
URIs, and each `import` and `export` in source order as `{"uris", "prefix",
"show", "hide"}` (the URI and its conditional alternatives, the `as` prefix, and
the names its combinators let through or hide, sorted). A file with no
directive has no row. They are written, withdrawn and checked like the head
rows under `dart_libraries_version` (1); a sync that finds it missing or at
another version, or a row it cannot read, withdraws the marker before changing
anything, re-resolves every Dart file and rebuilds the rows. Neither is a
canonical surface.

Class-head rows record what a call through a class name (`User.create()`) reads
of a file's type declarations: `class_heads:<path>` holds the JSON `{"entries":
[{"language", "name", "heads"}]}`, one entry per type declaration of the Java,
C#, Kotlin, Dart, Swift, Objective-C, Scala, Pascal, Python, Ruby, PHP,
TypeScript and JavaScript families, sorted, with the supertypes its own head
names. A Vue, Svelte or Astro script's declarations carry the component's
language and have no entry. A TypeScript or JavaScript head is read from its
keyword to its body, past its type parameters, over at most eight lines. A
Python head is read to the `)` that closes its base list, past a PEP 695 type
parameter list, with its type arguments left out, a factory base as its
class and arguments and a plain function's call as its arguments. A file
with no such declaration has no row. They are written, withdrawn and checked
like the head rows under `class_heads_version` (4). A Python entry with
attribute assignments includes an `attributes` object, sorted by name. Each
value is either null for an opaque binding or the function name and its
optional source module. A sync that finds the marker
missing or at another version re-resolves every file such a walk reads once
and rebuilds the rows. Neither is a canonical surface.

Lua module rows record what a Lua call in another file reads of a Lua file:
`lua_module:<path>` holds the JSON `{"locals", "reads", "globals", "surface"}`:
every `local` declaration in source order as `[name, kind, line]`, the modules
its aliases `require` (read from each variable's initializer, as resolution
reads it, and from every `local … = …` line), the last member of every dotted
chain written after an `=` (each shorter chain's too, read in the code and with
its comments removed), and a digest of its functions and its variables with
their locality, both in source order, and of the first export of each name with
the declaration of the local its right side starts from. Every Lua file has a
row. They are written, withdrawn and checked like the head rows under
`lua_modules_version` (1); a sync that finds it missing or at another version,
or a row it cannot read, withdraws the marker before changing anything,
re-resolves every Lua file and rebuilds the rows, even with nothing changed.
Neither is a canonical surface.

`lua_loaders` records the project's custom Lua module loaders (`config.toml`
`[lua]`, `codegraph.json` `lua`) as the JSON
`{"loaderFunctions": [...], "moduleRoots": [...]}`: the loader names sorted,
each once, and the module roots in the order written, each once, `""` for the
project root. A full index and a migration write it, for a project naming
neither too (two empty arrays), and so does every sync whose resolution is
persisted. A sync reads it before its first change and, when the current
settings differ, deletes it before anything changes. A sync that finds it
missing or unreadable, or naming other loaders, extracts every Lua and Luau
file again (chosen by the language of its file row) and resolves them whole.
One that finds only other roots, their order included, extracts nothing: it
resolves every Lua and Luau `imports` reference again at its site (the
`imports` edges out of Lua nodes and the parked Lua `imports` rows), and
every unchanged Lua file whose module row's `reads` is not empty, or whose row
cannot be read, again whole. It is not a canonical surface.

The case-folded lane stores no rows, only its marker:
`case_folded_names_version` (1) is written by a full index, a migration and
every sync whose resolution is persisted, and withdrawn with the others before
a sync's first change. A sync that finds it missing or at another version
re-resolves every PHP, Pascal and CFML file. It is not a canonical surface.

The R base-binding lane stores no rows, only its marker:
`r_base_bindings_version` (1) is written by a full index, a migration and every
sync whose resolution is persisted, and withdrawn with the others before a
sync's first change. A sync that finds it missing or at another version
re-resolves every R file. It is not a canonical surface.

The Rust receiver lane stores no rows, only its marker: `rust_receivers_version`
(1) is written by a full index, a migration and every sync whose resolution is
persisted, and withdrawn with the others before a sync's first change. A sync
that finds it missing or at another version re-resolves every Rust file. It is
not a canonical surface.

Rust module rows record what a Rust name in another file reads of a file's
module structure (upstream #3014): `rust_module:<path>` holds the JSON
`{"uses", "renames", "held", "mods", "nested_mods", "path_mods", "nested_path_mods", "pub_mods", "reaches",
"blocks", "items", "nested", "balanced"}`: each module-level `use` binding as
`reach|block path|segments|local` (a glob's local `*`; the reach `1` for `pub`,
`0` for none, `self` for `pub(self)`, which a path from outside the module reads as it reads any `pub`, else `crate`, `super` or `in:<path>`; the second and later bindings of one
name in one module, in source order, `name#2`, `name#3`, …, its second and later globs `*#2`, …, since a path
from another file walks the first `use` of a name that names a module and links the first item they bring in), each
`[leaf, local]` pair a `use` anywhere in the file renames, each `[leaf, local]`
pair a `let` binds to a module path (`let f = crate::a::take;`), the modules its
`mod name;` lines declare without a `#[path]` attribute, each such line of a name an
inline module declares by one as `block path|name` (an empty block path at the top
level), the modules its `mod name;` lines declare with one, each of those of a name an inline module declares with
one as `block path|name`, the modules it
declares `pub` of any reach but `pub(self)`, inline or not, as `block path|name`
(`block path|name|reach` for a restricted one), each module-level item whose
`pub` is restricted as `block path|name|reach` (the second and later items of one name in one module, in source
order and restricted or not, `name#2`, …, since a glob from outside sees each by its own reach), its inline modules by their path of names,
the names of the items it declares at module level (never an `impl`'s or a
function's), those an inline module declares as `block path/name`, and whether
a walk can follow it (its braces close, its inline modules nest at most 64 deep
with paths of names of at most 1,024 bytes, and every `use` reads to its `;` with
its braces paired, its groups nested at most 64 deep and its paths, written out,
within 16 bytes per byte of the tree; an inline module past those limits keys no
entry, neither itself nor the `use`s, `mod` lines, `pub` modules and items written
in it, while `mods`, `path_mods`, `items`, `renames` and `held` still hold what is
written there and its declaration in a module within them stays; a file whose row
could take more than 16 bytes per byte of the file and 256 KiB, counted from what
its text tells with its items bounded by its words, has no inline module told and no
`use` read, so its row keys nothing by an inline module and holds no `use`), every
list sorted. In every block path the second and later
inline modules of one name in one module (cfg alternatives) are `name#2`,
`name#3`, …, since a path from another file reads the first. `held`, `nested_mods`, `nested_path_mods`, `pub_mods`,
`reaches` and `nested` are left out when empty. A Rust file with none of these and balanced braces has no row. They are written, withdrawn and checked like the head rows under
`rust_modules_version` (3: the rows keep the order of a module's `use`s of one name and of its globs, record each
restricted item by its block and place and the blocks of `#[path]` modules; 2 recorded `nested_mods` and keyed apart
inline modules of one name); a sync that finds it missing or at another version
re-resolves every Rust file and rebuilds the rows instead of comparing them. Neither is a canonical
surface.

The Play routes lane stores no rows, only its marker: `play_routes_version` (1)
is written by a full index, a migration and every sync whose resolution is
persisted, and withdrawn with the others before a sync's first change. A sync
that finds it missing or at another version re-resolves every Play routes file.
It is not a canonical surface.

The Laravel and Drupal lanes store no rows either, only their markers:
`laravel_routes_version` (1) and `drupal_refs_version` (1) are written by a full
index, a migration and every sync whose resolution is persisted, and withdrawn
with the others before a sync's first change. A sync that finds
`laravel_routes_version` missing or at another version re-resolves every file
holding a Laravel route's reference, and one that so finds `drupal_refs_version`
every Drupal routing file and every file holding a `hook_X` reference. They are
not a canonical surface.

The Rails lane stores no rows either, only its marker `rails_routes_version` (1),
written by a full index, a migration and every sync whose resolution is persisted,
and withdrawn with the others before a sync's first change. A sync that finds it
missing or at another version re-resolves every file holding a Rails route's
reference. It is not a canonical surface.

The Vapor lane stores no rows either, only its marker `vapor_routes_version` (1),
written by a full index, a migration and every sync whose resolution is persisted,
and withdrawn with the others before a sync's first change. A sync that finds it
missing or at another version re-resolves every file holding a Swift route's
reference. It is not a canonical surface.

The Rust crate roots lane stores no rows either, only its marker
`rust_crate_roots_version` (1), written by a full index, a migration and every sync
whose resolution is persisted, and withdrawn with the others before a sync's first
change. A sync that finds it missing or at another version re-resolves every Rust
file. It is not a canonical surface.

The bridge lane (W7-21) keeps one row per file holding a fact the React Native,
Expo modules and Swift–Objective-C bridges read, `rn_bridge_surface:{path}`: a
JSON object with a `.m` or `.mm` file's `exports` (`RCT_EXPORT_METHOD` and
`RCT_REMAP_METHOD`) and `externs` (`RCT_EXTERN_*`), each with its `module`, the
Swift `class` an `RCT_EXTERN` entry names, its `js_name` and its `native_kw`; a
JavaScript-family file's `aliases`, the `[local, module]` pairs `NativeModules`
binds; a `.java` or `.kt` file's `jvm_exports`, its `[module, method]`
`@ReactMethod`s; a `.ts` or `.tsx` file's `turbo_spec`, the module a
TurboModule spec registers and its methods; the `expo` bindings
(`requireNativeModule` and its optional form) of a file holding
`NativeModule`, its `locals`, `default_export` and `named_exports`, each with
its `module` and its type argument's `type_name`; and a Swift file's `swift_methods`, each
method or function as `[name, qualified name, exposed to Objective-C]`. A
file holding none has no row. A full index and a migration write every row; a
sync writes the rows of the files it changed last, drops those of files that
went or hold none any more, and its resolution reads the rows of the files it
did not change. The marker `rn_bridges_version` (1) is written by a full
index, a migration and every sync whose resolution is persisted, and withdrawn
with the others before a sync's first change. A sync that finds it missing or
at another version rebuilds every row and re-resolves every JavaScript-family,
Swift and Objective-C file of a project a bridge resolver is detected in.
They are not a canonical surface.

The import-binding lane (W7-31, OD-B72) keeps one row per text file of the
languages with a module surface and per Python file, `binding_facts:<path>`:
the sha256 of a canonical encoding of what resolution reads from the file
when another file's reference goes through an import binding into it. That
is its import mappings as resolution extracts them from the whole text, in
order; each module-level constant or variable with its kind, name, export
flag and full source lines; and the kind, name and export flag of each
module-level declaration that shares its name with another, these two in the
order the store lists a file's nodes; and outside Python the name of each
`namespace` block at the file's top level with the kind and name of each
declaration written directly in it, in order. A full index and a migration write
every row. A sync withdraws a file's row before it re-extracts or removes
the file and writes the new row after its resolution is persisted; a missing
row counts as moved, so the lane keeps no marker. They are not a canonical
surface; the sync matrix checks that a sync leaves them as a fresh index
writes them.

The Terraform wiring lane keeps one row per Terraform file declaring a module,
a variable or an output, `terraform_wiring:{path}`: a JSON object whose
`entries` list those declarations in the order of their lines, each with its
qualified `name` and, as the module bridge reads its lines, a module block's
`source`, `component` and `component_var` (the `X` of `component = var.X`)
and a variable's `default`; a field the lines do not write is left out. A
file declaring none has no row. A full index and a migration write every
row; a sync writes the rows of the files it changed last and drops those of
files that went or declare none any more. A sync re-resolves whole every file
holding a `module.M:` reference only when a changed file's row moved, a
`.tf` or `.tofu` file came or went or gained or lost its file node, or the
marker is missing. The marker `terraform_wiring_version` (1) is written by a
full index, a migration and every sync whose resolution is persisted, and
withdrawn with the others before a sync's first change. A sync that finds it
missing or at another version rebuilds every row and re-resolves every file
holding a `module.M:` reference. They are not a canonical surface.

Control-input rows record what resolution reads of the project's control
files, which are no source files: `control_inputs:<kind>`, one row for each kind
(`js`, `csharp`, `rust`, `go`, `python`, `jvm`, `php`, `ruby`, `dotnet` and
`swift`), holds a JSON object from each input's path (project-relative, or the
absolute path its reader used for one outside the project) to the sha256 of its
text or of a listed folder's names, `null` for one that is missing or for a
project path that could leave the root and that none of its readers reads. The
`js` row also holds `workspace:members`, the sha256 of the workspace member map
the loader found, and `"trigger"` for each folder a workspace glob's walk lists,
each workspace manifest the loader finds missing, and each manifest a walk
probes in a folder that names no member: a value no sync compares, which only
has the kind read again. Of the manifests the loader reads, the root's
`package.json` and `pnpm-workspace.yaml`, the ohpm manifests and each member's
own `package.json` hold their digests.
`frameworks_detected` holds the detected frameworks, sorted, and, when a
framework runs only in its own apps, a digest of where it runs. A full index, a
migration and every sync write the rows, last. `control_inputs_version` (1) is
withdrawn and restored with the other markers, and `frameworks_version` (1) only
by a sync that re-extracts for a framework change. Which files each kind reads,
and what a sync re-reads and re-resolves when one moves, is in
[`architecture.md`](architecture.md#daemon-and-watch-lifecycle). They are not a
canonical surface.

`synthesis_version` (25) vouches that the synthesized edges are the synthesis
stage's output over the current base graph and the files it read beside the
index. A full index and a migration write it after the stage. A sync withdraws
it before its first change, before a lane bootstrap's first write, before the
orphan sweep, and when a file `synthesis_unindexed_inputs` records reads
differently, and, when it changed the index, bootstrapped a lane, swept, or
found the marker missing or at another version, runs the stage and writes the
marker back as its last write. An index marked 24 still has the old overload
pairing rules. Its first sync rebuilds the synthesized edges even when no source
file changed; later syncs can reuse the recorded steps. A build before version 24 recomputed the stage
whole without touching the step records below, so the value tells a record of
this engine from edges such a build wrote: the first sync of an index another
version marked runs the stage whole. It is not a canonical surface.

`synthesis_unindexed_inputs` records the files the stage read beside the index
(W7-17b): a JSON object, sorted by path, from each project-relative path the
index does not hold that an indexed C or C++ file's `#include "…"` or an
Angular component's `templateUrl` (W7-18d) led the stage to, to the SHA-256 of the text it read there, or `null` where it read nothing:
no file, a path the scan's ignore rules, `.gitignore` or configuration keep
out, one through a symbolic link, or a file over `indexing.max_file_size`. A
path that would leave the project root is never probed nor recorded. Every run
of the stage writes the row, `{}` when it read nothing beside the index; a sync
that kept steps writes it only when it changed. Each
sync that finds the marker current reads every recorded path again the same way
first, and the watcher hands an event for a recorded path to the next sync. A
row that does not parse counts as changed; an index without the row has an
older marker and recomputes anyway. It is not a canonical surface.

`synthesis_passes`, `synthesis_pass:{pass}` and `synthesis_pass:{pass}:edges`
record what each run of the synthesis stage read and emitted (W9-00 row 27).
`synthesis_passes` is a JSON object: the record scheme, the engine's
`synthesis_version` value, the build identity (the package version and a digest
of the sources the stage's output follows from, taken when the binary is
compiled), the schema version, a digest of the options the stage reads
(`indexing.max_file_size` and the scan scope of the files beside the index), the
indexed files' languages, and the prerequisite steps and passes that ran, in
order. Each step that ran has two rows under its upstream name.
`synthesis_pass:{pass}` is its footprint, a JSON object with its record version:
the sorted 64-bit hashes of the keys its reads named (a node by id, a file's
nodes, a name, a qualified or lower-cased name, a kind in a language, the edges
of a kind into or out of a node, a site's references, the file list, a file's
row or text), its pattern lookups (`GLOB` and `LIKE` name patterns, a signature
or decorator that holds a string), the files each of its per-file text checks
passed, the lines it read with their hash, the files it read beside the index
with their hash, what keeps it from being reused (a probe on disk, a directory
listing or a table built from the store through the stage's resolution context,
a file that drifted since it was indexed, or a footprint and output over 32 MiB
together, which keep no output), and the byte length and SHA-256 of the stored
text of the step's `synthesis_pass:{pass}:edges` row. That row is the step's raw
output: the JSON array of its edges in the order it emitted them, before the
merge (`[]` for a record that keeps none), as a raw deflate stream (miniz_oxide
at a fixed level, so equal outputs give equal rows) in standard base64. Every
run of the stage (a full index, a migration, a sync) writes them with its edges
and `synthesis_unindexed_inputs` in one transaction, dropping the rows of the
steps that did not run; a sync that kept steps rewrites only the rows of the
steps that ran and changed (an output row only when its hash moved), leaves a
kept step's rows as they are, and writes `synthesis_unindexed_inputs`, when it
changed, as the union of the kept steps' recorded reads and the others' new
ones. A sync that found the marker current when it began reads the footprint
rows (see `architecture.md`, Synthesis) and checks that each output row is there
with the length its footprint row names, which SQLite reads from the row's
header without its text; it reads an output row only to merge a kept output or
to compare a prerequisite step's new output with its last, and uses it only when
its length and hash are the ones named and it decodes. A footprint row that is
missing, does not read, or has another version (the earlier single-row layout,
which kept the output inside the record, among them), or an output row that is
missing, of another length or, once read, another text, or that does not decode
(base64, inflate, JSON), runs the stage whole. A step keeps its recorded output
when its record is reusable and none of the sync's changed rows, changed files
or files beside the index moves what it read. They are not a canonical surface;
the sync matrix checks that a sync leaves every one of them, the output rows'
text included, as a fresh index writes them.

`resolved_refs_version` vouches that every file's rows in `unresolved_refs` and
`resolved_refs` are what extracting it again gives, with the references of the
cross-file nodes in it (the routes of React Router tables, which no single
file's extraction makes and a sync's re-extraction of the file merges in). Its value is `1:` and the
sha256 of the inputs that decide what an unchanged file's extraction yields:
the extension overrides, `max_file_size`, the Godot DSL configuration, the
extraction version and the `frameworks_detected` row. The Lua loader names
decide a Lua file's extraction too but are left out: a sync that finds other
names in the `lua_loaders` row, or no row, extracts every Lua file again before
any dependent is resolved, so no Lua file is resolved from rows another set of
names extracted. Only a full index (`init`,
`index`, the rebuild of an outdated index) writes it, once resolution and
framework finalization are persisted. A sync reads it before its first change,
withdraws it with the other markers at that change, and writes it back once the
sync is persisted only when it held at the start and the digest is the same at
the end; a sync never creates it. While it holds, a sync re-resolves an
unchanged dependent from the stored rows instead of extracting it, except
`project.godot`, whose extraction reads other files. A schema-9 index migrated
to 10, a sync that failed partway and an index whose inputs moved keep
extracting dependents until the next full index. It is not a canonical surface.

## FTS5

`nodes_fts` is an external-content FTS5 table over `nodes`:

```sql
CREATE VIRTUAL TABLE nodes_fts USING fts5(
  id,
  name,
  qualified_name,
  docstring,
  signature,
  content='nodes',
  content_rowid='rowid'
);
```

`nodes_ai`, `nodes_ad`, and `nodes_au` maintain FTS rows after node insert,
delete, and update. No tokenizer is specified, so the bundled SQLite FTS5 default
applies. The bundled build must support FTS5; schema creation fails instead of
silently switching to a weaker search backend.

FTS5 shadow tables and SQLite-owned `sqlite_sequence`/`sqlite_stat1` can appear in
`.schema`. The canonicalizer accounts for the expected internal objects while
preserving application DDL.

## Application indexes

The base schema creates:

- node indexes on kind, name, qualified name, file path, language,
  `(file_path, start_line)`, and `lower(name)`;
- edge indexes on kind, `(source, kind)`, `(target, kind)`, provenance, the
  unique semantic identity tuple, and the partial `idx_edges_synthesis_site`
  over synthesized edges' `metadata.registeredAt` (only rows whose metadata
  names `synthesizedBy`; `json_valid` guards keep malformed metadata out);
- file indexes on language, modified time, and the partial `generated = 1` set;
- unresolved-reference indexes on source node, name, file path, and
  `(from_node_id, reference_name)`;
- resolved-reference indexes on `(from_node_id, line, col)` and file path.

The former `idx_edges_source` and `idx_edges_target` are intentionally absent:
the composite indexes cover their left-prefix lookups and migration 4 removes
them from old databases.

## Connection policy

Normal write-capable connections are configured in this order:

```sql
busy_timeout = 5000 ms
foreign_keys = ON
journal_mode = WAL
journal_size_limit = CODEGRAPH_WAL_VALVE_MB (default 256 MiB)
synchronous = NORMAL
cache_size = -64000
temp_store = MEMORY
mmap_size = 268435456
```

The connection a running daemon opens to fold sidecars back for a refused
read sets a shorter `busy_timeout`, the rest of its 500 ms bound, and treats a
lock still held after it as another connection having the database open
([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)).

A rebuild validates its exclusive `IndexLease` between file-touching PRAGMAs.
Bulk indexing temporarily uses `synchronous=OFF` and a larger page cache, turns
memory mapping off (`mmap_size=0`, so database pages are not held twice), and
normally disables WAL autocheckpoint; a fallible finalizer restores defaults,
compacts, and publishes the completed namespace. Early failure leaves the
building namespace unreadable rather than publishing a partial database.

An incremental sync's writer raises `wal_autocheckpoint` from SQLite's 1000
pages to the WAL valve threshold in pages (never below 1000), unless
`CODEGRAPH_NO_WAL_DEFER=1`. The sync ends with a `wal_checkpoint(TRUNCATE)` that
folds every frame it wrote, so a checkpoint before it repeated work the closing
one does anyway: pages later transactions rewrote, plus a WAL and a database
fsync each. Commit points and `synchronous=NORMAL` stay as they are, so a crash
still leaves a committed prefix of the sync's transactions. Until the closing
checkpoint the WAL can grow to the valve threshold, and after a power loss the
sync's committed transactions are durable only once that checkpoint has run
(before, at each 1000-page checkpoint); the next sync redoes what was lost.

Readers and writers are state-gated. The permanent lock file is a capability tied
to the resolved database parent; a path string or stale PID alone is not write
authority.

A read-only open of a `current` index, as read commands, `status`, each MCP
tool call, each viewer request and the watcher's drift check make, and a sync's
corroboration of one open the main database file where it is: SQLite's
read-only mode through an `immutable` `file:` URI, with no `mmap_size` set.
Every byte of the path outside `A-Z a-z 0-9 - . _ ~` is percent-encoded in the
URI, so SQLite opens the file the path names; a path holding a NUL byte is
refused. SQLite reads the pages a query needs, takes no lock, does not look for
changes another connection made, and never opens or creates `-wal` or `-shm`.
Such an open reads what the last checkpoint left in the main file and writes
nothing. A read refuses a database beside a sidecar, so for a read the main
file is the whole database; a sync, which accepts a live reader's sidecars,
reads the committed frames of every `-wal` but an empty regular file
separately for its schema check, which refuses a `-wal` that is a FIFO, a
socket or a folder; a link is followed, and SQLite's writable open refuses it
([Initialization and migration](#initialization-and-migration)). An open
that fails names the database by its path. An empty database file reads as a
database with no tables, so a read finds it
[replaced](#database-binding).

A read stays consistent because of the shared lease it holds for its whole
life: a writer that takes the exclusive lease waits for it, so no cooperating
writer changes the file under it, and each read lasts one command, one tool
call or one request. On Unix, a rename that replaces the database leaves a
running read on the file it opened. On Windows, replacing or deleting the
database while a read has it open fails instead: SQLite opens the file without
`FILE_SHARE_DELETE`, as it did when a read copied the file into memory. A
process that ignores the lease and rewrites the main file in place while a read
is open, such as `cp` over it, `rsync --inplace`, or a `sqlite3` shell that
checkpoints into it, can make that read return rows of the new content without
an error, or fail with `SQLITE_CORRUPT`. A `.codegraph` directory that Windows
and WSL share is exposed the same way. Either way the next open checks the file
it finds: it refuses one beside a sidecar, and answers one that is not the
database the namespace published as replaced.

## Database binding

The index directory publishes its state in two state slots,
`index-state.0.json` and `index-state.1.json`. The slot with the higher
`sequence` is authoritative. It names the phase (`building`, `current` or
`uninitialized`), the storage protocol, the extraction version and the
`projectIdentity` of the project directory, under a SHA-256 `checksum`; a slot
written for another directory is refused as an owner mismatch.

A `current` slot also names the database it published. Its `databaseBinding`
holds 32 lowercase hex digits, 128 bits from the operating system's random
number generator, and the database records the same value as its
`namespace_binding` row. Every full index draws a new binding, writes it beside
the extraction stamp before the checkpoint that carries the stamp into the main
database file, and publishes it with `phase=current`. A `building` or
`uninitialized` slot names none. The checksum does not cover the field. A
release without bindings ignores it, and the slots it publishes name none. A
slot without the field, or with JSON `null`, is unbound; any other value that
is not 32 lowercase hex digits matches no database.

Every open that corroborates a `current` namespace compares the two when the
slot names a binding: reads, `status`, MCP requests, the daemon's startup
check, a sync, `index`, `init` and `uninit --force`. A database that records
another binding or none is `replaced`. So is a `current` database that has lost
its extraction stamp, bound or not, since every database a full index publishes
carries one. A database without the `project_metadata` table, such as another
tool's SQLite file, records neither row and is replaced the same way; any other
failure to read either row is an error, and the open fails.
The comparison reads the main database file's bytes only. A `-wal` or `-shm`
beside the database, as a process killed with it open leaves them, therefore
does not hide one that records another binding: it is replaced, and the rebuild
that recovers it removes them. Reads, `status`, MCP requests, the daemon's
startup check, `index` and `init` refuse a `current` database beside a sidecar;
for one that records no binding or has lost its stamp they keep that refusal
rather than answer it as replaced, because a checkpoint another connection held
back can leave the published database's last rows in the log. A sync and
`uninit --force`, which accept a live reader's sidecars, answer that database
as replaced: the sync rebuilds it and uninit discards it. For an MCP request of
its own project, a running daemon first tries to fold sidecars no connection
holds back into the database, and the read gate decides after that
([`architecture.md`](architecture.md#daemon-and-watch-lifecycle)).

No command serves a replaced database. Reads and MCP tools refuse it, naming
the reason and `codegraph sync`; `status` reports it as `replaced`
([`cli.md`](cli.md#codegraph-status--a-replaced-database)). A sync rebuilds it
from the project's files under the sync's exclusive lease, the way it migrates
an outdated index, and `index` and `init` rebuild it too; none of its rows
reaches the new index. A daemon whose startup check finds one rebuilds it the
same way before it serves, and a daemon whose rebuild fails does not start.
One that records a newer schema is not reported as replaced: the rebuild would
refuse it, so every open that checks the schema refuses it as a newer
codegraph's database, as
[Initialization and migration](#initialization-and-migration) describes. One
whose schema version cannot be read is still reported as replaced, and every
rebuild refuses it as well. `uninit --force` discards any replaced database.

A `current` slot that names no binding is served without the comparison. The
first sync that opens it, whichever process runs it, binds it under the sync's
exclusive lease and before its first change: it records a new binding in the
database, folds the write-ahead log into the main file with a `TRUNCATE`
checkpoint, then publishes `phase=current` naming that binding. Binding changes
no graph row; the sequence moves by one. This is the only publication that may
follow `current` with `current`; any other request for one is refused as an
invalid transition. When another connection keeps the checkpoint from folding
the whole log, nothing is published: the slot stays unbound and served, and a
later sync binds it with another new binding. A crash before the publication
leaves the same state. A read never writes a binding, so an index that is only
read stays unbound.

The publication goes to the other state slot, so the unbound `current` slot it
succeeds would stay beside it. Kept, that slot would be authoritative again
once the bound one is removed, and it would serve whatever database is there
without the comparison. So the sync removes it under the same lease, right
after the publication. An index that then loses its bound slot has no state
slot left: reads and a sync refuse its database, `status` reports it as
`missing`, and each names `codegraph init`, which rebuilds the index. A crash
between the publication and the removal leaves both slots, and the next sync
removes the unbound one before its first change. Any other slot beside a bound
one is kept, such as the `building` slot a full index leaves: no such slot
would serve a database unchecked if it became authoritative.

Binding trusts the database the index holds when it binds: a database that
replaced an unbound index's own before that first sync is bound as the
project's own and served. The binding tells which database a namespace
published; it is not a checksum of the database's rows.

## Canonical schema proof

Run the store tests and full oracle rather than comparing prose:

```bash
cargo test --locked -p codegraph-store schema_parity
cargo test --locked -p codegraph-bench --test equivalence
```

The oracle normalizes schema syntax consistently, but it does not make SQLite
file bytes reproducible. Database page counters, WAL state, and row IDs are not
canonical graph output; committed `schema.sql` and canonical JSON are.
