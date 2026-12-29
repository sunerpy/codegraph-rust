# CodeGraph Rust Equivalence Oracle

> AS-BUILT contract: ordinary symbol IDs use
> `codegraph_core::node_id::generate_node_id`; tree-sitter file nodes use the
> literal `file:{file_path}`; content hashes use `hash_content`. Framework
> resolvers are active extensions, not an empty seam: the registry currently
> contains NestJS, React, Vue, Godot, Tauri, and Nuxt candidates, each gated by project
> detection. Framework nodes with an explicitly documented compatibility ID are
> validated by their own corpora and do not change the ordinary symbol-ID formula.

This document defines the byte-level and semantic parity contract between the
Rust port and the pinned upstream TypeScript reference. The current authoritative
fixture is `crates/codegraph-bench/fixtures/mini/`; the live reference outputs are
stored under `reference/golden/mini/`.

The complete committed corpus registry is the set of directories under
`reference/golden/`. Extraction corpora contain canonical `nodes.json`,
`edges.json`, `refs.json`, `files.json`, and `schema.sql`; `mcp/` contains
structural protocol fixtures. Do not maintain an unchecked fixed corpus count in
this document—tests enumerate the committed directories and recipes below.

## Node ID Formula

The symbol-node helper computes:

```text
sha256("{filePath}:{kind}:{name}:{line}") -> hex -> first 32 chars
id = "{kind}:{hash32}"
```

Rust mirrors this in `codegraph_core::node_id::generate_node_id()`.

Inputs are part of the compatibility contract:

- `filePath`: project-relative path with `/` separators, for example
  `src/app.ts`.
- `kind`: the serialized `NodeKind::as_str()` value, for example `function`,
  `class`, `method`, or `import`.
- `name`: the exact extracted name. Import nodes use the module specifier, for
  example `./math`.
- `line`: 1-based start line. The tree-sitter call site passes
  `node.startPosition.row + 1`.

Same-kind, same-name declarations on one line (a getter/setter pair) hash to
the same id. Since extraction version 15 the first one, in extraction order,
keeps it, and every later declaration at a different column appends
`:{column}`, its zero-based UTF-16 column — the column unit upstream uses, not
tree-sitter's byte column (`NodeIdAllocator`, upstream #1349). Revisiting the
same declaration yields the same id, so a declaration that collides with
nothing keeps exactly the id above.

## File Node Special Case

Tree-sitter file nodes do not call `generateNodeId()`. The tree-sitter file-node special case uses the literal ID:

```text
file:{filePath}
```

The mini golden data verifies this for all three file nodes, for example
`file:src/app.ts`. Non-file nodes in the same golden set, including imports, use
the hashed `{kind}:{32hex}` form.

Some custom extractors call `generateNodeId(..., 'file', ..., 1)` for their own
file-like nodes; that is a separate custom-extractor path and is not the
tree-sitter file node represented in the mini golden.

## Content Hash Formula

The content hash (`hashContent`)
stores a full lowercase SHA-256 hex digest of the file content in
`files.content_hash`.

Rust mirrors this in `codegraph_core::node_id::hash_content()`. The test fixture
hashes are cross-checked against:

```bash
sqlite3 reference/golden/mini/colby.db \
  "select path,content_hash from files order by path;"
```

## Oracle Tiers

### Tier-1: Byte-identical

Tier-1 fields must match the reference output byte-for-byte and are allowed to
fail tests on any mismatch:

- `nodes` rows, excluding inherently time-varying `updated_at`.
- Node IDs, including the `file:{path}` tree-sitter file-node special case.
- `files.content_hash` values.
- SQLite schema and FTS5 schema/triggers/indexes captured from `.schema`.

### Tier-2: Multiset-identical

Tier-2 data may be compared as unordered multisets when insertion order or rowid
allocation is not semantically stable:

- `edges` keyed by `(source, target, kind)` plus relevant metadata.
- `unresolved_refs` keyed by `(from_node_id, reference_name, reference_kind)` and
  source location.

### Tier-3: Allowlisted behavioral parity

Tier-3 output can differ only when the difference is intentionally documented in
`KNOWN_DIFFS.md`:

- Query output formatting.
- MCP response formatting and summaries.
- Other presentation-layer or non-deterministic fields that preserve semantics.

## Determinism Statement

Node IDs are Tier-1 deterministic. Given the same relative path, serialized
`NodeKind`, extracted name, and 1-based start line, Rust must produce exactly the
same bytes as the reference. The golden test in `crates/codegraph-core/src/node_id.rs`
loads all 13 real nodes from `reference/golden/mini/colby.nodes.json` and proves
that every ID reproduces.

## Harness

The executable oracle lives in `crates/codegraph-bench/src/oracle/` and is the
library entry point for later cross-implementation runs. Later tasks should call:

```rust
codegraph_bench::oracle::assert_equivalent(rust_db, golden_dir)
```

For the current mini fixture:

```bash
cargo test -p codegraph-bench --test equivalence -- --nocapture
```

### Regenerating goldens

Canonical fixture files are committed under `reference/golden/<corpus>/`:

- `nodes.json`
- `edges.json`
- `refs.json`
- `files.json`
- `schema.sql`

Every corpus except `mini` is re-indexable and is regenerated with one recipe:
copy its source corpus from `crates/codegraph-bench/fixtures/<corpus>/` into a
clean directory, index it with the current binary
(`CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1 codegraph init`), commit the produced
database as `reference/golden/<corpus>/colby.db`, and dump the canonical
artifacts from that same database with `bench --gen-golden`. Never hand-write a
golden. `scripts/regen-goldens.sh` runs exactly that recipe:

```bash
cargo build --locked --release -p codegraph-rs -p codegraph-bench
scripts/regen-goldens.sh --check                 # every corpus; exit 1 on any difference
scripts/regen-goldens.sh --check cpp go          # only the named corpora
scripts/regen-goldens.sh --write cpp             # rewrite colby.db + artifacts of cpp only
scripts/regen-goldens.sh --mini-transplant       # mini; see "Mini schema rebuild" below
scripts/regen-goldens.sh --mini-resolve          # mini; see "Mini resolution regeneration" below
```

`--check` writes nothing into the repository; `--write` writes only under
`reference/golden/<named corpus>/`. Both use `target/release/codegraph` and
`target/release/bench` unless `CODEGRAPH_BIN` / `BENCH_BIN` say otherwise, and
work in `mktemp` scratch directories that are removed on exit.

The same comparison runs in the test suite:
`cargo test -p codegraph-rs --locked --test golden_reextract` indexes every
re-indexable corpus with the test build of the binary and fails, naming the
changed artifacts and the canonical row diff, when extraction or resolution
output moved without its golden being regenerated. `equivalence.rs` (below)
only proves that each committed `colby.db` agrees with its own JSON; it never
runs the extractor.

To dump a single database by hand (for example while investigating a diff):

```bash
cargo run -p codegraph-bench --bin bench -- \
  --gen-golden reference/golden/mini/colby.db reference/golden/mini
```

#### Regeneration log

Every intentional golden change is recorded here with the commit, the corpora
and artifacts it changed, why the graph change is intended, and the command
that regenerated it. Older regenerations are described in each corpus section.

| Commit                                                                                                  | Corpus                                                                                                                   | Artifacts                                                                                     | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Command                                                                                                                                                                      |
| ------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `test(bench): add C#, Java, Swift, ObjC, PHP, Vue, Svelte, Python-bases and CommonJS corpora`           | csharp, java, swift, objc, php, vue, svelte, python_bases, commonjs                                                      | all (new corpora)                                                                             | baseline capture of the current extraction and resolution, including the misses later commits correct                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write csharp java swift objc php vue svelte python_bases commonjs`                                                                               |
| `test(bench): add router, server, mobile and synthesis corpora`                                         | routers, servers, mobile, synthesis                                                                                      | all (new corpora)                                                                             | baseline capture of today's framework and synthesis output ahead of the framework resolvers and synthesis passes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write routers servers mobile synthesis`                                                                                                          |
| `test(bench): seed the PHP, CommonJS and mobile corpora with the shapes W0-06 requires`                 | php, commonjs, mobile                                                                                                    | all                                                                                           | baseline capture of a `static::` call, `require().member` and a Flutter `pubspec.yaml` app; each adds rows only, no existing row changes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write php commonjs mobile`                                                                                                                       |
| `feat(store): add schema 9 for synthesis inputs and move the extraction version to 22`                  | every corpus, plus `reference/golden/colby.schema.sql`                                                                   | `schema.sql`, `colby.db`                                                                      | schema 9 adds the `synthesis_inputs` table and the `idx_edges_synthesis_site` index; the canonical JSON of every corpus is unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write <every re-indexable corpus>`, then `scripts/regen-goldens.sh --mini-transplant`                                                            |
| `perf(store): keep resolved references so sync re-resolves dependents without re-extracting them`       | every corpus, plus `reference/golden/colby.schema.sql`                                                                   | `schema.sql`, `colby.db`                                                                      | schema 10 adds the `resolved_refs` table and its two indexes, and each reference resolution takes out of `unresolved_refs` now moves there, so every `colby.db` also holds its resolved references; the canonical JSON of every corpus is unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write <every re-indexable corpus>`, then `scripts/regen-goldens.sh --mini-transplant`                                                            |
| `fix(watch): rescan the project when the watcher may have lost events`                                  | mcp                                                                                                                      | `initialize.json`                                                                             | the server instructions now say that a burst of changes, or a sign that the operating system dropped file events, makes the watcher re-scan the whole project, that responses can start with the RECOVERING banner until that catch-up commits, and that renames never need a rebuild (sunerpy/codegraph-rust#269); the fixture's `instructions` string gains that one sentence, the rest of the fixture is unchanged, and no graph artifact moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | edited with `crates/codegraph-mcp/src/instructions.rs`; `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` requires the instructions byte-identical |
| `fix(resolve): never offer import statements as name-match candidates`                                  | csharp, erlang, java, mobile, php, python, python_bases, routers, ruby, rust, servers, swift, synthesis, typescript, vue | `edges.json`, `refs.json` (ruby: `edges.json` only), `colby.db`                               | an import statement is not a definition (upstream #965): every `imports` edge exact name matching bound to an import node goes, all but one to the file's own statement, and its ref stays unresolved; PHP `use App\Field;` binds `namespace App\Field` instead, and Ruby `require_relative "logger"` falls through to the fuzzy match `class Logger`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write csharp erlang java mobile php python python_bases routers ruby rust servers swift synthesis typescript vue`                                |
| `fix(extract): store the sniffed language on the file row`                                              | cpp, objc                                                                                                                | `files.json`, `colby.db`                                                                      | a `.h` header promoted to C++ or Objective-C by its content records that language on its file row, as its nodes already did (G15): `plain_derived.h` and `ue_actor.h` become `cpp`, `Sources/Base.h` becomes `objc`; no node, edge or reference changes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write cpp objc`                                                                                                                                  |
| `feat(extract): extract C# base lists`                                                                  | csharp, servers                                                                                                          | `edges.json` (csharp), `refs.json` (servers), `colby.db`                                      | every `base_list` entry is an `extends` ref (G1, upstream `b712e4de`): csharp `Store : BaseStore, IStore` gains `extends BaseStore` and `implements IStore`; servers' `UsersController : ControllerBase` parks the out-of-repo base as unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write csharp servers`                                                                                                                            |
| `feat(extract): emit instantiations for object creation and literal construction`                       | csharp, go, java, php, rust, servers, synthesis                                                                          | `edges.json`, `refs.json`, `nodes.json`/`files.json` (java), `colby.db`                       | object creation and literal construction yield `instantiates` (G2, upstream INSTANTIATION_KINDS): Java/C#/PHP `object_creation_expression`, Go `composite_literal` (package qualifier kept), Rust `struct_expression`, Scala `instance_expression`; a Java anonymous class `new Runnable() { ... }` becomes class `<Runnable$anon@24>`, which extends `Runnable` and owns `run`, so `run`'s call to `helper` now leaves `run`; out-of-repo types (`ArrayList`, `gin.H`) and PHP `new self()`/`new static()` park unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write csharp go java php rust servers synthesis`                                                                                                 |
| `feat(extract): type-annotation references for Rust and Go`                                             | go, rust, servers, synthesis                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | parameter and return types of Rust and Go functions and methods are `references` (G3, upstream TYPE_ANNOTATION_LANGUAGES), with upstream's shared builtin set skipped (Go `int`, `error`, ...): rust `make_bits` references union `Bits`, go `ComputePay` references `Payroll`; `Self`, `Option`, `Result` and framework types (`Router`, `HttpResponse`, gin `Context`) park unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write go rust servers synthesis`                                                                                                                 |
| `feat(extract): type-annotation references for Java, Kotlin and Scala`                                  | java, kotlin, mobile, servers, synthesis                                                                                 | `edges.json`, `refs.json`, `colby.db`                                                         | parameter and return types are `references` (G3): Java through the grammar's fields (a field's type too, a qualified name by its last segment), Kotlin through kotlin-ng's unnamed parameter and return types (an extension receiver is not one), Scala through every curried parameter list, the return type and type-parameter bounds: java `Main::build` references `Square`, servers' `UserController::userService` references `UserService`; framework and standard types (`Action`, `Promise`, `ApplicationEventPublisher`, `Map`, `Result`) and Kotlin type parameters (`T`) park unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write java kotlin mobile servers synthesis`                                                                                                      |
| `feat(extract): type-annotation references for C#, Swift, Dart and PHP`                                 | csharp, mobile, servers                                                                                                  | `edges.json`, `refs.json`, `colby.db`                                                         | annotated types are `references` (G3): C# type positions only (a property's `type`, a method's `returns`, a field's declaration type, each parameter's `type`; `predefined_type` skipped, a qualified name by its last segment), Swift parameter and return types, Dart signatures, PHP parameter and return hints (primitives and pseudo-types skipped); a Swift composition continued on an `&` line keeps its types (#2108's residue). csharp `Store::Map` and `Store::map` reference `TypeMap`; `User::Make`'s `Store` binds the same-named constructor `Store::Store` until C# type positions take only type candidates (#2121, W4-CS-01); framework types (`IActionResult`, `BuildContext`, vapor's `Request`) park unresolved                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write csharp mobile servers`                                                                                                                     |
| `feat(extract): Objective-C message sends and interface supertypes`                                     | mobile, objc                                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | a message send is a call named by its full selector (G5, upstream `61153f96`): a `self`/`super` receiver leaves the bare selector, so `[self ping]` and `[super ping]` reach `Base::ping`; another receiver is written before it (`Base.new`, `greeter.greet:`), a class receiver also references the class (it replaces the `instantiates` the receiver-named call used to get), and a unary message to a class factory keeps the chain (`Greeter.alloc().init`); `@interface Sub : Base <Doer>` extends `Base` and implements `Doer`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write mobile objc`                                                                                                                               |
| `feat(extract): Python class bases`                                                                     | python_bases                                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | each identifier or dotted base of a Python class is an `extends` ref (G6, upstream v1.0.1); `metaclass=` and subscripted generics are not: `User` extends `Base` and `Mixin`, `Admin` extends `User`, and the metaclass's own base `type` parks unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `scripts/regen-goldens.sh --write python_bases`                                                                                                                              |
| `feat(extract): PHP extends and implements`                                                             | php, servers                                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | a PHP `base_clause` is `extends` and a `class_interface_clause` is `implements`, every listed name by its last `\` segment (G7): `Controller` extends `App::Base`, `FirstName` and `Registry` extend `App\Field::Base`, `FirstName` implements `Renders`; framework bases (`TestCase`, laravel `Controller`, drupal `ControllerBase`) park unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write php servers`                                                                                                                               |
| `feat(extract): delegate Vue SFC scripts to the TypeScript extractor`                                   | routers, vue                                                                                                             | all, `colby.db`                                                                               | each `<script>` block is extracted by the TypeScript or JavaScript extractor at its file lines (G8, upstream vue-extractor.ts): function bodies' calls (`go` calls `helper` and `increment`), top-level constants (`msg`, nuxt `route`, `id`) and their initializers' calls, and import nodes now appear; a function's qualified name is the TypeScript extractor's (`go`, not `App.vue::go`), node ids unchanged. The block's top-level imports lose their ref until the next commit folds the block into the file                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write routers vue`                                                                                                                               |
| `fix(extract): fold SFC scripts into the component's file node`                                         | routers, svelte, vue                                                                                                     | all, `colby.db`                                                                               | an SFC has one file node, `file:<path>`, holding its component (G9, upstream #2268); the component holds what a script holds at its top level; a per-instance script's (`<script setup>`, a Svelte instance script) top-level calls, a top-level constant's initializer's included, are the component's, while imports and a module-level script's calls stay with the file: svelte `Widget` calls `doSetup` and `formatLabel`, vue `App` calls `helper`, `App.vue` imports `Counter.vue`, `helper` and `useCounter`. New `file:` nodes only, every existing node id unchanged (OD-5)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write routers svelte vue`                                                                                                                        |
| `feat(extract): Go struct and interface embedding`                                                      | synthesis                                                                                                                | `edges.json`, `colby.db`                                                                      | a Go struct's unnamed field and an interface's lone named type are `extends` refs (G10, upstream `1244c621`, #2397), `pkg.T` by `T` and `T[X]` by `T`, predeclared types skipped: `MemStore` extends `base`, `Store` extends `Getter`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write synthesis`                                                                                                                                 |
| `fix(extract): keep the receiver of Ruby method calls`                                                  | ruby, servers                                                                                                            | `edges.json`, `refs.json`, `colby.db`                                                         | a Ruby call with a receiver is named `receiver.method` (G11, upstream #2147's extraction half): `self`/`super` leave the bare name, a constant receiver is also a reference, `Foo.new` stays an instantiation. `Formatter.shout` now resolves by qualified name and references `Formatter`; `message.upcase` and rails `Rails.application.routes.draw` keep their receivers; `@logger.log` no longer resolves by its bare name to `Logger::log` and parks unresolved, as upstream leaves an instance-variable receiver                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write ruby servers`                                                                                                                              |
| `fix(extract): keep the scope of C++ qualified calls`                                                   | cpp                                                                                                                      | `edges.json`, `colby.db`                                                                      | a C++ call keeps the scope it is written with (G13): `ns::compute()` is recorded as `ns::compute` and binds `ns::compute` by its qualified name (it bound by exact name before), and `simulator::ManifestStartup::Apply(1)` by its full path (the partial `ManifestStartup::Apply` match before); a call from the global scope, `::f()`, is recorded as `::f`, which the resolver leaves unresolved. Two edges change their `resolvedBy` or confidence; nodes, refs and files are unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write cpp`                                                                                                                                       |
| `feat(extract): same-file value references for TypeScript, JavaScript, Go and Python`                   | mobile                                                                                                                   | `edges.json`, `colby.db`                                                                      | a symbol has a `references` edge, `{"valueRef": true}`, to a distinctively named constant or variable of its own file that it reads (upstream #895, #897): rn `listen` reads `PICTURE_TAKEN` and expo-modules `hello` reads `HelloModule`. Edges only: nodes, refs and files are unchanged, and every other corpus is identical                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `scripts/regen-goldens.sh --write mobile`                                                                                                                                    |
| `feat(extract): static member reads`                                                                    | csharp, swift                                                                                                            | `refs.json`, `edges.json`, `colby.db`                                                         | a read through a type, a static member or an enum value, references the type (G4, upstream `STATIC_MEMBER_LANGS`): csharp `new Store(Console.Out)` parks `Console` unresolved, and swift `Client::run` references enum `API` through `API.DependencyController.GetRoute.query()`. Nodes unchanged; the other corpora hold no such read                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write csharp swift`                                                                                                                              |
| `feat(extract): same-file value references for PHP, Scala, Rust, Ruby, C and Pascal`                    | cpp, synthesis                                                                                                           | `nodes.json`, `edges.json`, `files.json`, `colby.db`                                          | value references reach six more languages (upstream #897), and the values they read become nodes: a C file-scope initialized, pointer or array declaration (cpp `plain_header_negatives.h` `header_text`, synthesis `c/src/ops.c` `ops`, both constants; the header stays C), a Ruby constant, a Rust module `const`/`static`, a PHP file-scope `const`, a Pascal unit `const`; a Scala `object` value is a constant, no longer a field (OD-5, node id changes; no corpus has one). Neither new constant is read by name, so no value reference is added                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write cpp synthesis`                                                                                                                             |
| `feat(extract): same-file value references for Java, C#, Kotlin, Swift and Dart`                        | servers, swift                                                                                                           | `nodes.json`, `edges.json`, `files.json`, `colby.db`                                          | value references reach the last five languages (upstream #897), and the values they read become nodes: a Swift stored property (servers vapor `Package.swift` `let package` a constant; swift `HomeView::title`, `Client::cache`, `Cache::imageCachedType` fields), a Kotlin property, a Dart `static_final_declaration`. A Java `static final` and a C# `const` / `static readonly` field is a constant, no longer a field (OD-5, node id changes; no corpus has one). No value reference is added: none of these is read by a distinctive name                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write servers swift`                                                                                                                             |
| `fix(extract): C++ scoped reads reference the type they read through`                                   | cpp                                                                                                                      | `edges.json`, `colby.db`                                                                      | a C++ read through a capitalized scope references it (G4): tree-sitter-cpp writes every scope as a `namespace_identifier`, which upstream's static-member pass never reads, so its C++ reads linked nothing. `run_manifest` now references `simulator::ManifestStartup` through `simulator::ManifestStartup::Apply(1)` (the inner path's scope; the call itself stays the call's). Nodes and refs unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write cpp`                                                                                                                                       |
| `fix(resolve): an imports reference binds the file it names, never its own import statement`            | arkts, mini, mobile, objc, python_bases, routers, servers, svelte, typescript, vue                                       | `edges.json`, `refs.json` (routers: `edges.json` only), `colby.db`                            | an `imports` reference never binds its own import statement (upstream #2392): all 34 `qualified-name` edges from a file to its own `import` node go (17 TS/JS/TSX, 6 Python, 4 Objective-C, 3 Vue, and one each for ArkTS, Dart, Go and Svelte); a JS-family module path names a file (#2263), so 16 of them become `import` edges to the file the path resolves to, and 18 park unresolved: `./missing.js`, `../foo`, `Foundation/Foundation.h`, `package:flutter/material.dart`, three iOS headers, Python `.models`/`.user`/`.base`/`django.urls`/`django.http`/`.`, `github.com/gin-gonic/gin`, and the Vue and Svelte relative paths, which upstream's JS path rule does not cover either; two `file-path` edges (0.7) become `import` edges (0.9): routers' `../views/Home.vue` keeps its target, and typescript's `./collision.js` moves from `collision.js` to `collision.ts`, the file `viaCollision()` already resolved to; mini also gains the unresolved `function_ref` `this.value`, see [Mini resolution regeneration](#mini-resolution-regeneration-od-4) | `scripts/regen-goldens.sh --write arkts mobile objc python_bases routers servers svelte typescript vue`, then `scripts/regen-goldens.sh --mini-resolve`                      |
| `fix(resolve): out-of-repo and namespace receivers never reach S2/S3`                                   | commonjs, routers, servers                                                                                               | `edges.json`, `refs.json`, `colby.db`                                                         | a name the file binds from a package outside the repository names nothing in it (upstream #2120, #2134): commonjs `request(createApp())` and servers `express()` no longer bind the `const request = require('supertest')` / `const express = require('express')` binding they call through, and routers' Angular `@Component(...)` (from `@angular/core`) no longer binds, as a call and as a decorator, the React app's `Component` function in `Team.tsx` (a cross-language 0.5 guess); all four park unresolved                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write commonjs routers servers`                                                                                                                  |
| `fix(resolve): fuzzy matching ignores case only where the language does`                                | ruby                                                                                                                     | `edges.json`, `refs.json`, `colby.db`                                                         | the last-resort fuzzy match compares names exactly outside PHP, Pascal and CFML (upstream #2139), and a fuzzy `instantiates` never names a method (#2141 c): ruby's `require_relative "logger"` no longer fuzzy-matches `class Logger` (the fallback the `never offer import statements` row above left it) and parks unresolved, as upstream's does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write ruby`                                                                                                                                      |
| `fix(resolve): S1 walks declared supertypes; S3 skips dispatched handlers, test doubles and the caller` | python_bases                                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | a call through a class name reaches the class method the class inherits, by the supertypes its declaration head names (upstream #2180): python_bases' `User.create()` in `pkg/service.py`, the classmethod `User` inherits from `Base`, now resolves to `Base::create` (`qualified-name`, 0.8) instead of staying unresolved; the Strategy 3 rules of #2175, #2197 and #2221 move nothing in the corpora                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write python_bases`                                                                                                                              |
| `feat(resolve): a call reaches the overload its arguments fit`                                          | csharp, swift                                                                                                            | `edges.json`, `colby.db`                                                                      | a call reaches the same-owner overload its argument count fits, defaults and varargs counted, and in Swift the one its argument labels spell (upstream #2212, #2213, #2238, #2241): csharp `Log(message) => Log(message, 0)` and swift `store(key:)`'s `store(key: key, value: 0)` move from the caller itself to the two-parameter overload, and swift `cache.store(key: "a")` in `Client::run` from `store(key:value:)` to `store(key:)`; only the targets move                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write csharp swift`                                                                                                                              |
| `feat(resolve): follow functions destructured from call results`                                        | commonjs, synthesis, vue                                                                                                 | `refs.json`, `edges.json` (vue), `colby.db`                                                   | a module-scope destructuring declaration's initializer runs (upstream #2357): commonjs `const { setCharset } = require('../lib/app')` and `const { default: Service } = require('./service')` and synthesis `const { EventEmitter } = require('events')` gain the file's `require` call ref (unresolved, like every `require`), and vue's `<script setup>` `const { count, increment } = useCounter(0)` its component's import edge to `useCounter`; a bare call through a name destructured from a call's result reaches what the callee returns under that key (upstream #2163): vue's `increment()` in `go` moves from unresolved to `useCounter::increment` (instance-method)                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write commonjs synthesis vue`                                                                                                                    |
| `feat(extract): CommonJS requires import their files`                                                   | commonjs, servers                                                                                                        | `edges.json`, `colby.db`                                                                      | a local `require('./x')` is a file-level `imports` edge to that file (upstream #2263): commonjs gains eight (`require('../')` from `test/` reaches the root `index.js`, #2189) and servers' `require('./routes/users')` one; calls through require bindings follow CommonJS exports (upstream #2189, #2433): `require('./util').wrap` in `chain.js` moves from the local constant to `util.js::wrap`, `createApp()` through `require('../')` to `index.js`'s `app` (its `module.exports = app`), and `setCharset` and `new Service()` keep their targets, now resolved by import                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write commonjs servers`                                                                                                                          |
| `feat(extract): every named object literal owns its members`                                            | typescript                                                                                                               | `edges.json`, `colby.db`                                                                      | a named object literal owns its function members, exported or not, in a function or an IIFE, or hung on a path, and a module-scope literal's other values run where it is written (upstream #2363, #693): typescript `namespace.ts`'s `nested: { run() { helper(); } }` value was walked by nothing, and its `helper()` call is now the constant `api`'s (one `calls` edge, `exact-match`); no node or reference changes, as every other literal in the corpora is a module-scope one whose members already had nodes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write typescript`                                                                                                                                |
| `feat(extract): Vue Options API members and template calls`                                             | vue                                                                                                                      | all, `colby.db`                                                                               | an Options API component's functions are method nodes of the component (upstream #2140): vue `Counter.vue` gains `data`, `doubled`, `bump` and `mounted` with their `contains` edges; `bump` now makes the `helper()` call the file made, and `mounted`'s `this.bump()`, unresolved from the file, reaches `bump`. Template calls (upstream #2357 b) add none here: <span v-pre>`{{ total }}`</span> reads a value and `@click="bump"` names a handler                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write vue`                                                                                                                                       |
| `feat(resolve): Python imports follow package re-exports and module members`                            | python_bases                                                                                                             | `edges.json`, `refs.json`, `colby.db`                                                         | a Python name imported from a package follows the package's named and star re-exports to its definition, three modules deep, and so does a module member used through an imported module (upstream #2247, #2248): python_bases' `from .models import User` in `pkg/__init__.py` and `from pkg.models import User` in `pkg/service.py`, both re-exported by `pkg/models/__init__.py`'s `from .user import *`, keep their `imports` edges to `User`, now bound by `import` instead of `exact-match` (0.9 both), and `models.User()` after `from pkg import models`, unresolved before, now instantiates `User` (`import`, 0.85); parenthesized from-imports and `pkg.mod.Cls` through `import pkg.mod` (#2291 b, c) move nothing in the corpora                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write python_bases`                                                                                                                              |
| `feat(resolve): pytest fixtures type parameters; Django managers; keyword arguments are not bindings`   | python_bases                                                                                                             | `edges.json`, `colby.db`                                                                      | a pytest test's parameter is the class its in-reach fixture returns (upstream #2228): python_bases' `test_admin(admin)` in `tests/test_service.py` takes `Admin()` from the `admin` fixture of `tests/conftest.py`, so its `admin.run()` call keeps its target `Admin::run` but is typed (`instance-method` 0.9) instead of guessed from the receiver's name (0.8); the Django manager and keyword-argument rules (#2175, #2169 Python parts) move nothing in the corpora                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write python_bases`                                                                                                                              |
| `feat(extract): types defined in variable declarations`                                                 | cpp                                                                                                                      | `nodes.json`, `edges.json`, `files.json`, `colby.db`                                          | a struct, union or enum defined in a declaration's type is a node (upstream #2446), and an unnamed one takes the name of the first variable the declaration declares: `union_agg.c:8` `union { int q; } anon_var;` is `union anon_var`, contained by its file; no other node, edge or reference changes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write cpp`                                                                                                                                       |
| `feat(resolve): typedef and using-alias receivers`                                                      | cpp                                                                                                                      | `nodes.json`, `colby.db`                                                                      | a C or C++ `type_alias` node records its declaration as written in `signature` (KEEP-RUST, owner 2026-10-12: upstream records no aliased type; a sync compares it to tell an alias that names another type): `attr_macro.c`'s `UINT32` gains `typedef unsigned int UINT32`. Receivers declared through an alias (upstream #2399) move no golden edge: no corpus calls through one                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write cpp`                                                                                                                                       |
| `feat(resolve): base classes by C++ name lookup`                                                        | cpp, synthesis                                                                                                           | `edges.json`, `refs.json` (synthesis), `colby.db`                                             | a C or C++ base is resolved only by C++ name lookup (upstream #2407): every cpp `extends` edge keeps its target and is now `qualified-name` at 0.9 (it was `exact-match` 0.9 or `qualified-name` 0.95); and every entry resolves imports and supertypes before the rest (upstream #1789's prerequisite phase), so synthesis's Go `Use(s Store)`'s `s.Get("a")` reaches `Getter::Get` through `Store`'s embedded `Getter`, its parked `s.Get` ref gone                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write cpp synthesis`                                                                                                                             |
| `fix(resolve): Java bare calls, outside imports and type names by package`                              | java                                                                                                                     | `edges.json`, `refs.json`, `colby.db`                                                         | a bare Java call reaches only a method of a class around it, of a supertype their heads name, or of a static import (upstream #2126): java's `MainTest.checks` calls `verify(service)` under `import static org.mockito.Mockito.verify;`, which no longer reaches `app.b::EmailVerificationService::verify` (the `calls` edge is gone and the reference stays parked, `MainTest.java:16`); outside imports (upstream #2195) and type-name visibility (upstream #2236) move nothing else in the corpora                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write java`                                                                                                                                      |
| `feat(extract): enum constant bodies`                                                                   | java                                                                                                                     | `nodes.json`, `edges.json`, `files.json`, `colby.db`                                          | a Java enum constant or Kotlin enum entry with a body of its own declares its members under the constant (upstream #2194): java's `Main.Op` gains `Op::ADD::apply` and `Op::SUB::apply` (contained by `ADD` and `SUB`), `ADD::apply` calls `Op::combine`, and `Main.java`'s node count goes from 15 to 17                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write java`                                                                                                                                      |
| `fix(resolve): C# type positions, namespace-scoped type names and block namespaces`                     | csharp, servers                                                                                                          | `nodes.json`, `edges.json`, `refs.json`, `files.json` (csharp), `colby.db`                    | a block `namespace X { … }` qualifies only its body (upstream #2220): csharp's `Nested.cs` gains the `Outer.Inner`, `JetBrains.Annotations` and `Second` namespace nodes, `Deep` and its methods become `Outer.Inner::Deep…` (`Shallow::Call` instantiates `Outer.Inner::Deep`), `Guard` is `JetBrains.Annotations::Guard` and `Two` `Second::Two` (`Nested.cs`'s node count goes from 9 to 12); the `using`s outside a block namespace are their file's, so `Store.cs`'s four and servers' `UsersController.cs`'s import nodes lose the namespace prefix and its file node holds them and their references; a C# type position names only a type (upstream #2121), so `User::Make`'s `Store` return and parameter types reference the class `App::Store`, not its constructor; namespace visibility (upstream #2216) moves nothing else in the corpora                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write csharp servers`                                                                                                                            |
| `feat(resolve): calls through declared members use the member type`                                     | csharp, servers                                                                                                          | `nodes.json`, `colby.db`                                                                      | a C# declaration without an access modifier is `public` in an interface and `internal` in a namespace or the file (upstream #2171): csharp's `IStore::Save` and servers' `Greeter` change visibility; calls through declared members, the receiver-word scorer's owner-only words and the standard-name rule move no edge in the corpora                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write csharp servers`                                                                                                                            |
| `feat(extract): C# accessor bodies, initializers and target-typed new`                                  | csharp                                                                                                                   | `edges.json`, `colby.db`                                                                      | a C# property's accessor bodies and expression body, and each field declarator's initializer, are walked as that member (upstream #2345, #2348): csharp's `Store::Count` (`get { return Measure(); }`) and `Store::Size` (`=> Measure()`) call `Store::Measure`, the field `seed` (`= Seed()`) calls `BaseStore::Seed`, and `map` (`TypeMap map = new();`, a target-typed `new()`) instantiates `App.Support::TypeMap`; a constant is no longer a type position's candidate, which moves no edge in the corpora                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `scripts/regen-goldens.sh --write csharp`                                                                                                                                    |
| `feat(extract): CFML container tags, cfinterface, cfscript-in-tag re-parse and cfquery`                 | cfml                                                                                                                     | `nodes.json`, `edges.json`, `colby.db`                                                        | a tag `<cfcomponent>` spans to its close tag (upstream #2296's tag walk): cfml's `Widget.cfm::Widget` ends at line 5, not 1; a bare-script `extends` is recorded at its attribute value, as upstream records it: `Gadget.cfs::Gadget`'s `extends` edge to `Base` moves from column 0 to 18. The corpus has no `<cfscript>`, `<cfquery>`, `<cfinterface>`, container-wrapped function, component path or typed receiver, so nothing else moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write cfml`                                                                                                                                      |
| `fix(resolve): Swift call shapes, type paths, typed properties and labels`                              | swift                                                                                                                    | `edges.json`, `colby.db`                                                                      | a Swift call through a type path keeps the path and lands on the type it names (upstream #2118): swift's `Client::run` still calls `API::DependencyController::GetRoute::query`, now by the type-path rule at confidence 0.9 instead of 0.85. The corpus's bare `min(1, 2)` reaches no project member before or after, and `cache.store(…)` already reached `Cache::store`, so nothing else moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write swift`                                                                                                                                     |
| `feat(extract): Go type aliases, defined types and standalone doc comments`                             | go, synthesis                                                                                                            | go: `nodes.json`, `colby.db`; synthesis: `nodes.json`, `edges.json`, `files.json`, `colby.db` | a type declared on its own takes the comment above `type` (upstream #2438): go's `generator.go::Emitter` gains its docstring; a `type A = B` alias is a node that references the type it names (upstream #2417) and a defined type references the types it is defined from (upstream #2441): synthesis's `go/store/store.go` gains `type_alias Alias` (contained by its file) and the `references` of `Alias` and `Defined` to `MemStore`. Nothing else moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write go synthesis`                                                                                                                              |
| `fix(resolve): PHP bare calls are functions; namespace-qualified names resolve exactly`                 | php                                                                                                                      | `edges.json`, `refs.json`, `colby.db`                                                         | a PHP call written without a receiver is a function call (upstream #2103, #2141): php's `Controller::show` call `'label' => trans('title')` moves from the method `LocaleDefinition::trans` to the function `trans` in `src/Util/helpers.php`; a class name written with a namespace resolves to that class (upstream #2286): `Field\FirstName::make()` under `use App\Field;` now reaches `App\Field::FirstName::make` (import, 0.95) and leaves `refs.json`. The corpus's other class names already named their visible class, so nothing else moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write php`                                                                                                                                       |
| `fix(resolve): case-insensitive name prefilter for PHP, Pascal and CFML`                                | php                                                                                                                      | `edges.json`, `refs.json`, `colby.db`                                                         | PHP, Pascal and CFML names ignore case, so a name in another case passes the pre-filter (upstream #2141): php's `Controller::show` call `formatprice(300)` now reaches the function `formatPrice` (fuzzy, 0.5) and leaves `refs.json`. The cfml corpus has no name written in another case, so nothing else moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write php`                                                                                                                                       |
| `feat(resolve): Dart getter reads, type positions and initializer calls`                                | mobile                                                                                                                   | `edges.json`, `colby.db`                                                                      | a `const` constructor call calls the class it names (W4-DART-03; KEEP-RUST: this grammar writes the class in the call's `type`, where the call's name was never read): the Flutter `main`'s `runApp(const HelloApp())` instantiates `HelloApp` at the `const`, where it referenced `HelloApp` as a type at the name; nodes, refs and files are unchanged, and the dart corpus, whose extension type has no getter read, initializer or body type, is identical                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `scripts/regen-goldens.sh --write mobile`                                                                                                                                    |
| `feat(resolve): type the later links of Dart call chains`                                               | dart, mobile                                                                                                             | `nodes.json`, `colby.db`                                                                      | a Dart function's or method's return type is the last name of the type its signature writes (W4-DART-03b; KEEP-RUST: this grammar holds it in the signature's `return_type` field, where the extractor never looked, so every Dart return type was empty): the dart corpus's extension type getters `MetersT::km` and `Widget::half` return `double`, mobile's `greeting` returns `String` and `HelloApp::build` returns `Widget`; edges, refs and files are unchanged, as neither corpus writes a later link of a call chain                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write dart mobile`                                                                                                                               |

#### v0.56.0 regeneration log

The golden changes of the v0.56.0 follow-up program, in commit order.

| Commit                                                                                             | Corpus             | Artifacts                                                         | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Command                                              |
| -------------------------------------------------------------------------------------------------- | ------------------ | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| `feat(resolve): framework edges name their resolver`                                               | godot, routers     | `edges.json`, `colby.db`                                          | an edge a framework resolver made names it in `metadata.framework` (upstream #2159): godot's four autoload calls name `godot`, and routers' one Vue-resolved call (the Next.js `Dashboard`'s `useRouter()`, read as a Nuxt auto-import of its own) names `vue`; no edge, node or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write godot routers`     |
| `fix(react): hooks and contexts prefer own-file declarations and imports; typed styled components` | routers, synthesis | `nodes.json`, `edges.json`, `colby.db`                            | the React resolver reads `.tsx`/`.jsx` files, and only for routes (upstream #841): routers gains the Next.js page routes of its `.tsx` pages (`/`, `/dashboard`, `/legacy`) and the data router's `/` route in `main.tsx`, with its `references` edge to `Layout`; synthesis loses the regex `hook:` node that duplicated the tree-sitter `useCartStore` constant. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `scripts/regen-goldens.sh --write routers synthesis` |
| `fix(nestjs): conventions stay in their feature; global prefix and versioning`                     | servers            | `nodes.json`, `colby.db`                                          | a NestJS route is named by the path a request takes to it, with its app's global prefix and URI version (upstream #2117): the fixture's `setGlobalPrefix('api')` and `defaultVersion: '1'` rename `GET /users/:id` to `GET /api/v1/users/:id`; the route keeps its id and qualified name, and no other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write servers`           |
| `fix(vue): Nuxt routes only in Nuxt apps; a page route references its component`                   | routers            | `nodes.json`, `edges.json`, `colby.db`                            | Nuxt's file routes are a `nuxt` resolver's, read only in a Nuxt app (upstream #2130): the Nuxt app's top-level `pages/index.vue` is `/` (its route id moves from `/index`), and each page route `calls` its own file's component (#2267), the fixture's two pages two new `framework` edges; no other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Next.js file routes split from React`                                              | routers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | Next.js's file routes are a `nextjs` resolver's, as upstream F3 split them out of React: the three page routes take upstream's ids (`route:<file>:<path>`, line 1, exported) and gain a `calls` edge to their default export; `app/api/auth/route.ts` becomes the endpoint `GET /api/auth`, referencing its `GET`; the `Dashboard` page's `router.push('/')`, an unresolved reference before, becomes a `navigates` edge to the `/` page with its `href` and `navMethod`. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Expo Router`                                                                       | routers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | Expo Router's screens and API routes are an `expo-router` resolver's (upstream F2, #2135): the Expo app's `/` and `/settings` screens appear with `calls` edges to their components, `app/api/hello+api.ts` becomes the endpoint `GET /api/hello` referencing its `GET`, and the index screen's `router.push('/settings')`, an unresolved reference before, becomes a `navigates` edge. The React Router app's `navigate('/')` stays unresolved: a call matches only its own Expo app's screens. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): React Router routes and navigation`                                                | routers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | React Router's routes are read by upstream's structural scanner and its navigation calls are a `react-router` resolver's (upstream F4): in `main.tsx` the data router's `{ index: true, element: <Home /> }` claims `/` (the route moves from the `path: '/'` object at line 7 to the index object at line 10) and renders inside `Layout` (a `references` edge with `layout: true`), the `team` child's `lazy: () => import('./pages/Team')` becomes the `/team` route rendering `Team` inside `Layout`, and `Nav`'s `navigate('/')` becomes a `navigates` edge to `/`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): TanStack Router routes and navigation`                                             | routers            | `nodes.json`, `edges.json`, `colby.db`                            | TanStack Router's routes are a `tanstack-router` resolver's (upstream F5): the TanStack app's `createFileRoute('/')` and `createFileRoute('/posts')` become the routes `/` and `/posts` (`route:<file>:<line>:<path>:tanstack`), each with a `calls` edge to the component it names (`Index`, `Posts`; React binds the name, as for every route of a `.tsx` file). The index's `<Link to="/posts">` is JSX, a link pass of W7-18. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Vue Router routes and navigation`                                                  | routers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | Vue Router's config routes and navigation are a `vue-router` resolver's (upstream F6): the Vue app's table becomes the routes `/`, `/about` and `/about/team` (`route:<file>:<line>:<path>:vue`), each with a `calls` edge to the view it names (`Home` through the router file's import of it, `About.vue` through its lazy import), and the `team` child references its parent's `About` as its layout (`layout: true`); `goAbout`'s `router.push('/about')`, an unresolved reference before, becomes a `navigates` edge to `/about`. The Nuxt index page's `navigateTo('/users/1')`, unresolved before, is now a navigation call the name filter lets through, and the Vue resolver answers it first as a Nuxt auto-import, an edge to its own caller, as colby does at `e8ddc4e2`. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Svelte resolver and SvelteKit routing`                                             | routers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | SvelteKit's pages are a `svelte` resolver's routes and their navigation a `sveltekit-router` resolver's (upstream F6, #2131): the SvelteKit app's `src/routes/+page.svelte` and `src/routes/(marketing)/about/+page.svelte` become the routes `/` and `/about` (`route:<file>:<path>:1`, the group dropped); the home page's `goto('/about')` in `about` and the `blog/[slug=slug]/+page.ts` loader's `redirect(307, '/')`, unresolved references before, become `navigates` edges to them with the `href` and `navMethod`; the home page's import of `$app/navigation`, unresolved before, binds to its own file, as colby does at `e8ddc4e2`. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Angular routes and the components they render`                                     | routers            | `nodes.json`, `edges.json`, `colby.db`                            | Angular's routes are an `angular-router` resolver's (upstream #2113): the Angular app's `app.routes.ts` array becomes the routes `/` and `/lazy` (`route:<file>:<line>:<path>:angular`), each with a `references` edge to `HomeComponent`, the `component` class through the file's import of it (import resolution) and the class the `loadComponent` import's `.then(m => m.HomeComponent)` takes as the resolver's own answer. The home page's `this.router.navigate(['/lazy'])` stays an unresolved reference: Angular navigation is a later commit's. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Angular navigation`                                                                | routers            | `edges.json`, `refs.json`, `colby.db`                             | Angular's navigation calls are the `angular-router` resolver's (upstream #2113): the home component's `this.router.navigate(['/lazy'])` in `open`, an unresolved reference before, becomes a `navigates` edge to the `/lazy` route with the `href` and `navMethod`. No other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): synthesis stage with incremental refresh`                                          | synthesis          | `edges.json`, `colby.db`                                          | the synthesis stage's emitter pass (upstream `eventEmitterEdges`): `js/src/events.js`'s `save`, which emits `saved`, gains a `calls` edge to `onSaved`, the handler `bus.on('saved', onSaved)` registers, with `provenance: "heuristic"` and `synthesizedBy: "event-emitter"`, `event: "saved"`, `registeredAt: "js/src/events.js:9"`. The field and closure-collection passes find no channel in the corpus; no other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): render, override and expect/actual synthesis`                                      | cpp, synthesis     | `edges.json`, `colby.db`                                          | the synthesis stage's structural dispatch passes (upstream `cppOverrideEdges`, `kotlinExpectActualEdges` and `mybatisJavaXmlEdges`): in cpp's `pure_virtual.cpp` the pure virtual `AbstractStore::read` and `AbstractStore::clone` gain `calls` edges to the `DiskStore` overrides (`synthesizedBy: "cpp-override"`, `via` the method name, `registeredAt` the override's line); in synthesis the `expect fun platformName()` of `kotlin/common` gains one to the `actual` of `kotlin/jvm` (`kotlin-expect-actual`), and the Java mapper method `UserMapper::findName` one to the `<select id="findName">` of `UserMapper.xml` (`mybatis-java-xml`, `via: "UserMapper.findName"`). Each edge has `provenance: "heuristic"` and the line of its source. `js/src/Counter.tsx` is a function component and neither corpus has a Flutter state or a Delphi form, so the render, Flutter and form passes add nothing; no other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `scripts/regen-goldens.sh --write cpp synthesis`     |
| `feat(resolve): interface dispatch synthesis`                                                      | csharp, java, rust | `edges.json`, `colby.db`                                          | the synthesis stage's interface pass (upstream `interfaceOverrideEdges`): a method of an interface, trait or base type gains a `calls` edge to the same-named method of each type that implements or extends it (`synthesizedBy: "interface-impl"`, `via` the method name, `registeredAt` the implementation's line, `provenance: "heuristic"`, the line of the base method): csharp's `IStore::Save` to `Store::Save`, java's `Shape::area` to `Square::area`, and in rust `Greet::greet` to its four implementations in `lib.rs` (the union `Bits` among them), `Source::read` to its four in `impl_ownership.rs` and `Drive::go` to `Doer::go` in `self_field.rs`. No other corpus has a type with a method of its supertype's name in the pass's languages, and no other node, edge or reference comes or goes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write csharp java rust`  |
| `feat(resolve): JSX render synthesis`                                                              | routers, synthesis | `edges.json`, `colby.db`                                          | the synthesis stage's JSX pass (upstream `reactJsxChildEdges`, OD-A4): a function, method or component, or outside every function the top-level value or file the syntax tree gives the tag to, gains a `calls` edge to what a JSX tag's static `references` edge reaches (`synthesizedBy: "jsx-render"`, `via` the tag, `provenance: "heuristic"`, the parent's first line): routers' `router` constant in `apps/react-router/src/main.tsx` to `Home` and `Layout` (its routes' `element`s), and synthesis' `Counter` to `Label` in `js/src/Counter.tsx`; nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 2 and 1 added rows)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `scripts/regen-goldens.sh --write routers synthesis` |
| `feat(resolve): Go method owners and implicit implements`                                          | synthesis          | `edges.json`, `colby.db`                                          | the synthesis stage's Go prerequisite `go-implements` (upstream `goImplementsEdges`, W7-15b) and the Go half of its interface pass: in `go/store/store.go` `base` implements `Getter`, and `MemStore`, with the `Get` the `base` it embeds promotes and a `Set` of its own, implements `Getter` and `Store` (`synthesizedBy: "go-implements"`, `via` the interface, `provenance: "heuristic"`, the type's first line); a call through `Getter.Get` reaches `base.Get` and one through `Store.Set` reaches `MemStore.Set` (`interface-impl`); the alias and the defined type over `MemStore` declare no method and implement nothing; no method is declared outside its type's file, so `go-method-contains` adds no edge; nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 5 added rows)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): gRPC stub and gin middleware synthesis`                                            | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | two Go fixtures and the synthesis stage's Go dispatch passes (upstream `goGrpcStubImplEdges` and `ginMiddlewareChainEdges`, W7-15c): `go/rpc/greeter_grpc.pb.go` holds protoc-gen-go-grpc's `UnimplementedGreeterServer`, whose `SayHello` gains a `calls` edge to `server.SayHello` of `go/rpc/server.go` (`synthesizedBy: "go-grpc-stub-impl"`, `via` the method name, `registeredAt` the server method's line, the stub method's line), its embedding markers linking nothing; `go/gin/gin.go`'s `Context.Next`, which calls `c.handlers[c.index](c)`, gains one to each named handler `go/gin/app.go` registers, `Logger` through `Use` and `getUser` through `GET` (`gin-middleware-chain`, `via` the name, `registeredAt` the registration's line, `Next`'s line), the inline closure naming none; each edge is `provenance: "heuristic"`. The rest are the fixtures' own nodes, edges, references and files (`e.Use` resolves to `Engine.Use`, not `go/store/store.go`'s `Use`); nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 67 added rows, 3 of them synthesized)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(extract): every Go var and const spec is a node`                                             | go                 | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | a Go fixture for the Go var and const specs (upstream #2680, #2682, #693, the Go half of #2743, W7-15d0): `config.go` holds a `var ( … )` group whose `ErrNoRun` takes its own doc and `ErrTooLate` the group's, a `const ( … )` group of two constants, and package-level initializers that are their variable's: `ErrTooLate` calls `newRunError`, `nightly` instantiates `Schedule` and references `closeBooks` once (`fnRef`), `defaultEmitter` instantiates `generator.go`'s `Emitter`, and `runAll`'s function literal calls `nightly.go`'s `RunNightly` and `closeBooks`; `phaseOf` references both constants (`valueRef`). No other corpus holds a package-level `var` or `const`, so every other corpus is unchanged; nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 37 added rows, all `config.go`'s)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `scripts/regen-goldens.sh --write go`                |
| `feat(resolve): Go func-field synthesis`                                                           | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | two Go fixtures and the synthesis stage's Go func-field pass (upstream `goFuncFieldEdges`, W7-15d): `go/refresh/refresh.go` holds `Options`, whose func field `RefreshF` `NewDiscovery` copies into `Discovery`'s func field `refreshf`, and `Discovery.Refresh`, which calls `d.refreshf(ctx)`; `go/ec2/ec2.go` puts `d.refresh` in `RefreshF` in `New`'s `refresh.Options{…}` literal and `listStatic` in the package-level `staticOptions`. `Refresh` gains a `calls` edge to `go/ec2/ec2.go`'s `Discovery.refresh` and one to `listStatic` (`synthesizedBy: "go-func-field"`, `field` `Discovery.refreshf`, `via` `Options.RefreshF`, `registeredAt` the wiring's `file:line`, the call's line; `provenance: "heuristic"`). The rest are the fixtures' own nodes, edges, references and files; nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 56 added rows, 2 of them synthesized)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): redux-thunk, Celery, Spring, MediatR, Sidekiq and Laravel dispatch synthesis`      | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | six fixture files and the synthesis stage's framework dispatch passes (upstream `reduxThunkEdges`, `celeryDispatchEdges`, `springEventEdges`, `mediatrDispatchEdges`, `sidekiqDispatchEdges` and `laravelEventEdges`, W7-16a), each edge a `calls` from the function around the dispatch (the thunk constant for redux-thunk) with `provenance: "heuristic"`, `registeredAt` the dispatch's `file:line` and the dispatch's line: `js/src/thunks.ts`'s `checkout` thunk, which dispatches `refreshCart`, reaches it (`synthesizedBy: "redux-thunk"`, `via` the name); `python/tasks.py`'s `signup` reaches the `@app.task` `send_email` it `.delay`s (`celery-dispatch`, `via` the task); `dispatch/src/Events.java`'s `register` reaches the `@EventListener` `onRegistered` of the `UserRegistered` it publishes (`spring-event`, `via` the event); `dispatch/src/Orders.cs`'s `OrdersController.Place` reaches `PlaceOrderHandler.Handle` through `_mediator.Send(new PlaceOrder())` (`mediatr-dispatch`, `via` the request); `dispatch/app/services/signup.rb`'s `Signup#call` reaches `WelcomeWorker#perform` through `WelcomeWorker.perform_async` (`sidekiq-dispatch`, `via` the worker); and `dispatch/app/Http/Registration.php`'s `register` reaches `SendWelcome::handle(Registered $event)` through `event(new Registered())` (`laravel-event`, `via` the event). The rest are the six new files' own nodes, edges, references and files (the thunk body's `dispatch(…)` call binds by name to `js/src/events.js`'s `dispatch` at 0.5, as any call of that name does); nothing is removed (`bench --graph-diff` of the committed and regenerated `colby.db`: 89 added rows, 6 of them synthesized) | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): C and C++ function-pointer dispatch`                                               | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | four fixture files, the synthesis stage's function-pointer pass (upstream `cFnPtrEdges`, W7-17a) and the C++ calls through a local function pointer (#1172 `cppLocalFnPtrs`, under this pull request's extraction version 23): each pass edge is a `calls` from the dispatching function with `synthesizedBy: "fn-pointer-dispatch"`, `provenance: "heuristic"`, `registeredAt` the dispatch's `file:line`, the dispatch's line and no column. `c/src/ops.c`'s `run` reaches `my_open` and `my_close` through `ops.open(path)` and `ops.close(fd)` (`via` `file_ops.open` and `file_ops.close`), the designated initializer of the file-scope table `ops`; `c/src/cmds.c`'s `call` reaches `getCommand` and `setCommand`, the `MAKE_CMD` entries of a `struct COMMAND_T` table (both macros in `c/src/cmds.h`), through `c->cmd->proc(argc)`, the chain walking `struct client`'s second declarator `*cmd` (`via` `command.proc`); `c/src/opcodes.c`'s `step` reaches `op_nop` and `op_inc` through `opcodes[op](op)` (`via` `opcodes[]`); and `cpp/src/launch.cpp`'s `launch` calls `kernel_a` and `kernel_b` through the local `kernel` that `auto kernel = &kernel_a;` and `kernel = &kernel_b<int>;` bind, two `calls` edges at the call and no reference named `kernel`. The rest are the four new files' own nodes, edges, references and files; no row is removed.                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): C function-pointer tables in non-indexed includes`                                 | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | two fixture files, `c/src/optab.c` and the `c/src/optab.def` it `#include`s, which the scan does not index: the synthesis stage's function-pointer pass reads the `.def` beside the index (W7-17b, upstream `cFnPtrEdges` reading a non-indexed include), so `dispatch_op` reaches `optab_a` and `optab_b`, the `MK` entries of the `.def`'s `struct CMD_T` table (both macros in `optab.c`), through `o->run()` (`via` `op.run`, `registeredAt` `c/src/optab.c:17`), two `calls` edges with `synthesizedBy: "fn-pointer-dispatch"`, `provenance: "heuristic"`, the dispatch's line and no column. The rest are `optab.c`'s own nodes, edges, references and file row; `optab.def` has no file row, and no row is removed.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(extract): Vue store collections and RTK Query endpoints and hooks`                           | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | a store's collections and RTK Query's endpoints and hooks are function nodes (W7-16b1, upstream `extractVariable`'s store shapes): `js/src/store.ts`'s Pinia options store gains `useCartStore::add`, which the store contains and which takes over its `this.items.push` call; six fixture files: `js/src/api.ts` (a `createApi` whose endpoints `postsApi::getPosts`, spanning its `queryFn`, and `postsApi::addPost`, spanning its `query`, are the constant's, and whose `export const { … } = postsApi` binds the hooks `useGetPostsQuery`, `useLazyGetPostsQuery` and `useAddPostMutation`, function nodes with the signature `= RTK Query generated hook`; `getPosts` calls `loadPosts`), `js/src/Posts.tsx` (`Posts` calls the two hooks it imports), `js/src/cartConsumer.ts` (`addToCart` calls `useCartStore`), `js/src/store/modules/user.js` with `js/src/store/auth.js` (the module's `export default` collections give `SET_TOKEN` and `login`, which calls `persistToken`) and `js/src/app.js` (`signIn`, whose `store.dispatch('user/login')` stays an unresolved call). No other node, edge or reference changes.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): RTK Query, Pinia and Vuex dispatch synthesis`                                      | synthesis          | `edges.json`, `colby.db`                                          | the synthesis stage's RTK Query, Pinia and Vuex passes (upstream `rtkQueryEdges`, `piniaStoreEdges` and `vuexDispatchEdges`, W7-16b2) over W7-16b1's fixtures: six `calls` edges with `provenance: "heuristic"`, `registeredAt` the site's `file:line` and its line. `js/src/api.ts`'s hooks `useGetPostsQuery` and `useLazyGetPostsQuery` reach `postsApi::getPosts`, and `useAddPostMutation` reaches `postsApi::addPost` (`synthesizedBy: "rtk-query"`, `via` the endpoint, the hooks' line); `js/src/cartConsumer.ts`'s `addToCart` reaches `useCartStore::add` through `cart.add(item)` (`pinia-store`, `via` the action); `js/src/app.js`'s `signIn` reaches the module's `login` through `store.dispatch('user/login')`, and `login` reaches its `SET_TOKEN` through `commit('SET_TOKEN', …)` (`vuex-dispatch`, `via` the key). Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 6 added rows)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): GoFrame routes and their controller methods`                                       | synthesis          | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | GoFrame's resolver and the synthesis stage's `goframeEdges` pass (upstream `frameworks/goframe.ts` and `goframeRouteEdges`, W7-16c) over a new fixture: a root `go.mod` requiring GoFrame and upstream `goframe.test.ts`'s first api and controller under `goframe/` (the controller imports `example.com/synthesis/goframe/api/system`). The three `g.Meta` request types with a `path:` are `route` nodes `GET /dept/list`, `POST /dept/add` and `GET /orphan`; two `calls` edges with `provenance: "heuristic"` (`synthesizedBy: "goframe-route"`, `route`, `requestType`, `registeredAt` the method's `file:line`, the route's line) reach `sysDeptController::List` and `sysDeptController::Add`, the orphan none. The rest are the two files' ordinary rows (15 nodes, 21 edges, 10 unresolved references, 2 files); `go/`'s files keep `go/go.mod` as their module. Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 53 added rows, 0 removed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | `scripts/regen-goldens.sh --write synthesis`         |
| `feat(resolve): navigation-link synthesis`                                                         | routers            | `edges.json`, `colby.db`                                          | the synthesis stage's link passes (upstream `nextLinkEdges`, `reactRouterLinkEdges`, `tanstackLinkEdges` and `vueRouterLinkEdges`, W7-18a) over the router fixtures: five `navigates` edges with `provenance: "heuristic"` (`synthesizedBy` the pass, `href`, `navMethod: "link"`, `registeredAt` the link's `file:line`, the link's line, no column): the Next.js page's `<Link href="/dashboard">` from `Page` to `/dashboard`, the React Router app's `<Link to="/team">` from `Nav` to `/team`, the TanStack index's `<Link to="/posts">` from `Index` to `/posts`, the Vue app's `<RouterLink to="/about">` from `Home` to `/about`, and the Nuxt app's `<NuxtLink to="/users/1">` from `index` to `/users/:id`. The SvelteKit and Expo apps write no link and no helper-fed navigation. Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 5 added rows, 0 removed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): SvelteKit page and loader synthesis`                                               | routers            | `edges.json`, `colby.db`                                          | the synthesis stage's SvelteKit page pass (upstream `svelteKitPageComponentEdges`, W7-18b) over the router fixtures: two `calls` edges with `provenance: "heuristic"` (`synthesizedBy: "sveltekit-page"`, `registeredAt` the page's file, the component's line 1, no column), from the SvelteKit app's `/` and `/about` (in a `(marketing)` group) routes to the `+page` components of their own files. Its loader pass (`svelteKitLoadEdges`) draws nothing: the fixture's only loader, `blog/[slug=slug]/+page.ts`, has no `+page.svelte` beside it. Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 2 added rows, 0 removed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Vue template synthesis`                                                            | vue                | `edges.json`, `colby.db`                                          | the synthesis stage's Vue template pass (upstream `vueTemplateEdges`, W7-18c) over the Vue fixture: three `calls` edges with `provenance: "heuristic"`, each from a component at its line 1, no column: `App`'s `<Counter :start="1" />` renders `Counter` (`synthesizedBy: "jsx-render"`, `via: "Counter"`), and `App`'s `@click="go"` calls its `go` and `Counter`'s `@click="bump"` its Options API method `bump` (`synthesizedBy: "vue-handler"`, `event: "click"`). The router fixtures' Vue and Nuxt templates name only `RouterLink` and `NuxtLink`, which no node is, so `routers` is unchanged. Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 3 added rows, 0 removed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `scripts/regen-goldens.sh --write vue`               |
| `feat(resolve): Angular template synthesis`                                                        | routers            | `edges.json`, `colby.db`                                          | the synthesis stage's Angular template pass (upstream `angularTemplateEdges`, W7-18d) over the Angular app's `HomeComponent`, whose inline template is <span v-pre>`<button (click)="open()">{{ title() }}</button>`</span>: two `calls` edges with `provenance: "heuristic"` from the class at line 6, the tag's, no column, each with `registeredAt: "apps/angular/src/app/home/home.component.ts:6"`: the `(click)` binding calls `open` (`synthesizedBy: "angular-event"`, `via: "(click)"`, `trigger: {"kind": "prop", "name": "(click)", "of": "button"}`) and the interpolation calls `title` (`synthesizedBy: "angular-binding"`, <span v-pre>`via: "{{ }}"`</span>). The fixture's templates write no tag a component's selector names and no `routerLink`. Nothing else changes (`bench --graph-diff` of the committed and regenerated `colby.db`: 2 added rows, 0 removed)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write routers`           |
| `feat(resolve): Express and Astro server frameworks and route naming`                              | servers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | the `express` resolver (upstream #1957, #2200, #2243, #2244, #2261): `express/package.json` makes Express detected over the whole corpus. Three routes: `USE /api` (`app.use('/api', users)`, `express/app.js:11`), `GET /health` (`app.js:12`) and `GET /api/users/:id` (`express/routes/users.js:9`, `GET /users/:id` in its file, renamed through `app.use('/api', users)` with `users = require('./routes/users')`; its id keeps the file's path). `USE /api` references `routes/users.js`'s `router` (import 0.9, the module export bound to `users`); `GET /api/users/:id` calls `loadUser` (exact-match 0.9, at the route's line, column 0, as upstream's `handlerRefs`); each handler's `res.json(…)` reply stays unresolved, and `status()` is a reserved call, not a reference. The NestJS files under `nest/src/` gain no edge and no metadata change. Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 7 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Django, Flask and FastAPI server frameworks and route naming`                      | servers            | `nodes.json`, `edges.json`, `colby.db`                            | the `flask` and `fastapi` resolvers (upstream #2154, `bc45e907`, `950686de`): `flask/app.py` imports `flask` and calls `Flask(`, so Flask is detected, and `fastapi/main.py`, two path segments deep, calls `FastAPI(` (`950686de`'s detection below the root); Django is not (no root manifest, no `manage.py`). Three routes: `GET /hello` (`@app.route("/hello")`, `flask/app.py:6`) references `hello`; `GET /ping` (`app.add_url_rule("/ping", view_func=ping)`, `flask/app.py:19`, #2154) references `ping`; and `GET /items/{item_id}` (`@router.get("/{item_id}")`, `fastapi/main.py:7`, `GET /{item_id}` in its file, renamed through `APIRouter(prefix="/items")`; its id keeps the file's path) references `read_item`, each by exact-match 0.9 at the route's line, column 0. No other edge, node or reference changes (`bench --graph-diff` of the committed and regenerated golden: 6 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Spring and Play server frameworks and Play routes files`                           | servers            | `nodes.json`, `edges.json`, `files.json`, `colby.db`              | the `spring` and `play` resolvers (upstream #2222, #2156, #1461, #1811): `spring/src/main/java/com/example/users/UserController.java` holds `@RestController`, so Spring is detected by its `.java` scan (`spring/pom.xml` is not at the root), and `play/conf/routes`, a Play routes file, is now indexed as a `yaml` file (one `files.json` row, `node_count` 0: no file's count includes framework nodes), which detects Play. Three routes: `GET /users/{id}` (`@GetMapping("/{id}")` under the class's `@RequestMapping("/users")`, `UserController.java:15`) references `show` (exact-match 0.7, the Scala `HomeController.show` sharing the name; 0.9 without it), and the routes file's `GET /` (line 1) and `GET /items/:id` (line 2) reference `HomeController.index` and `HomeController.show` (framework `play`, 0.9), each at the route's line, column 0. The fixture holds no Spring config file, so no config key or binding appears. Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 7 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Laravel and Drupal server frameworks and route naming`                             | servers            | `nodes.json`, `edges.json`, `files.json`, `colby.db`              | the `laravel` and `drupal` resolvers (upstream #2099, #2271, #271, #365): the fixture gains two detection inputs, a root `artisan` (a two-line PHP stub, never indexed: no file row) that detects Laravel, and `drupal/modules/custom/greeting/greeting.info.yml` (a module manifest, indexed as a `yaml` file: one `files.json` row, `node_count` 0), which detects Drupal. Four routes: `GET /users` (`Route::get('/users', [UserController::class, 'index'])`, `laravel/routes/web.php:6`) and `GET /admin/stats` (`Route::get('/stats', 'UserController@stats')` inside `Route::prefix('admin')->group(…)`, `web.php:8`; its id keeps the call's own path `/stats`) reference `UserController`'s `index` and `stats` (framework `laravel`, 0.9); `GET /ping` (`laravel/routes/api.php:5`, a closure, so no reference) keeps its path, because only the root `routes/api.php` is mounted under `/api`; and the Drupal route `/hello` (`greeting.routing.yml:1`, qualified by its route name `greeting.hello`) references `GreetingController::hello` (framework `drupal`, 0.9), each at the route's line, column 0. The PHP `use` imports stay unresolved: neither resolver claims a reference that is not its own route's or, for Drupal, a `hook_` name. Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 8 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Rails server framework and scoped routes`                                          | servers            | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | the `rails` resolver (upstream #2155, #2269, #365, #89): the fixture's `rails/config/routes.rb` is a `config/routes.rb` below the root, which detects Rails, and draws its routes (`routes.draw`), so it is read with its blocks. Nine routes, each named `METHOD /path`, qualified by its target and at column 0: line 2's `resources :users, only: %i[index show]` makes `GET /users` and `GET /users/:id`, line 4's `resources :reports, except: [:destroy]` inside `namespace :admin` six `/admin/reports` routes, and line 6 `GET /health`. `users#index` and `users#show` reference `UsersController`'s `index` and `show` (framework `rails`, 0.85: no root `app/controllers/users_controller.rb`, so the one `UsersController` holding each action), and `admin/reports#index` references `Admin::ReportsController#index` (its file ends with `/admin/reports_controller.rb`); the other five `admin/reports#…` actions and `health#show` stay unresolved (the controller declares only `index`, and no `HealthController` exists). Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 18 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): ASP.NET server framework, FastEndpoints and endpoint groups`                       | servers            | `nodes.json`, `edges.json`, `colby.db`                            | the `aspnet` resolver (upstream #2158, #2415, bc45e907, #2225, #365, #89): the fixture's `aspnet/Controllers/UsersController.cs` is a `…Controller.cs` file holding `[ApiController]`, which detects ASP.NET. Two routes, each named `METHOD /path`, qualified `{file}::route:{path}`, from column 0 to the match's length in UTF-16 units: line 9's `[HttpGet("{id}")]` under the class's `[Route("api/[controller]")]` makes `GET /api/[controller]/{id}` (the placeholder kept, as upstream keeps it) and references `UsersController.Get`, the method declared after it (name matching, 0.9), and `Program.cs` line 4's `app.MapGet("hello", () => …)` makes `GET /hello` (#2158's leading slash; its handler is a lambda, so it references nothing). The naming conventions change no edge: the fixture's other C# references name no class or interface of their own name. Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 3 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Vapor server framework, SwiftUI and UIKit conventions`                             | servers            | `nodes.json`, `edges.json`, `colby.db`                            | the `vapor` resolver (upstream #89, #365, #2106, #2157, #2273): the corpus root holds no `Package.swift` (the fixture's `vapor/Package.swift` is below it), so `import Vapor` in `routes.swift` and `TodoController.swift` detects Vapor. Two routes, each named `METHOD /path`, qualified `{file}::route:{path}`, from column 0 to the match's length in UTF-16 units: `routes.swift` line 4's trailing-closure route `app.get("hello") { req -> String in` makes `GET /hello` (#2157) and `calls` `greeting`, the function its closure calls (#2273; `exact-match`, 0.7, as the call from `routes` itself), and `TodoController.swift` line 6's `todos.get(use: index)`, whose receiver is `routes.grouped("todos")`, makes `GET /todos` and references `TodoController`'s `index`, the method on the route's own type (#2106; framework `vapor`, 0.9). SwiftUI and UIKit are not detected (no `import SwiftUI` or `import UIKit`), and Vapor's naming conventions change no edge: `TodoController()` in `routes` keeps its `instantiates` edge to the struct. Nothing else changes (`bench --graph-diff` of the committed and regenerated golden: 4 added rows, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write servers`           |
| `feat(resolve): Go server frameworks and URL-shaped routes`                                        | servers, synthesis | `nodes.json`, `edges.json`, `colby.db`                            | the `go` resolver (upstream #2397, #2408, `e1f339f` (#1308), #365, #89): both corpora index `.go` files (synthesis also has a root `go.mod`), which detects Go. Three routes, each named `METHOD /path`, qualified `{file}::route:{path}`, at the call's line from column 0 to the call's length in UTF-16 units: servers' `gin/main.go` line 15's `r.GET("/ping", ping)` makes `GET /ping` and references `ping` (name matching, 0.9); synthesis' `go/gin/app.go` line 9's `e.GET("/users", getUser)` makes `GET /users` and references `getUser` (0.9), and line 10's `e.GET("/inline", func(c *Context) {})` makes `GET /inline`, whose function literal names no handler. The model convention (a struct for a capitalized name in the reference's own package, 0.7) answers synthesis' four references to `Discovery` in `go/ec2/ec2.go` (`New`) and `go/refresh/refresh.go` (`NewDiscovery`): each keeps its own package's struct and the 0.7 name matching gave it, and is now `framework: go`, the framework coming first on the tie. Nothing else changes (`bench --graph-diff` of the committed and regenerated goldens: servers 2 added rows, 0 removed; synthesis 7 added, 4 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write servers synthesis` |
| `feat(resolve): React Native, Expo modules, Fabric and Swift-ObjC bridges`                         | mobile             | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | the `swift-objc-bridge`, `react-native-bridge`, `expo-modules` and `expo-modules-js` resolvers and the Expo and React Native cross-platform passes (upstream #430, #708, #2134's Expo part, #2769): the corpus holds Swift and Objective-C files, an `RCT_EXPORT_MODULE` module and an Expo `Module` class but no root `package.json`, so those four are detected and `fabric-view` is not. Three nodes: `rn-export:rn/ios/CameraModule.m:CameraModule.takePicture` (line 11, columns 0 and 0) and the `expo-module:` nodes of `Function("hello")` in `HelloModule.swift` (line 7) and `HelloModule.kt` (line 10), columns 4 to 21. Four resolved edges: `bridge/ios/Caller.m`'s `greeter.greet:` reaches the Swift `greet` (0.6, `swift-objc-bridge`); `rn/src/Camera.tsx`'s `CameraModule.takePicture` the `rn-export` node (0.95, `bridge` `react-native`, `module` `CameraModule`, `react-native-bridge`); `expo-modules/src/index.ts`'s `HelloModule.hello` the Swift `expo-module:` node (0.95, `expo-modules-js`) and, as an also-target without `framework`, the Kotlin one; those three references leave `refs.json`. Four synthesized edges: `expo-cross-platform` both ways between the two `expo-module:` nodes, and `rn-cross-platform` both ways between the `rn-export` node and Java's `CameraModule::takePicture`. No `rn-event-channel` edge: `CameraModule.m` line 14's send sits in an `RCT_EXPORT_METHOD` body, which makes no method node (`bench --graph-diff` of the committed and regenerated goldens: 11 added rows, 3 removed; every other corpus is identical under `--check`)                                                                                                    | `scripts/regen-goldens.sh --write mobile`            |
| `feat(resolve): ArkTS modules join the JavaScript import channel and ohpm packages`                | arkts              | `refs.json`, `colby.db`                                           | an ArkTS import binding is a reference from its file, as TypeScript's is (upstream #1186): `component.ets`'s `import { Foo } from '../foo'` gains the binding reference `Foo` (`imports`, line 1, column 9), which stays unresolved, since `../foo` names no file in the corpus; the corpus has no `oh-package.json5`, so the ohpm walk adds nothing (`bench --graph-diff` of the committed and regenerated goldens: 1 added row, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write arkts`             |
| `feat(resolve): ArkUI attribute chains, decorators and state, emitter and router bridges`          | arkts              | `nodes.json`, `colby.db`                                          | an ArkTS struct, field, method or function carries its decorators' names (upstream #1186's `collectDecoratorNames`): `component.ets`'s `@Component struct MyView` gains `decorators: ["Component"]`; the corpus has no attribute chain, reactive property, emitter or router call, so no reference or synthesized edge moves (`bench --graph-diff` of the committed and regenerated goldens: 1 added row, 1 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write arkts`             |
| `feat(resolve): Nix lexical scope, module imports and option paths`                                | nix                | `edges.json`, `colby.db`                                          | a Nix path import names the indexed file its path resolves to, or a directory's `default.nix`, by import and never by name (upstream #1190): `default.nix`'s four `imports` edges (`import ./foo.nix` at 3:11, `callPackage ./bar.nix` at 4:8, the `imports` list's `./foo.nix` and `./bar.nix` at 10:14 and 10:24) move from the file-path strategy (0.7) to `import` (0.9), with the same targets; the corpus has no cross-file name and no option declaration, so the same-file gate and the `nix-option-path` pass move nothing (`bench --graph-diff` of the committed and regenerated goldens: 4 added rows, 4 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write nix`               |
| `feat(resolve): Terraform module boundaries, remote state and provider aliases`                    | terraform          | `edges.json`, `refs.json`, `colby.db`                             | the `terraform` resolver keeps a Terraform reference inside its module directory and is the only strategy that resolves one (upstream #1173, #1174): the corpus's five `references` edges (`local.tagged`, `aws_s3_bucket.b` and `module.vpc` to `var.region`, `output.bucket_id` to `aws_s3_bucket.b`, `output.vpc_id` to `module.vpc`) keep their targets, sites and 0.95 and move from `qualified-name` to `framework` with `framework: terraform`; the module block's wiring adds three unresolved references, `module.vpc:file` (`imports`, 19:0) and `module.vpc:var.region` (21:2), since `./vpc` holds no `.tf` file, and `output.vpc_id`'s `module.vpc:output.id` (29:10); every reference keeps its position, each expression starting at its variable, and the last operand of an operation keeping its traversal (OD-B49) moves nothing, the corpus having no operation (`bench --graph-diff` of the committed and regenerated goldens: 8 added rows, 5 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write terraform`         |
| `feat(resolve): Erlang behaviours, macros, escripts and application resource files`                | erlang             | `edges.json`, `colby.db`                                          | a macro use links its `-define` (upstream #1168): `m.erl`'s `g/0` gains `references` to the constant `m::X` for `?X` (16:20, `exact-match` 0.9); the corpus has no `-behaviour`, variable-module call, escript or application resource file, so the `implements` rule, the `erlang-behaviour` pass and the resource-tuple references move nothing (`bench --graph-diff` of the committed and regenerated goldens: 1 added row, 0 removed; every other corpus is identical under `--check`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `scripts/regen-goldens.sh --write erlang`            |
| `feat(explore): gather the subgraph the way upstream walks it`                                     | mcp                | `codegraph_explore.json`                                          | explore's search takes upstream's high-value kinds only (`findRelevantContext`'s default node kinds), so on the mini fixture the import `./math` and the property `value` no longer seed or join the gathered subgraph: the text's `Found 7 symbols across 2 files.` becomes `Found 5 symbols across 2 files.` and the `src/math.ts` header loses `value(property)`; no extraction golden moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | re-captured from the Rust output (OD-4)              |

#### v0.56.1 regeneration log

The golden changes of the v0.56.1 maintenance patch, in commit order.

| Commit                                                                   | Corpus | Artifacts         | Intent                                                                                                                                                                                                                                                                                                                                                                                                                             | Command                                                                                                                                                                      |
| ------------------------------------------------------------------------ | ------ | ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fix(mcp): ask the user before initializing a project that has no index` | mcp    | `initialize.json` | when a tool reports the project isn't initialized, the server instructions now have the agent tell the user the project has no CodeGraph index yet, offer to run `codegraph init .`, and not run it without the user's consent; before, they only said to offer it (sunerpy/codegraph-rust#269); the fixture's `instructions` string changes in that one bullet, the rest of the fixture is unchanged, and no graph artifact moves | edited with `crates/codegraph-mcp/src/instructions.rs`; `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` requires the instructions byte-identical |

#### v0.56.2 regeneration log

The extraction-version moves of the v0.56.2 security patch, in commit order.

| Commit                                                                       | Corpus | Artifacts | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Command                                                                                                                                                                                 |
| ---------------------------------------------------------------------------- | ------ | --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fix(store): move the extraction version to 24 so older indexes are rebuilt` | none   | none      | extraction version 23 → 24, with no corpus change. An index built by version 23 or earlier may hold `files` and `nodes` rows whose path is not the stored form of a project-relative path (`../outside/x.ts`, a name with a backslash, `./src/app.ts`), the nodes of a file larger than the 16 MiB ceiling `indexing.max_file_size` is now clamped to, `uid://` references resolved through a Godot scene or `.gd.uid` sidecar larger than `indexing.max_file_size`, which now leaves the uid maps, and content read through a link into a pseudo filesystem (`/proc`, `/sys`, `/dev`), which this version treats as unreadable. Incremental `sync` keeps all of these, so every older index now reads as outdated and is rebuilt from source. No corpus holds such a path or file, so no golden artifact changes | edited `CURRENT_EXTRACTION_VERSION` in `crates/codegraph-store/src/index_state.rs`; `crates/codegraph-cli/tests/upgrade_from_v056.rs` proves the rebuild drops planted out-of-form rows |

#### v0.56.3 regeneration log

The golden changes of the v0.56.3 maintenance patch, in commit order.

| Commit                                                                | Corpus | Artifacts                               | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Command                                                                                                                                                                                                                                                                                                                                     |
| --------------------------------------------------------------------- | ------ | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fix(mcp): answer non-object tool call arguments with invalid params` | mcp    | `error_non_object_arguments.json` (new) | a `tools/call` whose `arguments` is a string, number, boolean or array gets JSON-RPC invalid params (`-32602`, `tools/call arguments must be an object`) and runs no tool, as upstream answers it since fd57eaaa (#2981; upstream's message is `Tool arguments must be an object`); before, every session rmcp serves answered `-32601` with the message `tools/call`, and the hand-rolled server handed the value to the tool. Missing, `null` and `""` arguments mean none. The new fixture is the answer to a string `arguments`; no other fixture and no graph artifact moves | added with the tests in `test(mcp): cover closed stdout, non-object tool arguments and HOME adoption`, as the server's own answer to its request; `cargo test -p codegraph-mcp --locked --test rmcp_tool_arguments` and `cargo test -p codegraph-rs --locked --test c_early_daemon -- mcp_tool_arguments` check every serve path against it |

#### v0.58.0 regeneration log

The golden changes of the v0.58.0 release, in commit order.

| Commit                                                                                   | Corpus | Artifacts                                 | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Command                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ---------------------------------------------------------------------------------------- | ------ | ----------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `feat(mcp): give hosts the server's title and icon`                                      | mcp    | `initialize.json`                         | `serverInfo` gains `title: "CodeGraph"` and one icon, the CodeGraph mark (`docs/site/public/codegraph-logo.svg` without its comment) as a `data:image/svg+xml;base64,` URI with `mimeType` `image/svg+xml` and no `sizes`, as upstream answers since f4c4dae9 (#3095) with its own favicon; `version` now records the build that captured the fixture, `0.57.1` (the tests compare the answer's version with the running crate version, never with the fixture's); `protocolVersion`, `capabilities` and `instructions` are byte-identical, and no graph artifact moves                                                                                                                                                                                                                                                                                                                                                            | re-captured from the Rust output: the fixture's request sent to the release build's `codegraph serve --mcp` on an indexed copy of `crates/codegraph-bench/fixtures/mini` with `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1`, written back with the fixture's two-space indentation; `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` requires the title and the icon to equal it                                                                                                                                                                                                                                                    |
| `fix(mcp): state explore's real maxFiles default`                                        | mcp    | `tools_list.json`                         | `codegraph_explore`'s `maxFiles` loses its schema `default: 12`, which nothing applied and which a client that fills schema defaults in sent over the size-based default, and its description now gives that default (4 files below 150 indexed files, 5 below 500, 8 otherwise, within 1–20) and the 13K–24K character cap, as upstream describes it since 0b238452; the fixture's `maxFiles` entry is that change alone (its `type` line and every other tool are unchanged), and no graph artifact moves                                                                                                                                                                                                                                                                                                                                                                                                                        | re-captured from the Rust output: the golden `initialize`, `notifications/initialized` and the fixture's `tools/list` request sent to the release build's `codegraph serve --mcp` on an indexed copy of `crates/codegraph-bench/fixtures/mini` with `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1`, and the live `maxFiles` entry written into the fixture in its key order and two-space indentation (the live answer also carries `codegraph_explore`'s `_meta`, which the fixture has never held); `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` requires every input schema to equal it                                       |
| `fix(mcp): name tools the way OpenCode lists them`                                       | mcp    | `initialize_opencode.json` (new)          | OpenCode lists a direct MCP tool as `<server key>_<tool>`, so under the key `codegraph install` writes its model sees `codegraph_codegraph_explore`; an `initialize` whose `clientInfo.name` is `opencode` (any case, white space around it ignored) now gets the instructions with every tool named that way and, under the title, the sentence on another server key, as upstream answers since c4ecf345 (#3403). The new fixture is the answer to a client named `opencode`; its `serverInfo` carries the title and the icon `initialize.json` pins, its `protocolVersion` and `capabilities` are `initialize.json`'s, and every other client, the golden's among them, gets `initialize.json`'s bytes. No other fixture and no graph artifact moves                                                                                                                                                                            | captured from the Rust output: an `initialize` from `clientInfo` `{"name": "opencode", "version": "0"}` at `2024-11-05` sent to the release build's `codegraph serve --mcp` on an indexed copy of `crates/codegraph-bench/fixtures/mini` with `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1`, written as `{request, response}` with two-space indentation; `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` requires the hand-rolled server and an rmcp session to answer it with these instructions                                                                                                                                 |
| `fix(callers): list every call site of a caller and a function that calls itself`        | mcp    | `codegraph_callers.json`                  | a caller in `codegraph_callers` reads at the lines its calls sit on, not at its own declaration, as upstream lists callers since fa03fa6b (#3077): `runDemo` calls `add` on line 5 and `increment` on line 9, so `src/app.ts:3` becomes `src/app.ts:5` and `src/math.ts:8` becomes `src/math.ts:9`; `app.ts` imports `add` on line 1 and keeps `src/app.ts:1`. The row order is unchanged and pinned by `callers_rows_keep_their_order_at_their_call_sites`. `codegraph_callees.json` does not move: a callee keeps its declaration line, and mini has no recursion                                                                                                                                                                                                                                                                                                                                                                | captured from the Rust output: the golden's request answered by `golden_mcp`'s mini project (`reference/golden/mini/colby.db` with the `crates/codegraph-bench/fixtures/mini` sources); `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` compares the hand-rolled server and an rmcp session with it                                                                                                                                                                                                                                                                                                                               |
| `fix(callers): list every call site of a caller and a function that calls itself`        | mcp    | `codegraph_node.json`                     | the `codegraph_node` trail reads a caller at the lines its calls sit on (at most three, then `+N more`), as upstream's trail does since fa03fa6b (#3077): `runDemo` instantiates `Counter` on line 4, so `runDemo (src/app.ts:3)` becomes `runDemo (src/app.ts:4)`; `app.ts (src/app.ts:1)`, the import, does not move                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | captured from the Rust output, as the row above                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `feat(mcp): codegraph_status names the version that built the index and the one running` | mcp    | `codegraph_status.json`                   | `codegraph_status` gains upstream's three lines between `**Backend:**` and `**Journal mode:**`, in upstream's place and wording since 737ee961 (#1852): `**Index built with:** CodeGraph v1.0.1 (extraction 24)` (the CodeGraph version the mini index records and the extraction version its state carries), `**Running CodeGraph:** v0.57.1 (extraction 24)` and `**Re-index recommended:** no`. The tests replace the two version values with placeholders and check them apart: the build line names the fixture's recorded version at the running extraction version, and the running line names the crate version (`CARGO_PKG_VERSION`) and extraction version, so a release-please bump or an extraction-version move does not stale the fixture. Every other line is unchanged; mini's three files all yield symbols and none failed to parse or read, so no coverage note or warning appears, and no graph artifact moves | captured from the Rust output: the golden's request answered by `golden_mcp`'s mini project (`reference/golden/mini/colby.db` with the `crates/codegraph-bench/fixtures/mini` sources), the three lines inserted into the fixture's text, whose `Database size` line stays as captured before; `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` compares the hand-rolled server and an rmcp session with it                                                                                                                                                                                                                        |
| `feat(explore): answer a one-symbol question with its definition and every use`          | mcp    | `codegraph_explore_one_symbol.json` (new) | a `codegraph_explore` query that names one symbol with one to three definitions gets that symbol's own answer, as upstream answers since 337a41f5 (#3407): for mini's `add`, its source with two lines either side, `runDemo` at `src/app.ts:5` and `Counter.increment` at `src/math.ts:9` under **Called by** with their lines, the import at `src/app.ts:1` and the note that no test reaches it. The new fixture is the answer to `add`. `codegraph_explore.json` names three symbols (`Counter add runDemo`) and keeps the ranked answer; no other fixture and no graph artifact moves                                                                                                                                                                                                                                                                                                                                         | captured from the Rust output: the request (id 17, query `add`) answered by `golden_mcp`'s mini project (`reference/golden/mini/colby.db` with the `crates/codegraph-bench/fixtures/mini` sources) through the hand-rolled server, written as `{request, response}` with two-space indentation; the same text comes from `codegraph serve --mcp` on a fresh `codegraph init` of the mini sources with `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1`, whose rmcp answer adds `isError: false`. `cargo test -p codegraph-mcp --locked --test golden_mcp --test rmcp_parity` compares the hand-rolled server's whole response and an rmcp session's lines with it |

#### Unreleased B regeneration log

The extraction-version move and the golden changes of the next release that
changes the stored graph, in the order its commits land.

| Commit                                                                                         | Corpus                                                       | Artifacts                                                         | Intent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Command                                                                                                                                                                                                                    |
| ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------ | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `fix(store): move the extraction version to 25 so older indexes are rebuilt`                   | none                                                         | none                                                              | extraction version 24 → 25, with no corpus change. The commits after this one remove or rebind edges an index already stores, and incremental `sync` keeps the stored edges of every file that did not change, so with the version unchanged an index built at version 24 would still read as current and keep returning those edges. Every older index now reads as outdated and is rebuilt from source once. No golden artifact changes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | edited `CURRENT_EXTRACTION_VERSION` in `crates/codegraph-store/src/index_state.rs`; `crates/codegraph-cli/tests/upgrade_from_v057.rs` replays the indexes v0.56.2 and v0.57.0 wrote and proves each is rebuilt from source |
| `test(resolve): regenerate the goldens the exact-name confidence ladder moves`                 | cpp, csharp, mobile, php, routers, scala, servers, synthesis | `edges.json`, `colby.db`                                          | exact-name matching scores its pick by the evidence that decided it (this pull request's resolver commits): 31 edges keep their target and change their metadata alone, and no node, edge, reference or file comes or goes. The one candidate the scope filters leave (KNOWN_DIFFS #211, counted as colby's `matchByExactName` counts it): csharp's `Store.cs` references and constructs `Store` and calls `Flush` (four edges, 0.7 → 0.9); php's `Registry` and `FirstName` extend `App\Field\Base` (0.7 → 0.9), `Controller` extends its file's `Base` (0.4 → 0.9) and `show` calls the helper `trans` (0.4 → 0.9); scala's `MExtAgreement` extends `ExtAgreement` (0.4 → 0.9); servers' axum `main` and actix `ping` call their file's `app` and `pong` (0.7 → 0.9). The one definition in the reference's own file (upstream `cde4cd74`): cpp's `mk_struct` instantiates `Ctl` (0.4 → 0.9); mobile's Expo module `definition`s call `greet` in Kotlin and Swift and the React Native `takePicture` calls `capture` (0.7 → 0.9); routers' Expo and Next.js `GET` routes reference their handlers (0.7 → 0.9), and the Expo and TanStack page routes call `Index` and `Posts` by exact name at 0.9 where React's convention answered 0.8; servers' Flask `hello`, gin `ping` and the Vapor `routes` function and route call their file's handler (0.4, 0.4, 0.7, 0.7 → 0.9); synthesis' Kotlin `greeting` calls `platformName` (0.7 → 0.9), and Go's `New` and `NewDiscovery` reference and construct their file's `Discovery` by exact name at 0.9 where the Go convention answered 0.7. A lone candidate judged by language family (upstream #3052): mobile's Objective-C `Caller::run` references the Swift `Greeter`, and synthesis' TypeScript `checkout` thunk calls the JavaScript `dispatch` (0.5 → 0.9). The caller's own copy of a duplicated module (upstream `81559dcc`) and the C, C++ and Objective-C ranking move no golden edge | `scripts/regen-goldens.sh --write cpp csharp mobile php routers scala servers synthesis`                                                                                                                                   |
| `fix(rust): use bindings follow Rust's scopes, and module paths walk the crate's modules`      | rust                                                         | `edges.json`, `refs.json`, `colby.db`                             | a `use` path walks the crate's modules from the one it is written in (upstream #3014): `consumer.rs`'s `use crate::{Bits, Greet, UnitStruct};` binds the crate root's union, trait and struct (`lib.rs`), three `imports` edges at 0.9 that were unresolved references; no node, file or other edge moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write rust`                                                                                                                                                                                    |
| `fix(rust): a private item, or one another crate holds, no longer takes a name a file imports` | rust                                                         | `nodes.json`, `colby.db`                                          | a Rust type alias records its visibility (upstream #2692): `impl_ownership.rs`'s `impl Iterator for Parents` associated `type Item` reads `private`, where it read no visibility; no edge or reference moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `scripts/regen-goldens.sh --write rust`                                                                                                                                                                                    |
| `fix(aspnet): name attribute routes the way ASP.NET Core does`                                 | servers                                                      | `nodes.json`, `edges.json`, `colby.db`                            | ASP.NET attribute routes are named as ASP.NET Core builds them (upstream #3389): `UsersController.cs`'s `[Route("api/[controller]")]` route `GET /api/[controller]/{id}` is `GET /api/Users/{id}`, so the route node's name, qualified name and id (which holds the path) change and its `references` edge to `App.Controllers::UsersController::Get` (exact-match 0.9) keeps its target under the new source id; `Program.cs`'s minimal API `GET /hello` and every other node, edge, reference and file are unchanged                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | `scripts/regen-goldens.sh --write servers`                                                                                                                                                                                 |
| `fix(extract): a Python module-level assignment's value belongs to the assigned name`          | servers, synthesis                                           | `edges.json`, `refs.json`, `colby.db`                             | a Python module-level assignment's right-hand side is walked under the variable it assigns (upstream #693 for Python), and the declaration's scan of function values skips it (upstream #2743 for Python): servers' `flask/app.py` `app = Flask(__name__)`, `fastapi/main.py` `app = FastAPI()` and `router = APIRouter(prefix="/items")` and `django/shop/urls.py` `urlpatterns = [path(...)]` and synthesis' `python/tasks.py` `app = Celery("tasks")` gain their calls as unresolved references from the variables (the callees come from outside packages), where nothing was recorded; `urls.py`'s function value `views.product_list` (6:28) is referenced from `urlpatterns` instead of the file. No node, file or other edge moves; servers is regenerated on top of the `fix(aspnet): name attribute routes the way ASP.NET Core does` row above and keeps its renamed route                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `scripts/regen-goldens.sh --write servers synthesis`                                                                                                                                                                       |
| `test(csharp): regenerate the C# golden the method-group values move`                          | csharp                                                       | `refs.json`, `colby.db`                                           | a member access passed as a value is a method group that keeps its receiver (upstream #3391): `Store.cs`'s `new Store(Console.Out)` records the function value `Console.Out`, one unresolved `function_ref` reference more, which links nothing (no project method is named `Out`, and a property read is captured the same way and links no method); no node, edge or file moves. Calls through `?.` and `!.`, `this.` and `base.` calls and calls on a bare call's result move no golden artifact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | `scripts/regen-goldens.sh --write csharp`                                                                                                                                                                                  |
| `test(bench): add a Pascal corpus of Delphi units`                                             | pascal                                                       | all (new corpus)                                                  | a new corpus: the Delphi units of upstream's `pascal-param-attributes`, `pascal-for-in-var` and `pascal-delphi-syntax` tests at `461a5d87` (#2778, #2781, #2816) and two units for routine bodies and class heads, captured with this release's Pascal extraction (see [Pascal fixture](#pascal-fixture))                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `scripts/regen-goldens.sh --write pascal`                                                                                                                                                                                  |
| `test(go): regenerate the goldens the Go declaration rules move`                               | go, synthesis                                                | `nodes.json`, `edges.json`, `refs.json`, `colby.db`               | a Go method and a package-level var or const are exported by their name's case (upstream `90c5dc6f`, #3043): go's `config.go` constants `PhaseDraft` and `PhaseFinal` and variables `ErrNoRun` and `ErrTooLate`, `api.pb.go`'s `PayrollRequest::Reset` and `PayrollRequest::GetAmount` and `generator.go`'s `Emitter::Emit` read exported (`is_exported` 0 → 1), and so do synthesis' Go methods `Discovery::Refresh`, `Engine::GET`, `Engine::Use`, `Context::Next`, `sysDeptController::List`, `sysDeptController::Add`, `server::SayHello`, `UnimplementedGreeterServer::SayHello`, `MemStore::Set` and `base::Get`. A struct references the types its fields are declared with (upstream #2655), a func-typed field's parameter and result types included: synthesis' gin `Context` and `Engine` reference `HandlersChain`, the project type their named fields `handlers` and `Handlers` are declared with, and `refresh.go`'s `Options` and `Discovery` reference `Group`, the result type of their func-typed fields `RefreshF` and `refreshf` (four `references` edges, exact-match 0.9); the `context.Context` parameter of each of those two func-typed fields is recorded as an unresolved reference (two rows, both in `refresh.go`). No node, file or doc comment comes or goes; interface method signatures, doc-comment groups and directives move no golden artifact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write go synthesis`                                                                                                                                                                            |
| `test(resolve): regenerate the goldens the JS module paths move`                               | svelte, typescript, vue                                      | `edges.json`, `refs.json`, `colby.db`                             | an import statement in a Vue or Svelte component links the component to the module's file, and a scoped package a tsconfig path maps to a project file links that file (upstream #2528): svelte's `Widget.svelte` imports `./util` (`src/lib/util.ts`), vue's `App.vue` (lines 7 and 8) and `Counter.vue` (line 6) import `../composables/useCounter` (`src/composables/useCounter.ts`), and typescript's `alias_consumer.ts` imports `@fixture/aliased`, which the inherited `"@fixture/*": ["*"]` path maps to `src/aliased.ts`: five `imports` edges at 0.9 (`import`) that were unresolved references. `App.vue`'s `import Counter from './Counter.vue'` keeps its target and is resolved by the import resolver (0.7 `file-path` → 0.9 `import`). No node or file comes or goes; the re-export rules move no golden artifact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | `scripts/regen-goldens.sh --write svelte typescript vue`                                                                                                                                                                   |
| `fix(extract): a JS/TS callee that names nothing records no reference`                         | routers, synthesis, typescript                               | `refs.json`, `colby.db`                                           | a TS/JS call whose callee is no name and no member chain records no reference, and a wrapped callee is the plain call (upstream #2742): four unresolved references that named a callee's whole text go, routers' `apps/tanstack/src/routes/index.tsx` `createFileRoute('/')` (3:21) and `posts.tsx` `createFileRoute('/posts')` (3:21), the curried calls whose inner `createFileRoute` call keeps its own reference, synthesis' `js/src/events.js` `handlers[kind]` (21:9), a subscript, and typescript's `callable_semantics.ts` `Effect.fn("Screen.wrapped")` (22:25), the curried wrapper whose inner `Effect.fn` call keeps its own. No node, edge, file or other reference moves; the TanStack resolver and the object-registry pass read the source text, not these references                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `scripts/regen-goldens.sh --write typescript routers synthesis`                                                                                                                                                            |
| `fix(extract): a function in a JS/TS initializer is referenced once, by what it declares`      | routers                                                      | `edges.json`, `refs.json`, `colby.db`                             | a TS/JS module-level constant's or variable's initializer walked under it, an owned object literal included, and a class property's initializer, now walked under the property, are skipped by the declaration's scan of function values (upstream #2743): the three references from a file to a function an initializer already references from its constant go, `apps/tanstack/src/routes/index.tsx` (4:13, `Index`, still referenced from `Route`) and `posts.tsx` (4:13, `Posts`, from `Route`) and `apps/vue/src/router/index.ts` (7:42, `Home`, from `router`), with the unresolved twin of `apps/angular/src/app/app.routes.ts`'s `HomeComponent` (5:25) the file held beside the one from `routes`. No node, file or other edge moves. typescript's `exports.ts` `constAlias = constTarget` keeps its reference from the file: the value is a bare name, which the walk under `constAlias` does not capture and the scan of the declarator still reads, as upstream's does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write routers`                                                                                                                                                                                 |
| `test(extract): regenerate the typescript golden over the JS module paths`                     | typescript                                                   | `refs.json`, `colby.db`                                           | typescript captured with both the JS module-path rules and the callee rule: against the `test(resolve): regenerate the goldens the JS module paths move` capture, `callable_semantics.ts`'s unresolved `Effect.fn("Screen.wrapped")` reference (22:25) goes, the curried wrapper the `fix(extract): a JS/TS callee that names nothing records no reference` row describes; both commits rewrote typescript's `colby.db`, so that row's commit keeps the module-path capture and this one rewrites it. No node, edge, file or other reference moves; `alias_consumer.ts`'s `imports` edge to `src/aliased.ts` stays                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `scripts/regen-goldens.sh --write typescript`                                                                                                                                                                              |
| `test(bench): add a .jsx file of wrapper components to the synthesis corpus`                   | synthesis                                                    | `nodes.json`, `edges.json`, `refs.json`, `files.json`, `colby.db` | a new file, `js/src/Badge.jsx` (see [Framework and synthesis corpora](#framework-and-synthesis-corpora)): its nodes, references and edges, among them the value references of `tone` and `Badge` to `BADGE_COLORS`, the `styled` wrapper's template call (`ToneButton` → `tone`), the `memo` wrapper's comparator as its function value (`QuietButton` → `areEqual`), both wrappers' `wrapped` jsx-render edges to `Button` and `Badge`'s renders of the two wrappers. No other file's node, edge or reference moves                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `scripts/regen-goldens.sh --write synthesis`                                                                                                                                                                               |

The canonicalizer strips inherently unstable timestamp columns
(`nodes.updated_at`, `files.modified_at`, `files.indexed_at`), parses JSON text
columns before re-serializing them with deterministic key order, asserts all
stored paths are relative `/` paths, ignores `edges.id` and
`unresolved_refs.id`, and normalizes `.schema` text with the same rules used by
`crates/codegraph-store/tests/schema_parity.rs`.

### Godot fixture

A second golden fixture, `reference/golden/godot/`, guards Godot-specific
extraction that the mini fixture cannot reach — there are no `.gd`/`.tscn`/
`project.godot` files in `mini`. It captures the framework-resolver output for:

- **F1** — an autoload call (`GameFlow.return_to_map()`) resolving to the unique
  same-named `func` in the bound script (a `framework`-resolved `Calls` edge),
  alongside the coexisting singleton-constant edge.
- **F2** — signal-handler connections (`.connect(_on_pressed.bind(button))` and
  `.connect(Callable(self, "_on_input"))`) resolving to the handler `func`s
  (`Calls` edges).
- **F3** — a `.tscn` `ExtResource` script attachment (`main.tscn` →
  `stage_manager.gd`), captured as a `script_attach` unresolved-ref subkind.
- **UID-form autoloads** — a sidecar-UID SCRIPT autoload
  (`EffectManager="*uid://…"` resolved through `effect_manager.gd.uid` →
  `effect_manager.gd`, with an `EffectManager.apply_effect()` F1 method edge) and
  a header-UID SCENE autoload (`ComboUi="*uid://…"` resolved through
  `combo_ui.tscn`'s `uid=` header, registration-only). Both emit an
  `Autoload`-subkind UNRESOLVED ref; the `.gd.uid` sidecar is NOT indexed (it maps
  to `Language::Unknown`, so it is neither a file record nor a node).

The minimal source corpus lives at `crates/codegraph-bench/fixtures/godot/`
(`project.godot`, `game_flow.gd`, `stage_manager.gd`, `main.tscn`,
`effect_manager.gd`, `effect_manager.gd.uid`, `combo_ui.tscn`).

Regenerate it with `scripts/regen-goldens.sh --write godot` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The extraction and `--gen-golden` steps are both byte-stable: re-running the
index or the dump reproduces identical `nodes.json`/`edges.json`/`refs.json`/
`files.json`/`schema.sql`. The `generated_golden_matches_committed_godot_fixture`
and `upstream_db_is_self_equivalent_to_godot_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce this.

Two properties this recipe does NOT claim, for every fixture below as well:

- **`colby.db` is not byte-reproducible.** SQLite's header carries a change
  counter, so a freshly indexed database differs from the committed one in the
  first page even when every row matches. Only the `--gen-golden` artifacts are
  compared byte-for-byte; the `.db` is an input to that dump, not a golden.
- **`schema.sql` records `.schema` statement ORDER, which can shift.** The order
  reflects how the current binary creates its objects. Regenerating a fixture
  whose committed `schema.sql` was produced by an earlier binary can therefore
  reorder statements (e.g. `idx_edges_identity`) with no schema change. Always
  regenerate `schema.sql` from the database you are committing — steps 3 and 4
  do exactly that, which keeps the pair self-consistent — and review an
  order-only diff as expected rather than as drift.

The schema normalization helper is replicated inside `codegraph-bench` rather
than extracted into `codegraph-store` to avoid changing store source during the
parallel CRUD work. It preserves `.schema` statement order, strips optional
`IF NOT EXISTS` from `CREATE TABLE/INDEX/VIRTUAL TABLE/TRIGGER`, trims line
whitespace, removes blank lines, joins statements with `;\n`, and enforces a
final `;\n`.

### Ruby fixture

A third golden fixture, `reference/golden/ruby/`, guards Ruby `receiver.method`
extraction (upstream #1110) that the other fixtures cannot reach — there are no
`.rb` files in `mini`/`godot`. It captures the four receiver-bearing-call edge
shapes:

- **instance-method call** — `@logger.log(message)` is recorded with its
  receiver, `@logger.log` (G11), and stays unresolved: an instance variable
  carries no type the resolver reads, as upstream leaves it.
- **class-method call** — `Formatter.shout(message)` is recorded as
  `Formatter.shout` and resolves to it by qualified name; the constant
  receiver is also a `References` edge to `Formatter`.
- **`Const.new` construction** — `Logger.new` recorded as an `Instantiates` edge
  to the receiver class `Logger`, not a `Calls` edge to `new`.
- **bare `include`** — `include Greeting` still records an `Implements` edge
  (regression guard: the receiver.method path must not disturb it).

The minimal source corpus lives at `crates/codegraph-bench/fixtures/ruby/`
(`service.rb`, `logger.rb`).

Regenerate it with `scripts/regen-goldens.sh --write ruby` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

Like the Godot fixture, both the index and the dump are byte-stable, and the
`generated_golden_matches_committed_ruby_fixture` and
`upstream_db_is_self_equivalent_to_ruby_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce it.

### Python fixture

The dedicated `reference/golden/python/` fixture guards Python bare
class-as-value references plus aliased imports (#1626) without changing the
shared `mini` corpus. Its seven indexed files live at
`crates/codegraph-bench/fixtures/python/` and retain the original six positive
`References` edges:

- same-file class values in a direct return, assignment RHS, registry-pair
  value, call argument, and list literal;
- one cross-file `ImportedClass` value. The import syntax is present, but real
  Python nodes are not marked exported, so import Gate 3b is unreachable. This
  edge is intentionally resolved by Gate 3a's unique cross-file name match at
  confidence 0.8.

It also pins two negative boundaries: a tuple return does not recurse into
`TupleA`/`TupleB`, and a bare `handler` parameter remains an unresolved
`function_ref` rather than resolving to a same-named method. The undefined
`register(...)` calls used by the argument and method shapes legitimately remain
as two unresolved `calls` rows.

The added alias files pin three import-resolution contracts:

- `import top_level as top_alias; top_alias.top_func()` binds the receiver to
  module `top_level`, never to a global same-named callable;
- `from pkg import module as mod_alias; mod_alias.func()` prefers the existing
  module file `pkg/module.py`;
- `from imported_types import ImportedClass as ImportedAlias; return
ImportedAlias` preserves member-import semantics: both the import statement and
  the aliased class-as-value reference resolve to the class through the import
  (named Python imports use the absolute-module and top-level-definition
  fallback of upstream #1820, because Python symbols are never marked
  exported).

Missing/duplicate/ambiguous module aliases remain unresolved, and a claimed
module alias never falls through to global bare-name matching.

Since extraction version 14 the `pkg/__init__.py` file node carries its module
docstring (upstream #1905): a bare string literal first in a module, class or
function body is that node's docstring, joined after any preceding comment.

Regenerate it with `scripts/regen-goldens.sh --write python` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

As with every fixture, compare only `nodes.json`, `edges.json`, `refs.json`,
`files.json`, and `schema.sql` byte-for-byte. `colby.db` itself is not a
byte-reproducibility contract because SQLite updates its header change counter.
Regenerate `schema.sql` from the database being committed; statement ordering
may differ between binary versions, but its normalized statement set must not.
The tests `generated_golden_matches_committed_python_fixture` and
`python_db_is_self_equivalent_to_python_golden` enforce database/artifact
self-equivalence.

### Kotlin fixture

The dedicated `reference/golden/kotlin/` fixture guards Kotlin callable
signatures (#1495) without changing a shared corpus. Its single source file,
`crates/codegraph-bench/fixtures/kotlin/signatures.kt`, pins five positive
shapes: an explicit return, an inferred return, a generic return, a multiline
class method with a nullable generic return, and an extension function. The
`Processor` primary constructor is the negative boundary: the class signature
stays null and no constructor method is synthesized.

A Kotlin property's declared type is a `References` from the property node
(W2-03d), which upstream does not read: a deliberate difference (KEEP-RUST,
OD-8, owner decision 2026-10-11). `Processor`'s `val id: Int` is a constructor
parameter, which mints no property node, so the fixture is unchanged;
`kotlin_property_types_are_references` in `type_references.rs` and the sync
case `kotlin_property_type_of_an_added_class` pin the behavior.

Regenerate it with `scripts/regen-goldens.sh --write kotlin` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

As with every fixture, only the five text artifacts are byte-compared;
`colby.db` is not byte-reproducible. Compare `schema.sql` by normalized statement
set when an older binary changes statement ordering. The tests
`generated_golden_matches_committed_kotlin_fixture` and
`kotlin_db_is_self_equivalent_to_kotlin_golden` enforce database/artifact
self-equivalence.

### Scala fixture

`reference/golden/scala/` guards the Scala 3 inheritance and companion-object
fixes from upstream #1823 and #1824. Its two-file corpus under
`crates/codegraph-bench/fixtures/scala/` pins all of these as one contract:

- the `tree-sitter-scala` 0.26.3 grammar accepts a class with multiple
  constructor parameter lists whose parent constructor also has multiple lists;
- one `extends A(...) with B with C` clause emits three separate, bare-name
  `Extends` edges;
- a Scala `object` is a `module`, while its same-named companion remains a
  `trait`; the inheritance edge resolves to the trait even when the object
  appears first in the file.

Regenerate it with `scripts/regen-goldens.sh --write scala` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

`generated_golden_matches_committed_scala_fixture` and
`scala_db_is_self_equivalent_to_scala_golden` pin the canonical artifacts and
database-to-artifact agreement.

### Dart fixture

`reference/golden/dart/` guards upstream #1784 / PR #1865. The focused Dart 3
corpus at `crates/codegraph-bench/fixtures/dart/extension_type.dart` proves an
`extension type MetersT` is class-like and owns `MetersT::km` and
`MetersT::report` as methods with their complete spans; `Widget::half` is the
ordinary-class control. This prevents either the old top-level-function shape
or the later complete member drop from returning unnoticed.

Since `feat(extract): Dart mixins, implements, mixin applications and member
docs`, a mixin application `class A = B with M;` is named `A` rather than
`<anonymous>`, so its node id changes; the formula does not, the name is one of
its inputs (OD-5). No committed corpus holds a mixin application, a `with` or
`implements` list, a member dartdoc or a generic call, so no golden changed
(`scripts/regen-goldens.sh --check`: every corpus identical); the extractor
tests `inheritance_clauses`, `dart_member_docs` and `dart_generic_calls` pin
the behavior.

Regenerate it with `scripts/regen-goldens.sh --write dart` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

`generated_golden_matches_committed_dart_fixture` and
`dart_db_is_self_equivalent_to_dart_golden` enforce the same two-layer
self-equivalence as the other re-indexable corpora.

### C++ fixture

A fourth golden fixture, `reference/golden/cpp/`, guards C++ `base_class_clause`
inheritance extraction (upstream #1043) that the other fixtures cannot reach —
there are no `.cpp`/`.hpp` files in `mini`/`godot`/`ruby`. It captures the
general C++ inheritance shapes plus templated-base stripping:

- **single public base** — `class D : public Base` resolving to `Base`
  (an `Extends` edge; the `public` access specifier is skipped).
- **templated base (stripped)** — `class T : public Container<int>` resolving to
  `Container` (template args stripped to the base name).
- **multiple inheritance** — `class Both : public Container<char>, public Plain`
  emitting two `Extends` edges (to `Container` and `Plain`).
- **struct base** — `struct S : Container<double>` resolving to `Container`
  (struct inheritance goes through the same path as class inheritance).
- **`::`-qualified templated base** — `class Q : public ns::Tpl<int>` recording
  an `Extends` ref to `ns::Tpl` (qualified head kept, template args stripped).
  Since the C++ namespace-prefix work (Release D) stores `Tpl`'s qualified name as
  `ns::Tpl`, this ref now RESOLVES to a real `Extends` edge (`Q` → `ns::Tpl`) in
  `edges.json` instead of remaining an unresolved ref.
- **plain derived declarations in `.h`** — `plain_derived.h` is promoted from
  the extension-default C parser to C++ by a full-source, lexically masked
  `class/struct Derived : Base` probe. It covers access modifiers, `virtual`,
  qualified names, and templated bases. `plain_header_negatives.h` pins the
  false-positive boundary: comments, strings, character literals,
  preprocessor text, bitfields, labels, and ternaries do not promote C source.

Three further files exercise the Release D C++ extraction gains:

- **namespace prefix + `ns::fn()` resolution** — `namespaced.cpp` defines
  `namespace ns { void compute() {} }` (qualified name `ns::compute`) and calls
  `ns::compute()` from `run_namespaced`. The extractor records the call with
  the scope it is written with, `ns::compute` (G13), so it resolves to a `Calls`
  edge through the qualified-name matcher (`resolvedBy: qualified-name`).
- **template-argument call stripping** — `templated_call.cpp` defines
  `template <typename T> void process(T)` and calls `process<int>(0)`; the
  `<int>` template args are stripped at extraction so the call links to `process`.
- **Unreal-Engine reflection-macro recovery + `.h` C++ detection** — `ue_actor.h`
  is a lean UE header whose only C++ signal is `class ENGINE_API UFoo : public
UObject` plus line-leading `GENERATED_BODY()`/`UPROPERTY(...)`/`UFUNCTION()`,
  a member-level `ENGINE_API`, and no explicit `public:`. Content sniffing
  reclassifies the `.h` to C++, and the offset-preserving pre-parse blanking
  recovers the `UFoo` class + its `Extends UObject` clause (both dropped before).

Five further files exercise the Batch B C/C++ gains:

- **C leading attribute macros** (upstream #1311) — `attr_macro.c` is the one `.c`
  file in this corpus (extension-mapped to `Language::C`, so it guards the C
  walker, not the C++ one). It `#define`s an attribute macro + a `VOID` macro,
  `typedef`s `UINT32`, and declares four functions: two behind the macro
  (`GoodName` with a macro return type, `LostName` with a typedef'd one), one
  without it (`NoAttr`, the control), and one pointer-returning (`PtrRet`).
  tree-sitter's C grammar reads the macro as the type and the real return type as
  the declarator, so before the fix these indexed under the RETURN TYPE's name
  (`VOID` / `UINT32`); the golden now pins all four under their real names with
  their real return types. The blank fires ONLY because `#define SEC_ATTR
__attribute__((section(".init")))` is visible IN THIS FILE — the pass demands
  same-file `#define` proof that a leading token is attribute-like, so this fixture
  also pins that evidence requirement, not just the macro's name.

- **namespaced out-of-line method + fully-qualified call** (upstream #1310) —
  `namespaced_member.hpp` declares `namespace simulator { class ManifestStartup }`
  with a static `Apply`, and `namespaced_member.cpp` defines it OUT OF LINE inside
  the same namespace block, then calls it through the fully-qualified path
  (`simulator::ManifestStartup::Apply(1)`) from a function OUTSIDE the namespace.
  The receiver qualifier is spelled relative to the namespace, so the golden pins
  the method at `simulator::ManifestStartup::Apply` (matching the class node's
  `simulator::ManifestStartup`) plus the `Calls` edge
  `run_manifest → simulator::ManifestStartup::Apply` resolved by
  `qualified-name` — the edge that a namespace-less qualifier loses. The call
  is recorded by its full path, an exact qualified-name match.

- **out-of-line template method receivers** (upstream #1309) —
  `template_method.cpp` declares `template <typename T> class Box` with `get` /
  `set` and defines both OUT OF LINE (`template <typename T> T Box<T>::get()`).
  The receiver qualifier carries `<T>`, which the class node never spells, so the
  golden pins both methods at `Box::get` / `Box::set` (template args stripped)
  plus the `contains` edges from `class Box` to each — the link that a `Box<T>::`
  qualifier breaks.

A further file exercises the Batch B explicit-operator gain (upstream #1268):

- **explicit operator calls** — `operators.cpp` defines `struct Vec2` with
  `operator+` / `operator[]` / a plain `get`, then calls each through the
  EXPLICIT syntax (`a.operator+(b)`, `a.operator[](3)`, `p->operator+(b)`) plus
  one plain `a.get()` control. tree-sitter-cpp strands the `operator_name` in an
  ERROR child, so before the fix the extractor emitted the bare receiver (`a`)
  and no edge existed; the golden now carries four `Calls` edges resolved by
  `instance-method` at confidence 0.9 (`Vec2::operator+` twice,
  `Vec2::operator[]`, `Vec2::get`).

Seven further files exercise the Tier 3 aggregate work — MSVC COM `interface`
(upstream #1519) and first-class `union` nodes (upstream PR #1516). **This corpus
is the C-FAMILY corpus, not a strictly-C++ one**: it already held a `.c` file, and
Tier 3 adds a `.mm` file whose extension maps to the ObjC spec, so `cpp/` names the
family rather than the dialect.

- **MSVC COM `interface` positives** — `com_interface.hpp` carries `struct SControl`
  as the control plus three `interface` shapes (`IWidget : IBase` with a base clause,
  `IPlain` without one, and `INewlineBrace` with the brace on the next line). The
  keyword is not C++, so tree-sitter reads each as a `function_definition`: the
  container became a `function`, its member `Run` a free `function` instead of a
  `method`, and the base clause vanished. The offset-preserving pre-parse rewrites
  the line-leading keyword to `struct` + 3 spaces (9 bytes → 9 bytes, so every line
  and column is unchanged), and the golden now pins all three as `struct` with
  `IWidget::Run` a `method` and TWO `extends IBase` refs. `int interface_count = 0;`
  is the mid-line negative in the same file.
- **MSVC COM `interface` negatives** — `neg_interface.hpp` holds the five shapes the
  guard must DECLINE, and pins them by extraction-INVARIANCE rather than by "the
  substitution did not fire": a block comment containing `interface INegComment;`, a
  C++/CLI `interface class`, an `interface struct`, a raw string containing a full
  `interface INegGhost {…};` declaration, and a `#define` continuation line carrying
  `interface INegMacro`. The golden pins exactly THREE nodes, the sharpest value
  being `INegCli`'s `docstring` — the verbatim `interface INegComment;`. A
  comment-blind substitution rewrites that string to `struct    INegComment;`, which
  is how a leaking guard is caught. `INegCli`/`INegStructKw` staying `function` is
  pre-existing garbage from the C++/CLI misparse and is deliberately preserved.
- **C union** — `union_agg.c` (the second `.c` file, so the C walker is under test)
  covers `union Named` plus both `typedef union` RE-KINDS (`AnonU` and `NamedU` were
  `type_alias` before and are `union` now — node ids change), with `struct Ctl` /
  `AnonS` as controls, the negatives `union Fwd;` and `struct FwdS;` (bodiless
  forward declarations, unindexed), and `union { int q; } anon_var;`, the unnamed
  union defined in a declaration, which is `union anon_var`: it takes its
  variable's name (upstream #2446; it minted nothing before).
  `typedef union NamedTag { … } NamedU;` mints exactly ONE node named `NamedU`;
  the tag never becomes a node.
- **C++ union member method** — `union_agg.cpp` gives `union WithMethod` and
  `struct SWithMethod` a SAME-NAMED `read_field`, plus one call on each receiver.
  Before the fix the union's member leaked to file scope as a free `function`, so
  `w.read_field()` bound `SWithMethod::read_field` — a FALSE edge to the wrong type,
  not merely a missing one. The golden pins each call on its own receiver's member,
  so receiver type has to decide.
- **ObjC union** — `union_agg.mm` is the repo's ONLY Objective-C fixture (`.mm` maps
  to the ObjC spec). It pins `union ObjcU` beside `struct ObjcS`.
- **`Calls` → `Instantiates` promotion** — `instantiate_agg.cpp` has `Reg r = Reg();`
  where the union is the only node of that name (measured pre-fix: a DANGLING `calls
Reg` ref, because no union node existed to bind), with `Ctl c = Ctl();` as the
  control. The golden pins `instantiates mk_union -> union:Reg` and NO surviving
  `calls` edge.
- **`Instantiates` candidate ranking** — `instantiate_rank.cpp` has `Value v{1};`
  competing against a same-named `void Value()`. Measured pre-fix it bound
  `function:Value`, the WRONG target; the golden pins the union winning, with
  `Packet p{2};` as the control. Kept in a SEPARATE file from the promotion case on
  purpose: one file mixing both mechanisms would make either revert-proof ambiguous.
- **C designated-initializer macros** — `designated_macro.c` keeps
  `RESET_CONFIG(.field = VALUE)` bounded to its argument list so the following
  `after_reset` / `final_value` declarations remain independent functions.
- **C++ raw-string opacity** — `raw_string.cpp` proves annotation/macro text
  inside a raw string is never blanked while a genuine annotation whose argument
  contains a raw string still balances on its real closer.
- **C++ pure virtual ownership** — `pure_virtual.cpp` pins `= 0` declarations as
  abstract methods owned by `AbstractStore`, with overrides, prototypes, data
  fields, and function-pointer fields as controls. The same rule adds the four
  previously missing abstract `Ping` members to the existing
  `com_interface.hpp` controls; no pre-existing node or edge is removed.
- **C++ constructor owner/arity proof** — `constructor_resolution.cpp` emits a
  `Calls` edge only when one lexically owned constructor accepts the local
  initializer's positional arity. It pins default/braced/value positives plus
  aggregate-only, overload-ambiguous, namespace-ambiguous, and explicit-owner
  controls. Internal constructor probes are consumed after resolution and never
  remain as dangling call references.

**Why the union/struct members are named `read_field` and not `get`.** `get` is the
only duplicated symbol name in this corpus already (`operators.cpp:5` `Vec2::get`
and `template_method.cpp:12` `Box::get`), and one of those carries a live
2-candidate `calls` edge. Naming the new members `get` would take that candidate set
to four and put an existing, unrelated golden edge at risk of re-pointing — drift in
files this change has no business touching. `read_field` keeps the property that
matters (two same-named members inside the new file, so receiver type must
disambiguate) and drops the one that only adds risk.

The minimal source corpus lives at `crates/codegraph-bench/fixtures/cpp/`
(`attr_macro.c`, `base.hpp`, `com_interface.hpp`, `derived.cpp`,
`instantiate_agg.cpp`, `instantiate_rank.cpp`, `namespaced.cpp`,
`namespaced_member.cpp`, `namespaced_member.hpp`, `neg_interface.hpp`,
`operators.cpp`, `constructor_resolution.cpp`, `plain_derived.h`, `plain_header_negatives.h`,
`pure_virtual.cpp`, `raw_string.cpp`, `designated_macro.c`,
`template_method.cpp`, `templated_call.cpp`, `ue_actor.h`, `union_agg.c`,
`union_agg.cpp`, `union_agg.mm` — 23 files). The inheritance base
classes live in a `.hpp` file (not `.h`,
which maps to `Language::C` by extension); `ue_actor.h` deliberately uses `.h` to
guard the content-based C++ reclassification, and `attr_macro.c` uses `.c` so the
C walker (not the C++ one) is the thing under test.

Regenerate it with `scripts/regen-goldens.sh --write cpp` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

Like the Ruby fixture, both the index and the dump are byte-stable, and the
`generated_golden_matches_committed_cpp_fixture` and
`cpp_db_is_self_equivalent_to_cpp_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce it.

### Rust fixture

`reference/golden/rust/` is the repository's Rust corpus. It retains the
original unit-struct/union contracts and now also pins generic `impl` ownership
and `self.field.method()` resolution:

- **unit structs are indexed** (upstream #1513 / PR #1514) — `lib.rs` declares
  `struct UnitStruct;` beside `BraceStruct { … }` and `TupleStruct(u8)`, and gives
  all three an `impl Greet for`. A bodiless `struct NAME;` is a COMPLETE definition
  in Rust, not a forward declaration, so before the fix the unit struct produced no
  node at all — and its `implements` edge went with it, leaving `UnitStruct::greet`
  an orphan naming a type the graph did not contain. The golden pins exactly three
  `struct` nodes and **four** `implements` edges (three structs + the union).
- **`union` is a first-class kind** (upstream PR #1516) — `union Bits` carries an
  inherent `impl` (`raw`) and a trait `impl` (`greet`). The golden pins `union:Bits`
  with `contains union:Bits -> method:raw`, `contains union:Bits -> method:greet` and
  `implements union:Bits -> trait:Greet`.
- **cross-file resolution** — `consumer.rs` calls `u.greet()` / `b.greet()` on a
  `&UnitStruct` and a `&Bits`, so `implements` and method resolution have to work
  across files rather than only within one.
- **implementing-type ownership** — `impl_ownership.rs` covers generic,
  lifetime, reference, qualified, inherent, and trait impls. Methods qualify
  under the implementing type, not the trait; only trait impls emit
  `Implements`. Tuple, `dyn`, raw-pointer, and primitive impls remain ordinary
  functions because there is no single safe owner.
- **validated self/field calls** — `self_field.rs` pins
  `self.inner.run()`/reference/`Box` wrappers to the unique project field type.
  `Option`, `Vec`, `Mutex`, generic, external, and ambiguous field types stay
  unresolved. A direct `self.method()` keeps the receiver and resolves only to
  the enclosing method owner's exact qualified member, including split inherent
  impls and trait impls. The corpus includes same-named decoys and a missing
  owner method; the latter stays in `refs.json` and never falls through to a
  global same-name guess. Genuine `self.run()` recursion keeps its self-edge,
  now at qualified-name confidence rather than proximity confidence.

**Rust instantiation.** A struct expression is an instantiation, as upstream
records it: `Bits { i: 0 }` in `make_bits` instantiates the union `Bits`, and
`Own { .. }` in `Own::from` instantiates `Own`. The corpus carries
**no `Cargo.toml`**: it is indexed, not compiled, and a manifest inside the
workspace tree could confuse `cargo`.

The four source files are `lib.rs`, `consumer.rs`, `impl_ownership.rs`, and
`self_field.rs`.

Regenerate it with `scripts/regen-goldens.sh --write rust` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

`generated_golden_matches_committed_rust_fixture` and
`rust_db_is_self_equivalent_to_rust_golden` enforce byte-stability.

### Lua fixture

`reference/golden/lua/` guards #1616 function expressions in assignments and
table fields. Its single `handlers.lua` source pins:

- `local localFn = function ... end` as one `Function` and no duplicate
  `Variable`;
- `M.assignedFn = function` and `M["bracketFn"] = function` as methods qualified
  `M::assignedFn` / `M::bracketFn`;
- nested constructor fields as `M.callbacks::onStart` and
  `M.callbacks::onStop`, while a computed key remains dynamic and emits no
  callable;
- every body `helper()` call attributed to its synthesized callable;
- `localFn()`, `M.assignedFn()`, and `M:assignedFn()` resolving to the intended
  target, with dot and colon calls sharing `M::assignedFn`.

Regenerate it with `scripts/regen-goldens.sh --write lua` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

`generated_golden_matches_committed_lua_fixture` and
`lua_db_is_self_equivalent_to_lua_golden` enforce byte-stability.

### Go fixture

`reference/golden/go/` byte-pins `files.generated` — the content-header
generated-file detection ported from upstream #1500 (`16e1749`) plus the
Wrangler double-`by` fix (`57e0854`). It is the repo's only Go corpus, and the
only corpus where `files.generated` is anything other than `0`.

Go is the language that forces content detection to exist: its convention for a
generated file is a **comment banner**, not a filename suffix, so a machine-written
`payroll.go` sitting beside hand-written use-cases is invisible to the path-only
`is_generated_file`. Renaming is not an option — `payroll.go` is a legal, ordinary
Go filename.

Six files pin BOTH values of the flag, three each way:

| fixture              | `generated` | what it guards                                                                                                          |
| -------------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------- |
| `payroll.go`         | **1**       | pattern 1, Go's codified `Code generated … DO NOT EDIT.` — the #1500 defect itself                                      |
| `worker_types.go`    | **1**       | pattern 6 / CG-25, Wrangler's TWO `by` clauses (`Generated by Wrangler by running …`)                                   |
| `api.pb.go`          | **1**       | the PATH signal still writes 1 with no banner present                                                                   |
| `payroll_usecase.go` | **0**       | the must-not-demote side: hand-written code beside a generated sibling                                                  |
| `nightly.go`         | **0**       | pattern 6 PRECISION — one `by` clause (`generated by running the ETL job`) is ordinary prose                            |
| `generator.go`       | **0**       | the comment-line fence: the banner is a `const` string in the function BODY, so a generator's own source is not flagged |

`payroll.go` and `payroll_usecase.go` both define `ComputePay`, which is what makes
the ranking effect observable: without the content signal the generated definition
wins on name overlap alone.

Regenerate it with `scripts/regen-goldens.sh --write go` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

`generated_golden_matches_committed_go_fixture` and
`go_db_is_self_equivalent_to_go_golden` enforce byte-stability.

### Mini schema rebuild (schema-migration recipe)

`reference/golden/mini/` is the one corpus with **no re-indexable provenance** — it
is upstream-derived, and its `files.modified_at` is a JS `Date.now()`
(`typeof(modified_at) = real`, versus `integer` in every corpus we produce). So the
recipe above cannot regenerate it: re-indexing the fixture would replace upstream's
data with ours.

An in-place `Store::open` migration is also **not** sufficient when a schema
migration adds an index. `CREATE INDEX` APPENDS a `sqlite_master` row and never
reorders an existing one, and the golden `schema.sql` is a `sqlite_master` dump
compared as a strict string, so a migrated corpus accumulates its indexes in
migration order while a freshly-created one carries them in `BASE_SCHEMA` order.
That is why `mini` and `godot` used to carry `idx_edges_identity` LAST while the
other corpora carried it alphabetically.

For a schema migration, rebuild `mini` on the fresh schema and transplant its rows.
`scripts/regen-goldens.sh --mini-transplant` does exactly this: a fresh `init` over
`crates/codegraph-bench/fixtures/mini/` creates a database from the current
`BASE_SCHEMA`, its freshly-extracted rows are replaced with mini's committed rows
(an `ATTACH` of `reference/golden/mini/colby.db`), the result is committed as
`colby.db`, and the JSON + schema goldens are re-derived from it:

```bash
scripts/regen-goldens.sh --mini-transplant
```

Two constraints in that transplant are load-bearing, and the script keeps both:

- **The `files` insert MUST use an explicit column list.** `SELECT *` fails with
  `table files has N columns but 8 values were supplied` once a column is added,
  and the omitted column correctly takes its `DEFAULT`, which is exactly the
  migrated-but-not-re-extracted semantics the goldens should pin.
- **Do NOT transplant `schema_versions`.** `codegraph_store::test_support::
finalize_current_test_fixture` calls `Store::open` on a COPY of this database
  from seven call sites. Copying `mini`'s rows would leave `MAX(version)` behind
  the current schema on a database that already HAS the new column, so
  `run_pending_migrations` would fire the `ALTER TABLE` against it and every one of
  those tests would die on `duplicate column name: …`. Keeping the fresh rows
  leaves nothing pending, so `Store::open` is a no-op on the copy.

Verify the rebuild preserved provenance and normalised the order:

```bash
sqlite3 reference/golden/mini/colby.db 'SELECT DISTINCT typeof(modified_at) FROM files;'  # real
sqlite3 reference/golden/mini/colby.db 'SELECT COUNT(*) FROM nodes;'                      # 13
sqlite3 reference/golden/mini/colby.db 'SELECT COUNT(*) FROM edges;'                      # 21
diff reference/golden/mini/schema.sql reference/golden/cpp/schema.sql                      # byte-equal
```

That last `diff` is the real proof: the rebuilt `mini` schema is now the same text
as a freshly-created corpus's, so every corpus `schema.sql` shares one hash.

### Mini resolution regeneration (OD-4)

A change that moves how `mini` resolves (its edges or unresolved references)
regenerates those two tables from Rust output while its nodes, files and project
metadata stay upstream-derived (decision OD-4 of the v0.55 program).
`scripts/regen-goldens.sh --mini-resolve` does that: the same fresh `init` as the
transplant, then mini's committed nodes, files and project metadata replace the
fresh ones, and the fresh `edges` and `unresolved_refs` stay. It refuses to run
unless the fresh node ids equal the committed ones, so every regenerated edge
and reference points at a node the golden keeps. Each regenerated row is listed
here with its reason:

- `fix(resolve): an imports reference binds the file it names, never its own
import statement`: `imports file:src/app.ts -> import:4ec14e7f…`
  (`qualified-name`, 0.95: the file's own `./math` statement) is gone, and
  `imports file:src/app.ts -> file:src/math.ts` (`import`, 0.9) replaces it
  (upstream #2392 and #2263). The first Rust regeneration of mini's references
  also adds the unresolved `function_ref` `this.value` at `src/math.ts:9:26`
  from `Counter::increment`: the argument in `add(this.value, step)` is a
  function-as-value candidate, and a `this.<member>` candidate is always kept
  (upstream `flushFnRefCandidates`). It binds nothing, since `value` is a field,
  and mini's committed rows came from an upstream build that did not record it.

The final OD-4 parity run (2026-10-20) built upstream `b635dd46` with Node
22.23.2 (`npm ci --ignore-scripts`, `tsc`, `npm run copy-assets`), ran its
`codegraph init -y` on a copy of `crates/codegraph-bench/fixtures/mini/` with
telemetry and the update check off, and compared that database with this golden
through `bench --graph-diff`. The compared copy first gained an empty
`reference_subkind` column, which the canonical form reads and upstream does not
have. Nodes, files and unresolved references are identical, so both rows above
match upstream, which records `this.value` too. Every edge has the same
endpoints, kind, position, confidence and `resolvedBy`. The differences that
remain are KEEP-RUST:

- Upstream stamps a resolved edge with the reference that produced it:
  `refName`, plus `refKind` when the reference kind is not the edge kind
  (upstream #1240, `resurrect-ref.ts`). Of mini's 21 edges the 11 that are not
  `contains` edges carry it, and Python's `Greeter()` records `refKind: "calls"`
  on its `instantiates` edge. Rust writes no such stamp: it keeps the reference
  as a `resolved_refs` row (schema 10), which a sync reads to resolve it again.
- `unresolved_refs` holds only parked references here, so it has no `status`
  or `name_tail` column and none of upstream's `idx_unresolved_status` and
  `idx_unresolved_failed_*` partial indexes (upstream #1240, #2392, #2450): a
  sync looks up the parked references a change can satisfy by their names. It
  has `reference_subkind` (migration 6) instead, and the `resolved_refs` table
  with its two indexes (migration 10) has no upstream counterpart.
- There is no `name_segment_vocab` table (upstream #1136): explore derives
  identifier segments at query time, recorded as a design substitution in
  `docs/upstream-sync/UPSTREAM.md`.
- `idx_nodes_kind` indexes `kind` alone. Upstream's migration 10 (#1988) widens
  it to `(kind, file_path, start_line, id)` for its synthesis refresh. Resolution
  here orders candidates itself (upstream CG-33), and the synthesis stage belongs
  to the follow-up pull request (W7-14 to W7-18).

The v0.56.0 OD-4 parity run (2026-11-26) built upstream `e8ddc4e2` the same way
(`npm ci --ignore-scripts`, `tsc`, `npm run copy-assets`, on 2026-11-25; a fresh
`tsc` build matched the `dist` it ran byte for byte, and its copied assets match
`src`), ran its `codegraph init -y` under Node 22.23.2 on a copy of the fixture
with a private home directory and telemetry and the update check off, and
compared that database with this golden through `bench --graph-diff`. A fresh
Rust index of the fixture is identical to this golden, so the comparison is with
the current Rust output. The compared copy again gained an empty
`reference_subkind` column; upstream has every other column the canonical form
reads. Nodes, files and unresolved references are identical, so both rows above
still match upstream. The 11 edges that are not `contains` edges differ only by
the `refName` stamp, and `refKind: "calls"` on Python's `Greeter()`; their
endpoints, kind, position, confidence and `resolvedBy` match. The schema differs
as above, plus one index: upstream's migration 16 (#2630) adds
`idx_unresolved_failed_module_member`, another partial index over the `status`
and `name_tail` columns this `unresolved_refs` does not have, and the 2026-10-22
audit records that Rust needs no counterpart (pass B row 24 of
[`POST_V1_6_2_MAIN_2026-10-22.md`](upstream-sync/POST_V1_6_2_MAIN_2026-10-22.md)).
`idx_nodes_kind` still indexes `kind` alone: the synthesis stage (W7-14) sorts
the nodes of a kind it walks into upstream's `(file_path, start_line, id)` order
itself (`node_order` in `crates/codegraph-resolve/src/synthesis/stage.rs`).
Classed as an unported row of that audit (a), a documented KEEP-RUST difference
(b) or a defect of v0.56.0 (c), every difference is (b): the stamps and the
schema items are the four KEEP-RUST items above, and the new index belongs to
the second.

### Metal fixture

A fifth golden fixture, `reference/golden/metal/`, guards Metal Shading Language
support (upstream #1121 / `cc89146`). MSL ≈ C++14 and rides the existing
`tree-sitter-cpp` grammar — `.metal` maps to `Language::Cpp` with **no new
`Language` variant**. It guards the `.metal`-gated `[[attribute]]` blank: MSL's
post-declarator attributes (`float4 position [[position]];`) otherwise misparse a
struct field into a spurious `extends` edge from the struct to the field's own
type. The corpus (`crates/codegraph-bench/fixtures/metal/shader.metal`) defines
`float4`/`float2` structs, a `VertexIn` struct whose fields carry
`[[position]]`/`[[user(locn0)]]` attributes on those self-defined types, and a
`vertex_main` function that calls a `tint` helper. The golden must show:

- `shader.metal` with `"language": "cpp"`;
- `VertexIn`/`float4`/`float2` as ordinary structs with **no `Extends` edge**
  (the attribute blank prevents the spurious `VertexIn extends float4`);
- the intra-shader `vertex_main` → `tint` `Calls` edge.

The `[[attribute]]` blank fires ONLY for `.metal` files; a `.cpp`/`.hpp` with a
regular `[[nodiscard]]` attribute is byte-identical through pre-parse (proven by
the `metal_attribute_blanked_only_for_dot_metal` unit test in `lang/cpp.rs`).

### CUDA fixture

A sixth golden fixture, `reference/golden/cuda/`, guards CUDA support (the
CUDA-language parts of upstream #1172 / `e1a8d88`). CUDA ≈ C++ + dialect tokens
and likewise rides `tree-sitter-cpp` — `.cu`/`.cuh` map to `Language::Cpp` with
**no new `Language` variant**. It guards the CUDA pre-parse blank (execution-space
specifiers + `<<<grid, block>>>` launch configs, offset-preserving and
brace-balance-checked) and macro-defined-kernel name recovery. The corpus
(`crates/codegraph-bench/fixtures/cuda/kernel.cu`) defines a `__global__ void
add_kernel`, a templated `__global__ scale_kernel`, a
`DEFINE_FLASH_FORWARD_KERNEL(my_kernel, …)` macro-defined kernel, and a `launch`
host function with a plain launch and a templated launch. The golden must show:

- `kernel.cu` with `"language": "cpp"`;
- `add_kernel`, `scale_kernel`, `my_kernel`, `launch` as functions — the
  macro kernel under its real name `my_kernel`, NOT `DEFINE_FLASH_FORWARD_KERNEL`;
- host→kernel `Calls` edges `launch` → `add_kernel` and `launch` → `scale_kernel`
  (the `<<<…>>>` blank restores the call; the templated launch rides the
  already-landed template-argument strip).

The CUDA blank fires for `.cu`/`.cuh` files OR any C/C++-family file whose content
carries a strong CUDA marker (`__global__`/`__device__`/`__constant__`/
`cudaStream_t`), so CUDA living in `.h`/`.hpp` headers is recognized.

Regenerate both fixtures with `scripts/regen-goldens.sh --write metal cuda` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_{metal,cuda}_fixture` and
`{metal,cuda}_db_is_self_equivalent_to_{metal,cuda}_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### ArkTS fixture

A seventh golden fixture, `reference/golden/arkts/`, guards ArkTS (HarmonyOS /
OpenHarmony `.ets`) extraction (the extraction slice of upstream #1186 /
`9915221`). Unlike Metal/CUDA, ArkTS is a **new `Language::ArkTs` variant** backed
by a **dedicated `tree-sitter-arkts` grammar** — a TypeScript-superset fork that
understands the ArkUI `@Component struct` syntax `tree-sitter-typescript` cannot
parse. `.ets` maps to `Language::ArkTs`; plain `.ts` stays TypeScript. The corpus
(`crates/codegraph-bench/fixtures/arkts/component.ets`) has an `import`, a global
`function helper`, a `function driver` that calls `helper`, a `@Component struct
MyView` with a `build()` method, and a plain `class Model`. The golden must show:

- `component.ets` with `"language": "arkts"`;
- `MyView` as a `NodeKind::Struct` carrying `decorators: ["Component"]`, with its
  `build` method as a member (the `extract_struct` path);
- `helper`/`driver` functions, the `Model` class, and the `../foo` import node,
  whose `imports` reference stays unresolved: no file answers `../foo`, and an
  import never binds its own statement (upstream #2392); so does the import's
  binding reference `Foo` (`imports`, 1:9), which an ArkTS import makes as a
  TypeScript one does (upstream #1186);
- the `driver` → `helper` `Calls` edge (plain `call_expression`);
- the `MyView::build` → `helper` `Calls` edge from line 12. `tree-sitter-arkts`
  0.3 parses the call inside the `@Component struct`'s `build()` method; 0.2 did
  not, so this edge first appeared when #280 moved the grammar from 0.2 to 0.3
  and the fixture was regenerated with the recipe below. Only `edges.json` and
  `colby.db` changed.

`ARKTS_SPEC` reads the ArkUI surface (upstream #1186): its `call_types` add
`arkui_component_expression` and `leading_dot_expression`, so the `build()` DSL
calls each component it writes and each chained attribute under a leading-dot
name, and `extract_modifiers` puts a struct's, field's, method's or function's
decorator names on its node. The corpus's `build()` calls only `helper()`, and
it has no attribute chain, reactive property, emitter or router call, so no
other node, reference or synthesized edge moves. Adding the
variant is byte-neutral for `colby.schema.sql` (language is a stored TEXT value,
not DDL) and for the six existing goldens (none holds a `.ets` file).

The corpus has no `oh-package.json5`, so the ohpm walk finds no workspace member.

Regenerate it with `scripts/regen-goldens.sh --write arkts` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_arkts_fixture` and
`arkts_db_is_self_equivalent_to_arkts_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### Solidity fixture

An eighth golden fixture, `reference/golden/solidity/`, guards Solidity (`.sol`)
extraction (upstream #1170 / `1441933`). Solidity is a **new `Language::Solidity`
variant** backed by a **dedicated `tree-sitter-solidity` grammar**. `.sol` maps to
`Language::Solidity`. The corpus (`crates/codegraph-bench/fixtures/solidity/`) has
an `IERC20.sol` interface and a `Token.sol` that imports it, declares a file-level
`error` and a file-level `constant`, and a `contract Token is IERC20` carrying a
state variable, an `event`, an `enum`, a `struct`, a `modifier`, a `constructor`,
`fallback`/`receive`, and a `transfer` function guarded by the modifier that
`emit`s the event, plus a `library Math`. What it guards:

- both `.sol` files with `"language": "solidity"`;
- `contract Token` / `library Math` as `NodeKind::Class`, `interface IERC20` as
  `NodeKind::Interface`, `struct Holder` as `NodeKind::Struct`, `enum Status` as
  `NodeKind::Enum` with its `Active`/`Closed` members (bare-text `enum_value`);
- functions/modifiers/methods, including the synthetic `constructor` / `fallback`
  / `receive` method names (nameless grammar nodes);
- state variable / struct member / `event` / `error` as `NodeKind::Field` name
  nodes (direct-`name` field, no `variable_declarator`), including the file-level
  `Unauthorized` error and the file-level `MAX_SUPPLY` constant;
- the `./IERC20.sol` import node + `imports` edge;
- `is`-inheritance emitted as an `Extends` ref, promoted by the EXISTING resolver
  to an `Implements` edge `Token → IERC20` (interface target, present in-corpus);
- `emit`/header `modifier_invocation` `Calls` edges (`transfer → Transfer`,
  `transfer → onlyOwner`), resolved to same-file targets.

Because the fixture is fully self-contained, every ref resolves in-corpus, so
`refs.json` is empty and `edges.json` holds only RESOLVED edges — the expected
post-resolution state. No `FrameworkResolver` impl is involved; the
`Extends → Implements` promotion is the same path Java/C# use
(`resolver.rs:1231-1247`). Adding the variant is byte-neutral for
`colby.schema.sql` (language is a stored TEXT value, not DDL) and for the seven
existing goldens (none holds a `.sol` file).

Regenerate it with `scripts/regen-goldens.sh --write solidity` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_solidity_fixture` and
`solidity_db_is_self_equivalent_to_solidity_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### Nix fixture

A ninth golden fixture, `reference/golden/nix/`, guards Nix (`.nix`) extraction
(upstream #1190 / `7f32513`). Nix is a **new
`Language::Nix` variant** backed by a **dedicated `tree-sitter-nix` grammar**.
`.nix` maps to `Language::Nix`. Because Nix is an expression language with no
C-family `class`/`struct`/`method`/`enum` node kinds, `NIX_SPEC` has all-empty
type-sets and the extraction is driven by the `Language::Nix`-guarded
`visit_nix_node` walker extension. The corpus
(`crates/codegraph-bench/fixtures/nix/`) has a top-level lambda
`{ pkgs, lib }: …`, a `let … in`, a returned attrset with bindings, an
`import ./foo.nix`, a `pkgs.callPackage ./bar.nix { }`, an `inherit lib;`, an
`imports = [ ./foo.nix ./bar.nix ]` module list, and a curried `build = { src }:
…` lambda. What it guards:

- all three `.nix` files with `"language": "nix"`;
- a `binding` whose value is a lambda → `NodeKind::Function` with a formatted
  curried-param signature (`build` → `{ src }`, `double` → `(x)`);
- a non-lambda `binding` and each `inherit`ed name → `NodeKind::Variable`;
- `import ./foo.nix`, `callPackage ./bar.nix { }`, and the literal
  `imports`-list paths → `NodeKind::Import` nodes + `Imports` refs;
- an `apply_expression` call → `Calls` ref, deduped across curried levels
  (`pkgs.mkDerivation`, `pkgs.callPackage`, `stdenv.mkDerivation`).

The `import`, `callPackage` and `imports`-list paths to `./foo.nix` and
`./bar.nix` resolve in-corpus by import (0.9): a Nix path import names the
indexed file its path resolves to, or a directory's `default.nix`, and never a
symbol by its name, so `refs.json` retains only the three unresolved `Calls`
refs. A Nix name match into another file is dropped, and the `nix-option-path`
pass links a module's config write to its option declaration; the corpus has
no cross-file name and no `options.` declaration, so neither moves anything.
Adding the variant is byte-neutral for
`colby.schema.sql` (language is a stored TEXT value, not DDL) and for the eight
existing goldens (none holds a `.nix` file).

Regenerate it with `scripts/regen-goldens.sh --write nix` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_nix_fixture` and
`nix_db_is_self_equivalent_to_nix_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### Terraform fixture

A tenth golden fixture, `reference/golden/terraform/`, guards Terraform/OpenTofu
(HCL) extraction and its module boundaries (upstream #1173 / `6c24f4b`, #1174).
Terraform is a **new `Language::Terraform` variant** backed by a **dedicated
`tree-sitter-hcl` grammar** (`.tf`/`.tfvars`/`.tofu` → `Language::Terraform`).
HCL is intentionally generic — every top-level construct is a `block`
distinguished only by its first `identifier` child — so `TERRAFORM_SPEC` has
all-empty type-sets and extraction is driven by the `Language::Terraform`-guarded
`visit_terraform_node` walker extension. The corpus
(`crates/codegraph-bench/fixtures/terraform/main.tf`) is a single deterministic
file with a `terraform {}` settings block, a `provider "aws"`, a
`variable "region"`, a `locals` block, a `data "aws_ami" "ubuntu"`, a
`resource "aws_s3_bucket" "b"`, a `module "vpc"`, and two `output` blocks. What
it guards:

- the `.tf` file with `"language": "terraform"`;
- block-type dispatch: `resource`/`data` → `NodeKind::Class` (qualified `T.N` /
  `data.T.N`), `module` → `NodeKind::Module` (`module.M`), `variable`/`output` →
  `NodeKind::Variable` (`var.V` / `output.O`, `is_exported`), `provider` →
  `NodeKind::Namespace` (`provider.P`), `locals` attributes → `NodeKind::Constant`
  per attribute (`local.k`);
- plain attribute-expression traversal refs
  (`var.X`/`local.X`/`module.M`/`data.T.N`/`<type>.<name>`) → `References`, with
  built-in heads (`each`/`count`/`self`/`path`/`terraform`) skipped.

The traversal refs resolve through the `terraform` framework resolver, which
keeps a Terraform reference inside its module directory (0.95, `framework:
terraform`): `var.region` ×3 → `variable "region"` (from `local.tagged`,
`aws_s3_bucket.b` and `module.vpc`), `aws_s3_bucket.b` → the resource (from
`output.bucket_id`) and `module.vpc` → the module (from `output.vpc_id`), each
an EDGE, absent from `refs.json`, at the position its variable is written. The module block's wiring adds the
`:`-scoped references only that resolver reads: `module.vpc:file` (`imports`,
19:0) and `module.vpc:var.region` (21:2) stay unresolved, since `./vpc` holds no
`.tf` file, and so does `output.vpc_id`'s `module.vpc:output.id` (29:10); with
the undeclared `aws_kms_key.logs` they are the `refs.json` rows. Adding the variant is
byte-neutral for `colby.schema.sql` (language is a stored TEXT value, not DDL)
and for the nine existing goldens (none holds a `.tf`/`.tfvars`/`.tofu` file).

Regenerate it with `scripts/regen-goldens.sh --write terraform` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_terraform_fixture` and
`terraform_db_is_self_equivalent_to_terraform_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### Erlang fixture

`reference/golden/erlang/` retains the original Erlang extraction contract
(upstream #1165 / `6511722`) and now guards arity-qualified identity and
resolution (upstream `41c1075`). Erlang is form-based — a function's name lives
on its `function_clause`, the grammar emits one `fun_decl` per clause, and
`-spec`/type bodies also contain `call` nodes — so extraction remains in the
`Language::Erlang`-guarded walker extension rather than the C-family type sets.

The seven-file corpus under `crates/codegraph-bench/fixtures/erlang/` pins:

- display names remain bare (`get`, `job`, `header`), while qualified names are
  `module::function/arity`, such as `store::get/1`, `store::get/2`,
  `multi::job/1`, and `multi::job/2`;
- adjacent clauses merge only when both name and arity match (`m::f/1` remains
  one function), while same-name/different-arity definitions remain distinct;
- exports and specs select the exact arity;
- local and remote calls carry arity, so `store:get/2` resolves while the
  deliberate `store:get/3` call stays unresolved instead of binding a sibling;
- `fun store:get/1` resolves as a function-value `References` edge;
- the statically safe `erlang:spawn(single, work, Args)` MFA form resolves
  `single::work/1`; `multi::job` stays unresolved when the runtime argument
  list does not prove whether `/1` or `/2` is intended;
- commas inside `<<Name, Value>>` do not inflate `binary_arg/1` or its call
  arity;
- a macro use links its `-define` (upstream #1168): `m::g/0` references the
  constant `m::X` for its `?X` (16:20);
- the original module, record, macro, include, recursive-call, and
  type-position negatives in `m.erl` remain intact.

The unresolved set intentionally includes `store::get/3`, external library
calls such as `lists::map/2` and `maps::get/3`, `other::h/0`, the runtime
`erlang::spawn/3` calls themselves, and ambiguous `multi::job`. The corpus has
no `-behaviour`, variable-module call, escript or application resource file,
so the `implements` rule, the `erlang-behaviour` pass and the resource-term
references (upstream #1169) move nothing in it; dynamic MFA targets stay
outside it. The CLI and MCP
node lookup normalize Erlang's source spelling `mod:fn/3` to the stored
`mod::fn/3` form.

Regenerate it with `scripts/regen-goldens.sh --write erlang` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_erlang_fixture` and
`erlang_db_is_self_equivalent_to_erlang_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### CFML fixture

A twelfth golden fixture, `reference/golden/cfml/`, guards CFML / ColdFusion
extraction. CFML is a **`Language::Cfml` variant** backed by the
**dual-grammar `tree-sitter-cfml`** crate (`.cfc`/`.cfm`/`.cfs` →
`Language::Cfml`). A file's dialect is picked by a first-token sniff
(`is_bare_script_cfml`): script files parse with the bundled `cfscript` grammar
and drive the generic type-set dispatch; tag files parse with the `cfml` tag
grammar and are walked by the `Language::Cfml`-guarded tag walker
(`walk_cfml_program`). The corpus (`crates/codegraph-bench/fixtures/cfml/`) has
three deterministic files — a script `Base.cfc`, a tag `Widget.cfm`, and a
bare-script `Gadget.cfs`. What it guards:

- all three files with `"language": "cfml"`;
- `Base.cfc` (script) → `NodeKind::Class` `Base` (named from the FILE — the
  cfscript `component` is unnamed) + `NodeKind::Method` `Base::ping`;
- `Widget.cfm` (tag) → `NodeKind::Class` `Widget` (from the `name` tag-attr,
  spanning to its close tag on line 5) + `NodeKind::Method` `Widget::doThing`
  (access `public`, returntype `void`), and a tag `extends="Base"` → `Extends`;
- `Gadget.cfs` (bare script) → `NodeKind::Class` `Gadget` (from the FILE) +
  `NodeKind::Property` `x` + `NodeKind::Method` `Gadget::doThing`, and a
  script-style `extends="Base"` (`component_attribute`) → `Extends`, recorded
  at the attribute value;
- both `extends Base` refs RESOLVE to the `Base.cfc` component (edges);
  `Gadget.doThing`'s `helper()` call → an unresolved `helper` ref.

The corpus holds none of the other CFML shapes [languages.md](languages.md)
describes: `<cfinterface>`, tag expressions, the `<cfscript>` and `<cfquery>`
bodies read in place with their own grammars, scope-prefixed and typed
receivers (upstream #1155), component-path inheritance (upstream #1152 / #1154:
FW/1's relative `../base`, ColdBox's dotted `coldbox.system.web.Controller`),
the `extends`-chain scope of a bare call and the untyped-receiver gate. Those
are guarded by the CFML probes, the walker's unit tests and the
sync-convergence matrix, not by this golden. A `<cfscript>` or `<cfquery>` body
nested past the walker's depth limit fails its whole file with the depth error,
as a deep tag tree does (`crates/codegraph-extract/tests/deep_nesting.rs`).
Adding the variant was byte-neutral for `colby.schema.sql` (language is a
stored TEXT value, not DDL) and for the eleven goldens before it (none holds a
`.cfc`/`.cfm`/`.cfs` file).

Regenerate it with `scripts/regen-goldens.sh --write cfml` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_cfml_fixture` and
`cfml_db_is_self_equivalent_to_cfml_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### Pascal fixture

`reference/golden/pascal/` pins Pascal routines, class heads and the Delphi
syntax the pre-parse blanks. The sixteen units under
`crates/codegraph-bench/fixtures/pascal/` are the units of upstream's
`pascal-param-attributes`, `pascal-for-in-var` and `pascal-delphi-syntax`
tests at `461a5d87` (`Min`, `People`, `Loop`, `Recv`, `Forms`, `Marks`,
`Headers` with its `uses Lib`, `Lib`, `Begins`, `Assembler`, `Reraises`,
`Records`, `Labels`, `Alternatives`), and `Auth.pas` and `Base.pas`, written
for the routine bodies and class heads no upstream test holds. It pins:

- each implementation's body calls from the node its declaration made:
  `TAuthService::Login` calls `Helper` and `TAuthService::Check`, `Shared`
  calls `Helper`, and `Headers.pas`'s `KeyUp` and `Generate` call `Lib.pas`'s
  `Translate` and `Emit` past the conditional after each header; no
  implementation of a declared routine has a node of its own, and `Helper`,
  written only in `implementation`, is a function on its header's line;
- the call in `Auth.pas`'s `initialization` section stays the file's;
- `TAuthService = class(TBase, IAudited)` extends `TBase` and implements
  `IAudited`, and `IAudited = interface(IParent)` extends `IParent`; the
  parents no unit declares (`TObjectList`, `TCustomControl`,
  `TMVCController`) stay unresolved `extends` references;
- every unit parses whole: the classes and routines after a parameter
  attribute, a `for var` loop, a re-published property, an anonymous record,
  a re-raise, a label before `end` and alternative statements keep their
  nodes;
- `Begins.pas`'s bare `Paint(1)` links `Marks.pas`'s `TEditor::Paint` by
  exact name (0.9), as colby at `461a5d87` does: a bare call is not yet held
  to the names its scope declares, which colby does since #3471
  ([KNOWN_DIFFS](upstream-sync/KNOWN_DIFFS.md), "A bare Pascal call reaches
  a namesake its scope does not declare").

A paren-less call (`Self.Before;`, `lItem.DropIfEmpty;`) records no call, so
`Min.pas`, `Loop.pas` and `Recv.pas` hold no `calls` edge.

Regenerate it with `scripts/regen-goldens.sh --write pascal` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_pascal_fixture` and
`pascal_db_is_self_equivalent_to_pascal_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce byte-stability.

### TypeScript resolution fixture

The dedicated `reference/golden/typescript/` fixture guards TypeScript export
aliases, JavaScript-family import resolution, object-literal namespaces, and
inherited path aliases without changing the shared `mini` corpus. It has 16
indexed source files plus `tsconfig.json` and
`config/tsconfig.base.json`; source lines are contractual because node IDs
include the declaration line.

The original `runAll` function retains six positive `Calls` edges, in source
order:

- `viaConstAlias()` → the local `constTarget` function behind
  `export const constAlias = constTarget`;
- `viaNamedAlias()` → the local `namedTarget` function behind
  `export { namedTarget as namedAlias }`;
- `defaultExportAlias()` → the local `defaultTarget` function behind
  `export default defaultTarget`;
- `viaJsSpecifier()` from `./js_target.js` → `jsTarget` in `js_target.ts`;
- `viaCollision()` from `./collision.js` → `collisionTarget` in
  `collision.ts`, ahead of the real `collision.js` file;
- `viaExtensionless()` → `extensionlessTarget` in `extensionless.ts`, preserving
  the existing extensionless behavior.

Two negative rules make false positives visible: `viaMissing` remains the only
unresolved direct-import call and import pair in `refs.json`, with no `Calls`
edge; and no
`Calls` edge may target either the exported `Constant` `constAlias` or the
JavaScript `collisionTarget` in `collision.js`.

Each module specifier is a file-level `imports` edge to the file it names,
found the way the call resolution finds it: `./collision.js` reaches
`collision.ts`, as `viaCollision()` does. `./missing.js` names no file, so its
`imports` reference is unresolved too; an import never binds its own statement
(upstream #2392 and #2263).

The expanded corpus also pins:

- local `api.run()` / `api.stop()` and imported `api.run()` / `api.stop()` to
  direct callable members of one exported object literal;
- source-range containment prevents the unrelated top-level `run` function
  from becoming the target, while nested `api.nested.run()` remains unresolved;
  since extraction version 14 it is retained as the qualified call site
  `api.nested.run` (upstream #1862), which only a framework resolver may bind;
- the nested literal's `run()` is no member of `api`, but the value holding
  it runs where the literal is written, so its `helper()` call is a call from
  the constant `api` (upstream #2363, #693), beside the calls `api::run` and
  `api::stop` make themselves;
- `tsconfig.json` extends the JSONC/trailing-comma
  `config/tsconfig.base.json`; the declaring config's `baseUrl` resolves
  `@fixture/aliased` to `src/aliased.ts`;
- extensionless imports consider `.xsjs` and `.xsjslib` after ordinary
  `.js`/`.jsx`/`.mjs`/`.cjs` candidates and before index candidates, so
  `legacy_helpers.xsjslib` resolves while `legacy_priority.js` still wins over
  the same-name `.xsjs` file.
- `callable_semantics.ts` pins extraction version 13: generator declarations,
  TypeScript interface method/property signatures, direct declarator-bound
  handlers, React `useCallback`/`useEffectEvent` handlers, and the supported
  curried-wrapper shape own their body calls. `useMemo` and array callbacks stay
  anonymous negatives. Its helper name is globally unique so adding the fixture
  cannot change confidence or target selection in the original 14 files.
- `commonjs_handlers.js` pins `exports.name = function` and
  `module.exports.name = function` as exported callables with body ownership;
  non-callable assignments and a later `handlers.onSave = …` remain ordinary
  values rather than fabricated CommonJS exports.

The v13 regeneration was accepted only after filtering the two new paths out of
all four canonical JSON artifacts and proving the original 14-file rows
byte-for-byte unchanged. This is the required review shape for future corpus
growth: an additive fixture must not silently perturb old resolution confidence.

Regenerate it with `scripts/regen-goldens.sh --write typescript` (the shared recipe in [Regenerating goldens](#regenerating-goldens)).

The `generated_golden_matches_committed_typescript_fixture` and
`typescript_db_is_self_equivalent_to_typescript_golden` tests in
`crates/codegraph-bench/tests/equivalence.rs` enforce artifact/database
self-equivalence. As for every fixture below the Godot caveats, do not compare
`colby.db` bytes; compare the four JSON artifacts byte-for-byte and compare
`schema.sql` as a normalized statement set when statement order differs.

### Baseline corpora for C#, Java, Swift, Objective-C, PHP, Vue, Svelte, Python bases and CommonJS

These nine corpora pin languages and shapes the older corpora never exercised.
Each was captured with the extraction and resolution as they stood when the
corpus was added, deliberately including what that code got wrong, so every later
correction shows up as a diff attributable to one change:

- **`csharp`**: a `base_list` with a class base and an interface, target-typed
  `new()`, property accessor bodies and expression-bodied members, field
  initializers, nested and sibling block namespaces, `using static`, a partial
  class split across declarations, and an overload that delegates to its
  sibling. It declares no extension method, so the rule that a call on an
  outside type reaches the project's one in-scope extension method for it
  (W3-05c; KEEP-RUST, OD-8: upstream resolves no extension method) moves
  nothing here; the probe
  `pr2169_a_csharp_call_on_an_outside_type_reaches_the_projects_extension_method`
  and the sync case `csharp_extension_method_call_body_edit` pin it. What it
  cannot tell apart: two outside types with one simple name from different
  namespaces (`System.Threading.Timer` and `System.Timers.Timer`), imported by
  different files, as every typed resolution by simple name. An extension
  call's overloads compete only when their `this` types and `where` clauses
  agree token by token (spacing and comments aside, the method's own type
  parameters numbered by first use); two spellings of one type (`int` and
  `System.Int32`, an alias) keep the target the name match chose, as does an
  overload choice that needs argument types.
- **`java`**: `extends`/`implements`, object creation and an anonymous class,
  enum constants with their own bodies, a static import, two same-named `Field`
  classes in different packages, test-only imports of Mockito helpers, and the
  `pick(int)`/`pick(String)` overload pair.
- **`swift`**: a protocol and its conformance, an extension of a struct, nested
  types reached through a type path (`API.DependencyController.GetRoute.query()`)
  beside a same-named path elsewhere, an overload family distinguished by
  argument labels, and a `#Preview` block.
- **`objc`**: `@interface Sub : Base <Doer>`, message sends to `self`, `super`
  and a class, and a plain C call inside a method.
- **`php`**: namespaces with `use` imports, `extends`/`implements`,
  `$this`/`self`/`static`/`parent` calls, calls written after `=>` in an array literal, a
  case-variant call to a global function, and a namespace-qualified class name
  (`Field\FirstName::make()`). It declares no class property, so W2-03d's
  property `field` nodes (as upstream's `extractField`) and their type
  references (KEEP-RUST, OD-8: upstream reads no property type) move nothing
  here; `php_class_properties_are_field_nodes`,
  `php_property_types_are_references` and the sync case
  `php_property_type_of_an_added_class` pin them.
- **`vue`**: a `<script setup>` component calling an imported composable and a
  local function from the template, and an Options API component with `data`,
  `computed`, `methods` and a lifecycle hook.
- **`svelte`**: a component with a module script and an instance script whose
  top-level statement calls an imported function.
- **`python_bases`**: a class with two bases and a metaclass keyword, a
  classmethod reached through a subclass, `super()` calls, a pytest fixture
  feeding a test parameter, and a package that re-exports a class through `*`,
  which `from pkg.models import User` and `models.User()` follow to its
  definition (upstream #2247, #2248).
- **`commonjs`**: `require('../')`, `module.exports = X`,
  `exports.default`, a destructured `{ default: X }` require, `require().member`,
  a `var` list declaring two requires, and a test that requires an out-of-repo
  package.

Regenerate any of them with `scripts/regen-goldens.sh --write <corpus>` (the
shared recipe in [Regenerating goldens](#regenerating-goldens)); `golden_reextract`
and the `golden_corpora!` pairs in `equivalence.rs` pin them like every other
corpus.

### Framework and synthesis corpora

Four multi-project corpora give the framework resolvers and the synthesis passes
a baseline before they land. Each project directory carries the manifest that
framework detection reads (`package.json`, `pom.xml`, `pubspec.yaml`,
`composer.json`, `Gemfile`, `*.csproj`, `Package.swift`, `Cargo.toml`, `go.mod`,
`build.sbt`),
and the projects deliberately share symbol names, so name matching that crosses
project boundaries is visible in the golden:

- **`routers`**: React Router, Next.js (`app/` and `pages/`), Expo Router
  (including a `+api` file), Vue Router, Nuxt, SvelteKit (a `(group)` folder
  and a parameter matcher), Angular and TanStack Router apps side by side,
  each with links and programmatic navigation.
- **`servers`**: Express (a mounted router, inline and function-expression
  handlers, middleware), NestJS (global prefix and URI versioning), Flask
  (`route` and `add_url_rule`), Django, FastAPI (router prefix), Spring,
  Laravel (array and string controllers, a prefix group), Rails (`resources`
  with `only`/`except`, a namespace), ASP.NET (a controller and a minimal API),
  Vapor, axum, actix-web, Gin, Play and a Drupal `routing.yml`.
- **`mobile`**: React Native native modules (Java and Objective-C halves, an
  event name held in a constant, a `requireNativeComponent` view), an Expo
  module (Swift and Kotlin definitions called through `requireNativeModule`),
  a Swift class called from Objective-C, and a Flutter app whose
  `pubspec.yaml` names the Flutter SDK.
- **`synthesis`**: an event emitter and a handler table, a React component that
  re-renders a child, Redux Toolkit and Pinia stores, an RTK Query api, its
  generated hooks and a component calling them, a Pinia store's consumer, a Vuex
  module and a dispatcher, Go interface embedding with
  implicit implementations, a type alias and a defined type, a generated gRPC
  server stub with its hand-written server, a gin-style handler chain, a Go func
  field set through an options struct, in a function and at package level, C
  function-pointer tables (a designated one, one a header's macros build, one in
  a `.def` the scan does not index and a bare array of opcode handlers), a C++
  local function pointer, Kotlin
  `expect`/`actual`, a MyBatis mapper, a Celery
  task, Spring application events, a redux-thunk dispatch chain, a MediatR
  request handler, a Sidekiq worker, a Laravel event listener, a GoFrame
  api (a root `go.mod` requiring GoFrame) whose `g.Meta` request types its
  controller's methods take, and a `.jsx` file of wrapper components: a
  `styled` wrapper whose template calls a function of the file and a `memo`
  wrapper with a comparator, both rendering the component they wrap, and a
  module-level constant two of the file's functions read.

At capture time the golden still contains cross-project misses (for example an
Angular `@Component` decorator bound to a React file's `Component`); the commits
that scope resolution to its own project remove them, and the diff records it.
Regenerate any of them with `scripts/regen-goldens.sh --write <corpus>`.

### Retrieval and ranking wave (golden-neutral)

Explicit-path pinning in `codegraph_explore`, camel/segment explore seeding,
case-insensitive exact-name index seeks, and `[indexing].deprioritize` are
query/render-time behavior only. They do not modify extraction, resolution,
node IDs, files, nodes, edges, unresolved references, FTS schema, or any
committed golden artifact. That earlier wave required no extraction-version
bump of its own; the current version is `13` because of the later callable
extraction changes above. A golden change attributed only to retrieval or
ranking remains a regression, not expected output.

Planner tests lock exact-name hit, miss, and filtered probes to
`idx_nodes_lower_name`; search/MCP tests cover Variable/Constant seeds,
last-match-wins ranking rules, explicit-path bounds, pinned-file budgeting, and
same-process config reload. The normal equivalence suite remains the authority
that every extraction golden is byte-stable.

### KNOWN_DIFFS.md format

Tier-3 differences are allowlisted by grep-able lines in
`docs/upstream-sync/KNOWN_DIFFS.md` — the single path
`KnownDiffs::repo_doc_path` hardcodes
(`crates/codegraph-bench/src/oracle/diff.rs`):

```text
RULE tier=3 surface=<surface> key=<substring-or-*> justification=<short-token>
```

Only Tier-3 entries can be allowed. Tier-1 byte mismatches and Tier-2 multiset
mismatches always fail; the differ never weakens those tiers to pass —
`KnownDiffs::allows` returns `false` for anything that is not `Tier::Tier3`, and
`parse_rule` rejects `tier=1` / `tier=2` before that, so a Tier-1/Tier-2 rule
cannot even be written down.

The parser is fail-closed: an unparsable document fails every equivalence
assertion instead of being ignored. A `RULE` line is rejected when a token is
not `key=value`, a key or value is empty, a field name is outside
`tier`/`surface`/`key`/`justification`, a field is repeated, `tier` is anything
other than Tier-3, `surface` is outside the five surfaces the differ reports
(`nodes`, `files`, `schema`, `edges`, `unresolved_refs`), or any of the four
fields is missing. Lines inside a fenced code block are documentation, not
rules — including the template above — and an unterminated fence is an error,
because every `RULE` after it would otherwise be skipped silently.
